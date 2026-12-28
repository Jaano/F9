#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use super::*;
use crate::background::file_name;
#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use crate::*;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use f9_contracts::{BookmarkEntry, HistoryKind, NetFsSite, PanelError};
use f9_core::{Task, TaskStatus, next_task_id};
use f9_tui::{ActiveOverlay, StatusDialogView, TreeRow};
use serde::{Deserialize, Serialize};

use crate::HostCall;

const POSITION_LIMIT: usize = 64;

#[derive(Debug)]
struct PanelPosition {
    name: Option<String>,
    scroll_top: usize,
}

#[derive(Debug)]
pub(crate) struct VirtualPanelParent {
    session: Option<VirtualPanel>,
    position: PanelPosition,
    parent_positions: VecDeque<(String, usize)>,
    netfs_history_site: Option<NetFsSite>,
}

#[derive(Debug)]
pub(crate) struct TreeExpansion {
    task_id: u64,
    side: PanelSide,
    focus: Option<String>,
    task: Task<(FolderBrowser, Vec<TreeRow>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum FolderLocation {
    Local(String),
    Archive { file: PathBuf, directory: String },
    Remote(NetFsSite),
}

impl FolderLocation {
    pub(crate) fn from_history(value: String) -> Option<Self> {
        if value.starts_with('/') {
            Some(Self::Local(value))
        } else {
            serde_json::from_str(&value).ok()
        }
    }

    pub(crate) fn history_value(&self) -> Option<String> {
        match self {
            Self::Local(path) => Some(path.clone()),
            other => serde_json::to_string(other).ok(),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::Local(path) => path.clone(),
            Self::Archive { file, directory } => format!("{}!/{directory}", file.display()),
            Self::Remote(site) if site.protocol == f9_contracts::NetFsProtocol::File => {
                format!("file://{}{}", site.host, site.remote_path)
            }
            Self::Remote(site) => format!("{}{}", site.name, site.remote_path),
        }
    }
}

pub(crate) fn folder_history_site(target: &NetFsTarget) -> NetFsSite {
    NetFsSite {
        name: target.server_key(),
        protocol: target.protocol,
        host: target.host.clone(),
        port: target.port,
        username: target.username.clone(),
        remote_path: String::new(),
        pinned: false,
        keychain_account: target.keychain_account.clone(),
    }
}

impl Panels {
    pub(crate) fn toggle_folder_tree(&mut self, cx: &mut Context, active: PanelSide) {
        let side = if cx.shell.panel(active).view_mode == PanelViewMode::Tree {
            active
        } else {
            active.opposite()
        };
        self.toggle_tree_panel(cx, side, active);
    }

    pub(crate) fn reread_panel(&mut self, cx: &mut Context, side: PanelSide) {
        if let Some(tree) = self.slot_mut(side).folder_tree.as_mut() {
            tree.invalidate();
        }
        self.refresh_panel(cx, side);
    }

    /// Opens a folder tree of `source`'s folder in `side`, or closes the one there.
    pub(crate) fn toggle_tree_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        source: PanelSide,
    ) {
        if cx.shell.panel(side).view_mode == PanelViewMode::Tree {
            self.close_folder_tree(cx, side);
            return;
        }
        let Some(dir) = self.slot(source).local_dir().map(Path::to_path_buf) else {
            return;
        };
        let folder = dir.to_string_lossy().into_owned();
        self.change_local_folder_then(cx, side, &folder, move |panels, cx, ok| {
            if ok {
                let mut tree = FolderBrowser::new(PathBuf::from(panels.resolve_mount_root(side)));
                tree.reveal(&dir);
                panels.slot_mut(side).folder_tree = Some(tree);
                let panel = cx.shell.panel_mut(side);
                panel.view_mode = PanelViewMode::Tree;
                cx.shell.show_panel(side);
                panels.render_panel_tree(cx, side, Some(&dir));
            }
        });
    }

    pub(crate) fn activate_tree_folder(&mut self, cx: &mut Context, side: PanelSide, path: &str) {
        let folder = PathBuf::from(path);
        self.change_local_folder_then(cx, side.opposite(), path, move |panels, cx, ok| {
            if ok && panels.slot(side).local_dir() != Some(folder.as_path()) {
                panels.sync_folder_tree(cx, side, &folder);
            }
        });
    }

    pub(crate) fn sync_folder_tree(&mut self, cx: &mut Context, side: PanelSide, path: &Path) {
        let folder = path.to_path_buf();
        self.change_local_folder_then(cx, side, &path.to_string_lossy(), move |panels, cx, ok| {
            if !ok {
                return;
            }
            let mount_root = panels.resolve_mount_root(side);
            let tree = &mut panels.slot_mut(side).folder_tree;
            if tree
                .as_ref()
                .is_none_or(|tree| !folder.starts_with(tree.root()))
            {
                *tree = Some(FolderBrowser::new(PathBuf::from(mount_root)));
            }
            if let Some(tree) = tree {
                tree.reveal(&folder);
            }
            panels.render_panel_tree(cx, side, Some(&folder));
        });
    }

    pub(crate) fn close_folder_tree(&mut self, cx: &mut Context, side: PanelSide) {
        self.slot_mut(side).folder_tree = None;
        let panel = cx.shell.panel_mut(side);
        panel.tree_rows.clear();
        panel.view_mode = PanelViewMode::Full;
    }

    pub(crate) fn render_panel_tree(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        focus: Option<&Path>,
    ) {
        let Some(tree) = self.slot_mut(side).folder_tree.as_mut() else {
            return;
        };
        let rows = tree.tree_rows();
        let panel = cx.shell.panel_mut(side);
        panel.tree_cursor = focus
            .and_then(|path| {
                rows.iter()
                    .position(|row| Path::new(&row.full_path) == path)
            })
            .unwrap_or(0);
        panel.tree_rows = rows;
    }

    pub(crate) fn change_tree_branch(&mut self, cx: &mut Context, side: PanelSide, expand: bool) {
        let panel = cx.shell.panel(side);
        let Some(path) = panel
            .tree_rows
            .get(panel.tree_cursor)
            .map(|row| PathBuf::from(&row.full_path))
        else {
            return;
        };
        if let Some(tree) = self.slot_mut(side).folder_tree.as_mut() {
            let focus = tree.branch(&path, expand);
            self.render_panel_tree(cx, side, Some(&focus));
            if !expand && cx.settings.panels.tree_auto_change_folder {
                self.activate_tree_folder(cx, side, &focus.to_string_lossy());
            }
        }
    }

    pub(crate) fn start_tree_expansion(&mut self, cx: &mut Context, side: PanelSide, depth: usize) {
        let Some(tree) = self.slot(side).folder_tree.as_ref() else {
            return;
        };
        let mut tree = FolderBrowser::new(tree.root().to_path_buf());
        let panel = cx.shell.panel(side);
        let focus = panel
            .tree_rows
            .get(panel.tree_cursor)
            .map(|row| row.full_path.clone());
        let task_id = next_task_id();
        let task = Task::spawn("f9-tree", (), move |context| {
            tree.expand_depth(depth, &context.cancel);
            let rows = tree.tree_rows();
            (tree, rows)
        });
        self.tree_expansion = Some(TreeExpansion {
            task_id,
            side,
            focus,
            task,
        });
        cx.shell
            .set_overlay(ActiveOverlay::Status(StatusDialogView::new(
                task_id,
                "Folder Tree",
                format!("Scanning to depth {depth}…"),
            )));
    }

    pub(crate) fn cancel_tree_expansion(&mut self, task_id: u64) {
        if self
            .tree_expansion
            .as_ref()
            .is_some_and(|job| job.task_id == task_id)
        {
            self.tree_expansion = None;
        }
    }

    pub(crate) fn poll_tree_expansion(&mut self, cx: &mut Context) {
        let Some(expansion) = self.tree_expansion.as_ref() else {
            return;
        };
        let Some(result) = expansion.task.take() else {
            return;
        };
        if matches!(cx.shell.overlay(), ActiveOverlay::Status(status) if status.task_id == expansion.task_id)
        {
            cx.shell.set_overlay(ActiveOverlay::None);
        }
        let side = expansion.side;
        if let Ok((tree, rows)) = result {
            let cursor = expansion
                .focus
                .as_ref()
                .and_then(|path| rows.iter().position(|row| row.full_path == *path))
                .unwrap_or(0);
            self.slot_mut(side).folder_tree = Some(tree);
            let panel = cx.shell.panel_mut(side);
            panel.tree_rows = rows;
            panel.tree_cursor = cursor;
            cx.shell.set_status(String::new());
        }
        self.tree_expansion = None;
    }

    /// Runs `work` for a change of what `side` shows; a later change replaces it.
    pub(crate) fn navigate<T: Send + 'static>(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        status: TaskStatus,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, &mut Context, Option<T>) + 'static,
    ) {
        let skip_history = self.history.skip_folder;
        self.run_task(
            cx,
            Lane::Navigate(side),
            status,
            move |_| work(),
            move |panels, cx, value| {
                let current = std::mem::replace(&mut panels.history.skip_folder, skip_history);
                done(panels, cx, value);
                panels.history.skip_folder = current;
            },
        );
    }

    pub(crate) fn enter_virtual_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        session: VirtualPanel,
        opener: Option<&str>,
    ) {
        let opener = opener.map(str::to_owned);
        let title = session.as_session().info().panel_title;
        self.navigate(
            cx,
            side,
            status("Opening Folder", title),
            move || {
                let handle = PanelHandle::Virtual(Box::new(session));
                let listing = read_listing(&handle);
                (handle, listing)
            },
            move |panels, cx, ready| {
                if let Some((PanelHandle::Virtual(session), listing)) = ready {
                    panels.show_virtual_panel(cx, side, *session, listing, opener.as_deref(), None);
                }
            },
        );
    }

    /// Puts a session whose first listing is read over the panel.
    pub(crate) fn show_virtual_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        session: VirtualPanel,
        listing: Listing,
        opener: Option<&str>,
        history: Option<NetFsSite>,
    ) {
        let panel = cx.shell.panel(side);
        let return_position = PanelPosition {
            name: opener
                .map(str::to_owned)
                .or_else(|| panel.focused_entry().map(|entry| entry.name.to_string())),
            scroll_top: panel.scroll_top,
        };
        let slot = self.slot_mut(side);
        slot.virtual_parents.push(VirtualPanelParent {
            session: slot.virtual_panel.take(),
            position: return_position,
            parent_positions: std::mem::take(&mut slot.parent_positions),
            netfs_history_site: slot.netfs_history_site.take(),
        });
        slot.set_virtual_panel(Some(session));
        slot.netfs_history_site = history;
        if cx.shell.panel(side).view_mode == PanelViewMode::Tree {
            self.close_folder_tree(cx, side);
        }
        self.finish_folder_navigation(cx, side, listing, None, 0);
    }

    pub(crate) fn leave_virtual_panel(&mut self, cx: &mut Context, side: PanelSide) {
        self.leave_virtual_panel_then(cx, side, |_, _, _| {});
    }

    pub(crate) fn leave_virtual_panel_then(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        then: impl FnOnce(&mut Self, &mut Context, bool) + 'static,
    ) {
        let slot = self.slot(side);
        let parent = slot
            .virtual_parents
            .last()
            .and_then(|parent| parent.session.clone());
        let handle = match parent {
            Some(session) => Some(PanelHandle::Virtual(Box::new(session))),
            None => slot
                .local
                .as_ref()
                .map(|local| PanelHandle::Local(Box::new(local.fork()))),
        };
        let title = handle
            .as_ref()
            .map(|handle| handle.session().info().panel_title)
            .unwrap_or_default();
        self.navigate(
            cx,
            side,
            status("Opening Folder", title),
            move || handle.map(|handle| read_listing(&handle)),
            move |panels, cx, listing| {
                let Some(listing) = listing else {
                    then(panels, cx, false);
                    return;
                };
                let slot = panels.slot_mut(side);
                let position = if let Some(parent) = slot.virtual_parents.pop() {
                    slot.set_virtual_panel(parent.session);
                    slot.parent_positions = parent.parent_positions;
                    slot.netfs_history_site = parent.netfs_history_site;
                    Some(parent.position)
                } else {
                    slot.set_virtual_panel(None);
                    None
                };
                if let Some(listing) = listing {
                    let scroll = position.as_ref().map_or(0, |pos| pos.scroll_top);
                    let focus = position.and_then(|pos| pos.name);
                    panels.finish_folder_navigation(cx, side, listing, focus, scroll);
                }
                then(panels, cx, true);
            },
        );
    }

    pub(crate) fn change_panel_dir(&mut self, cx: &mut Context, side: PanelSide, target: &str) {
        self.change_panel_dir_then(cx, side, target, |_, _, _| {});
    }

    /// Changes the folder of what `side` shows. `then` learns whether it arrived.
    pub(crate) fn change_panel_dir_then(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        target: &str,
        then: impl FnOnce(&mut Self, &mut Context, bool) + 'static,
    ) {
        let slot = self.slot(side);
        if target == ".."
            && slot
                .virtual_panel
                .as_ref()
                .is_some_and(VirtualPanel::is_at_root)
        {
            self.leave_virtual_panel_then(cx, side, then);
            return;
        }
        if let Some(handle) = slot.fork() {
            self.move_panel(cx, side, handle, target, then);
        }
    }

    pub(crate) fn change_local_folder(&mut self, cx: &mut Context, side: PanelSide, target: &str) {
        self.change_local_folder_then(cx, side, target, |_, _, _| {});
    }

    /// Shows the local folder `target` in `side`. `then` learns whether it arrived.
    pub(crate) fn change_local_folder_then(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        target: &str,
        then: impl FnOnce(&mut Self, &mut Context, bool) + 'static,
    ) {
        let Some(local) = self.slot(side).local.as_ref() else {
            then(self, cx, false);
            return;
        };
        let handle = PanelHandle::Local(Box::new(local.fork()));
        self.move_panel(cx, side, handle, target, then);
    }

    pub(crate) fn move_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        mut handle: PanelHandle,
        target: &str,
        then: impl FnOnce(&mut Self, &mut Context, bool) + 'static,
    ) {
        let target = target.to_owned();
        self.navigate(
            cx,
            side,
            status("Opening Folder", target.clone()),
            move || {
                let previous = handle.session().info().cur_dir;
                handle.session_mut().set_directory(&target)?;
                let listing = read_listing(&handle);
                Ok::<_, PanelError>((handle, previous, listing))
            },
            move |panels, cx, arrived| match arrived {
                Some(Ok((handle, previous, listing))) => {
                    panels.arrive(cx, side, handle, &previous, listing);
                    then(panels, cx, true);
                }
                Some(Err(error)) => {
                    cx.shell
                        .report_error("Error", format!("Cannot open folder: {error}"));
                    then(panels, cx, false);
                }
                None => then(panels, cx, false),
            },
        );
    }

    pub(crate) fn arrive(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        handle: PanelHandle,
        previous: &str,
        listing: Listing,
    ) {
        let delete_to_trash = cx.settings.system.delete_to_trash;
        let slot = self.slot_mut(side);
        match handle {
            PanelHandle::Local(mut local) => {
                let was_virtual = slot.is_virtual();
                local.set_delete_to_trash(delete_to_trash);
                slot.local = Some(*local);
                slot.set_virtual_panel(None);
                if was_virtual {
                    self.finish_folder_navigation(cx, side, listing, None, 0);
                    return;
                }
            }
            PanelHandle::Virtual(session) => slot.virtual_panel = Some(*session),
        }
        self.finish_directory_change(cx, side, previous, listing);
    }

    pub(crate) fn finish_directory_change(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        previous: &str,
        listing: Listing,
    ) {
        let next = listing.info.cur_dir.clone();
        if previous == next {
            self.apply_listing(cx, side, listing, |_, _| {});
            return;
        }

        let scroll_top = cx.shell.panel(side).scroll_top;
        let positions = &mut self.slot_mut(side).parent_positions;
        if Path::new(&next).parent() == Some(Path::new(previous)) {
            positions.retain(|(dir, _)| dir != previous);
            if positions.len() >= POSITION_LIMIT {
                positions.pop_front();
            }
            positions.push_back((previous.to_owned(), scroll_top));
        }
        let parent = Path::new(previous).parent() == Some(Path::new(&next));
        let focus = parent
            .then(|| {
                Path::new(previous)
                    .file_name()
                    .and_then(|name| name.to_str())
            })
            .flatten()
            .map(str::to_owned);
        let restored_top = if parent {
            positions
                .iter()
                .position(|(dir, _)| *dir == next)
                .and_then(|index| positions.remove(index))
                .map_or(0, |(_, top)| top)
        } else {
            0
        };
        self.finish_folder_navigation(cx, side, listing, focus, restored_top);
    }

    pub(crate) fn finish_folder_navigation(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        listing: Listing,
        focus: Option<String>,
        scroll: usize,
    ) {
        // A reading of the folder that was left would overwrite the new one.
        self.tasks.drop_lane(Lane::Reload(side));
        self.apply_listing(cx, side, listing, move |panels, cx| {
            let panel = cx.shell.panel_mut(side);
            panel.cursor = 0;
            panel.scroll_top = 0;
            panel.tree_cursor = 0;
            if let Some(name) = focus
                && let Some(index) = panel
                    .visible_entries
                    .iter()
                    .position(|entry| entry.name == name.as_str())
            {
                panel.cursor = index;
                panel.scroll_top = scroll.min(index);
            }
            panels.record_current_folder(cx, side);
            if cx.shell.panel(side).view_mode != PanelViewMode::Tree
                && cx.shell.panel(side.opposite()).view_mode == PanelViewMode::Tree
                && !panels.slot(side).is_virtual()
                && let Some(path) = panels.slot(side).local_dir().map(Path::to_path_buf)
            {
                panels.sync_folder_tree(cx, side.opposite(), &path);
            }
        });
    }

    pub(crate) fn record_current_folder(&mut self, cx: &mut Context, side: PanelSide) {
        if self.history.skip_folder {
            return;
        }
        let Some(location) = self.current_folder_location(side) else {
            return;
        };
        if self.history.folders.first() == Some(&location) {
            return;
        }
        self.history.folders.retain(|entry| entry != &location);
        self.history.folders.insert(0, location);
        self.history
            .folders
            .truncate(cx.settings.system.history_limit.max(1));
        if cx.settings.system.save_history {
            let values: Vec<String> = self
                .history
                .folders
                .iter()
                .filter_map(FolderLocation::history_value)
                .collect();
            cx.persist_history_list(HistoryKind::Folder, &values);
        }
    }

    pub(crate) fn current_folder_location(&self, side: PanelSide) -> Option<FolderLocation> {
        let slot = self.slot(side);
        match slot.virtual_panel.as_ref() {
            None => slot
                .local_dir()
                .map(|dir| FolderLocation::Local(dir.to_string_lossy().into_owned())),
            Some(VirtualPanel::Archive(archive)) => Some(FolderLocation::Archive {
                file: archive.archive_path().to_path_buf(),
                directory: archive.current_internal_dir().to_owned(),
            }),
            Some(VirtualPanel::NetFs(session)) => {
                slot.netfs_history_site.clone().map(|mut site| {
                    site.remote_path = session.info().cur_dir;
                    FolderLocation::Remote(site)
                })
            }
            _ => None,
        }
    }

    pub(crate) fn open_folder_history_entry(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        index: usize,
    ) {
        if let Some(entry) = self.history.folders.get(index).cloned() {
            self.open_folder_location(cx, side, entry);
        }
    }

    /// Opens a history entry without moving it to the front of the history.
    pub(crate) fn open_unrecorded_history_entry(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        index: usize,
    ) {
        self.history.skip_folder = true;
        self.open_folder_history_entry(cx, side, index);
        self.history.skip_folder = false;
    }

    pub(crate) fn open_folder_location(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        entry: FolderLocation,
    ) {
        match entry {
            FolderLocation::Local(path) => {
                self.change_local_folder(cx, side, &path);
            }
            FolderLocation::Archive { file, directory } => {
                if matches!(self.slot(side).virtual_panel.as_ref(),
                    Some(VirtualPanel::Archive(archive)) if archive.archive_path() == file)
                {
                    self.change_panel_dir(cx, side, &format!("/{directory}"));
                    return;
                }
                let opener = file_name(&file);
                self.open_archive_then(
                    cx,
                    side,
                    file,
                    directory,
                    Some(opener),
                    "Cannot open archive folder",
                    |_, _, _| {},
                );
            }
            FolderLocation::Remote(site) => {
                let mut identity = site.clone();
                identity.remote_path.clear();
                if self.slot(side).netfs_history_site.as_ref() == Some(&identity) {
                    self.change_panel_dir(cx, side, &site.remote_path);
                } else {
                    let target = NetFsTarget::from_site(&site);
                    self.open_netfs_target_in_panel(cx, side, &target, &site.name);
                }
            }
        }
    }

    /// Opens `directory` of the archive `file` over the panel. `then` learns whether it did.
    #[allow(
        clippy::too_many_arguments,
        reason = "the values one finished step carries"
    )]
    pub(crate) fn open_archive_then(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        file: PathBuf,
        directory: String,
        opener: Option<String>,
        failure: &'static str,
        then: impl FnOnce(&mut Self, &mut Context, bool) + 'static,
    ) {
        self.navigate(
            cx,
            side,
            status("Opening Archive", file.display().to_string()),
            move || {
                let mut archive = ArchiveSession::open(&file)?;
                if !directory.is_empty() {
                    archive.set_directory(&directory)?;
                }
                let handle = PanelHandle::Virtual(Box::new(VirtualPanel::Archive(archive)));
                let listing = read_listing(&handle);
                Ok::<_, PanelError>((handle, listing))
            },
            move |panels, cx, opened| match opened {
                Some(Ok((PanelHandle::Virtual(session), listing))) => {
                    panels.show_virtual_panel(cx, side, *session, listing, opener.as_deref(), None);
                    then(panels, cx, true);
                }
                Some(Err(error)) => {
                    cx.shell
                        .report_error("Error", format!("{failure}: {error}"));
                    then(panels, cx, false);
                }
                _ => {}
            },
        );
    }

    pub(crate) fn folder_shortcut(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        digit: char,
        save: bool,
    ) {
        if save {
            let Some(folder) = self.current_folder_location(side) else {
                return;
            };
            let Some(location) = folder.history_value() else {
                return;
            };
            let mut bookmarks = cx.bookmarks.clone();
            bookmarks
                .bookmarks
                .retain(|entry| entry.hotkey != Some(digit));
            bookmarks.bookmarks.push(BookmarkEntry {
                title: folder.label(),
                location,
                hotkey: Some(digit),
            });
            match cx.config_store.save_bookmarks(&bookmarks) {
                Ok(()) => {
                    cx.bookmarks = bookmarks;
                    cx.shell
                        .set_status(format!("Saved folder bookmark {digit}"));
                }
                // The store's notices report it.
                Err(_) => {}
            }
        } else if let Some(folder) = cx
            .bookmarks
            .bookmarks
            .iter()
            .find(|entry| entry.hotkey == Some(digit))
            .and_then(|entry| FolderLocation::from_history(entry.location.clone()))
        {
            self.open_folder_location(cx, side, folder);
        }
    }

    pub(crate) fn jump_to_panel_root(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        mount_root: bool,
    ) {
        let panel = cx.shell.panel(side);
        if panel.view_mode == PanelViewMode::Tree {
            if let Some(path) = panel.tree_rows.first().map(|row| row.full_path.clone()) {
                self.activate_tree_folder(cx, side, &path);
            }
            return;
        }
        if let Some(session) = self.slot(side).virtual_panel.as_ref() {
            if session.is_at_root() {
                self.leave_virtual_panel(cx, side);
            } else {
                self.change_panel_dir(cx, side, "/");
            }
        } else if mount_root {
            let mount = self.resolve_mount_root(side);
            self.change_panel_dir(cx, side, &mount);
        } else {
            self.change_panel_dir(cx, side, "/");
        }
    }

    pub(crate) fn follow_panel_link(&mut self, cx: &mut Context, side: PanelSide) -> bool {
        let Some(entry) = cx
            .shell
            .panel(side)
            .focused_entry()
            .filter(|entry| entry.is_symlink)
        else {
            return false;
        };
        let Some(dir) = self
            .slot(side)
            .local_dir()
            .filter(|_| !self.slot(side).is_virtual())
        else {
            return false;
        };
        let origin = dir.join(entry.name.as_str());
        match fs::canonicalize(&origin) {
            Ok(target) => {
                let containing = target.parent().unwrap_or(&target).to_path_buf();
                self.change_local_folder_then(
                    cx,
                    side,
                    &containing.to_string_lossy(),
                    move |panels, cx, ok| {
                        if ok {
                            if let Some(name) = target.file_name().and_then(|name| name.to_str()) {
                                panels.focus_panel_entry(cx, side, name);
                            }
                            let returns = &mut panels.slot_mut(side).symlink_returns;
                            if returns.len() >= POSITION_LIMIT {
                                returns.remove(0);
                            }
                            returns.push(origin);
                        }
                    },
                );
            }
            Err(error) => cx
                .shell
                .report_error("Error", format!("Cannot follow symbolic link: {error}")),
        }
        true
    }

    pub(crate) fn return_to_panel_link(&mut self, cx: &mut Context, side: PanelSide) {
        let Some(origin) = self.slot(side).symlink_returns.last().cloned() else {
            return;
        };
        let Some(parent) = origin.parent().map(Path::to_path_buf) else {
            return;
        };
        self.change_local_folder_then(
            cx,
            side,
            &parent.to_string_lossy(),
            move |panels, cx, ok| {
                if ok {
                    if let Some(name) = origin.file_name().and_then(|name| name.to_str()) {
                        panels.focus_panel_entry(cx, side, name);
                    }
                    panels.slot_mut(side).symlink_returns.pop();
                }
            },
        );
    }

    pub(crate) fn open_panel_folder_externally(&mut self, cx: &mut Context, side: PanelSide) {
        let panel = cx.shell.panel(side);
        let folder = if panel.view_mode == PanelViewMode::Tree {
            panel
                .tree_rows
                .get(panel.tree_cursor)
                .map(|row| PathBuf::from(&row.full_path))
        } else {
            self.slot(side)
                .local_dir()
                .filter(|_| !self.slot(side).is_virtual())
                .zip(panel.focused_entry().filter(|entry| entry.is_dir))
                .map(|(dir, entry)| {
                    if entry.name == ".." {
                        dir.to_path_buf()
                    } else {
                        dir.join(entry.name.as_str())
                    }
                })
        };
        if let Some(folder) = folder {
            cx.queue_host_call(HostCall::OpenDefault(folder));
        }
    }
}
