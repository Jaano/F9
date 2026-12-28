//! Streaming `FindFile`, document regex search/replace, and `CompareFolders`.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use f9_contracts::PanelEntry;
use f9_platform::list_mounted_volumes;
use memchr::{memchr, memchr_iter, memmem};
use regex::RegexBuilder;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::file_mask::{FileMask, FileMaskError, default_mask_groups};

const MAX_GREP_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum FindError {
    #[error("{0}")]
    Mask(#[from] FileMaskError),
    #[error("invalid hex sequence: {0}")]
    InvalidHex(String),
}

/// Parses hexadecimal byte sequences (`DE AD BE EF`, `deadbeef`, `0x4D 0x5A`).
pub fn parse_hex_bytes(raw: &str) -> Result<Vec<u8>, String> {
    let mut hex_digits = String::new();
    for token in raw.split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ':' | ';')) {
        if token.is_empty() {
            continue;
        }
        let body = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        if body.is_empty() {
            return Err(format!("incomplete hex token '{token}'"));
        }
        for ch in body.chars() {
            if !ch.is_ascii_hexdigit() {
                return Err(format!("invalid hex digit '{ch}'"));
            }
            hex_digits.push(ch);
        }
    }
    if hex_digits.is_empty() {
        return Err("empty hex sequence".to_owned());
    }
    if hex_digits.len() % 2 != 0 {
        return Err("hex sequence must contain an even number of digits".to_owned());
    }
    let mut out = Vec::with_capacity(hex_digits.len() / 2);
    for pair in hex_digits.as_bytes().chunks_exact(2) {
        let s = std::str::from_utf8(pair).unwrap_or("00");
        let byte = u8::from_str_radix(s, 16).map_err(|e| e.to_string())?;
        out.push(byte);
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchArea {
    #[default]
    FromCurrentFolder,
    CurrentFolderOnly,
    SelectedFolders,
    FromRootFolder,
    InPathFolders,
    InAllLocalDrives,
    InAllNonRemovableDrives,
}

impl SearchArea {
    pub const ALL: [Self; 7] = [
        Self::FromCurrentFolder,
        Self::CurrentFolderOnly,
        Self::SelectedFolders,
        Self::FromRootFolder,
        Self::InPathFolders,
        Self::InAllLocalDrives,
        Self::InAllNonRemovableDrives,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FromCurrentFolder => "This folder and its subfolders",
            Self::CurrentFolderOnly => "This folder only",
            Self::SelectedFolders => "Selected folders",
            Self::FromRootFolder => "Everything under /",
            Self::InPathFolders => "In PATH folders",
            Self::InAllLocalDrives => "All local volumes",
            Self::InAllNonRemovableDrives => "All fixed volumes",
        }
    }

    #[must_use]
    pub fn from_label(label: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|a| a.label() == label)
            .unwrap_or(Self::FromCurrentFolder)
    }
}

/// Resolves filesystem root directories for a local [`SearchArea`].
#[must_use]
pub fn resolve_search_roots(
    area: SearchArea,
    current_dir: &Path,
    selected_folders: &[PathBuf],
) -> Vec<PathBuf> {
    match area {
        SearchArea::FromCurrentFolder | SearchArea::CurrentFolderOnly => {
            vec![current_dir.to_path_buf()]
        }
        SearchArea::SelectedFolders => {
            let dirs: Vec<PathBuf> = selected_folders
                .iter()
                .filter(|p| p.is_dir())
                .cloned()
                .collect();
            if dirs.is_empty() {
                vec![current_dir.to_path_buf()]
            } else {
                dirs
            }
        }
        SearchArea::FromRootFolder => vec![PathBuf::from("/")],
        SearchArea::InPathFolders => {
            let mut seen = HashSet::new();
            let mut dirs = Vec::new();
            if let Some(path_var) = std::env::var_os("PATH") {
                for p in std::env::split_paths(&path_var) {
                    if p.is_dir() && seen.insert(p.clone()) {
                        dirs.push(p);
                    }
                }
            }
            dirs
        }
        SearchArea::InAllLocalDrives => {
            let mut roots = Vec::new();
            if let Ok(vols) = list_mounted_volumes() {
                for v in vols {
                    if is_virtual_mount(&v.mount_point, &v.fs_type) || is_network_fs(&v.fs_type) {
                        continue;
                    }
                    let p = PathBuf::from(&v.mount_point);
                    if p.is_dir() && !roots.contains(&p) {
                        roots.push(p);
                    }
                }
            }
            if roots.is_empty() {
                roots.push(PathBuf::from("/"));
            }
            roots
        }
        SearchArea::InAllNonRemovableDrives => {
            let mut roots = Vec::new();
            if let Ok(vols) = list_mounted_volumes() {
                for v in vols {
                    if is_virtual_mount(&v.mount_point, &v.fs_type) {
                        continue;
                    }
                    let is_external_local =
                        v.mount_point.starts_with("/Volumes/") && !is_network_fs(&v.fs_type);
                    if is_external_local {
                        continue;
                    }
                    let p = PathBuf::from(&v.mount_point);
                    if p.is_dir() && !roots.contains(&p) {
                        roots.push(p);
                    }
                }
            }
            if roots.is_empty() {
                roots.push(PathBuf::from("/"));
            }
            roots
        }
    }
}

fn is_virtual_mount(mount_point: &str, fs_type: &str) -> bool {
    matches!(fs_type, "devfs" | "autofs" | "nullfs" | "mtmfs")
        || mount_point == "/dev"
        || mount_point.starts_with("/System/Volumes/")
}

fn is_network_fs(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "smbfs" | "nfs" | "afpfs" | "webdav" | "ftp" | "cifs" | "macfuse" | "osxfuse"
    )
}

/// Compiled literal text or raw hex content matcher used during `FindFile` scans.
pub struct CompiledContentMatcher {
    kind: ContentMatcherKind,
}

impl std::fmt::Debug for CompiledContentMatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CompiledContentMatcher(..)")
    }
}

enum ContentMatcherKind {
    Hex(Box<memmem::Finder<'static>>),
    Text {
        needle: String,
        needle_lower: String,
        case_sensitive: bool,
        whole_words: bool,
        fast_sensitive: Option<Box<memmem::Finder<'static>>>,
        fast_nocase: Option<AhoCorasick>,
    },
}

impl CompiledContentMatcher {
    pub fn compile(
        needle: &str,
        case_sensitive: bool,
        whole_words: bool,
        search_hex: bool,
    ) -> Result<Option<Self>, FindError> {
        if needle.is_empty() {
            return Ok(None);
        }
        if search_hex {
            let bytes = parse_hex_bytes(needle).map_err(FindError::InvalidHex)?;
            return Ok(Some(Self {
                kind: ContentMatcherKind::Hex(Box::new(memmem::Finder::new(&bytes).into_owned())),
            }));
        }
        let fast_sensitive = if case_sensitive && !whole_words {
            Some(Box::new(
                memmem::Finder::new(needle.as_bytes()).into_owned(),
            ))
        } else {
            None
        };
        let fast_nocase = if !case_sensitive && !whole_words && needle.is_ascii() {
            AhoCorasickBuilder::new()
                .ascii_case_insensitive(true)
                .build([needle.as_bytes()])
                .ok()
        } else {
            None
        };
        Ok(Some(Self {
            kind: ContentMatcherKind::Text {
                needle: needle.to_owned(),
                needle_lower: needle.to_lowercase(),
                case_sensitive,
                whole_words,
                fast_sensitive,
                fast_nocase,
            },
        }))
    }

    /// Returns 1-based line number (or `Some(1)` for hex) when `haystack` matches.
    #[must_use]
    pub fn matches_bytes(&self, haystack: &[u8]) -> Option<usize> {
        match &self.kind {
            ContentMatcherKind::Hex(finder) => finder.find(haystack).map(|_| 1),
            ContentMatcherKind::Text {
                needle,
                needle_lower,
                case_sensitive,
                whole_words,
                fast_sensitive,
                fast_nocase,
            } => {
                let decoded = decode_bytes_for_text(haystack)?;
                let text = decoded.as_ref();
                if let Some(finder) = fast_sensitive {
                    let pos = finder.find(text.as_bytes())?;
                    return Some(memchr_iter(b'\n', &text.as_bytes()[..pos]).count() + 1);
                }
                if let Some(ac) = fast_nocase {
                    let pos = ac.find(text.as_bytes())?.start();
                    return Some(memchr_iter(b'\n', &text.as_bytes()[..pos]).count() + 1);
                }
                let match_byte =
                    find_text_literal(text, needle, needle_lower, *case_sensitive, *whole_words)?;
                Some(memchr_iter(b'\n', &text.as_bytes()[..match_byte]).count() + 1)
            }
        }
    }

    #[must_use]
    pub fn matches_file(&self, path: &Path) -> Option<usize> {
        let mut file = File::open(path).ok()?;
        let cap = file
            .metadata()
            .map_or(0, |m| usize::try_from(m.len()).unwrap_or(MAX_GREP_BYTES))
            .min(MAX_GREP_BYTES);
        let mut buf = Vec::with_capacity(cap);
        let mut limited = file.by_ref().take(MAX_GREP_BYTES as u64);
        limited.read_to_end(&mut buf).ok()?;
        self.matches_bytes(&buf)
    }
}

fn decode_bytes_for_text(bytes: &[u8]) -> Option<Cow<'_, str>> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let (cow, _, _) = encoding_rs::UTF_8.decode(&bytes[3..]);
        return Some(cow);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(&bytes[2..]);
        return Some(cow);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(&bytes[2..]);
        return Some(cow);
    }
    let probe_len = bytes.len().min(4096);
    if memchr(0, &bytes[..probe_len]).is_some() {
        return None;
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Some(Cow::Borrowed(s));
    }
    let (cow, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
    Some(cow)
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn check_whole_word(text: &str, start: usize, end: usize) -> bool {
    let left_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !is_word_char(c));
    let right_ok = text[end..].chars().next().is_none_or(|c| !is_word_char(c));
    left_ok && right_ok
}

fn find_text_literal(
    text: &str,
    needle: &str,
    needle_lower: &str,
    case_sensitive: bool,
    whole_words: bool,
) -> Option<usize> {
    if case_sensitive {
        let mut offset = 0;
        while offset <= text.len() {
            let rel = text[offset..].find(needle)?;
            let start = offset + rel;
            let end = start + needle.len();
            if !whole_words || check_whole_word(text, start, end) {
                return Some(start);
            }
            offset = text[start..]
                .char_indices()
                .nth(1)
                .map_or(text.len() + 1, |(i, _)| start + i);
        }
        return None;
    }

    if text.is_ascii() && needle.is_ascii() {
        let lower_text = text.to_ascii_lowercase();
        let lower_needle = needle.to_ascii_lowercase();
        let mut offset = 0;
        while offset <= lower_text.len() {
            let rel = lower_text[offset..].find(&lower_needle)?;
            let start = offset + rel;
            let end = start + lower_needle.len();
            if !whole_words || check_whole_word(text, start, end) {
                return Some(start);
            }
            offset = start + 1;
        }
        return None;
    }

    let lower_text = text.to_lowercase();
    let mut offset = 0;
    while offset <= lower_text.len() {
        let rel = lower_text[offset..].find(needle_lower)?;
        let start = offset + rel;
        let end = start + needle_lower.len();
        if !whole_words || check_whole_word(&lower_text, start, end) {
            return Some(start.min(text.len()));
        }
        offset = lower_text[start..]
            .char_indices()
            .nth(1)
            .map_or(lower_text.len() + 1, |(i, _)| start + i);
    }
    None
}

/// Optional macOS Spotlight (`MDQuery`) accelerator injected by `f9-ffi`.
pub trait SpotlightProvider: Send + Sync {
    fn search(&self, root: &Path, mask_pattern: &str, max_results: usize) -> Option<Vec<PathBuf>>;
}

/// Optional archive-member scanner injected by `f9-ffi` (`f9-mod-arc`) to preserve workspace DAG.
pub trait ArchiveSearchProvider: Send + Sync {
    fn is_supported_archive(&self, path: &Path) -> bool;

    #[allow(clippy::too_many_arguments)]
    fn scan_archive(
        &self,
        archive_path: &Path,
        mask: &FileMask,
        content: Option<&CompiledContentMatcher>,
        search_folders: bool,
        remaining_budget: usize,
        cancel: &CancellationToken,
        on_hit: &mut dyn FnMut(FindHit),
    );
}

/// Streaming callback receiving hits and live scan status from [`find_files_streaming`].
pub trait FindProgressObserver: Send + Sync {
    fn on_hit(&self, hit: FindHit);
    fn on_status(&self, location: &str, scan_progress_pct: Option<u8>);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindCompletionStatus {
    Completed,
    Stopped,
    Truncated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindHitLocation {
    Local(PathBuf),
    ArchiveMember {
        archive_path: PathBuf,
        inner_path: String,
    },
    Remote {
        panel_title: String,
        remote_dir: String,
        name: String,
    },
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindQuery {
    pub root: PathBuf,
    pub roots: Vec<PathBuf>,
    pub search_area: SearchArea,
    pub file_mask: String,
    pub named_groups: BTreeMap<String, String>,
    pub case_sensitive_mask: bool,
    pub content_needle: Option<String>,
    pub case_sensitive_content: bool,
    pub whole_words: bool,
    pub search_hex: bool,
    pub search_archives: bool,
    pub search_folders: bool,
    pub follow_symlinks: bool,
    pub include_hidden: bool,
    pub max_depth: Option<usize>,
    pub max_results: usize,
    pub use_spotlight: bool,
}

impl FindQuery {
    #[must_use]
    pub fn new(root: PathBuf, file_mask: impl Into<String>) -> Self {
        Self {
            root,
            roots: Vec::new(),
            search_area: SearchArea::FromCurrentFolder,
            file_mask: file_mask.into(),
            named_groups: default_mask_groups(),
            case_sensitive_mask: false,
            content_needle: None,
            case_sensitive_content: false,
            whole_words: false,
            search_hex: false,
            search_archives: false,
            search_folders: true,
            follow_symlinks: false,
            include_hidden: true,
            max_depth: None,
            max_results: 10_000,
            use_spotlight: true,
        }
    }

    #[must_use]
    pub fn effective_roots(&self) -> Vec<PathBuf> {
        if self.roots.is_empty() {
            vec![self.root.clone()]
        } else {
            self.roots.clone()
        }
    }

    #[must_use]
    pub const fn effective_max_depth(&self) -> Option<usize> {
        if matches!(self.search_area, SearchArea::CurrentFolderOnly) {
            Some(0)
        } else {
            self.max_depth
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindHit {
    pub path: PathBuf,
    pub dir_label: String,
    pub name: String,
    pub size: u64,
    pub mtime_sec: i64,
    pub mode: u32,
    pub is_dir: bool,
    pub matched_line: Option<usize>,
    pub location: FindHitLocation,
}

impl FindHit {
    #[must_use]
    pub fn from_local_path(
        path: PathBuf,
        meta: &fs::Metadata,
        matched_line: Option<usize>,
    ) -> Self {
        let dir_label = path
            .parent()
            .map_or_else(|| "/".to_owned(), |p| p.display().to_string());
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        Self {
            location: FindHitLocation::Local(path.clone()),
            path,
            dir_label,
            name,
            size: meta.len(),
            mtime_sec: meta.mtime(),
            mode: meta.mode(),
            is_dir: meta.is_dir(),
            matched_line,
        }
    }
}

/// Validates and runs a synchronous `FindFile` query, returning all collected hits.
pub fn find_files(
    query: &FindQuery,
    spotlight: Option<&dyn SpotlightProvider>,
    cancel: &CancellationToken,
) -> Result<Vec<FindHit>, FileMaskError> {
    struct VecCollector(std::sync::Mutex<Vec<FindHit>>);
    impl FindProgressObserver for VecCollector {
        fn on_hit(&self, hit: FindHit) {
            if let Ok(mut g) = self.0.lock() {
                g.push(hit);
            }
        }
        fn on_status(&self, _location: &str, _scan_progress_pct: Option<u8>) {}
    }

    let collector = VecCollector(std::sync::Mutex::new(Vec::new()));
    match find_files_streaming(query, spotlight, None, &collector, cancel) {
        Ok(_) => Ok(collector.0.into_inner().unwrap_or_default()),
        Err(FindError::Mask(err)) => Err(err),
        Err(FindError::InvalidHex(msg)) => Err(FileMaskError::InvalidRegex {
            pattern: query.content_needle.clone().unwrap_or_default(),
            message: msg,
        }),
    }
}

/// Validates query criteria up front so dialogs can report mask/regex/hex errors before opening results.
pub fn validate_find_query(query: &FindQuery) -> Result<(), FindError> {
    let _ = FileMask::parse_with_groups(
        &query.file_mask,
        query.case_sensitive_mask,
        &query.named_groups,
    )?;
    if let Some(needle) = query.content_needle.as_deref().filter(|s| !s.is_empty()) {
        let _ = CompiledContentMatcher::compile(
            needle,
            query.case_sensitive_content,
            query.whole_words,
            query.search_hex,
        )?;
    }
    Ok(())
}

struct EmitState {
    seen_paths: HashSet<PathBuf>,
    hit_count: usize,
}

fn is_path_already_seen(state: &Mutex<EmitState>, key: &Path) -> bool {
    state
        .lock()
        .is_ok_and(|guard| guard.seen_paths.contains(key))
}

fn is_budget_exhausted(state: &Mutex<EmitState>, max_results: usize) -> bool {
    state
        .lock()
        .is_ok_and(|guard| guard.hit_count >= max_results)
}

fn remaining_budget(state: &Mutex<EmitState>, max_results: usize) -> usize {
    state
        .lock()
        .map_or(0, |guard| max_results.saturating_sub(guard.hit_count))
}

fn try_emit_local_hit(
    state: &Mutex<EmitState>,
    key: PathBuf,
    hit: FindHit,
    max_results: usize,
    observer: &dyn FindProgressObserver,
) -> bool {
    let should_emit = {
        let Ok(mut guard) = state.lock() else {
            return false;
        };
        if guard.hit_count >= max_results {
            return false;
        }
        if !guard.seen_paths.insert(key) {
            return false;
        }
        guard.hit_count += 1;
        true
    };
    if should_emit {
        observer.on_hit(hit);
    }
    should_emit
}

fn try_emit_unindexed_hit(
    state: &Mutex<EmitState>,
    hit: FindHit,
    max_results: usize,
    observer: &dyn FindProgressObserver,
) -> bool {
    let should_emit = {
        let Ok(mut guard) = state.lock() else {
            return false;
        };
        if guard.hit_count >= max_results {
            return false;
        }
        guard.hit_count += 1;
        true
    };
    if should_emit {
        observer.on_hit(hit);
    }
    should_emit
}

/// Executes a streaming `FindFile` search across configured roots, running direct search
/// immediately and querying Spotlight in parallel for eligible local searches.
#[allow(clippy::too_many_lines)]
pub fn find_files_streaming(
    query: &FindQuery,
    spotlight: Option<&dyn SpotlightProvider>,
    archive_provider: Option<&dyn ArchiveSearchProvider>,
    observer: &dyn FindProgressObserver,
    cancel: &CancellationToken,
) -> Result<FindCompletionStatus, FindError> {
    let mask = FileMask::parse_with_groups(
        &query.file_mask,
        query.case_sensitive_mask,
        &query.named_groups,
    )?;
    let content = match query.content_needle.as_deref().filter(|s| !s.is_empty()) {
        Some(needle) => CompiledContentMatcher::compile(
            needle,
            query.case_sensitive_content,
            query.whole_words,
            query.search_hex,
        )?,
        None => None,
    };

    let roots = query.effective_roots();
    let max_depth = query.effective_max_depth();
    let emit_state = Mutex::new(EmitState {
        seen_paths: HashSet::new(),
        hit_count: 0,
    });
    let direct_done = AtomicBool::new(false);

    let spotlight_eligible = query.use_spotlight && max_depth.is_none();
    let run_direct = || {
        let mut visited_dirs: HashSet<(u64, u64)> = HashSet::new();
        for root in &roots {
            if cancel.is_cancelled() || is_budget_exhausted(&emit_state, query.max_results) {
                break;
            }
            if let Ok(meta) = fs::metadata(root) {
                visited_dirs.insert((meta.dev(), meta.ino()));
            }
            walk_recursive_streaming(
                root,
                0,
                max_depth,
                &mask,
                content.as_ref(),
                query,
                archive_provider,
                observer,
                cancel,
                &emit_state,
                &mut visited_dirs,
            );
        }
        direct_done.store(true, Ordering::Release);
    };

    if let (true, Some(provider)) = (spotlight_eligible, spotlight) {
        std::thread::scope(|scope| {
            let emit_ref = &emit_state;
            let mask_ref = &mask;
            let content_ref = content.as_ref();
            let roots_ref = &roots;
            let done_ref = &direct_done;
            scope.spawn(move || {
                for root in roots_ref {
                    if cancel.is_cancelled()
                        || done_ref.load(Ordering::Acquire)
                        || is_budget_exhausted(emit_ref, query.max_results)
                    {
                        break;
                    }
                    let canonical_root = normalize_dedup_key(root);
                    if let Some(candidates) =
                        provider.search(root, &query.file_mask, query.max_results)
                    {
                        for path in candidates {
                            if cancel.is_cancelled()
                                || done_ref.load(Ordering::Acquire)
                                || is_budget_exhausted(emit_ref, query.max_results)
                            {
                                break;
                            }
                            let key = normalize_dedup_key(&path);
                            if !path.starts_with(root) && !key.starts_with(&canonical_root) {
                                continue;
                            }
                            if !query.include_hidden
                                && (is_hidden_relative(&path, root)
                                    || is_hidden_relative(&key, &canonical_root))
                            {
                                continue;
                            }
                            if is_path_already_seen(emit_ref, &key) {
                                continue;
                            }
                            if let Some(hit) = evaluate_local_candidate(
                                &path,
                                mask_ref,
                                content_ref,
                                query.search_folders,
                                query.follow_symlinks,
                            ) {
                                let _ = try_emit_local_hit(
                                    emit_ref,
                                    key,
                                    hit,
                                    query.max_results,
                                    observer,
                                );
                            }
                        }
                    }
                }
            });
            run_direct();
        });
    } else {
        run_direct();
    }

    let hit_count = emit_state.lock().map_or(0, |g| g.hit_count);
    if cancel.is_cancelled() {
        Ok(FindCompletionStatus::Stopped)
    } else if hit_count >= query.max_results {
        Ok(FindCompletionStatus::Truncated)
    } else {
        Ok(FindCompletionStatus::Completed)
    }
}

fn is_hidden_relative(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|rel| {
        rel.components().any(|c| {
            c.as_os_str()
                .to_str()
                .is_some_and(|s| s.starts_with('.') && s != "." && s != "..")
        })
    })
}

fn normalize_dedup_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn walk_recursive_streaming(
    dir: &Path,
    depth: usize,
    max_depth: Option<usize>,
    mask: &FileMask,
    content: Option<&CompiledContentMatcher>,
    query: &FindQuery,
    archive_provider: Option<&dyn ArchiveSearchProvider>,
    observer: &dyn FindProgressObserver,
    cancel: &CancellationToken,
    emit_state: &Mutex<EmitState>,
    visited_dirs: &mut HashSet<(u64, u64)>,
) {
    if cancel.is_cancelled() || is_budget_exhausted(emit_state, query.max_results) {
        return;
    }
    if let Some(max_d) = max_depth {
        if depth > max_d {
            return;
        }
    }
    observer.on_status(&dir.display().to_string(), None);

    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
    children.sort();
    let total = children.len();

    for (idx, path) in children.into_iter().enumerate() {
        if cancel.is_cancelled() || is_budget_exhausted(emit_state, query.max_results) {
            return;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if !query.include_hidden && name.starts_with('.') {
            continue;
        }

        if content.is_some() && total > 0 && idx % 16 == 0 {
            let pct = u8::try_from(((idx + 1) * 100) / total).unwrap_or(100);
            observer.on_status(&path.display().to_string(), Some(pct));
        }

        let key = normalize_dedup_key(&path);
        if !is_path_already_seen(emit_state, &key) {
            if let Some(hit) = evaluate_local_candidate(
                &path,
                mask,
                content,
                query.search_folders,
                query.follow_symlinks,
            ) {
                let _ = try_emit_local_hit(emit_state, key, hit, query.max_results, observer);
                if is_budget_exhausted(emit_state, query.max_results) {
                    return;
                }
            }
        }

        let Ok(sym_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let is_symlink = sym_meta.file_type().is_symlink();

        if query.search_archives && !sym_meta.is_dir() && (!is_symlink || query.follow_symlinks) {
            if let Some(arc) = archive_provider {
                if arc.is_supported_archive(&path) {
                    let remaining = remaining_budget(emit_state, query.max_results);
                    if remaining > 0 {
                        observer.on_status(&path.display().to_string(), None);
                        arc.scan_archive(
                            &path,
                            mask,
                            content,
                            query.search_folders,
                            remaining,
                            cancel,
                            &mut |hit| {
                                let _ = try_emit_unindexed_hit(
                                    emit_state,
                                    hit,
                                    query.max_results,
                                    observer,
                                );
                            },
                        );
                    }
                }
            }
        }

        let descend_meta = if sym_meta.is_dir() && !is_symlink {
            Some(sym_meta)
        } else if is_symlink && query.follow_symlinks {
            fs::metadata(&path).ok().filter(fs::Metadata::is_dir)
        } else {
            None
        };

        if let Some(dir_meta) = descend_meta {
            let dev_ino = (dir_meta.dev(), dir_meta.ino());
            if visited_dirs.insert(dev_ino) {
                walk_recursive_streaming(
                    &path,
                    depth + 1,
                    max_depth,
                    mask,
                    content,
                    query,
                    archive_provider,
                    observer,
                    cancel,
                    emit_state,
                    visited_dirs,
                );
            }
        }
    }
}

fn evaluate_local_candidate(
    path: &Path,
    mask: &FileMask,
    content: Option<&CompiledContentMatcher>,
    search_folders: bool,
    follow_symlinks: bool,
) -> Option<FindHit> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if !mask.is_match(name) {
        return None;
    }
    let meta = if follow_symlinks {
        fs::metadata(path)
            .or_else(|_| fs::symlink_metadata(path))
            .ok()?
    } else {
        fs::symlink_metadata(path).ok()?
    };
    let is_dir = meta.is_dir();

    if let Some(matcher) = content {
        if is_dir {
            return None;
        }
        let line = matcher.matches_file(path)?;
        return Some(FindHit::from_local_path(
            path.to_path_buf(),
            &meta,
            Some(line),
        ));
    }
    if is_dir && !search_folders {
        return None;
    }
    Some(FindHit::from_local_path(path.to_path_buf(), &meta, None))
}

/// Fast byte-level literal grep returning the 1-based matching line number.
#[must_use]
pub fn grep_bytes_line(haystack: &[u8], needle: &str, case_sensitive: bool) -> Option<usize> {
    let compiled = CompiledContentMatcher::compile(needle, case_sensitive, false, false).ok()??;
    compiled.matches_bytes(haystack)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSearchQuery {
    pub pattern: String,
    pub replacement: Option<String>,
    pub case_sensitive: bool,
    pub use_regex: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSearchMatch {
    pub start_byte: usize,
    pub end_byte: usize,
    pub wrapped: bool,
    pub expanded_replacement: Option<String>,
}

/// Searches `text` forward or backward from `cursor_byte` with wraparound, supporting regex capture expansion.
pub fn search_document_text(
    text: &str,
    cursor_byte: usize,
    query: &DocumentSearchQuery,
    forward: bool,
) -> Result<Option<DocumentSearchMatch>, String> {
    if query.pattern.is_empty() {
        return Ok(None);
    }
    let cur = clamp_char_boundary(text, cursor_byte);

    if query.use_regex {
        let re = RegexBuilder::new(&query.pattern)
            .case_insensitive(!query.case_sensitive)
            .multi_line(true)
            .build()
            .map_err(|e| e.to_string())?;
        return Ok(search_regex_with_wrap(
            text,
            cur,
            &re,
            query.replacement.as_deref(),
            forward,
        ));
    }

    Ok(search_literal_with_wrap(
        text,
        cur,
        &query.pattern,
        query.replacement.as_deref(),
        query.case_sensitive,
        forward,
    ))
}

fn clamp_char_boundary(text: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn next_char_boundary(text: &str, byte_idx: usize) -> usize {
    if byte_idx >= text.len() {
        text.len()
    } else {
        text[byte_idx..]
            .char_indices()
            .nth(1)
            .map_or(text.len(), |(i, _)| byte_idx + i)
    }
}

fn search_regex_with_wrap(
    text: &str,
    cur: usize,
    re: &regex::Regex,
    replacement: Option<&str>,
    forward: bool,
) -> Option<DocumentSearchMatch> {
    let expand = |caps: &regex::Captures<'_>| -> Option<String> {
        replacement.map(|rep| {
            let mut out = String::new();
            caps.expand(rep, &mut out);
            out
        })
    };

    if forward {
        let start = if cur < text.len() {
            next_char_boundary(text, cur)
        } else {
            0
        };
        if let Some(caps) = re.captures_at(text, start) {
            let m = caps.get(0)?;
            return Some(DocumentSearchMatch {
                start_byte: m.start(),
                end_byte: m.end(),
                wrapped: false,
                expanded_replacement: expand(&caps),
            });
        }
        let caps = re.captures_at(text, 0)?;
        let m = caps.get(0)?;
        return Some(DocumentSearchMatch {
            start_byte: m.start(),
            end_byte: m.end(),
            wrapped: true,
            expanded_replacement: expand(&caps),
        });
    }

    let mut before: Option<(usize, usize, Option<String>)> = None;
    let mut last_overall: Option<(usize, usize, Option<String>)> = None;
    for caps in re.captures_iter(text) {
        let Some(m) = caps.get(0) else {
            continue;
        };
        let rep = expand(&caps);
        if m.start() < cur {
            before = Some((m.start(), m.end(), rep.clone()));
        }
        last_overall = Some((m.start(), m.end(), rep));
    }
    if let Some((start_byte, end_byte, expanded_replacement)) = before {
        return Some(DocumentSearchMatch {
            start_byte,
            end_byte,
            wrapped: false,
            expanded_replacement,
        });
    }
    last_overall.map(
        |(start_byte, end_byte, expanded_replacement)| DocumentSearchMatch {
            start_byte,
            end_byte,
            wrapped: true,
            expanded_replacement,
        },
    )
}

fn search_literal_with_wrap(
    text: &str,
    cur: usize,
    pattern: &str,
    replacement: Option<&str>,
    case_sensitive: bool,
    forward: bool,
) -> Option<DocumentSearchMatch> {
    let make_match = |start_byte: usize, end_byte: usize, wrapped: bool| DocumentSearchMatch {
        start_byte,
        end_byte,
        wrapped,
        expanded_replacement: replacement.map(str::to_owned),
    };

    if case_sensitive {
        if forward {
            let start = if cur < text.len() {
                next_char_boundary(text, cur)
            } else {
                0
            };
            if let Some(rel) = text[start..].find(pattern) {
                let s = start + rel;
                return Some(make_match(s, s + pattern.len(), false));
            }
            let s = text.find(pattern)?;
            return Some(make_match(s, s + pattern.len(), true));
        }
        if let Some(s) = text[..cur].rfind(pattern) {
            return Some(make_match(s, s + pattern.len(), false));
        }
        let s = text.rfind(pattern)?;
        return Some(make_match(s, s + pattern.len(), true));
    }

    // Use escaped case-insensitive regex to preserve exact UTF-8 byte offsets for Unicode folding.
    let escaped = regex::escape(pattern);
    let re = RegexBuilder::new(&escaped)
        .case_insensitive(true)
        .build()
        .ok()?;
    let m = search_regex_with_wrap(text, cur, &re, None, forward)?;
    Some(DocumentSearchMatch {
        expanded_replacement: replacement.map(str::to_owned),
        ..m
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompareOptions {
    pub compare_size: bool,
    pub compare_mtime: bool,
    pub ignore_directories: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            compare_size: true,
            compare_mtime: true,
            ignore_directories: true,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FolderCompareResult {
    pub left_select: Vec<String>,
    pub right_select: Vec<String>,
    pub identical_count: usize,
}

#[must_use]
pub fn compare_folders(
    left: &[PanelEntry],
    right: &[PanelEntry],
    options: CompareOptions,
) -> FolderCompareResult {
    let filter_entry =
        |e: &&PanelEntry| e.name != ".." && !(options.ignore_directories && e.is_dir);
    let left_map: BTreeMap<&str, &PanelEntry> = left
        .iter()
        .filter(filter_entry)
        .map(|e| (e.name.as_str(), e))
        .collect();
    let right_map: BTreeMap<&str, &PanelEntry> = right
        .iter()
        .filter(filter_entry)
        .map(|e| (e.name.as_str(), e))
        .collect();

    let mut result = FolderCompareResult::default();

    for (name, l_entry) in &left_map {
        match right_map.get(name) {
            None => result.left_select.push((*name).to_owned()),
            Some(r_entry) => {
                let size_diff = options.compare_size && l_entry.size != r_entry.size;
                let time_cmp = if options.compare_mtime {
                    l_entry.mtime_sec.cmp(&r_entry.mtime_sec)
                } else {
                    std::cmp::Ordering::Equal
                };
                if !size_diff && time_cmp == std::cmp::Ordering::Equal {
                    result.identical_count += 1;
                } else if time_cmp == std::cmp::Ordering::Greater {
                    result.left_select.push((*name).to_owned());
                } else if time_cmp == std::cmp::Ordering::Less {
                    result.right_select.push((*name).to_owned());
                } else {
                    result.left_select.push((*name).to_owned());
                    result.right_select.push((*name).to_owned());
                }
            }
        }
    }

    for name in right_map.keys() {
        if !left_map.contains_key(name) {
            result.right_select.push((*name).to_owned());
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::Mutex;

    use super::*;

    struct PartialSpotlight {
        paths: Vec<PathBuf>,
        finished: std::sync::Arc<AtomicBool>,
    }
    impl SpotlightProvider for PartialSpotlight {
        fn search(
            &self,
            _root: &Path,
            _mask_pattern: &str,
            _max_results: usize,
        ) -> Option<Vec<PathBuf>> {
            let out = self.paths.clone();
            self.finished.store(true, Ordering::Release);
            Some(out)
        }
    }

    struct CaptureObserver {
        hits: Mutex<Vec<FindHit>>,
        statuses: Mutex<Vec<String>>,
        index_finished: Option<std::sync::Arc<AtomicBool>>,
        status_after_index: AtomicBool,
    }
    impl CaptureObserver {
        fn new(index_finished: Option<std::sync::Arc<AtomicBool>>) -> Self {
            Self {
                hits: Mutex::new(Vec::new()),
                statuses: Mutex::new(Vec::new()),
                index_finished,
                status_after_index: AtomicBool::new(false),
            }
        }
    }
    impl FindProgressObserver for CaptureObserver {
        fn on_hit(&self, hit: FindHit) {
            self.hits.lock().expect("lock").push(hit);
        }
        fn on_status(&self, location: &str, _scan_progress_pct: Option<u8>) {
            if self
                .index_finished
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire))
            {
                self.status_after_index.store(true, Ordering::Release);
            }
            self.statuses
                .lock()
                .expect("lock")
                .push(location.to_owned());
        }
    }

    #[test]
    fn find_files_matches_mask_content_hex_whole_word_symlinks_and_spotlight_parity() {
        let root = std::env::temp_dir().join(format!("f9-find-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sub")).expect("mkdir");
        fs::write(root.join("a.rs"), "fn main() { println!(\"hello f9\"); }\n").expect("write a");
        fs::write(
            root.join("sub/b.rs"),
            "fn helper() { let helloworld = 1; }\n",
        )
        .expect("write b");
        fs::write(root.join("notes.txt"), "hello f9\n").expect("write notes");
        fs::write(root.join("blob.bin"), [0x00, 0xDE, 0xAD, 0xBE, 0xEF, 0x00]).expect("write bin");
        let _ = symlink(&root, root.join("sub/loop_link"));

        let mut q = FindQuery::new(root.clone(), "*.rs");
        q.use_spotlight = false;
        q.content_needle = Some("HELLO".to_owned());
        q.whole_words = true;
        let token = CancellationToken::new();

        let hits = find_files(&q, None, &token).expect("whole word find");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.ends_with("a.rs"));
        assert_eq!(hits[0].matched_line, Some(1));

        let mut q_hex = FindQuery::new(root.clone(), "*");
        q_hex.use_spotlight = false;
        q_hex.search_hex = true;
        q_hex.content_needle = Some("DE AD BE EF".to_owned());
        let hex_hits = find_files(&q_hex, None, &token).expect("hex find");
        assert_eq!(hex_hits.len(), 1);
        assert!(hex_hits[0].path.ends_with("blob.bin"));
        assert!(parse_hex_bytes("ZZ").is_err());
        assert!(parse_hex_bytes("ABC").is_err());

        let mut q_sym = FindQuery::new(root.clone(), "*.rs");
        q_sym.use_spotlight = false;
        q_sym.follow_symlinks = true;
        let sym_hits = find_files(&q_sym, None, &token).expect("symlink cycle safe");
        assert_eq!(sym_hits.len(), 2);

        let mut q_no_dirs = FindQuery::new(root.clone(), "*");
        q_no_dirs.use_spotlight = false;
        q_no_dirs.search_folders = false;
        q_no_dirs.search_area = SearchArea::CurrentFolderOnly;
        let no_dir_hits = find_files(&q_no_dirs, None, &token).expect("no dirs");
        assert!(no_dir_hits.iter().all(|h| !h.is_dir));

        let mut q_spot = FindQuery::new(root.clone(), "*.rs,*.txt");
        q_spot.search_folders = false;
        q_spot.use_spotlight = true;
        let deleted_ghost = root.join("deleted_ghost.rs");
        let idx_done = std::sync::Arc::new(AtomicBool::new(false));
        let spot_provider = PartialSpotlight {
            paths: vec![
                deleted_ghost.clone(),
                root.join("a.rs"),
                root.join("blob.bin"),
            ],
            finished: std::sync::Arc::clone(&idx_done),
        };
        let obs_spot = CaptureObserver::new(Some(std::sync::Arc::clone(&idx_done)));
        let status_spot =
            find_files_streaming(&q_spot, Some(&spot_provider), None, &obs_spot, &token)
                .expect("spotlight streaming");
        assert_eq!(status_spot, FindCompletionStatus::Completed);
        assert!(!obs_spot.statuses.lock().expect("statuses").is_empty());
        let mut spot_paths: Vec<PathBuf> = obs_spot
            .hits
            .into_inner()
            .unwrap()
            .into_iter()
            .map(|h| fs::canonicalize(&h.path).unwrap_or(h.path))
            .collect();
        spot_paths.sort();
        assert!(!spot_paths.iter().any(|p| p.ends_with("deleted_ghost.rs")));

        q_spot.use_spotlight = false;
        let obs_walk = CaptureObserver::new(None);
        let _ =
            find_files_streaming(&q_spot, None, None, &obs_walk, &token).expect("walk streaming");
        let mut walk_paths: Vec<PathBuf> = obs_walk
            .hits
            .into_inner()
            .unwrap()
            .into_iter()
            .map(|h| fs::canonicalize(&h.path).unwrap_or(h.path))
            .collect();
        walk_paths.sort();
        assert_eq!(spot_paths, walk_paths);
        assert_eq!(spot_paths.len(), 3);

        token.cancel();
        let empty = find_files(&q, None, &token).expect("cancelled find");
        assert!(empty.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn document_search_supports_regex_captures_and_bidirectional_wraparound() {
        let text = "alpha-10\nbeta-20\nalpha-30\n";
        let q = DocumentSearchQuery {
            pattern: r"(alpha)-(\d+)".to_owned(),
            replacement: Some("${1}_[$2]".to_owned()),
            case_sensitive: true,
            use_regex: true,
        };
        let m1 = search_document_text(text, 0, &q, true)
            .expect("regex ok")
            .expect("match 1");
        assert_eq!(&text[m1.start_byte..m1.end_byte], "alpha-30");
        assert!(!m1.wrapped);
        assert_eq!(m1.expanded_replacement.as_deref(), Some("alpha_[30]"));

        let m2 = search_document_text(text, m1.start_byte, &q, true)
            .expect("regex wrap")
            .expect("match wrap");
        assert_eq!(&text[m2.start_byte..m2.end_byte], "alpha-10");
        assert!(m2.wrapped);

        let mb1 = search_document_text(text, m2.start_byte, &q, false)
            .expect("regex back wrap")
            .expect("match back");
        assert_eq!(&text[mb1.start_byte..mb1.end_byte], "alpha-30");
        assert!(mb1.wrapped);

        let mb2 = search_document_text(text, mb1.start_byte, &q, false)
            .expect("regex back")
            .expect("match back 2");
        assert_eq!(&text[mb2.start_byte..mb2.end_byte], "alpha-10");
        assert!(!mb2.wrapped);

        let bad = DocumentSearchQuery {
            pattern: "[unclosed".to_owned(),
            replacement: None,
            case_sensitive: false,
            use_regex: true,
        };
        assert!(search_document_text(text, 0, &bad, true).is_err());
    }

    #[test]
    fn compare_folders_selects_unique_newer_and_size_mismatched_items() {
        let left = vec![
            PanelEntry {
                name: "same.txt".into(),
                size: 10,
                mtime_sec: 100,
                ..PanelEntry::default()
            },
            PanelEntry {
                name: "only_left.txt".into(),
                size: 5,
                mtime_sec: 100,
                ..PanelEntry::default()
            },
            PanelEntry {
                name: "newer.txt".into(),
                size: 12,
                mtime_sec: 200,
                ..PanelEntry::default()
            },
        ];
        let right = vec![
            PanelEntry {
                name: "same.txt".into(),
                size: 10,
                mtime_sec: 100,
                ..PanelEntry::default()
            },
            PanelEntry {
                name: "only_right.txt".into(),
                size: 5,
                mtime_sec: 100,
                ..PanelEntry::default()
            },
            PanelEntry {
                name: "newer.txt".into(),
                size: 12,
                mtime_sec: 150,
                ..PanelEntry::default()
            },
        ];

        let cmp = compare_folders(&left, &right, CompareOptions::default());
        assert_eq!(cmp.identical_count, 1);
        assert_eq!(cmp.left_select, vec!["newer.txt", "only_left.txt"]);
        assert_eq!(cmp.right_select, vec!["only_right.txt"]);
    }
}
