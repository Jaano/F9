//! What the runtime needs from the process that hosts it, and what it asks of that host.
//!
//! A host call may run the event loop, which calls back into the runtime, so calls are queued
//! and made only once the runtime is free.

use std::collections::VecDeque;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use f9_core::SpotlightProvider;
use f9_mod_localfs::{DefaultMacHooks, MacNativeFsHooks};
use f9_mod_openwith::RegisteredApp;

/// Platform services of the hosting process. Every method has a default for a process with no
/// window system.
pub trait Host: Debug + Send + Sync {
    fn fs_hooks(&self) -> Arc<dyn MacNativeFsHooks> {
        Arc::new(DefaultMacHooks)
    }

    /// The Spotlight search, when the host can run one.
    fn spotlight(&self) -> Option<Box<dyn SpotlightProvider>> {
        None
    }

    /// Starts the elevated helper listening on `socket`. Blocks while the password prompt is
    /// open, so call it off the GUI thread.
    fn launch_elevated_helper(&self, _socket: &Path, _uid: u32, _idle_timeout_secs: u32) -> bool {
        false
    }

    fn ui_action(&self, _action: UiAction) {}

    fn notify(&self, _title: &str, _body: &str) {}

    fn set_clipboard(&self, _text: &str) {}

    /// The clipboard's text, or `fallback` when the host has no clipboard.
    fn clipboard(&self, fallback: Option<String>) -> Option<String> {
        fallback
    }

    fn open_default(&self, _path: &Path) {}

    /// Shows the application picker for `request`; `false` when there is none.
    fn choose_application(&self, _request: u64) -> bool {
        false
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Headless;

impl Host for Headless {}

/// A window or application action only the host can carry out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    OpenSettings,
    Quit,
    ToggleMaximized,
    ToggleFullscreen,
}

#[derive(Debug)]
pub enum HostCall {
    UiAction(UiAction),
    Notify {
        title: String,
        body: String,
    },
    SetClipboard(String),
    Paste {
        into: PasteTarget,
        /// Used when the host has no clipboard.
        fallback: Option<String>,
    },
    OpenDefault(PathBuf),
    Reveal(Vec<PathBuf>),
    OpenWith {
        app: PathBuf,
        files: Vec<PathBuf>,
    },
    FindApplications(Vec<PathBuf>),
    ChooseApplication(u64),
}

#[derive(Debug)]
pub enum PasteTarget {
    Terminal,
    /// The document with this source path.
    Editor(Option<String>),
}

#[derive(Debug)]
pub enum HostReply {
    Paste {
        into: PasteTarget,
        text: String,
    },
    Applications {
        apps: Vec<RegisteredApp>,
        targets: Vec<PathBuf>,
    },
    NoApplicationChooser(u64),
}

impl HostCall {
    /// Makes the call. The runtime must not be borrowed.
    pub fn perform(self, host: &dyn Host) -> Option<HostReply> {
        match self {
            Self::UiAction(action) => host.ui_action(action),
            Self::Notify { title, body } => host.notify(&title, &body),
            Self::SetClipboard(text) => host.set_clipboard(&text),
            Self::Paste { into, fallback } => {
                let text = host.clipboard(fallback)?;
                return Some(HostReply::Paste { into, text });
            }
            Self::OpenDefault(path) => host.open_default(&path),
            Self::Reveal(paths) => {
                let _ = f9_mod_openwith::reveal_in_finder(&paths);
            }
            Self::OpenWith { app, files } => {
                let _ = f9_mod_openwith::open_files_with_app(&app, &files);
            }
            Self::FindApplications(targets) => {
                let apps = f9_mod_openwith::applications_for_file(targets.first()?);
                return Some(HostReply::Applications { apps, targets });
            }
            Self::ChooseApplication(request) => {
                if !host.choose_application(request) {
                    return Some(HostReply::NoApplicationChooser(request));
                }
            }
        }
        None
    }
}

/// The calls waiting for the host, and the application request waiting for its answer.
#[derive(Default, Debug)]
pub(crate) struct Outbox {
    calls: VecDeque<HostCall>,
    /// The request and files waiting for the user to pick an application.
    choosing: Option<(u64, Vec<PathBuf>)>,
    last_request: u64,
}

impl Outbox {
    pub(crate) fn push(&mut self, call: HostCall) {
        self.calls.push_back(call);
    }

    pub(crate) fn pop(&mut self) -> Option<HostCall> {
        self.calls.pop_front()
    }

    /// Asks the host to show its application picker for `files`.
    pub(crate) fn choose_application_for(&mut self, files: Vec<PathBuf>) {
        self.last_request += 1;
        self.choosing = Some((self.last_request, files));
        self.push(HostCall::ChooseApplication(self.last_request));
    }

    /// The files waiting on `request`. An answer to a replaced request gets none.
    pub(crate) fn take_choice(&mut self, request: u64) -> Option<Vec<PathBuf>> {
        let (_, files) = self.choosing.take_if(|(id, _)| *id == request)?;
        Some(files)
    }
}
