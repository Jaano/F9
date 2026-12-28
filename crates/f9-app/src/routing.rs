//! Passes what one component says on to whoever it concerns.

use f9_tui::{ActiveOverlay, DocumentMode, FindResultsView, PanelSide};

use crate::context::Context;
use crate::documents::{AfterSave, Copy, Documents, EditOrigin, SaveDefaults};
use crate::events::{Event, Purpose};
use crate::staging::Staging;
use crate::{F9Runtime, VirtualPanel};

impl F9Runtime {
    /// Calls the documents component and passes on what it says.
    pub(crate) fn docs<R>(&mut self, call: impl FnOnce(&mut Documents, &mut Context) -> R) -> R {
        let result = call(&mut self.documents, &mut self.cx);
        self.dispatch_events();
        result
    }

    pub(crate) fn dispatch_events(&mut self) {
        while let Some(event) = self.cx.events.pop_front() {
            self.apply_event(event);
        }
    }

    #[allow(clippy::too_many_lines, reason = "one arm for each event")]
    fn apply_event(&mut self, event: Event) {
        match event {
            Event::PermissionDenied(op) => self.handle_permission_denied(*op),
            Event::ElevateListing(request) => self.with_elevated_client(move |rt, client| {
                rt.panels_do(|panels, cx| panels.finish_elevated_listing(cx, *request, client));
            }),
            Event::RunAssociation(name) => self.execute_association(&name),
            Event::LocatedInPanels => self.leave_located_editor(),
            Event::DocumentClosed => self.reveal_covered_after_document(),
            Event::RefreshPanels => {
                self.refresh_panel(PanelSide::Left);
                self.refresh_panel(PanelSide::Right);
            }
            Event::Saved { then, saved } => match then {
                AfterSave::Locate if saved => self.locate_editor_file(),
                AfterSave::Quit if saved => self.save_other_edits(),
                AfterSave::Quit => self.abandon_quit(),
                AfterSave::Locate | AfterSave::Nothing => {}
            },
            Event::UploadEnded { staging, saved } => {
                for work in self.screens.hidden_work_mut() {
                    work.settle_upload(&staging, saved);
                }
            }
            Event::HiddenSaved { results, mut error } => {
                for (staging, result) in results {
                    let saved = result.is_ok();
                    if !self.documents.settle_shown(&mut self.cx, &staging, saved) {
                        for work in self.screens.hidden_work_mut() {
                            work.settle_upload(&staging, saved);
                        }
                    }
                    error = error.or(result.err());
                }
                self.finish_saving_all(error);
            }
            Event::SaveAs { close } => {
                let defaults = self.save_defaults();
                self.docs(|documents, cx| documents.open_editor_save_as(cx, close, &defaults));
            }
            Event::Peek => {
                let terminal = self.screens.returns_to_terminal();
                self.cx.shell.start_peek(terminal);
                self.cx.shell.render();
            }
            Event::ViewAdjacent { forward } => {
                let folder = self.documents.source().and_then(|side| {
                    let slot = self.panels.slot(side);
                    slot.local_dir()
                        .filter(|_| !slot.is_virtual())
                        .map(std::path::Path::to_path_buf)
                });
                self.docs(|documents, cx| documents.view_adjacent(cx, forward, folder.as_deref()));
            }
            Event::LocateEdited => self.locate_editor_file(),
            Event::LocateViewed => self.locate_viewed_file(),
            Event::Fetched { staging, purpose } => self.open_fetched(staging, *purpose),
            Event::QuitRequested => self.quit_now(),
            Event::ForgetCoveredTerminal => self.screens.forget_terminal(),
            Event::CommandLeftShellIn { side, from, to } => {
                let slot = self.panels.slot(side);
                if !slot.is_virtual()
                    && slot.local_dir() == Some(from.as_path())
                    && to != from
                    && to.is_dir()
                {
                    self.panels_do(|panels, cx| {
                        panels.change_local_folder(cx, side, &to.to_string_lossy());
                    });
                }
            }
            Event::ShellEnteredFolder(dir) => {
                let side = self.cx.shell.active_panel();
                let slot = self.panels.slot(side);
                if !slot.is_virtual() && slot.local_dir() != Some(dir.as_path()) && dir.is_dir() {
                    self.panels_do(|panels, cx| {
                        panels.change_local_folder(cx, side, &dir.to_string_lossy());
                    });
                }
            }
            Event::OpenTranscript { edit } => self.open_terminal_transcript(edit),
            Event::JobFinished { title, outcome } => {
                self.finish_job(&title, *outcome);
                self.quit_if_waiting_for_job();
            }
            Event::ViewConflictFile(path) => {
                // Remote files and archive entries have no local path to open.
                if !path.is_file() || !self.open_document(&path, DocumentMode::Viewer, None) {
                    self.cx
                        .shell
                        .set_status("This file cannot be viewed from here");
                }
            }
            Event::ForgetFindResults => self.screens.forget_find_results(),
            Event::NewSearch => self.open_find_dialog(None),
            Event::GoToHit(hit) => {
                self.navigate_to_find_hit(self.cx.shell.active_panel(), &hit);
            }
            Event::OpenHit { hit, mode } => self.open_find_hit_in_document(&hit, mode, true),
            Event::ResultsToPanel(session) => {
                let side = self.cx.shell.active_panel();
                self.panels_do(|panels, cx| {
                    panels.enter_virtual_panel(cx, side, VirtualPanel::FindResults(*session), None);
                });
            }
        }
    }

    /// What the Editor offers as a name for text that has none.
    pub(crate) fn save_defaults(&self) -> SaveDefaults {
        SaveDefaults {
            folder: self.panels.active_dir_path(&self.cx),
            transcript: self.screens.transcript_open(),
        }
    }

    /// Opens a fetched file, unless the user has moved on in the meantime.
    fn open_fetched(&mut self, staging: Option<Staging>, purpose: Purpose) {
        let covered = self.cx.shell.document().is_some();
        match purpose {
            Purpose::PanelFile {
                side,
                folder,
                name,
                mode,
                copy_of,
            } => {
                let moved = covered
                    || self
                        .panels
                        .slot(side)
                        .as_session()
                        .is_none_or(|session| session.info().cur_dir != folder);
                if let Some(staging) = staging.filter(|_| !moved) {
                    let copy = Copy {
                        staging,
                        file: name,
                        mode,
                        line: None,
                        copy_of,
                        temporary: mode != DocumentMode::Editor,
                    };
                    self.docs(|documents, cx| documents.open_copy(cx, copy));
                }
            }
            Purpose::FoundFile {
                file,
                mode,
                line,
                copy_of,
                results,
            } => {
                let opened = staging.filter(|_| !covered).is_some_and(|staging| {
                    let copy = Copy {
                        staging,
                        file,
                        mode,
                        line,
                        copy_of,
                        temporary: false,
                    };
                    self.docs(|documents, cx| documents.open_copy(cx, copy))
                });
                self.return_to_results(results, opened);
            }
        }
        self.cx.redraw();
    }

    /// Keeps the results for when the opened document closes, or shows them again.
    pub(crate) fn return_to_results(&mut self, results: Option<FindResultsView>, opened: bool) {
        let Some(results) = results else {
            return;
        };
        if opened {
            self.screens.cover_find_results(results);
        } else {
            self.cx
                .shell
                .set_overlay(ActiveOverlay::FindResults(results));
        }
    }

    /// Shows the edited file in the panel it came from and leaves the editor.
    pub(crate) fn locate_editor_file(&mut self) {
        let side = self.cx.shell.active_panel();
        match self.documents.edit_origin() {
            Some(EditOrigin::Remote { side, name }) => {
                self.cx.shell.set_active_panel(side);
                self.panels_do(|panels, cx| panels.focus_panel_entry(cx, side, &name));
            }
            Some(EditOrigin::Archive { name }) => {
                self.panels_do(|panels, cx| panels.focus_panel_entry(cx, side, &name));
            }
            Some(EditOrigin::Local(path)) => {
                if !path.is_file() {
                    return;
                }
                let (Some(parent), Some(name)) = (
                    path.parent(),
                    path.file_name().and_then(|name| name.to_str()),
                ) else {
                    return;
                };
                let name = name.to_owned();
                self.panels_do(|panels, cx| {
                    panels.change_local_folder_then(
                        cx,
                        side,
                        &parent.to_string_lossy(),
                        move |panels, cx, ok| {
                            if ok {
                                panels.focus_panel_entry(cx, side, &name);
                                cx.emit(Event::LocatedInPanels);
                            }
                        },
                    );
                });
                return;
            }
            None => return,
        }
        self.leave_located_editor();
    }

    fn leave_located_editor(&mut self) {
        self.screens.forget_find_results();
        self.docs(Documents::close_editor_document);
        self.show_panels_from_terminal();
    }

    /// Puts the active panel's cursor on the viewed file; temporary copies stay put.
    fn locate_viewed_file(&mut self) {
        let Some(path) = self.documents.viewed_path() else {
            return;
        };
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let folder = folder.to_string_lossy().into_owned();
        let name = name.to_string_lossy().into_owned();
        let side = self.cx.shell.active_panel();
        self.panels_do(|panels, cx| {
            panels.change_local_folder_then(cx, side, &folder, move |panels, cx, ok| {
                if ok {
                    panels.focus_panel_entry(cx, side, &name);
                    cx.shell.set_status(format!("Located {name}"));
                }
            });
        });
    }
}
