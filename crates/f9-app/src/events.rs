//! What a component tells the runtime, which passes it on to whoever it concerns.

use std::path::PathBuf;
use std::sync::Arc;

use f9_core::FindHit;
use f9_tui::{DocumentMode, FindResultsView, PanelSide};

use crate::PendingElevatedOp;
use crate::documents::{AfterSave, CopyOf};
use crate::find::FindResultsPanelSession;
use crate::jobs::JobOutcome;
use crate::panels::ElevatedListing;
use crate::staging::Staging;

/// Why a file was fetched into a temporary folder.
#[derive(Debug)]
pub(crate) enum Purpose {
    /// To view or edit a file of a panel that shows an archive or a server.
    PanelFile {
        side: PanelSide,
        /// What the panel showed when the file was asked for.
        folder: String,
        name: String,
        mode: DocumentMode,
        copy_of: CopyOf,
    },
    /// To view or edit a found file.
    FoundFile {
        /// Of the file inside the temporary folder.
        file: String,
        mode: DocumentMode,
        line: Option<usize>,
        copy_of: CopyOf,
        /// The results to come back to.
        results: Option<FindResultsView>,
    },
}

#[derive(Debug)]
pub(crate) enum Event {
    /// A panel operation needs administrator rights.
    PermissionDenied(Box<PendingElevatedOp>),
    ElevateListing(Box<ElevatedListing>),
    /// The archive under the cursor did not open, so its file association runs.
    RunAssociation(String),
    /// A panel arrived at the file the editor asked to locate.
    LocatedInPanels,
    /// The document view closed, so what it covered comes back.
    DocumentClosed,
    /// Files changed on disk.
    RefreshPanels,
    Saved {
        then: AfterSave,
        saved: bool,
    },
    /// An upload ended for a document that is not the one shown.
    UploadEnded {
        staging: Arc<Staging>,
        saved: bool,
    },
    /// The hidden documents were written back to their sources.
    HiddenSaved {
        results: Vec<(Arc<Staging>, Result<(), String>)>,
        error: Option<String>,
    },
    /// The editor needs a name to save under.
    SaveAs {
        close: bool,
    },
    Peek,
    /// The Viewer asks for the next or previous file of its panel.
    ViewAdjacent {
        forward: bool,
    },
    /// Show the edited or viewed file in its panel.
    LocateEdited,
    LocateViewed,
    /// A fetch ended, without a folder when it failed.
    Fetched {
        staging: Option<Staging>,
        purpose: Box<Purpose>,
    },
    /// The Find results are done with.
    ForgetFindResults,
    NewSearch,
    /// Show a found file in the active panel.
    GoToHit(Box<FindHit>),
    OpenHit {
        hit: Box<FindHit>,
        mode: DocumentMode,
    },
    ResultsToPanel(Box<FindResultsPanelSession>),
    QuitRequested,
    /// The panels return to view without the terminal having hidden them.
    ForgetCoveredTerminal,
    /// A command started from a panel's folder left the shell elsewhere.
    CommandLeftShellIn {
        side: PanelSide,
        from: PathBuf,
        to: PathBuf,
    },
    ShellEnteredFolder(PathBuf),
    OpenTranscript {
        edit: bool,
    },
    JobFinished {
        title: String,
        outcome: Box<JobOutcome>,
    },
    /// Show one side of the conflict the job asks about.
    ViewConflictFile(PathBuf),
}
