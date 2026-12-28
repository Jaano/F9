//! The one command line F9 answers itself; every other line goes to the shell.

/// Returns whether `line` is `exit f9` or `exit F9`, ignoring extra spaces.
#[must_use]
pub fn is_quit_command(line: &str) -> bool {
    let mut words = line.split_whitespace();
    words.next() == Some("exit")
        && matches!(words.next(), Some("f9" | "F9"))
        && words.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_only_exit_f9() {
        for line in ["exit f9", "  exit   F9 ", "exit\tf9"] {
            assert!(is_quit_command(line), "{line}");
        }
        for line in [
            "",
            "exit",
            "exit f9 now",
            "EXIT f9",
            "exit f 9",
            "cd f9",
            "f9:app.quit",
        ] {
            assert!(!is_quit_command(line), "{line}");
        }
    }
}
