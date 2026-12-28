//! What the components work with: the screen, the settings and the runtime's services.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use f9_contracts::{
    AppSettings, AssociationsFile, BookmarksFile, HistoryEntry, HistoryFile, HistoryKind,
    SitesFile, UserMenuFile,
};
use f9_core::{ConfigStore, LocationCommandStats};
use f9_tui::TuiShell;

use crate::DirtyRect;
use crate::elevation::SudoSessionManager;
use crate::events::Event;
use crate::host::{Host, HostCall, Outbox, PasteTarget};

/// Shared by every component and owned by none of them.
#[derive(Debug)]
pub(crate) struct Context {
    pub shell: TuiShell,
    pub settings: AppSettings,
    pub config_store: ConfigStore,
    pub sites: SitesFile,
    pub associations: AssociationsFile,
    pub user_menu: UserMenuFile,
    pub bookmarks: BookmarksFile,
    pub location_stats: LocationCommandStats,
    pub host: Arc<dyn Host>,
    pub sudo: SudoSessionManager,
    pub outbox: Outbox,
    /// Waiting for the runtime to pass them on.
    pub events: VecDeque<Event>,
    /// The regions of the grid that changed with its last generation.
    pub dirty_cache: Vec<DirtyRect>,
    pub last_copied_text: Option<String>,
    /// How long the GUI thread waits for a task before it goes on.
    pub task_grace: Duration,
}

impl Context {
    pub(crate) fn sync_dirty_cache(&mut self) {
        self.dirty_cache.clear();
        for rect in self.shell.last_dirty_rects() {
            self.dirty_cache.push(DirtyRect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            });
        }
    }

    /// Draws the screen and notes what changed.
    pub(crate) fn redraw(&mut self) {
        self.shell.render();
        self.sync_dirty_cache();
    }

    pub(crate) fn queue_host_call(&mut self, call: HostCall) {
        self.outbox.push(call);
    }

    pub(crate) fn set_clipboard_text(&mut self, text: String) {
        self.queue_host_call(HostCall::SetClipboard(text.clone()));
        self.last_copied_text = Some(text);
    }

    pub(crate) fn request_paste(&mut self, into: PasteTarget) {
        let fallback = self.last_copied_text.clone();
        self.queue_host_call(HostCall::Paste { into, fallback });
    }

    pub(crate) fn emit(&mut self, event: Event) {
        self.events.push_back(event);
    }

    /// The entries of a history list, or `None` when histories are not saved.
    fn history_file(&self, items: &[String]) -> Option<HistoryFile> {
        if !self.settings.system.save_history {
            return None;
        }
        let limit = self.settings.system.history_limit.max(1);
        let now_sec = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let entries = items
            .iter()
            .take(limit)
            .map(|value| HistoryEntry {
                value: value.clone(),
                timestamp_sec: now_sec,
                locked: false,
            })
            .collect();
        Some(HistoryFile {
            schema: f9_contracts::CONFIG_SCHEMA_VERSION,
            entries,
        })
    }

    pub(crate) fn persist_history_list(&self, kind: HistoryKind, items: &[String]) {
        if let Some(file) = self.history_file(items) {
            let _ = self.config_store.save_history(kind, &file);
        }
    }

    pub(crate) fn persist_named_history_list(&self, name: &str, items: &[String]) {
        if let Some(file) = self.history_file(items) {
            let _ = self.config_store.save_named_history(name, &file);
        }
    }

    pub(crate) fn persist_command_history(&self) {
        self.persist_history_list(HistoryKind::Command, &self.shell.command_line().history);
    }
}
