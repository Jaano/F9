//! Statically compiled local PTY and VT/ANSI/Kitty terminal module isolated from F9 themes.
//!
//! Backed by `alacritty_terminal` + `portable-pty` per ADR-0005.

#![forbid(unsafe_code)]

pub mod keys;
mod markers;
pub mod session;
pub mod shell;

use f9_contracts::{ModuleClass, ModuleDescriptor};

pub use keys::{encode_key_for_pty, format_paste_bytes, paste_needs_confirmation};
pub use session::{
    ElevatedShell, ElevatedShellRequest, ShellProcess, TerminalEvent, TerminalFrameMeta,
    TerminalSession,
};
pub use shell::{ShellKind, ShellLaunch};

pub const fn descriptor() -> ModuleDescriptor {
    ModuleDescriptor {
        id: "os-terminal",
        class: ModuleClass::FullScreen,
    }
}
