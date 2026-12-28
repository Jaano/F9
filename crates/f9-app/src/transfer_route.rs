//! The panel ends of a transfer or delete: local folders, remote folders and archives.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use f9_contracts::{PanelError, PanelResult, TransferObserver};
use f9_core::{Node, NodeKind, TransferRoute, WriteMode};
use f9_mod_arc::ArchiveSession;
use f9_mod_localfs::{
    CopyOptions, DeleteMode, MacNativeFsHooks, OverwritePolicy, SymlinkCopyMode, append_file,
    copy_entry, copy_metadata, delete_entry,
};
use f9_mod_netfs::NetFsBackend;
use f9_platform::{AttributeEdit, UF_IMMUTABLE_FLAG, lstat_meta, rename_exclusive};

use crate::staging::Staging;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Where paths of one end point.
#[derive(Clone)]
pub(super) enum End {
    Local,
    Remote(Arc<dyn NetFsBackend>),
    /// Paths are relative to the shown folder of the archive. New files collect in `stage`
    /// and enter the archive together.
    Archive {
        session: ArchiveSession,
        stage: PathBuf,
    },
}

pub(super) struct PanelRoute {
    pub source: End,
    pub target: End,
    pub options: CopyOptions,
    /// How a delete removes local items.
    pub remove: DeleteMode,
    pub hooks: Arc<dyn MacNativeFsHooks>,
    listings: HashMap<String, Vec<Node>>,
}

#[allow(clippy::needless_pass_by_value, reason = "used with `map_err`")]
fn io_error(error: std::io::Error) -> PanelError {
    match error.kind() {
        std::io::ErrorKind::NotFound => PanelError::NotFound(error.to_string()),
        std::io::ErrorKind::PermissionDenied => PanelError::PermissionDenied(error.to_string()),
        std::io::ErrorKind::AlreadyExists => PanelError::AlreadyExists(error.to_string()),
        _ => PanelError::Io(error.to_string()),
    }
}

/// The local item at `path`; with `follow`, a link reads as what it points at.
pub(super) fn local_node(path: &Path, follow: bool) -> Option<Node> {
    let stat = lstat_meta(path).ok()?;
    let target = (follow && stat.is_symlink)
        .then(|| fs::metadata(path).ok())
        .flatten();
    let is_dir = target.as_ref().map_or(stat.is_dir, fs::Metadata::is_dir);
    let kind = if target.is_none() && stat.is_symlink {
        NodeKind::Link
    } else if is_dir {
        NodeKind::Folder
    } else {
        NodeKind::File
    };
    Some(Node {
        path: path.to_string_lossy().into_owned(),
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        kind,
        size: match kind {
            NodeKind::Folder => 0,
            _ => target.map_or(stat.size, |meta| meta.len()),
        },
        modified: Some(stat.mtime_sec),
        read_only: stat.mode & 0o200 == 0 || stat.bsd_flags & UF_IMMUTABLE_FLAG != 0,
    })
}

pub(super) fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{}/{name}", folder.trim_end_matches('/'))
    }
}

fn parent_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) => "/",
        Some((parent, _)) => parent,
        None => "",
    }
}

pub(super) fn remote_list(backend: &dyn NetFsBackend, folder: &str) -> PanelResult<Vec<Node>> {
    Ok(backend
        .list(folder)?
        .into_iter()
        .filter(|entry| entry.name != "." && entry.name != "..")
        .map(|entry| Node {
            path: join(folder, &entry.name),
            name: entry.name.to_string(),
            kind: if entry.is_symlink {
                NodeKind::Link
            } else if entry.is_dir {
                NodeKind::Folder
            } else {
                NodeKind::File
            },
            size: if entry.is_dir { 0 } else { entry.size },
            modified: (entry.mtime_sec > 0).then_some(entry.mtime_sec),
            read_only: false,
        })
        .collect())
}

/// A sibling of `path` that does not exist yet, to write before replacing it.
pub(super) fn partial_sibling(path: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{name}.{}.{seq}.f9part", std::process::id()))
}

/// Gives `write` a new path and moves the result over `to` only when it succeeds.
fn replace_with(to: &Path, write: impl FnOnce(&Path) -> PanelResult<()>) -> PanelResult<()> {
    let partial = partial_sibling(to);
    let result = write(&partial).and_then(|()| fs::rename(&partial, to).map_err(io_error));
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

pub(super) fn remove_remote(backend: &dyn NetFsBackend, node: &Node) -> PanelResult<()> {
    if node.kind == NodeKind::Folder {
        for child in remote_list(backend, &node.path)? {
            remove_remote(backend, &child)?;
        }
    }
    backend.delete(&node.path, node.kind == NodeKind::Folder)
}

impl PanelRoute {
    pub fn new(source: End, target: End, options: CopyOptions) -> Self {
        Self {
            source,
            target,
            options,
            remove: DeleteMode::Permanent,
            hooks: Arc::new(f9_mod_localfs::DefaultMacHooks),
            listings: HashMap::new(),
        }
    }

    fn follow(&self) -> bool {
        self.options.symlink_mode == SymlinkCopyMode::FollowLink
    }

    /// Copies a local file or link onto a local path.
    fn copy_local(
        &self,
        node: &Node,
        to: &Path,
        mode: WriteMode,
        observer: &dyn TransferObserver,
    ) -> PanelResult<()> {
        let from = Path::new(&node.path);
        let mut options = CopyOptions {
            overwrite: OverwritePolicy::Fail,
            ..self.options
        };
        if node.kind == NodeKind::Link {
            options.symlink_mode = SymlinkCopyMode::CopyLink;
        }
        let copy = |to: &Path| copy_entry(from, to, options, Some(observer)).map(|_| ());
        if mode != WriteMode::Create {
            make_writable(to);
        }
        let result = match mode {
            // A partial file would make a retry fail.
            WriteMode::Create => copy(to).inspect_err(|error| {
                if !matches!(error, PanelError::AlreadyExists(_)) {
                    let _ = fs::remove_file(to);
                }
            }),
            WriteMode::Replace => replace_with(to, copy),
            WriteMode::Append | WriteMode::Resume => {
                append_file(from, to, mode == WriteMode::Resume, Some(observer))
            }
        };
        // A copied link moves no data, so nothing else reports it.
        if result.is_ok() && node.kind == NodeKind::Link {
            observer.on_bytes_transferred(node.size);
            observer.on_file_complete(node.size);
        }
        result
    }

    /// Fetches a remote file to a local path.
    fn fetch(
        backend: &dyn NetFsBackend,
        from: &Node,
        to: &Path,
        observer: &dyn TransferObserver,
    ) -> PanelResult<()> {
        replace_with(to, |partial| {
            backend.download_file(&from.path, partial, Some(observer))
        })
    }

    /// Puts what was staged into the archive.
    pub fn commit(&mut self, observer: &dyn TransferObserver) -> PanelResult<()> {
        let End::Archive { session, stage } = &self.target else {
            return Ok(());
        };
        let names: Vec<String> = fs::read_dir(stage)
            .map_err(io_error)?
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        if names.is_empty() {
            return Ok(());
        }
        f9_contracts::PanelSession::upload(session, stage, &names, false, Some(&Quiet(observer)))
    }
}

impl TransferRoute for PanelRoute {
    fn children(&mut self, folder: &Node) -> PanelResult<Vec<Node>> {
        match &self.source {
            End::Local => {
                let follow = self.follow();
                let mut nodes = Vec::new();
                for entry in fs::read_dir(&folder.path).map_err(io_error)? {
                    let path = entry.map_err(io_error)?.path();
                    let Some(mut node) = local_node(&path, follow) else {
                        continue;
                    };
                    // A followed link back to a containing folder would never end.
                    if follow
                        && node.kind == NodeKind::Folder
                        && fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_symlink())
                        && fs::canonicalize(&path).is_ok_and(|target| {
                            resolved(Path::new(&folder.path)).starts_with(target)
                        })
                    {
                        node.kind = NodeKind::Link;
                    }
                    nodes.push(node);
                }
                nodes.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(nodes)
            }
            End::Remote(backend) => remote_list(backend.as_ref(), &folder.path),
            End::Archive { .. } => Err(PanelError::Unsupported("archive listing")),
        }
    }

    fn existing(&mut self, path: &str) -> Option<Node> {
        match &self.target {
            End::Local => local_node(Path::new(path), false),
            End::Remote(backend) => {
                let folder = parent_of(path);
                if !self.listings.contains_key(folder) {
                    let listing = remote_list(backend.as_ref(), folder).unwrap_or_default();
                    self.listings.insert(folder.to_owned(), listing);
                }
                self.listings[folder]
                    .iter()
                    .find(|node| node.path == path)
                    .cloned()
            }
            End::Archive { session, .. } => {
                let (is_dir, size, modified) = session.entry(path)?;
                Some(Node {
                    path: path.to_owned(),
                    name: path.rsplit('/').next().unwrap_or(path).to_owned(),
                    kind: if is_dir {
                        NodeKind::Folder
                    } else {
                        NodeKind::File
                    },
                    size,
                    modified: Some(modified),
                    read_only: false,
                })
            }
        }
    }

    fn join(&self, folder: &str, name: &str) -> String {
        join(folder, name)
    }

    fn same_entry(&mut self, from: &Node, to: &str) -> bool {
        match (&self.source, &self.target) {
            (End::Local, End::Local) => {
                let source = Path::new(&from.path);
                let target = Path::new(to);
                differs_in_case(source, target) && lstat_identity(source) == lstat_identity(target)
            }
            _ => false,
        }
    }

    fn overlaps(&mut self, from: &Node, to: &str) -> bool {
        match (&self.source, &self.target) {
            (End::Local, End::Local) => {
                let source = Path::new(&from.path);
                let target = Path::new(to);
                let same = lstat_identity(source)
                    .is_some_and(|identity| lstat_identity(target) == Some(identity));
                let inside = from.kind == NodeKind::Folder
                    && resolved(target).starts_with(resolved(source))
                    && resolved(target) != resolved(source);
                same || inside
            }
            (End::Remote(a), End::Remote(b)) if a.server_key() == b.server_key() => {
                to == from.path || to.starts_with(&format!("{}/", from.path))
            }
            _ => false,
        }
    }

    fn make_dir(&mut self, _from: &Node, to: &str) -> PanelResult<()> {
        match &self.target {
            End::Local => fs::create_dir_all(to).map_err(io_error),
            End::Remote(backend) => {
                backend.mkdir(to)?;
                self.listings.remove(parent_of(to));
                Ok(())
            }
            End::Archive { stage, .. } => fs::create_dir_all(stage.join(to)).map_err(io_error),
        }
    }

    fn finish_dir(&mut self, from: &Node, to: &str) -> PanelResult<()> {
        if matches!((&self.source, &self.target), (End::Local, End::Local)) {
            copy_metadata(Path::new(&from.path), Path::new(to), self.options)?;
        }
        Ok(())
    }

    fn copy(
        &mut self,
        from: &Node,
        to: &str,
        mode: WriteMode,
        observer: &dyn TransferObserver,
    ) -> PanelResult<()> {
        match (&self.source, &self.target) {
            (End::Local, End::Local) => self.copy_local(from, Path::new(to), mode, observer),
            (End::Local, End::Remote(backend)) => {
                backend.upload_file(Path::new(&from.path), to, Some(observer))?;
                self.listings.remove(parent_of(to));
                Ok(())
            }
            (End::Local, End::Archive { stage, .. }) => {
                let staged = stage.join(to);
                let parent = staged.parent().unwrap_or(stage);
                fs::create_dir_all(parent).map_err(io_error)?;
                copy_entry(Path::new(&from.path), &staged, self.options, Some(observer)).map(|_| ())
            }
            (End::Remote(backend), End::Local) => {
                Self::fetch(backend.as_ref(), from, Path::new(to), observer)
            }
            (End::Remote(source), End::Remote(target)) => {
                let staging = Staging::new().map_err(io_error)?;
                let local = staging.0.join(&from.name);
                source.download_file(&from.path, &local, Some(observer))?;
                target.upload_file(&local, to, None)?;
                self.listings.remove(parent_of(to));
                Ok(())
            }
            (End::Remote(backend), End::Archive { stage, .. }) => {
                let staged = stage.join(to);
                let parent = staged.parent().unwrap_or(stage);
                fs::create_dir_all(parent).map_err(io_error)?;
                Self::fetch(backend.as_ref(), from, &staged, observer)
            }
            (End::Archive { .. }, _) => Err(PanelError::Unsupported("archive source")),
        }
    }

    fn remove_target(&mut self, target: &Node) -> PanelResult<()> {
        match &self.target {
            End::Local => delete_entry(
                Path::new(&target.path),
                DeleteMode::Permanent,
                self.hooks.as_ref(),
            ),
            End::Remote(backend) => {
                remove_remote(backend.as_ref(), target)?;
                self.listings.remove(parent_of(&target.path));
                Ok(())
            }
            // Adding to the archive replaces the entry.
            End::Archive { .. } => Ok(()),
        }
    }

    fn remove_source(&mut self, node: &Node) -> PanelResult<()> {
        match &self.source {
            End::Local => {
                let path = Path::new(&node.path);
                if node.read_only {
                    // Wiping writes into the file; removing it only needs the folder.
                    if matches!(self.remove, DeleteMode::SecureWipe { .. })
                        && node.kind == NodeKind::File
                    {
                        make_writable(path);
                    } else {
                        clear_immutable(path);
                    }
                }
                match self.remove {
                    DeleteMode::Trash => self.hooks.trash_item(path),
                    // Folders are emptied first, so that only empty ones are removed here.
                    _ if node.kind == NodeKind::Folder => fs::remove_dir(path).map_err(io_error),
                    mode => delete_entry(path, mode, self.hooks.as_ref()),
                }
            }
            End::Remote(backend) => backend.delete(&node.path, node.kind == NodeKind::Folder),
            End::Archive { .. } => Err(PanelError::Unsupported("archive source")),
        }
    }

    fn rename(&mut self, from: &Node, to: &str, replace: bool) -> PanelResult<bool> {
        match (&self.source, &self.target) {
            (End::Local, End::Local) => {
                let source = Path::new(&from.path);
                let target = Path::new(to);
                let renamed = if replace || differs_in_case(source, target) {
                    fs::rename(source, target)
                } else {
                    rename_exclusive(source, target)
                };
                match renamed {
                    Ok(()) => Ok(true),
                    Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => Ok(false),
                    Err(error) => Err(io_error(error)),
                }
            }
            (End::Remote(a), End::Remote(b)) if a.server_key() == b.server_key() => {
                if replace {
                    return Ok(false);
                }
                a.rename(&from.path, to)?;
                self.listings.remove(parent_of(to));
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn can_append(&self) -> bool {
        matches!((&self.source, &self.target), (End::Local, End::Local))
    }
}

fn lstat_identity(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Whether two paths name one folder entry with different letter case.
fn differs_in_case(a: &Path, b: &Path) -> bool {
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    a.parent() == b.parent()
        && a != b
        && name(a).map(|n| n.to_lowercase()) == name(b).map(|n| n.to_lowercase())
}

/// `path` with the links in its existing part resolved.
fn resolved(path: &Path) -> PathBuf {
    if let Ok(real) = fs::canonicalize(path) {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => resolved(parent).join(name),
        _ => path.to_path_buf(),
    }
}

fn clear_immutable(path: &Path) {
    let edit = AttributeEdit {
        clear_flags: UF_IMMUTABLE_FLAG,
        ..AttributeEdit::default()
    };
    let _ = edit.apply(path);
}

/// Lets the user's answer to overwrite a protected file be applied.
fn make_writable(path: &Path) {
    let edit = AttributeEdit {
        set_mode: 0o200,
        clear_flags: UF_IMMUTABLE_FLAG,
        ..AttributeEdit::default()
    };
    let _ = edit.apply(path);
}

/// Cancels like `0` without counting the archive's own pass over the staged files.
struct Quiet<'a>(&'a dyn TransferObserver);

impl TransferObserver for Quiet<'_> {
    fn on_scan(&self, _path: &str) {}
    fn on_total_ready(&self, _total_bytes: u64, _total_files: usize) {}
    fn on_file_start(&self, _source: &str, _destination: &str, _file_size: u64) {}
    fn on_bytes_transferred(&self, _delta: u64) {}
    fn on_file_complete(&self, _file_size: u64) {}
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}
