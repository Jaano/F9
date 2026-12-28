//! Panel session, transfer observer, and capability contracts.

use std::path::{Path, PathBuf};

pub use compact_str::CompactString;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by panel and file-transfer operations.
#[derive(Debug, Error)]
pub enum PanelError {
    #[error("operation cancelled")]
    Cancelled,
    #[error("operation not supported: {0}")]
    Unsupported(&'static str),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("already exists: {0}")]
    AlreadyExists(String),
    #[error("i/o error: {0}")]
    Io(String),
}

/// Result alias for panel and file-transfer operations.
pub type PanelResult<T> = Result<T, PanelError>;

/// Single browsable item exposed by any panel module (`localfs`, `arc`, `netfs`, or `tasks`).
///
/// Uses [`CompactString`] so filenames, owners, and short descriptions up to 24 bytes stay inline
/// with zero heap allocations during 100k+ entry directory scans.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelEntry {
    pub name: CompactString,
    pub size: u64,
    pub packed_size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    #[serde(default)]
    pub created_sec: Option<i64>,
    #[serde(default)]
    pub accessed_sec: Option<i64>,
    #[serde(default)]
    pub changed_sec: Option<i64>,
    #[serde(default)]
    pub links: Option<u32>,
    #[serde(default)]
    pub group: CompactString,
    pub mode: u32,
    pub bsd_flags: u32,
    pub crc32: u32,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_hidden: bool,
    pub owner: CompactString,
    pub description: CompactString,
    /// Set on the rows of a process listing.
    #[serde(default)]
    pub process: Option<Box<ProcessColumns>>,
}

/// Values of a process row that the file fields cannot hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessColumns {
    pub pid: i32,
    pub parent_pid: i32,
    /// CPU use in tenths of a percent since the previous listing.
    pub cpu_tenths: Option<u32>,
    pub memory_bytes: Option<u64>,
    pub threads: Option<u32>,
    pub path: CompactString,
}

/// Metadata describing an attached panel session.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelInfo {
    pub module_id: &'static str,
    pub display_name: String,
    pub host_file: Option<PathBuf>,
    pub cur_dir: String,
    pub format: String,
    pub panel_title: String,
    pub add_dots: bool,
    pub use_filter: bool,
    pub use_sort_groups: bool,
    pub use_highlighting: bool,
    pub real_names: bool,
}

/// Link types supported by F9's `Alt+F6` Create Link flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LinkType {
    SymlinkRelative,
    SymlinkAbsolute,
    HardLink,
    MacAlias,
}

/// Copy/Move dialog option capabilities declared by a panel or local filesystem module.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyCapabilities {
    pub overwrite_mode: bool,
    pub multiple_targets: bool,
    pub access_mode: bool,
    pub extended_attributes: bool,
    pub write_through: bool,
    pub sparse_files: bool,
    pub copy_on_write: bool,
    pub symlink_mode: bool,
    pub filter: bool,
    pub target_tree: bool,
}

impl CopyCapabilities {
    pub const fn all() -> Self {
        Self {
            overwrite_mode: true,
            multiple_targets: true,
            access_mode: true,
            extended_attributes: true,
            write_through: true,
            sparse_files: true,
            copy_on_write: true,
            symlink_mode: true,
            filter: true,
            target_tree: true,
        }
    }

    pub const fn none() -> Self {
        Self {
            overwrite_mode: false,
            multiple_targets: false,
            access_mode: false,
            extended_attributes: false,
            write_through: false,
            sparse_files: false,
            copy_on_write: false,
            symlink_mode: false,
            filter: false,
            target_tree: false,
        }
    }

    /// Combines source and destination capabilities for Core's unified Copy/Move dialog.
    pub const fn combine(source: Self, destination: Self) -> Self {
        Self {
            overwrite_mode: source.overwrite_mode && destination.overwrite_mode,
            multiple_targets: source.multiple_targets && destination.multiple_targets,
            access_mode: source.access_mode && destination.access_mode,
            extended_attributes: source.extended_attributes && destination.extended_attributes,
            write_through: source.write_through && destination.write_through,
            sparse_files: source.sparse_files && destination.sparse_files,
            copy_on_write: source.copy_on_write && destination.copy_on_write,
            symlink_mode: source.symlink_mode && destination.symlink_mode,
            filter: source.filter && destination.filter,
            target_tree: destination.target_tree,
        }
    }
}

/// Link creation capabilities declared by a panel module.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkCapabilities {
    pub symlink_relative: bool,
    pub symlink_absolute: bool,
    pub hard_link: bool,
    pub mac_alias: bool,
}

impl LinkCapabilities {
    pub const fn none() -> Self {
        Self {
            symlink_relative: false,
            symlink_absolute: false,
            hard_link: false,
            mac_alias: false,
        }
    }

    pub const fn all_local() -> Self {
        Self {
            symlink_relative: true,
            symlink_absolute: true,
            hard_link: true,
            mac_alias: true,
        }
    }

    pub const fn any(self) -> bool {
        self.symlink_relative || self.symlink_absolute || self.hard_link || self.mac_alias
    }

    pub const fn supports(self, link_type: LinkType) -> bool {
        match link_type {
            LinkType::SymlinkRelative => self.symlink_relative,
            LinkType::SymlinkAbsolute => self.symlink_absolute,
            LinkType::HardLink => self.hard_link,
            LinkType::MacAlias => self.mac_alias,
        }
    }
}

/// Explicit capabilities declared by a panel session.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelCapabilities {
    pub can_copy_out: bool,
    pub can_move_out: bool,
    pub can_copy_in: bool,
    pub can_move_in: bool,
    pub can_rename: bool,
    pub can_delete: bool,
    pub can_make_directory: bool,
    pub custom_delete_confirm: bool,
    pub copy: CopyCapabilities,
    pub links: LinkCapabilities,
}

/// Category of long-running transfer that always displays a cancellable progress dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransferKind {
    Copy,
    Move,
    Delete,
    Wipe,
    Archive,
    Extract,
}

/// Immutable progress snapshot streamed from a transfer worker to `TransferProgress`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferSnapshot {
    pub kind: Option<TransferKind>,
    pub scanning_path: Option<String>,
    pub current_source: String,
    pub current_destination: String,
    pub current_file_bytes: u64,
    pub current_file_total: u64,
    pub total_bytes_done: u64,
    pub total_bytes: u64,
    pub files_done: usize,
    pub total_files: usize,
    pub bytes_per_sec: u64,
}

/// Headless progress & cancellation observer injected by `f9-core` into transfer modules.
pub trait TransferObserver: Send + Sync {
    fn on_scan(&self, path: &str);
    fn on_total_ready(&self, total_bytes: u64, total_files: usize);
    fn on_file_start(&self, source: &str, destination: &str, file_size: u64);
    fn on_bytes_transferred(&self, delta: u64);
    fn on_file_complete(&self, file_size: u64);
    fn is_cancelled(&self) -> bool;
}

/// Uniform panel module contract integrated directly by `f9-core`.
pub trait PanelSession: Send + Sync {
    fn info(&self) -> PanelInfo;
    fn capabilities(&self) -> PanelCapabilities;
    fn list_directory(&self) -> PanelResult<Vec<PanelEntry>>;
    fn set_directory(&mut self, dir: &str) -> PanelResult<()>;

    fn download(
        &self,
        names: &[String],
        dest_dir: &Path,
        move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;

    fn upload(
        &self,
        src_dir: &Path,
        names: &[String],
        move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;

    fn rename(&self, _old_name: &str, _new_name: &str) -> PanelResult<()> {
        Err(PanelError::Unsupported("rename"))
    }

    fn delete(
        &self,
        _names: &[String],
        _observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        Err(PanelError::Unsupported("delete"))
    }

    fn make_directory(&self, _name: &str) -> PanelResult<()> {
        Err(PanelError::Unsupported("make_directory"))
    }

    fn create_link(&self, _target: &str, _link_path: &str, _kind: LinkType) -> PanelResult<()> {
        Err(PanelError::Unsupported("create_link"))
    }

    fn location_key(&self) -> String {
        String::new()
    }

    /// Canonical server identity (without path or secrets) for same-server link checks.
    fn server_key(&self) -> Option<String> {
        None
    }
}

/// Low-level local filesystem transfer & mutation engine driven by `f9-core` flows.
pub trait FileTransferEngine: Send + Sync {
    fn copy_capabilities(&self) -> CopyCapabilities;
    fn link_capabilities(&self) -> LinkCapabilities;

    fn copy_entry(
        &self,
        source: &Path,
        destination: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;

    fn remove_entry(&self, target: &Path, use_trash: bool) -> PanelResult<()>;
    fn create_directory(&self, target: &Path) -> PanelResult<()>;
    fn create_link(&self, target: &Path, link_path: &Path, kind: LinkType) -> PanelResult<()>;
}
