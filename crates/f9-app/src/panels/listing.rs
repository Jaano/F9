//! Reading the shown folders and putting them on screen.

#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use super::*;
use crate::events::Event;
#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use crate::*;

/// What runs once a listing is on screen.
type Continuation = Box<dyn FnOnce(&mut Panels, &mut Context)>;

/// A folder only the elevated helper can list.
pub(crate) struct ElevatedListing {
    side: PanelSide,
    listing: Listing,
    entering: bool,
    then: Continuation,
}

impl std::fmt::Debug for ElevatedListing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElevatedListing")
            .field("side", &self.side)
            .finish_non_exhaustive()
    }
}

impl Panels {
    /// Reads the local folders again that changed on disk, as far as the user wants that.
    pub(crate) fn reload_changed(&mut self, cx: &mut Context) {
        if !cx.settings.panels.auto_update_enabled {
            return;
        }
        for side in PanelSide::BOTH {
            if cx.shell.panel(side).raw_entries.len() > cx.settings.panels.auto_update_limit {
                continue;
            }
            // The change stays flagged while the folder is read or was just read.
            let just_read = self.change_reloads[side.index()]
                .is_some_and(|at| at.elapsed() < CHANGE_RELOAD_INTERVAL);
            if just_read || self.tasks.is_busy(Lane::Reload(side)) {
                continue;
            }
            let slot = self.slot(side);
            if !slot.is_virtual()
                && slot
                    .local
                    .as_ref()
                    .is_some_and(LocalFsSession::poll_watcher_dirty)
            {
                self.change_reloads[side.index()] = Some(Instant::now());
                let grace = cx.task_grace.min(PASSIVE_GRACE);
                self.reload_panel(cx, side, grace, |_, _| {});
            }
        }
    }

    /// Refreshes a single panel's directory entries, volume stats (`InfoList`), and `TreeList`.
    pub(crate) fn refresh_panel(&mut self, cx: &mut Context, side: PanelSide) {
        self.refresh_panel_then(cx, side, |_, _| {});
    }

    /// Reads the folder `side` shows again; `then` runs once the new listing is on screen.
    pub(crate) fn refresh_panel_then(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        then: impl FnOnce(&mut Self, &mut Context) + 'static,
    ) {
        self.reload_panel(cx, side, cx.task_grace, then);
    }

    pub(crate) fn reload_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        grace: Duration,
        then: impl FnOnce(&mut Self, &mut Context) + 'static,
    ) {
        let Some(handle) = self.slot(side).fork() else {
            return;
        };
        let title = handle.session().info().panel_title;
        self.run_task_waiting(
            cx,
            grace,
            Lane::Reload(side),
            Some(status("Reading Folder", title)),
            move |_| read_listing(&handle),
            move |panels, cx, listing| {
                if let Some(listing) = listing {
                    panels.apply_listing(cx, side, listing, then);
                }
            },
        );
    }

    /// Shows a folder that was read for `side`.
    pub(crate) fn apply_listing(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        listing: Listing,
        then: impl FnOnce(&mut Self, &mut Context) + 'static,
    ) {
        let slot = self.slot_mut(side);
        let directory_changed = slot.listed_directory.as_ref() != Some(&listing.info.cur_dir);
        slot.listed_directory = Some(listing.info.cur_dir.clone());
        if let Some(volume) = &listing.volume {
            slot.mount_point = Some(volume.mount_point.clone());
        }
        if listing.needs_elevation
            && matches!(listing.entries, Err(PanelError::PermissionDenied(_)))
        {
            self.list_elevated(cx, side, listing, directory_changed, then);
        } else {
            self.show_listing(cx, side, listing, directory_changed);
            then(self, cx);
        }
    }

    pub(crate) fn show_listing(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        listing: Listing,
        directory_changed: bool,
    ) {
        let info = listing.info;
        let mut entries = listing.entries.unwrap_or_else(|error| {
            if directory_changed {
                cx.shell
                    .report_error("Error", format!("Cannot read folder contents: {error}"));
            }
            Vec::new()
        });
        if info.add_dots && entries.first().is_none_or(|entry| entry.name != "..") {
            entries.insert(
                0,
                f9_contracts::PanelEntry {
                    name: "..".into(),
                    is_dir: true,
                    ..f9_contracts::PanelEntry::default()
                },
            );
        }

        let filter_active = if let Some(filter) = self.panel_filter(side) {
            entries.retain(|entry| filter.matches_item(entry));
            true
        } else {
            false
        };

        if self
            .quick_view_key
            .as_ref()
            .is_some_and(|key| key.side == side)
        {
            self.quick_view_key = None;
        }
        let panel = cx.shell.panel_mut(side);
        if directory_changed {
            panel.selected.clear();
            panel.previous_selected.clear();
            panel.measured.clear();
        }
        panel.filter_active = filter_active;
        panel.home_dir = std::env::var("HOME").unwrap_or_default();
        panel.set_entries(info.panel_title, entries);
        panel.volume_stats = listing.volume.unwrap_or_default();
        if let Some(job) = &mut self.info_jobs[side.opposite().index()] {
            job.mark_stale();
        }
        if panel.view_mode == PanelViewMode::Tree {
            let focus = panel
                .tree_rows
                .get(panel.tree_cursor)
                .map(|row| PathBuf::from(&row.full_path));
            self.render_panel_tree(cx, side, focus.as_deref());
        }
        self.sync_active_copy_capabilities(cx);
    }

    /// Lists an unreadable local folder through `f9_sudoapp`. Asks for the password only when
    /// `entering`; the current listing stays when a refresh finds no running helper. The folder
    /// shows empty while the password is asked for.
    pub(crate) fn list_elevated(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        mut listing: Listing,
        entering: bool,
        then: impl FnOnce(&mut Self, &mut Context) + 'static,
    ) {
        let ttl = cx.settings.system.sudo_password_expiration_secs;
        if let Some(client) = cx.sudo.live_client(ttl) {
            return self.read_elevated(cx, side, listing, client, entering, then);
        }
        if !entering {
            return;
        }
        if !cx.settings.system.sudo_enabled {
            listing.entries = Err(PanelError::PermissionDenied(
                "enable Administrator Elevation in Settings -> System to open it with sudo"
                    .to_owned(),
            ));
            self.show_listing(cx, side, listing, entering);
            return then(self, cx);
        }
        let waiting = Listing {
            info: listing.info.clone(),
            entries: Ok(Vec::new()),
            volume: listing.volume.clone(),
            needs_elevation: false,
        };
        self.show_listing(cx, side, waiting, entering);
        cx.emit(Event::ElevateListing(Box::new(ElevatedListing {
            side,
            listing,
            entering,
            then: Box::new(then),
        })));
    }

    /// Lists the folder of `request` with the helper it asked for.
    pub(crate) fn finish_elevated_listing(
        &mut self,
        cx: &mut Context,
        request: ElevatedListing,
        client: PanelResult<SudoClient>,
    ) {
        let ElevatedListing {
            side,
            mut listing,
            entering,
            then,
        } = request;
        if self.slot(side).listed_directory.as_ref() != Some(&listing.info.cur_dir) {
            return;
        }
        match client {
            Ok(client) => self.read_elevated(cx, side, listing, client, entering, then),
            Err(error) => {
                listing.entries = Err(error);
                self.show_listing(cx, side, listing, entering);
                then(self, cx);
            }
        }
    }

    pub(crate) fn read_elevated(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        mut listing: Listing,
        mut client: SudoClient,
        entering: bool,
        then: impl FnOnce(&mut Self, &mut Context) + 'static,
    ) {
        let Some(local) = self.slot(side).local.as_ref().map(LocalFsSession::fork) else {
            return;
        };
        self.run_task(
            cx,
            Lane::Reload(side),
            status("Reading Folder", listing.info.panel_title.clone()),
            move |_| local.list_directory_elevated(&mut client),
            move |panels, cx, entries| {
                if let Some(entries) = entries {
                    listing.entries = entries;
                    panels.show_listing(cx, side, listing, entering);
                    then(panels, cx);
                }
            },
        );
    }

    pub(crate) const fn panel_filter(&self, side: PanelSide) -> Option<&FileFilter> {
        self.filters[side.index()].as_ref()
    }

    pub(crate) const fn panel_filter_mut(&mut self, side: PanelSide) -> &mut Option<FileFilter> {
        &mut self.filters[side.index()]
    }

    pub(crate) fn sync_active_copy_capabilities(&mut self, cx: &mut Context) {
        let active = cx.shell.active_panel();
        let opp = active.opposite();
        cx.shell.set_copy_capabilities(
            match (self.slot(active).as_session(), self.slot(opp).as_session()) {
                (Some(src), Some(dst)) => f9_contracts::CopyCapabilities::combine(
                    src.capabilities().copy,
                    dst.capabilities().copy,
                ),
                _ => f9_contracts::CopyCapabilities::all(),
            },
        );
    }
}
