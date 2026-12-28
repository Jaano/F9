//! Side-by-side `DiffEngine` backed by `similar`, supporting hunk navigation,
//! directional hunk merge (`Left -> Right` and `Right -> Left`), and encoding-safe saves.

use std::io;
use std::ops::Range;
use std::path::Path;

use similar::{ChangeTag, DiffOp, TextDiff};

use crate::rope_doc::RopeDocument;

/// Classification of one aligned side-by-side display row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffRowKind {
    Equal,
    Delete,
    Insert,
    Replace,
}

/// Single aligned row for `DiffView` (`Ctrl+D`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideBySideRow {
    pub kind: DiffRowKind,
    pub hunk_index: Option<usize>,
    pub left_line: Option<usize>,
    pub left_text: String,
    pub right_line: Option<usize>,
    pub right_text: String,
    /// Byte ranges of `left_text` that differ from `right_text` in a changed line.
    pub left_changes: Vec<Range<usize>>,
    pub right_changes: Vec<Range<usize>>,
}

/// Discrete difference hunk addressable for merge or jump navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub index: usize,
    pub kind: DiffRowKind,
    pub left_lines: Range<usize>,
    pub right_lines: Range<usize>,
    pub first_display_row: usize,
}

/// Longer lines only have their common start and end matched.
const INLINE_DIFF_LIMIT: usize = 1000;

type Ranges = Vec<Range<usize>>;

fn inline_changes(left: &str, right: &str) -> (Ranges, Ranges) {
    if left.len() > INLINE_DIFF_LIMIT || right.len() > INLINE_DIFF_LIMIT {
        let prefix: usize = left
            .chars()
            .zip(right.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        let suffix: usize = left[prefix..]
            .chars()
            .rev()
            .zip(right[prefix..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        let middle = |text: &str| {
            let range = prefix..text.len() - suffix;
            Vec::from_iter((!range.is_empty()).then_some(range))
        };
        return (middle(left), middle(right));
    }
    let extend = |ranges: &mut Ranges, start: usize, end: usize| match ranges.last_mut() {
        Some(last) if last.end == start => last.end = end,
        _ => ranges.push(start..end),
    };
    let (mut old, mut new) = (Ranges::new(), Ranges::new());
    let (mut old_at, mut new_at) = (0, 0);
    let diff = TextDiff::from_chars(left, right);
    // Marks scattered over unrelated lines would say nothing.
    if diff.ratio() < 0.4 {
        return (old, new);
    }
    for change in diff.iter_all_changes() {
        let len = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                old_at += len;
                new_at += len;
            }
            ChangeTag::Delete => {
                extend(&mut old, old_at, old_at + len);
                old_at += len;
            }
            ChangeTag::Insert => {
                extend(&mut new, new_at, new_at + len);
                new_at += len;
            }
        }
    }
    (old, new)
}

/// Stateful side-by-side document diff and hunk-merge engine.
#[derive(Debug, Clone)]
pub struct DiffEngine {
    left: RopeDocument,
    right: RopeDocument,
    rows: Vec<SideBySideRow>,
    hunks: Vec<DiffHunk>,
}

impl DiffEngine {
    /// Opens two files from disk (preserving their independent encodings and line endings)
    /// and computes their side-by-side diff.
    ///
    /// # Errors
    /// Returns an `io::Error` if either file cannot be opened.
    pub fn open_files(left_path: &Path, right_path: &Path) -> io::Result<Self> {
        let left = RopeDocument::open(left_path)?;
        let right = RopeDocument::open(right_path)?;
        Ok(Self::from_documents(left, right))
    }

    #[must_use]
    pub fn from_documents(left: RopeDocument, right: RopeDocument) -> Self {
        let mut engine = Self {
            left,
            right,
            rows: Vec::new(),
            hunks: Vec::new(),
        };
        engine.recompute();
        engine
    }

    #[must_use]
    pub const fn left(&self) -> &RopeDocument {
        &self.left
    }

    #[must_use]
    pub const fn right(&self) -> &RopeDocument {
        &self.right
    }

    #[must_use]
    pub fn rows(&self) -> &[SideBySideRow] {
        &self.rows
    }

    #[must_use]
    pub fn hunks(&self) -> &[DiffHunk] {
        &self.hunks
    }

    /// Recomputes aligned side-by-side rows and hunks from the current left and right documents.
    #[allow(clippy::too_many_lines)]
    pub fn recompute(&mut self) {
        self.rows.clear();
        self.hunks.clear();

        let left_text = self.left.text();
        let right_text = self.right.text();
        let left_lines: Vec<&str> = split_lines_keep(&left_text);
        let right_lines: Vec<&str> = split_lines_keep(&right_text);
        let diff = TextDiff::from_slices(&left_lines, &right_lines);

        for op in diff.ops() {
            match *op {
                DiffOp::Equal {
                    old_index,
                    new_index,
                    len,
                } => {
                    for i in 0..len {
                        self.rows.push(SideBySideRow {
                            kind: DiffRowKind::Equal,
                            hunk_index: None,
                            left_line: Some(old_index + i),
                            left_text: strip_nl(left_lines[old_index + i]),
                            right_line: Some(new_index + i),
                            right_text: strip_nl(right_lines[new_index + i]),
                            left_changes: Vec::new(),
                            right_changes: Vec::new(),
                        });
                    }
                }
                DiffOp::Delete {
                    old_index,
                    old_len,
                    new_index,
                } => {
                    let hunk_idx = self.hunks.len();
                    let first_row = self.rows.len();
                    self.hunks.push(DiffHunk {
                        index: hunk_idx,
                        kind: DiffRowKind::Delete,
                        left_lines: old_index..(old_index + old_len),
                        right_lines: new_index..new_index,
                        first_display_row: first_row,
                    });
                    for i in 0..old_len {
                        self.rows.push(SideBySideRow {
                            kind: DiffRowKind::Delete,
                            hunk_index: Some(hunk_idx),
                            left_line: Some(old_index + i),
                            left_text: strip_nl(left_lines[old_index + i]),
                            right_line: None,
                            right_text: String::new(),
                            left_changes: Vec::new(),
                            right_changes: Vec::new(),
                        });
                    }
                }
                DiffOp::Insert {
                    old_index,
                    new_index,
                    new_len,
                } => {
                    let hunk_idx = self.hunks.len();
                    let first_row = self.rows.len();
                    self.hunks.push(DiffHunk {
                        index: hunk_idx,
                        kind: DiffRowKind::Insert,
                        left_lines: old_index..old_index,
                        right_lines: new_index..(new_index + new_len),
                        first_display_row: first_row,
                    });
                    for i in 0..new_len {
                        self.rows.push(SideBySideRow {
                            kind: DiffRowKind::Insert,
                            hunk_index: Some(hunk_idx),
                            left_line: None,
                            left_text: String::new(),
                            right_line: Some(new_index + i),
                            right_text: strip_nl(right_lines[new_index + i]),
                            left_changes: Vec::new(),
                            right_changes: Vec::new(),
                        });
                    }
                }
                DiffOp::Replace {
                    old_index,
                    old_len,
                    new_index,
                    new_len,
                } => {
                    let hunk_idx = self.hunks.len();
                    let first_row = self.rows.len();
                    self.hunks.push(DiffHunk {
                        index: hunk_idx,
                        kind: DiffRowKind::Replace,
                        left_lines: old_index..(old_index + old_len),
                        right_lines: new_index..(new_index + new_len),
                        first_display_row: first_row,
                    });
                    let max_len = old_len.max(new_len);
                    for i in 0..max_len {
                        let l_line = (i < old_len).then_some(old_index + i);
                        let r_line = (i < new_len).then_some(new_index + i);
                        let left_text =
                            l_line.map_or_else(String::new, |idx| strip_nl(left_lines[idx]));
                        let right_text =
                            r_line.map_or_else(String::new, |idx| strip_nl(right_lines[idx]));
                        let (left_changes, right_changes) = if l_line.and(r_line).is_some() {
                            inline_changes(&left_text, &right_text)
                        } else {
                            (Vec::new(), Vec::new())
                        };
                        self.rows.push(SideBySideRow {
                            kind: DiffRowKind::Replace,
                            hunk_index: Some(hunk_idx),
                            left_line: l_line,
                            left_text,
                            right_line: r_line,
                            right_text,
                            left_changes,
                            right_changes,
                        });
                    }
                }
            }
        }
    }

    /// Merges `hunk_index` from the left document into the right document, preserving right's encoding.
    pub fn merge_left_to_right(&mut self, hunk_index: usize) -> bool {
        let Some(hunk) = self.hunks.get(hunk_index).cloned() else {
            return false;
        };
        let left_text = self.left.text();
        let left_lines = split_lines_keep(&left_text);
        let replacement: String = left_lines[hunk.left_lines.clone()].concat();

        replace_line_range(&mut self.right, hunk.right_lines, &replacement);
        self.recompute();
        true
    }

    /// Merges `hunk_index` from the right document into the left document, preserving left's encoding.
    pub fn merge_right_to_left(&mut self, hunk_index: usize) -> bool {
        let Some(hunk) = self.hunks.get(hunk_index).cloned() else {
            return false;
        };
        let right_text = self.right.text();
        let right_lines = split_lines_keep(&right_text);
        let replacement: String = right_lines[hunk.right_lines.clone()].concat();

        replace_line_range(&mut self.left, hunk.left_lines, &replacement);
        self.recompute();
        true
    }

    /// Whether a modified side's file was changed by another program.
    #[must_use]
    pub fn changed_on_disk(&self) -> bool {
        [&self.left, &self.right]
            .iter()
            .any(|doc| doc.is_modified() && doc.changed_on_disk())
    }

    /// Use when the user chose to overwrite outside changes.
    pub fn accept_disk_state(&mut self) {
        self.left.accept_disk_state();
        self.right.accept_disk_state();
    }

    /// Atomically saves the left document to `target` (preserving its original encoding/line endings).
    ///
    /// # Errors
    /// Returns an `io::Error` if saving fails.
    pub fn save_left(&mut self, target: &Path) -> io::Result<()> {
        self.left.save_atomic(target)
    }

    /// Atomically saves the right document to `target` (preserving its original encoding/line endings).
    ///
    /// # Errors
    /// Returns an `io::Error` if saving fails.
    pub fn save_right(&mut self, target: &Path) -> io::Result<()> {
        self.right.save_atomic(target)
    }
}

fn replace_line_range(doc: &mut RopeDocument, range: Range<usize>, replacement: &str) {
    let start_byte = doc.byte_of_line(range.start);
    let end_byte = doc.byte_of_line(range.end);
    if end_byte > start_byte {
        let _ = doc.delete(start_byte, end_byte);
    }
    if !replacement.is_empty() {
        doc.insert(start_byte, replacement);
    }
}

fn split_lines_keep(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split_inclusive('\n').collect()
}

fn strip_nl(line: &str) -> String {
    line.strip_suffix('\n').unwrap_or(line).to_owned()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::rope_doc::{LineEnding, TextEncoding};

    #[test]
    fn side_by_side_diff_merges_hunks_and_preserves_encodings() {
        let dir = std::env::temp_dir().join(format!("f9-diff-merge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir diff dir");

        let left_path = dir.join("left.txt");
        let right_path = dir.join("right.txt");

        // Left is UTF-8 LF; right is UTF-16 LE CRLF!
        fs::write(&left_path, "header\nleft_v2\nfooter\n").expect("write left");
        let mut right_utf16 = vec![0xFF, 0xFE];
        for unit in "header\r\nright_v1\r\nfooter\r\n".encode_utf16() {
            right_utf16.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&right_path, &right_utf16).expect("write right");

        let mut engine = DiffEngine::open_files(&left_path, &right_path).expect("open diff");
        assert_eq!(engine.hunks().len(), 1);
        assert_eq!(engine.hunks()[0].kind, DiffRowKind::Replace);
        let row = &engine.rows()[1];
        assert_eq!(row.left_changes.last().map(|range| range.end), Some(7));
        assert_eq!(row.right_changes.last().map(|range| range.end), Some(8));
        assert_eq!(
            inline_changes("a = 1;", "a = 2;"),
            (
                std::iter::once(4..5).collect(),
                std::iter::once(4..5).collect()
            )
        );
        assert_eq!(
            inline_changes("fn old() {}", "const LIMIT: u32 = 40;"),
            (Vec::new(), Vec::new())
        );
        let long = "x".repeat(INLINE_DIFF_LIMIT);
        assert_eq!(
            inline_changes(&format!("{long}old;"), &format!("{long}é;")),
            (
                std::iter::once(INLINE_DIFF_LIMIT..INLINE_DIFF_LIMIT + 3).collect(),
                std::iter::once(INLINE_DIFF_LIMIT..INLINE_DIFF_LIMIT + 2).collect()
            )
        );

        assert!(engine.merge_left_to_right(0));
        assert!(
            engine.hunks().is_empty(),
            "after merging hunk, files should match"
        );
        assert_eq!(engine.right().encoding(), TextEncoding::Utf16Le);
        assert_eq!(engine.right().line_ending(), LineEnding::CrLf);

        engine.save_right(&right_path).expect("save merged right");
        let reloaded = RopeDocument::open(&right_path).expect("reload right");
        assert_eq!(reloaded.encoding(), TextEncoding::Utf16Le);
        assert_eq!(reloaded.line_ending(), LineEnding::CrLf);
        assert_eq!(reloaded.text(), "header\nleft_v2\nfooter\n");

        let _ = fs::remove_dir_all(&dir);
    }
}
