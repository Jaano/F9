//! Choosing the encoding of the open document.

use std::path::Path;

use f9_mod_doc::{RopeDocument, TextEncoding};
use f9_tui::{
    Button, Dialog, DialogKind, DialogPayload, DocumentMode, Rect, TuiShell, WidgetId, WidgetKind,
};

use super::Documents;
use crate::context::Context;

#[allow(
    clippy::unused_self,
    reason = "components are called through their instance"
)]
impl Documents {
    fn document_encoding(&self, cx: &Context) -> TextEncoding {
        if let Some(rope) = self.doc.rope.as_ref() {
            return rope.encoding();
        }
        let label = cx.shell.document().map(|doc| doc.encoding_label.as_str());
        TextEncoding::CHOICES
            .into_iter()
            .find(|encoding| Some(encoding.label()) == label)
            .unwrap_or_default()
    }

    pub(crate) fn open_encoding_dialog(&mut self, cx: &mut Context) {
        let current = self.document_encoding(cx);
        let mut choices = TextEncoding::CHOICES.to_vec();
        if !choices.contains(&current) {
            choices.push(current);
        }
        let selected = choices.iter().position(|choice| *choice == current);
        let labels = choices.iter().map(|choice| choice.label().to_owned());
        cx.shell.dialogs_mut().push(
            TuiShell::document_encoding_dialog(labels.collect(), selected.unwrap_or(0))
                .with_payload(DialogPayload::new(choices)),
        );
    }

    /// Steps through UTF-8 and the system ANSI and OEM codepages.
    pub(crate) fn cycle_document_encoding(&mut self, cx: &mut Context) {
        let (ansi, oem) = TextEncoding::system_codepages();
        let next = match self.document_encoding(cx) {
            TextEncoding::Utf8 | TextEncoding::Utf8Bom => ansi,
            current if current == ansi && ansi != oem => oem,
            _ => TextEncoding::Utf8,
        };
        self.choose_encoding(cx, next);
    }

    /// Reads the file again as `encoding`. Unsaved text is kept; only the encoding used to
    /// save it changes, after confirmation.
    pub(crate) fn choose_encoding(&mut self, cx: &mut Context, encoding: TextEncoding) {
        if self
            .doc
            .rope
            .as_ref()
            .is_some_and(RopeDocument::is_modified)
        {
            self.confirm_save_encoding(cx, encoding);
            return;
        }
        if let Some(path) = self.doc.path.clone() {
            self.encoding_choices.insert(path, encoding);
        }
        if self.doc.rope.is_some() {
            self.reread_rope(cx, encoding);
        } else {
            self.show_sparse_text(cx, encoding);
        }
        cx.shell
            .set_status(format!("Document encoding: {}", encoding.label()));
    }

    fn reread_rope(&mut self, cx: &mut Context, encoding: TextEncoding) {
        let path = self.doc.path.as_deref();
        let raw = path.and_then(|path| std::fs::read(path).ok());
        let Some(rope) = self.doc.rope.as_mut() else {
            return;
        };
        let raw = raw.unwrap_or_else(|| rope.encode_bytes());
        let exact = rope.reinterpret(&raw, encoding);
        if let Some(doc) = cx.shell.document_mut() {
            doc.preview_only = !exact;
        }
        self.sync_doc_from_rope(cx);
        if !exact {
            cx.shell.report_error(
                "Encoding",
                format!(
                    "Some bytes are not valid {}. The document is read-only.",
                    encoding.label()
                ),
            );
        }
    }

    /// Reads the text of a large file in `encoding`.
    pub(crate) fn show_sparse_text(&mut self, cx: &mut Context, encoding: TextEncoding) {
        let Some(mut doc) = cx.shell.take_document() else {
            return;
        };
        encoding.label().clone_into(&mut doc.encoding_label);
        if doc.mode != DocumentMode::Hex
            && let Err(error) = self.show_large_text(&mut doc, encoding)
        {
            cx.shell.report_error("Viewer", error.to_string());
        }
        cx.shell.set_document(Some(doc));
    }

    /// The encoding chosen earlier for `path`.
    pub(crate) fn chosen_encoding(&self, path: &Path) -> Option<TextEncoding> {
        self.encoding_choices.get(path).copied()
    }

    fn confirm_save_encoding(&mut self, cx: &mut Context, encoding: TextEncoding) {
        let mut dialog =
            Dialog::new("Unsaved Changes", 64, 8).with_kind(DialogKind::ConfirmSaveEncoding);
        dialog.add_widget(
            WidgetId("prompt"),
            Rect::new(1, 1, 60, 1),
            WidgetKind::Label(format!("Save this text as {}?", encoding.label())),
        );
        dialog.add_widget(
            WidgetId("note"),
            Rect::new(1, 2, 60, 1),
            WidgetKind::Label("The text stays as it is; the file is not read again.".to_owned()),
        );
        dialog.add_widget(
            WidgetId("ok"),
            Rect::new(14, 4, 12, 1),
            WidgetKind::Button(Button::new("&Change").default_button()),
        );
        dialog.add_widget(
            WidgetId("cancel"),
            Rect::new(34, 4, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        cx.shell
            .dialogs_mut()
            .push(dialog.with_payload(DialogPayload::new(encoding)));
    }

    pub(crate) fn accept_save_encoding(&mut self, cx: &mut Context, payload: &DialogPayload) {
        let Some(&encoding) = payload.get::<TextEncoding>() else {
            return;
        };
        if let Some(rope) = self.doc.rope.as_mut() {
            rope.set_encoding(encoding);
        }
        self.sync_doc_from_rope(cx);
        cx.shell
            .set_status(format!("Document encoding: {}", encoding.label()));
    }
}
