//! Background tasks with progress, cancellation and typed results.
//!
//! [`Task`] runs one piece of work on its own thread. [`TaskQueue`] additionally hands each
//! result back on the owner's thread, and drops results that are no longer wanted.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use f9_contracts::wake::wake;
use tokio_util::sync::CancellationToken;

static TASK_SEQ: AtomicU64 = AtomicU64::new(1);

/// An identifier that no other task or status dialog of this process has.
pub fn next_task_id() -> u64 {
    TASK_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a task ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutcome<T> {
    Done(T),
    /// The user gave up waiting; the work may still be running.
    Cancelled,
    /// The work could not run or panicked.
    Failed(String),
}

/// What the work sees of its task.
#[derive(Debug)]
pub struct TaskContext<P> {
    pub cancel: CancellationToken,
    pub progress: Arc<P>,
}

#[derive(Debug)]
enum State<T> {
    Running,
    Ready(Result<T, String>),
    Taken,
}

#[derive(Debug)]
struct Slot<T> {
    state: Mutex<State<T>>,
    ready: Condvar,
}

impl<T> Slot<T> {
    fn put(&self, result: Result<T, String>) {
        let mut state = lock(&self.state);
        if matches!(*state, State::Running) {
            *state = State::Ready(result);
            self.ready.notify_all();
            drop(state);
            wake();
        }
    }
}

/// Reports work that unwound without a result.
struct Unfinished<T>(Arc<Slot<T>>);

impl<T> Drop for Unfinished<T> {
    fn drop(&mut self) {
        self.0.put(Err("the background task stopped".to_owned()));
    }
}

/// Work running on its own thread. Dropping the task cancels it.
#[derive(Debug)]
pub struct Task<T, P = ()> {
    cancel: CancellationToken,
    progress: Arc<P>,
    slot: Arc<Slot<T>>,
    started: Instant,
}

impl<T, P> Drop for Task<T, P> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl<T: Send + 'static, P: Send + Sync + 'static> Task<T, P> {
    /// Starts `work` on a thread called `name`.
    pub fn spawn(
        name: &str,
        progress: P,
        work: impl FnOnce(&TaskContext<P>) -> T + Send + 'static,
    ) -> Self {
        Self::spawn_shared(name, CancellationToken::new(), Arc::new(progress), work)
    }

    /// Use when the progress object already holds the token that cancels the work.
    pub fn spawn_shared(
        name: &str,
        cancel: CancellationToken,
        progress: Arc<P>,
        work: impl FnOnce(&TaskContext<P>) -> T + Send + 'static,
    ) -> Self {
        let slot = Arc::new(Slot {
            state: Mutex::new(State::Running),
            ready: Condvar::new(),
        });
        let context = TaskContext {
            cancel: cancel.clone(),
            progress: Arc::clone(&progress),
        };
        let worker = Unfinished(Arc::clone(&slot));
        let spawned = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let worker = worker;
                let value = work(&context);
                worker.0.put(Ok(value));
            });
        if let Err(error) = spawned {
            *lock(&slot.state) = State::Ready(Err(error.to_string()));
        }
        Self {
            cancel,
            progress,
            slot,
            started: Instant::now(),
        }
    }
}

impl<T, P> Task<T, P> {
    pub fn progress(&self) -> &Arc<P> {
        &self.progress
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn is_finished(&self) -> bool {
        !matches!(*lock(&self.slot.state), State::Running)
    }

    /// Blocks until the work ends, for at most `timeout`. Returns whether it has ended.
    pub fn wait(&self, timeout: Duration) -> bool {
        let state = lock(&self.slot.state);
        let (state, _) = self
            .slot
            .ready
            .wait_timeout_while(state, timeout, |state| matches!(state, State::Running))
            .unwrap_or_else(PoisonError::into_inner);
        !matches!(*state, State::Running)
    }

    /// The result, once: `None` while the work runs and after it was taken.
    pub fn take(&self) -> Option<Result<T, String>> {
        let mut state = lock(&self.slot.state);
        match std::mem::replace(&mut *state, State::Taken) {
            State::Ready(result) => Some(result),
            other => {
                *state = other;
                None
            }
        }
    }
}

/// What a status dialog says about a task that takes long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStatus {
    pub title: String,
    pub message: String,
}

trait Pending<D> {
    fn wait(&self, timeout: Duration) -> bool;
    fn elapsed(&self) -> Duration;
    fn finish(self: Box<Self>) -> D;
    fn cancel(self: Box<Self>) -> D;
}

struct Entry<T, F> {
    task: Task<T>,
    done: F,
}

impl<D, T, F> Pending<D> for Entry<T, F>
where
    T: 'static,
    F: FnOnce(TaskOutcome<T>) -> D + 'static,
{
    fn wait(&self, timeout: Duration) -> bool {
        self.task.wait(timeout)
    }

    fn elapsed(&self) -> Duration {
        self.task.elapsed()
    }

    fn finish(self: Box<Self>) -> D {
        let outcome = match self.task.take() {
            Some(Ok(value)) => TaskOutcome::Done(value),
            Some(Err(error)) => TaskOutcome::Failed(error),
            None => TaskOutcome::Cancelled,
        };
        (self.done)(outcome)
    }

    fn cancel(self: Box<Self>) -> D {
        self.task.cancel();
        (self.done)(TaskOutcome::Cancelled)
    }
}

struct Queued<K, D> {
    id: u64,
    lane: K,
    status: Option<TaskStatus>,
    pending: Box<dyn Pending<D>>,
}

/// Tasks at most one in each lane `K`. A task that ends yields a `D`, which the queue's owner
/// applies.
pub struct TaskQueue<K, D> {
    entries: Vec<Queued<K, D>>,
}

impl<K, D> Default for TaskQueue<K, D> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<K: std::fmt::Debug, D> std::fmt::Debug for TaskQueue<K, D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.entries.iter().map(|entry| (entry.id, &entry.lane)))
            .finish()
    }
}

impl<K: PartialEq + Copy, D> TaskQueue<K, D> {
    /// Starts `work`; `done` turns its outcome into what the owner applies. An older task of
    /// the same lane is cancelled and its result dropped. A task without `status` never gets a
    /// status dialog.
    pub fn start<T: Send + 'static>(
        &mut self,
        lane: K,
        status: Option<TaskStatus>,
        work: impl FnOnce(&TaskContext<()>) -> T + Send + 'static,
        done: impl FnOnce(TaskOutcome<T>) -> D + 'static,
    ) -> u64 {
        self.drop_lane(lane);
        let id = next_task_id();
        let task = Task::spawn(&format!("f9-task-{id}"), (), work);
        self.entries.push(Queued {
            id,
            lane,
            status,
            pending: Box::new(Entry { task, done }),
        });
        id
    }

    /// Blocks until task `id` ends, for at most `timeout`.
    pub fn wait(&self, id: u64, timeout: Duration) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.id == id)
            .is_none_or(|entry| entry.pending.wait(timeout))
    }

    /// What task `id` yields, when it has ended.
    pub fn take_if_finished(&mut self, id: u64) -> Option<D> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.id == id && entry.pending.wait(Duration::ZERO))?;
        Some(self.entries.remove(index).pending.finish())
    }

    /// What the oldest ended task whose lane is `ready` for it yields.
    pub fn take_finished_where(&mut self, ready: impl Fn(K) -> bool) -> Option<D> {
        let index = self
            .entries
            .iter()
            .position(|entry| ready(entry.lane) && entry.pending.wait(Duration::ZERO))?;
        Some(self.entries.remove(index).pending.finish())
    }

    /// Gives up on task `id`; its owner is told through the returned value.
    pub fn cancel(&mut self, id: u64) -> Option<D> {
        let index = self.entries.iter().position(|entry| entry.id == id)?;
        Some(self.entries.remove(index).pending.cancel())
    }

    /// Cancels the task of `lane` without telling the owner: its result is not wanted.
    pub fn drop_lane(&mut self, lane: K) {
        self.entries.retain(|entry| entry.lane != lane);
    }

    pub fn is_busy(&self, lane: K) -> bool {
        self.entries.iter().any(|entry| entry.lane == lane)
    }

    /// Whether task `id` is still waited for.
    pub fn contains(&self, id: u64) -> bool {
        self.entries.iter().any(|entry| entry.id == id)
    }

    /// How long until the next task with a status has run for `delay`.
    pub fn next_overdue(&self, delay: Duration) -> Option<Duration> {
        self.entries
            .iter()
            .filter(|entry| entry.status.is_some())
            .filter_map(|entry| delay.checked_sub(entry.pending.elapsed()))
            .filter(|left| !left.is_zero())
            .min()
    }

    /// The oldest task with a status that has run for `delay`, with its running time.
    pub fn overdue(&self, delay: Duration) -> Option<(u64, &TaskStatus, Duration)> {
        self.entries.iter().find_map(|entry| {
            let elapsed = entry.pending.elapsed();
            let status = entry.status.as_ref()?;
            (elapsed >= delay).then_some((entry.id, status, elapsed))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn queue_delivers_typed_results_and_drops_unwanted_ones() {
        let mut queue: TaskQueue<u8, TaskOutcome<u32>> = TaskQueue::default();
        let done = |outcome| outcome;
        let status = Some(TaskStatus {
            title: "Opening".into(),
            message: "server".into(),
        });

        let (release, blocked) = mpsc::channel::<()>();
        let (ended, superseded) = mpsc::channel();
        queue.start(
            0,
            None,
            move |context| {
                while !context.cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let _ = ended.send(());
                1
            },
            done,
        );
        let slow = queue.start(
            0,
            status.clone(),
            move |_| {
                let _ = blocked.recv();
                2
            },
            done,
        );
        assert!(superseded.recv_timeout(Duration::from_secs(5)).is_ok());
        assert!(queue.is_busy(0) && queue.take_finished_where(|_| true).is_none());
        assert_eq!(queue.overdue(Duration::ZERO).map(|task| task.0), Some(slow));
        assert!(queue.overdue(Duration::from_secs(60)).is_none());

        let mut seen = vec![queue.cancel(slow).expect("pending")];
        assert!(!queue.contains(slow));
        drop(release);

        let quick = queue.start(1, status, |_| 3, done);
        assert!(queue.wait(quick, Duration::from_secs(5)));
        seen.push(queue.take_if_finished(quick).expect("finished"));

        let broken = queue.start(2, None, |_| panic!("expected by this test"), done);
        assert!(queue.wait(broken, Duration::from_secs(5)));
        assert!(queue.take_finished_where(|lane| lane != 2).is_none());
        seen.push(queue.take_finished_where(|_| true).expect("finished"));

        assert_eq!(
            seen,
            [
                TaskOutcome::Cancelled,
                TaskOutcome::Done(3),
                TaskOutcome::Failed("the background task stopped".into()),
            ]
        );
    }
}
