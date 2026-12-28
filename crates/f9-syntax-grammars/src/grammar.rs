//! The compiled queries of each grammar, built once on first use.

use std::sync::OnceLock;

use arborium::tree_sitter::{Language, Query};

pub(crate) struct Grammar {
    /// The name the grammar goes by, whatever alias asked for it.
    pub name: &'static str,
    pub language: Language,
    pub highlights: Query,
    pub injections: Option<Query>,
}

impl Grammar {
    fn new(
        name: &'static str,
        language: Language,
        highlights: &str,
        injections: &str,
    ) -> Option<Self> {
        let highlights = Query::new(&language, highlights).ok()?;
        let injections = if injections.is_empty() {
            None
        } else {
            Some(Query::new(&language, injections).ok()?)
        };
        Some(Self {
            name,
            language,
            highlights,
            injections,
        })
    }
}

macro_rules! grammars {
    ($($name:literal $(| $alias:literal)* => $module:ident,)*) => {
        /// The grammar for a language name or one of its aliases.
        pub(crate) fn grammar(language: &str) -> Option<&'static Grammar> {
            match language {
                $($name $(| $alias)* => {
                    static GRAMMAR: OnceLock<Option<Grammar>> = OnceLock::new();
                    GRAMMAR
                        .get_or_init(|| {
                            Grammar::new(
                                $name,
                                arborium::$module::language().into(),
                                &arborium::$module::HIGHLIGHTS_QUERY,
                                arborium::$module::INJECTIONS_QUERY,
                            )
                        })
                        .as_ref()
                })*
                _ => None,
            }
        }
    };
}

grammars! {
    "rust" | "rs" => lang_rust,
    "c" | "h" => lang_c,
    "cpp" | "c++" | "cxx" | "hpp" => lang_cpp,
    "json" | "jsonc" => lang_json,
    "toml" => lang_toml,
    "python" | "py" | "py3" | "python3" => lang_python,
    "swift" => lang_swift,
    "bash" | "sh" | "shell" => lang_bash,
    "markdown" | "md" | "mdx" => lang_markdown,
    "javascript" | "js" | "jsx" | "mjs" | "cjs" => lang_javascript,
    "typescript" | "ts" | "mts" | "cts" => lang_typescript,
    "yaml" | "yml" => lang_yaml,
    "html" | "htm" => lang_html,
    "css" => lang_css,
    "go" | "golang" => lang_go,
    "java" => lang_java,
    "sql" | "mysql" | "postgres" | "postgresql" | "sqlite" => lang_sql,
    "xml" | "svg" | "xsl" | "xslt" => lang_xml,
    "make" => lang_make,
    "ini" | "cfg" | "conf" => lang_ini,
}
