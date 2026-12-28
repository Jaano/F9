//! The one file operation that runs, and what the user sees of it: progress, questions and
//! the end.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use f9_core::{
    Answer, ConflictAnswer, ExistingPolicy, FailureChoice, JobReport, JobSlot, Node,
    ProtectedAnswer, Protection, Question, SharedJob,
};
use f9_tui::{
    ActiveOverlay, DialogKind, TransferProgressView, WidgetId, abort_dialog, conflict_dialog,
    failure_dialog, protected_dialog,
};
use jiff::{Timestamp, tz::TimeZone};

use crate::PanelSide;
use crate::context::Context;
use crate::events::Event;
use crate::panels::RenameOutcome;
use crate::transfer::{checked, value};

/// How long a new job may run before its progress dialog appears. Tests wait for their jobs.
const GRACE: Duration = Duration::from_millis(if cfg!(test) { 8_000 } else { 200 });

#[derive(Debug)]
pub(crate) enum JobOutcome {
    /// A job without a report, as archive extraction is.
    Done(usize),
    Report(Box<JobResult>),
    Renamed(Box<RenameOutcome>),
    Failed(String),
}

#[derive(Debug)]
pub(crate) struct JobResult {
    pub report: JobReport,
    pub error: Option<String>,
    pub follow_up: FollowUp,
}

/// What the finished job's panel needs.
#[derive(Debug, Clone)]
pub(crate) struct FollowUp {
    pub side: PanelSide,
    /// Selected names that stay selected when they were not processed.
    pub targets: Vec<String>,
    pub elevate: Elevation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Elevation {
    Copy {
        is_move: bool,
        existing: ExistingPolicy,
    },
    Delete,
    Wipe,
    None,
}

#[derive(Debug)]
pub(crate) struct Jobs {
    slot: JobSlot<JobOutcome>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            slot: JobSlot::new(GRACE),
        }
    }
}

impl Jobs {
    pub(crate) const fn set_grace(&mut self, grace: Duration) {
        self.slot.set_grace(grace);
    }

    /// Runs `work` on the worker. Returns `false` when another job is still running.
    pub(crate) fn start(
        &mut self,
        cx: &mut Context,
        shared: SharedJob,
        work: impl FnOnce(&SharedJob) -> JobOutcome + Send + 'static,
    ) -> bool {
        if self.slot.start(shared, work).is_none() {
            report_busy(cx);
            return false;
        }
        self.await_answer(cx);
        true
    }

    /// Gives a quick job the chance to finish or ask before its progress dialog appears.
    fn await_answer(&mut self, cx: &mut Context) {
        self.slot.wait_briefly();
        self.poll(cx);
    }

    /// Whether a shown progress dialog has to follow the running job.
    pub(crate) fn needs_frames(&self) -> bool {
        !self.slot.in_background()
            && self
                .slot
                .current()
                .is_some_and(|shared| shared.question().is_none())
    }

    /// Shows the job's progress or question, and reports its end.
    pub(crate) fn poll(&mut self, cx: &mut Context) {
        if let Some((shared, result)) = self.slot.take_finished() {
            close_dialogs(cx);
            if matches!(cx.shell.overlay(), ActiveOverlay::Transfer(_)) {
                cx.shell.set_overlay(ActiveOverlay::None);
            }
            cx.emit(Event::JobFinished {
                title: shared.title.clone(),
                outcome: Box::new(result.unwrap_or_else(JobOutcome::Failed)),
            });
            return;
        }
        let Some(shared) = self.slot.current() else {
            return;
        };
        if self.slot.in_background() {
            if shared.question().is_some() {
                cx.shell.set_status(format!(
                    "{} needs an answer; open it from Screens (F12)",
                    shared.title
                ));
            }
            return;
        }
        ask_pending_question(cx, shared);
        let asking = shared.question().is_some()
            || cx.shell.dialogs().top().is_some_and(|dialog| {
                is_job_dialog(dialog.kind)
                    || matches!(dialog.kind, DialogKind::Quit | DialogKind::QuitUnsaved)
            });
        if !asking
            && matches!(
                cx.shell.overlay(),
                ActiveOverlay::None | ActiveOverlay::Transfer(_)
            )
        {
            let view = progress_view(shared);
            let focus = match cx.shell.overlay() {
                ActiveOverlay::Transfer(old) => old.focused_abort,
                _ => true,
            };
            cx.shell
                .set_overlay(ActiveOverlay::Transfer(TransferProgressView {
                    focused_abort: focus,
                    ..view
                }));
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.slot.current().is_some()
    }

    /// Reports and returns whether a job is in the way of another.
    pub(crate) fn report_running(&self, cx: &mut Context) -> bool {
        let running = self.is_running();
        if running {
            report_busy(cx);
        }
        running
    }

    pub(crate) fn title(&self) -> Option<&str> {
        self.slot.current().map(|job| job.title.as_str())
    }

    /// The title of job `task_id`, when it is the one running.
    pub(crate) fn title_of(&self, task_id: u64) -> Option<String> {
        self.slot
            .current()
            .filter(|job| job.task_id == task_id)
            .map(|job| job.title.clone())
    }

    /// Brings a job that runs in the background to the front.
    pub(crate) fn show(&mut self, cx: &mut Context) {
        if self.is_running() {
            self.slot.set_background(false);
            self.poll(cx);
        }
    }

    pub(crate) const fn send_to_background(&mut self) {
        self.slot.set_background(true);
    }

    /// Asks the running job to stop; returns whether there is one.
    pub(crate) fn cancel(&self) -> bool {
        self.slot
            .current()
            .inspect(|job| job.cancel.cancel())
            .is_some()
    }

    /// Whether the job works through the elevated helper.
    pub(crate) fn is_elevated(&self) -> bool {
        self.slot.is_elevated()
    }

    pub(crate) const fn set_elevated(&mut self) {
        self.slot.set_elevated();
    }

    /// Pauses the job and asks whether it should stop.
    pub(crate) fn confirm_abort(&mut self, cx: &mut Context, task_id: u64) {
        let Some(shared) = self.slot.current().filter(|job| job.task_id == task_id) else {
            return;
        };
        shared.paused.store(true, Ordering::Relaxed);
        let dialog = abort_dialog(&shared.title);
        cx.shell.set_overlay(ActiveOverlay::None);
        cx.shell.dialogs_mut().push(dialog);
    }

    /// Handles a closed question dialog; `accepted` is `None` when it was dismissed.
    pub(crate) fn answer_dialog(
        &mut self,
        cx: &mut Context,
        kind: DialogKind,
        accepted: Option<WidgetId>,
        values: &[(WidgetId, String)],
    ) {
        let Some(shared) = self.slot.current().map(Arc::clone) else {
            return;
        };
        let button = accepted.map_or("cancel", |id| id.0);
        match kind {
            DialogKind::TransferAbort => {
                if button == "abort" {
                    shared.cancel.cancel();
                }
                shared.paused.store(false, Ordering::Relaxed);
            }
            DialogKind::TransferConflict => {
                if button.starts_with("view") {
                    view_conflict_file(cx, &shared, button == "view_new");
                    return;
                }
                let answer = match button {
                    "overwrite" => ConflictAnswer::Overwrite,
                    "skip" => ConflictAnswer::Skip,
                    "rename" => ConflictAnswer::Rename(
                        value(values, "new_name")
                            .unwrap_or_default()
                            .trim()
                            .replace('/', ""),
                    ),
                    "append" => ConflictAnswer::Append,
                    "resume" => ConflictAnswer::Resume,
                    _ => ConflictAnswer::Cancel,
                };
                shared.answer(Answer::Conflict(answer, checked(values, "remember")));
            }
            DialogKind::TransferError => shared.answer(Answer::Failed(match button {
                "retry" | "ok" => FailureChoice::Retry,
                "skip" => FailureChoice::Skip,
                "skip_all" => FailureChoice::SkipAll,
                _ => FailureChoice::Cancel,
            })),
            DialogKind::TransferProtected => shared.answer(Answer::Protected(match button {
                "yes" => ProtectedAnswer::Yes,
                "all" => ProtectedAnswer::All,
                "skip" => ProtectedAnswer::Skip,
                _ => ProtectedAnswer::Cancel,
            })),
            _ => {}
        }
        self.await_answer(cx);
    }
}

#[cfg(test)]
impl Jobs {
    pub(crate) fn current(&self) -> Option<&SharedJob> {
        self.slot.current().map(Arc::as_ref)
    }
}

fn report_busy(cx: &mut Context) {
    cx.shell
        .report_error("Error", "A file operation is still running");
}

/// The question dialog that is open, so that it can be shown again after a file is viewed.
pub(crate) fn is_job_dialog(kind: DialogKind) -> bool {
    matches!(
        kind,
        DialogKind::TransferConflict
            | DialogKind::TransferError
            | DialogKind::TransferProtected
            | DialogKind::TransferAbort
    )
}

/// Shows the question the job is blocked on, unless it is already shown.
fn ask_pending_question(cx: &mut Context, shared: &SharedJob) {
    if cx.shell.document().is_some()
        || cx
            .shell
            .dialogs()
            .top()
            .is_some_and(|dialog| is_job_dialog(dialog.kind))
    {
        return;
    }
    let Some(question) = shared.question() else {
        return;
    };
    let dialog = match question {
        Question::Conflict(conflict) => conflict_dialog(
            &conflict.target.path,
            &describe(&conflict.target),
            &describe(&conflict.source),
            &conflict.target.name,
            conflict.can_append,
            conflict.can_resume,
        ),
        Question::Protected(node, why) => {
            let (question, confirm) = match why {
                Protection::ReadOnly => ("This file is read-only. Change it anyway?", "&Yes"),
                Protection::NotEmpty => {
                    ("This folder is not empty. Delete what is in it?", "&Delete")
                }
            };
            protected_dialog(&node.path, question, confirm)
        }
        Question::Failed { path, error } => failure_dialog(&path, &error),
    };
    cx.shell.set_overlay(ActiveOverlay::None);
    cx.shell.dialogs_mut().push(dialog);
}

fn close_dialogs(cx: &mut Context) {
    while cx
        .shell
        .dialogs()
        .top()
        .is_some_and(|dialog| is_job_dialog(dialog.kind))
    {
        cx.shell.dialogs_mut().pop();
    }
}

fn view_conflict_file(cx: &mut Context, shared: &SharedJob, new: bool) {
    let Some(Question::Conflict(conflict)) = shared.question() else {
        return;
    };
    let path = PathBuf::from(if new {
        conflict.source.path
    } else {
        conflict.target.path
    });
    cx.emit(Event::ViewConflictFile(path));
}

fn describe(node: &Node) -> String {
    let date = node
        .modified
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .map(|time| {
            time.to_zoned_datetime(TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default();
    format!("{:>14} bytes  {date}", node.size)
}

fn progress_view(shared: &SharedJob) -> TransferProgressView {
    let counters = &shared.counters;
    let load = |value: &AtomicU64| value.load(Ordering::Relaxed);
    let mut view = TransferProgressView::new(shared.task_id, shared.title.clone());
    view.source.clone_from(&shared.source);
    view.destination.clone_from(&shared.destination);
    view.current_item = shared.current_item();
    view.bytes_done = load(&counters.bytes_done);
    view.bytes_total = load(&counters.bytes_total);
    view.items_done = load(&counters.items_done);
    view.items_total = load(&counters.items_total);
    view.file_done = load(&counters.file_done);
    view.file_total = load(&counters.file_total);
    view.warning = shared.warning;
    view.elapsed_ms = u64::try_from(shared.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    view
}
