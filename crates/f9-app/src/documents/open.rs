//! Opening, editing and comparing files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use f9_contracts::{AppSettings, HistoryKind, TextEdit};
use f9_core::{DocumentSearchQuery, search_document_text};
use f9_mod_doc::{
    Analysis, DiffEngine, DiffRowKind, GitGutter, LiveSyntax, RopeDocument, SimpleIndent,
    SparseByteBuffer, SyntaxHighlighter, TextEncoding,
};
use f9_tui::{
    DialogKind, DialogPayload, DiffLineTone, DiffViewAction, DiffViewRow, DiffViewState,
    DocumentMode, DocumentViewAction, DocumentViewState, TuiShell, WidgetId,
};

use super::backing::{
    DiffBacking, DiskChangeContext, DocSearchState, DocumentBacking, SaveAsContext,
};
use super::{Documents, SaveDefaults};
use crate::context::Context;
use crate::events::Event;
use crate::host::PasteTarget;

const LARGE_TEXT_THRESHOLD: u64 = 16 * 1024 * 1024;
pub(super) const HEX_VIEWPORT_BYTES: usize = 4096;
/// Larger texts are not waited for after a keystroke.
const WAITED_TEXT_LIMIT: usize = 64 * 1024;

/// Use when a document opens and when the settings change while one is open.
pub(crate) const fn apply_document_settings(doc: &mut DocumentViewState, settings: &AppSettings) {
    let (viewer, editor) = (&settings.viewer, &settings.editor);
    doc.show_line_numbers = viewer.line_numbers;
    doc.show_scrollbar = viewer.scrollbar;
    doc.editor_line_numbers = editor.line_numbers;
    doc.editor_scrollbar = editor.scrollbar;
    doc.show_git_gutter = editor.git_gutter;
    doc.tab_size = editor.tab_size;
    doc.expand_tabs = editor.expand_tabs;
}

#[allow(
    clippy::unused_self,
    reason = "components are called through their instance"
)]
impl Documents {
    /// Opens `input` of `folder` in the Editor, creating it there when saved if it is new.
    pub(crate) fn edit_new_file(&mut self, cx: &mut Context, input: &str, folder: &Path) {
        if input.is_empty() {
            self.open_pipe_document(cx, "Untitled", "", DocumentMode::Editor);
            return;
        }
        let path = folder.join(input);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                if !self.open_document(cx, &path, DocumentMode::Editor, None) {
                    cx.shell
                        .report_error("Error", format!("Cannot open {}", path.display()));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound && path.file_name().is_some() => {
                let title = path.file_name().unwrap_or_default().to_string_lossy();
                self.open_pipe_document(cx, &title, "", DocumentMode::Editor);
                self.doc.path = Some(path);
            }
            Err(err) => cx
                .shell
                .report_error("Error", format!("Cannot open {}: {err}", path.display())),
        }
    }

    /// Opens `path` in the unified `DocumentView` (`Viewer`, `Editor`, or `Hex`).
    /// Files larger than 16 MiB or opened in `Hex` mode stream lazily via `SparseByteBuffer`.
    pub(crate) fn open_document(
        &mut self,
        cx: &mut Context,
        path: &Path,
        requested_mode: DocumentMode,
        jump_line: Option<usize>,
    ) -> bool {
        let Ok(path) = std::path::absolute(path) else {
            return false;
        };
        let path = path.as_path();
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        if meta.is_dir() {
            return false;
        }
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Untitled")
            .to_owned();

        self.diff = DiffBacking::default();
        cx.shell.set_diff(None);
        self.doc.source = None;
        self.doc.temporary = false;
        self.doc.unfiltered = None;

        if meta.len() > LARGE_TEXT_THRESHOLD {
            return self.open_large_document(cx, path, title, requested_mode, jump_line);
        }

        let Ok(mut rope) = RopeDocument::open(path) else {
            return false;
        };
        let mut exact = true;
        if let Some(encoding) = self.chosen_encoding(path) {
            if encoding != rope.encoding() {
                exact = std::fs::read(path).is_ok_and(|raw| rope.reinterpret(&raw, encoding));
            }
        }
        let text = rope.text();
        let mut doc = DocumentViewState::new(title, requested_mode);
        doc.preview_only = !exact;
        apply_document_settings(&mut doc, &cx.settings);
        doc.syntax_palette = cx.shell.syntax_palette();
        doc.show_title_bar = cx.shell.show_title_bar();
        doc.show_key_bar = cx.shell.show_key_bar();
        rope.encoding().label().clone_into(&mut doc.encoding_label);
        rope.line_ending()
            .label()
            .clone_into(&mut doc.line_ending_label);
        doc.set_text(&text);

        if let Some(line) = jump_line {
            let target = line
                .saturating_sub(1)
                .min(doc.lines.len().saturating_sub(1));
            doc.cursor_line = target;
            doc.show_cursor(4);
        }

        self.doc.git_gutter = Some(Arc::new(GitGutter::for_file(path)));
        self.analyse_new_text(cx, &mut doc, Some(path), &text, true);

        self.doc.show_path(Some(path));
        self.doc.rope = Some(rope);
        self.doc.sparse = None;
        self.doc.large = None;
        cx.shell.set_document(Some(doc));
        self.sync_hex_from_rope(cx);
        cx.shell.render();
        cx.sync_dirty_cache();
        true
    }

    /// Opens a file too large to hold: it is viewed or edited as bytes, never edited as text.
    fn open_large_document(
        &mut self,
        cx: &mut Context,
        path: &Path,
        title: String,
        requested_mode: DocumentMode,
        jump_line: Option<usize>,
    ) -> bool {
        let Ok(mut sparse) = SparseByteBuffer::open(path) else {
            return false;
        };
        let slice = sparse.read_slice(0, HEX_VIEWPORT_BYTES).unwrap_or_default();
        let shown = if requested_mode == DocumentMode::Hex {
            DocumentMode::Hex
        } else {
            DocumentMode::Viewer
        };
        let mut doc = DocumentViewState::new(title, shown);
        apply_document_settings(&mut doc, &cx.settings);
        doc.syntax_palette = cx.shell.syntax_palette();
        doc.show_title_bar = cx.shell.show_title_bar();
        doc.show_key_bar = cx.shell.show_key_bar();
        // The git gutter needs the whole text.
        doc.show_git_gutter = false;
        doc.total_bytes = sparse.len();
        doc.hex_bytes.clone_from(&slice);
        let encoding = self
            .chosen_encoding(path)
            .unwrap_or_else(|| TextEncoding::detect(&slice));
        encoding.label().clone_into(&mut doc.encoding_label);
        self.doc.show_path(Some(path));
        self.doc.rope = None;
        self.doc.large = None;
        self.doc.sparse = Some(sparse);
        self.doc.git_gutter = None;
        self.doc.live = None;
        if shown == DocumentMode::Viewer && self.show_large_text(&mut doc, encoding).is_err() {
            return false;
        }
        cx.shell.set_document(Some(doc));
        if let Some(line) = jump_line {
            self.goto_large_line(cx, line as u64);
        }
        if requested_mode == DocumentMode::Editor {
            self.offer_large_hex(cx);
        }
        cx.shell.render();
        cx.sync_dirty_cache();
        true
    }

    /// Opens piped/stdin UTF-8 text directly in Viewer or Editor mode.
    pub(crate) fn open_pipe_document(
        &mut self,
        cx: &mut Context,
        title: &str,
        text: &str,
        mode: DocumentMode,
    ) -> bool {
        let rope = RopeDocument::from_text(text);
        let normalized = rope.text();
        let mut doc = DocumentViewState::new(title, mode);
        apply_document_settings(&mut doc, &cx.settings);
        self.doc.source = None;
        self.doc.temporary = true;
        self.doc.unfiltered = None;
        doc.syntax_palette = cx.shell.syntax_palette();
        doc.show_title_bar = cx.shell.show_title_bar();
        doc.show_key_bar = cx.shell.show_key_bar();
        rope.encoding().label().clone_into(&mut doc.encoding_label);
        rope.line_ending()
            .label()
            .clone_into(&mut doc.line_ending_label);
        doc.set_text(&normalized);

        self.diff = DiffBacking::default();
        cx.shell.set_diff(None);
        self.doc.show_path(None);
        self.doc.sparse = None;
        self.doc.large = None;
        self.doc.git_gutter = None;
        self.doc.live = None;
        self.doc.shown = Arc::from(normalized.as_str());
        self.doc.rope = Some(rope);
        cx.shell.set_document(Some(doc));
        cx.shell.render();
        cx.sync_dirty_cache();
        true
    }

    /// Opens two files side by side in `DiffView` (`Ctrl+D` / `f9 -d`).
    pub(crate) fn open_diff(
        &mut self,
        cx: &mut Context,
        left_path: &Path,
        right_path: &Path,
    ) -> bool {
        let Ok(engine) = DiffEngine::open_files(left_path, right_path) else {
            return false;
        };
        let (left_title, right_title) = distinct_titles(left_path, right_path);
        let mut state = build_diff_view_state(&engine, left_title, right_title);
        state.show_title_bar = cx.shell.show_title_bar();
        state.show_key_bar = cx.shell.show_key_bar();
        state.tab_width = cx.settings.editor.tab_size;

        self.doc = DocumentBacking::default();
        cx.shell.set_document(None);
        self.diff.engine = Some(engine);
        self.diff.paths = Some((left_path.to_path_buf(), right_path.to_path_buf()));
        cx.shell.set_diff(Some(state));
        self.start_diff_highlight(cx);
        cx.shell.render();
        cx.sync_dirty_cache();
        true
    }

    /// Analyses a text `doc` has just been given. What takes long arrives with a later frame.
    pub(super) fn analyse_new_text(
        &mut self,
        cx: &mut Context,
        doc: &mut DocumentViewState,
        path: Option<&Path>,
        text: &str,
        with_gutter: bool,
    ) {
        doc.syntax_spans.clear();
        doc.outline.clear();
        doc.gutter_marks.clear();
        doc.matching_pair = SyntaxHighlighter::find_matching_pair(text, doc.cursor_byte_offset());
        let wait = cx.waits.passive;
        self.analyse(doc, path, Arc::from(text), with_gutter, wait);
    }

    fn analyse(
        &mut self,
        doc: &mut DocumentViewState,
        path: Option<&Path>,
        text: Arc<str>,
        with_gutter: bool,
        wait: Duration,
    ) {
        let language = path.and_then(SyntaxHighlighter::detect_language);
        let gutter = self.doc.git_gutter.clone().filter(|_| with_gutter);
        self.doc.shown = Arc::clone(&text);
        if language.is_none() && gutter.is_none() {
            self.doc.live = None;
            return;
        }
        if self
            .doc
            .live
            .as_ref()
            .is_none_or(|live| live.language() != language)
        {
            self.doc.live = Some(LiveSyntax::new(language));
        }
        if let Some(live) = self.doc.live.as_mut() {
            live.submit(text, gutter);
            if let Some(analysis) = live.take(wait) {
                apply_analysis(doc, analysis);
            }
        }
    }

    /// Puts what the worker has found since the last frame into the view.
    pub(crate) fn poll_syntax(&mut self, cx: &mut Context) {
        let Some(doc) = cx.shell.document_mut() else {
            return;
        };
        let Some(analysis) = self
            .doc
            .live
            .as_ref()
            .and_then(|live| live.take(Duration::ZERO))
        else {
            return;
        };
        apply_analysis(doc, analysis);
        cx.shell.render();
    }

    pub(super) fn sync_doc_from_rope(&mut self, cx: &mut Context) {
        let Some(rope) = self.doc.rope.as_ref() else {
            return;
        };
        let text: Arc<str> = Arc::from(rope.text());
        let modified = rope.is_modified();
        let path = self.doc.path.clone();
        let edit = TextEdit::between(&self.doc.shown, &text);
        let wait = if text.len() <= WAITED_TEXT_LIMIT {
            cx.waits.edit
        } else {
            Duration::ZERO
        };

        if let Some(doc) = cx.shell.document_mut() {
            if let Some(edit) = edit {
                doc.edit_text(&text, edit);
            }
            doc.selection_anchor = None;
            doc.modified = modified;
            let max_line = doc.lines.len().saturating_sub(1);
            doc.cursor_line = doc.cursor_line.min(max_line);
            let line_chars = doc
                .lines
                .get(doc.cursor_line)
                .map_or(0, |l| l.chars().count());
            doc.cursor_col = doc.cursor_col.min(line_chars);
            doc.matching_pair =
                SyntaxHighlighter::find_matching_pair(&text, doc.cursor_byte_offset());
            if let Some(rope) = self.doc.rope.as_ref() {
                rope.encoding().label().clone_into(&mut doc.encoding_label);
                rope.line_ending()
                    .label()
                    .clone_into(&mut doc.line_ending_label);
            }
            self.analyse(doc, path.as_deref(), text, true, wait);
        }
        self.sync_hex_from_rope(cx);
    }

    pub(super) fn enter_hex_view(&mut self, cx: &mut Context) {
        if let Some(doc) = cx.shell.document_mut() {
            let window_top = doc
                .window
                .as_ref()
                .and_then(|window| window.offsets.get(doc.scroll_top))
                .map(|&offset| usize::try_from(offset).unwrap_or(usize::MAX));
            self.leave_large_text(doc, true);
            let at = if let Some(at) = window_top {
                at
            } else if doc.hex_origin == DocumentMode::Editor {
                doc.cursor_byte_offset()
            } else {
                doc.line_byte_starts
                    .get(doc.scroll_top)
                    .copied()
                    .unwrap_or(0)
            };
            let offset = self
                .doc
                .rope
                .as_ref()
                .map_or(at as u64, |rope| rope.file_offset(at));
            doc.hex_cursor_offset = offset;
            doc.hex_entry_offset = offset;
            doc.hex_base_offset = offset / 16 * 16;
            doc.hex_nibble_high = true;
        }
        if self.doc.rope.is_some() {
            self.sync_hex_from_rope(cx);
        } else {
            self.refresh_hex_from_sparse(cx);
        }
    }

    /// Use after the rope or view mode changes: in Hex mode a rope-backed document reads
    /// through a byte copy of the rope, so `sparse` is never written while a rope exists.
    pub(super) fn sync_hex_from_rope(&mut self, cx: &mut Context) {
        let (Some(rope), Some(doc)) = (self.doc.rope.as_ref(), cx.shell.document_mut()) else {
            return;
        };
        if doc.mode != DocumentMode::Hex {
            self.doc.sparse = None;
            return;
        }
        let mut bytes = SparseByteBuffer::from_bytes(rope.encode_bytes());
        doc.total_bytes = bytes.len();
        doc.hex_cursor_offset = doc.hex_cursor_offset.min(bytes.len().saturating_sub(1));
        if doc.hex_base_offset >= bytes.len() {
            doc.hex_base_offset = doc.hex_cursor_offset / 16 * 16;
        }
        doc.hex_bytes = bytes
            .read_slice(doc.hex_base_offset, HEX_VIEWPORT_BYTES)
            .unwrap_or_default();
        self.doc.sparse = Some(bytes);
    }

    /// Applies an edit made to `sparse` itself, which is the storage when there is no rope.
    pub(super) fn refresh_hex_from_sparse(&mut self, cx: &mut Context) {
        let (Some(sparse), Some(doc)) = (self.doc.sparse.as_mut(), cx.shell.document_mut()) else {
            return;
        };
        if let Ok(slice) = sparse.read_slice(doc.hex_base_offset, HEX_VIEWPORT_BYTES) {
            doc.hex_bytes = slice;
        }
        doc.modified = sparse.is_modified();
    }

    pub(crate) fn handle_document_action(&mut self, cx: &mut Context, action: DocumentViewAction) {
        self.apply_document_action(cx, action);
        self.follow_large_view(cx);
    }

    #[allow(clippy::too_many_lines)]
    fn apply_document_action(&mut self, cx: &mut Context, action: DocumentViewAction) {
        use DocumentViewAction as Action;
        let locked = cx.shell.document().is_some_and(|doc| {
            if doc.mode == DocumentMode::Hex {
                doc.hex_origin != DocumentMode::Editor
                    || self.doc.rope.as_ref().is_some_and(RopeDocument::is_lossy)
            } else {
                doc.read_only || doc.preview_only
            }
        });
        if locked
            && matches!(
                action,
                Action::InsertText(_)
                    | Action::InsertNewline
                    | Action::InsertTab
                    | Action::Backspace
                    | Action::DeleteForward
                    | Action::DeleteLine
                    | Action::DuplicateLine
                    | Action::Indent(_)
                    | Action::InsertPath
                    | Action::CutSelection
                    | Action::PasteRequested
                    | Action::Undo
                    | Action::Redo
                    | Action::RevertGitHunk(_)
                    | Action::ReplaceRequested
                    | Action::HexWriteNibble { .. }
            )
        {
            return;
        }
        // Anything that reloads or reinterprets the text works on the whole file.
        if matches!(
            action,
            Action::ToggleMode(_) | Action::CycleEncoding | Action::EncodingRequested
        ) {
            self.clear_grep(cx);
        }
        let viewing = cx
            .shell
            .document()
            .is_some_and(|doc| doc.mode == DocumentMode::Viewer);
        match action {
            Action::GrepRequested => self.open_grep_dialog(cx),
            Action::ClearFilter => self.clear_grep(cx),
            Action::Peek => {
                cx.emit(Event::Peek);
            }
            Action::NextFile => cx.emit(Event::ViewAdjacent { forward: true }),
            Action::PreviousFile => cx.emit(Event::ViewAdjacent { forward: false }),
            Action::ToggleScrollbar => self.save_viewer_scrollbar(cx),
            Action::LocateFile if viewing => cx.emit(Event::LocateViewed),
            Action::CopySelection if viewing => self.copy_viewer_selection(cx),
            Action::Close => {
                if cx.shell.document().is_some() {
                    self.confirm_editor_close(cx, false);
                } else {
                    self.close_editor_document(cx);
                }
            }
            DocumentViewAction::ToggleMode(DocumentMode::Hex) => self.enter_hex_view(cx),
            DocumentViewAction::ToggleMode(DocumentMode::Viewer | DocumentMode::Editor) => {
                let moved = cx.shell.document_mut().and_then(|doc| {
                    let offset = doc.hex_cursor_offset;
                    let moved = offset != doc.hex_entry_offset;
                    doc.hex_entry_offset = offset;
                    moved.then_some(offset)
                });
                if self.doc.rope.is_some() {
                    self.sync_doc_from_rope(cx);
                } else {
                    self.return_to_large_text(cx, moved);
                    return;
                }
                if let (Some(offset), Some(rope), Some(doc)) =
                    (moved, self.doc.rope.as_ref(), cx.shell.document_mut())
                {
                    doc.show_byte(rope.text_offset(offset));
                }
            }
            Action::InsertText(text) => self.replace_editor_selection(cx, &text),
            Action::Backspace => self.delete_editor_text(cx, false),
            Action::DeleteForward => self.delete_editor_text(cx, true),
            Action::DeleteLine => self.edit_editor_line(cx, false),
            Action::DuplicateLine => self.edit_editor_line(cx, true),
            Action::Indent(increase) => self.indent_editor_lines(cx, increase),
            Action::CopySelection => {
                let text = self.editor_copy_text(cx);
                if !text.is_empty() {
                    cx.set_clipboard_text(text);
                }
            }
            Action::CutSelection => {
                if let Some(text) = self.editor_selection(cx) {
                    cx.set_clipboard_text(text);
                    self.replace_editor_selection(cx, "");
                }
            }
            Action::PasteRequested => {
                let path = self.current_editor_source_path();
                cx.request_paste(PasteTarget::Editor(path));
            }
            Action::InsertPath => {
                if let Some(path) = self.current_editor_source_path() {
                    self.replace_editor_selection(cx, &path);
                }
            }
            Action::InsertTab => {
                if let Some(doc) = cx.shell.document() {
                    let text = if doc.expand_tabs {
                        " ".repeat(doc.editor_tab_padding())
                    } else {
                        "\t".to_owned()
                    };
                    self.replace_editor_selection(cx, &text);
                }
            }
            Action::OpenEditorMenu => self.open_editor_menu(cx),
            Action::ConfigureTabSize => self.open_editor_tab_size(cx),
            Action::ToggleExpandTabs => {
                if let Some(doc) = cx.shell.document_mut() {
                    doc.expand_tabs = !doc.expand_tabs;
                }
            }
            Action::ToggleLineNumbers
            | Action::ToggleWhitespace
            | Action::SwitchHexAccess
            | Action::Refresh
            | DocumentViewAction::None => {}
            Action::TextStart => self.show_large_edge(cx, false),
            Action::TextEnd => self.show_large_edge(cx, true),
            Action::CancelSearch => self.cancel_large_search(cx),
            DocumentViewAction::Undo => {
                if let Some(rope) = self.doc.rope.as_mut() {
                    if rope.undo() {
                        self.sync_doc_from_rope(cx);
                    }
                } else if self.doc.sparse.as_mut().is_some_and(SparseByteBuffer::undo) {
                    self.refresh_hex_from_sparse(cx);
                }
            }
            DocumentViewAction::Redo => {
                if let Some(rope) = self.doc.rope.as_mut() {
                    if rope.redo() {
                        self.sync_doc_from_rope(cx);
                    }
                } else if self.doc.sparse.as_mut().is_some_and(SparseByteBuffer::redo) {
                    self.refresh_hex_from_sparse(cx);
                }
            }
            DocumentViewAction::RevertGitHunk(line) => {
                let reverted = self
                    .doc
                    .rope
                    .as_ref()
                    .zip(self.doc.git_gutter.as_ref())
                    .and_then(|(rope, gutter)| gutter.revert_hunk(&rope.text(), line));
                if let Some(new_text) = reverted {
                    if let Some(rope) = self.doc.rope.as_mut() {
                        let len = rope.byte_len();
                        let _ = rope.delete(0, len);
                        rope.insert(0, &new_text);
                    }
                    self.sync_doc_from_rope(cx);
                }
            }
            Action::InsertNewline => {
                let mut text = "\n".to_owned();
                if cx.settings.editor.auto_indent {
                    if let Some(doc) = cx.shell.document() {
                        // A selection is replaced at its leading edge.
                        let offset = doc
                            .selection_range()
                            .map_or_else(|| doc.cursor_byte_offset(), |s| s.start);
                        let line = doc
                            .line_byte_starts
                            .partition_point(|&b| b <= offset)
                            .saturating_sub(1);
                        let relative = offset - doc.line_byte_starts[line];
                        text.push_str(&SimpleIndent::compute_newline_indent(
                            &doc.lines[line][..relative],
                            doc.tab_size,
                            doc.expand_tabs,
                        ));
                    }
                }
                self.replace_editor_selection(cx, &text);
            }
            DocumentViewAction::HexPageRequested(base_offset) => {
                if let Some(sparse) = self.doc.sparse.as_mut() {
                    if let Ok(slice) = sparse.read_slice(base_offset, HEX_VIEWPORT_BYTES) {
                        if let Some(doc) = cx.shell.document_mut() {
                            doc.hex_base_offset = base_offset;
                            doc.hex_bytes = slice;
                        }
                    }
                }
            }
            DocumentViewAction::HexWriteNibble {
                offset,
                nibble,
                high,
            } => {
                let Some(old_byte) = self
                    .doc
                    .sparse
                    .as_mut()
                    .and_then(|sparse| sparse.read_slice(offset, 1).ok())
                    .and_then(|bytes| bytes.first().copied())
                else {
                    return;
                };
                let new_byte = if high {
                    (nibble << 4) | (old_byte & 0x0F)
                } else {
                    (old_byte & 0xF0) | (nibble & 0x0F)
                };
                if let Some(rope) = self.doc.rope.as_mut() {
                    if usize::try_from(offset).is_ok_and(|at| rope.overwrite_byte(at, new_byte)) {
                        self.sync_doc_from_rope(cx);
                    }
                } else if self
                    .doc
                    .sparse
                    .as_mut()
                    .is_some_and(|sparse| sparse.overwrite(offset, &[new_byte]).is_ok())
                {
                    self.refresh_hex_from_sparse(cx);
                }
            }
            Action::SaveRequested => {
                self.save_editor(cx, false);
            }
            Action::SaveAndClose => {
                self.save_editor(cx, true);
            }
            Action::SaveAsRequested => cx.emit(Event::SaveAs { close: false }),
            Action::LocateFile => {
                if self.doc.path.is_some() {
                    if cx.shell.document().is_some_and(|doc| doc.modified) {
                        self.confirm_editor_close(cx, true);
                    } else {
                        cx.emit(Event::LocateEdited);
                    }
                }
            }
            DocumentViewAction::SearchRequested => {
                let is_editor = cx
                    .shell
                    .document()
                    .is_some_and(|d| d.mode == DocumentMode::Editor);
                cx.shell
                    .dialogs_mut()
                    .push(TuiShell::document_search_dialog_with_options(
                        is_editor,
                        &self.search.query,
                        self.search.replace.as_deref().unwrap_or(""),
                        self.search.case_sensitive,
                        self.search.use_regex,
                        None,
                    ));
            }
            DocumentViewAction::ReplaceRequested => {
                cx.shell
                    .dialogs_mut()
                    .push(TuiShell::document_search_dialog_with_options(
                        true,
                        &self.search.query,
                        self.search.replace.as_deref().unwrap_or(""),
                        self.search.case_sensitive,
                        self.search.use_regex,
                        None,
                    ));
            }
            DocumentViewAction::RepeatSearchForward => {
                if self.search.query.is_empty() {
                    cx.shell.report_error("Search", "No previous search");
                } else if let Err(err) = self.execute_document_search(cx, true, false) {
                    cx.shell
                        .report_error("Error", format!("Search error: {err}"));
                }
            }
            DocumentViewAction::RepeatSearchBackward => {
                if self.search.query.is_empty() {
                    cx.shell.report_error("Search", "No previous search");
                } else if let Err(err) = self.execute_document_search(cx, false, false) {
                    cx.shell
                        .report_error("Error", format!("Search error: {err}"));
                }
            }
            DocumentViewAction::GotoRequested => {
                let is_hex = cx
                    .shell
                    .document()
                    .is_some_and(|d| d.mode == DocumentMode::Hex);
                cx.shell
                    .dialogs_mut()
                    .push(TuiShell::document_goto_dialog(is_hex));
            }
            DocumentViewAction::EncodingRequested => self.open_encoding_dialog(cx),
            DocumentViewAction::CycleEncoding => self.cycle_document_encoding(cx),
            DocumentViewAction::ToggleWrap | DocumentViewAction::ToggleWordWrap => {
                if let Some(doc) = cx.shell.document() {
                    cx.shell.set_status(format!(
                        "Word wrap: {}",
                        if doc.word_wrap { "ON" } else { "OFF" }
                    ));
                }
            }
            DocumentViewAction::CursorMoved | DocumentViewAction::JumpToOutline(_) => {
                if let (Some(rope), Some(doc)) = (self.doc.rope.as_ref(), cx.shell.document_mut())
                    && doc.mode == DocumentMode::Editor
                {
                    let text = rope.text();
                    doc.matching_pair =
                        SyntaxHighlighter::find_matching_pair(&text, doc.cursor_byte_offset());
                }
            }
        }
    }

    /// The text view of a large file, which is the Viewer: asking it for the Editor says why.
    fn return_to_large_text(&mut self, cx: &mut Context, moved: Option<u64>) {
        let from_viewer = self
            .doc
            .large
            .as_ref()
            .is_some_and(|large| !large.showing_hex);
        let Some(doc) = cx.shell.document_mut() else {
            return;
        };
        let asked_to_edit = from_viewer && doc.mode == DocumentMode::Editor;
        doc.mode = DocumentMode::Viewer;
        if asked_to_edit {
            self.offer_large_hex(cx);
            return;
        }
        let chosen = self
            .doc
            .path
            .as_deref()
            .and_then(|p| self.chosen_encoding(p));
        let label = cx.shell.document().map(|doc| doc.encoding_label.clone());
        let encoding = chosen.or_else(|| {
            TextEncoding::CHOICES
                .into_iter()
                .find(|choice| Some(choice.label()) == label.as_deref())
        });
        self.show_sparse_text(cx, encoding.unwrap_or_default());
        if let Some(offset) = moved {
            self.show_large_byte(cx, offset);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn execute_document_search(
        &mut self,
        cx: &mut Context,
        forward: bool,
        apply_replace: bool,
    ) -> Result<(), String> {
        if apply_replace
            && cx
                .shell
                .document()
                .is_some_and(|doc| doc.read_only || doc.preview_only)
        {
            return Err("The document is read-only".into());
        }
        let query = self.search.query.clone();
        let replace = apply_replace.then(|| self.search.replace.clone()).flatten();
        let case_sensitive = self.search.case_sensitive;
        let use_regex = self.search.use_regex;

        let doc_mode = cx.shell.document().map(|d| d.mode);
        if doc_mode == Some(DocumentMode::Hex) {
            let cur = cx.shell.document().map_or(0, |d| d.hex_cursor_offset);
            if let Some(sparse) = self.doc.sparse.as_mut() {
                let needle = query.as_bytes();
                let (found, wrapped) = if forward {
                    match sparse
                        .find_bytes(needle, cur.saturating_add(1))
                        .ok()
                        .flatten()
                    {
                        Some(off) => (Some(off), false),
                        None => (sparse.find_bytes(needle, 0).ok().flatten(), true),
                    }
                } else {
                    match sparse.find_bytes_backward(needle, cur).ok().flatten() {
                        Some(off) => (Some(off), false),
                        None => (
                            sparse
                                .find_bytes_backward(needle, sparse.len())
                                .ok()
                                .flatten(),
                            true,
                        ),
                    }
                };
                if let Some(offset) = found {
                    let aligned = (offset / 16) * 16;
                    if let Ok(slice) = sparse.read_slice(aligned, HEX_VIEWPORT_BYTES) {
                        if let Some(doc) = cx.shell.document_mut() {
                            doc.hex_base_offset = aligned;
                            doc.hex_cursor_offset = offset;
                            doc.hex_bytes = slice;
                        }
                    }
                    cx.shell.set_status(if wrapped {
                        format!("Found '{query}' at 0x{offset:08X} (wrapped)")
                    } else {
                        format!("Found '{query}' at 0x{offset:08X}")
                    });
                } else {
                    cx.shell
                        .report_error("Search", format!("Not found: '{query}'"));
                }
            }
            return Ok(());
        }

        let search_query = DocumentSearchQuery {
            pattern: query.clone(),
            replacement: replace,
            case_sensitive,
            use_regex,
        };
        if cx.shell.document().is_some_and(|doc| doc.window.is_some()) {
            return self.search_large(cx, search_query, forward);
        }
        let Some(text) = self.shown_text(cx) else {
            return Ok(());
        };
        let cur_byte = cx
            .shell
            .document()
            .map_or(0, DocumentViewState::cursor_byte_offset)
            .min(text.len());
        let found = search_document_text(&text, cur_byte, &search_query, forward)?;
        let Some(matched) = found else {
            cx.shell
                .report_error("Search", format!("Not found: '{query}'"));
            return Ok(());
        };

        if doc_mode == Some(DocumentMode::Editor) {
            if let Some(rep) = matched.expanded_replacement.as_deref() {
                if let Some(rope) = self.doc.rope.as_mut() {
                    let end = matched.end_byte.min(rope.byte_len());
                    let _ = rope.delete(matched.start_byte, end);
                    rope.insert(matched.start_byte, rep);
                }
                self.sync_doc_from_rope(cx);
            }
        }

        if let Some(doc) = cx.shell.document_mut() {
            let line_idx = doc
                .line_byte_starts
                .partition_point(|&start| start <= matched.start_byte)
                .saturating_sub(1);
            let line_start = doc.line_byte_starts.get(line_idx).copied().unwrap_or(0);
            let rel_byte = matched.start_byte.saturating_sub(line_start);
            let col = doc
                .lines
                .get(line_idx)
                .map_or(0, |l| l[..rel_byte.min(l.len())].chars().count());
            doc.cursor_line = line_idx;
            doc.cursor_col = col;
            // The Viewer selects the match, ready to copy.
            doc.selection_anchor = (doc.mode == DocumentMode::Viewer).then_some(matched.end_byte);
            doc.show_cursor(4);
        }
        cx.shell.set_status(if matched.wrapped {
            format!("Matched '{query}' (wrapped)")
        } else {
            format!("Matched '{query}'")
        });
        Ok(())
    }

    pub(crate) fn execute_document_goto(&mut self, cx: &mut Context, target: &str) {
        let is_hex = cx
            .shell
            .document()
            .is_some_and(|d| d.mode == DocumentMode::Hex);
        if is_hex {
            let parsed = if let Some(hex_str) = target
                .strip_prefix("0x")
                .or_else(|| target.strip_prefix("0X"))
            {
                u64::from_str_radix(hex_str, 16).ok()
            } else {
                target.parse::<u64>().ok()
            };
            if let Some(offset) = parsed {
                if let Some(sparse) = self.doc.sparse.as_mut() {
                    let clamped = offset.min(sparse.len().saturating_sub(1));
                    let aligned = (clamped / 16) * 16;
                    if let Ok(slice) = sparse.read_slice(aligned, HEX_VIEWPORT_BYTES) {
                        if let Some(doc) = cx.shell.document_mut() {
                            doc.hex_base_offset = aligned;
                            doc.hex_cursor_offset = clamped;
                            doc.hex_bytes = slice;
                        }
                    }
                    cx.shell.set_status(format!("Offset 0x{clamped:08X}"));
                }
            }
            return;
        }
        if cx.shell.document().is_some_and(|doc| doc.window.is_some()) {
            if let Ok(number) = target.parse::<u64>() {
                self.goto_large_line(cx, number);
            }
            return;
        }
        if let Ok(one_based) = target.parse::<usize>() {
            if let Some(doc) = cx.shell.document_mut() {
                let max_line = doc.lines.len().saturating_sub(1);
                let idx = one_based.saturating_sub(1).min(max_line);
                doc.cursor_line = idx;
                doc.cursor_col = 0;
                doc.selection_anchor = None;
                doc.show_cursor(4);
            }
        }
    }

    pub(crate) fn record_view_history(&mut self, cx: &mut Context, path: String) {
        let limit = cx.settings.system.history_limit.max(1);
        self.views.retain(|h| h != &path);
        self.views.insert(0, path);
        self.views.truncate(limit);
        cx.persist_history_list(HistoryKind::View, &self.views);
    }

    pub(crate) fn handle_diff_action(&mut self, cx: &mut Context, action: DiffViewAction) {
        match action {
            DiffViewAction::Close => {
                self.diff = DiffBacking::default();
            }
            DiffViewAction::MergeLeftToRight(hunk_idx) => {
                if let Some(engine) = self.diff.engine.as_mut() {
                    if engine.merge_left_to_right(hunk_idx) {
                        self.refresh_diff_view(cx);
                    }
                }
            }
            DiffViewAction::MergeRightToLeft(hunk_idx) => {
                if let Some(engine) = self.diff.engine.as_mut() {
                    if engine.merge_right_to_left(hunk_idx) {
                        self.refresh_diff_view(cx);
                    }
                }
            }
            DiffViewAction::SaveMerged => self.save_merged(cx),
            DiffViewAction::None => {}
        }
    }

    pub(crate) fn save_merged(&mut self, cx: &mut Context) {
        let Some(engine) = self.diff.engine.as_ref() else {
            return;
        };
        if engine.changed_on_disk() {
            self.confirm_disk_change(cx, DiskChangeContext::Compare);
            return;
        }
        let (Some(engine), Some((left_path, right_path))) =
            (self.diff.engine.as_mut(), self.diff.paths.as_ref())
        else {
            return;
        };
        let mut errors = Vec::new();
        if engine.left().is_modified() {
            if let Err(error) = engine.save_left(left_path) {
                errors.push(format!("{}: {error}", left_path.display()));
            }
        }
        if engine.right().is_modified() {
            if let Err(error) = engine.save_right(right_path) {
                errors.push(format!("{}: {error}", right_path.display()));
            }
        }
        self.refresh_diff_view(cx);
        cx.emit(Event::RefreshPanels);
        if !errors.is_empty() {
            cx.shell
                .dialogs_mut()
                .push(TuiShell::save_failed_dialog(&errors.join("\n")));
        }
    }

    pub(super) fn refresh_diff_view(&mut self, cx: &mut Context) {
        let Some(engine) = self.diff.engine.as_ref() else {
            return;
        };
        if let Some(view) = cx.shell.diff_mut() {
            let left_title = view.left_title.clone();
            let right_title = view.right_title.clone();
            let updated = build_diff_view_state(engine, left_title, right_title);
            view.rows = updated.rows;
            view.left_modified = updated.left_modified;
            view.right_modified = updated.right_modified;
            view.hunk_count = updated.hunk_count;
            view.current_hunk = view.current_hunk.min(view.hunk_count.saturating_sub(1));
            view.cursor_row = view.cursor_row.min(view.rows.len().saturating_sub(1));
        }
        self.start_diff_highlight(cx);
    }

    pub(crate) fn accept_document_search(
        &mut self,
        cx: &mut Context,
        kind: DialogKind,
        values: &[(WidgetId, String)],
    ) {
        let allow_replace = kind == DialogKind::FindReplace;
        let query = values
            .iter()
            .find(|(id, _)| *id == WidgetId("query"))
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let replace = values
            .iter()
            .find(|(id, _)| *id == WidgetId("replace"))
            .map(|(_, v)| v.clone())
            .filter(|s| !s.is_empty());
        let case_sensitive = values
            .iter()
            .find(|(id, _)| *id == WidgetId("case_sensitive"))
            .is_some_and(|(_, v)| v == "Checked");
        let use_regex = values
            .iter()
            .find(|(id, _)| *id == WidgetId("use_regex"))
            .is_some_and(|(_, v)| v == "Checked");
        if !query.is_empty() {
            self.search = DocSearchState {
                query: query.clone(),
                replace: replace.clone(),
                case_sensitive,
                use_regex,
            };
            if let Err(err) = self.execute_document_search(cx, true, allow_replace) {
                cx.shell
                    .dialogs_mut()
                    .push(TuiShell::document_search_dialog_with_options(
                        allow_replace,
                        &query,
                        replace.as_deref().unwrap_or(""),
                        case_sensitive,
                        use_regex,
                        Some(&err),
                    ));
            }
        }
    }

    pub(crate) fn accept_select_encoding(
        &mut self,
        cx: &mut Context,
        payload: &DialogPayload,
        values: &[(WidgetId, String)],
    ) {
        let choice = values
            .iter()
            .find(|(id, _)| *id == WidgetId("items"))
            .and_then(|(_, label)| {
                payload
                    .get::<Vec<TextEncoding>>()?
                    .iter()
                    .find(|encoding| encoding.label() == label)
            });
        if let Some(&encoding) = choice {
            self.choose_encoding(cx, encoding);
        }
    }

    pub(crate) fn accept_save_as(
        &mut self,
        cx: &mut Context,
        payload: &DialogPayload,
        values: &[(WidgetId, String)],
        defaults: &SaveDefaults,
    ) {
        let close = payload.get::<SaveAsContext>().is_some_and(|ctx| ctx.close);
        if let Some(dest) = values
            .iter()
            .find(|(id, _)| *id == WidgetId("path"))
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
        {
            self.editor_save_as(cx, dest, false, close, defaults);
        } else {
            self.open_editor_save_as(cx, close, defaults);
        }
    }

    pub(crate) fn accept_editor_tab_size(
        &mut self,
        cx: &mut Context,
        values: &[(WidgetId, String)],
    ) {
        let size = values
            .iter()
            .find(|(id, _)| *id == WidgetId("path"))
            .and_then(|(_, value)| value.trim().parse::<u8>().ok())
            .filter(|value| (1..=16).contains(value));
        if let Some(size) = size {
            if let Some(doc) = cx.shell.document_mut() {
                doc.tab_size = size;
            }
        } else {
            self.open_editor_tab_size(cx);
            if let Some(dialog) = cx.shell.dialogs_mut().top_mut() {
                dialog.footer = Some("Enter a tab width from 1 to 16.".into());
            }
        }
    }

    pub(crate) fn accept_replace_existing_file(
        &mut self,
        cx: &mut Context,
        payload: &DialogPayload,
        defaults: &SaveDefaults,
    ) {
        if let Some(SaveAsContext {
            close,
            target: Some(path),
        }) = payload.get::<SaveAsContext>()
        {
            self.editor_save_as(cx, &path.to_string_lossy(), true, *close, defaults);
        }
    }
}

/// The file names, with as many parent folders as it takes to tell the two apart.
fn distinct_titles(left: &Path, right: &Path) -> (String, String) {
    let title = |path: &Path, depth: usize| {
        let parts: Vec<_> = path.iter().collect();
        let from = parts.len().saturating_sub(depth);
        parts[from..]
            .iter()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned()
    };
    let deepest = left.iter().count().max(right.iter().count());
    (1..=deepest)
        .map(|depth| (title(left, depth), title(right, depth)))
        .find(|(left, right)| left != right)
        .unwrap_or_else(|| (title(left, 1), title(right, 1)))
}

fn build_diff_view_state(
    engine: &DiffEngine,
    left_title: String,
    right_title: String,
) -> DiffViewState {
    let rows = engine
        .rows()
        .iter()
        .map(|row| DiffViewRow {
            tone: match row.kind {
                DiffRowKind::Equal => DiffLineTone::Equal,
                DiffRowKind::Delete => DiffLineTone::Delete,
                DiffRowKind::Insert => DiffLineTone::Insert,
                DiffRowKind::Replace => DiffLineTone::Replace,
            },
            hunk_index: row.hunk_index,
            left_line: row.left_line,
            left_text: row.left_text.clone(),
            right_line: row.right_line,
            right_text: row.right_text.clone(),
            left_changes: row.left_changes.clone(),
            right_changes: row.right_changes.clone(),
        })
        .collect();
    let mut state = DiffViewState::new(left_title, right_title, rows, engine.hunks().len());
    state.left_modified = engine.left().is_modified();
    state.right_modified = engine.right().is_modified();
    state
}

fn apply_analysis(doc: &mut DocumentViewState, analysis: Analysis) {
    if let Some(marks) = analysis.gutter_marks {
        doc.gutter_marks = marks;
    }
    if let Some((spans, outline)) = analysis.syntax {
        doc.syntax_spans = spans;
        doc.outline = outline;
    }
}
