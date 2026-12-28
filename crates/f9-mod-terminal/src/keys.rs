//! Terminal keyboard encoder and clipboard paste safety guards.
//!
//! Enforces F9's macOS modifier isolation invariant:
//! - Physical `Control` chords forward directly to the PTY (`Ctrl+C` -> `0x03`, etc.).
//! - `Command` chords (`Cmd+C`, `Cmd+V`, `Cmd+Q`, etc.) return `None` so they remain in F9 app controls.

use f9_contracts::{KeyCode, Modifiers};

/// Encodes an F9 [`KeyCode`] + [`Modifiers`] into VT/xterm/ANSI byte sequence for the PTY.
///
/// Returns `None` when the chord must stay in F9 application controls (e.g., any `Command` chord).
#[must_use]
pub fn encode_key_for_pty(
    code: KeyCode,
    modifiers: Modifiers,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    // Hard macOS isolation rule: Command chords NEVER enter the PTY.
    if modifiers.command {
        return None;
    }

    // Physical Control chords forward directly to the PTY.
    if modifiers.control && !modifiers.option {
        if let Some(bytes) = encode_control_chord(code) {
            return Some(bytes);
        }
    }

    match code {
        KeyCode::Char(ch) => {
            let mut out = Vec::with_capacity(8);
            if modifiers.option {
                out.push(0x1B);
            }
            let mut buf = [0_u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            Some(out)
        }
        KeyCode::Enter => Some(vec![b'\r']),
        KeyCode::Escape => Some(vec![0x1B]),
        KeyCode::Backspace => Some(if modifiers.option {
            vec![0x1B, 0x7F]
        } else {
            vec![0x7F]
        }),
        KeyCode::Tab => Some(if modifiers.shift {
            b"\x1b[Z".to_vec()
        } else {
            vec![b'\t']
        }),
        KeyCode::Delete => Some(b"\x1b[3~".to_vec()),
        KeyCode::Insert => Some(b"\x1b[2~".to_vec()),
        KeyCode::Up => Some(arrow_seq(b'A', modifiers, app_cursor)),
        KeyCode::Down => Some(arrow_seq(b'B', modifiers, app_cursor)),
        KeyCode::Right => Some(arrow_seq(b'C', modifiers, app_cursor)),
        KeyCode::Left => Some(arrow_seq(b'D', modifiers, app_cursor)),
        KeyCode::Home => Some(if app_cursor {
            b"\x1bOH".to_vec()
        } else {
            b"\x1b[H".to_vec()
        }),
        KeyCode::End => Some(if app_cursor {
            b"\x1bOF".to_vec()
        } else {
            b"\x1b[F".to_vec()
        }),
        KeyCode::PageUp => Some(b"\x1b[5~".to_vec()),
        KeyCode::PageDown => Some(b"\x1b[6~".to_vec()),
        KeyCode::Function(n) => encode_function_key(n),
        KeyCode::KeypadClear | KeyCode::StandaloneOptionTap => None,
        other => other.keypad_ascii_char().map(|ch| {
            let mut out = Vec::with_capacity(4);
            if modifiers.option {
                out.push(0x1B);
            }
            out.push(ch as u8);
            out
        }),
    }
}

/// The same key without Option where Option would add an ESC prefix. Use it when Option is not
/// to act as Meta.
#[must_use]
pub fn without_meta(code: KeyCode, modifiers: Modifiers) -> Modifiers {
    let prefixed =
        matches!(code, KeyCode::Char(_) | KeyCode::Backspace) || code.keypad_ascii_char().is_some();
    Modifiers {
        option: modifiers.option && !prefixed,
        ..modifiers
    }
}

fn encode_control_chord(code: KeyCode) -> Option<Vec<u8>> {
    match code {
        KeyCode::Char(ch) => {
            let lower = ch.to_ascii_lowercase();
            match lower {
                'a'..='z' => Some(vec![(lower as u8) - b'a' + 1]),
                ' ' | '@' | '2' => Some(vec![0x00]),
                '[' | '3' => Some(vec![0x1B]),
                '\\' | '4' => Some(vec![0x1C]),
                ']' | '5' => Some(vec![0x1D]),
                '^' | '6' => Some(vec![0x1E]),
                '_' | '7' | '/' => Some(vec![0x1F]),
                '?' | '8' => Some(vec![0x7F]),
                _ => None,
            }
        }
        KeyCode::Up => Some(b"\x1b[1;5A".to_vec()),
        KeyCode::Down => Some(b"\x1b[1;5B".to_vec()),
        KeyCode::Right => Some(b"\x1b[1;5C".to_vec()),
        KeyCode::Left => Some(b"\x1b[1;5D".to_vec()),
        _ => None,
    }
}

fn arrow_seq(dir: u8, modifiers: Modifiers, app_cursor: bool) -> Vec<u8> {
    let mod_param = xterm_modifier_param(modifiers);
    if mod_param > 1 {
        return format!("\x1b[1;{mod_param}{}", dir as char).into_bytes();
    }
    if app_cursor {
        vec![0x1B, b'O', dir]
    } else {
        vec![0x1B, b'[', dir]
    }
}

const fn xterm_modifier_param(m: Modifiers) -> u8 {
    let mut code = 1_u8;
    if m.shift {
        code += 1;
    }
    if m.option {
        code += 2;
    }
    if m.control {
        code += 4;
    }
    code
}

fn encode_function_key(n: u8) -> Option<Vec<u8>> {
    let seq: &[u8] = match n {
        1 => b"\x1bOP",
        2 => b"\x1bOQ",
        3 => b"\x1bOR",
        4 => b"\x1bOS",
        5 => b"\x1b[15~",
        6 => b"\x1b[17~",
        7 => b"\x1b[18~",
        8 => b"\x1b[19~",
        9 => b"\x1b[20~",
        10 => b"\x1b[21~",
        11 => b"\x1b[23~",
        12 => b"\x1b[24~",
        13 => b"\x1b[1;2P",
        14 => b"\x1b[1;2Q",
        15 => b"\x1b[1;2R",
        16 => b"\x1b[1;2S",
        17 => b"\x1b[15;2~",
        18 => b"\x1b[17;2~",
        19 => b"\x1b[18;2~",
        20 => b"\x1b[19;2~",
        _ => return None,
    };
    Some(seq.to_vec())
}

/// Returns `true` when pasting `text` into a live terminal could execute unintended commands
/// and should prompt for confirmation: control characters always do, line breaks only when
/// `ask_about_lines`.
#[must_use]
pub fn paste_needs_confirmation(text: &str, ask_about_lines: bool) -> bool {
    text.bytes().any(|b| match b {
        b'\n' | b'\r' => ask_about_lines,
        b'\t' => false,
        _ => b.is_ascii_control(),
    })
}

/// Formats clipboard text for safe PTY paste, honoring bracketed paste mode (`ESC[200~`..`ESC[201~`)
/// and stripping embedded bracketed-paste end sequences to prevent escape injection.
#[must_use]
pub fn format_paste_bytes(text: &str, bracketed_paste: bool) -> Vec<u8> {
    let sanitized = text.replace("\x1b[201~", "").replace("\x1b[200~", "");
    let normalized = sanitized.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed_paste {
        let mut out = Vec::with_capacity(normalized.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(normalized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_chords_forward_and_command_chords_stay_in_f9() {
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::NONE
        };
        let cmd = Modifiers {
            command: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            encode_key_for_pty(KeyCode::Char('c'), ctrl, false),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_key_for_pty(KeyCode::Char('d'), ctrl, false),
            Some(vec![0x04])
        );
        assert_eq!(
            encode_key_for_pty(KeyCode::Char('z'), ctrl, false),
            Some(vec![0x1A])
        );
        // Command chords MUST NEVER be forwarded to PTY
        assert_eq!(encode_key_for_pty(KeyCode::Char('c'), cmd, false), None);
        assert_eq!(encode_key_for_pty(KeyCode::Char('v'), cmd, false), None);
        assert_eq!(encode_key_for_pty(KeyCode::Char('q'), cmd, false), None);
    }

    #[test]
    fn paste_guard_flags_multiline_and_strips_bracketed_injection() {
        assert!(!paste_needs_confirmation("cargo\ttest", true));
        assert!(paste_needs_confirmation("rm -rf /tmp/foo\necho done", true));
        assert!(!paste_needs_confirmation("ls\r\npwd", false));
        assert!(paste_needs_confirmation("safe\x1b[201~; evil", false));

        let bracketed = format_paste_bytes("hello\x1b[201~\nworld", true);
        assert_eq!(bracketed, b"\x1b[200~hello\rworld\x1b[201~");
    }

    #[test]
    fn keypad_and_extended_function_keys_encode_for_pty() {
        assert_eq!(
            encode_key_for_pty(KeyCode::KeypadDigit(7), Modifiers::NONE, false),
            Some(b"7".to_vec())
        );
        assert_eq!(
            encode_key_for_pty(KeyCode::KeypadPlus, Modifiers::NONE, false),
            Some(b"+".to_vec())
        );
        assert_eq!(
            encode_key_for_pty(KeyCode::KeypadClear, Modifiers::NONE, false),
            None
        );
        assert_eq!(
            encode_key_for_pty(KeyCode::Function(13), Modifiers::NONE, false),
            Some(b"\x1b[1;2P".to_vec())
        );
    }
}
