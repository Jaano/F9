//! Handlers for the larger panel and application commands.

#[allow(
    clippy::wildcard_imports,
    reason = "these handlers use most of the crate root"
)]
use super::*;

impl F9Runtime {
    pub(super) fn toggle_panel_from_menu(&mut self, side: PanelSide) {
        if let f9_tui::ShellEvent::ExecuteCommand(cmd) = self.cx.shell.toggle_panel_visibility(side)
        {
            self.dispatch_command(cmd);
        }
    }

    pub(super) fn open_extract_dialog(&mut self, side: PanelSide) {
        match self.panels.slot(side).virtual_panel() {
            Some(VirtualPanel::Archive(_)) => self.dispatch_command(CommandId("panel.copy")),
            Some(_) => {
                self.cx
                    .shell
                    .report_error("Error", "Select an archive in a local panel");
            }
            None => {
                if self.panels.archive_targets(&self.cx, side).is_empty() {
                    self.cx
                        .shell
                        .report_error("Error", "No supported archives selected");
                    return;
                }
                let destination = self
                    .panels
                    .opposite_dir_path(&self.cx)
                    .display()
                    .to_string();
                self.cx
                    .shell
                    .dialogs_mut()
                    .push(TuiShell::panel_input_dialog(
                        DialogKind::ExtractArchive,
                        "Extract Archive",
                        "Extract archives to:",
                        &destination,
                        "&Extract",
                    ));
            }
        }
    }

    pub(super) fn command_panel_batch_rename(&mut self) {
        let targets = self.cx.shell.active_panel_state().target_names();
        if let [name] = targets.as_slice() {
            self.open_rename_dialog(name);
        }
        if targets.len() >= 2 {
            self.panels_do(|panels, cx| panels.open_batch_rename(cx, targets));
        }
    }

    pub(super) fn command_panel_open_under_cursor(&mut self, active: PanelSide) {
        if let Some(entry) = self.cx.shell.panel(active).focused_entry().cloned() {
            if entry.is_dir {
                self.panels_do(|panels, cx| panels.change_panel_dir(cx, active, &entry.name));
            } else if !self.panels.slot(active).is_virtual() {
                if let Some(local_dir) = self.panels.slot(active).local_dir().map(Path::to_path_buf)
                {
                    let candidate = local_dir.join(entry.name.as_str());
                    if ArchiveFormat::detect_from_path(&candidate).is_some() {
                        let _ = self.open_archive_in_panel(active, &candidate);
                    }
                }
            }
        }
    }

    pub(super) fn command_panel_apply_command(&mut self, active: PanelSide) {
        if !self.panels.slot(active).is_virtual()
            && !self.cx.shell.panel(active).target_names().is_empty()
        {
            self.cx
                .shell
                .dialogs_mut()
                .push(TuiShell::panel_input_dialog(
                    DialogKind::ApplyCommand,
                    "Apply Command",
                    r#"Shell command for each item ("$1" or !.!)"#,
                    "",
                    "&Run",
                ));
        }
    }

    pub(super) fn command_panel_create_archive(&mut self) {
        let targets = self.cx.shell.active_panel_state().target_names();
        if let Some(first) = targets.first() {
            let stem = Path::new(first)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("archive");
            let default_path = self
                .panels
                .opposite_dir_path(&self.cx)
                .join(format!("{stem}.zip"))
                .display()
                .to_string();
            self.cx.shell.dialogs_mut().push(
                TuiShell::create_archive_dialog(&default_path)
                    .with_payload(DialogPayload::new(targets)),
            );
        }
    }

    pub(super) fn command_panel_view(&mut self, cmd: CommandId, active: PanelSide) {
        if self.panels_do(|panels, cx| panels.command_panel_folder_size(cx, active)) {
        } else if let Some(VirtualPanel::Tasks(session)) = self.panels.slot(active).virtual_panel()
        {
            let report = self
                .cx
                .shell
                .panel(active)
                .focused_entry()
                .and_then(|e| Some((e.name.to_string(), session.report_for_entry(&e.name)?)));
            if let Some((name, report)) = report {
                let _ = self.open_pipe_document(&name, &report, DocumentMode::Viewer);
            }
        } else if matches!(
            self.panels.slot(active).virtual_panel(),
            Some(VirtualPanel::FindResults(_))
        ) {
            let hit = self
                .cx
                .shell
                .panel(active)
                .focused_entry()
                .filter(|e| !e.is_dir && e.name != "..")
                .and_then(|e| match self.panels.slot(active).virtual_panel() {
                    Some(VirtualPanel::FindResults(session)) => {
                        session.find_hit_by_display_name(&e.name).cloned()
                    }
                    _ => None,
                });
            if let Some(hit) = hit {
                self.open_find_hit_in_document(&hit, DocumentMode::Viewer, false);
            }
        } else if self.panels.slot(active).is_virtual() {
            let focused_name = self
                .cx
                .shell
                .panel(active)
                .focused_entry()
                .filter(|e| !e.is_dir && e.name != "..")
                .map(|e| e.name.to_string());
            if let Some(name) = focused_name {
                self.open_panel_copy(active, &name, DocumentMode::Viewer);
            }
        } else if let Some(path) = self.panels.focused_file_path(&self.cx, active) {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            let ctx = self.macro_context();
            let association = match cmd.0 {
                "panel.view_raw" => None,
                "panel.view_alternate" => Some(AssociationActionKind::AlternateView),
                _ => Some(AssociationActionKind::View),
            };
            if let Some(cmd) = association.and_then(|kind| {
                match_file_association(&self.cx.associations.rules, &name, kind, &ctx)
            }) {
                self.run_shell_command_in_terminal(&cmd);
            } else if self.open_document(&path, DocumentMode::Viewer, None) {
                self.documents.set_source(active);
                self.docs(|d, cx| d.record_view_history(cx, path.display().to_string()));
            }
        }
    }

    pub(super) fn command_panel_edit(&mut self, cmd: CommandId, active: PanelSide) {
        if matches!(
            self.panels.slot(active).virtual_panel(),
            Some(VirtualPanel::FindResults(_))
        ) {
            let hit = self
                .cx
                .shell
                .panel(active)
                .focused_entry()
                .filter(|e| !e.is_dir && e.name != "..")
                .and_then(|e| match self.panels.slot(active).virtual_panel() {
                    Some(VirtualPanel::FindResults(session)) => {
                        session.find_hit_by_display_name(&e.name).cloned()
                    }
                    _ => None,
                });
            if let Some(hit) = hit {
                self.open_find_hit_in_document(&hit, DocumentMode::Editor, false);
            }
        } else if self.panels.slot(active).is_virtual()
            && !matches!(
                self.panels.slot(active).virtual_panel(),
                Some(VirtualPanel::Tasks(_))
            )
        {
            let focused_name = self
                .cx
                .shell
                .panel(active)
                .focused_entry()
                .filter(|e| !e.is_dir && e.name != "..")
                .map(|e| e.name.to_string());
            if let Some(name) = focused_name {
                self.open_panel_copy(active, &name, DocumentMode::Editor);
            }
        } else if let Some(path) = self.panels.focused_file_path(&self.cx, active) {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            let ctx = self.macro_context();
            let association = match cmd.0 {
                "panel.edit_raw" => None,
                "panel.edit_alternate" => Some(AssociationActionKind::AlternateEdit),
                _ => Some(AssociationActionKind::Edit),
            };
            if let Some(cmd) = association.and_then(|kind| {
                match_file_association(&self.cx.associations.rules, &name, kind, &ctx)
            }) {
                self.run_shell_command_in_terminal(&cmd);
            } else if self.open_document(&path, DocumentMode::Editor, None) {
                self.docs(|d, cx| d.record_view_history(cx, path.display().to_string()));
            }
        }
    }

    pub(super) fn command_doc_diff_view(&mut self, active: PanelSide, opposite: PanelSide) {
        if let Some(left_path) = self.panels.focused_file_path(&self.cx, active) {
            let right_path = self
                .panels
                .focused_file_path(&self.cx, opposite)
                .or_else(|| {
                    let opp_dir = self.panels.slot(opposite).local_dir()?;
                    let candidate = opp_dir.join(left_path.file_name()?);
                    candidate.is_file().then_some(candidate)
                });
            if let Some(right_path) = right_path {
                let _ = self.open_diff(&left_path, &right_path);
            }
        }
    }

    pub(super) fn command_panel_copy(&mut self, cmd: CommandId, active: PanelSide) {
        if cmd.0 != "panel.copy_current" {
            self.open_transfer_dialog(DialogKind::Copy, None);
            return;
        }
        let item = self
            .cx
            .shell
            .panel(active)
            .focused_entry()
            .filter(|entry| entry.name != "..")
            .map(|entry| entry.name.to_string());
        if item.is_some() {
            self.open_transfer_dialog(DialogKind::CopyCurrentItem, item);
        }
    }

    pub(super) fn command_panel_delete(&mut self, cmd: CommandId, active: PanelSide) {
        let permanent = cmd.0 == "panel.delete_permanently";
        let targets = self.cx.shell.active_panel_state().target_names();
        if targets.is_empty() {
            return;
        }
        let is_tasks = matches!(
            self.panels.slot(active).virtual_panel(),
            Some(VirtualPanel::Tasks(_))
        );
        if is_tasks {
            let message = match targets.as_slice() {
                [only] => format!("Terminate process {only}?"),
                _ => format!("Terminate {} selected processes?", targets.len()),
            };
            self.cx.shell.dialogs_mut().push(
                TuiShell::terminate_confirm_dialog(&message)
                    .with_payload(DialogPayload::new(targets)),
            );
            return;
        }
        let (kind, title, msg, confirm_label) = if permanent {
            let summary = if targets.len() == 1 {
                format!("Permanently delete '{}'?", targets[0])
            } else {
                format!("Permanently delete {} selected items?", targets.len())
            };
            (
                DialogKind::PermanentlyDelete,
                "Permanently Delete",
                summary,
                "&Delete",
            )
        } else {
            let what = if targets.len() == 1 {
                format!("'{}'", targets[0])
            } else {
                format!("{} selected items", targets.len())
            };
            let summary = if self.deletes_to_trash(active) {
                format!("Move {what} to the Trash?")
            } else {
                format!("Delete {what} permanently?")
            };
            (DialogKind::Delete, "Delete", summary, "&Delete")
        };
        self.cx.shell.dialogs_mut().push(
            TuiShell::delete_confirm_dialog(kind, title, &msg, confirm_label)
                .with_payload(DialogPayload::new(targets)),
        );
    }

    pub(super) fn command_panel_secure_wipe(&mut self, active: PanelSide) {
        if self.panels.slot(active).is_virtual() {
            self.cx.shell.report_error(
                "Error",
                "Secure wipe is supported on local filesystems only",
            );
            return;
        }
        let targets = self.cx.shell.active_panel_state().target_names();
        if targets.is_empty() {
            return;
        }
        let summary = if targets.len() == 1 {
            format!("Permanently overwrite & wipe '{}' (3 passes)?", targets[0])
        } else {
            format!(
                "Permanently overwrite & wipe {} selected items (3 passes)?",
                targets.len()
            )
        };
        self.cx.shell.dialogs_mut().push(
            TuiShell::delete_confirm_dialog(
                DialogKind::SecureWipe,
                "Secure Wipe",
                &summary,
                "&Wipe",
            )
            .with_payload(DialogPayload::new(targets)),
        );
    }

    pub(super) fn command_action_user_menu(&mut self) {
        let dir = self.panels.active_dir_path(&self.cx);
        let ranked = rank_user_menu_items(&self.cx.user_menu.items, &dir, &self.cx.location_stats);
        let items: Vec<UserMenuItem> = ranked.iter().map(|(item, _)| item.clone()).collect();
        let labels = ranked
            .iter()
            .map(|(item, count)| user_menu_row(item, *count))
            .collect();
        self.cx
            .shell
            .dialogs_mut()
            .push(TuiShell::user_menu_dialog(labels).with_payload(DialogPayload::new(items)));
    }

    pub(super) fn command_core_screen_switcher(&mut self) {
        let mut screens = vec![
            ("1. Panels".to_owned(), ScreenChoice::Panels),
            ("2. Terminal (Ctrl+O)".to_owned(), ScreenChoice::Terminal),
        ];
        if let Some(doc) = self.cx.shell.document() {
            screens.push((
                format!("3. {}: {}", doc.mode.label(), doc.title),
                ScreenChoice::Document,
            ));
        }
        if let Some(diff) = self.cx.shell.diff() {
            screens.push((
                format!("4. Diff: {} <-> {}", diff.left_title, diff.right_title),
                ScreenChoice::Diff,
            ));
        }
        if let Some(title) = self.jobs.title() {
            screens.push((format!("5. {title} in progress"), ScreenChoice::Transfer));
        }
        let labels = screens.iter().map(|(label, _)| label.clone()).collect();
        self.cx
            .shell
            .dialogs_mut()
            .push(TuiShell::screens_dialog(labels).with_payload(DialogPayload::new(screens)));
    }
}

/// Marks the hotkey of a User Menu entry for the popup list.
pub(super) fn user_menu_row(item: &UserMenuItem, count: u64) -> String {
    let hotkey = item
        .hotkey
        .map_or_else(|| "   ".to_owned(), |key| format!("&{key}  "));
    let label = item.label.replace('&', "&&");
    if count > 0 {
        format!("{hotkey}{label} ({count})")
    } else {
        format!("{hotkey}{label}")
    }
}
