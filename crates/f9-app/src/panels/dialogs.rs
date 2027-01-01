//! Panel dialogs and the commands that open them.

use std::fmt::Write as _;

#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use super::*;
use crate::PendingElevatedOp;
use crate::events::Event;
#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use crate::*;

/// Failures named one by one in the message box, which shows eight lines.
const MAX_LISTED_FAILURES: usize = 5;

#[allow(
    clippy::unused_self,
    reason = "components are called through their instance"
)]
impl Panels {
    pub(crate) fn accept_make_directory(
        &mut self,
        cx: &mut Context,
        values: &[(WidgetId, String)],
        active: PanelSide,
    ) {
        if let Some(dir_name) = values
            .iter()
            .find(|(id, _)| *id == WidgetId("dir_name"))
            .map(|(_, v)| v.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            let local_target = self.slot(active).local_dir().map(|d| d.join(&dir_name));
            if let Some(src) = self.slot(active).fork() {
                let wanted = dir_name.clone();
                self.run_task(
                    cx,
                    Lane::Change(f9_core::next_task_id()),
                    status("Creating Folder", dir_name.clone()),
                    move |_| src.session().make_directory(&wanted),
                    move |panels, cx, result| {
                        if let Some(result) = result {
                            panels.finish_make_directory(
                                cx,
                                active,
                                &dir_name,
                                local_target,
                                result,
                            );
                        }
                    },
                );
            }
        }
    }

    pub(crate) fn finish_make_directory(
        &mut self,
        cx: &mut Context,
        active: PanelSide,
        dir_name: &str,
        local_target: Option<PathBuf>,
        result: PanelResult<()>,
    ) {
        match result {
            Ok(()) => {
                cx.shell.set_status(format!("Created folder '{dir_name}'"));
                let first_component = dir_name
                    .split('/')
                    .find(|s| !s.is_empty())
                    .unwrap_or(dir_name)
                    .to_owned();
                self.refresh_panel_then(cx, active, move |panels, cx| {
                    panels.focus_panel_entry(cx, active, &first_component);
                });
            }
            Err(PanelError::PermissionDenied(_)) if !self.slot(active).is_virtual() => {
                if let Some(path) = local_target {
                    cx.emit(Event::PermissionDenied(Box::new(
                        PendingElevatedOp::Mkdir { path, mode: 0o755 },
                    )));
                }
            }
            Err(err) => {
                cx.shell
                    .report_error("Error", format!("Could not create the folder: {err}"));
            }
        }
    }

    pub(crate) fn accept_change_location(
        &mut self,
        cx: &mut Context,
        payload: &DialogPayload,
        accepted_id: WidgetId,
        values: &[(WidgetId, String)],
    ) {
        let Some(LocationContext {
            side,
            items,
            other_panel,
        }) = payload.get::<LocationContext>()
        else {
            return;
        };
        let side = *side;
        if accepted_id == WidgetId("bookmarks") {
            self.command_panel_bookmarks(cx);
            return;
        }
        let Some(chosen) = values
            .iter()
            .find(|(id, _)| *id == WidgetId("location_index"))
            .and_then(|(_, index)| index.parse::<usize>().ok())
            .and_then(|index| items.get(index))
            .cloned()
        else {
            return;
        };
        if accepted_id == WidgetId("eject") {
            let error = match &chosen {
                LocationItem::Volume { mount_point, .. } if chosen.is_ejectable() => {
                    let res = if let Some(hook) = self.overrides.eject_volume.as_ref() {
                        (hook.0)(mount_point)
                    } else {
                        eject_volume(mount_point)
                    };
                    match res {
                        Ok(()) => {
                            cx.shell.set_status(format!("Ejected volume {mount_point}"));
                            None
                        }
                        Err(err) => Some(format!("Eject {mount_point} failed: {err}")),
                    }
                }
                _ => Some("Only external volumes under /Volumes/ can be ejected".to_owned()),
            };
            self.open_change_location_dialog(cx, side);
            if let Some(error) = error {
                cx.shell.report_error("Error", error);
            }
            return;
        }
        match chosen {
            LocationItem::OtherPanel { .. } => {
                if let Some(location) = other_panel.clone() {
                    self.open_folder_location(cx, side, location);
                }
            }
            LocationItem::Home(path) => {
                self.change_local_folder(cx, side, &path.to_string_lossy());
            }
            LocationItem::Volume { mount_point, .. } => {
                self.change_local_folder(cx, side, &mount_point);
            }
            LocationItem::Bookmark(bm) => {
                if let Some(location) = FolderLocation::from_history(bm.location) {
                    self.open_folder_location(cx, side, location);
                }
            }
            LocationItem::NetFsSite(remote_site) => {
                let _ = self.connect_saved_site_on_panel(cx, side, &remote_site.name);
            }
            LocationItem::ConnectAddress => {
                self.open_connect_address_dialog(cx, side);
            }
            LocationItem::TasksPanel => {
                self.toggle_task_manager(cx, side);
            }
            LocationItem::Section(_) => {}
        }
    }

    pub(crate) fn accept_folder_bookmarks(
        &mut self,
        cx: &mut Context,
        values: &[(WidgetId, String)],
        active: PanelSide,
    ) {
        if let Some(index) = values
            .iter()
            .find(|(id, _)| *id == WidgetId("bookmark_index"))
            .and_then(|(_, value)| value.parse::<usize>().ok())
        {
            if let Some(bookmark) = cx.bookmarks.bookmarks.get(index) {
                if let Some(location) = FolderLocation::from_history(bookmark.location.clone()) {
                    self.open_folder_location(cx, active, location);
                }
            } else if let Some(current) = self.current_folder_location(active)
                && let Some(location) = current.history_value()
                && !cx
                    .bookmarks
                    .bookmarks
                    .iter()
                    .any(|b| b.location == location)
            {
                let title = current.label();
                cx.bookmarks.bookmarks.push(BookmarkEntry {
                    title: title.clone(),
                    location,
                    hotkey: None,
                });
                let _ = cx.config_store.save_bookmarks(&cx.bookmarks);
                cx.shell.set_status(format!("Bookmarked {title}"));
            }
        }
    }

    pub(crate) fn accept_group_selection(
        &mut self,
        cx: &mut Context,
        kind: DialogKind,
        values: &[(WidgetId, String)],
        active: PanelSide,
    ) {
        let select = kind == DialogKind::SelectGroup;
        let mask = values
            .iter()
            .find(|(id, _)| *id == WidgetId("mask"))
            .map(|(_, v)| v.trim().to_owned())
            .unwrap_or_default();
        let case_sensitive = values
            .iter()
            .find(|(id, _)| *id == WidgetId("case_sensitive"))
            .is_some_and(|(_, v)| v == "Checked");
        if !mask.is_empty() {
            self.last_select_mask.clone_from(&mask);
            match FileMask::parse(&mask, case_sensitive) {
                Ok(compiled) => {
                    let count = cx
                        .shell
                        .panel_mut(active)
                        .select_group(|entry| compiled.is_match(&entry.name), select);
                    let verb = if select { "Selected" } else { "Unselected" };
                    cx.shell.set_status(format!(
                        "{verb} {} matching '{mask}'",
                        count_of(count, "item")
                    ));
                }
                Err(err) => {
                    cx.shell
                        .report_error("Error", format!("Invalid mask: {err}"));
                }
            }
        }
    }

    pub(crate) fn accept_file_filter(
        &mut self,
        cx: &mut Context,
        values: &[(WidgetId, String)],
        active: PanelSide,
    ) {
        let mask = values
            .iter()
            .find(|(id, _)| *id == WidgetId("mask"))
            .map(|(_, v)| v.trim().to_owned())
            .unwrap_or_default();
        let enabled = values
            .iter()
            .find(|(id, _)| *id == WidgetId("enabled"))
            .is_none_or(|(_, v)| v != "Unchecked");
        let apply_to_dirs = values
            .iter()
            .find(|(id, _)| *id == WidgetId("apply_to_dirs"))
            .is_some_and(|(_, v)| v == "Checked");
        let case_sensitive = values
            .iter()
            .find(|(id, _)| *id == WidgetId("case_sensitive"))
            .is_some_and(|(_, v)| v == "Checked");

        if !enabled || mask.is_empty() {
            *self.panel_filter_mut(active) = None;
            self.refresh_panel(cx, active);
            cx.shell.set_status("Panel filter cleared");
        } else {
            match FileFilter::new(&mask, case_sensitive) {
                Ok(mut filter) => {
                    filter.apply_to_directories = apply_to_dirs;
                    filter.show_hidden = true;
                    *self.panel_filter_mut(active) = Some(filter);
                    self.refresh_panel(cx, active);
                    cx.shell.set_status(format!("Panel filter active: {mask}"));
                }
                Err(err) => {
                    cx.shell
                        .report_error("Error", format!("Invalid filter mask: {err}"));
                }
            }
        }
    }

    pub(crate) fn accept_terminate_process(
        &mut self,
        cx: &mut Context,
        targets: &[String],
        active: PanelSide,
        accepted_id: WidgetId,
    ) {
        let Some(VirtualPanel::Tasks(session)) = &self.slot(active).virtual_panel else {
            return;
        };
        let failures = session.terminate(targets, accepted_id.0 == "force");
        if failures.is_empty() {
            cx.shell.set_status(format!(
                "Terminate Process: completed ({})",
                count_of(targets.len(), "item")
            ));
        } else {
            let mut message = format!(
                "Could not terminate {} of {}:",
                failures.len(),
                count_of(targets.len(), "process")
            );
            for failure in failures.iter().take(MAX_LISTED_FAILURES) {
                let _ = write!(message, "\n{}: {}", failure.name, failure.error);
            }
            if failures.len() > MAX_LISTED_FAILURES {
                let _ = write!(
                    message,
                    "\n…and {} more",
                    failures.len() - MAX_LISTED_FAILURES
                );
            }
            cx.shell.report_error("Error", message);
        }
        self.refresh_panel(cx, active);
    }

    pub(crate) fn accept_verify_ssh_host_key(&mut self, cx: &mut Context, payload: &DialogPayload) {
        if let Some(HostKeyContext {
            side,
            target,
            challenge,
            skip_history,
        }) = payload.get::<HostKeyContext>().cloned()
        {
            let save_res = if let Some(kh_path) = self.overrides.known_hosts.as_deref() {
                record_known_host_in(kh_path, &challenge)
            } else {
                record_known_host(&challenge)
            };
            match save_res {
                Ok(()) => {
                    let label = target.host.clone();
                    self.history.skip_folder = skip_history;
                    let _ = self.open_netfs_target_in_panel(cx, side, &target, &label);
                    self.history.skip_folder = false;
                }
                Err(err) => {
                    cx.shell
                        .report_error("Error", format!("Failed to save SSH host key: {err}"));
                }
            }
        }
    }

    pub(crate) fn accept_ssh_passphrase(
        &mut self,
        cx: &mut Context,
        values: &[(WidgetId, String)],
        payload: &DialogPayload,
    ) {
        let Some(PassphraseContext {
            side,
            mut target,
            key,
            skip_history,
        }) = payload.get::<PassphraseContext>().cloned()
        else {
            return;
        };
        let value = |wanted: &'static str| {
            values
                .iter()
                .find(|(id, _)| *id == WidgetId(wanted))
                .map_or("", |(_, value)| value.as_str())
        };
        target.passphrases.retain(|answer| answer.key != key);
        target.passphrases.push(KeyPassphrase {
            key,
            passphrase: value("passphrase").to_owned(),
            save: value("save") == "Checked",
        });
        let label = target.host.clone();
        self.history.skip_folder = skip_history;
        let _ = self.open_netfs_target_in_panel(cx, side, &target, &label);
        self.history.skip_folder = false;
    }

    pub(crate) fn accept_create_link(
        &mut self,
        cx: &mut Context,
        values: &[(WidgetId, String)],
        targets: &[String],
        active: PanelSide,
        opposite: PanelSide,
    ) {
        let (Some(src), Some(target)) = (self.slot(active).fork(), targets.first()) else {
            return;
        };
        let dst = self.slot(opposite).fork();
        let link_name = values
            .iter()
            .find(|(id, _)| *id == WidgetId("link_name"))
            .map_or("link", |(_, v)| v.as_str())
            .to_owned();
        let kind = match values
            .iter()
            .find(|(id, _)| *id == WidgetId("link_type"))
            .map(|(_, v)| v.as_str())
        {
            Some("Absolute Symlink") => LinkType::SymlinkAbsolute,
            Some("Hard Link") => LinkType::HardLink,
            Some("macOS Finder Alias") => LinkType::MacAlias,
            _ => LinkType::SymlinkRelative,
        };
        let target = target.clone();
        let (wanted, name) = (target.clone(), link_name.clone());
        self.run_task(
            cx,
            Lane::Change(f9_core::next_task_id()),
            status("Creating Link", link_name.clone()),
            move |_| match dst {
                Some(dst) => FileOperations::execute_cross_panel_link(
                    src.session(),
                    dst.session(),
                    &wanted,
                    &name,
                    kind,
                ),
                None => src.session().create_link(&wanted, &name, kind),
            },
            move |panels, cx, result| {
                if let Some(result) = result {
                    panels.finish_create_link(
                        cx, active, opposite, &target, &link_name, kind, result,
                    );
                }
            },
        );
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the values one finished step carries"
    )]
    pub(crate) fn finish_create_link(
        &mut self,
        cx: &mut Context,
        active: PanelSide,
        opposite: PanelSide,
        target: &str,
        link_name: &str,
        kind: LinkType,
        res: PanelResult<()>,
    ) {
        match res {
            Ok(()) => {
                cx.shell.set_status(format!("Created link '{link_name}'"));
            }
            Err(PanelError::PermissionDenied(_))
                if !self.slot(active).is_virtual()
                    && !self.slot(opposite).is_virtual()
                    && matches!(
                        kind,
                        LinkType::SymlinkRelative | LinkType::SymlinkAbsolute | LinkType::HardLink
                    ) =>
            {
                if let Some(src_dir) = self.slot(active).local_dir().map(Path::to_path_buf) {
                    let dst_dir = self
                        .slot(opposite)
                        .local_dir()
                        .map_or_else(|| src_dir.clone(), Path::to_path_buf);
                    let link_path = if Path::new(link_name).is_absolute() {
                        PathBuf::from(link_name)
                    } else {
                        dst_dir.join(link_name)
                    };
                    let target_path = src_dir.join(target);
                    cx.emit(Event::PermissionDenied(Box::new(
                        PendingElevatedOp::CreateLink {
                            target: target_path,
                            link_path,
                            hard_link: kind == LinkType::HardLink,
                        },
                    )));
                }
            }
            Err(err) => {
                cx.shell
                    .report_error("Error", format!("Create Link failed: {err}"));
            }
        }
        self.refresh_panel(cx, active);
        self.refresh_panel(cx, opposite);
    }

    pub(crate) fn command_panel_file_filter(&mut self, cx: &mut Context, active: PanelSide) {
        let (mask, apply_dirs, case_sensitive) = match self.panel_filter(active) {
            Some(filter) => (
                filter.mask.raw().to_owned(),
                filter.apply_to_directories,
                filter.mask.case_sensitive(),
            ),
            None => (String::new(), false, false),
        };
        cx.shell.dialogs_mut().push(TuiShell::file_filter_dialog(
            &mask,
            apply_dirs,
            case_sensitive,
            true,
        ));
    }

    pub(crate) fn command_panel_bookmarks(&mut self, cx: &mut Context) {
        let mut entries: Vec<String> = cx
            .bookmarks
            .bookmarks
            .iter()
            .map(|b| {
                let hk = b
                    .hotkey
                    .map_or_else(|| "   ".to_owned(), |c| format!("[{c}] "));
                let label = FolderLocation::from_history(b.location.clone())
                    .map_or_else(|| b.location.clone(), |location| location.label());
                if b.title == label {
                    format!("{hk}{label}")
                } else {
                    format!("{hk}{} -> {label}", b.title)
                }
            })
            .collect();
        entries.push("+ Add Current Folder to Bookmarks".to_owned());
        cx.shell
            .dialogs_mut()
            .push(TuiShell::bookmarks_dialog(entries));
    }

    pub(crate) fn command_panel_create_link(
        &mut self,
        cx: &mut Context,
        active: PanelSide,
        opposite: PanelSide,
    ) {
        if let Some(target) = cx.shell.active_panel_state().target_names().first() {
            let caps = match (
                self.slot(active).as_session(),
                self.slot(opposite).as_session(),
            ) {
                (Some(src), Some(dst)) => {
                    if src.server_key() == dst.server_key() {
                        src.capabilities().links
                    } else {
                        f9_contracts::LinkCapabilities::default()
                    }
                }
                (Some(src), None) => src.capabilities().links,
                _ => f9_contracts::LinkCapabilities::all_local(),
            };
            cx.shell.dialogs_mut().push(TuiShell::create_link_dialog(
                target,
                &format!("{target}.link"),
                caps,
            ));
        }
    }

    pub(crate) fn command_panel_compare_folders(&mut self, cx: &mut Context) {
        let cmp = compare_folders(
            &cx.shell.panel(PanelSide::Left).visible_entries,
            &cx.shell.panel(PanelSide::Right).visible_entries,
            CompareOptions::default(),
        );
        cx.shell
            .panel_mut(PanelSide::Left)
            .save_selection_snapshot();
        cx.shell
            .panel_mut(PanelSide::Right)
            .save_selection_snapshot();
        cx.shell.panel_mut(PanelSide::Left).selected = cmp.left_select.into_iter().collect();
        cx.shell.panel_mut(PanelSide::Right).selected = cmp.right_select.into_iter().collect();
        for side in [PanelSide::Left, PanelSide::Right] {
            let panel = cx.shell.panel_mut(side);
            if panel.selected_first {
                panel.relayout_sort();
            }
        }
        cx.shell.set_status(format!(
            "Compare: {} identical, L:{} R:{} differing",
            cmp.identical_count,
            cx.shell.panel(PanelSide::Left).selected.len(),
            cx.shell.panel(PanelSide::Right).selected.len()
        ));
    }

    /// Returns false when `cmd` is not a selection, path insertion or clipboard command.
    pub(crate) fn dispatch_selection_command(&mut self, cx: &mut Context, cmd: CommandId) -> bool {
        let active = cx.shell.active_panel();
        match cmd.0 {
            "panel.select_group" => {
                let mask = self.last_select_mask.clone();
                cx.shell
                    .dialogs_mut()
                    .push(TuiShell::group_selection_dialog(true, &mask));
            }
            "panel.unselect_group" => {
                let mask = self.last_select_mask.clone();
                cx.shell
                    .dialogs_mut()
                    .push(TuiShell::group_selection_dialog(false, &mask));
            }
            "panel.file_filter" => self.command_panel_file_filter(cx, active),
            "panel.insert_full_path" => {
                if let Some(full_path) = self.focused_full_path_string(cx, active) {
                    cx.shell.command_line_mut().insert_filename(&full_path);
                }
            }
            "panel.insert_left_path" => {
                let dir = self.panel_dir_string(cx, PanelSide::Left);
                cx.shell.command_line_mut().insert_filename(&dir);
            }
            "panel.insert_right_path" => {
                let dir = self.panel_dir_string(cx, PanelSide::Right);
                cx.shell.command_line_mut().insert_filename(&dir);
            }
            "panel.copy_names" => {
                let names = cx.shell.panel(active).target_names();
                if !names.is_empty() {
                    let count = names.len();
                    cx.set_clipboard_text(names.join("\n"));
                    cx.shell
                        .set_status(format!("Copied {} to clipboard", count_of(count, "name")));
                }
            }
            "panel.copy_paths" => {
                let paths = self.selected_or_focused_full_path_strings(cx, active);
                if !paths.is_empty() {
                    let count = paths.len();
                    cx.set_clipboard_text(paths.join("\n"));
                    cx.shell
                        .set_status(format!("Copied {} to clipboard", count_of(count, "path")));
                }
            }
            "panel.copy_focused_path" => {
                if let Some(path) = self.focused_full_path_string(cx, active) {
                    cx.shell.set_status(format!("Copied path: {path}"));
                    cx.set_clipboard_text(path);
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn open_change_location_dialog(&mut self, cx: &mut Context, side: PanelSide) {
        let other_panel = self.current_folder_location(side.opposite());
        let other_label = other_panel.as_ref().map(|location| match location {
            FolderLocation::Local(path) => path.clone(),
            remote => format!("{{{}}}", remote.label()),
        });
        let items =
            build_change_location_menu(other_label, &cx.bookmarks.bookmarks, &cx.sites.sites);
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let labels = location_menu_labels(&items, home.as_deref());
        let separators = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| matches!(item, LocationItem::Section(_)).then_some(index))
            .collect();
        let x = cx.shell.panel_menu_x(side);
        cx.shell.dialogs_mut().push(
            TuiShell::change_location_dialog(labels, separators, x).with_payload(
                DialogPayload::new(LocationContext {
                    side,
                    items,
                    other_panel,
                }),
            ),
        );
    }
}
