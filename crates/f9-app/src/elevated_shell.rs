//! Starts Administrator Elevation and ends it when it has been idle too long.

use std::sync::Arc;
use std::time::Duration;

use f9_contracts::PanelResult;
use f9_sudo_helper::SudoClient;

use super::F9Runtime;
use super::background::Lane;

const WAITING: &str = "Waiting for the administrator password";

impl F9Runtime {
    /// Gives `then` a client of the elevated helper. Starting one asks for the password off the
    /// GUI thread, so `then` may run after this returns. While an earlier request still waits for
    /// the password, `then` is dropped.
    pub(super) fn with_elevated_client(
        &mut self,
        then: impl FnOnce(&mut Self, PanelResult<SudoClient>) + 'static,
    ) {
        let ttl = self.cx.settings.system.sudo_password_expiration_secs;
        if let Some(client) = self.cx.sudo.live_client(ttl) {
            return then(self, Ok(client));
        }
        self.cx.shell.set_status(WAITING);
        if self.cx.sudo.launching {
            return;
        }
        self.cx.sudo.launching = true;
        let launch = self.cx.sudo.launch(ttl, Arc::clone(&self.cx.host));
        // No status dialog: the password prompt is the one place to cancel.
        self.run_task_waiting(
            self.cx.task_grace,
            Lane::Elevate,
            None,
            move |_| launch(),
            move |rt, launched| {
                rt.cx.sudo.launching = false;
                if let Some(launched) = launched {
                    let client = launched.map(|(socket, client)| {
                        rt.cx.sudo.adopt(socket);
                        client
                    });
                    then(rt, client);
                }
            },
        );
    }

    fn elevation_works(&self) -> bool {
        self.jobs.is_elevated() || self.term.root_shell_holds_work()
    }

    pub(super) fn elevation_check_in(&self) -> Option<Duration> {
        self.cx.sudo.next_check(
            self.cx.settings.system.sudo_password_expiration_secs,
            self.elevation_works(),
        )
    }

    /// Ends an idle elevated session at its timeout; keeps one that is working alive.
    pub(super) fn tick_elevation(&mut self) {
        if !self.cx.sudo.is_active() {
            return;
        }
        if self.elevation_works() {
            self.cx.sudo.keep_alive();
        } else if self
            .cx
            .sudo
            .expired(self.cx.settings.system.sudo_password_expiration_secs)
        {
            self.drop_elevation();
            self.cx.shell.set_status("Administrator elevation expired");
        }
    }
}
