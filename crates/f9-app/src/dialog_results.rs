//! What each dialog does when the user accepts it.

use super::background::{Lane, StopWhenCancelled, status};
use super::documents::{AfterSave, Documents};
use super::jobs::Jobs;
#[allow(
    clippy::wildcard_imports,
    reason = "these handlers use most of the crate root"
)]
use super::*;
use crate::commands::user_menu_row;

impl F9Runtime {
    pub(super) fn accept_apply_command(
        &mut self,
        values: &[(WidgetId, String)],
        targets: &[String],
        active: PanelSide,
    ) {
        let src_slot = self.panels.slot(active);
        if let Some(command) = panels::input_value(values).filter(|text| !text.trim().is_empty()) {
            if let Some(dir) = src_slot.local_dir().filter(|_| !src_slot.is_virtual()) {
                if let Some(line) = panels::apply_shell_line(dir, command, targets) {
                    self.run_shell_command_in_terminal(&line);
                }
            }
        }
    }

    pub(super) fn accept_editor_close(&mut self, kind: DialogKind, accepted_id: WidgetId) {
        let locate = kind == DialogKind::LocateEditedFile;
        match accepted_id.0 {
            "save" => {
                let then = if locate {
                    AfterSave::Locate
                } else {
                    AfterSave::Nothing
                };
                self.docs(|documents, cx| documents.save_editor_then(cx, !locate, then));
            }
            "discard" if locate => self.locate_editor_file(),
            "discard" => self.docs(Documents::close_editor_document),
            _ => {}
        }
    }

    pub(super) fn accept_create_archive(
        &mut self,
        values: &[(WidgetId, String)],
        targets: Vec<String>,
    ) {
        let archive_targets = targets;
        if let Some(raw_path) = values
            .iter()
            .find(|(id, _)| *id == WidgetId("archive_path"))
            .map(|(_, v)| v.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            let fmt_label = values
                .iter()
                .find(|(id, _)| *id == WidgetId("format"))
                .map_or("ZIP (.zip)", |(_, v)| v.as_str());
            let (format, ext) = if fmt_label.contains(".tar.gz") {
                (ArchiveFormat::TarGz, ".tar.gz")
            } else if fmt_label.contains(".tar.zst") {
                (ArchiveFormat::TarZst, ".tar.zst")
            } else if fmt_label.contains(".tar") {
                (ArchiveFormat::Tar, ".tar")
            } else if fmt_label.contains(".7z") {
                (ArchiveFormat::SevenZ, ".7z")
            } else {
                (ArchiveFormat::Zip, ".zip")
            };
            let adjusted = adjust_archive_extension(&raw_path, ext);
            let out_archive = PathBuf::from(&adjusted);
            let src_dir = self.panels.active_dir_path(&self.cx);
            let side = self.cx.shell.active_panel();
            self.run_task(
                Lane::Change(f9_core::next_task_id()),
                status("Creating Archive", out_archive.display().to_string()),
                move |context| {
                    let observer = StopWhenCancelled(context.cancel.clone());
                    f9_mod_arc::create_archive(
                        &out_archive,
                        format,
                        &src_dir,
                        &archive_targets,
                        Some(&observer),
                    )
                    .map(|()| out_archive)
                },
                move |rt, result| {
                    match result {
                        Some(Ok(created)) => {
                            rt.cx
                                .shell
                                .set_status(format!("Created archive {}", created.display()));
                        }
                        Some(Err(err)) => rt
                            .cx
                            .shell
                            .report_error("Error", format!("Archive create failed: {err}")),
                        None => {}
                    }
                    rt.refresh_panel(side);
                    rt.refresh_panel(side.opposite());
                },
            );
        }
    }

    pub(super) fn accept_user_menu(
        &mut self,
        payload: &DialogPayload,
        values: &[(WidgetId, String)],
    ) {
        let chosen = values
            .iter()
            .find(|(id, _)| *id == WidgetId("item_index"))
            .and_then(|(_, index)| index.parse::<usize>().ok())
            .and_then(|index| payload.get::<Vec<UserMenuItem>>()?.get(index).cloned());
        if let Some(item) = chosen {
            let ctx = self.macro_context();
            if let Some(action) = resolve_user_menu_item(&item, &ctx, &mut self.cx.location_stats) {
                match action {
                    UserMenuAction::RunF9Command(cmd_id) => {
                        self.dispatch_dynamic_command(&cmd_id);
                    }
                    UserMenuAction::RunShellCommand(shell_cmd) => {
                        self.run_shell_command_in_terminal(&shell_cmd);
                    }
                    UserMenuAction::OpenSubmenu(children) => {
                        let labels = children.iter().map(|c| user_menu_row(c, 0)).collect();
                        self.cx.shell.dialogs_mut().push(
                            TuiShell::user_menu_dialog(labels)
                                .with_payload(DialogPayload::new(children)),
                        );
                    }
                }
            }
        }
    }

    pub(super) fn accept_open_with(
        &mut self,
        payload: &DialogPayload,
        values: &[(WidgetId, String)],
    ) {
        let selected = values
            .iter()
            .find(|(id, _)| *id == WidgetId("items"))
            .map(|(_, v)| v.as_str());
        let context = payload.get::<OpenWithContext>();
        if let (Some(choice), Some(OpenWithContext { apps, targets })) = (selected, context) {
            if choice == "Reveal in Finder" {
                self.cx.queue_host_call(HostCall::Reveal(targets.clone()));
            } else if choice == "Choose Custom Application..." {
                self.cx.outbox.choose_application_for(targets.clone());
            } else if let Some(app) = apps.iter().find(|a| choice.starts_with(&a.display_name)) {
                self.cx.queue_host_call(HostCall::OpenWith {
                    app: app.bundle_path.clone(),
                    files: targets.clone(),
                });
            }
        }
    }

    pub(super) fn accept_folder_history(
        &mut self,
        values: &[(WidgetId, String)],
        active: PanelSide,
        opposite: PanelSide,
    ) {
        if let Some(index) = values
            .iter()
            .find(|(id, _)| *id == WidgetId("history_index"))
            .and_then(|(_, value)| value.parse::<usize>().ok())
        {
            let mode = values
                .iter()
                .find(|(id, _)| *id == WidgetId("history_mode"))
                .map_or("", |(_, mode)| mode.as_str());
            match mode {
                "command_line" => {
                    if let Some(path) = self.panels.folder_history_label(index) {
                        if self.cx.shell.terminal_visible() {
                            self.request_terminal_paste(&path);
                        } else {
                            self.cx.shell.command_line_mut().set_input(path);
                        }
                    }
                }
                "opposite" => self
                    .panels_do(|panels, cx| panels.open_folder_history_entry(cx, opposite, index)),
                "no_record" => {
                    self.panels_do(|panels, cx| {
                        panels.open_unrecorded_history_entry(cx, active, index);
                    });
                }
                _ => {
                    self.panels_do(|panels, cx| {
                        panels.open_folder_history_entry(cx, active, index);
                    });
                }
            }
            if mode != "command_line" && self.cx.shell.terminal_visible() {
                self.show_panels_from_terminal();
            }
        }
    }

    pub(super) fn accept_screens(
        &mut self,
        payload: &DialogPayload,
        values: &[(WidgetId, String)],
    ) {
        let choice = values
            .iter()
            .find(|(id, _)| *id == WidgetId("items"))
            .and_then(|(_, label)| {
                payload
                    .get::<Vec<(String, ScreenChoice)>>()?
                    .iter()
                    .find(|(choice_label, _)| choice_label == label)
                    .map(|(_, choice)| *choice)
            });
        if choice != Some(ScreenChoice::Transfer) {
            self.screens.forget_terminal();
        }
        match choice {
            Some(ScreenChoice::Panels) => {
                if self.screens.transcript_open() {
                    self.close_terminal_transcript_for_panels();
                } else {
                    self.cx.shell.set_terminal_visible(false);
                    self.documents.discard_document(&mut self.cx);
                    self.documents.close_compare(&mut self.cx);
                }
            }
            Some(ScreenChoice::Terminal) => {
                self.show_terminal();
                self.poll_background_find();
                self.poll_terminal_frame();
            }
            Some(ScreenChoice::Document) => {
                self.cx.shell.set_terminal_visible(false);
                self.documents.close_compare(&mut self.cx);
            }
            Some(ScreenChoice::Diff) => {
                self.cx.shell.set_terminal_visible(false);
            }
            Some(ScreenChoice::Transfer) => {
                self.jobs_do(Jobs::show);
            }
            None => {}
        }
    }

    pub(super) fn accept_go_to(&mut self, values: &[(WidgetId, String)]) {
        if let Some(raw_target) = values
            .iter()
            .find(|(id, _)| *id == WidgetId("target"))
            .map(|(_, v)| v.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            self.docs(|d, cx| d.execute_document_goto(cx, &raw_target));
        }
    }

    pub(super) fn accept_command_history(&mut self, values: &[(WidgetId, String)]) {
        if let Some((_, val)) = values.iter().find(|(id, _)| *id == WidgetId("items")) {
            if self.cx.shell.terminal_visible() {
                self.request_terminal_paste(val);
            } else {
                self.cx.shell.command_line_mut().set_input(val.clone());
            }
        }
    }

    pub(super) fn accept_view_edit_history(&mut self, values: &[(WidgetId, String)]) {
        if let Some((_, val)) = values.iter().find(|(id, _)| *id == WidgetId("items")) {
            let p = PathBuf::from(val);
            if p.is_file() {
                let _ = self.open_document(&p, DocumentMode::Viewer, None);
            }
        }
    }
}
