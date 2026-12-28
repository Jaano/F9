//! The one place that decides whether F9 may quit, for every way of asking to.

use super::HostCall;
use super::documents::{AfterSave, Workspace};
use super::{F9Runtime, UiAction};
use f9_tui::{ActiveOverlay, Button, Dialog, DialogKind, Rect, TuiShell, WidgetId, WidgetKind};

#[derive(Debug, Default)]
pub(super) struct QuitState {
    /// Nothing more is to be asked; the app may terminate.
    confirmed: bool,
    /// The user chose to lose the unsaved edits.
    discard: bool,
    /// The running job was cancelled and F9 quits once it has stopped.
    after_job: bool,
}

impl F9Runtime {
    /// Quits without asking, as `exit f9` does.
    pub(super) fn quit_now(&mut self) {
        self.quit.confirmed = true;
        self.cx.queue_host_call(HostCall::UiAction(UiAction::Quit));
    }

    /// For the Quit command, which asks even when nothing would be lost.
    pub(super) fn ask_to_quit(&mut self) {
        if self.nothing_to_ask() {
            let dialog = TuiShell::delete_confirm_dialog(
                DialogKind::Quit,
                "Quit F9",
                "Do you want to quit F9?",
                "&Quit",
            );
            self.cx.shell.dialogs_mut().push(dialog);
            self.show_question();
        }
    }

    /// Whether the app may terminate now. Otherwise the user is asked what would be lost,
    /// and F9 quits by itself once that is settled.
    pub fn request_quit(&mut self) -> bool {
        let settled = self.nothing_to_ask();
        if settled && self.cx.settings.system.auto_save_setup {
            self.save_setup();
        }
        settled
    }

    fn nothing_to_ask(&mut self) -> bool {
        if self.quit.confirmed {
            return true;
        }
        if !self.quit.discard && self.has_unsaved_edits() {
            self.ask_about_unsaved_edits();
        } else if self.jobs.is_running() {
            self.ask_about_running_job();
        } else {
            return true;
        }
        self.show_question();
        false
    }

    fn show_question(&mut self) {
        // An overlay would take the keys meant for the question.
        self.cx.shell.set_overlay(ActiveOverlay::None);
        self.cx.shell.render();
        self.cx.sync_dirty_cache();
    }

    /// Modified documents, including hidden ones, and merged compared files.
    fn has_unsaved_edits(&self) -> bool {
        self.documents.has_unsaved(&self.cx)
            || self.screens.hidden_work().any(Workspace::is_modified)
    }

    fn asked(&self, kind: DialogKind) -> bool {
        self.cx
            .shell
            .dialogs()
            .top()
            .is_some_and(|dialog| dialog.kind == kind)
    }

    fn ask_about_unsaved_edits(&mut self) {
        if self.asked(DialogKind::QuitUnsaved) {
            return;
        }
        let mut dialog = Dialog::new("Quit F9", 64, 8).with_kind(DialogKind::QuitUnsaved);
        dialog.add_widget(
            WidgetId("prompt"),
            Rect::new(1, 1, 60, 1),
            WidgetKind::Label("There are unsaved changes. Save them before quitting?".into()),
        );
        dialog.add_widget(
            WidgetId("save"),
            Rect::new(8, 4, 12, 1),
            WidgetKind::Button(Button::new("&Save").default_button()),
        );
        dialog.add_widget(
            WidgetId("discard"),
            Rect::new(23, 4, 15, 1),
            WidgetKind::Button(Button::new("&Don't Save")),
        );
        dialog.add_widget(
            WidgetId("cancel"),
            Rect::new(42, 4, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        self.cx.shell.dialogs_mut().push(dialog);
    }

    fn ask_about_running_job(&mut self) {
        if self.asked(DialogKind::Quit) {
            return;
        }
        let mut dialog = TuiShell::delete_confirm_dialog(
            DialogKind::Quit,
            "Quit F9",
            "File operations are still running. Cancel them and quit?",
            "&Quit",
        );
        dialog.warning_style = true;
        self.cx.shell.dialogs_mut().push(dialog);
    }

    /// Goes on quitting after a question was answered.
    fn continue_quit(&mut self) {
        if self.nothing_to_ask() {
            self.quit_now();
        }
    }

    pub(super) fn accept_quit_unsaved(&mut self, accepted_id: WidgetId) {
        match accepted_id.0 {
            "save" => self.save_all_edits(),
            "discard" => {
                self.quit.discard = true;
                self.continue_quit();
            }
            _ => self.quit.discard = false,
        }
    }

    pub(super) fn accept_quit_with_job(&mut self) {
        if self.jobs.cancel() {
            self.quit.after_job = true;
        } else {
            self.continue_quit();
        }
    }

    pub(super) fn cancel_quit(&mut self) {
        self.quit.discard = false;
    }

    /// Use when a job has finished.
    pub(super) fn quit_if_waiting_for_job(&mut self) {
        if std::mem::take(&mut self.quit.after_job) {
            self.quit_now();
        }
    }

    /// Saves every edit and then quits; the reason is on screen when something was not saved.
    fn save_all_edits(&mut self) {
        if self.cx.shell.document().is_some_and(|doc| doc.modified) {
            self.docs(|documents, cx| documents.save_editor_then(cx, false, AfterSave::Quit));
        } else {
            self.save_other_edits();
        }
    }

    /// Use once the shown document is saved.
    pub(super) fn save_other_edits(&mut self) {
        if self.documents.compare_modified() {
            self.docs(super::documents::Documents::save_merged);
            if self.documents.compare_modified() {
                self.abandon_quit();
                return;
            }
        }
        let mut error = None;
        let mut uploads = Vec::new();
        for work in self.screens.hidden_work_mut() {
            if work.is_modified() {
                match self.documents.save_hidden(work) {
                    Ok(upload) => uploads.extend(upload),
                    Err(reason) => {
                        error = Some(reason);
                        break;
                    }
                }
            }
        }
        if uploads.is_empty() {
            self.finish_saving_all(error);
        } else {
            self.docs(|documents, cx| documents.upload_hidden(cx, uploads, error));
        }
    }

    pub(super) fn finish_saving_all(&mut self, error: Option<String>) {
        if let Some(error) = error {
            self.cx.shell.report_error("Save Failed", error);
            self.abandon_quit();
        } else {
            self.continue_quit();
        }
    }

    /// Use when an edit that was to be saved before quitting could not be.
    pub(super) fn abandon_quit(&mut self) {
        self.quit.discard = false;
    }
}
