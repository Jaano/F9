//! The Copy, Move and Rename dialogs, and the job each of them starts.

use f9_core::{
    ExistingPolicy, JobReport, Node, NodeKind, TransferItem, TransferOptions, TransferRoute,
    run_transfer,
};
use f9_mod_netfs::NetFsBackend;
use f9_tui::{
    CopyDialogSpec, EXISTING_CHOICES, SYMLINK_CHOICES, copy_dialog, focus_filter, set_destination,
    shorten_middle,
};

use super::background::{Lane, status};
use super::jobs::{Elevation, FollowUp, JobOutcome, JobResult};
use super::staging::Staging;
use super::transfer_route::{End, PanelRoute, join, local_node, remote_list, remove_remote};
#[allow(
    clippy::wildcard_imports,
    reason = "these handlers use most of the crate root"
)]
use super::*;
use f9_core::SharedJob;

const HISTORY_LIMIT: usize = 20;
const EXISTING_POLICIES: [ExistingPolicy; 7] = [
    ExistingPolicy::Ask,
    ExistingPolicy::Overwrite,
    ExistingPolicy::Skip,
    ExistingPolicy::Rename,
    ExistingPolicy::Append,
    ExistingPolicy::Resume,
    ExistingPolicy::Newer,
];

/// Where the selected names are.
enum PlanSource {
    Local(PathBuf),
    Remote(Arc<dyn NetFsBackend>, String),
    Archive(ArchiveSession),
    Results(FindResultsPanelSession),
}

#[derive(Clone)]
enum DestinationEnd {
    Local,
    Remote(Arc<dyn NetFsBackend>),
    Archive(ArchiveSession),
}

#[derive(Clone)]
struct Destination {
    end: DestinationEnd,
    /// A local or remote path, or a path below the shown folder of an archive.
    path: String,
    /// The text ended with `/`, so the items go inside.
    folder: bool,
}

struct TransferPlan {
    source: PlanSource,
    names: Vec<String>,
    destinations: Vec<Destination>,
    options: CopyOptions,
    existing: ExistingPolicy,
    confirm_read_only: bool,
    filter: Option<FileMask>,
    is_move: bool,
    elevate: bool,
}

pub(super) fn is_transfer_dialog(kind: DialogKind) -> bool {
    matches!(
        kind,
        DialogKind::Copy | DialogKind::CopyCurrentItem | DialogKind::Move
    )
}

pub(super) fn value<'a>(values: &'a [(WidgetId, String)], id: &str) -> Option<&'a str> {
    values
        .iter()
        .find(|(key, _)| key.0 == id)
        .map(|(_, value)| value.as_str())
}

pub(super) fn checked(values: &[(WidgetId, String)], id: &str) -> bool {
    value(values, id) == Some("Checked")
}

impl F9Runtime {
    /// Opens the Copy or Move dialog for the selection, or for `item` alone.
    pub(super) fn open_transfer_dialog(&mut self, kind: DialogKind, item: Option<String>) {
        let active = self.cx.shell.active_panel();
        let targets = item.map_or_else(
            || self.cx.shell.active_panel_state().target_names(),
            |item| vec![item],
        );
        if targets.is_empty() {
            return;
        }
        let dest = self.cx.shell.panel(active.opposite()).title.clone();
        let title = if kind == DialogKind::Move {
            "Move"
        } else {
            "Copy"
        };
        let what = match targets.as_slice() {
            [name] => shorten_middle(name, 46),
            many => format!("{} items", many.len()),
        };
        self.panels_do(super::panels::Panels::sync_active_copy_capabilities);
        let dialog = copy_dialog(&CopyDialogSpec {
            kind,
            title,
            prompt: format!("{title} {what} to:"),
            dest: &dest,
            caps: self.cx.shell.copy_capabilities(),
            choices: &self.cx.settings.copy,
        })
        .with_payload(DialogPayload::new(targets));
        self.cx.shell.dialogs_mut().push(dialog);
    }

    /// Opens the Move dialog with the item's own name, which renames it in place.
    pub(super) fn open_rename_dialog(&mut self, name: &str) {
        // A path typed instead of a name moves the item, so the source's options apply.
        let caps = self
            .panels
            .slot(self.cx.shell.active_panel())
            .as_session()
            .map(|session| session.capabilities().copy)
            .unwrap_or_default();
        let dialog = copy_dialog(&CopyDialogSpec {
            kind: DialogKind::Move,
            title: "Rename",
            prompt: format!("Rename {} to:", shorten_middle(name, 46)),
            dest: name,
            caps,
            choices: &self.cx.settings.copy,
        })
        .with_payload(DialogPayload::new(RenamePayload(name.to_owned())));
        self.cx.shell.dialogs_mut().push(dialog);
    }

    /// A button of the Copy dialog that leaves it open.
    pub(super) fn handle_transfer_dialog_button(
        &mut self,
        button: WidgetId,
        values: &[(WidgetId, String)],
    ) {
        match button.0 {
            "tree" => {
                let active = self.cx.shell.active_panel();
                let typed = value(values, "dest").map(PathBuf::from);
                let dir = typed
                    .filter(|path| path.is_dir())
                    .or_else(|| self.panels.slot(active).local_dir().map(Path::to_path_buf));
                if let Some(dir) = dir {
                    self.panels_do(|panels, cx| panels.show_folder_browser(cx, dir));
                }
            }
            "filter_btn" => {
                if let Some(dialog) = self.cx.shell.dialogs_mut().top_mut() {
                    focus_filter(dialog);
                }
            }
            _ => {}
        }
    }

    /// Puts a folder chosen in the tree into the Copy dialog below it.
    pub(super) fn take_destination_folder(&mut self, folder: &Path) -> bool {
        match self.cx.shell.dialogs_mut().top_mut() {
            Some(dialog) if is_transfer_dialog(dialog.kind) => {
                set_destination(dialog, &folder.to_string_lossy());
                true
            }
            _ => false,
        }
    }

    pub(super) fn accept_transfer(
        &mut self,
        kind: DialogKind,
        payload: &DialogPayload,
        values: &[(WidgetId, String)],
    ) {
        let active = self.cx.shell.active_panel();
        let text = value(values, "dest").unwrap_or_default().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if let Some(RenamePayload(name)) = payload.get::<RenamePayload>() {
            let name = name.clone();
            if !text.contains('/') && !text.starts_with('~') {
                self.rename_in_place(active, &name, &text);
                return;
            }
            self.remember_copy_choices(values, &text);
            self.start_transfer(active, "Move", vec![name], &text, values, true);
            return;
        }
        let Some(targets) = payload.get::<Vec<String>>().cloned() else {
            return;
        };
        self.remember_copy_choices(values, &text);
        let is_move = kind == DialogKind::Move;
        let title = if is_move { "Move" } else { "Copy" };
        self.start_transfer(active, title, targets, &text, values, is_move);
    }

    fn remember_copy_choices(&mut self, values: &[(WidgetId, String)], dest: &str) {
        let choices = &mut self.cx.settings.copy;
        // A disabled option is reported as unchecked and keeps its earlier value.
        let caps = self.cx.shell.copy_capabilities();
        let keep = |slot: &mut bool, enabled: bool, id: &str| {
            if enabled && value(values, id).is_some() {
                *slot = checked(values, id);
            }
        };
        keep(&mut choices.confirm_read_only, true, "confirm_ro");
        keep(&mut choices.access_mode, caps.access_mode, "access_mode");
        keep(
            &mut choices.extended_attributes,
            caps.extended_attributes,
            "xattrs",
        );
        keep(&mut choices.write_through, caps.write_through, "no_cache");
        keep(&mut choices.sparse_files, caps.sparse_files, "sparse");
        keep(&mut choices.copy_on_write, caps.copy_on_write, "cow");
        if caps.overwrite_mode
            && let Some(index) = value(values, "existing")
                .and_then(|label| EXISTING_CHOICES.iter().position(|item| *item == label))
        {
            choices.existing = index;
        }
        if caps.symlink_mode
            && let Some(label) = value(values, "symlinks")
        {
            choices.follow_links = label == SYMLINK_CHOICES[1];
        }
        choices.history.retain(|entry| entry != dest);
        choices.history.insert(0, dest.to_owned());
        choices.history.truncate(HISTORY_LIMIT);
        let _ = self.cx.config_store.save_settings(&self.cx.settings);
    }

    fn rename_in_place(&mut self, side: PanelSide, old: &str, new: &str) {
        if new == old || new == "." || new == ".." {
            return;
        }
        let slot = self.panels.slot(side);
        let case_only = new.to_lowercase() == old.to_lowercase();
        let taken = !case_only
            && self
                .cx
                .shell
                .panel(side)
                .visible_entries
                .iter()
                .any(|entry| entry.name == new);
        let target = slot
            .local_dir()
            .filter(|_| !slot.is_virtual())
            .map(|dir| dir.join(new));
        let Some(handle) = slot.fork() else {
            return;
        };
        let (old, new) = (old.to_owned(), new.to_owned());
        let (from, to) = (old.clone(), new.clone());
        self.run_task(
            Lane::Change(f9_core::next_task_id()),
            status("Renaming", old.clone()),
            move |_| {
                let exists =
                    !case_only && target.is_some_and(|path| fs::symlink_metadata(path).is_ok());
                if taken || exists {
                    Err(PanelError::AlreadyExists(format!("'{to}' already exists")))
                } else {
                    handle.session().rename(&from, &to)
                }
            },
            move |rt, result| {
                if let Some(result) = result {
                    rt.finish_single_rename(side, &old, new, result);
                }
            },
        );
    }

    fn finish_single_rename(
        &mut self,
        side: PanelSide,
        old: &str,
        new: String,
        result: PanelResult<()>,
    ) {
        match result {
            Ok(()) => {
                self.cx.shell.set_status(format!("Renamed to '{new}'"));
                self.panels_do(|panels, cx| {
                    panels.refresh_panel_then(cx, side, move |panels, cx| {
                        panels.focus_panel_entry(cx, side, &new);
                    });
                });
            }
            Err(PanelError::PermissionDenied(_)) if !self.panels.slot(side).is_virtual() => {
                if let Some(dir) = self.panels.slot(side).local_dir() {
                    let pairs = vec![(dir.join(old), dir.join(&new))];
                    self.handle_permission_denied(PendingElevatedOp::Move {
                        pairs,
                        existing: ExistingPolicy::Ask,
                    });
                }
            }
            Err(error) => self
                .cx
                .shell
                .report_error("Error", format!("Rename failed: {error}")),
        }
    }

    fn plan_source(&self, side: PanelSide) -> Option<PlanSource> {
        let slot = self.panels.slot(side);
        match slot.virtual_panel() {
            None => slot
                .local_dir()
                .map(|dir| PlanSource::Local(dir.to_path_buf())),
            Some(VirtualPanel::NetFs(session)) => Some(PlanSource::Remote(
                session.backend(),
                session.info().cur_dir,
            )),
            Some(VirtualPanel::Archive(session)) => Some(PlanSource::Archive(session.clone())),
            Some(VirtualPanel::FindResults(session)) => Some(PlanSource::Results(session.clone())),
            Some(VirtualPanel::Tasks(_)) => None,
        }
    }

    fn destination(&self, side: PanelSide, text: &str) -> Result<Destination, String> {
        let opposite = side.opposite();
        let slot = self.panels.slot(opposite);
        let title = &self.cx.shell.panel(opposite).title;
        let folder = text.len() > 1 && text.ends_with('/');
        let below = text
            .strip_prefix(title.trim_end_matches('/'))
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
            .map(|rest| rest.trim_matches('/'));
        if let Some(below) = below {
            match slot.virtual_panel() {
                Some(VirtualPanel::NetFs(session)) => {
                    let dir = session.info().cur_dir;
                    let path = if below.is_empty() {
                        dir
                    } else {
                        join(&dir, below)
                    };
                    return Ok(Destination {
                        end: DestinationEnd::Remote(session.backend()),
                        path,
                        folder: folder || below.is_empty(),
                    });
                }
                Some(VirtualPanel::Archive(session)) => {
                    return Ok(Destination {
                        end: DestinationEnd::Archive(session.clone()),
                        path: below.to_owned(),
                        folder: folder || below.is_empty(),
                    });
                }
                Some(_) => return Err("The other panel cannot receive files".to_owned()),
                None => {}
            }
        }
        let source = self.panels.slot(side);
        let absolute = text.starts_with('/') || text.starts_with('~');
        if !absolute && let Some(VirtualPanel::NetFs(session)) = source.virtual_panel() {
            return Ok(Destination {
                end: DestinationEnd::Remote(session.backend()),
                path: join(&session.info().cur_dir, text.trim_end_matches('/')),
                folder,
            });
        }
        let base = match source.virtual_panel() {
            Some(VirtualPanel::Archive(session)) => {
                session.archive_path().parent().map(Path::to_path_buf)
            }
            _ => source.local_dir().map(Path::to_path_buf),
        };
        let path = match text.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => std::env::home_dir()
                .map_or_else(
                    || PathBuf::from(text),
                    |home| home.join(rest.trim_start_matches('/')),
                ),
            _ if text.starts_with('/') => PathBuf::from(text),
            _ => base.map_or_else(|| PathBuf::from(text), |base| base.join(text)),
        };
        Ok(Destination {
            end: DestinationEnd::Local,
            path: path
                .components()
                .collect::<PathBuf>()
                .to_string_lossy()
                .into_owned(),
            folder,
        })
    }

    #[allow(clippy::too_many_lines, reason = "gathers one plan from the dialog")]
    fn start_transfer(
        &mut self,
        side: PanelSide,
        title: &str,
        targets: Vec<String>,
        text: &str,
        values: &[(WidgetId, String)],
        is_move: bool,
    ) {
        let texts: Vec<&str> = if checked(values, "multiple") {
            text.split(';')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect()
        } else {
            vec![text]
        };
        let destinations: Result<Vec<_>, _> = texts
            .iter()
            .map(|part| self.destination(side, part))
            .collect();
        let destinations = match destinations {
            Ok(destinations) if !destinations.is_empty() => destinations,
            Ok(_) => return,
            Err(message) => {
                self.cx.shell.report_error("Error", message);
                return;
            }
        };
        // What the panels themselves forbid.
        let (Some(from), Some(to)) = (
            self.panels.slot(side).as_session(),
            self.panels.slot(side.opposite()).as_session(),
        ) else {
            return;
        };
        let into_panel = destinations
            .iter()
            .any(|destination| !matches!(destination.end, DestinationEnd::Local));
        let forbidden = if into_panel && self.panels.slot(side.opposite()).is_virtual() {
            FileOperations::prepare_copy_or_move(from, to, targets.clone(), is_move).err()
        } else {
            (is_move && !from.capabilities().can_move_out)
                .then_some(PanelError::Unsupported("these items can only be copied"))
        };
        if let Some(error) = forbidden {
            self.cx
                .shell
                .report_error("Error", format!("{title} failed: {error}"));
            return;
        }
        let Some(source) = self.plan_source(side) else {
            self.cx
                .shell
                .report_error("Error", "These items cannot be copied");
            return;
        };
        let filter = if checked(values, "use_filter") {
            match FileMask::parse(value(values, "filter").unwrap_or("*"), false) {
                Ok(mask) => Some(mask),
                Err(error) => {
                    self.cx
                        .shell
                        .report_error("Error", format!("Invalid filter: {error}"));
                    return;
                }
            }
        } else {
            None
        };
        let choices = &self.cx.settings.copy;
        // Without the dialog's own values, as for a rename, the remembered choices apply.
        let option = |id: &str, remembered: bool| {
            value(values, id).map_or(remembered, |state| state == "Checked")
        };
        let existing = value(values, "existing")
            .and_then(|label| EXISTING_CHOICES.iter().position(|item| *item == label))
            .map_or(ExistingPolicy::Ask, |index| EXISTING_POLICIES[index]);
        let xattrs = option("xattrs", choices.extended_attributes);
        let options = CopyOptions {
            overwrite: OverwritePolicy::Fail,
            preserve_mode: option("access_mode", choices.access_mode),
            preserve_xattrs: xattrs,
            preserve_bsd_flags: xattrs,
            use_apfs_clonefile: option("cow", choices.copy_on_write),
            sparse_files: option("sparse", choices.sparse_files),
            write_through: option("no_cache", choices.write_through),
            // A move takes the link itself: following it would empty the folder it points at.
            symlink_mode: if !is_move && value(values, "symlinks") == Some(SYMLINK_CHOICES[1]) {
                SymlinkCopyMode::FollowLink
            } else {
                SymlinkCopyMode::CopyLink
            },
        };
        let local = matches!(source, PlanSource::Local(_))
            && destinations.len() == 1
            && matches!(destinations[0].end, DestinationEnd::Local);
        let elevate = local && self.cx.settings.system.sudo_enabled;
        let source_label = self.cx.shell.panel(side).title.clone();
        let shared = SharedJob::new(title, source_label, text.to_owned());
        let follow_up = FollowUp {
            side,
            targets: targets.clone(),
            elevate: if elevate {
                Elevation::Copy { is_move, existing }
            } else {
                Elevation::None
            },
        };
        let plan = TransferPlan {
            source,
            names: targets,
            destinations,
            options,
            existing,
            confirm_read_only: option("confirm_ro", choices.confirm_read_only),
            filter,
            is_move,
            elevate,
        };
        self.start_job(shared, move |shared| {
            let (report, error) = run_plan(&plan, shared);
            JobOutcome::Report(Box::new(JobResult {
                report,
                error,
                follow_up,
            }))
        });
    }
}

/// The item a Rename dialog is about.
struct RenamePayload(String);

/// The selected items as nodes of the source end.
fn source_nodes(
    source: &PlanSource,
    names: &[String],
    follow: bool,
    stage: &Path,
    shared: &SharedJob,
) -> PanelResult<(End, Vec<(Node, String)>)> {
    let mut nodes = Vec::new();
    let mut add = |node: Option<Node>, name: &str| match node {
        Some(node) => {
            let destination = node.name.clone();
            nodes.push((
                Node {
                    name: name.to_owned(),
                    ..node
                },
                destination,
            ));
            Ok(())
        }
        None => Err(PanelError::NotFound(name.to_owned())),
    };
    let end = match source {
        PlanSource::Local(dir) => {
            for name in names {
                add(local_node(&dir.join(name), follow), name)?;
            }
            End::Local
        }
        PlanSource::Remote(backend, dir) => {
            let listing = remote_list(backend.as_ref(), dir)?;
            for name in names {
                let found = listing.iter().find(|node| node.name == *name).cloned();
                add(found, name)?;
            }
            End::Remote(Arc::clone(backend))
        }
        PlanSource::Archive(session) => {
            shared.on_scan(&session.archive_path().to_string_lossy());
            session.download(names, stage, false, None)?;
            for name in names {
                add(local_node(&stage.join(name), follow), name)?;
            }
            End::Local
        }
        PlanSource::Results(results) => {
            for name in names {
                results.download_one(name, stage, &mut add, follow)?;
            }
            End::Local
        }
    };
    Ok((end, nodes))
}

fn run_plan(plan: &TransferPlan, shared: &SharedJob) -> (JobReport, Option<String>) {
    let mut report = JobReport::default();
    let result = transfer_all(plan, shared, &mut report);
    if result.is_err() {
        report.unfinished.clone_from(&plan.names);
    }
    (report, result.err().map(|error| error.to_string()))
}

fn transfer_all(
    plan: &TransferPlan,
    shared: &SharedJob,
    merged: &mut JobReport,
) -> PanelResult<()> {
    let staging = Staging::new().map_err(|error| PanelError::Io(error.to_string()))?;
    let follow = plan.options.symlink_mode == SymlinkCopyMode::FollowLink;
    let (source_end, nodes) = source_nodes(&plan.source, &plan.names, follow, &staging.0, shared)?;
    let last = plan.destinations.len() - 1;
    for (index, destination) in plan.destinations.iter().enumerate() {
        let is_move = plan.is_move && index == last;
        let archive_stage = Staging::new().map_err(|error| PanelError::Io(error.to_string()))?;
        let target_end = match &destination.end {
            DestinationEnd::Local => End::Local,
            DestinationEnd::Remote(backend) => End::Remote(Arc::clone(backend)),
            DestinationEnd::Archive(session) => End::Archive {
                session: session.clone(),
                stage: archive_stage.0.clone(),
            },
        };
        let into_archive = matches!(destination.end, DestinationEnd::Archive(_));
        let from_archive = matches!(plan.source, PlanSource::Archive(_));
        // Sources of a move through an archive go only after the archive is written.
        let remove_later = is_move && (into_archive || from_archive);
        let mut route = PanelRoute::new(source_end.clone(), target_end, plan.options);
        let path = &destination.path;
        let existing_folder = match &destination.end {
            DestinationEnd::Local => Path::new(path).is_dir(),
            _ => route
                .existing(path)
                .is_some_and(|node| node.kind == NodeKind::Folder),
        };
        let inside = destination.folder || nodes.len() > 1 || path.is_empty() || existing_folder;
        match &destination.end {
            DestinationEnd::Local => {
                let folder = if inside {
                    Some(Path::new(path))
                } else {
                    Path::new(path).parent()
                };
                if let Some(folder) = folder
                    && !folder.is_dir()
                {
                    match fs::create_dir_all(folder) {
                        Ok(()) => {}
                        // The items then report it, and can be retried with more rights.
                        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
                        Err(error) => return Err(PanelError::Io(error.to_string())),
                    }
                }
            }
            DestinationEnd::Remote(backend) => {
                if inside && !existing_folder && destination.folder {
                    backend.mkdir(path)?;
                }
            }
            DestinationEnd::Archive(_) => {}
        }
        let items: Vec<TransferItem> = nodes
            .iter()
            .map(|(node, real_name)| TransferItem {
                from: node.clone(),
                to: if inside {
                    route.join(path, real_name)
                } else {
                    path.clone()
                },
            })
            .collect();
        let options = TransferOptions {
            is_move: is_move && !remove_later,
            existing: plan.existing,
            confirm_read_only: plan.confirm_read_only,
            filter: plan.filter.clone(),
            defer_denied: plan.elevate,
        };
        let report = run_transfer(&mut route, &items, options, shared);
        // What was staged before a cancel still belongs in the archive.
        route.commit(shared)?;
        if remove_later {
            remove_moved(plan, &source_end, &nodes, &report)?;
        }
        let cancelled = report.cancelled;
        merged.completed += report.completed;
        merged.skipped += report.skipped;
        merged.cancelled |= cancelled;
        merged.denied.extend(report.denied);
        for name in report.unfinished {
            if !merged.unfinished.contains(&name) {
                merged.unfinished.push(name);
            }
        }
        if cancelled {
            break;
        }
    }
    Ok(())
}

/// Deletes the sources of the items that were wholly transferred.
fn remove_moved(
    plan: &TransferPlan,
    source: &End,
    nodes: &[(Node, String)],
    report: &JobReport,
) -> PanelResult<()> {
    let moved = nodes
        .iter()
        .map(|(node, _)| node)
        .filter(|node| !report.unfinished.contains(&node.name));
    match (&plan.source, source) {
        (PlanSource::Archive(session), _) => {
            let names: Vec<String> = moved.map(|node| node.name.clone()).collect();
            if !names.is_empty() {
                session.delete(&names, None)?;
            }
        }
        (_, End::Remote(backend)) => {
            for node in moved {
                remove_remote(backend.as_ref(), node)?;
            }
        }
        _ => {
            for node in moved {
                delete_entry(
                    Path::new(&node.path),
                    DeleteMode::Permanent,
                    &f9_mod_localfs::DefaultMacHooks,
                )?;
            }
        }
    }
    Ok(())
}
