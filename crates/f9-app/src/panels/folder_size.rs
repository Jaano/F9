//! Folder size scans behind `F3` and Quick View.

#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use super::*;
#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use crate::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use f9_mod_netfs::NetFsBackend;

use f9_core::Task;

/// How long a scan runs before the status dialog appears.
const DIALOG_DELAY_MS: u128 = 250;

/// Totals of everything below one folder.
#[derive(Debug, Default, Clone)]
pub(crate) struct FolderStats {
    pub folders: u64,
    pub files: u64,
    pub size: u64,
    pub allocated: u64,
    /// File count and size by lowercase extension.
    pub types: BTreeMap<String, (u64, u64)>,
}

impl FolderStats {
    fn add_file(&mut self, name: &str, size: u64, allocated: u64) {
        self.files += 1;
        self.size += size;
        self.allocated += allocated;
        let extension = Path::new(name).extension().map_or_else(
            || "(none)".to_owned(),
            |ext| format!(".{}", ext.to_string_lossy().to_lowercase()),
        );
        let entry = self.types.entry(extension).or_default();
        entry.0 += 1;
        entry.1 += size;
    }

    fn quick_view_lines(&self) -> Vec<String> {
        let ratio = (self.allocated.saturating_mul(100))
            .checked_div(self.size)
            .unwrap_or(100);
        let mut lines = vec![
            format!("Folders:   {}", self.folders),
            format!("Files:     {}", self.files),
            format!("Size:      {}", format_compact_size(self.size)),
            format!("Allocated: {}", format_compact_size(self.allocated)),
            format!("Ratio:     {ratio}%"),
            String::new(),
        ];
        let mut types: Vec<_> = self.types.iter().collect();
        types.sort_by_key(|(name, (_, size))| (std::cmp::Reverse(*size), *name));
        lines.extend(types.into_iter().map(|(name, (count, size))| {
            format!("{name:<12} {count:>6}  {:>10}", format_compact_size(*size))
        }));
        lines
    }
}

/// Where the folders of one scan live.
pub(crate) enum ScanRoot {
    Local(PathBuf),
    Remote(Arc<dyn NetFsBackend>, String),
    /// Already known, as for archives, which are listed from their index.
    Known(FolderStats),
}

#[derive(Debug, Default)]
struct ScanProgress {
    /// Totals so far, in the order of the scanned names.
    stats: Vec<FolderStats>,
    completed: usize,
}

#[derive(Debug, Default)]
struct ScanShared {
    cancel: CancellationToken,
    progress: Mutex<ScanProgress>,
}

impl ScanShared {
    fn progress(&self) -> MutexGuard<'_, ScanProgress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A scan in flight; dropping it stops the worker.
#[derive(Debug)]
pub(crate) struct FolderScan {
    pub id: u64,
    names: Vec<String>,
    /// Dropped with the scan, which stops the worker.
    task: Task<(), ScanShared>,
    applied: usize,
}

impl FolderScan {
    pub(super) fn is_running(&self) -> bool {
        !self.task.is_finished()
    }

    fn start(roots: Vec<(String, ScanRoot)>) -> Self {
        let (names, roots): (Vec<_>, Vec<_>) = roots.into_iter().unzip();
        let shared = Arc::new(ScanShared::default());
        shared.progress().stats = vec![FolderStats::default(); names.len()];
        let task = Task::spawn_shared(
            "f9-folder-size",
            shared.cancel.clone(),
            shared,
            move |context| {
                let worker = &context.progress;
                for (index, root) in roots.into_iter().enumerate() {
                    let mut report = |stats: &FolderStats| {
                        worker.progress().stats[index] = stats.clone();
                        !worker.cancel.is_cancelled()
                    };
                    let complete = match root {
                        ScanRoot::Local(path) => walk_local(path, &mut report),
                        ScanRoot::Remote(backend, path) => {
                            walk_remote(backend.as_ref(), path, &mut report)
                        }
                        ScanRoot::Known(stats) => report(&stats),
                    };
                    if !complete {
                        break;
                    }
                    worker.progress().completed = index + 1;
                }
            },
        );
        Self {
            id: f9_core::next_task_id(),
            names,
            task,
            applied: 0,
        }
    }
}

/// Adds up `root` without following symlinks; returns `false` when `report` asks to stop.
fn walk_local(root: PathBuf, report: &mut dyn FnMut(&FolderStats) -> bool) -> bool {
    let mut stats = FolderStats::default();
    let mut linked = HashSet::new();
    let mut pending = vec![root];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stats.folders += 1;
                pending.push(entry.path());
                continue;
            }
            let counted = meta.nlink() < 2 || linked.insert((meta.dev(), meta.ino()));
            let allocated = if counted { meta.blocks() * 512 } else { 0 };
            stats.add_file(&entry.file_name().to_string_lossy(), meta.len(), allocated);
        }
        if !report(&stats) {
            return false;
        }
    }
    report(&stats)
}

fn walk_remote(
    backend: &dyn NetFsBackend,
    root: String,
    report: &mut dyn FnMut(&FolderStats) -> bool,
) -> bool {
    let mut stats = FolderStats::default();
    let mut pending = vec![root];
    while let Some(folder) = pending.pop() {
        for entry in backend.list(&folder).unwrap_or_default() {
            if entry.name == "." || entry.name == ".." {
                continue;
            }
            if entry.is_dir && !entry.is_symlink {
                stats.folders += 1;
                pending.push(format!("{}/{}", folder.trim_end_matches('/'), entry.name));
            } else {
                stats.add_file(&entry.name, entry.size, entry.size);
            }
        }
        if !report(&stats) {
            return false;
        }
    }
    report(&stats)
}

impl Panels {
    /// Returns where the folder `name` of `side` lives, or `None` when it cannot be measured.
    pub(crate) fn scan_root(&self, side: PanelSide, name: &str) -> Option<ScanRoot> {
        let slot = self.slot(side);
        match &slot.virtual_panel {
            None => {
                let dir = slot.local_dir()?;
                Some(ScanRoot::Local(if name == ".." {
                    dir.to_path_buf()
                } else {
                    dir.join(name)
                }))
            }
            Some(VirtualPanel::NetFs(session)) => {
                let dir = session.info().cur_dir;
                let path = if name == ".." {
                    dir
                } else {
                    format!("{}/{name}", dir.trim_end_matches('/'))
                };
                Some(ScanRoot::Remote(session.backend(), path))
            }
            Some(VirtualPanel::Archive(session)) => {
                let mut stats = FolderStats::default();
                let mut folders = BTreeSet::new();
                for (path, entry) in session.entries_under(name) {
                    let mut end = 0;
                    while let Some(slash) = path[end..].find('/') {
                        folders.insert(&path[..end + slash]);
                        end += slash + 1;
                    }
                    if entry.is_dir {
                        folders.insert(path);
                    } else {
                        stats.add_file(path, entry.size, entry.packed_size);
                    }
                }
                stats.folders = folders.len() as u64;
                Some(ScanRoot::Known(stats))
            }
            Some(VirtualPanel::Tasks(_) | VirtualPanel::FindResults(_)) => None,
        }
    }

    /// Measures the selected folders, or the folder under the cursor when none is selected.
    /// Returns `false` when the cursor is not on a measurable folder.
    pub(crate) fn command_panel_folder_size(&mut self, cx: &mut Context, side: PanelSide) -> bool {
        let panel = cx.shell.panel(side);
        let Some(focused) = panel.focused_entry().filter(|entry| entry.is_dir) else {
            return false;
        };
        let mut names: Vec<String> = panel
            .visible_entries
            .iter()
            .filter(|entry| entry.is_dir && panel.selected.contains(entry.name.as_str()))
            .map(|entry| entry.name.to_string())
            .collect();
        if names.is_empty() {
            names.push(focused.name.to_string());
        }
        let title = panel.title.clone();
        let roots: Vec<_> = names
            .into_iter()
            .filter_map(|name| self.scan_root(side, &name).map(|root| (name, root)))
            .collect();
        if roots.is_empty() {
            return false;
        }
        self.size_scan = Some((side, title, FolderScan::start(roots)));
        true
    }

    /// Stops the `F3` scan shown by the status dialog `task_id`.
    pub(crate) fn cancel_folder_size(&mut self, task_id: u64) {
        self.size_scan.take_if(|(_, _, scan)| scan.id == task_id);
    }

    pub(crate) fn poll_folder_scans(&mut self, cx: &mut Context) {
        self.poll_folder_size(cx);
        self.poll_quick_view_scan(cx);
    }

    pub(crate) fn poll_folder_size(&mut self, cx: &mut Context) {
        let Some((side, title, scan)) = self.size_scan.as_mut() else {
            return;
        };
        let (side, id) = (*side, scan.id);
        // Read first, so that a finished scan is not reported with totals still missing.
        let finished = scan.task.is_finished();
        let done = {
            let progress = scan.task.progress().progress();
            progress.stats[scan.applied..progress.completed].to_vec()
        };
        let names = scan.names[scan.applied..scan.applied + done.len()].to_vec();
        scan.applied += done.len();
        let current = scan.names.get(scan.applied).cloned();
        let elapsed = scan.task.elapsed();
        let same_folder = cx.shell.panel(side).title == *title;
        if same_folder {
            let panel = cx.shell.panel_mut(side);
            for (name, stats) in names.iter().zip(&done) {
                panel.set_measured(name, stats.size, stats.allocated);
            }
        }
        let shown =
            matches!(cx.shell.overlay(), ActiveOverlay::Status(status) if status.task_id == id);
        if finished || !same_folder {
            self.size_scan = None;
            if shown {
                cx.shell.set_overlay(ActiveOverlay::None);
            }
        } else if elapsed.as_millis() >= DIALOG_DELAY_MS
            && (shown || matches!(cx.shell.overlay(), ActiveOverlay::None))
        {
            let mut view = StatusDialogView::new(id, "Folder size", current.unwrap_or_default());
            view.elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            cx.shell.set_overlay(ActiveOverlay::Status(view));
        }
    }

    /// Starts or continues the live totals for a folder shown in Quick View; `None` stops them.
    pub(crate) fn quick_view_folder(
        &mut self,
        cx: &mut Context,
        folder: Option<(PanelSide, String)>,
    ) {
        let Some((side, name)) = folder else {
            self.quick_scan = None;
            return;
        };
        let key = format!("{}\n{name}", cx.shell.panel(side).title);
        if self.quick_scan.as_ref().is_none_or(|(old, _)| *old != key) {
            self.quick_scan = self
                .scan_root(side, &name)
                .map(|root| (key, FolderScan::start(vec![(name.clone(), root)])));
        }
        self.show_quick_view_totals(cx, side.opposite(), &name);
    }

    pub(crate) fn show_quick_view_totals(&mut self, cx: &mut Context, side: PanelSide, name: &str) {
        let (lines, total_bytes) = match &self.quick_scan {
            Some((_, scan)) => {
                let finished = scan.task.is_finished();
                let progress = scan.task.progress().progress();
                let mut lines = progress.stats[0].quick_view_lines();
                if !finished {
                    lines.push(String::new());
                    lines.push("Scanning…".to_owned());
                }
                (lines, progress.stats[0].size)
            }
            None => (vec!["<Directory>".to_owned()], 0),
        };
        let panel = cx.shell.panel_mut(side);
        panel.quick_view = QuickViewContent {
            file_name: name.to_owned(),
            total_bytes,
            is_binary: false,
            is_folder: true,
            lines,
        };
        panel.quick_view_doc = None;
    }

    pub(crate) fn poll_quick_view_scan(&mut self, cx: &mut Context) {
        let Some((_, scan)) = &self.quick_scan else {
            return;
        };
        let name = scan.names[0].clone();
        let finished = scan.task.is_finished();
        let side = cx.shell.active_panel().opposite();
        if cx.shell.panel(side).view_mode != PanelViewMode::QuickView {
            self.quick_scan = None;
            return;
        }
        if !finished
            || cx
                .shell
                .panel(side)
                .quick_view
                .lines
                .last()
                .is_some_and(|l| l == "Scanning…")
        {
            self.show_quick_view_totals(cx, side, &name);
        }
    }
}
