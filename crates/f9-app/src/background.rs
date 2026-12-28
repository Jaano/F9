//! Runs panel work on the task service and applies its results on the GUI thread.
//!
//! Every `PanelSession` or remote backend call that can touch a disk, archive or network goes
//! through [`F9Runtime::run_task`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use f9_contracts::TransferObserver;
use f9_core::{TaskOutcome, TaskStatus};
use f9_tui::{ActiveOverlay, StatusDialogView};

use super::context::Context;
use super::tasking::Polled;
use super::{F9Runtime, PanelSide};

/// How long the GUI thread waits for work before it goes on without the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waits {
    /// For a task the user asked for.
    pub task: Duration,
    /// For a new or answered job, before its progress dialog appears.
    pub job: Duration,
    /// For work the user did not ask for, so that it does not stall the interface.
    pub passive: Duration,
    /// For new colors after a keystroke, so that a small file does not show old ones.
    pub edit: Duration,
}

impl Waits {
    /// Keeps the interface responsive.
    pub const INTERACTIVE: Self = Self {
        task: Duration::from_millis(200),
        job: Duration::from_millis(200),
        passive: Duration::from_millis(30),
        edit: Duration::from_millis(8),
    };

    /// Use in tests, which look at the result right after the input.
    pub const PATIENT: Self = Self::all(Duration::from_secs(8));

    #[must_use]
    pub const fn all(wait: Duration) -> Self {
        Self {
            task: wait,
            job: wait,
            passive: wait,
            edit: wait,
        }
    }
}

impl Default for Waits {
    fn default() -> Self {
        if cfg!(test) {
            Self::PATIENT
        } else {
            Self::INTERACTIVE
        }
    }
}

/// How long a task runs before its status dialog appears.
pub(super) const STATUS_DELAY: Duration = Duration::from_secs(2);

/// What a finished task does to the runtime.
pub(super) type Completion = Box<dyn FnOnce(&mut F9Runtime)>;

/// What a task's result belongs to. A newer task of the same lane replaces the older one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    /// Changing what a panel shows.
    Navigate(PanelSide),
    /// Reading the shown folder again.
    Reload(PanelSide),
    /// A change on disk or on a server; never replaced.
    Change(u64),
    /// Fetching a file to view or edit.
    Document,
    QuickView,
    /// Starting the elevated helper.
    Elevate,
}

pub(super) fn status(title: &str, message: impl Into<String>) -> TaskStatus {
    TaskStatus {
        title: title.to_owned(),
        message: message.into(),
    }
}

/// Lets a transfer that nobody waits for any more stop early.
pub(super) struct StopWhenCancelled(pub(super) tokio_util::sync::CancellationToken);

impl TransferObserver for StopWhenCancelled {
    fn on_scan(&self, _path: &str) {}
    fn on_total_ready(&self, _total_bytes: u64, _total_files: usize) {}
    fn on_file_start(&self, _source: &str, _destination: &str, _file_size: u64) {}
    fn on_bytes_transferred(&self, _delta: u64) {}
    fn on_file_complete(&self, _file_size: u64) {}
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

/// The last component of `path`, or all of it.
pub(super) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || PathBuf::from(path).display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

impl F9Runtime {
    /// Runs `work` off the GUI thread and gives its result to `done` on it: `None` when the
    /// user cancelled or the work failed. Quick work is applied before this returns.
    pub(super) fn run_task<T: Send + 'static>(
        &mut self,
        lane: Lane,
        status: TaskStatus,
        work: impl FnOnce(&f9_core::TaskContext<()>) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, Option<T>) + 'static,
    ) {
        let grace = self.cx.waits.task;
        self.run_task_waiting(grace, lane, Some(status), work, done);
    }

    pub(super) fn run_task_waiting<T: Send + 'static>(
        &mut self,
        grace: Duration,
        lane: Lane,
        status: Option<TaskStatus>,
        work: impl FnOnce(&f9_core::TaskContext<()>) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, Option<T>) + 'static,
    ) {
        let id = self.tasks.start(lane, status, work, move |outcome| {
            Box::new(move |rt: &mut Self| {
                let value = match outcome {
                    TaskOutcome::Done(value) => Some(value),
                    TaskOutcome::Cancelled => None,
                    TaskOutcome::Failed(error) => {
                        rt.cx.shell.report_error("Error", error);
                        None
                    }
                };
                done(rt, value);
            }) as Completion
        });
        self.tasks.wait(id, grace);
        if let Some(complete) = self.tasks.take_if_finished(id) {
            complete(self);
        }
    }

    /// The tasks of every component.
    fn task_owners(&mut self) -> ([&mut dyn Polled; 2], &mut Context) {
        ([&mut self.panels, &mut self.documents], &mut self.cx)
    }

    /// Applies the tasks that ended and keeps the status dialog up to date.
    pub(super) fn poll_tasks(&mut self) {
        let mut applied = false;
        loop {
            // A dialog asks about what a panel shows, so the panel waits for the answer.
            let asking = self.cx.shell.dialogs().top().is_some();
            let ready = |lane| !(asking && matches!(lane, Lane::Navigate(_)));
            if let Some(complete) = self.tasks.take_finished_where(ready) {
                complete(self);
            } else {
                let (owners, cx) = self.task_owners();
                if !owners
                    .into_iter()
                    .any(|owner| owner.apply_finished(cx, &ready))
                {
                    break;
                }
            }
            self.dispatch_events();
            applied = true;
        }
        if applied {
            self.panels_do(super::panels::Panels::sync_active_copy_capabilities);
            self.panels_do(super::panels::Panels::update_quick_view_for_opposite);
        }
        self.sync_task_dialog();
    }

    fn task_runs(&mut self, id: u64) -> bool {
        self.tasks.contains(id)
            || self
                .task_owners()
                .0
                .into_iter()
                .any(|owner| owner.waits_for(id))
    }

    /// The first task that has run long enough to be shown.
    fn overdue_task(&mut self) -> Option<(u64, TaskStatus, Duration)> {
        let own = self
            .tasks
            .overdue(STATUS_DELAY)
            .map(|(id, status, elapsed)| (id, status.clone(), elapsed));
        own.or_else(|| {
            self.task_owners()
                .0
                .into_iter()
                .find_map(|owner| owner.overdue(STATUS_DELAY))
        })
    }

    /// How long until another task has run for `delay`.
    pub(super) fn next_overdue_task(&mut self, delay: Duration) -> Option<Duration> {
        let own = self.tasks.next_overdue(delay);
        self.task_owners()
            .0
            .into_iter()
            .filter_map(|owner| owner.next_overdue(delay))
            .chain(own)
            .min()
    }

    fn sync_task_dialog(&mut self) {
        if let Some(id) = self.task_dialog
            && !self.task_runs(id)
        {
            if matches!(self.cx.shell.overlay(), ActiveOverlay::Status(view) if view.task_id == id)
            {
                self.cx.shell.set_overlay(ActiveOverlay::None);
            }
            self.task_dialog = None;
        }
        if self.cx.shell.dialogs().top().is_some() {
            return;
        }
        let Some((id, status, elapsed)) = self.overdue_task() else {
            return;
        };
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        match self.cx.shell.overlay_mut() {
            ActiveOverlay::None => {
                let mut view = StatusDialogView::new(id, &status.title, &status.message);
                view.elapsed_ms = elapsed_ms;
                self.cx.shell.set_overlay(ActiveOverlay::Status(view));
                self.task_dialog = Some(id);
            }
            ActiveOverlay::Status(view) if view.task_id == id => view.elapsed_ms = elapsed_ms,
            _ => {}
        }
    }

    /// Cancels the task whose status dialog was dismissed.
    pub(super) fn cancel_task(&mut self, id: u64) {
        if let Some(complete) = self.tasks.cancel(id) {
            self.task_dialog = None;
            complete(self);
        } else {
            let (owners, cx) = self.task_owners();
            if owners.into_iter().any(|owner| owner.cancel(cx, id)) {
                self.task_dialog = None;
            }
        }
        self.dispatch_events();
    }
}
