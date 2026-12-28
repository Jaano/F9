//! A panel's sessions: what a slot shows and the copies that tasks work on.

use std::path::{Path, PathBuf};

use f9_contracts::{PanelEntry, PanelInfo, PanelResult, PanelSession};
use f9_mod_arc::ArchiveSession;
use f9_mod_localfs::LocalFsSession;
use f9_mod_netfs::NetFsSession;
use f9_mod_tasks::TaskManagerSession;
use f9_tui::PanelVolumeStats;

use super::actions::FolderBrowser;
use super::navigation::VirtualPanelParent;
use crate::find::FindResultsPanelSession;

#[derive(Debug, Clone)]
pub(crate) enum VirtualPanel {
    Archive(ArchiveSession),
    NetFs(NetFsSession),
    Tasks(TaskManagerSession),
    FindResults(FindResultsPanelSession),
}

impl VirtualPanel {
    pub(crate) fn as_session(&self) -> &dyn PanelSession {
        match self {
            Self::Archive(s) => s,
            Self::NetFs(s) => s,
            Self::Tasks(s) => s,
            Self::FindResults(s) => s,
        }
    }

    pub(crate) fn as_session_mut(&mut self) -> &mut dyn PanelSession {
        match self {
            Self::Archive(s) => s,
            Self::NetFs(s) => s,
            Self::Tasks(s) => s,
            Self::FindResults(s) => s,
        }
    }

    pub(crate) fn is_at_root(&self) -> bool {
        match self {
            Self::Archive(s) => s.current_internal_dir().is_empty(),
            Self::NetFs(s) => s.info().cur_dir == "/",
            Self::Tasks(_) | Self::FindResults(_) => true,
        }
    }
}

/// Polymorphic panel slot retaining the underlying local filesystem session when a virtual
/// module (`ArchiveSession`, `NetFsSession`, or `TaskManagerSession`) is overlaid.
#[derive(Debug, Default)]
pub(crate) struct PanelSlot {
    pub(super) local: Option<LocalFsSession>,
    pub(super) virtual_panel: Option<VirtualPanel>,
    pub(super) listed_directory: Option<String>,
    pub(super) parent_positions: std::collections::VecDeque<(String, usize)>,
    pub(super) virtual_parents: Vec<VirtualPanelParent>,
    pub(super) symlink_returns: Vec<PathBuf>,
    pub(super) netfs_history_site: Option<f9_contracts::NetFsSite>,
    pub(super) folder_tree: Option<FolderBrowser>,
    /// Of the local folder, from its last reading.
    pub(super) mount_point: Option<String>,
}

impl PanelSlot {
    pub(super) fn with_local(local: Option<LocalFsSession>) -> Self {
        Self {
            local,
            ..Self::default()
        }
    }

    pub(super) fn set_virtual_panel(&mut self, panel: Option<VirtualPanel>) {
        if self.virtual_panel.is_some() || panel.is_some() {
            self.listed_directory = None;
            self.parent_positions.clear();
            self.netfs_history_site = None;
        }
        if panel.is_none() {
            self.virtual_parents.clear();
        }
        self.virtual_panel = panel;
    }

    pub(crate) fn as_session(&self) -> Option<&dyn PanelSession> {
        if let Some(vp) = self.virtual_panel.as_ref() {
            Some(vp.as_session())
        } else {
            self.local.as_ref().map(|s| s as &dyn PanelSession)
        }
    }

    /// A copy of the shown session for a task to work on.
    pub(crate) fn fork(&self) -> Option<PanelHandle> {
        match self.virtual_panel.as_ref() {
            Some(panel) => Some(PanelHandle::Virtual(Box::new(panel.clone()))),
            None => self
                .local
                .as_ref()
                .map(|local| PanelHandle::Local(Box::new(local.fork()))),
        }
    }

    pub(crate) const fn is_virtual(&self) -> bool {
        self.virtual_panel.is_some()
    }

    pub(crate) fn local_dir(&self) -> Option<&Path> {
        self.local.as_ref().map(LocalFsSession::current_dir)
    }

    /// What lies over the local folder.
    pub(crate) const fn virtual_panel(&self) -> Option<&VirtualPanel> {
        self.virtual_panel.as_ref()
    }
}

/// A panel's session, or a copy of it that a task works on.
#[derive(Debug)]
pub(crate) enum PanelHandle {
    Local(Box<LocalFsSession>),
    Virtual(Box<VirtualPanel>),
}

impl PanelHandle {
    pub(crate) fn session(&self) -> &dyn PanelSession {
        match self {
            Self::Local(local) => local.as_ref(),
            Self::Virtual(panel) => panel.as_session(),
        }
    }

    pub(crate) fn session_mut(&mut self) -> &mut dyn PanelSession {
        match self {
            Self::Local(local) => local.as_mut(),
            Self::Virtual(panel) => panel.as_session_mut(),
        }
    }
}

/// A folder as read from its session.
#[derive(Debug)]
pub(crate) struct Listing {
    pub(crate) info: PanelInfo,
    pub(crate) entries: PanelResult<Vec<PanelEntry>>,
    pub(crate) volume: Option<PanelVolumeStats>,
    /// File modes keep the user out, so the elevated helper can list the folder.
    pub(crate) needs_elevation: bool,
}

/// Call on a task thread.
pub(crate) fn read_listing(handle: &PanelHandle) -> Listing {
    let session = handle.session();
    let entries = session.list_directory();
    let (volume, needs_elevation) = match handle {
        PanelHandle::Local(local) => (
            local.volume_info().ok().map(|volume| PanelVolumeStats {
                mount_point: volume.mount_point,
                fs_type: volume.fs_type,
                total_bytes: volume.total_bytes,
                available_bytes: volume.available_bytes,
                is_apfs: volume.is_apfs,
            }),
            entries.is_err() && local.needs_elevation(),
        ),
        PanelHandle::Virtual(_) => (None, false),
    };
    Listing {
        info: session.info(),
        entries,
        volume,
        needs_elevation,
    }
}
