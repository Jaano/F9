//! Opening archives, servers and other sessions over a panel.

use super::navigation::folder_history_site;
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

impl Panels {
    /// Connects a saved `NetFsSite` by name into the active panel using Keychain-backed credentials.
    pub(crate) fn connect_saved_site(&mut self, cx: &mut Context, site_name: &str) -> bool {
        self.connect_saved_site_on_panel(cx, cx.shell.active_panel(), site_name)
    }

    pub(crate) fn connect_saved_site_on_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        site_name: &str,
    ) -> bool {
        let Some(site) = cx.sites.sites.iter().find(|s| s.name == site_name).cloned() else {
            return false;
        };
        let target = NetFsTarget::from_site(&site);
        self.open_netfs_target_in_panel(cx, side, &target, &format!("site '{}'", site.name))
    }

    /// Presents an interactive SSH TOFU confirmation dialog for `challenge` before writing `known_hosts`.
    pub(crate) fn present_ssh_host_key_challenge(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        target: NetFsTarget,
        challenge: SshHostKeyChallenge,
    ) {
        let dialog = TuiShell::ssh_host_key_dialog(
            &challenge.host_pattern,
            &challenge.algorithm,
            &challenge.fingerprint_sha256,
        );
        cx.shell.set_status(format!(
            "Verify SSH host key for {} ({})",
            challenge.host_pattern, challenge.fingerprint_sha256
        ));
        let context = HostKeyContext {
            side,
            target,
            challenge,
            skip_history: self.history.skip_folder,
        };
        cx.shell
            .dialogs_mut()
            .push(dialog.with_payload(DialogPayload::new(context)));
        cx.shell.render();
        cx.sync_dirty_cache();
    }

    /// Asks for the passphrase of the private key the server of `target` would accept.
    pub(crate) fn present_ssh_passphrase_request(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        target: NetFsTarget,
        request: PassphraseRequest,
    ) {
        let dialog = TuiShell::ssh_passphrase_dialog(
            &request.host,
            &request.key.display().to_string(),
            request.wrong,
        );
        cx.shell
            .set_status(format!("SSH key passphrase for {}", request.host));
        let context = PassphraseContext {
            side,
            target,
            key: request.key,
            skip_history: self.history.skip_folder,
        };
        cx.shell
            .dialogs_mut()
            .push(dialog.with_payload(DialogPayload::new(context)));
        cx.shell.render();
        cx.sync_dirty_cache();
    }

    /// Asks for an address to open in `side`, completing the SSH host aliases.
    pub(crate) fn open_connect_address_dialog(&mut self, cx: &mut Context, side: PanelSide) {
        self.run_task(
            cx,
            Lane::Navigate(side),
            status("Reading SSH Configuration", String::new()),
            |_| {
                f9_mod_netfs::user_config_file()
                    .map_or_else(Vec::new, |file| f9_mod_netfs::host_aliases(&file))
            },
            move |_, cx, aliases| {
                let Some(aliases) = aliases else {
                    return;
                };
                let dialog = TuiShell::connect_address_dialog(aliases.clone());
                let context = AddressContext { side, aliases };
                cx.shell
                    .dialogs_mut()
                    .push(dialog.with_payload(DialogPayload::new(context)));
                cx.shell.render();
                cx.sync_dirty_cache();
            },
        );
    }

    /// Connects to what was typed: a URL, or a name of `aliases` as SFTP.
    pub(crate) fn open_netfs_address_in_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        address: &str,
        aliases: &[String],
    ) {
        match NetFsTarget::parse_address(address, aliases) {
            Ok(target) => {
                let _ = self.open_netfs_target_in_panel(cx, side, &target, address.trim());
            }
            Err(err) => {
                cx.shell
                    .report_error("Error", format!("NetFS error: {err}"));
                cx.shell.render();
                cx.sync_dirty_cache();
            }
        }
    }

    /// Attaches a constructed [`NetFsSession`] directly into `side` (also usable by tests).
    pub(crate) fn open_netfs_session_in_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        session: NetFsSession,
    ) {
        let title = session.info().panel_title;
        self.enter_virtual_panel(cx, side, VirtualPanel::NetFs(session), None);
        cx.shell.set_status(format!("NetFS connected: {title}"));
        cx.shell.render();
        cx.sync_dirty_cache();
    }

    /// Connects `target` and shows it in `side`. Returns `false` when it has already failed.
    pub(crate) fn open_netfs_target_in_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        target: &NetFsTarget,
        label: &str,
    ) -> bool {
        let failed = Rc::new(Cell::new(false));
        let report = Rc::clone(&failed);
        let target = target.clone();
        let wanted = target.clone();
        let label = label.to_owned();
        self.navigate(
            cx,
            side,
            status("Connecting", label.clone()),
            move || {
                f9_mod_netfs::connect_target_interactive(&target).map(|outcome| match outcome {
                    NetFsConnectOutcome::Connected(session) => {
                        let handle = PanelHandle::Virtual(Box::new(VirtualPanel::NetFs(session)));
                        let listing = read_listing(&handle);
                        Ok((handle, listing))
                    }
                    question => Err(Box::new(question)),
                })
            },
            move |panels, cx, connection| {
                match connection {
                    Some(Ok(Ok((PanelHandle::Virtual(session), listing)))) => {
                        let history = folder_history_site(&wanted);
                        panels.show_virtual_panel(cx, side, *session, listing, None, Some(history));
                        cx.shell.set_status(format!("NetFS connected: {label}"));
                    }
                    Some(Ok(Err(question))) => {
                        report.set(true);
                        match *question {
                            NetFsConnectOutcome::UnknownHostKey(challenge) => {
                                panels.present_ssh_host_key_challenge(cx, side, wanted, challenge);
                            }
                            NetFsConnectOutcome::Passphrase(request) => {
                                panels.present_ssh_passphrase_request(cx, side, wanted, request);
                            }
                            NetFsConnectOutcome::Connected(_) => {}
                        }
                    }
                    Some(Err(err)) => {
                        report.set(true);
                        cx.shell
                            .report_error("Error", format!("NetFS {label} error: {err}"));
                    }
                    _ => return,
                }
                cx.shell.render();
                cx.sync_dirty_cache();
            },
        );
        !failed.get()
    }

    /// Opens an archive file (`.zip`, `.tar`, `.tar.gz`, `.tar.zst`, `.7z`) as a virtual panel.
    /// Returns `false` when it has already failed.
    pub(crate) fn open_archive_in_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        path: &Path,
    ) -> bool {
        let failed = Rc::new(Cell::new(false));
        let report = Rc::clone(&failed);
        self.open_archive_file(cx, side, path, move |_, _, opened| report.set(!opened));
        !failed.get()
    }

    pub(crate) fn open_archive_file(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        path: &Path,
        then: impl FnOnce(&mut Self, &mut Context, bool) + 'static,
    ) {
        let opener = (path.parent() == self.slot(side).local_dir()
            && !self.slot(side).is_virtual())
        .then(|| background::file_name(path));
        let shown = path.display().to_string();
        self.open_archive_then(
            cx,
            side,
            path.to_path_buf(),
            String::new(),
            opener,
            "Archive error",
            move |panels, cx, opened| {
                if opened {
                    cx.shell.set_status(format!("Archive opened: {shown}"));
                }
                cx.shell.render();
                cx.sync_dirty_cache();
                then(panels, cx, opened);
            },
        );
    }

    /// Connects a `NetFS` URL (`sftp://`, `ftp://`, `webdav://`, `adb://`, `file://`) into `side`.
    pub(crate) fn open_netfs_url_in_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        url: &str,
    ) -> bool {
        match NetFsTarget::parse_url(url) {
            Ok(target) => self.open_netfs_target_in_panel(cx, side, &target, url),
            Err(err) => {
                cx.shell
                    .report_error("Error", format!("NetFS error: {err}"));
                cx.shell.render();
                cx.sync_dirty_cache();
                false
            }
        }
    }

    /// Toggles the macOS Task Manager (`Ctrl+W`) process panel on `side`.
    pub(crate) fn toggle_task_manager(&mut self, cx: &mut Context, side: PanelSide) {
        let is_tasks = matches!(self.slot(side).virtual_panel, Some(VirtualPanel::Tasks(_)));
        if is_tasks {
            self.leave_virtual_panel(cx, side);
            cx.shell.set_status("Closed Task Manager");
        } else {
            self.enter_virtual_panel(
                cx,
                side,
                VirtualPanel::Tasks(TaskManagerSession::new()),
                None,
            );
            cx.shell.set_status("Task Manager (Ctrl+W)");
        }
        cx.shell.render();
        cx.sync_dirty_cache();
    }

    /// Opens `dir` from scratch as the local folder of `side`; `failed` runs when it cannot be.
    pub(crate) fn open_local_panel(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        dir: PathBuf,
        failed: impl FnOnce(&mut Self, &mut Context) + 'static,
    ) {
        let hooks = cx.host.fs_hooks();
        self.navigate(
            cx,
            side,
            status("Opening Folder", dir.display().to_string()),
            move || {
                let session = LocalFsSession::open(dir)?.with_hooks(hooks);
                let handle = PanelHandle::Local(Box::new(session));
                let listing = read_listing(&handle);
                Ok::<_, PanelError>((handle, listing))
            },
            move |panels, cx, opened| match opened {
                Some(Ok((PanelHandle::Local(mut session), listing))) => {
                    session.set_delete_to_trash(cx.settings.system.delete_to_trash);
                    let slot = panels.slot_mut(side);
                    slot.local = Some(*session);
                    slot.set_virtual_panel(None);
                    panels.tasks.drop_lane(Lane::Reload(side));
                    panels.apply_listing(cx, side, listing, |_, _| {});
                }
                Some(Err(_)) => failed(panels, cx),
                _ => {}
            },
        );
    }
}
