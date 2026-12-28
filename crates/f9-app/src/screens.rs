use f9_core::{Covered, TerminalMove};
use f9_tui::{ActiveOverlay, FindResultsView};

use super::F9Runtime;
use super::documents::Workspace;

/// The screens hidden by the one in front.
pub(super) type Screens = f9_core::ScreenStack<Workspace, FindResultsView>;

/// A screen the F12 Screens dialog can switch to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScreenChoice {
    Panels,
    Terminal,
    Document,
    Diff,
    /// The progress dialog of a job that runs in the background.
    Transfer,
}

impl F9Runtime {
    pub(super) fn terminal_covered(&self) -> bool {
        self.cx.shell.document().is_some() || self.cx.shell.diff().is_some()
    }

    /// Hides the terminal behind a document or diff opened from it, and shows it again once
    /// nothing covers it; call after every input with the state from before the input.
    pub(super) fn sync_covered_terminal(&mut self, was_covered: bool) -> bool {
        let covered = self.terminal_covered();
        let visible = self.cx.shell.terminal_visible();
        let Some(step) = self.screens.sync_terminal(visible, was_covered, covered) else {
            return false;
        };
        self.cx
            .shell
            .set_terminal_visible(step == TerminalMove::Show);
        true
    }

    /// Moves the document and diff aside so the transcript can use the document slot.
    pub(super) fn cover_terminal_with_transcript(&mut self) {
        let work = self.documents.take_workspace(&mut self.cx);
        self.screens.cover_with_transcript(work);
        self.cx.shell.set_terminal_visible(false);
    }

    /// Brings back what the closed document covered.
    pub(super) fn reveal_covered_after_document(&mut self) {
        match self.screens.reveal() {
            Some(Covered::Transcript(work)) => {
                self.documents.restore(&mut self.cx, *work);
                self.cx.shell.set_terminal_visible(true);
            }
            Some(Covered::FindResults(view)) => {
                self.cx.shell.set_overlay(ActiveOverlay::FindResults(view));
                self.poll_background_find();
            }
            Some(Covered::Terminal) | None => {}
        }
    }
}
