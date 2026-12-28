//! Document helper and action module contracts.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::panel::PanelResult;

/// High-level full-window workspace categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkspaceKind {
    Panels,
    Viewer,
    Editor,
    HexEditor,
    Diff,
    Terminal,
}

/// Semantic syntax roles mapped directly to F9 theme `[syntax]` palette entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SyntaxRole {
    Plain,
    Comment,
    Keyword,
    StringLiteral,
    Number,
    TypeName,
    FunctionName,
    Variable,
    Operator,
    Punctuation,
    Constant,
    Preprocessor,
    Attribute,
    Error,
}

/// One headed block of the Info panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoSection {
    pub title: String,
    pub rows: Vec<InfoRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfoRow {
    /// A value, right aligned behind its name.
    Field(String, String),
    /// A field whose value is a path, shortened at the start.
    Path(String, String),
    Text(String),
}

/// Byte-indexed highlight span aligned with `crop` and `tree-sitter` byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub role: SyntaxRole,
}

/// Git diff gutter change marker for a single 0-based line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GutterKind {
    Added,
    Modified,
    DeletedAbove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GutterMark {
    pub line: usize,
    pub kind: GutterKind,
}

/// Structural outline entry produced by CST/AST workspace helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineItem {
    pub label: String,
    pub kind: &'static str,
    pub line: usize,
    pub byte_offset: usize,
}

/// Focused, composable helper attached to document workspaces without owning framing.
pub trait DocumentHelper: Send + Sync {
    fn id(&self) -> &'static str;
    fn supports_viewer(&self) -> bool {
        false
    }
    fn supports_editor(&self) -> bool {
        true
    }
}

/// Context passed by `f9-core` when invoking an action module (e.g., `open-with`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionContext {
    pub workspace_kind: WorkspaceKind,
    pub selected_paths: Vec<PathBuf>,
}

/// Uniform contract for discrete item or system action modules.
pub trait ActionModule: Send + Sync {
    fn id(&self) -> &'static str;
    fn supports(&self, context: &ActionContext) -> bool;
    fn invoke(&self, context: &ActionContext) -> PanelResult<()>;
}
