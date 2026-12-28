//! The Viewer's grep filter, neighbouring files and locating the viewed file.

use std::fs;
use std::io::BufRead;
use std::path::Path;

use f9_core::LineFilter;
use f9_mod_doc::{RopeDocument, TextEncoding};
use f9_tui::{DocumentMode, DocumentViewState, TuiShell, ViewPosition, WidgetId};

use super::Documents;
use crate::context::Context;

const GREP_LINE_LIMIT: usize = 200_000;
const HISTORY_LIMIT: usize = 20;

fn remember(history: &mut Vec<String>, value: &str) {
    if value.is_empty() {
        return;
    }
    history.retain(|old| old != value);
    history.insert(0, value.to_owned());
    history.truncate(HISTORY_LIMIT);
}

fn value<'a>(values: &'a [(WidgetId, String)], id: &str) -> &'a str {
    values
        .iter()
        .find(|(key, _)| key.0 == id)
        .map_or("", |(_, value)| value.as_str())
}

#[allow(
    clippy::unused_self,
    reason = "components are called through their instance"
)]
impl Documents {
    pub(crate) fn open_grep_dialog(&mut self, cx: &mut Context) {
        let filter = &self.grep;
        let dialog = TuiShell::grep_dialog(
            &filter.pattern,
            &filter.exclude,
            filter.context,
            filter.case_sensitive,
            filter.whole_words,
            &cx.settings.viewer.grep_history,
            &cx.settings.viewer.grep_exclude_history,
        );
        cx.shell.dialogs_mut().push(dialog);
    }

    pub(crate) fn accept_grep(&mut self, cx: &mut Context, values: &[(WidgetId, String)]) {
        self.grep = LineFilter {
            pattern: value(values, "pattern").to_owned(),
            exclude: value(values, "exclude").to_owned(),
            context: value(values, "context").trim().parse().unwrap_or(0),
            case_sensitive: value(values, "case_sensitive") == "Checked",
            whole_words: value(values, "whole_words") == "Checked",
        };
        if self.grep.is_empty() {
            return;
        }
        remember(&mut cx.settings.viewer.grep_history, &self.grep.pattern);
        remember(
            &mut cx.settings.viewer.grep_exclude_history,
            &self.grep.exclude,
        );
        let _ = cx.config_store.save_settings(&cx.settings);
        if let Err(error) = self.apply_grep(cx) {
            cx.shell.report_error("Grep", error);
        }
    }

    /// Filters the whole document, however much of it the view holds.
    fn apply_grep(&mut self, cx: &mut Context) -> Result<(), String> {
        let lines = if let Some(rope) = self.doc.rope.as_ref() {
            let text = rope.text();
            self.grep
                .apply(text.lines().map(str::to_owned), GREP_LINE_LIMIT)?
        } else {
            let Some(path) = self.doc.path.clone() else {
                return Ok(());
            };
            let label = cx.shell.document().map(|doc| doc.encoding_label.clone());
            let encoding = TextEncoding::CHOICES
                .into_iter()
                .find(|choice| Some(choice.label()) == label.as_deref())
                .unwrap_or_default();
            let file = fs::File::open(path).map_err(|error| error.to_string())?;
            let mut reader = std::io::BufReader::new(file);
            if encoding.label().starts_with("UTF-16") {
                let mut raw = Vec::new();
                std::io::Read::read_to_end(&mut reader, &mut raw)
                    .map_err(|error| error.to_string())?;
                let text = encoding.decode(&raw);
                self.grep
                    .apply(text.lines().map(str::to_owned), GREP_LINE_LIMIT)?
            } else {
                let lines = reader.split(b'\n').map_while(Result::ok).map(|raw| {
                    let mut line = encoding.decode(&raw);
                    if line.ends_with('\r') {
                        line.pop();
                    }
                    line
                });
                self.grep.apply(lines, GREP_LINE_LIMIT)?
            }
        };
        if lines.len() == GREP_LINE_LIMIT {
            cx.shell
                .set_status(format!("Grep: showing the first {GREP_LINE_LIMIT} lines"));
        }
        let text = lines.join("\n");
        let path = self.doc.path.clone();
        let Some(mut doc) = cx.shell.take_document() else {
            return Ok(());
        };
        // A second filter still returns to where the first one started.
        self.doc.unfiltered.get_or_insert(doc.position());
        self.leave_large_text(&mut doc, false);
        doc.filtered = true;
        doc.set_text(&text);
        self.analyse_new_text(cx, &mut doc, path.as_deref(), &text, false);
        doc.selection_anchor = None;
        doc.forget_positions();
        doc.set_position(ViewPosition::default());
        cx.shell.set_document(Some(doc));
        Ok(())
    }

    /// Shows the whole file again, where it was before filtering.
    pub(crate) fn clear_grep(&mut self, cx: &mut Context) {
        let Some(position) = self.doc.unfiltered.take() else {
            return;
        };
        if let Some(doc) = cx.shell.document_mut() {
            doc.filtered = false;
            doc.forget_positions();
        }
        if self.doc.rope.is_some() {
            self.sync_doc_from_rope(cx);
        } else {
            let label = cx.shell.document().map(|doc| doc.encoding_label.clone());
            let encoding = TextEncoding::CHOICES
                .into_iter()
                .find(|choice| Some(choice.label()) == label.as_deref());
            self.show_sparse_text(cx, encoding.unwrap_or_default());
        }
        // A large file returns to its place in the file.
        if let Some(doc) = cx.shell.document_mut()
            && doc.window.is_none()
        {
            doc.set_position(position);
        }
    }

    /// The text the view shows; a filtered view differs from the file.
    pub(crate) fn shown_text(&self, cx: &Context) -> Option<String> {
        let doc = cx.shell.document()?;
        if doc.filtered {
            Some(doc.lines.join("\n"))
        } else {
            self.doc.rope.as_ref().map(RopeDocument::text)
        }
    }

    pub(crate) fn viewer_selection(&self, cx: &Context) -> Option<String> {
        if let Some(selected) = self.large_selection(cx) {
            return selected.ok();
        }
        let range = cx
            .shell
            .document()
            .filter(|doc| doc.mode == DocumentMode::Viewer)
            .and_then(DocumentViewState::selection_range)?;
        Some(self.shown_text(cx)?.get(range)?.to_owned())
    }

    pub(crate) fn copy_viewer_selection(&mut self, cx: &mut Context) {
        if let Some(Err(error)) = self.large_selection(cx) {
            cx.shell.report_error("Copy", error);
        } else if let Some(text) = self.viewer_selection(cx) {
            cx.set_clipboard_text(text);
        }
    }

    /// Opens the next or previous file of the panel the Viewer was started from. `folder` is
    /// what that panel shows, when it shows a local folder.
    pub(crate) fn view_adjacent(&mut self, cx: &mut Context, forward: bool, folder: Option<&Path>) {
        let (Some(side), Some(path)) = (self.doc.source, self.doc.path.clone()) else {
            return;
        };
        if folder.is_none() || folder != path.parent() {
            return;
        }
        let files: Vec<String> = cx
            .shell
            .panel(side)
            .visible_entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .map(|entry| entry.name.to_string())
            .collect();
        let name = path.file_name().map(|name| name.to_string_lossy());
        let Some(at) = files
            .iter()
            .position(|file| Some(file.as_str()) == name.as_deref())
        else {
            return;
        };
        let next = if forward {
            files.get(at + 1)
        } else {
            at.checked_sub(1).and_then(|at| files.get(at))
        };
        let Some(next) = next.map(|name| path.with_file_name(name)) else {
            return;
        };
        let wrap = cx
            .shell
            .document()
            .map(|doc| (doc.word_wrap, doc.wrap_words, doc.show_scrollbar));
        if !self.open_document(cx, &next, DocumentMode::Viewer, None) {
            return;
        }
        self.doc.source = Some(side);
        if let (Some((word_wrap, wrap_words, scrollbar)), Some(doc)) =
            (wrap, cx.shell.document_mut())
        {
            doc.word_wrap = word_wrap;
            doc.wrap_words = wrap_words;
            doc.show_scrollbar = scrollbar;
        }
        self.record_view_history(cx, next.display().to_string());
    }

    pub(crate) fn save_viewer_scrollbar(&mut self, cx: &mut Context) {
        if let Some(doc) = cx.shell.document() {
            cx.settings.viewer.scrollbar = doc.show_scrollbar;
            let _ = cx.config_store.save_settings(&cx.settings);
        }
    }
}
