//! The two file panels: what they show, how they move, and the panel dialogs.

mod actions;
mod attributes;
mod dialogs;
mod folder_size;
mod info;
mod listing;
mod navigation;
mod open;
mod paths;
mod quick_view;
mod rename;
mod slot;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use f9_contracts::PanelResult;
use f9_core::{FileFilter, LocationItem, SharedJob};
use f9_mod_localfs::LocalFsSession;
use f9_mod_netfs::{KeyPassphrase, NetFsTarget, PassphraseRequest, SshHostKeyChallenge};
use f9_tui::PanelSide;

use crate::background::Lane;
use crate::context::Context;
use crate::jobs::JobOutcome;
use crate::tasking::{TaskOwner, Tasks};

pub(crate) use actions::{FolderBrowser, apply_shell_line, input_value};
pub(crate) use listing::ElevatedListing;
pub(crate) use navigation::FolderLocation;
pub(crate) use rename::{BatchRename, RenameOutcome};
pub(crate) use slot::{PanelHandle, PanelSlot, VirtualPanel};

use navigation::TreeExpansion;
use slot::{Listing, read_listing};

pub type CustomEjectHook = Arc<dyn Fn(&str) -> PanelResult<()> + Send + Sync>;

/// Changes that keep arriving have a folder read again at most this often.
const CHANGE_RELOAD_INTERVAL: Duration = Duration::from_millis(50);

/// A file operation a panel dialog asks for.
pub(crate) struct PendingJob {
    pub shared: SharedJob,
    pub work: Box<dyn FnOnce(&SharedJob) -> JobOutcome + Send>,
}

pub(crate) struct EjectVolumeHook(pub(crate) CustomEjectHook);

impl std::fmt::Debug for EjectVolumeHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EjectVolumeHook(..)")
    }
}

/// Data the Change Location dialog returns when it closes.
#[derive(Debug, Clone)]
pub(crate) struct LocationContext {
    pub(crate) side: PanelSide,
    pub(crate) items: Vec<LocationItem>,
    pub(crate) other_panel: Option<FolderLocation>,
}

/// Data the SSH host key prompt returns when it closes.
#[derive(Debug, Clone)]
struct HostKeyContext {
    side: PanelSide,
    target: NetFsTarget,
    challenge: SshHostKeyChallenge,
    skip_history: bool,
}

/// The side an address is typed for, and the names that are SSH hosts.
#[derive(Clone)]
pub(crate) struct AddressContext {
    pub(crate) side: PanelSide,
    pub(crate) aliases: Vec<String>,
}

/// A connection that waits for the passphrase of a private key.
#[derive(Clone)]
struct PassphraseContext {
    side: PanelSide,
    target: NetFsTarget,
    key: PathBuf,
    skip_history: bool,
}

/// Visited folders, newest last.
#[derive(Debug, Default)]
struct Histories {
    folders: Vec<FolderLocation>,
    /// Set while opening a folder from history so the visit is not recorded again.
    skip_folder: bool,
}

/// Replacements for platform services; tests set them to avoid touching the system.
#[derive(Debug, Default)]
struct PlatformOverrides {
    known_hosts: Option<PathBuf>,
    eject_volume: Option<EjectVolumeHook>,
}

/// Identifies a file of a panel as Quick View fetched it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct QuickViewKey {
    side: PanelSide,
    path: String,
    size: u64,
    mtime_sec: i64,
}

#[derive(Debug)]
pub(crate) struct Panels {
    /// Left then right; index with `PanelSide::index`.
    slots: [PanelSlot; 2],
    filters: [Option<FileFilter>; 2],
    last_select_mask: String,
    info_jobs: [Option<info::InfoJob>; 2],
    history: Histories,
    overrides: PlatformOverrides,
    folder_browser: Option<FolderBrowser>,
    tree_expansion: Option<TreeExpansion>,
    /// The remote or archive file that Quick View shows or is fetching.
    quick_view_key: Option<QuickViewKey>,
    /// The `F3` scan, with its panel and that panel's folder title.
    size_scan: Option<(PanelSide, String, folder_size::FolderScan)>,
    /// The Quick View scan, keyed by folder.
    quick_scan: Option<(String, folder_size::FolderScan)>,
    attribute_job: Option<attributes::AttributeJob>,
    tasks: Tasks<Self>,
    /// When a change on disk last had each folder read again.
    change_reloads: [Option<Instant>; 2],
}

impl TaskOwner for Panels {
    fn tasks(&mut self) -> &mut Tasks<Self> {
        &mut self.tasks
    }
}

impl Panels {
    /// Panels over placeholder sessions until `open_local_panel` gives them their folders.
    pub(crate) fn new(left: LocalFsSession, right: LocalFsSession) -> Self {
        Self {
            slots: [
                PanelSlot::with_local(Some(left)),
                PanelSlot::with_local(Some(right)),
            ],
            filters: [None, None],
            last_select_mask: "*".to_owned(),
            info_jobs: [None, None],
            history: Histories::default(),
            overrides: PlatformOverrides::default(),
            folder_browser: None,
            tree_expansion: None,
            quick_view_key: None,
            size_scan: None,
            quick_scan: None,
            attribute_job: None,
            tasks: Tasks::default(),
            change_reloads: [None; 2],
        }
    }

    /// Whether a scan or load is running whose progress the screen follows.
    pub(crate) fn is_working(&self) -> bool {
        self.tree_expansion.is_some()
            || self.attribute_job.is_some()
            || self.size_scan.is_some()
            || self
                .quick_scan
                .as_ref()
                .is_some_and(|(_, scan)| scan.is_running())
            || self.info_jobs.iter().flatten().any(info::InfoJob::is_loading)
            // Twice the interval, so that a change held back at its very end still gets a frame.
            || self
                .change_reloads
                .iter()
                .flatten()
                .any(|at| at.elapsed() < CHANGE_RELOAD_INTERVAL * 2)
    }

    pub(crate) const fn slot(&self, side: PanelSide) -> &PanelSlot {
        &self.slots[side.index()]
    }

    const fn slot_mut(&mut self, side: PanelSide) -> &mut PanelSlot {
        &mut self.slots[side.index()]
    }

    /// Shows `session` as the local folder of `side`, without reading it.
    pub(crate) fn set_local(&mut self, side: PanelSide, session: Option<LocalFsSession>) {
        *self.slot_mut(side) = PanelSlot::with_local(session);
    }

    pub(crate) fn swap_sides(&mut self) {
        self.slots.swap(0, 1);
        self.filters.swap(0, 1);
    }

    pub(crate) fn close_folder_browser(&mut self) {
        self.folder_browser = None;
    }

    pub(crate) fn set_delete_to_trash(&mut self, delete_to_trash: bool) {
        for slot in &mut self.slots {
            if let Some(local) = slot.local.as_mut() {
                local.set_delete_to_trash(delete_to_trash);
            }
        }
    }

    pub(crate) fn have_local_folders(&self) -> bool {
        self.slots.iter().all(|slot| slot.local.is_some())
    }

    pub(crate) fn set_folder_history(&mut self, values: Vec<String>) {
        self.history.folders = values
            .into_iter()
            .filter_map(FolderLocation::from_history)
            .collect();
    }

    pub(crate) fn folder_history_labels(&self) -> Vec<String> {
        self.history
            .folders
            .iter()
            .map(FolderLocation::label)
            .collect()
    }

    pub(crate) fn folder_history_label(&self, index: usize) -> Option<String> {
        self.history.folders.get(index).map(FolderLocation::label)
    }
}

#[cfg(test)]
impl Panels {
    pub(crate) fn folder_history(&self) -> &[FolderLocation] {
        &self.history.folders
    }

    pub(crate) fn add_folder_history(&mut self, index: usize, location: FolderLocation) {
        self.history.folders.insert(index, location);
    }

    pub(crate) fn set_folder_tree(&mut self, side: PanelSide, root: PathBuf) {
        self.slot_mut(side).folder_tree = Some(FolderBrowser::new(root));
    }

    pub(crate) fn set_known_hosts(&mut self, path: PathBuf) {
        self.overrides.known_hosts = Some(path);
    }

    pub(crate) fn set_eject_hook(&mut self, hook: CustomEjectHook) {
        self.overrides.eject_volume = Some(EjectVolumeHook(hook));
    }

    pub(crate) fn close_virtual(&mut self, side: PanelSide) {
        self.slot_mut(side).set_virtual_panel(None);
    }

    pub(crate) fn listed_directory(&self, side: PanelSide) -> Option<String> {
        self.slot(side).listed_directory.clone()
    }

    pub(crate) const fn size_scan_runs(&self) -> bool {
        self.size_scan.is_some()
    }

    pub(crate) const fn attribute_job_runs(&self) -> bool {
        self.attribute_job.is_some()
    }

    pub(crate) const fn tree_expansion_runs(&self) -> bool {
        self.tree_expansion.is_some()
    }
}
