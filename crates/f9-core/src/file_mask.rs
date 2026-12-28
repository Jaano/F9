//! Multi-mask basename matching supporting globs, named groups, and `/regex/flags`.

use std::collections::BTreeMap;

use f9_contracts::PanelEntry;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use regex::{Regex, RegexBuilder};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FileMaskError {
    #[error("invalid glob pattern '{pattern}': {source}")]
    InvalidPattern {
        pattern: String,
        #[source]
        source: globset::Error,
    },
    #[error("invalid regex token '{pattern}': {message}")]
    InvalidRegex { pattern: String, message: String },
    #[error("unknown file mask group '<{name}>'")]
    UnknownGroup { name: String },
}

/// Returns built-in named file mask groups used when `masks.toml` does not override them.
#[must_use]
pub fn default_mask_groups() -> BTreeMap<String, String> {
    let entries = [
        (
            "src",
            "*.rs,*.c,*.h,*.cc,*.cpp,*.cxx,*.hpp,*.hh,*.m,*.mm,*.swift,*.py,*.js,*.ts,*.tsx,*.jsx,*.go,*.java,*.kt,*.rb,*.php,*.cs,*.lua,*.zig,*.sql,*.toml,*.yaml,*.yml,*.json,*.xml,*.html,*.css",
        ),
        (
            "exec",
            "*.sh,*.bash,*.zsh,*.fish,*.py,*.pl,*.rb,*.command,*.app",
        ),
        ("shared", "*.dylib,*.so,*.so.*,*.a,*.framework,*.dll"),
        (
            "arc",
            "*.zip,*.tar,*.tgz,*.tar.gz,*.tbz2,*.tar.bz2,*.txz,*.tar.xz,*.tzst,*.tar.zst,*.7z,*.rar,*.gz,*.bz2,*.xz,*.zst,*.dmg,*.pkg,*.jar,*.whl",
        ),
        (
            "doc",
            "*.txt,*.md,*.markdown,*.rst,*.org,*.pdf,*.doc,*.docx,*.rtf,*.csv,*.tsv,*.log,*.ini,*.cfg,*.conf,README*,LICENSE*,CHANGELOG*",
        ),
        (
            "pic",
            "*.png,*.jpg,*.jpeg,*.gif,*.webp,*.svg,*.bmp,*.tif,*.tiff,*.ico,*.icns,*.heic,*.avif,*.psd,*.figcraft",
        ),
        (
            "3d",
            "*.stl,*.obj,*.3mf,*.step,*.stp,*.iges,*.igs,*.fbx,*.gltf,*.glb,*.blend,*.ply,*.dae",
        ),
        ("temp", "*.tmp,*.temp,*.bak,*.swp,*.swo,*.orig,*~,.DS_Store"),
        (
            "sound",
            "*.wav,*.mp3,*.flac,*.aac,*.m4a,*.ogg,*.opus,*.aiff,*.aif,*.mid,*.midi",
        ),
        (
            "video",
            "*.mp4,*.mov,*.mkv,*.webm,*.avi,*.m4v,*.wmv,*.flv,*.ts,*.mts",
        ),
    ];
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[derive(Debug, Clone)]
struct MaskClause {
    globs: Option<GlobSet>,
    regexes: Vec<Regex>,
}

impl MaskClause {
    fn is_empty(&self) -> bool {
        self.globs.is_none() && self.regexes.is_empty()
    }

    fn is_match(&self, candidate: &str) -> bool {
        if self
            .globs
            .as_ref()
            .is_some_and(|set| set.is_match(candidate))
        {
            return true;
        }
        self.regexes.iter().any(|re| re.is_match(candidate))
    }
}

/// Use to match basenames against mixed wildcard, named-group, and `/regex/flags` masks.
#[derive(Debug, Clone)]
pub struct FileMask {
    raw: String,
    case_sensitive: bool,
    include: Option<MaskClause>,
    exclude: Option<MaskClause>,
}

impl FileMask {
    /// Compiles `pattern` using built-in named groups.
    pub fn parse(pattern: &str, case_sensitive: bool) -> Result<Self, FileMaskError> {
        Self::parse_with_groups(pattern, case_sensitive, &default_mask_groups())
    }

    /// Compiles `pattern` resolving `<group>` tokens against `groups`.
    pub fn parse_with_groups(
        pattern: &str,
        case_sensitive: bool,
        groups: &BTreeMap<String, String>,
    ) -> Result<Self, FileMaskError> {
        let trimmed = pattern.trim();
        let (inc_part, exc_part) = split_include_exclude(trimmed);

        let include = build_clause(inc_part.trim(), case_sensitive, groups, 0)?;
        let exclude = match exc_part {
            Some(part) if !part.trim().is_empty() => {
                build_clause(part.trim(), case_sensitive, groups, 0)?
            }
            _ => None,
        };

        Ok(Self {
            raw: if trimmed.is_empty() {
                "*".to_owned()
            } else {
                trimmed.to_owned()
            },
            case_sensitive,
            include,
            exclude,
        })
    }

    #[must_use]
    pub fn raw(&self) -> &str {
        &self.raw
    }

    #[must_use]
    pub const fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    #[must_use]
    pub fn is_match(&self, candidate: &str) -> bool {
        let included = self
            .include
            .as_ref()
            .is_none_or(|clause| clause.is_match(candidate));
        if !included {
            return false;
        }
        let excluded = self
            .exclude
            .as_ref()
            .is_some_and(|clause| clause.is_match(candidate));
        !excluded
    }
}

fn split_include_exclude(input: &str) -> (&str, Option<&str>) {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut in_quotes = false;
    let mut at_token_start = true;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if at_token_start && b == b'/' {
            if let Some(end_idx) = scan_regex_token_end(input, i) {
                i = end_idx;
                at_token_start = false;
                continue;
            }
            // Unterminated regex; let token parser report the error rather than splitting on inner `|`.
            return (input, None);
        }
        match b {
            b'"' => {
                in_quotes = true;
                at_token_start = false;
            }
            b'|' => {
                return (&input[..i], Some(&input[i + 1..]));
            }
            b',' | b';' => {
                at_token_start = true;
            }
            b' ' | b'\t' => {}
            _ => {
                at_token_start = false;
            }
        }
        i += 1;
    }
    (input, None)
}

fn scan_regex_token_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut i = start + 1;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if in_class {
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        if b == b'[' {
            in_class = true;
            i += 1;
            continue;
        }
        if b == b'/' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

fn split_mask_tokens(segment: &str) -> Vec<&str> {
    let bytes = segment.as_bytes();
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut in_quotes = false;
    let mut at_token_start = true;

    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if at_token_start && b == b'/' {
            if let Some(end_idx) = scan_regex_token_end(segment, i) {
                i = end_idx;
                at_token_start = false;
                continue;
            }
            // Unterminated regex spans the rest of the segment so compilation reports it.
            break;
        }
        match b {
            b'"' => {
                in_quotes = true;
                at_token_start = false;
            }
            b',' | b';' => {
                let tok = segment[start..i].trim();
                if !tok.is_empty() {
                    tokens.push(tok);
                }
                start = i + 1;
                at_token_start = true;
            }
            b' ' | b'\t' => {}
            _ => {
                at_token_start = false;
            }
        }
        i += 1;
    }
    let tail = segment[start..].trim();
    if !tail.is_empty() {
        tokens.push(tail);
    }
    tokens
}

fn unquote_token(token: &str) -> Option<String> {
    if token.len() >= 2 && token.starts_with('"') && token.ends_with('"') {
        let inner = &token[1..token.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else {
                out.push(ch);
            }
        }
        Some(out)
    } else {
        None
    }
}

fn compile_regex_token(token: &str) -> Result<Regex, FileMaskError> {
    let bytes = token.as_bytes();
    let mut i = 1;
    let mut in_class = false;
    let mut close_slash = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if in_class {
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        if b == b'[' {
            in_class = true;
            i += 1;
            continue;
        }
        if b == b'/' {
            close_slash = Some(i);
            break;
        }
        i += 1;
    }

    let Some(slash_idx) = close_slash else {
        return Err(FileMaskError::InvalidRegex {
            pattern: token.to_owned(),
            message: "missing closing '/' delimiter".to_owned(),
        });
    };

    let body = &token[1..slash_idx];
    let flags = &token[slash_idx + 1..];
    if body.is_empty() {
        return Err(FileMaskError::InvalidRegex {
            pattern: token.to_owned(),
            message: "empty regex pattern".to_owned(),
        });
    }

    let mut builder = RegexBuilder::new(body);
    for ch in flags.chars() {
        match ch {
            'i' => {
                builder.case_insensitive(true);
            }
            'm' => {
                builder.multi_line(true);
            }
            's' => {
                builder.dot_matches_new_line(true);
            }
            'x' => {
                builder.ignore_whitespace(true);
            }
            other => {
                return Err(FileMaskError::InvalidRegex {
                    pattern: token.to_owned(),
                    message: format!("unsupported regex flag '{other}'"),
                });
            }
        }
    }

    builder.build().map_err(|err| FileMaskError::InvalidRegex {
        pattern: token.to_owned(),
        message: err.to_string(),
    })
}

fn collect_clause_tokens(
    segment: &str,
    case_sensitive: bool,
    groups: &BTreeMap<String, String>,
    depth: u8,
    glob_builder: &mut GlobSetBuilder,
    glob_count: &mut usize,
    regexes: &mut Vec<Regex>,
) -> Result<(), FileMaskError> {
    if depth > 4 {
        return Ok(());
    }
    for token in split_mask_tokens(segment) {
        if token.starts_with('/') {
            regexes.push(compile_regex_token(token)?);
            continue;
        }
        if token.starts_with('<') && token.ends_with('>') && token.len() > 2 {
            let group_name = &token[1..token.len() - 1];
            let expanded = groups
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(group_name))
                .map(|(_, v)| v.as_str())
                .ok_or_else(|| FileMaskError::UnknownGroup {
                    name: group_name.to_owned(),
                })?;
            collect_clause_tokens(
                expanded,
                case_sensitive,
                groups,
                depth + 1,
                glob_builder,
                glob_count,
                regexes,
            )?;
            continue;
        }
        let unquoted = unquote_token(token);
        let glob_str = unquoted.as_deref().unwrap_or(token);
        let glob = GlobBuilder::new(glob_str)
            .case_insensitive(!case_sensitive)
            .build()
            .map_err(|source| FileMaskError::InvalidPattern {
                pattern: glob_str.to_owned(),
                source,
            })?;
        glob_builder.add(glob);
        *glob_count += 1;
    }
    Ok(())
}

fn build_clause(
    segment: &str,
    case_sensitive: bool,
    groups: &BTreeMap<String, String>,
    depth: u8,
) -> Result<Option<MaskClause>, FileMaskError> {
    if segment.is_empty() {
        return Ok(None);
    }
    let mut glob_builder = GlobSetBuilder::new();
    let mut glob_count = 0_usize;
    let mut regexes = Vec::new();
    collect_clause_tokens(
        segment,
        case_sensitive,
        groups,
        depth,
        &mut glob_builder,
        &mut glob_count,
        &mut regexes,
    )?;

    let globs = if glob_count > 0 {
        Some(
            glob_builder
                .build()
                .map_err(|source| FileMaskError::InvalidPattern {
                    pattern: segment.to_owned(),
                    source,
                })?,
        )
    } else {
        None
    };

    let clause = MaskClause { globs, regexes };
    if clause.is_empty() {
        Ok(None)
    } else {
        Ok(Some(clause))
    }
}

/// Composite panel item filter combining a [`FileMask`], hidden-file visibility, and size bounds.
#[derive(Debug, Clone)]
pub struct FileFilter {
    pub mask: FileMask,
    pub show_hidden: bool,
    pub apply_to_directories: bool,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
}

impl FileFilter {
    pub fn new(pattern: &str, case_sensitive: bool) -> Result<Self, FileMaskError> {
        Ok(Self {
            mask: FileMask::parse(pattern, case_sensitive)?,
            show_hidden: true,
            apply_to_directories: false,
            min_size: None,
            max_size: None,
        })
    }

    #[must_use]
    pub fn matches_item(&self, item: &PanelEntry) -> bool {
        if item.name == ".." {
            return true;
        }
        if !self.show_hidden && (item.is_hidden || item.name.starts_with('.')) {
            return false;
        }
        if item.is_dir && !self.apply_to_directories {
            return true;
        }
        if !self.mask.is_match(&item.name) {
            return false;
        }
        if !item.is_dir {
            if let Some(min) = self.min_size {
                if item.size < min {
                    return false;
                }
            }
            if let Some(max) = self.max_size {
                if item.size > max {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(name: &str, is_dir: bool, size: u64, hidden: bool) -> PanelEntry {
        PanelEntry {
            name: name.into(),
            size,
            is_dir,
            is_hidden: hidden,
            mode: 0o644,
            ..PanelEntry::default()
        }
    }

    #[test]
    fn include_exclude_named_groups_regex_and_case_sensitivity() {
        let blank = FileMask::parse("   ", false).expect("blank mask");
        assert_eq!(blank.raw(), "*");
        assert!(blank.is_match("anything.bin"));

        let mask = FileMask::parse("*.rs,*.toml|*_test.rs,Cargo.lock", false).expect("parse mask");
        assert!(mask.is_match("main.rs"));
        assert!(mask.is_match("MAIN.RS"));
        assert!(mask.is_match("Cargo.toml"));
        assert!(!mask.is_match("parser_test.rs"));
        assert!(!mask.is_match("README.md"));

        let cs = FileMask::parse("*.RS", true).expect("parse cs mask");
        assert!(cs.is_match("MAIN.RS"));
        assert!(!cs.is_match("main.rs"));

        let exclude_only = FileMask::parse("|*.tmp;*.bak", false).expect("exclude only");
        assert!(exclude_only.is_match("notes.txt"));
        assert!(!exclude_only.is_match("notes.TMP"));
        assert!(!exclude_only.is_match("notes.bak"));

        let mixed =
            FileMask::parse(r"*.txt,/^report-(2026|2027)\.csv$/i|draft-*", false).expect("mixed");
        assert!(mixed.is_match("notes.txt"));
        assert!(mixed.is_match("REPORT-2026.CSV"));
        assert!(mixed.is_match("report-2027.csv"));
        assert!(!mixed.is_match("report-2025.csv"));
        assert!(!mixed.is_match("draft-notes.txt"));
        assert!(!mixed.is_match("draft-report-2026.csv"));

        let unanchored = FileMask::parse("/2026/|/backup|old/", false).expect("unanchored regex");
        assert!(unanchored.is_match("sales-2026-q1.csv"));
        assert!(!unanchored.is_match("backup-2026.csv"));
        assert!(!unanchored.is_match("2026-old.csv"));

        let regex_case = FileMask::parse("/Foo/", false).expect("case-sensitive regex");
        assert!(regex_case.is_match("myFooBar.txt"));
        assert!(!regex_case.is_match("myfoobar.txt"));

        let quoted = FileMask::parse(r#""a,b|c.txt",/x[,;]y/"#, true).expect("quoted and regex");
        assert!(quoted.is_match("a,b|c.txt"));
        assert!(quoted.is_match("prefix-x,y-suffix"));
        assert!(quoted.is_match("prefix-x;y-suffix"));
        assert!(!quoted.is_match("a.txt"));

        let grouped = FileMask::parse("<src>|*_gen.rs", false).expect("named group");
        assert!(grouped.is_match("main.rs"));
        assert!(grouped.is_match("App.swift"));
        assert!(!grouped.is_match("types_gen.rs"));
        assert!(!grouped.is_match("photo.png"));

        let mut custom_groups = default_mask_groups();
        custom_groups.insert("myproj".to_owned(), "*.zig,/^mod_[0-9]+\\.dat$/".to_owned());
        let custom =
            FileMask::parse_with_groups("<myproj>", false, &custom_groups).expect("custom group");
        assert!(custom.is_match("build.zig"));
        assert!(custom.is_match("mod_42.dat"));
        assert!(!custom.is_match("main.rs"));

        assert!(FileMask::parse("/unclosed", false).is_err());
        assert!(FileMask::parse("/[invalid/", false).is_err());
        assert!(FileMask::parse("/abc/z", false).is_err());
        assert!(FileMask::parse("<nonexistent_group>", false).is_err());
    }

    #[test]
    fn file_filter_respects_hidden_dirs_and_size_bounds() {
        let mut filter = FileFilter::new("*.rs", false).expect("filter");
        filter.show_hidden = false;
        filter.min_size = Some(100);
        filter.max_size = Some(1000);

        assert!(filter.matches_item(&sample_item("..", true, 0, false)));
        assert!(filter.matches_item(&sample_item("src", true, 0, false)));
        assert!(!filter.matches_item(&sample_item(".git", true, 0, true)));
        assert!(filter.matches_item(&sample_item("lib.rs", false, 500, false)));
        assert!(!filter.matches_item(&sample_item("tiny.rs", false, 10, false)));
        assert!(!filter.matches_item(&sample_item("huge.rs", false, 5000, false)));
    }

    mod prop_tests {
        use proptest::prelude::*;

        use super::*;

        fn arb_mask_pattern() -> impl Strategy<Value = String> {
            prop_oneof!["\\PC{0,32}", "[a-zA-Z0-9*?,;|._\\-\\[\\]漢🚀]{0,32}",]
        }

        fn arb_candidate() -> impl Strategy<Value = String> {
            prop_oneof![
                "\\PC{0,32}",
                "[a-zA-Z0-9._\\-]{1,20}",
                Just("..".to_owned()),
                Just("日本語.rs".to_owned()),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(128))]

            #[test]
            fn proptest_file_mask_parse_and_match_deterministic_panic_free(
                pattern in arb_mask_pattern(),
                candidate in arb_candidate(),
                case_sensitive in any::<bool>(),
            ) {
                if let Ok(mask) = FileMask::parse(&pattern, case_sensitive) {
                    let m1 = mask.is_match(&candidate);
                    let m2 = mask.is_match(&candidate);
                    prop_assert_eq!(m1, m2);

                    if !case_sensitive && candidate.is_ascii() && !pattern.contains('/') {
                        prop_assert_eq!(
                            mask.is_match(&candidate.to_ascii_lowercase()),
                            mask.is_match(&candidate.to_ascii_uppercase())
                        );
                    }

                    let filter = FileFilter {
                        mask,
                        show_hidden: false,
                        apply_to_directories: true,
                        min_size: Some(10),
                        max_size: Some(20),
                    };
                    let dotdot = sample_item("..", true, 0, true);
                    prop_assert!(filter.matches_item(&dotdot));
                }
            }

            #[test]
            fn proptest_exclude_clause_always_blocks_literal_match(
                stem in "[a-zA-Z0-9_-]{1,12}",
                ext in "[a-zA-Z0-9]{1,4}",
                case_sensitive in any::<bool>(),
            ) {
                let name = format!("{stem}.{ext}");
                let pattern = format!("*|{name}");
                let mask = FileMask::parse(&pattern, case_sensitive).expect("valid literal mask");
                prop_assert!(!mask.is_match(&name));
            }
        }
    }
}
