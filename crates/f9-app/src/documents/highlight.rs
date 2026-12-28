//! Syntax colors of Compare files, computed off the UI thread so that large files open at once.

use std::path::{Path, PathBuf};

use f9_contracts::SyntaxSpan;
use f9_core::Task;
use f9_mod_doc::SyntaxHighlighter;

use super::Documents;
use crate::context::Context;

/// Larger files are compared without syntax colors.
const HIGHLIGHT_LIMIT: usize = 4 * 1024 * 1024;

type LineSpans = Vec<Vec<SyntaxSpan>>;

pub(super) type DiffHighlightJob = Task<(LineSpans, LineSpans)>;

/// Splits the highlight spans of `text` into line-relative spans.
fn line_spans(path: &Path, text: &str) -> LineSpans {
    let Some(language) =
        SyntaxHighlighter::detect_language(path).filter(|_| text.len() <= HIGHLIGHT_LIMIT)
    else {
        return Vec::new();
    };
    let starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(index, _)| index + 1))
        .collect();
    let mut lines = vec![Vec::new(); starts.len()];
    for span in SyntaxHighlighter::highlight(language, text) {
        let first = starts.partition_point(|start| *start <= span.start_byte) - 1;
        for (line, &start) in starts.iter().enumerate().skip(first) {
            if start >= span.end_byte {
                break;
            }
            lines[line].push(SyntaxSpan {
                start_byte: span.start_byte.saturating_sub(start),
                end_byte: span.end_byte - start,
                role: span.role,
            });
        }
    }
    lines
}

impl Documents {
    /// Starts highlighting both sides of the open comparison, replacing any earlier job.
    pub(super) fn start_diff_highlight(&mut self, cx: &mut Context) {
        self.diff.highlight = None;
        if let Some(view) = cx.shell.diff_mut() {
            view.left_syntax.clear();
            view.right_syntax.clear();
        }
        let (Some(engine), Some((left_path, right_path))) =
            (self.diff.engine.as_ref(), self.diff.paths.as_ref())
        else {
            return;
        };
        let sides: [(PathBuf, String); 2] = [
            (left_path.clone(), engine.left().text()),
            (right_path.clone(), engine.right().text()),
        ];
        self.diff.highlight = Some(Task::spawn("f9-diff-highlight", (), move |_| {
            let [left, right] = sides.map(|(path, text)| line_spans(&path, &text));
            (left, right)
        }));
    }

    pub(crate) fn poll_diff_highlight(&mut self, cx: &mut Context) {
        let Some(result) = self.diff.highlight.as_ref().and_then(Task::take) else {
            return;
        };
        self.diff.highlight = None;
        if let Ok((left, right)) = result
            && let Some(view) = cx.shell.diff_mut()
        {
            view.left_syntax = left;
            view.right_syntax = right;
            cx.shell.render();
        }
    }
}
