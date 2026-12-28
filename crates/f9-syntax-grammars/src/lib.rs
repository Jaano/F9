//! Isolated crate housing compiled `arborium` / `tree-sitter` syntax grammar objects
//! so daily edits to `f9-mod-doc` never relink C grammar object files (ADR-0002).

#![forbid(unsafe_code)]

mod grammar;
mod tree;

use std::path::Path;

use f9_contracts::SyntaxRole;

pub use tree::{SyntaxTree, highlight};

/// Returns `true` confirming the static grammar pack is compiled in.
#[must_use]
pub const fn grammar_pack_ready() -> bool {
    true
}

/// Detects an `arborium` language identifier from a file path or extension.
#[must_use]
pub fn detect_language(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    match name.as_str() {
        "makefile" | "gnumakefile" | "bsdmakefile" => return Some("make"),
        ".editorconfig" | ".gitconfig" | ".gitmodules" => return Some("ini"),
        _ => {}
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "c" | "h" => Some("c"),
        "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "mm" => Some("cpp"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "py" | "pyi" => Some("python"),
        "swift" => Some("swift"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "md" | "markdown" => Some("markdown"),
        "js" | "mjs" | "cjs" => Some("javascript"),
        "ts" | "tsx" => Some("typescript"),
        "yml" | "yaml" => Some("yaml"),
        "html" | "htm" | "xhtml" => Some("html"),
        "css" => Some("css"),
        "go" => Some("go"),
        "java" => Some("java"),
        "sql" => Some("sql"),
        "xml" | "xsd" | "xsl" | "xslt" | "svg" | "plist" => Some("xml"),
        "mk" | "mak" => Some("make"),
        "ini" | "cfg" => Some("ini"),
        _ => path.to_str().and_then(arborium::detect_language),
    }
}

/// Maps an `arborium` / Tree-sitter highlight capture name onto an F9 [`SyntaxRole`].
#[must_use]
pub fn map_capture_to_role(capture: &str) -> SyntaxRole {
    let primary = capture.split('.').next().unwrap_or(capture);
    match primary {
        "comment" => SyntaxRole::Comment,
        "keyword" | "storageclass" | "conditional" | "repeat" | "exception" => SyntaxRole::Keyword,
        "string" | "character" | "escape" => SyntaxRole::StringLiteral,
        "number" | "float" | "boolean" => SyntaxRole::Number,
        "type" | "constructor" | "namespace" => SyntaxRole::TypeName,
        "function" | "method" => SyntaxRole::FunctionName,
        "variable" | "property" | "field" | "parameter" => SyntaxRole::Variable,
        "operator" => SyntaxRole::Operator,
        "punctuation" | "delimiter" | "bracket" => SyntaxRole::Punctuation,
        "constant" => SyntaxRole::Constant,
        "include" | "preproc" | "define" | "macro" => SyntaxRole::Preprocessor,
        "attribute" | "tag" | "label" => SyntaxRole::Attribute,
        "error" => SyntaxRole::Error,
        _ => SyntaxRole::Plain,
    }
}
