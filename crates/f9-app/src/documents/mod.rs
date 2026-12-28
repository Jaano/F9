//! The open document and comparison: viewing, editing, saving and their history.

mod backing;
mod editor;
mod encoding;
mod highlight;
mod large;
mod open;
mod viewer;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use f9_contracts::{PanelError, PanelResult, TransferObserver};
use f9_core::LineFilter;
use f9_mod_doc::TextEncoding;
use f9_mod_netfs::NetFsBackend;
use f9_tui::{DocumentMode, PanelSide};

use backing::{DiffBacking, DocSearchState, DocumentBacking, RemoteEdit};
pub(crate) use backing::{SourceUpload, Workspace};
pub(crate) use open::apply_document_settings;

use crate::background::{Lane, StopWhenCancelled, status};
use crate::context::Context;
use crate::events::{Event, Purpose};
use crate::staging::Staging;
use crate::tasking::{TaskOwner, Tasks};

/// What follows once an editor's file is saved, or could not be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterSave {
    Nothing,
    /// Show the file in its panel.
    Locate,
    /// Save the other edits and go on quitting.
    Quit,
}

/// What the Editor offers as a name for text that has none.
#[derive(Debug, Clone)]
pub(crate) struct SaveDefaults {
    /// The folder of the active panel.
    pub folder: PathBuf,
    /// The text is the terminal's scrollback.
    pub transcript: bool,
}

/// Where the edited file came from.
#[derive(Debug)]
pub(crate) enum EditOrigin {
    Remote { side: PanelSide, name: String },
    Archive { name: String },
    Local(PathBuf),
}

/// Where the edits of a local copy go back to.
pub(crate) enum CopyOf {
    Remote {
        backend: Arc<dyn NetFsBackend>,
        path: String,
        side: PanelSide,
        name: String,
        shown_path: String,
    },
    Archive {
        archive: PathBuf,
        member: String,
    },
    Nothing,
}

impl std::fmt::Debug for CopyOf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Remote { path, .. } => f.debug_tuple("Remote").field(path).finish(),
            Self::Archive { archive, member } => f
                .debug_tuple("Archive")
                .field(archive)
                .field(member)
                .finish(),
            Self::Nothing => f.write_str("Nothing"),
        }
    }
}

/// A file fetched into a temporary folder, to be opened.
#[derive(Debug)]
#[allow(
    clippy::struct_field_names,
    reason = "`of` alone would not say what the field holds"
)]
pub(crate) struct Copy {
    pub staging: Staging,
    /// Of the file inside the temporary folder.
    pub file: String,
    pub mode: DocumentMode,
    pub line: Option<usize>,
    pub copy_of: CopyOf,
    /// No panel can show the copy.
    pub temporary: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Documents {
    doc: DocumentBacking,
    /// The grep filter's fields, kept for the session.
    grep: LineFilter,
    diff: DiffBacking,
    search: DocSearchState,
    encoding_choices: HashMap<PathBuf, TextEncoding>,
    /// Held while an edited file is written back, so that saves do not overlap.
    save_lock: Arc<Mutex<()>>,
    /// Viewed and edited files, newest first.
    views: Vec<String>,
    tasks: Tasks<Self>,
}

impl TaskOwner for Documents {
    fn tasks(&mut self) -> &mut Tasks<Self> {
        &mut self.tasks
    }
}

impl Documents {
    /// Sets the whole workspace aside, leaving no document or comparison open.
    pub(crate) fn take_workspace(&mut self, cx: &mut Context) -> Workspace {
        Workspace {
            document: cx.shell.take_document(),
            doc: std::mem::take(&mut self.doc),
            diff_view: cx.shell.take_diff(),
            diff: std::mem::take(&mut self.diff),
        }
    }

    pub(crate) fn restore(&mut self, cx: &mut Context, workspace: Workspace) {
        cx.shell.set_document(workspace.document);
        self.doc = workspace.doc;
        cx.shell.set_diff(workspace.diff_view);
        self.diff = workspace.diff;
    }

    /// Closes the document without bringing back what it covered.
    pub(crate) fn discard_document(&mut self, cx: &mut Context) {
        cx.shell.set_document(None);
        self.doc = DocumentBacking::default();
    }

    pub(crate) fn close_compare(&mut self, cx: &mut Context) {
        cx.shell.set_diff(None);
        self.diff = DiffBacking::default();
    }

    /// Modified documents and merged compared files that are on screen.
    pub(crate) fn has_unsaved(&self, cx: &Context) -> bool {
        cx.shell.document().is_some_and(|doc| doc.modified) || self.diff.is_modified()
    }

    pub(crate) fn compare_modified(&self) -> bool {
        self.diff.is_modified()
    }

    /// The panel whose file list the Viewer walks.
    pub(crate) const fn source(&self) -> Option<PanelSide> {
        self.doc.source
    }

    pub(crate) const fn set_source(&mut self, side: PanelSide) {
        self.doc.source = Some(side);
    }

    /// The shown file, unless it is a temporary copy that no panel can show.
    pub(crate) fn viewed_path(&self) -> Option<&Path> {
        self.doc.path.as_deref().filter(|_| !self.doc.temporary)
    }

    pub(crate) fn edit_origin(&self) -> Option<EditOrigin> {
        if let Some(remote) = &self.doc.remote_edit {
            return Some(EditOrigin::Remote {
                side: remote.side,
                name: remote.name.clone(),
            });
        }
        if let Some((_, member, _)) = &self.doc.archive_edit {
            let name = member.rsplit('/').next().unwrap_or(member).to_owned();
            return Some(EditOrigin::Archive { name });
        }
        self.doc.path.clone().map(EditOrigin::Local)
    }

    /// Opens a fetched copy. Saving it in the Editor writes it back to what it copies.
    pub(crate) fn open_copy(&mut self, cx: &mut Context, copy: Copy) -> bool {
        let staged = copy.staging.0.join(&copy.file);
        if !self.open_document(cx, &staged, copy.mode, copy.line) {
            return false;
        }
        if copy.mode == DocumentMode::Editor {
            match copy.copy_of {
                CopyOf::Remote {
                    backend,
                    path,
                    side,
                    name,
                    shown_path,
                } => {
                    self.doc.remote_edit = Some(RemoteEdit {
                        backend,
                        path,
                        staged,
                        side,
                        name,
                        shown_path,
                    });
                }
                CopyOf::Archive { archive, member } => {
                    self.doc.archive_edit = Some((archive, member, staged));
                }
                CopyOf::Nothing => {}
            }
        }
        self.doc.temporary = copy.temporary;
        self.doc.staging = Some(Arc::new(copy.staging));
        true
    }

    /// Fetches a file into a temporary folder and tells the runtime when it is there, or when it
    /// could not be.
    pub(crate) fn fetch(
        &mut self,
        cx: &mut Context,
        message: String,
        fetch: impl FnOnce(&Path, &dyn TransferObserver) -> PanelResult<()> + Send + 'static,
        purpose: Box<Purpose>,
    ) {
        self.run_task(
            cx,
            Lane::Document,
            status("Downloading", message),
            move |context| {
                let staging = Staging::new().map_err(|error| PanelError::Io(error.to_string()))?;
                fetch(&staging.0, &StopWhenCancelled(context.cancel.clone()))?;
                Ok::<_, PanelError>(staging)
            },
            move |_, cx, fetched| {
                let staging = match fetched {
                    Some(Ok(staging)) => Some(staging),
                    Some(Err(error)) => {
                        cx.shell
                            .report_error("Error", format!("Cannot read the file: {error}"));
                        None
                    }
                    None => None,
                };
                cx.emit(Event::Fetched { staging, purpose });
            },
        );
    }

    pub(crate) fn view_history(&self) -> &[String] {
        &self.views
    }

    pub(crate) fn set_view_history(&mut self, views: Vec<String>) {
        self.views = views;
    }

    /// Writes a hidden workspace's document. Returns what has to be written back to its
    /// source, or why the user has to open it first.
    pub(crate) fn save_hidden(
        &mut self,
        workspace: &mut Workspace,
    ) -> Result<Option<SourceUpload>, String> {
        const OPEN_IT: &str = "Open the hidden document and save it there";
        if workspace.diff.is_modified() {
            return Err(OPEN_IT.into());
        }
        let Some(path) = workspace.doc.path.clone() else {
            return Err(OPEN_IT.into());
        };
        let changed = workspace.doc.rope.as_ref().map_or_else(
            || {
                workspace
                    .doc
                    .sparse
                    .as_ref()
                    .is_some_and(f9_mod_doc::SparseByteBuffer::changed_on_disk)
            },
            f9_mod_doc::RopeDocument::changed_on_disk,
        );
        if changed {
            return Err(OPEN_IT.into());
        }
        std::mem::swap(&mut self.doc, &mut workspace.doc);
        let result = self.write_editor_document(&path);
        std::mem::swap(&mut self.doc, &mut workspace.doc);
        if matches!(result, Ok(None))
            && let Some(document) = workspace.document.as_mut()
        {
            document.modified = false;
        }
        result
    }

    /// Writes the copies of hidden documents back to their sources.
    pub(crate) fn upload_hidden(
        &mut self,
        cx: &mut Context,
        uploads: Vec<SourceUpload>,
        error: Option<String>,
    ) {
        let lock = Arc::clone(&self.save_lock);
        let staged: Vec<_> = uploads
            .iter()
            .map(|upload| Arc::clone(&upload.staging))
            .collect();
        self.run_task(
            cx,
            Lane::Change(f9_core::next_task_id()),
            status("Saving", "Writing edited files back"),
            move |_| {
                let _turn = lock.lock();
                uploads.iter().map(SourceUpload::run).collect::<Vec<_>>()
            },
            move |_, cx, results| {
                let error = match &results {
                    Some(_) => error,
                    None => error.or_else(|| Some("Saving was cancelled".to_owned())),
                };
                let results = results.unwrap_or_else(|| {
                    staged
                        .iter()
                        .map(|_| Err("Saving was cancelled".to_owned()))
                        .collect()
                });
                cx.emit(Event::HiddenSaved {
                    results: staged.into_iter().zip(results).collect(),
                    error,
                });
            },
        );
    }

    /// Records whether the copy in `staging` reached its source, if the shown document holds
    /// it.
    pub(crate) fn settle_shown(
        &mut self,
        cx: &mut Context,
        staging: &Arc<Staging>,
        saved: bool,
    ) -> bool {
        let Some(modified) = self.doc.settle_upload(staging, saved) else {
            return false;
        };
        if let Some(doc) = cx.shell.document_mut() {
            doc.modified = modified;
        }
        true
    }
}

#[cfg(test)]
impl Documents {
    pub(crate) const fn rope(&self) -> Option<&f9_mod_doc::RopeDocument> {
        self.doc.rope.as_ref()
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.doc.path.as_deref()
    }
}
