//! Isolated `TerminalView` (`Ctrl+O`) rendered into `f9_contracts::CellGrid` with
//! strict PUA isolation, Command-vs-Control modifier separation, paste safety guards,
//! and `F12` Screens switching.

use f9_contracts::{CellGrid, CustomGlyph, InputEvent, KeyCode, Modifiers, TextCell, count_of};

use crate::keybar::KeybarLayer;

/// Action emitted by [`TerminalViewState::handle_input`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalViewAction {
    None,
    /// `Ctrl+O` toggles between isolated terminal view and the dual-panel workspace.
    TogglePanels,
    /// `F12` opens the active Screens switcher popup.
    OpenScreens,
    OpenCommandHistory,
    OpenFolderHistory,
    /// `Ctrl+Alt+Z` hides a running panel command and returns to the panels.
    Background,
    /// `Ctrl+Alt+C` terminates the foreground process.
    Terminate,
    OpenTranscript {
        edit: bool,
    },
    Scroll(i32),
    PasteClipboard,
    /// Physical keyboard chord safe to forward into the PTY (never carries `Command`).
    SendKey {
        code: KeyCode,
        modifiers: Modifiers,
    },
    /// Committed UTF-8 text (e.g., IME) safe to forward to PTY.
    SendText(String),
    /// User confirmed pasting multiline/control text into the PTY.
    PasteConfirmed(String),
    /// `Command` chord retained in F9 application controls rather than forwarded to PTY.
    AppCommand(KeyCode),
}

/// Pure UI state for the isolated `Ctrl+O` terminal screen (decoupled from `f9-mod-terminal`).
#[derive(Debug, Clone)]
pub struct TerminalViewState {
    pub title: String,
    pub grid: CellGrid,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
    /// Shape a program asked for; `None` uses the user's caret setting.
    pub cursor_shape: Option<f9_contracts::InputCursorShape>,
    pub alt_screen: bool,
    pub bracketed_paste: bool,
    pub pending_paste: Option<String>,
    /// A program or panel command owns the terminal, so function keys go to it.
    pub program_running: bool,
}

impl TerminalViewState {
    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            title: "Terminal".to_owned(),
            grid: CellGrid::new(cols.max(20), rows.max(4)),
            cursor_col: 0,
            cursor_row: 0,
            cursor_visible: false,
            cursor_shape: None,
            alt_screen: false,
            bracketed_paste: false,
            pending_paste: None,
            program_running: false,
        }
    }

    /// Function-key chords the terminal keeps for itself, with their key bar labels.
    pub(crate) fn function_binding(
        layer: KeybarLayer,
        key: u8,
    ) -> Option<(&'static str, TerminalViewAction)> {
        Some(match (layer, key) {
            (KeybarLayer::ControlShift, 3) => {
                ("Output", TerminalViewAction::OpenTranscript { edit: false })
            }
            (KeybarLayer::ControlShift, 4) => (
                "Edit Out",
                TerminalViewAction::OpenTranscript { edit: true },
            ),
            (KeybarLayer::Option, 8) => ("Cmd Hist", TerminalViewAction::OpenCommandHistory),
            (KeybarLayer::Option, 12) => ("Fold Hist", TerminalViewAction::OpenFolderHistory),
            _ => return None,
        })
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(20);
        let rows = rows.max(4);
        if self.grid.cols() != cols || self.grid.rows() != rows {
            self.grid = CellGrid::new(cols, rows);
        }
    }

    /// Requests pasting clipboard text; multiline/control pastes stage a confirmation prompt.
    pub fn request_paste(&mut self, text: String, needs_confirmation: bool) -> TerminalViewAction {
        if self.pending_paste.is_some() || text.is_empty() {
            return TerminalViewAction::None;
        }
        if needs_confirmation {
            self.pending_paste = Some(text);
            TerminalViewAction::None
        } else {
            TerminalViewAction::PasteConfirmed(text)
        }
    }

    /// Routes input inside the isolated `Ctrl+O` terminal screen.
    pub fn handle_input(&mut self, event: &InputEvent) -> TerminalViewAction {
        if self.pending_paste.is_some() {
            if let InputEvent::Key { code, modifiers } = *event
                && !modifiers.any_control()
                && !modifiers.any_option()
                && !modifiers.command
            {
                match code {
                    KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                        return self
                            .pending_paste
                            .take()
                            .map_or(TerminalViewAction::None, TerminalViewAction::PasteConfirmed);
                    }
                    KeyCode::Escape | KeyCode::Char('n' | 'N') => {
                        self.pending_paste = None;
                        return TerminalViewAction::None;
                    }
                    _ => return TerminalViewAction::None,
                }
            }
            return TerminalViewAction::None;
        }

        match event {
            InputEvent::Key { code, modifiers } => {
                // Command chords NEVER enter PTY; they stay in F9 macOS application controls.
                if modifiers.command {
                    return TerminalViewAction::AppCommand(*code);
                }
                // Ctrl+O toggles back to panels.
                if modifiers.any_control()
                    && !modifiers.any_option()
                    && matches!(code, KeyCode::Char('o' | 'O'))
                {
                    return TerminalViewAction::TogglePanels;
                }
                // F12 opens the F9 Screens switcher.
                if *modifiers == Modifiers::NONE && *code == KeyCode::Function(12) {
                    return TerminalViewAction::OpenScreens;
                }
                if let KeyCode::Function(key) = *code
                    && let Some((_, action)) =
                        Self::function_binding(KeybarLayer::from_modifiers(*modifiers), key)
                {
                    return action;
                }
                match (
                    modifiers.any_control(),
                    modifiers.any_option(),
                    modifiers.shift,
                    code,
                ) {
                    (true, false, true, KeyCode::Char('v' | 'V')) => {
                        return TerminalViewAction::PasteClipboard;
                    }
                    (true, true, false, KeyCode::Char('z' | 'Z')) => {
                        return TerminalViewAction::Background;
                    }
                    (true, true, false, KeyCode::Char('c' | 'C')) => {
                        return TerminalViewAction::Terminate;
                    }
                    (false, false, true, KeyCode::PageUp) => {
                        return TerminalViewAction::Scroll(i32::from(self.grid.rows()));
                    }
                    (false, false, true, KeyCode::PageDown) => {
                        return TerminalViewAction::Scroll(-i32::from(self.grid.rows()));
                    }
                    _ => {}
                }
                TerminalViewAction::SendKey {
                    code: *code,
                    modifiers: *modifiers,
                }
            }
            InputEvent::Text(text) => TerminalViewAction::SendText(text.clone()),
            InputEvent::Scroll { delta_y, .. } => TerminalViewAction::Scroll(i32::from(*delta_y)),
            _ => TerminalViewAction::None,
        }
    }

    /// Draws the `count` rows above the terminal's last row, the shell prompt at an idle
    /// prompt, into `dst` from row `top` down; use it for the console behind the panels.
    pub fn render_tail(&self, dst: &mut CellGrid, top: u16, count: u16) {
        let count = count.min(self.grid.rows().saturating_sub(1));
        let first = self.grid.rows().saturating_sub(1 + count);
        let cols = dst.cols().min(self.grid.cols());
        let src_cols = usize::from(self.grid.cols());
        let src_cells = self.grid.cells();
        for r in 0..count.min(dst.rows().saturating_sub(top)) {
            for c in 0..cols {
                let mut cell = src_cells[usize::from(first + r) * src_cols + usize::from(c)];
                if CustomGlyph::is_custom_glyph(cell.codepoint) {
                    cell.codepoint = ' ' as u32;
                }
                dst.set(c, top + r, cell);
            }
        }
    }

    /// Draws the terminal from row `top` of `dst` down.
    pub fn render(&self, dst: &mut CellGrid, top: u16) {
        let cols = dst.cols().min(self.grid.cols());
        let rows = dst.rows().saturating_sub(top).min(self.grid.rows());
        let src_cols = usize::from(self.grid.cols());
        let src_cells = self.grid.cells();

        for r in 0..rows {
            for c in 0..cols {
                let mut cell = src_cells[usize::from(r) * src_cols + usize::from(c)];
                if CustomGlyph::is_custom_glyph(cell.codepoint) {
                    cell.codepoint = ' ' as u32;
                }
                dst.set(c, top + r, cell);
            }
        }

        // A pending multiline paste shows a confirmation banner on the terminal's first row.
        if let Some(pending) = &self.pending_paste {
            let line_count = pending.lines().count().max(1);
            let msg = format!(
                " Paste Guard: {} with newlines or control characters. [Y/Enter] Paste  [N/Esc] Cancel ",
                count_of(line_count, "line")
            );
            let fg = f9_contracts::RgbColor::rgb(0xFF, 0xFF, 0xFF);
            let bg = f9_contracts::RgbColor::rgb(0x99, 0x22, 0x22);
            for c in 0..dst.cols() {
                dst.set(
                    c,
                    top,
                    TextCell {
                        codepoint: ' ' as u32,
                        fg,
                        bg,
                        flags: 0,
                        grapheme_id: 0,
                    },
                );
            }
            for (idx, ch) in msg.chars().enumerate() {
                let Ok(col) = u16::try_from(idx) else {
                    break;
                };
                if col >= dst.cols() {
                    break;
                }
                dst.set(
                    col,
                    top,
                    TextCell {
                        codepoint: ch as u32,
                        fg,
                        bg,
                        flags: 0,
                        grapheme_id: 0,
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_view_isolates_command_chords_pua_and_guards_multiline_paste() {
        let mut view = TerminalViewState::new(80, 24);
        // Inject a PUA codepoint into the source grid and verify render scrubs it.
        view.grid.set(
            0,
            0,
            TextCell {
                codepoint: 0xE010,
                fg: f9_contracts::RgbColor::rgb(0xFF, 0xFF, 0xFF),
                bg: f9_contracts::RgbColor::rgb(0x00, 0x00, 0x00),
                flags: 0,
                grapheme_id: 0,
            },
        );
        let mut out = CellGrid::new(80, 24);
        view.render(&mut out, 0);
        assert_eq!(out.cells()[0].codepoint, ' ' as u32);

        // Command+V stays in app controls; Ctrl+C forwards to PTY; Ctrl+O toggles panels.
        assert_eq!(
            view.handle_input(&InputEvent::Key {
                code: KeyCode::Char('v'),
                modifiers: Modifiers {
                    command: true,
                    ..Modifiers::NONE
                },
            }),
            TerminalViewAction::AppCommand(KeyCode::Char('v'))
        );
        assert_eq!(
            view.handle_input(&InputEvent::Key {
                code: KeyCode::Char('c'),
                modifiers: Modifiers {
                    control: true,
                    ..Modifiers::NONE
                },
            }),
            TerminalViewAction::SendKey {
                code: KeyCode::Char('c'),
                modifiers: Modifiers {
                    control: true,
                    ..Modifiers::NONE
                },
            }
        );
        assert_eq!(
            view.handle_input(&InputEvent::Key {
                code: KeyCode::Char('o'),
                modifiers: Modifiers {
                    control: true,
                    ..Modifiers::NONE
                },
            }),
            TerminalViewAction::TogglePanels
        );

        // Multiline paste guard prompts until Enter/Y confirms.
        assert_eq!(
            view.request_paste("echo 1\necho 2".to_owned(), true),
            TerminalViewAction::None
        );
        assert_eq!(
            view.handle_input(&InputEvent::Key {
                code: KeyCode::Char('y'),
                modifiers: Modifiers::NONE,
            }),
            TerminalViewAction::PasteConfirmed("echo 1\necho 2".to_owned())
        );

        let ctrl_alt = Modifiers {
            control: true,
            option: true,
            ..Modifiers::NONE
        };
        for (code, expected) in [
            ('z', TerminalViewAction::Background),
            ('c', TerminalViewAction::Terminate),
        ] {
            assert_eq!(
                view.handle_input(&InputEvent::Key {
                    code: KeyCode::Char(code),
                    modifiers: ctrl_alt,
                }),
                expected
            );
        }
    }
}
