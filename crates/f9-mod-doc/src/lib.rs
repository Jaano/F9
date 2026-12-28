//! Statically compiled unified document module (`f9-mod-doc`):
//!
//! - Paged `SparseByteBuffer` (1 GB+ instant open, sparse edit overlay, undo/redo, byte search)
//! - `RopeDocument` (`crop::Rope`, encoding detection/transcoding, undo/redo, atomic save)
//! - `LiveSyntax` (one kept `tree-sitter` tree and the git marks of a document, on its own thread)
//! - `SyntaxHighlighter` (one-shot colors and pair matching)
//! - `GitGutter` (`gix` worktree baseline + hunk revert) and `SimpleIndent`
//! - Side-by-side `DiffEngine` (`similar`) with directional hunk merging

#![forbid(unsafe_code)]

pub mod diff_engine;
mod disk;
pub mod folder_info;
mod helpers;
mod large_text;
mod live;
pub mod rope_doc;
pub mod sparse_buffer;
pub mod syntax;

use f9_contracts::{ModuleClass, ModuleDescriptor};

pub use diff_engine::{DiffEngine, DiffHunk, DiffRowKind, SideBySideRow};
pub use folder_info::{description_section, editorconfig_section, git_section};
pub use helpers::{GitGutter, SimpleIndent};
pub use large_text::{LineBlock, LineIndex, SEGMENT, TextLines};
pub use live::{Analysis, LiveSyntax};
pub use rope_doc::{LineEnding, RopeDocument, TextEncoding};
pub use sparse_buffer::{MAX_CACHED_PAGES, PAGE_SIZE, SparseByteBuffer};
pub use syntax::SyntaxHighlighter;

pub const fn descriptor() -> ModuleDescriptor {
    let _ = f9_syntax_grammars::grammar_pack_ready();
    ModuleDescriptor {
        id: "document",
        class: ModuleClass::FullScreen,
    }
}
