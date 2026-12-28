//! `SyntaxHighlighter` backed by `f9-syntax-grammars` (`arborium` / `tree-sitter`): colors for
//! text nobody edits, and matching bracket pairs. Edited documents use `LiveSyntax`.

use std::path::Path;
use std::time::Duration;

use f9_contracts::{DocumentHelper, SyntaxSpan};
use f9_syntax_grammars::{detect_language, highlight};

/// A text that takes longer stays uncolored.
const PARSE_LIMIT: Duration = Duration::from_secs(3);

/// Syntax help for text that is not being edited.
#[derive(Debug, Default)]
pub struct SyntaxHighlighter;

impl SyntaxHighlighter {
    #[must_use]
    pub fn detect_language(path: &Path) -> Option<&'static str> {
        detect_language(path)
    }

    /// The colors of `source`, as ranges in order that do not overlap. Call away from the GUI
    /// thread unless `source` is small.
    #[must_use]
    pub fn highlight(language: &str, source: &str) -> Vec<SyntaxSpan> {
        highlight(language, source, PARSE_LIMIT)
    }

    /// Finds the matching delimiter pair (`()`, `[]`, `{}`) for the byte at `offset`.
    /// Returns `(open_byte, close_byte)` when a balanced match exists.
    #[must_use]
    pub fn find_matching_pair(source: &str, offset: usize) -> Option<(usize, usize)> {
        let bytes = source.as_bytes();
        let b = *bytes.get(offset)?;
        match b {
            b'(' | b'[' | b'{' => {
                let close = matching_close(b);
                let mut depth = 0_usize;
                for (i, &ch) in bytes.iter().enumerate().skip(offset) {
                    if ch == b {
                        depth += 1;
                    } else if ch == close {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Some((offset, i));
                        }
                    }
                }
                None
            }
            b')' | b']' | b'}' => {
                let open = matching_open(b);
                let mut depth = 0_usize;
                for i in (0..=offset).rev() {
                    let ch = bytes[i];
                    if ch == b {
                        depth += 1;
                    } else if ch == open {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Some((i, offset));
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }
}

impl DocumentHelper for SyntaxHighlighter {
    fn id(&self) -> &'static str {
        "syntax-highlighter"
    }

    fn supports_viewer(&self) -> bool {
        true
    }

    fn supports_editor(&self) -> bool {
        true
    }
}

const fn matching_close(open: u8) -> u8 {
    match open {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        _ => 0,
    }
}

const fn matching_open(close: u8) -> u8 {
    match close {
        b')' => b'(',
        b']' => b'[',
        b'}' => b'{',
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use f9_contracts::SyntaxRole;

    use super::*;

    #[test]
    fn highlights_and_matches_pairs() {
        let src = "fn demo(x: i32) -> i32 {\n    let v = [1, (2 + x)];\n    v[0]\n}\n";
        let spans = SyntaxHighlighter::highlight("rust", src);
        assert!(spans.iter().any(|s| s.role == SyntaxRole::Keyword));
        assert!(spans.iter().any(|s| s.role == SyntaxRole::FunctionName));

        let open_brace = src.find('{').expect("open brace");
        let close_brace = src.rfind('}').expect("close brace");
        assert_eq!(
            SyntaxHighlighter::find_matching_pair(src, open_brace),
            Some((open_brace, close_brace))
        );
        assert_eq!(
            SyntaxHighlighter::find_matching_pair(src, close_brace),
            Some((open_brace, close_brace))
        );
    }
}
