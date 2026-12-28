//! The runtime's side of the calls it asks of its host.

use std::path::Path;

use super::{
    DialogPayload, F9Runtime, HostCall, HostReply, OpenWithContext, PasteTarget, TuiShell,
};

impl F9Runtime {
    pub fn take_host_call(&mut self) -> Option<HostCall> {
        self.cx.outbox.pop()
    }

    /// Opens the files waiting on `request` with `app`, or reports that nothing was picked. An
    /// answer to a replaced request is ignored.
    pub fn application_chosen(&mut self, request: u64, app: Option<&Path>) {
        let Some(files) = self.cx.outbox.take_choice(request) else {
            return;
        };
        if let Some(app) = app {
            self.cx
                .shell
                .set_status(format!("Opened with {}", app.display()));
            self.cx.queue_host_call(HostCall::OpenWith {
                app: app.to_path_buf(),
                files,
            });
        } else {
            self.cx
                .shell
                .set_status("Choose Custom Application cancelled");
        }
        self.cx.shell.render();
        self.cx.sync_dirty_cache();
    }

    pub fn accept_host_reply(&mut self, reply: HostReply) {
        match reply {
            HostReply::Paste {
                into: PasteTarget::Terminal,
                text,
            } => {
                self.request_terminal_paste(&text);
                self.poll_terminal_frame();
            }
            HostReply::Paste {
                into: PasteTarget::Editor(path),
                text,
            } => {
                if self.cx.shell.document().is_none()
                    || self.documents.current_editor_source_path() != path
                {
                    return;
                }
                self.docs(|d, cx| d.replace_editor_selection(cx, &text));
            }
            HostReply::Applications { apps, targets } => {
                let Some(first) = targets.first() else {
                    return;
                };
                let labels = apps
                    .iter()
                    .map(|a| {
                        if a.is_default {
                            format!("{} (default)", a.display_name)
                        } else {
                            a.display_name.clone()
                        }
                    })
                    .collect();
                let label = first
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Selection")
                    .to_owned();
                self.cx.shell.dialogs_mut().push(
                    TuiShell::open_with_dialog(&label, labels)
                        .with_payload(DialogPayload::new(OpenWithContext { apps, targets })),
                );
            }
            HostReply::NoApplicationChooser(request) => {
                self.application_chosen(request, None);
                return;
            }
        }
        self.cx.shell.render();
        self.cx.sync_dirty_cache();
    }
}
