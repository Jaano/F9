//! Composable document helpers: `GitGutter` (`gix` + hunk revert) and `SimpleIndent`.

use std::path::Path;

use f9_contracts::{DocumentHelper, GutterKind, GutterMark};
use similar::{ChangeTag, TextDiff};

/// Pure-Rust Git gutter helper backed by `gix`, computing line marks against `HEAD`
/// and supporting single-hunk revert back to `HEAD`.
#[derive(Debug, Clone, Default)]
pub struct GitGutter {
    head_text: Option<String>,
}

impl GitGutter {
    /// Loads the `HEAD` blob for `file_path` using `gix::discover` inside a Git worktree.
    #[must_use]
    pub fn for_file(file_path: &Path) -> Self {
        Self {
            head_text: load_head_blob_text(file_path),
        }
    }

    /// Constructs a [`GitGutter`] directly from a known `HEAD` text (useful for tests/previews).
    #[must_use]
    pub fn from_head_text(head_text: String) -> Self {
        Self {
            head_text: Some(head_text),
        }
    }

    #[must_use]
    pub fn has_head_baseline(&self) -> bool {
        self.head_text.is_some()
    }

    #[must_use]
    pub fn head_text(&self) -> Option<&str> {
        self.head_text.as_deref()
    }

    /// Computes 0-based [`GutterMark`]s comparing `HEAD` against `current_text`.
    #[must_use]
    pub fn compute_marks(&self, current_text: &str) -> Vec<GutterMark> {
        let Some(base) = self.head_text.as_deref() else {
            return Vec::new();
        };
        compute_gutter_marks(base, current_text)
    }

    /// Reverts the Git hunk covering 0-based `target_line` in `current_text` back to `HEAD`,
    /// returning the updated document text if a matching hunk was reverted.
    #[must_use]
    pub fn revert_hunk(&self, current_text: &str, target_line: usize) -> Option<String> {
        let base = self.head_text.as_deref()?;
        revert_single_hunk(base, current_text, target_line)
    }
}

impl DocumentHelper for GitGutter {
    fn id(&self) -> &'static str {
        "git-gutter"
    }

    fn supports_viewer(&self) -> bool {
        true
    }

    fn supports_editor(&self) -> bool {
        true
    }
}

fn load_head_blob_text(file_path: &Path) -> Option<String> {
    let canonical = std::fs::canonicalize(file_path).ok()?;
    let parent = canonical.parent()?;
    let repo = gix::discover(parent).ok()?;
    let workdir = repo.workdir()?;
    let workdir_canon = std::fs::canonicalize(workdir).ok()?;
    let rel = canonical.strip_prefix(&workdir_canon).ok()?;
    let rel_str = rel.to_str()?;

    let commit = repo.head_commit().ok()?;
    let tree = commit.tree().ok()?;
    let entry = tree.lookup_entry_by_path(rel_str).ok()??;
    let object = entry.object().ok()?;
    let bytes = object.data.as_slice();
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn compute_gutter_marks(base: &str, current: &str) -> Vec<GutterMark> {
    let diff = TextDiff::from_lines(base, current);
    let mut marks = Vec::new();

    for op in diff.ops() {
        match op {
            similar::DiffOp::Equal { .. } => {}
            similar::DiffOp::Insert {
                new_index, new_len, ..
            } => {
                for line in *new_index..(*new_index + *new_len) {
                    marks.push(GutterMark {
                        line,
                        kind: GutterKind::Added,
                    });
                }
            }
            similar::DiffOp::Replace {
                new_index, new_len, ..
            } => {
                for line in *new_index..(*new_index + *new_len) {
                    marks.push(GutterMark {
                        line,
                        kind: GutterKind::Modified,
                    });
                }
            }
            similar::DiffOp::Delete { new_index, .. } => {
                marks.push(GutterMark {
                    line: *new_index,
                    kind: GutterKind::DeletedAbove,
                });
            }
        }
    }
    marks
}

fn revert_single_hunk(base: &str, current: &str, target_line: usize) -> Option<String> {
    let diff = TextDiff::from_lines(base, current);
    let mut reverted = false;
    let mut out = String::with_capacity(current.len());

    for op in diff.ops() {
        let covers_target = match *op {
            similar::DiffOp::Equal { .. } => false,
            similar::DiffOp::Insert {
                new_index, new_len, ..
            }
            | similar::DiffOp::Replace {
                new_index, new_len, ..
            } => target_line >= new_index && target_line < new_index + new_len,
            similar::DiffOp::Delete { new_index, .. } => target_line == new_index,
        };

        if covers_target && !reverted {
            reverted = true;
            for change in diff.iter_changes(op) {
                if matches!(change.tag(), ChangeTag::Equal | ChangeTag::Delete) {
                    out.push_str(change.value());
                }
            }
        } else {
            for change in diff.iter_changes(op) {
                if matches!(change.tag(), ChangeTag::Equal | ChangeTag::Insert) {
                    out.push_str(change.value());
                }
            }
        }
    }

    reverted.then_some(out)
}

/// Auto-indentation helper preserving leading whitespace and indenting after block openers.
#[derive(Debug, Default, Clone, Copy)]
pub struct SimpleIndent;

impl SimpleIndent {
    /// Computes the indentation prefix to insert after pressing `Enter` at the end of `prev_line`.
    #[must_use]
    pub fn compute_newline_indent(prev_line: &str, tab_size: u8, expand_tabs: bool) -> String {
        let base: String = prev_line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let trimmed = prev_line.trim_end();
        let opens_block = trimmed.ends_with('{')
            || trimmed.ends_with(':')
            || trimmed.ends_with('(')
            || trimmed.ends_with('[');
        if !opens_block {
            return base;
        }
        let step = if expand_tabs {
            " ".repeat(usize::from(tab_size.max(1)))
        } else {
            "\t".to_owned()
        };
        format!("{base}{step}")
    }
}

impl DocumentHelper for SimpleIndent {
    fn id(&self) -> &'static str {
        "simple-indent"
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use super::*;

    #[test]
    fn git_gutter_discovers_real_worktree_marks_changes_and_reverts_hunk() {
        let repo_dir = std::env::temp_dir().join(format!("f9-git-gutter-{}", std::process::id()));
        let _ = fs::remove_dir_all(&repo_dir);
        fs::create_dir_all(&repo_dir).expect("mkdir repo");

        // Initialize a real temporary git repo with one committed file.
        let run_git = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(&repo_dir)
                .args(args)
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.name", "F9 Test"]);
        run_git(&["config", "user.email", "f9@example.com"]);

        let file = repo_dir.join("main.rs");
        let original = "line1\nline2\nline3\nline4\n";
        fs::write(&file, original).expect("write original");
        run_git(&["add", "main.rs"]);
        run_git(&["commit", "-q", "-m", "initial"]);

        let gutter = GitGutter::for_file(&file);
        assert!(gutter.has_head_baseline());

        // Modify line 1, add a line after line 1, and delete line 3.
        let edited = "line1\nline2_mod\ninserted\nline4\n";
        let marks = gutter.compute_marks(edited);
        assert!(
            marks
                .iter()
                .any(|m| m.line == 1 && m.kind == GutterKind::Modified)
        );
        assert!(
            marks
                .iter()
                .any(|m| m.line == 2 && m.kind == GutterKind::Modified)
        );

        // Revert the hunk covering line 1 restores the original content!
        let reverted = gutter.revert_hunk(edited, 1).expect("revert hunk");
        assert_eq!(reverted, original);

        let _ = fs::remove_dir_all(&repo_dir);
    }

    #[test]
    fn simple_indent_works() {
        let line = "    fn compute_total(x: i32) {";
        assert_eq!(
            SimpleIndent::compute_newline_indent(line, 4, true),
            "        "
        );
        assert_eq!(
            SimpleIndent::compute_newline_indent("    let x = 1;", 4, true),
            "    "
        );
    }
}
