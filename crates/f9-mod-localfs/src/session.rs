//! `LocalFsSession` implementing `f9_contracts::PanelSession` and `FileTransferEngine`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use f9_contracts::{
    CompactString, CopyCapabilities, FileTransferEngine, LinkCapabilities, LinkType,
    PanelCapabilities, PanelEntry, PanelError, PanelInfo, PanelResult, PanelSession,
    TransferObserver,
};
use f9_platform::{UF_HIDDEN_FLAG, VolumeInfo, lstat_meta, stat_volume};
use f9_sudo_helper::{SudoClient, SudoDirEntry, SudoRequest, SudoResponse};
use rayon::prelude::*;

const EPERM: i32 = 1;
const EACCES: i32 = 13;

/// Directory entry threshold above which `LocalFsSession::list_directory` fans out `lstat` calls across `rayon`.
const PARALLEL_SCAN_THRESHOLD: usize = 1024;

use crate::ops::{
    DefaultMacHooks, DeleteMode, MacNativeFsHooks, atomic_rename, create_link, delete_entry,
    make_directory,
};
use crate::transfer::{CopyOptions, copy_entry, map_io_error, move_entry};
use crate::watcher::DirectoryWatcher;

/// Active local filesystem panel session with optional `FSEvents` auto-refresh watcher.
pub struct LocalFsSession {
    current_dir: PathBuf,
    watcher: Option<DirectoryWatcher>,
    hooks: Arc<dyn MacNativeFsHooks>,
    copy_options: CopyOptions,
    delete_to_trash: bool,
}

impl std::fmt::Debug for LocalFsSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalFsSession")
            .field("current_dir", &self.current_dir)
            .field("watching", &self.watcher.is_some())
            .field("delete_to_trash", &self.delete_to_trash)
            .finish_non_exhaustive()
    }
}

impl LocalFsSession {
    /// Opens a local filesystem session rooted at `dir`.
    ///
    /// # Errors
    /// Returns [`PanelError`] if `dir` does not exist or is not a directory.
    pub fn open(dir: PathBuf) -> PanelResult<Self> {
        let canonical = fs::canonicalize(&dir).unwrap_or(dir);
        if !canonical.is_dir() {
            return Err(PanelError::NotFound(canonical.display().to_string()));
        }
        let watcher = DirectoryWatcher::watch(&canonical).ok();
        Ok(Self {
            watcher,
            ..Self::unopened(canonical)
        })
    }

    /// A session on `dir` that has not touched the disk. Use it to hold a panel's place while
    /// [`Self::open`] runs on another thread.
    #[must_use]
    pub fn unopened(dir: PathBuf) -> Self {
        Self {
            current_dir: dir,
            watcher: None,
            hooks: Arc::new(DefaultMacHooks),
            copy_options: CopyOptions::default(),
            delete_to_trash: true,
        }
    }

    #[must_use]
    pub fn with_hooks(mut self, hooks: Arc<dyn MacNativeFsHooks>) -> Self {
        self.hooks = hooks;
        self
    }

    #[must_use]
    pub fn with_delete_to_trash(mut self, use_trash: bool) -> Self {
        self.delete_to_trash = use_trash;
        self
    }

    /// A second session on the same folder, without a watcher. Use it to change folder or list
    /// away from the session a panel shows; setting its folder starts its watcher.
    #[must_use]
    pub fn fork(&self) -> Self {
        Self {
            current_dir: self.current_dir.clone(),
            watcher: None,
            hooks: Arc::clone(&self.hooks),
            copy_options: self.copy_options,
            delete_to_trash: self.delete_to_trash,
        }
    }

    /// Updates whether `F8` delete routes through macOS Trash or permanent unlink.
    pub fn delete_permanently(
        &self,
        names: &[String],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        self.delete_with_mode(names, DeleteMode::Permanent, observer)
    }

    fn delete_with_mode(
        &self,
        names: &[String],
        mode: DeleteMode,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        for name in names {
            if observer.is_some_and(TransferObserver::is_cancelled) {
                return Err(PanelError::Cancelled);
            }
            delete_entry(&self.current_dir.join(name), mode, self.hooks.as_ref())?;
        }
        Ok(())
    }

    pub fn set_delete_to_trash(&mut self, use_trash: bool) {
        self.delete_to_trash = use_trash;
    }

    /// Updates default copy/move options for this local session.
    pub fn set_copy_options(&mut self, options: CopyOptions) {
        self.copy_options = options;
    }

    #[must_use]
    pub const fn copy_options(&self) -> CopyOptions {
        self.copy_options
    }

    #[must_use]
    pub fn current_dir(&self) -> &Path {
        &self.current_dir
    }

    /// Returns `true` if `FSEvents` reported changes in `current_dir` since the last poll.
    pub fn poll_watcher_dirty(&self) -> bool {
        self.watcher
            .as_ref()
            .is_some_and(DirectoryWatcher::take_dirty)
    }

    /// Queries volume metadata (`statfs`) for the current directory.
    ///
    /// # Errors
    /// Returns [`PanelError`] if `statfs` fails.
    pub fn volume_info(&self) -> PanelResult<VolumeInfo> {
        stat_volume(&self.current_dir).map_err(map_io_error)
    }

    /// Returns whether file modes, not macOS privacy protection, keep the user out of the
    /// current folder, so that [`Self::list_directory_elevated`] can help.
    #[must_use]
    pub fn needs_elevation(&self) -> bool {
        fs::read_dir(&self.current_dir).is_err_and(|err| err.raw_os_error() == Some(EACCES))
    }

    /// Lists the current folder through the elevated `f9_sudoapp` helper.
    ///
    /// # Errors
    /// Returns [`PanelError`] if IPC fails or the helper cannot read the folder.
    pub fn list_directory_elevated(&self, client: &mut SudoClient) -> PanelResult<Vec<PanelEntry>> {
        let response = client
            .send(&SudoRequest::ListDirectory {
                path: self.current_dir.clone(),
            })
            .map_err(|e| PanelError::Io(format!("sudo helper IPC error: {e}")))?;
        let listed = match response {
            SudoResponse::Entries { entries } => entries,
            SudoResponse::Error { message } => return Err(PanelError::PermissionDenied(message)),
            _ => return Err(PanelError::Io("unexpected sudo helper response".to_owned())),
        };
        let mut entries = self.parent_entry();
        entries.extend(listed.into_iter().map(elevated_panel_entry));
        resolve_account_names(&mut entries);
        Ok(entries)
    }

    fn parent_entry(&self) -> Vec<PanelEntry> {
        self.current_dir
            .parent()
            .map(|_| PanelEntry {
                name: CompactString::const_new(".."),
                is_dir: true,
                ..PanelEntry::default()
            })
            .into_iter()
            .collect()
    }
}

impl PanelSession for LocalFsSession {
    fn info(&self) -> PanelInfo {
        let cur = self.current_dir.display().to_string();
        PanelInfo {
            module_id: "local-filesystem",
            display_name: "Local".to_owned(),
            host_file: None,
            cur_dir: cur.clone(),
            format: "local".to_owned(),
            panel_title: cur,
            add_dots: self.current_dir.parent().is_some(),
            use_filter: true,
            use_sort_groups: true,
            use_highlighting: true,
            real_names: true,
        }
    }

    fn capabilities(&self) -> PanelCapabilities {
        crate::capabilities()
    }

    fn list_directory(&self) -> PanelResult<Vec<PanelEntry>> {
        let mut entries = self.parent_entry();

        let read_dir = fs::read_dir(&self.current_dir).map_err(|err| {
            // EPERM on a readable path means macOS privacy protection (TCC), not file modes.
            if err.raw_os_error() == Some(EPERM) {
                PanelError::PermissionDenied(format!(
                    "{err}. macOS protects this folder; allow F9 under System Settings > \
                     Privacy & Security > Full Disk Access"
                ))
            } else {
                map_io_error(err)
            }
        })?;
        let raw_items: Vec<(OsString, PathBuf)> = read_dir
            .filter_map(Result::ok)
            .map(|item| (item.file_name(), item.path()))
            .collect();

        if raw_items.len() >= PARALLEL_SCAN_THRESHOLD {
            let scanned: Vec<PanelEntry> = raw_items
                .into_par_iter()
                .filter_map(|(fname, path)| build_panel_entry(&fname, &path))
                .collect();
            entries.extend(scanned);
        } else {
            entries.reserve(raw_items.len());
            for (fname, path) in &raw_items {
                if let Some(entry) = build_panel_entry(fname, path) {
                    entries.push(entry);
                }
            }
        }

        resolve_account_names(&mut entries);
        Ok(entries)
    }

    fn set_directory(&mut self, dir: &str) -> PanelResult<()> {
        let next = if dir == ".." {
            self.current_dir
                .parent()
                .map_or_else(|| self.current_dir.clone(), Path::to_path_buf)
        } else {
            let p = Path::new(dir);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.current_dir.join(p)
            }
        };
        let mut logical_path = PathBuf::new();
        for component in next.components() {
            match component {
                std::path::Component::ParentDir => {
                    logical_path.pop();
                }
                std::path::Component::CurDir => {}
                other => logical_path.push(other.as_os_str()),
            }
        }
        // A folder inside an unreadable one cannot be checked; its elevated listing reports errors.
        match fs::metadata(&logical_path) {
            Ok(meta) if !meta.is_dir() => {
                return Err(PanelError::NotFound(logical_path.display().to_string()));
            }
            Err(err) if err.raw_os_error() != Some(EACCES) => return Err(map_io_error(err)),
            _ => {}
        }
        if let Some(w) = &mut self.watcher {
            let _ = w.switch_dir(&logical_path);
        } else {
            self.watcher = DirectoryWatcher::watch(&logical_path).ok();
        }
        self.current_dir = logical_path;
        Ok(())
    }

    fn download(
        &self,
        names: &[String],
        dest_dir: &Path,
        move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        for name in names {
            let src = self.current_dir.join(name);
            let dst = dest_dir.join(name);
            if move_items {
                let _ = move_entry(&src, &dst, self.copy_options, observer)?;
            } else {
                let _ = copy_entry(&src, &dst, self.copy_options, observer)?;
            }
        }
        Ok(())
    }

    fn upload(
        &self,
        src_dir: &Path,
        names: &[String],
        move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        for name in names {
            let src = src_dir.join(name);
            let dst = self.current_dir.join(name);
            if move_items {
                let _ = move_entry(&src, &dst, self.copy_options, observer)?;
            } else {
                let _ = copy_entry(&src, &dst, self.copy_options, observer)?;
            }
        }
        Ok(())
    }

    fn rename(&self, old_name: &str, new_name: &str) -> PanelResult<()> {
        atomic_rename(
            &self.current_dir.join(old_name),
            &self.current_dir.join(new_name),
        )
    }

    fn delete(&self, names: &[String], observer: Option<&dyn TransferObserver>) -> PanelResult<()> {
        let mode = if self.delete_to_trash {
            DeleteMode::Trash
        } else {
            DeleteMode::Permanent
        };
        self.delete_with_mode(names, mode, observer)
    }

    fn make_directory(&self, name: &str) -> PanelResult<()> {
        make_directory(&self.current_dir.join(name), true)
    }

    fn create_link(&self, target: &str, link_path: &str, kind: LinkType) -> PanelResult<()> {
        let target_path = if Path::new(target).is_absolute() {
            PathBuf::from(target)
        } else {
            self.current_dir.join(target)
        };
        let link = if Path::new(link_path).is_absolute() {
            PathBuf::from(link_path)
        } else {
            self.current_dir.join(link_path)
        };
        create_link(&target_path, &link, kind, self.hooks.as_ref())
    }

    fn location_key(&self) -> String {
        self.current_dir.display().to_string()
    }
}

impl FileTransferEngine for LocalFsSession {
    fn copy_capabilities(&self) -> CopyCapabilities {
        CopyCapabilities::all()
    }

    fn link_capabilities(&self) -> LinkCapabilities {
        LinkCapabilities::all_local()
    }

    fn copy_entry(
        &self,
        source: &Path,
        destination: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let _ = copy_entry(source, destination, self.copy_options, observer)?;
        Ok(())
    }

    fn remove_entry(&self, target: &Path, use_trash: bool) -> PanelResult<()> {
        let mode = if use_trash {
            DeleteMode::Trash
        } else {
            DeleteMode::Permanent
        };
        delete_entry(target, mode, self.hooks.as_ref())
    }

    fn create_directory(&self, target: &Path) -> PanelResult<()> {
        make_directory(target, true)
    }

    fn create_link(&self, target: &Path, link_path: &Path, kind: LinkType) -> PanelResult<()> {
        create_link(target, link_path, kind, self.hooks.as_ref())
    }
}

fn resolve_account_name(
    field: &mut CompactString,
    cache: &mut HashMap<u32, CompactString>,
    lookup: impl FnOnce(u32) -> Option<String>,
) {
    if let Ok(id) = field.parse() {
        *field = cache
            .entry(id)
            .or_insert_with(|| lookup(id).map_or_else(|| field.clone(), CompactString::from))
            .clone();
    }
}

fn resolve_account_names(entries: &mut [PanelEntry]) {
    let mut owners = HashMap::new();
    let mut groups = HashMap::new();
    for entry in entries {
        resolve_account_name(&mut entry.owner, &mut owners, f9_platform::apfs::user_name);
        resolve_account_name(&mut entry.group, &mut groups, f9_platform::apfs::group_name);
    }
}

fn elevated_panel_entry(item: SudoDirEntry) -> PanelEntry {
    let name = CompactString::from(item.name);
    let is_hidden = name.starts_with('.') || (item.bsd_flags & UF_HIDDEN_FLAG) != 0;
    PanelEntry {
        name,
        size: item.size,
        packed_size: item.blocks_bytes,
        mtime_sec: item.mtime_sec,
        mtime_nsec: item.mtime_nsec,
        created_sec: Some(item.created_sec),
        accessed_sec: Some(item.accessed_sec),
        changed_sec: Some(item.changed_sec),
        links: Some(item.links),
        group: CompactString::from(item.gid.to_string()),
        mode: item.mode,
        bsd_flags: item.bsd_flags,
        crc32: 0,
        is_dir: item.is_dir,
        is_symlink: item.is_symlink,
        is_hidden,
        owner: CompactString::from(item.uid.to_string()),
        description: item
            .link_target
            .map(|target| CompactString::from(format!("-> {target}")))
            .unwrap_or_default(),
        process: None,
    }
}

fn build_panel_entry(fname: &std::ffi::OsStr, path: &Path) -> Option<PanelEntry> {
    let name: CompactString = match fname.to_str() {
        Some(s) => CompactString::new(s),
        None => CompactString::from(fname.to_string_lossy()),
    };
    let st = lstat_meta(path).ok()?;
    let is_dir = if st.is_symlink {
        fs::metadata(path).is_ok_and(|m| m.is_dir())
    } else {
        st.is_dir
    };
    let description = if st.is_symlink {
        fs::read_link(path).map_or_else(
            |_| CompactString::default(),
            |t| {
                let mut s = CompactString::new("-> ");
                let _ = write!(s, "{}", t.display());
                s
            },
        )
    } else {
        CompactString::default()
    };
    let owner = CompactString::from(st.uid.to_string());
    let group = CompactString::from(st.gid.to_string());
    let is_hidden = name.starts_with('.') || (st.bsd_flags & UF_HIDDEN_FLAG) != 0;

    Some(PanelEntry {
        name,
        size: st.size,
        packed_size: st.blocks_bytes,
        mtime_sec: st.mtime_sec,
        mtime_nsec: st.mtime_nsec,
        created_sec: Some(st.created_sec),
        accessed_sec: Some(st.accessed_sec),
        changed_sec: Some(st.changed_sec),
        links: Some(st.links),
        group,
        mode: st.mode,
        bsd_flags: st.bsd_flags,
        crc32: 0,
        is_dir,
        is_symlink: st.is_symlink,
        is_hidden,
        owner,
        description,
        process: None,
    })
}
