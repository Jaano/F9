use f9_contracts::{KeyCode, Modifiers};

/// Parses a registry shortcut label such as `Ctrl+Shift+F3` or `Shift+Tab` into a key chord.
pub(crate) fn parse_shortcut(label: &str) -> Option<(KeyCode, Modifiers)> {
    let mut modifiers = Modifiers::NONE;
    let mut parts = label.split('+').peekable();
    let mut key = None;
    while let Some(part) = parts.next() {
        if part.is_empty() {
            if parts.peek().is_none() || parts.peek() == Some(&"") {
                key = Some(KeyCode::Char('+'));
                parts.next();
            }
            continue;
        }
        match part {
            "Ctrl" => modifiers.control = true,
            "Alt" => modifiers.option = true,
            "Shift" => modifiers.shift = true,
            "Cmd" => modifiers.command = true,
            _ => key = Some(parse_key(part)?),
        }
    }
    key.map(|code| (code, modifiers))
}

fn parse_key(name: &str) -> Option<KeyCode> {
    let code = match name {
        "Enter" => KeyCode::Enter,
        "Esc" => KeyCode::Escape,
        "Tab" => KeyCode::Tab,
        "Space" => KeyCode::Char(' '),
        "Del" => KeyCode::Delete,
        "Backspace" => KeyCode::Backspace,
        "PgUp" => KeyCode::PageUp,
        "PgDn" => KeyCode::PageDown,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "Up" => KeyCode::Up,
        "Down" => KeyCode::Down,
        "Left" => KeyCode::Left,
        "Right" => KeyCode::Right,
        _ => {
            if let Some(number) = name.strip_prefix('F')
                && let Ok(number) = number.parse::<u8>()
                && (1..=12).contains(&number)
            {
                return Some(KeyCode::Function(number));
            }
            let mut chars = name.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            KeyCode::Char(ch.to_ascii_lowercase())
        }
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifier_chords_and_named_keys() {
        let shift = Modifiers {
            shift: true,
            ..Modifiers::NONE
        };
        let ctrl_shift = Modifiers {
            control: true,
            shift: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            parse_shortcut("F1"),
            Some((KeyCode::Function(1), Modifiers::NONE))
        );
        assert_eq!(parse_shortcut("Shift+Tab"), Some((KeyCode::Tab, shift)));
        assert_eq!(parse_shortcut("Shift+PgUp"), Some((KeyCode::PageUp, shift)));
        assert_eq!(
            parse_shortcut("Ctrl+Shift+F3"),
            Some((KeyCode::Function(3), ctrl_shift))
        );
        assert_eq!(
            parse_shortcut("Ctrl+Shift+D"),
            Some((KeyCode::Char('d'), ctrl_shift))
        );
        assert_eq!(
            parse_shortcut("Space"),
            Some((KeyCode::Char(' '), Modifiers::NONE))
        );
        assert_eq!(
            parse_shortcut("Ctrl+\\").map(|c| c.0),
            Some(KeyCode::Char('\\'))
        );
        assert_eq!(parse_shortcut("Bogus+"), None);
    }
}
