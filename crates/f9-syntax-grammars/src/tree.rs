//! One kept syntax tree of a text and what is read from it.

use std::collections::BinaryHeap;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arborium::tree_sitter::{
    InputEdit, Node, ParseOptions, Parser, Point, QueryCursor, QueryCursorOptions,
    StreamingIterator, Tree,
};
use f9_contracts::{OutlineItem, SyntaxRole, SyntaxSpan, TextEdit};

use crate::grammar::{Grammar, grammar};
use crate::map_capture_to_role;

/// How deep one language may be embedded in another.
const INJECTION_DEPTH: u32 = 3;
/// Nodes visited between two looks at `stop`.
const STOP_EVERY: u32 = 1024;

/// A syntax tree that follows a text through its edits.
///
/// Every method takes `stop`, which is asked now and then and ends the work early.
pub struct SyntaxTree {
    grammar: &'static Grammar,
    parser: Parser,
    text: Arc<str>,
    tree: Option<Tree>,
}

impl std::fmt::Debug for SyntaxTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntaxTree")
            .field("language", &self.grammar.name)
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}

impl SyntaxTree {
    /// `None` when no grammar is compiled in for `language`.
    #[must_use]
    pub fn new(language: &str) -> Option<Self> {
        let grammar = grammar(language)?;
        let mut parser = Parser::new();
        parser.set_language(&grammar.language).ok()?;
        Some(Self {
            grammar,
            parser,
            text: Arc::from(""),
            tree: None,
        })
    }

    /// Parses `text`, reusing what is left of the last tree around the edit. Returns false, and
    /// keeps the last tree, when stopped.
    pub fn update(&mut self, text: Arc<str>, stop: &dyn Fn() -> bool) -> bool {
        let edit = TextEdit::between(&self.text, &text);
        if edit.is_none() && self.tree.is_some() {
            return true;
        }
        let old = self.tree.clone().zip(edit).map(|(mut tree, edit)| {
            tree.edit(&input_edit(&self.text, &text, edit));
            tree
        });
        let Some(tree) = parse(&mut self.parser, &text, old.as_ref(), stop) else {
            return false;
        };
        self.tree = Some(tree);
        self.text = text;
        true
    }

    /// The colors of the parsed text: ranges in order that do not overlap. Syntax errors color
    /// what nothing else does.
    #[must_use]
    pub fn spans(&self, stop: &dyn Fn() -> bool) -> Option<Vec<SyntaxSpan>> {
        let tree = self.tree.as_ref()?;
        let mut spans = Vec::new();
        highlight_into(
            self.grammar,
            tree,
            &self.text,
            0,
            INJECTION_DEPTH,
            &mut spans,
            stop,
        )?;
        spans.sort_by_key(|span| (span.start_byte, span.end_byte));
        if self.grammar.name == "rust" {
            color_use_statements(&self.text, &mut spans);
        }
        Some(fill_gaps(flatten(&spans), &self.errors(stop)?))
    }

    /// The first line of each `ERROR` or `MISSING` node, in order.
    #[must_use]
    pub fn errors(&self, stop: &dyn Fn() -> bool) -> Option<Vec<SyntaxSpan>> {
        let mut errors = Vec::new();
        // These grammars reject valid dialects, such as keys before the first INI section.
        if matches!(self.grammar.name, "css" | "html" | "ini" | "make" | "sql") {
            return Some(errors);
        }
        let Some(tree) = self.tree.as_ref() else {
            return Some(errors);
        };
        let bytes = self.text.as_bytes();
        walk(tree, stop, |node| {
            if node.is_error() || node.is_missing() {
                let start = node.start_byte();
                let line_end = bytes[start.min(bytes.len())..node.end_byte().min(bytes.len())]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(node.end_byte(), |at| start + at);
                errors.push(SyntaxSpan {
                    start_byte: start,
                    end_byte: line_end.max(start + 1),
                    role: SyntaxRole::Error,
                });
                return false;
            }
            node.has_error()
        })?;
        Some(errors)
    }

    /// Functions, types and modules, in the order they appear.
    #[must_use]
    pub fn outline(&self, stop: &dyn Fn() -> bool) -> Option<Vec<OutlineItem>> {
        let mut items = Vec::new();
        if let Some(tree) = self.tree.as_ref() {
            walk(tree, stop, |node| {
                items.extend(outline_item(node, &self.text));
                true
            })?;
        }
        Some(items)
    }
}

/// Colors a text nobody edits; empty when it takes longer than `limit`.
#[must_use]
pub fn highlight(language: &str, source: &str, limit: Duration) -> Vec<SyntaxSpan> {
    let deadline = Instant::now() + limit;
    let stop = || Instant::now() > deadline;
    let Some(mut tree) = SyntaxTree::new(language) else {
        return Vec::new();
    };
    if !tree.update(Arc::from(source), &stop) {
        return Vec::new();
    }
    tree.spans(&stop).unwrap_or_default()
}

fn parse(
    parser: &mut Parser,
    text: &str,
    old: Option<&Tree>,
    stop: &dyn Fn() -> bool,
) -> Option<Tree> {
    let bytes = text.as_bytes();
    let mut progress = |_: &_| {
        if stop() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let tree = parser.parse_with_options(
        &mut |offset, _| bytes.get(offset..).unwrap_or_default(),
        old,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    );
    if tree.is_none() {
        // A stopped parse would otherwise go on from here with the next text.
        parser.reset();
    }
    tree
}

fn input_edit(old: &str, new: &str, edit: TextEdit) -> InputEdit {
    InputEdit {
        start_byte: edit.start,
        old_end_byte: edit.old_end,
        new_end_byte: edit.new_end,
        start_position: point(old, edit.start),
        old_end_position: point(old, edit.old_end),
        new_end_position: point(new, edit.new_end),
    }
}

fn point(text: &str, offset: usize) -> Point {
    let before = &text.as_bytes()[..offset];
    let row = before.split(|&byte| byte == b'\n').count() - 1;
    let line_start = before
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |at| at + 1);
    Point {
        row,
        column: offset - line_start,
    }
}

/// Appends the highlight captures of `tree` and of the languages embedded in it.
fn highlight_into(
    grammar: &Grammar,
    tree: &Tree,
    source: &str,
    offset: usize,
    depth: u32,
    out: &mut Vec<SyntaxSpan>,
    stop: &dyn Fn() -> bool,
) -> Option<()> {
    let mut cursor = QueryCursor::new();
    let mut progress = |_: &_| {
        if stop() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let names = grammar.highlights.capture_names();
    let roles: Vec<SyntaxRole> = names
        .iter()
        .map(|name| {
            // Names starting with `_` only serve the query itself.
            if name.starts_with('_') || name.starts_with("injection.") {
                SyntaxRole::Plain
            } else {
                map_capture_to_role(name)
            }
        })
        .collect();
    let mut matches = cursor.matches_with_options(
        &grammar.highlights,
        tree.root_node(),
        source.as_bytes(),
        QueryCursorOptions::new().progress_callback(&mut progress),
    );
    while let Some(found) = matches.next() {
        for capture in found.captures {
            let role = roles[capture.index as usize];
            let (start, end) = (capture.node.start_byte(), capture.node.end_byte());
            if role != SyntaxRole::Plain && start < end && end <= source.len() {
                out.push(SyntaxSpan {
                    start_byte: offset + start,
                    end_byte: offset + end,
                    role,
                });
            }
        }
    }
    drop(matches);
    if stop() {
        return None;
    }
    if depth == 0 {
        return Some(());
    }
    for (language, start, end) in injections(grammar, tree, source) {
        let Some(inner) = crate::grammar::grammar(&language) else {
            continue;
        };
        let Some(text) = source.get(start..end) else {
            continue;
        };
        let mut parser = Parser::new();
        if parser.set_language(&inner.language).is_err() {
            continue;
        }
        let inner_tree = parse(&mut parser, text, None, stop)?;
        highlight_into(
            inner,
            &inner_tree,
            text,
            offset + start,
            depth - 1,
            out,
            stop,
        )?;
    }
    Some(())
}

/// The parts of `source` written in another language.
fn injections(grammar: &Grammar, tree: &Tree, source: &str) -> Vec<(String, usize, usize)> {
    let mut found = Vec::new();
    let Some(query) = grammar.injections.as_ref() else {
        return found;
    };
    let names = query.capture_names();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
    while let Some(next) = matches.next() {
        let mut language = query
            .property_settings(next.pattern_index)
            .iter()
            .find(|setting| setting.key.as_ref() == "injection.language")
            .and_then(|setting| setting.value.as_deref())
            .map(str::to_owned);
        let mut content = None;
        for capture in next.captures {
            match names[capture.index as usize] {
                "injection.content" => content = Some(capture.node),
                "injection.language" if language.is_none() => {
                    language = capture
                        .node
                        .utf8_text(source.as_bytes())
                        .ok()
                        .map(str::to_owned);
                }
                _ => {}
            }
        }
        if let Some((language, node)) = language.zip(content) {
            found.push((language, node.start_byte(), node.end_byte()));
        }
    }
    found
}

/// Visits the tree in order without recursing, so that no depth overflows the stack. `visit`
/// says whether to go into the node's children.
fn walk<'tree>(
    tree: &'tree Tree,
    stop: &dyn Fn() -> bool,
    mut visit: impl FnMut(Node<'tree>) -> bool,
) -> Option<()> {
    let mut cursor = tree.walk();
    let mut visited = 0_u32;
    loop {
        visited = visited.wrapping_add(1);
        if visited % STOP_EVERY == 0 && stop() {
            return None;
        }
        if visit(cursor.node()) && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Some(());
            }
        }
    }
}

fn outline_item(node: Node<'_>, source: &str) -> Option<OutlineItem> {
    let tag = match node.kind() {
        "function_item" | "function_definition" | "function_declaration" | "method_declaration" => {
            "fn"
        }
        "struct_item" | "struct_specifier" | "struct_declaration" => "struct",
        "enum_item" | "enum_specifier" | "enum_declaration" => "enum",
        "trait_item" | "protocol_declaration" | "interface_declaration" => "trait",
        "impl_item" => "impl",
        "class_definition" | "class_declaration" | "class_specifier" => "class",
        "mod_item" => "mod",
        _ => return None,
    };
    let label = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("type"))
        .or_else(|| node.child_by_field_name("declarator"))
        .and_then(|name| source.get(name.start_byte()..name.end_byte()))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(
            || {
                let first_line = source
                    .get(node.start_byte()..node.end_byte())
                    .and_then(|body| body.lines().next())
                    .unwrap_or(tag);
                first_line.trim().chars().take(48).collect()
            },
            str::to_owned,
        );
    Some(OutlineItem {
        label,
        kind: tag,
        line: node.start_position().row,
        byte_offset: node.start_byte(),
    })
}

/// The grammar tags `use` like any keyword, but the whole statement takes the directive color.
fn color_use_statements(source: &str, spans: &mut Vec<SyntaxSpan>) {
    let mut end = 0;
    spans.retain_mut(|span| {
        if span.start_byte < end {
            return false;
        }
        if span.role == SyntaxRole::Keyword
            && source.get(span.start_byte..span.end_byte) == Some("use")
            && let Some(length) = source[span.start_byte..].find(';')
        {
            end = span.start_byte + length + 1;
            span.end_byte = end;
            span.role = SyntaxRole::Preprocessor;
        }
        true
    });
}

/// Turns spans sorted by start and end into ones that do not overlap: where several cover a
/// byte, the last of them colors it.
fn flatten(spans: &[SyntaxSpan]) -> Vec<SyntaxSpan> {
    let mut out: Vec<SyntaxSpan> = Vec::with_capacity(spans.len());
    // Indices of the spans that have started; the greatest one that has not ended wins.
    let mut open = BinaryHeap::new();
    let mut next = 0;
    let mut at = 0;
    loop {
        while next < spans.len() && spans[next].start_byte <= at {
            open.push(next);
            next += 1;
        }
        while open.peek().is_some_and(|&top| spans[top].end_byte <= at) {
            open.pop();
        }
        let upcoming = spans.get(next).map(|span| span.start_byte);
        let Some(&top) = open.peek() else {
            let Some(upcoming) = upcoming else {
                return out;
            };
            at = upcoming;
            continue;
        };
        let end = upcoming.map_or(spans[top].end_byte, |start| start.min(spans[top].end_byte));
        match out.last_mut() {
            Some(last) if last.end_byte == at && last.role == spans[top].role => {
                last.end_byte = end;
            }
            _ => out.push(SyntaxSpan {
                start_byte: at,
                end_byte: end,
                role: spans[top].role,
            }),
        }
        at = end;
    }
}

/// Adds the parts of `under` that no span of `over` covers. Both are in order without overlaps.
fn fill_gaps(over: Vec<SyntaxSpan>, under: &[SyntaxSpan]) -> Vec<SyntaxSpan> {
    if under.is_empty() {
        return over;
    }
    let mut out = Vec::with_capacity(over.len() + under.len());
    let mut over = over.into_iter().peekable();
    for gap in under {
        let mut at = gap.start_byte;
        while let Some(span) = over.next_if(|span| span.end_byte <= at) {
            out.push(span);
        }
        while at < gap.end_byte {
            let Some(span) = over.peek().filter(|span| span.start_byte < gap.end_byte) else {
                out.push(SyntaxSpan {
                    start_byte: at,
                    ..*gap
                });
                break;
            };
            if span.start_byte > at {
                out.push(SyntaxSpan {
                    start_byte: at,
                    end_byte: span.start_byte,
                    role: gap.role,
                });
            }
            at = span.end_byte;
            // A span that reaches past the gap stays for the next one.
            if span.end_byte <= gap.end_byte {
                out.extend(over.next());
            }
        }
    }
    out.extend(over);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEVER: &dyn Fn() -> bool = &|| false;

    fn colored<'a>(spans: &[SyntaxSpan], source: &'a str, role: SyntaxRole) -> Vec<&'a str> {
        spans
            .iter()
            .filter(|span| span.role == role)
            .map(|span| &source[span.start_byte..span.end_byte])
            .collect()
    }

    #[test]
    fn a_kept_tree_follows_edits_and_serves_colors_errors_and_outline() {
        let mut tree = SyntaxTree::new("rust").unwrap();
        let source = "struct Point { x: i32 }\nfn add(a: i32) -> i32 { a }\n";
        assert!(tree.update(source.into(), NEVER));
        let spans = tree.spans(NEVER).unwrap();
        assert!(
            spans
                .windows(2)
                .all(|pair| pair[0].end_byte <= pair[1].start_byte)
        );
        assert!(colored(&spans, source, SyntaxRole::Keyword).contains(&"struct"));
        assert!(colored(&spans, source, SyntaxRole::FunctionName).contains(&"add"));
        assert!(tree.errors(NEVER).unwrap().is_empty());
        let labels = |tree: &SyntaxTree| {
            let items = tree.outline(NEVER).unwrap();
            items
                .into_iter()
                .map(|item| (item.kind, item.label))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&tree),
            [("struct", "Point".to_owned()), ("fn", "add".to_owned())]
        );

        let imports = "pub use std::{io,\n    fs};\nstruct Point;\nfn sum( { let x = ; }\n";
        assert!(tree.update(imports.into(), NEVER));
        let spans = tree.spans(NEVER).unwrap();
        assert_eq!(
            colored(&spans, imports, SyntaxRole::Preprocessor),
            ["use std::{io,\n    fs};"]
        );
        assert!(colored(&spans, imports, SyntaxRole::Keyword).contains(&"struct"));
        let errors = tree.errors(NEVER).unwrap();
        assert!(!errors.is_empty());
        assert!(
            errors
                .iter()
                .all(|error| !imports[error.start_byte..error.end_byte].contains('\n'))
        );
        let mut fresh = SyntaxTree::new("rust").unwrap();
        assert!(fresh.update(imports.into(), NEVER));
        assert_eq!(spans, fresh.spans(NEVER).unwrap());

        // A stopped parse leaves the tree of the last text, which the next edit builds on.
        let long = "fn f() {}\n".repeat(2_000);
        assert!(!tree.update(long.as_str().into(), &|| true));
        assert_eq!(tree.outline(NEVER).unwrap().len(), labels(&fresh).len());
        assert!(tree.update(long.as_str().into(), NEVER));
        assert_eq!(tree.outline(NEVER).unwrap().len(), 2_000);
    }

    #[test]
    fn walks_a_tree_of_any_depth() {
        let depth = 60_000;
        let source = format!(
            "fn f() {{ let x = {}1{}; }}\n",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        let mut tree = SyntaxTree::new("rust").unwrap();
        assert!(tree.update(source.as_str().into(), NEVER));
        assert_eq!(tree.outline(NEVER).unwrap().len(), 1);
        assert!(tree.errors(NEVER).unwrap().is_empty());
    }

    #[test]
    fn colors_every_compiled_language_and_what_is_embedded_in_it() {
        for (file, source) in [
            ("page.HTML", "<p class=\"a\">A & B</p>"),
            ("style.css", "a { color: red; }"),
            ("main.go", "package main\nfunc main() {}"),
            ("A.java", "class A { int x = 1; }"),
            ("q.sql", "SELECT 1;\nDELIMITER //"),
            ("Info.plist", "<a b=\"c\">d</a>"),
            ("/src/Makefile", "all:\n\techo \"x\""),
            ("/repo/.editorconfig", "root = true\n[*]\nindent_size = 4"),
            ("a.c", "int main(void) { return 0; }"),
            ("a.cpp", "class A { public: int x; };"),
            ("a.json", "{\"a\": 1}"),
            ("a.toml", "a = 1"),
            ("a.py", "def f():\n    return 1"),
            ("a.swift", "func f() -> Int { 1 }"),
            ("a.sh", "echo \"hi\""),
            ("a.md", "# Title"),
            ("a.js", "const a = 1;"),
            ("a.ts", "let a: number = 1;"),
            ("a.yaml", "a: 1"),
            ("a.rs", "fn main() {}"),
        ] {
            let language = crate::detect_language(std::path::Path::new(file)).expect(file);
            let tree = SyntaxTree::new(language).expect(file);
            assert!(
                !highlight(language, source, Duration::from_secs(5)).is_empty(),
                "{file}"
            );
            drop(tree);
        }
        let page = "<script>const a = 1;</script>";
        let spans = highlight("html", page, Duration::from_secs(5));
        assert!(colored(&spans, page, SyntaxRole::Keyword).contains(&"const"));
    }
}
