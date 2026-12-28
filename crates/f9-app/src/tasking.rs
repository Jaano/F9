//! Background work that belongs to one component.

use std::time::Duration;

use f9_core::{TaskContext, TaskOutcome, TaskQueue, TaskStatus};

use crate::background::Lane;
use crate::context::Context;

/// What a finished task does to the component that started it.
pub(crate) type Completion<C> = Box<dyn FnOnce(&mut C, &mut Context)>;

/// The tasks of the component `C`.
pub(crate) struct Tasks<C> {
    queue: TaskQueue<Lane, Completion<C>>,
}

impl<C> Default for Tasks<C> {
    fn default() -> Self {
        Self {
            queue: TaskQueue::default(),
        }
    }
}

impl<C> std::fmt::Debug for Tasks<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.queue.fmt(f)
    }
}

impl<C: 'static> Tasks<C> {
    /// Stops waiting for the task of `lane`; its result is not wanted.
    pub(crate) fn drop_lane(&mut self, lane: Lane) {
        self.queue.drop_lane(lane);
    }

    pub(crate) fn is_busy(&self, lane: Lane) -> bool {
        self.queue.is_busy(lane)
    }
}

/// A component that runs tasks.
pub(crate) trait TaskOwner: Sized + 'static {
    fn tasks(&mut self) -> &mut Tasks<Self>;

    /// Runs `work` off the GUI thread and gives its result to `done` on it: `None` when the
    /// user cancelled or the work failed. Quick work is applied before this returns.
    fn run_task<T: Send + 'static>(
        &mut self,
        cx: &mut Context,
        lane: Lane,
        status: TaskStatus,
        work: impl FnOnce(&TaskContext<()>) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, &mut Context, Option<T>) + 'static,
    ) {
        let grace = cx.waits.task;
        self.run_task_waiting(cx, grace, lane, Some(status), work, done);
    }

    fn run_task_waiting<T: Send + 'static>(
        &mut self,
        cx: &mut Context,
        grace: Duration,
        lane: Lane,
        status: Option<TaskStatus>,
        work: impl FnOnce(&TaskContext<()>) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, &mut Context, Option<T>) + 'static,
    ) {
        let queue = &mut self.tasks().queue;
        let id = queue.start(lane, status, work, move |outcome| {
            Box::new(move |owner: &mut Self, cx: &mut Context| {
                let value = match outcome {
                    TaskOutcome::Done(value) => Some(value),
                    TaskOutcome::Cancelled => None,
                    TaskOutcome::Failed(error) => {
                        cx.shell.report_error("Error", error);
                        None
                    }
                };
                done(owner, cx, value);
            }) as Completion<Self>
        });
        queue.wait(id, grace);
        if let Some(complete) = queue.take_if_finished(id) {
            complete(self, cx);
        }
    }
}

/// What the runtime asks of every component's tasks.
pub(crate) trait Polled {
    /// Applies the oldest ended task whose lane is `ready` for it; returns whether there was one.
    fn apply_finished(&mut self, cx: &mut Context, ready: &dyn Fn(Lane) -> bool) -> bool;
    /// Gives up on task `id` if it is one of these.
    fn cancel(&mut self, cx: &mut Context, id: u64) -> bool;
    fn waits_for(&mut self, id: u64) -> bool;
    fn overdue(&mut self, delay: Duration) -> Option<(u64, TaskStatus, Duration)>;
    fn next_overdue(&mut self, delay: Duration) -> Option<Duration>;
}

impl<C: TaskOwner> Polled for C {
    fn apply_finished(&mut self, cx: &mut Context, ready: &dyn Fn(Lane) -> bool) -> bool {
        let Some(complete) = self.tasks().queue.take_finished_where(ready) else {
            return false;
        };
        complete(self, cx);
        true
    }

    fn cancel(&mut self, cx: &mut Context, id: u64) -> bool {
        let Some(complete) = self.tasks().queue.cancel(id) else {
            return false;
        };
        complete(self, cx);
        true
    }

    fn waits_for(&mut self, id: u64) -> bool {
        self.tasks().queue.contains(id)
    }

    fn overdue(&mut self, delay: Duration) -> Option<(u64, TaskStatus, Duration)> {
        let found = self.tasks().queue.overdue(delay);
        found.map(|(id, status, elapsed)| (id, status.clone(), elapsed))
    }

    fn next_overdue(&mut self, delay: Duration) -> Option<Duration> {
        self.tasks().queue.next_overdue(delay)
    }
}
