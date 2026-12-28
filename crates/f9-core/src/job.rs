//! The one long file operation that runs at a time.
//!
//! [`SharedJob`] is what the worker and the interface both see: progress, pause, cancel and the
//! question the worker waits on. [`JobSlot`] runs the worker and holds how it is shown.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use f9_contracts::TransferObserver;
use f9_contracts::wake::wake;
use tokio_util::sync::CancellationToken;

use crate::{
    Conflict, ConflictAnswer, FailureChoice, JobMonitor, Node, ProtectedAnswer, Protection, Task,
    next_task_id,
};

/// What a job waits for the user to decide.
#[derive(Debug, Clone)]
pub enum Question {
    Conflict(Conflict),
    Protected(Node, Protection),
    Failed { path: String, error: String },
}

#[derive(Debug)]
pub enum Answer {
    /// The flag asks to apply the answer to later conflicts too.
    Conflict(ConflictAnswer, bool),
    Protected(ProtectedAnswer),
    Failed(FailureChoice),
}

#[derive(Debug, Default)]
pub struct Counters {
    pub bytes_done: AtomicU64,
    pub bytes_total: AtomicU64,
    pub items_done: AtomicU64,
    pub items_total: AtomicU64,
    pub file_done: AtomicU64,
    pub file_total: AtomicU64,
}

#[derive(Debug)]
pub struct SharedJob {
    pub task_id: u64,
    pub title: String,
    /// Source and destination folders, as shown.
    pub source: String,
    pub destination: String,
    pub started_at: Instant,
    pub counters: Counters,
    pub cancel: CancellationToken,
    pub paused: AtomicBool,
    /// Shows the progress in warning colors.
    pub warning: bool,
    current_item: Mutex<String>,
    question: Mutex<Option<Question>>,
    answer: Mutex<Option<Answer>>,
    answered: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SharedJob {
    pub fn new(title: &str, source: String, destination: String) -> Self {
        Self {
            task_id: next_task_id(),
            title: title.to_owned(),
            source,
            destination,
            started_at: Instant::now(),
            current_item: Mutex::new(String::new()),
            counters: Counters::default(),
            cancel: CancellationToken::new(),
            paused: AtomicBool::new(false),
            warning: false,
            question: Mutex::new(None),
            answer: Mutex::new(None),
            answered: Condvar::new(),
        }
    }

    /// The file being worked on.
    pub fn current_item(&self) -> String {
        lock(&self.current_item).clone()
    }

    /// The question the job is blocked on.
    pub fn question(&self) -> Option<Question> {
        lock(&self.question).clone()
    }

    pub fn answer(&self, answer: Answer) {
        lock(&self.question).take();
        *lock(&self.answer) = Some(answer);
        self.answered.notify_all();
    }

    /// Blocks the worker until the question is answered or the job is cancelled.
    fn ask(&self, question: Question) -> Option<Answer> {
        lock(&self.answer).take();
        *lock(&self.question) = Some(question);
        wake();
        let mut answer = lock(&self.answer);
        while answer.is_none() && !self.cancel.is_cancelled() {
            answer = self
                .answered
                .wait_timeout(answer, Duration::from_millis(50))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        lock(&self.question).take();
        answer.take()
    }

    fn set_current(&self, item: &str) {
        item.clone_into(&mut lock(&self.current_item));
    }
}

impl TransferObserver for SharedJob {
    fn on_scan(&self, path: &str) {
        self.set_current(path);
    }

    fn on_total_ready(&self, total_bytes: u64, total_items: usize) {
        let counters = &self.counters;
        counters.bytes_total.store(total_bytes, Ordering::Relaxed);
        counters
            .items_total
            .store(total_items as u64, Ordering::Relaxed);
    }

    fn on_file_start(&self, source: &str, _destination: &str, file_size: u64) {
        self.set_current(source);
        self.counters.file_done.store(0, Ordering::Relaxed);
        self.counters.file_total.store(file_size, Ordering::Relaxed);
    }

    fn on_bytes_transferred(&self, delta: u64) {
        self.counters.bytes_done.fetch_add(delta, Ordering::Relaxed);
        self.counters.file_done.fetch_add(delta, Ordering::Relaxed);
    }

    fn on_file_complete(&self, _bytes: u64) {
        self.counters.items_done.fetch_add(1, Ordering::Relaxed);
    }

    /// Also holds the job while it is paused.
    fn is_cancelled(&self) -> bool {
        while self.paused.load(Ordering::Relaxed) && !self.cancel.is_cancelled() {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.cancel.is_cancelled()
    }
}

impl JobMonitor for SharedJob {
    fn conflict(&self, conflict: &Conflict) -> (ConflictAnswer, bool) {
        match self.ask(Question::Conflict(conflict.clone())) {
            Some(Answer::Conflict(answer, remember)) => (answer, remember),
            _ => (ConflictAnswer::Cancel, false),
        }
    }

    fn protected(&self, node: &Node, why: Protection) -> ProtectedAnswer {
        match self.ask(Question::Protected(node.clone(), why)) {
            Some(Answer::Protected(answer)) => answer,
            _ => ProtectedAnswer::Cancel,
        }
    }

    fn failed(&self, path: &str, error: &str) -> FailureChoice {
        let question = Question::Failed {
            path: path.to_owned(),
            error: error.to_owned(),
        };
        match self.ask(question) {
            Some(Answer::Failed(choice)) => choice,
            _ => FailureChoice::Cancel,
        }
    }

    fn advance(&self, bytes: u64, files: usize) {
        self.counters.bytes_done.fetch_add(bytes, Ordering::Relaxed);
        self.counters
            .items_done
            .fetch_add(files as u64, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct Job<O> {
    shared: Arc<SharedJob>,
    task: Task<O, SharedJob>,
    background: bool,
    elevated: bool,
}

/// Runs at most one job, whose worker ends with an `O`.
#[derive(Debug)]
pub struct JobSlot<O> {
    job: Option<Job<O>>,
    /// How long a new or answered job may run before its progress is shown.
    grace: Duration,
}

impl<O: Send + 'static> JobSlot<O> {
    pub const fn new(grace: Duration) -> Self {
        Self { job: None, grace }
    }

    pub const fn set_grace(&mut self, grace: Duration) {
        self.grace = grace;
    }

    /// Starts `work`, unless a job is still running.
    pub fn start(
        &mut self,
        shared: SharedJob,
        work: impl FnOnce(&SharedJob) -> O + Send + 'static,
    ) -> Option<Arc<SharedJob>> {
        if self.job.is_some() {
            return None;
        }
        let shared = Arc::new(shared);
        let task = Task::spawn_shared(
            &format!("f9-transfer-{}", shared.task_id),
            shared.cancel.clone(),
            Arc::clone(&shared),
            move |context| work(&context.progress),
        );
        self.job = Some(Job {
            shared: Arc::clone(&shared),
            task,
            background: false,
            elevated: false,
        });
        Some(shared)
    }

    /// Gives a quick job the chance to end or ask before anything shows it.
    pub fn wait_briefly(&self) {
        let start = Instant::now();
        while start.elapsed() < self.grace
            && self.job.as_ref().is_some_and(|job| {
                !job.task.wait(Duration::from_millis(2)) && job.shared.question().is_none()
            })
        {}
    }

    /// The end of the job, once, which frees the slot. An error says why the worker stopped.
    pub fn take_finished(&mut self) -> Option<(Arc<SharedJob>, Result<O, String>)> {
        let result = self.job.as_ref()?.task.take()?;
        let job = self.job.take()?;
        Some((job.shared, result))
    }

    pub fn current(&self) -> Option<&Arc<SharedJob>> {
        self.job.as_ref().map(|job| &job.shared)
    }

    /// Whether the job was sent to the background.
    pub fn in_background(&self) -> bool {
        self.job.as_ref().is_some_and(|job| job.background)
    }

    pub const fn set_background(&mut self, background: bool) {
        if let Some(job) = self.job.as_mut() {
            job.background = background;
        }
    }

    /// Whether the job works through the elevated helper.
    pub fn is_elevated(&self) -> bool {
        self.job.as_ref().is_some_and(|job| job.elevated)
    }

    pub const fn set_elevated(&mut self) {
        if let Some(job) = self.job.as_mut() {
            job.elevated = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(title: &str) -> SharedJob {
        SharedJob::new(title, "from".into(), "to".into())
    }

    fn wait_for(done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn one_job_at_a_time_asks_pauses_and_cancels() {
        let mut slot: JobSlot<FailureChoice> = JobSlot::new(Duration::from_secs(5));
        let shared = slot
            .start(job("Copy"), |shared| shared.failed("a", "locked"))
            .expect("free slot");
        assert!(slot.start(job("Move"), |_| FailureChoice::Cancel).is_none());
        slot.wait_briefly();
        assert!(matches!(shared.question(), Some(Question::Failed { .. })));
        assert!(slot.take_finished().is_none());
        assert!(!slot.in_background() && !slot.is_elevated());
        slot.set_background(true);
        slot.set_elevated();
        assert!(slot.in_background() && slot.is_elevated());

        shared.answer(Answer::Failed(FailureChoice::Retry));
        slot.wait_briefly();
        let (ended, result) = slot.take_finished().expect("finished");
        assert_eq!(ended.task_id, shared.task_id);
        assert_eq!(result, Ok(FailureChoice::Retry));
        assert!(slot.current().is_none() && shared.question().is_none());

        // A paused worker stays until it is resumed or cancelled, and so does a question.
        slot.set_grace(Duration::ZERO);
        let shared = slot
            .start(job("Delete"), |shared| {
                while !shared.paused.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let cancelled = shared.is_cancelled();
                assert!(cancelled);
                shared.failed("b", "busy")
            })
            .expect("free slot");
        shared.paused.store(true, Ordering::Relaxed);
        shared.cancel.cancel();
        wait_for(|| {
            slot.current()
                .is_some_and(|_| slot.job.as_ref().is_some_and(|job| job.task.is_finished()))
        });
        assert_eq!(
            slot.take_finished().expect("finished").1,
            Ok(FailureChoice::Cancel)
        );
    }
}
