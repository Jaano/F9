//! What stands behind the document and diff views.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use f9_mod_doc::{DiffEngine, GitGutter, LiveSyntax, RopeDocument, SparseByteBuffer};
use f9_mod_netfs::NetFsBackend;
use f9_tui::{DiffViewState, DocumentViewState, PanelSide, ViewPosition};

use super::highlight::DiffHighlightJob;
use super::large::LargeText;
use crate::staging::Staging;

/// The remote file a document saves to, whatever the panels show by then.
pub(crate) struct RemoteEdit {
    pub(crate) backend: Arc<dyn NetFsBackend>,
    pub(crate) path: String,
    pub(crate) staged: PathBuf,
    /// The panel and entry the file was opened from.
    pub(crate) side: PanelSide,
    pub(crate) name: String,
    pub(crate) shown_path: String,
}

impl std::fmt::Debug for RemoteEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteEdit")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Data behind the document view that the shell renders.
#[derive(Debug, Default)]
pub(crate) struct DocumentBacking {
    pub(crate) path: Option<PathBuf>,
    pub(crate) rope: Option<RopeDocument>,
    pub(crate) sparse: Option<SparseByteBuffer>,
    /// The text of `sparse`, for a file too large to hold.
    pub(crate) large: Option<Box<LargeText>>,
    pub(crate) git_gutter: Option<Arc<GitGutter>>,
    /// Colors, outline and git marks of the shown text.
    pub(crate) live: Option<LiveSyntax>,
    /// The text the view shows, which the next edit is compared with.
    pub(crate) shown: Arc<str>,
    /// Remote file edited through a local copy.
    pub(crate) remote_edit: Option<RemoteEdit>,
    /// The temporary folder of the shown copy, removed with the document.
    pub(crate) staging: Option<Arc<Staging>>,
    /// Archive member edited through a local copy: archive, member path, local copy.
    pub(crate) archive_edit: Option<(PathBuf, String, PathBuf)>,
    /// The panel whose file list `Gray +`/`-` walks.
    pub(crate) source: Option<PanelSide>,
    /// The file is a temporary copy, which no panel can show.
    pub(crate) temporary: bool,
    /// Where the view was before a grep filter replaced its text.
    pub(crate) unfiltered: Option<ViewPosition>,
}

/// The local copy of an edited remote or archive file, to be written back to where it came from.
pub(crate) struct SourceUpload {
    /// Keeps the copy alive until it is written.
    pub(crate) staging: Arc<Staging>,
    source: UploadSource,
}

enum UploadSource {
    Remote {
        backend: Arc<dyn NetFsBackend>,
        staged: PathBuf,
        path: String,
    },
    Archive {
        archive: PathBuf,
        member: String,
        staged: PathBuf,
    },
}

impl SourceUpload {
    /// Call on a task thread.
    pub(crate) fn run(&self) -> Result<(), String> {
        match &self.source {
            UploadSource::Remote {
                backend,
                staged,
                path,
            } => backend
                .upload_file(staged, path, None)
                .map_err(|err| err.to_string()),
            UploadSource::Archive {
                archive,
                member,
                staged,
            } => {
                let format = f9_mod_arc::ArchiveFormat::detect_from_path(archive)
                    .ok_or("Unknown archive format")?;
                let parent = staged.parent().ok_or("Missing staged file directory")?;
                let name = staged
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or("Missing archive member name")?;
                let prefix = member.rsplit_once('/').map_or("", |(p, _)| p);
                f9_mod_arc::codec_for_format(format)
                    .add_or_replace(archive, prefix, parent, &[name.to_owned()], None)
                    .map_err(|err| err.to_string())
            }
        }
    }
}

/// Data behind the diff view that the shell renders.
#[derive(Debug, Default)]
pub(crate) struct DiffBacking {
    pub(crate) engine: Option<DiffEngine>,
    pub(crate) paths: Option<(PathBuf, PathBuf)>,
    pub(crate) highlight: Option<DiffHighlightJob>,
}

impl DocumentBacking {
    /// Records whether the copy in `staging` reached its source, if this document holds it.
    /// Returns whether it still has unsaved text.
    pub(super) fn settle_upload(&mut self, staging: &Arc<Staging>, saved: bool) -> Option<bool> {
        self.staging
            .as_ref()
            .filter(|held| Arc::ptr_eq(held, staging))?;
        let rope = self.rope.as_mut()?;
        rope.release_unsaved();
        if !saved {
            rope.mark_unsaved();
        }
        Some(rope.is_modified())
    }

    pub(crate) fn source_upload(&self) -> Option<SourceUpload> {
        let source = if let Some(remote) = &self.remote_edit {
            UploadSource::Remote {
                backend: Arc::clone(&remote.backend),
                staged: remote.staged.clone(),
                path: remote.path.clone(),
            }
        } else {
            let (archive, member, staged) = self.archive_edit.as_ref()?;
            UploadSource::Archive {
                archive: archive.clone(),
                member: member.clone(),
                staged: staged.clone(),
            }
        };
        Some(SourceUpload {
            staging: Arc::clone(self.staging.as_ref()?),
            source,
        })
    }

    /// Use before the document shows `path`: another file does not inherit where this one saves.
    pub(crate) fn show_path(&mut self, path: Option<&Path>) {
        if self.path.as_deref() != path {
            self.remote_edit = None;
            self.archive_edit = None;
            self.staging = None;
        }
        self.path = path.map(Path::to_path_buf);
    }
}

/// A document and diff kept aside while another screen uses their slots.
#[derive(Debug)]
pub(crate) struct Workspace {
    pub(super) document: Option<DocumentViewState>,
    pub(super) doc: DocumentBacking,
    pub(super) diff_view: Option<DiffViewState>,
    pub(super) diff: DiffBacking,
}

impl DiffBacking {
    pub(super) fn is_modified(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.left().is_modified() || engine.right().is_modified())
    }
}

impl Workspace {
    pub(crate) fn is_modified(&self) -> bool {
        self.document.as_ref().is_some_and(|doc| doc.modified) || self.diff.is_modified()
    }

    /// Records whether the copy in `staging` reached its source, if this holds it.
    pub(crate) fn settle_upload(&mut self, staging: &Arc<Staging>, saved: bool) {
        if let Some(modified) = self.doc.settle_upload(staging, saved)
            && let Some(document) = self.document.as_mut()
        {
            document.modified = modified;
        }
    }
}

/// Data the Save As and Replace Existing File dialogs return when they close.
#[derive(Debug, Clone)]
pub(super) struct SaveAsContext {
    pub(super) close: bool,
    pub(super) target: Option<PathBuf>,
}

/// Data the dialog about an outside change returns when it closes.
#[derive(Debug, Clone, Copy)]
pub(super) enum DiskChangeContext {
    Editor { close: bool },
    Compare,
}

/// Remembers the last `DocumentView` search/replace criteria for `Shift+F7` and `Alt+F7`.
#[derive(Debug, Clone, Default)]
pub(super) struct DocSearchState {
    pub query: String,
    pub replace: Option<String>,
    pub case_sensitive: bool,
    pub use_regex: bool,
}
