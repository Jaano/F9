//! Keyboard, mouse, input event, and central command registry types.

use serde::{Deserialize, Serialize};

/// Modifier bitflags tracking Command, Control, Option, and Shift independently,
/// including macOS Left vs Right Control and Option distinction.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub option: bool,
    pub command: bool,
    #[serde(default)]
    pub right_control: bool,
    #[serde(default)]
    pub right_option: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        shift: false,
        control: false,
        option: false,
        command: false,
        right_control: false,
        right_option: false,
    };

    #[must_use]
    pub const fn any_control(self) -> bool {
        self.control || self.right_control
    }

    #[must_use]
    pub const fn any_option(self) -> bool {
        self.option || self.right_option
    }
}

/// Platform-neutral key codes translated from `AppKit` `NSEvent` / `NSTextInputClient`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyCode {
    Char(char),
    Function(u8),
    Enter,
    Escape,
    Backspace,
    Delete,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    /// Standalone Option key tap on file panels (dispatches F9 menu bar).
    StandaloneOptionTap,
    /// Numpad digits `0..=9` distinct from top-row digits.
    KeypadDigit(u8),
    KeypadPlus,
    KeypadMinus,
    KeypadMultiply,
    KeypadDivide,
    KeypadDecimal,
    KeypadEquals,
    KeypadClear,
}

impl KeyCode {
    /// Returns the ASCII character equivalent for keypad keys when used for text entry.
    #[must_use]
    pub const fn keypad_ascii_char(self) -> Option<char> {
        match self {
            Self::KeypadDigit(d) if d <= 9 => Some((b'0' + d) as char),
            Self::KeypadPlus => Some('+'),
            Self::KeypadMinus => Some('-'),
            Self::KeypadMultiply => Some('*'),
            Self::KeypadDivide => Some('/'),
            Self::KeypadDecimal => Some('.'),
            Self::KeypadEquals => Some('='),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Typed input events delivered from Swift `ConsoleView` to `f9-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    Key {
        code: KeyCode,
        modifiers: Modifiers,
    },
    Text(String),
    MouseDown {
        col: u16,
        row: u16,
        button: MouseButton,
        modifiers: Modifiers,
    },
    MouseUp {
        col: u16,
        row: u16,
        button: MouseButton,
    },
    MouseDoubleClick {
        col: u16,
        row: u16,
    },
    Scroll {
        col: u16,
        row: u16,
        delta_y: i16,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    ModifiersChanged(Modifiers),
    FocusChanged(bool),
}

impl InputEvent {
    #[must_use]
    pub const fn is_mouse(&self) -> bool {
        matches!(
            self,
            Self::MouseDown { .. }
                | Self::MouseUp { .. }
                | Self::MouseDoubleClick { .. }
                | Self::Scroll { .. }
        )
    }
}

/// Canonical F9 command identifier shared by `CommandPalette` (`F1`), `UserMenu` (`F2`), and menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CommandId(pub &'static str);

/// Contexts in which a registered command is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandScope {
    Global,
    Panels,
    Viewer,
    Editor,
    Diff,
    Terminal,
    Dialog,
}

/// Declarative entry inside `CommandRegistry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandDescriptor {
    pub id: CommandId,
    pub title: &'static str,
    pub category: &'static str,
    pub shortcut: Option<&'static str>,
    pub scope: CommandScope,
}
