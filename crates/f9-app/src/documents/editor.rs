use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use f9_contracts::{CommandId, InputEvent, KeyCode, Modifiers};
use f9_mod_doc::{GitGutter, RopeDocument, SparseByteBuffer};
use f9_tui::{
    Button, Dialog, DialogKind, DialogPayload, DocumentMode, DocumentViewAction, MenuItem,
    PanelSide, PopupMenu, Rect, TuiShell, WidgetId, WidgetKind,
};

use super::backing::{DiskChangeContext, DocumentBacking, SaveAsContext, SourceUpload};
use super::{AfterSave, Documents, SaveDefaults};
use crate::background::{self, Lane, status};
use crate::context::Context;
use crate::events::Event;
use crate::tasking::TaskOwner;

const CONTROL: Modifiers = Modifiers {
    control: true,
    ..Modifiers::NONE
};
const OPTION: Modifiers = Modifiers {
    option: true,
    ..Modifiers::NONE
};
const SHIFT: Modifiers = Modifiers {
    shift: true,
    ..Modifiers::NONE
};

const EDITOR_MENU: &[(&str, &str, &str, KeyCode, Modifiers)] = &[
    (
        "editor.save",
        "&Save",
        "F2",
        KeyCode::Function(2),
        Modifiers::NONE,
    ),
    (
        "editor.save_as",
        "Save &As",
        "Shift+F2",
        KeyCode::Function(2),
        SHIFT,
    ),
    (
        "editor.save_close",
        "Save and &Close",
        "Shift+F10",
        KeyCode::Function(10),
        SHIFT,
    ),
    (
        "editor.locate",
        "&Locate in Panel",
        "Ctrl+F10",
        KeyCode::Function(10),
        CONTROL,
    ),
    ("editor.cut", "Cu&t", "Ctrl+X", KeyCode::Char('x'), CONTROL),
    (
        "editor.copy",
        "Cop&y Selection",
        "Ctrl+C",
        KeyCode::Char('c'),
        CONTROL,
    ),
    (
        "editor.paste",
        "&Paste",
        "Ctrl+V",
        KeyCode::Char('v'),
        CONTROL,
    ),
    (
        "editor.select_all",
        "S&elect All",
        "Ctrl+A",
        KeyCode::Char('a'),
        CONTROL,
    ),
    (
        "editor.unmark",
        "Un&mark",
        "Ctrl+U",
        KeyCode::Char('u'),
        CONTROL,
    ),
    (
        "editor.delete_line",
        "&Delete Line",
        "Ctrl+Y",
        KeyCode::Char('y'),
        CONTROL,
    ),
    (
        "editor.duplicate_line",
        "D&uplicate Line",
        "Ctrl+D",
        KeyCode::Char('d'),
        CONTROL,
    ),
    (
        "editor.indent",
        "&Indent",
        "Alt+I",
        KeyCode::Char('i'),
        OPTION,
    ),
    (
        "editor.unindent",
        "Uninde&nt",
        "Alt+U",
        KeyCode::Char('u'),
        OPTION,
    ),
    (
        "editor.lock",
        "Toggle Read &Only",
        "Ctrl+L",
        KeyCode::Char('l'),
        CONTROL,
    ),
    (
        "editor.wrap",
        "&Word Wrap",
        "F3",
        KeyCode::Function(3),
        Modifiers::NONE,
    ),
    (
        "editor.line_numbers",
        "Line Num&bers",
        "Ctrl+F3",
        KeyCode::Function(3),
        CONTROL,
    ),
    (
        "editor.whitespace",
        "Show W&hitespace",
        "F5",
        KeyCode::Function(5),
        Modifiers::NONE,
    ),
    (
        "editor.tab_size",
        "Tab Si&ze",
        "Shift+F5",
        KeyCode::Function(5),
        SHIFT,
    ),
    (
        "editor.expand_tabs",
        "Tabs o&r Spaces",
        "Ctrl+F5",
        KeyCode::Function(5),
        CONTROL,
    ),
    (
        "editor.goto",
        "&Go To Line",
        "Alt+F8",
        KeyCode::Function(8),
        OPTION,
    ),
];

#[allow(
    clippy::unused_self,
    reason = "components are called through their instance"
)]
impl Documents {
    pub(crate) fn open_editor_menu(&mut self, cx: &mut Context) {
        let items = EDITOR_MENU
            .iter()
            .map(|&(id, label, shortcut, ..)| {
                MenuItem::action(label, Some(shortcut), CommandId(id))
            })
            .collect();
        cx.shell.set_panel_popup(Some((
            PanelSide::Left,
            PopupMenu::new(Some("Editor".into()), items),
        )));
    }

    pub(crate) fn dispatch_editor_menu_command(
        &mut self,
        cx: &mut Context,
        command: CommandId,
    ) -> bool {
        let Some(&(_, _, _, code, modifiers)) = EDITOR_MENU.iter().find(|row| row.0 == command.0)
        else {
            return false;
        };
        let viewport = cx.shell.buffer().rows();
        if let Some(doc) = cx
            .shell
            .document_mut()
            .filter(|doc| doc.mode == DocumentMode::Editor)
        {
            let rows = viewport
                .saturating_sub(u16::from(doc.show_title_bar) + u16::from(doc.show_key_bar));
            let action = doc.handle_input(&InputEvent::Key { code, modifiers }, usize::from(rows));
            self.handle_document_action(cx, action);
        }
        true
    }

    pub(crate) fn editor_selection(&self, cx: &Context) -> Option<String> {
        let range = cx.shell.document()?.selection_range()?;
        let rope = self.doc.rope.as_ref()?;
        (range.end <= rope.byte_len()).then(|| rope.snapshot().byte_slice(range).to_string())
    }

    pub(crate) fn editor_copy_text(&self, cx: &Context) -> String {
        self.editor_selection(cx).unwrap_or_else(|| {
            cx.shell
                .document()
                .and_then(|doc| doc.lines.get(doc.cursor_line))
                .cloned()
                .unwrap_or_default()
        })
    }

    pub(crate) fn current_editor_source_path(&self) -> Option<String> {
        if let Some(remote) = &self.doc.remote_edit {
            return Some(remote.shown_path.clone());
        }
        if let Some((archive, member, _)) = &self.doc.archive_edit {
            return Some(format!("{}!/{member}", archive.display()));
        }
        self.doc.path.as_ref().map(|path| {
            std::path::absolute(path)
                .unwrap_or_else(|_| path.clone())
                .display()
                .to_string()
        })
    }

    pub(crate) fn replace_editor_selection(&mut self, cx: &mut Context, text: &str) {
        let Some(doc) = cx.shell.document() else {
            return;
        };
        let offset = doc.cursor_byte_offset();
        let range = doc.selection_range().unwrap_or(offset..offset);
        let normalized = text
            .contains('\r')
            .then(|| text.replace("\r\n", "\n").replace('\r', "\n"));
        let text = normalized.as_deref().unwrap_or(text);
        let cursor = range.start + text.len();
        self.replace_editor_range(cx, range, text, cursor, None);
    }

    pub(crate) fn delete_editor_text(&mut self, cx: &mut Context, forward: bool) {
        let (Some(doc), Some(rope)) = (cx.shell.document(), self.doc.rope.as_ref()) else {
            return;
        };
        let offset = doc.cursor_byte_offset();
        let range = doc.selection_range().unwrap_or_else(|| {
            let text = rope.text();
            if forward {
                offset..offset + text[offset..].chars().next().map_or(0, char::len_utf8)
            } else {
                let prev = text[..offset]
                    .char_indices()
                    .next_back()
                    .map_or(offset, |(idx, _)| idx);
                prev..offset
            }
        });
        let cursor = range.start;
        self.replace_editor_range(cx, range, "", cursor, None);
    }

    pub(crate) fn edit_editor_line(&mut self, cx: &mut Context, duplicate: bool) {
        let (Some(doc), Some(rope)) = (cx.shell.document(), self.doc.rope.as_ref()) else {
            return;
        };
        let line = doc.cursor_line;
        let start = doc.line_byte_starts[line];
        let end = doc
            .line_byte_starts
            .get(line + 1)
            .copied()
            .unwrap_or(rope.byte_len());
        let has_newline = line + 1 < doc.lines.len();
        if duplicate {
            let content = &doc.lines[line];
            let (text, prefix) = if has_newline {
                (format!("{content}\n"), 0)
            } else {
                (format!("\n{content}"), 1)
            };
            let col = doc.cursor_byte_offset() - start;
            self.replace_editor_range(cx, end..end, &text, end + prefix + col, None);
        } else {
            let from = if has_newline || start == 0 {
                start
            } else {
                start - 1
            };
            self.replace_editor_range(cx, from..end, "", from, None);
        }
    }

    pub(crate) fn indent_editor_lines(&mut self, cx: &mut Context, increase: bool) {
        let Some(doc) = cx.shell.document() else {
            return;
        };
        let cursor = doc.cursor_byte_offset();
        let selection = doc.selection_range();
        let first = selection.as_ref().map_or(doc.cursor_line, |s| {
            doc.line_byte_starts.partition_point(|&b| b <= s.start) - 1
        });
        let last = selection.as_ref().map_or(doc.cursor_line, |s| {
            doc.line_byte_starts.partition_point(|&b| b < s.end) - 1
        });
        let start = doc.line_byte_starts[first];
        let end = doc
            .line_byte_starts
            .get(last + 1)
            .copied()
            .unwrap_or(doc.total_bytes as usize);
        let tab = usize::from(doc.tab_size.max(1));
        let indent = if doc.expand_tabs {
            " ".repeat(tab)
        } else {
            "\t".to_owned()
        };
        let mut replacement = String::new();
        let mut new_cursor = cursor;
        for line_num in first..=last {
            let line = &doc.lines[line_num];
            let remove = if increase {
                0
            } else if line.starts_with('\t') {
                1
            } else {
                line.bytes().take(tab).take_while(|&b| b == b' ').count()
            };
            if increase {
                replacement.push_str(&indent);
                new_cursor = cursor + indent.len();
            } else if selection.is_none() {
                new_cursor = start + (cursor - start).saturating_sub(remove);
            }
            replacement.push_str(&line[remove..]);
            if line_num + 1 < doc.lines.len() {
                replacement.push('\n');
            }
        }
        let anchor = selection.map(|s| {
            if cursor == s.start {
                new_cursor = start;
                start + replacement.len()
            } else {
                new_cursor = start + replacement.len();
                start
            }
        });
        self.replace_editor_range(cx, start..end, &replacement, new_cursor, anchor);
    }

    fn replace_editor_range(
        &mut self,
        cx: &mut Context,
        range: Range<usize>,
        text: &str,
        cursor: usize,
        anchor: Option<usize>,
    ) {
        if range.is_empty() && text.is_empty() {
            return;
        }
        let Some(rope) = self.doc.rope.as_mut() else {
            return;
        };
        rope.replace(range.start, range.end, text);
        self.sync_doc_from_rope(cx);
        if let Some(doc) = cx.shell.document_mut() {
            doc.move_cursor_to_byte(cursor);
            doc.selection_anchor = anchor;
        }
        self.handle_document_action(cx, DocumentViewAction::CursorMoved);
    }

    pub(crate) fn open_editor_tab_size(&mut self, cx: &mut Context) {
        if let Some(doc) = cx.shell.document() {
            let mut dialog = TuiShell::save_as_dialog(&doc.tab_size.to_string())
                .with_kind(DialogKind::EditorTabSize);
            dialog.title = "Editor Tab Size".into();
            if let Some(label) = dialog.widget_mut(WidgetId("lbl_save")) {
                label.kind = WidgetKind::Label("Tab width in columns (1–16):".into());
            }
            if let Some(field) = dialog.focused_text_input_mut() {
                field.select_all();
            }
            cx.shell.dialogs_mut().push(dialog);
        }
    }

    pub(crate) fn open_editor_save_as(
        &mut self,
        cx: &mut Context,
        close: bool,
        defaults: &SaveDefaults,
    ) {
        let suggested = if self.doc.remote_edit.is_some() || self.doc.archive_edit.is_some() {
            let name = cx
                .shell
                .document()
                .map_or("untitled.txt", |doc| doc.title.as_str());
            defaults.folder.join(name)
        } else {
            let name = if defaults.transcript {
                "terminal-scrollback.txt"
            } else {
                "untitled.txt"
            };
            self.doc
                .path
                .clone()
                .unwrap_or_else(|| defaults.folder.join(name))
        };
        cx.shell.dialogs_mut().push(
            TuiShell::save_as_dialog(&suggested.to_string_lossy()).with_payload(
                DialogPayload::new(SaveAsContext {
                    close,
                    target: None,
                }),
            ),
        );
    }

    /// Saves the editor buffer to `target`; `close` leaves the editor after a successful save.
    pub(crate) fn editor_save_as(
        &mut self,
        cx: &mut Context,
        target: &str,
        overwrite: bool,
        close: bool,
        defaults: &SaveDefaults,
    ) {
        let target = PathBuf::from(target);
        let target = if target.is_absolute() {
            target
        } else {
            defaults.folder.join(target)
        };
        if self.doc.path.as_ref() == Some(&target) {
            self.save_editor(cx, close);
            return;
        }
        let Some(rope) = self.doc.rope.as_mut() else {
            return;
        };
        let result = if overwrite {
            rope.save_atomic(&target)
        } else {
            rope.save_new_atomic(&target)
        };
        match result {
            Ok(()) => {
                self.doc.path = Some(target.clone());
                self.doc.sparse = None;
                self.doc.remote_edit = None;
                self.doc.archive_edit = None;
                self.doc.staging = None;
                self.doc.git_gutter = Some(Arc::new(GitGutter::for_file(&target)));
                if let Some(doc) = cx.shell.document_mut() {
                    doc.title = target
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                }
                self.sync_doc_from_rope(cx);
                cx.emit(Event::RefreshPanels);
                if close {
                    self.close_editor_document(cx);
                }
            }
            Err(error)
                if !overwrite
                    && error.kind() == io::ErrorKind::AlreadyExists
                    && std::fs::symlink_metadata(&target).is_ok() =>
            {
                self.confirm_editor_overwrite(cx, target, close);
            }
            Err(error) => {
                self.open_editor_save_as(cx, close, defaults);
                if let Some(field) = cx
                    .shell
                    .dialogs_mut()
                    .top_mut()
                    .and_then(Dialog::focused_text_input_mut)
                {
                    *field = f9_tui::TextInput::new(target.to_string_lossy());
                }
                cx.shell
                    .dialogs_mut()
                    .push(TuiShell::save_failed_dialog(&error.to_string()));
            }
        }
    }

    fn confirm_editor_overwrite(&mut self, cx: &mut Context, target: PathBuf, close: bool) {
        let mut dialog =
            Dialog::new("Replace Existing File", 64, 8).with_kind(DialogKind::ReplaceExistingFile);
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        dialog.add_widget(
            WidgetId("prompt"),
            Rect::new(1, 1, 60, 1),
            WidgetKind::Label(format!("Replace {name}?")),
        );
        dialog.add_widget(
            WidgetId("cancel"),
            Rect::new(14, 4, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button().default_button()),
        );
        dialog.add_widget(
            WidgetId("replace"),
            Rect::new(34, 4, 14, 1),
            WidgetKind::Button(Button::new("&Replace")),
        );
        let context = SaveAsContext {
            close,
            target: Some(target),
        };
        cx.shell
            .dialogs_mut()
            .push(dialog.with_payload(DialogPayload::new(context)));
    }

    pub(crate) fn save_editor(&mut self, cx: &mut Context, close: bool) {
        self.save_editor_then(cx, close, AfterSave::Nothing);
    }

    /// Saves the editor's file; `close` leaves the editor afterwards.
    pub(crate) fn save_editor_then(&mut self, cx: &mut Context, close: bool, then: AfterSave) {
        let Some(path) = self.doc.path.clone() else {
            if self.doc.rope.is_some() {
                cx.emit(Event::SaveAs { close });
            }
            Self::report_saved(cx, then, false);
            return;
        };
        let changed = self.doc.rope.as_ref().map_or_else(
            || {
                self.doc
                    .sparse
                    .as_ref()
                    .is_some_and(SparseByteBuffer::changed_on_disk)
            },
            RopeDocument::changed_on_disk,
        );
        if changed {
            self.confirm_disk_change(cx, DiskChangeContext::Editor { close });
            Self::report_saved(cx, then, false);
            return;
        }
        match self.write_editor_document(&path) {
            Err(error) => {
                if let Some(doc) = cx.shell.document_mut() {
                    doc.modified = true;
                }
                cx.shell
                    .dialogs_mut()
                    .push(TuiShell::save_failed_dialog(&error));
                Self::report_saved(cx, then, false);
            }
            Ok(None) => {
                if let Some(doc) = cx.shell.document_mut() {
                    doc.modified = false;
                }
                self.finish_editor_save(cx, close);
                Self::report_saved(cx, then, true);
            }
            Ok(Some(upload)) => {
                if let Some(doc) = cx.shell.document_mut() {
                    doc.modified = true;
                }
                let lock = Arc::clone(&self.save_lock);
                let staging = Arc::clone(&upload.staging);
                self.run_task(
                    cx,
                    Lane::Change(f9_core::next_task_id()),
                    status("Saving", background::file_name(&path)),
                    move |_| {
                        let _turn = lock.lock();
                        upload.run()
                    },
                    move |documents, cx, result| {
                        let saved = matches!(result, Some(Ok(())));
                        let shown = documents.settle_shown(cx, &staging, saved);
                        if !shown {
                            cx.emit(Event::UploadEnded { staging, saved });
                        }
                        if let Some(Err(error)) = result {
                            cx.shell
                                .dialogs_mut()
                                .push(TuiShell::save_failed_dialog(&error));
                        }
                        if saved {
                            // Text typed during the upload keeps the editor open.
                            let close = close
                                && shown
                                && cx.shell.document().is_some_and(|doc| !doc.modified);
                            documents.finish_editor_save(cx, close);
                        }
                        Self::report_saved(cx, then, saved);
                        cx.redraw();
                    },
                );
            }
        }
    }

    fn report_saved(cx: &mut Context, then: AfterSave, saved: bool) {
        if then != AfterSave::Nothing {
            cx.emit(Event::Saved { then, saved });
        }
    }

    fn finish_editor_save(&mut self, cx: &mut Context, close: bool) {
        cx.emit(Event::RefreshPanels);
        if close {
            self.close_editor_document(cx);
        }
    }

    pub(super) fn confirm_disk_change(&mut self, cx: &mut Context, context: DiskChangeContext) {
        let mut dialog =
            Dialog::new("File Changed on Disk", 64, 8).with_kind(DialogKind::FileChangedOnDisk);
        let prompt = match context {
            DiskChangeContext::Editor { .. } => {
                "Another program changed the file since it was opened."
            }
            DiskChangeContext::Compare => {
                "Another program changed a compared file since it was opened."
            }
        };
        dialog.add_widget(
            WidgetId("prompt"),
            Rect::new(1, 1, 60, 1),
            WidgetKind::Label(prompt.into()),
        );
        dialog.add_widget(
            WidgetId("cancel"),
            Rect::new(41, 4, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button().default_button()),
        );
        dialog.add_widget(
            WidgetId("overwrite"),
            Rect::new(6, 4, 15, 1),
            WidgetKind::Button(Button::new("&Overwrite")),
        );
        dialog.add_widget(
            WidgetId("reload"),
            Rect::new(25, 4, 12, 1),
            WidgetKind::Button(Button::new("&Reload")),
        );
        cx.shell
            .dialogs_mut()
            .push(dialog.with_payload(DialogPayload::new(context)));
    }

    pub(crate) fn accept_disk_change(
        &mut self,
        cx: &mut Context,
        payload: &DialogPayload,
        accepted_id: WidgetId,
    ) {
        let Some(context) = payload.get::<DiskChangeContext>().copied() else {
            return;
        };
        match (accepted_id.0, context) {
            ("overwrite", DiskChangeContext::Editor { close }) => {
                if let Some(rope) = self.doc.rope.as_mut() {
                    rope.accept_disk_state();
                } else if let Some(sparse) = self.doc.sparse.as_mut() {
                    sparse.accept_disk_state();
                }
                self.save_editor(cx, close);
            }
            ("overwrite", DiskChangeContext::Compare) => {
                if let Some(engine) = self.diff.engine.as_mut() {
                    engine.accept_disk_state();
                }
                self.save_merged(cx);
            }
            ("reload", DiskChangeContext::Editor { .. }) => self.reload_editor_document(cx),
            ("reload", DiskChangeContext::Compare) => {
                if let Some((left, right)) = self.diff.paths.clone() {
                    if !self.open_diff(cx, &left, &right) {
                        cx.shell
                            .report_error("Error", "The compared files can no longer be read");
                    }
                }
            }
            _ => {}
        }
    }

    fn reload_editor_document(&mut self, cx: &mut Context) {
        let Some(path) = self.doc.path.clone() else {
            return;
        };
        // A large file has no text editor to go back to from its hex view.
        let large = self.doc.rope.is_none() && self.doc.sparse.is_some();
        let Some((mode, origin, line)) = cx.shell.document().map(|doc| {
            let mode = if doc.mode == DocumentMode::Hex && !large {
                doc.hex_origin
            } else {
                doc.mode
            };
            let before = doc
                .window
                .as_ref()
                .and_then(|window| window.first_line)
                .and_then(|first| usize::try_from(first).ok())
                .unwrap_or(0);
            (mode, doc.hex_origin, before + doc.cursor_line + 1)
        }) else {
            return;
        };
        let (source, temporary) = (self.doc.source, self.doc.temporary);
        if !path.is_file() || !self.open_document(cx, &path, mode, Some(line)) {
            cx.shell
                .report_error("Error", "The file can no longer be read");
            return;
        }
        self.doc.source = source;
        self.doc.temporary = temporary;
        if large && let Some(doc) = cx.shell.document_mut() {
            doc.hex_origin = origin;
        }
    }

    /// Writes the document's local file. For a copy of a remote or archive file it returns what
    /// still has to be written back, and the text stays unsaved until that is settled.
    pub(crate) fn write_editor_document(
        &mut self,
        path: &Path,
    ) -> Result<Option<SourceUpload>, String> {
        if let Some(rope) = self.doc.rope.as_mut() {
            if rope.path().is_none() {
                rope.save_new_atomic(path)
            } else {
                rope.save_atomic(path)
            }
            .map_err(|error| error.to_string())?;
            let upload = self.doc.source_upload();
            if upload.is_some()
                && let Some(rope) = self.doc.rope.as_mut()
            {
                rope.hold_unsaved();
            }
            Ok(upload)
        } else if let Some(sparse) = self.doc.sparse.as_mut() {
            sparse
                .save_patches_in_place()
                .map(|_| None)
                .map_err(|error| error.to_string())
        } else {
            Err("No writable document is open".into())
        }
    }

    pub(crate) fn confirm_editor_close(&mut self, cx: &mut Context, locate: bool) {
        let title = if locate {
            "Locate Edited File"
        } else {
            "Unsaved Editor Changes"
        };
        let kind = if locate {
            DialogKind::LocateEditedFile
        } else {
            DialogKind::UnsavedEditorChanges
        };
        let mut dialog = Dialog::new(title, 64, 8).with_kind(kind);
        dialog.add_widget(
            WidgetId("prompt"),
            Rect::new(1, 1, 60, 1),
            WidgetKind::Label("Save changes before leaving the editor?".into()),
        );
        dialog.add_widget(
            WidgetId("save"),
            Rect::new(8, 4, 12, 1),
            WidgetKind::Button(Button::new("&Save").default_button()),
        );
        dialog.add_widget(
            WidgetId("discard"),
            Rect::new(23, 4, 14, 1),
            WidgetKind::Button(Button::new("&Discard")),
        );
        dialog.add_widget(
            WidgetId("cancel"),
            Rect::new(42, 4, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        cx.shell.dialogs_mut().push(dialog);
    }

    pub(crate) fn close_editor_document(&mut self, cx: &mut Context) {
        cx.shell.set_document(None);
        self.doc = DocumentBacking::default();
        cx.emit(Event::DocumentClosed);
    }
}
