use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use f9_contracts::{
    CopyCapabilities, LinkCapabilities, PanelCapabilities, PanelEntry, PanelError, PanelInfo,
    PanelResult, PanelSession, TransferObserver,
};
use f9_core::{
    ArchiveSearchProvider, CompiledContentMatcher, FileMask, FindCompletionStatus, FindHit,
    FindHitLocation, FindProgressObserver, FindQuery,
};
use f9_mod_arc::{ArchiveFormat, codec_for_format};
use f9_mod_netfs::NetFsSession;
use f9_tui::{FindResultItem, FindResultsStatus};
use tokio_util::sync::CancellationToken;

use crate::background::StopWhenCancelled;
use crate::staging::Staging;

static FIND_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Bridges `f9-mod-arc` codecs into `f9-core`'s streaming Find File engine.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct F9ArchiveSearchProvider;

impl ArchiveSearchProvider for F9ArchiveSearchProvider {
    fn is_supported_archive(&self, path: &Path) -> bool {
        ArchiveFormat::detect_from_path(path).is_some()
    }

    fn scan_archive(
        &self,
        archive_path: &Path,
        mask: &FileMask,
        content: Option<&CompiledContentMatcher>,
        search_folders: bool,
        remaining_budget: usize,
        cancel: &CancellationToken,
        on_hit: &mut dyn FnMut(FindHit),
    ) {
        let _ = search_archive_entries(
            archive_path,
            "",
            true,
            mask,
            content,
            search_folders,
            true,
            remaining_budget,
            cancel,
            None,
            on_hit,
        );
    }
}

/// Searches entries inside a single archive rooted at `internal_dir` (empty string for archive root).
/// Returns `true` when stopped early due to hitting `budget`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn search_archive_entries(
    archive_path: &Path,
    internal_dir: &str,
    recursive: bool,
    mask: &FileMask,
    content: Option<&CompiledContentMatcher>,
    search_folders: bool,
    include_hidden: bool,
    budget: usize,
    cancel: &CancellationToken,
    observer: Option<&dyn FindProgressObserver>,
    on_hit: &mut dyn FnMut(FindHit),
) -> bool {
    let Some(format) = ArchiveFormat::detect_from_path(archive_path) else {
        return false;
    };
    let codec = codec_for_format(format);
    let Ok(entries) = codec.list(archive_path) else {
        return false;
    };
    let prefix = internal_dir.trim_matches('/');
    let mut emitted = 0_usize;

    for entry in entries {
        if cancel.is_cancelled() {
            return false;
        }
        if emitted >= budget {
            return true;
        }
        let norm_path = entry.path.trim_matches('/');
        if norm_path.is_empty() {
            continue;
        }
        let rel_after_prefix = if prefix.is_empty() {
            norm_path
        } else if let Some(rest) = norm_path.strip_prefix(prefix) {
            let Some(rest) = rest.strip_prefix('/') else {
                continue;
            };
            rest
        } else {
            continue;
        };
        if !recursive && rel_after_prefix.contains('/') {
            continue;
        }
        let (parent_rel, basename) = match norm_path.rsplit_once('/') {
            Some((p, n)) => (p, n),
            None => ("", norm_path),
        };
        if !include_hidden && basename.starts_with('.') {
            continue;
        }
        if entry.is_dir {
            if !search_folders || content.is_some() {
                continue;
            }
            if !mask.is_match(basename) {
                continue;
            }
            let dir_label = format_archive_dir_label(archive_path, parent_rel);
            on_hit(FindHit {
                path: archive_path.join(norm_path),
                name: basename.to_owned(),
                dir_label,
                size: 0,
                mtime_sec: entry.mtime_sec,
                mode: entry.mode,
                is_dir: true,
                matched_line: None,
                location: FindHitLocation::ArchiveMember {
                    archive_path: archive_path.to_path_buf(),
                    inner_path: norm_path.to_owned(),
                },
            });
            emitted += 1;
            continue;
        }

        if !mask.is_match(basename) {
            continue;
        }
        let dir_label = format_archive_dir_label(archive_path, parent_rel);
        if let Some(obs) = observer {
            obs.on_status(&format!("{dir_label}/{basename}"), None);
        }

        let matched_line = if let Some(matcher) = content {
            let seq = FIND_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_dir =
                std::env::temp_dir().join(format!("f9-find-arc-{}-{seq}", std::process::id()));
            let _ = fs::create_dir_all(&tmp_dir);
            let extracted_ok = codec
                .extract(
                    archive_path,
                    std::slice::from_ref(&entry.path),
                    &tmp_dir,
                    None,
                )
                .is_ok();
            let result = if extracted_ok {
                let extracted_path = tmp_dir.join(norm_path);
                if extracted_path.is_file() {
                    matcher.matches_file(&extracted_path)
                } else {
                    None
                }
            } else {
                None
            };
            let _ = fs::remove_dir_all(&tmp_dir);
            let Some(line) = result else {
                continue;
            };
            Some(line)
        } else {
            None
        };

        on_hit(FindHit {
            path: archive_path.join(norm_path),
            name: basename.to_owned(),
            dir_label,
            size: entry.size,
            mtime_sec: entry.mtime_sec,
            mode: entry.mode,
            is_dir: false,
            matched_line,
            location: FindHitLocation::ArchiveMember {
                archive_path: archive_path.to_path_buf(),
                inner_path: norm_path.to_owned(),
            },
        });
        emitted += 1;
    }
    false
}

pub(crate) fn format_archive_dir_label(archive_path: &Path, internal_dir: &str) -> String {
    let trimmed = internal_dir.trim_matches('/');
    if trimmed.is_empty() {
        format!("{}:/", archive_path.display())
    } else {
        format!("{}:/{trimmed}", archive_path.display())
    }
}

/// Shared state polled by `F9Runtime::step_frame` while a background Find File thread runs.
#[derive(Debug)]
pub(crate) struct BackgroundFindState {
    pub new_hits: Vec<FindHit>,
    pub current_location: String,
    pub content_progress_pct: Option<u8>,
    pub finished: Option<FindCompletionStatus>,
}

#[derive(Debug)]
pub(crate) struct BackgroundFindShared {
    pub cancel: CancellationToken,
    pub state: Mutex<BackgroundFindState>,
}

impl BackgroundFindShared {
    pub(crate) fn new(initial_location: impl Into<String>) -> Self {
        Self {
            cancel: CancellationToken::new(),
            state: Mutex::new(BackgroundFindState {
                new_hits: Vec::new(),
                current_location: initial_location.into(),
                content_progress_pct: None,
                finished: None,
            }),
        }
    }
}

pub(crate) struct BackgroundFindObserver {
    pub shared: Arc<BackgroundFindShared>,
}

impl FindProgressObserver for BackgroundFindObserver {
    fn on_hit(&self, hit: FindHit) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.new_hits.push(hit);
        }
    }

    fn on_status(&self, location: &str, scan_progress_pct: Option<u8>) {
        if let Ok(mut guard) = self.shared.state.lock() {
            location.clone_into(&mut guard.current_location);
            guard.content_progress_pct = scan_progress_pct;
        }
    }
}

/// Walks the remote folders from the one `session` is in. Returns whether the hit limit was
/// reached. Call on a task thread.
pub(crate) fn search_remote_entries(
    mut session: NetFsSession,
    recursive: bool,
    mask: &FileMask,
    content: Option<&CompiledContentMatcher>,
    query: &FindQuery,
    cancel: &CancellationToken,
    observer: &BackgroundFindObserver,
) -> bool {
    let panel_title = session.info().format;
    let mut found = 0;
    let mut stack = vec![session.info().cur_dir];
    let mut visited = std::collections::HashSet::new();
    while let Some(dir) = stack.pop() {
        if found >= query.max_results || cancel.is_cancelled() {
            break;
        }
        if !visited.insert(dir.clone()) || session.set_directory(&dir).is_err() {
            continue;
        }
        observer.on_status(&dir, None);
        let Ok(entries) = session.list_directory() else {
            continue;
        };
        for entry in entries {
            if found >= query.max_results || cancel.is_cancelled() {
                break;
            }
            if entry.name == ".." || (!query.include_hidden && entry.name.starts_with('.')) {
                continue;
            }
            let child_path = if dir.ends_with('/') {
                format!("{dir}{}", entry.name)
            } else {
                format!("{dir}/{}", entry.name)
            };
            let mut matched_line = None;
            if entry.is_dir {
                if recursive {
                    stack.push(child_path.clone());
                }
                if !query.search_folders || content.is_some() || !mask.is_match(&entry.name) {
                    continue;
                }
            } else {
                if !mask.is_match(&entry.name) {
                    continue;
                }
                if let Some(matcher) = content {
                    let name = entry.name.to_string();
                    let Ok(staging) = Staging::new() else {
                        continue;
                    };
                    let observer = StopWhenCancelled(cancel.clone());
                    if session
                        .download(
                            std::slice::from_ref(&name),
                            &staging.0,
                            false,
                            Some(&observer),
                        )
                        .is_err()
                    {
                        continue;
                    }
                    let Some(line) = matcher.matches_file(&staging.0.join(&name)) else {
                        continue;
                    };
                    matched_line = Some(line);
                }
            }
            found += 1;
            observer.on_hit(FindHit {
                path: PathBuf::from(&child_path),
                name: entry.name.to_string(),
                dir_label: dir.clone(),
                size: if entry.is_dir { 0 } else { entry.size },
                mtime_sec: entry.mtime_sec,
                mode: entry.mode,
                is_dir: entry.is_dir,
                matched_line,
                location: FindHitLocation::Remote {
                    panel_title: panel_title.clone(),
                    remote_dir: dir.clone(),
                    name: entry.name.to_string(),
                },
            });
        }
    }
    found >= query.max_results
}

/// Converts a core [`FindHit`] into a TUI [`FindResultItem`].
#[must_use]
pub(crate) fn find_hit_to_result_item(hit: &FindHit, remote_read_only: bool) -> FindResultItem {
    let can_edit = match &hit.location {
        FindHitLocation::Local(_) | FindHitLocation::ArchiveMember { .. } => !hit.is_dir,
        FindHitLocation::Remote { .. } => !hit.is_dir && !remote_read_only,
    };
    FindResultItem {
        dir_label: hit.dir_label.clone(),
        name: hit.name.clone(),
        size: hit.size,
        mtime_sec: hit.mtime_sec,
        mode: hit.mode,
        is_dir: hit.is_dir,
        can_edit,
    }
}

#[must_use]
pub(crate) const fn completion_to_view_status(status: FindCompletionStatus) -> FindResultsStatus {
    match status {
        FindCompletionStatus::Completed => FindResultsStatus::Completed,
        FindCompletionStatus::Stopped => FindResultsStatus::Stopped,
        FindCompletionStatus::Truncated => FindResultsStatus::Truncated,
    }
}

/// Compiles mask and optional content matcher from a validated [`FindQuery`].
pub(crate) fn compile_find_query(
    query: &FindQuery,
) -> Result<(FileMask, Option<CompiledContentMatcher>), f9_core::FindError> {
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
    Ok((mask, content))
}

/// Virtual panel exposing matched Find File hits as a browsable file panel.
#[derive(Debug, Clone)]
pub(crate) struct FindResultsPanelSession {
    mask: String,
    rows: Vec<(String, FindHit)>,
}

impl FindResultsPanelSession {
    #[must_use]
    pub(crate) fn new(mask: impl Into<String>, hits: Vec<FindHit>) -> Self {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for hit in &hits {
            *counts.entry(hit.name.clone()).or_insert(0) += 1;
        }
        let mut used: HashMap<String, usize> = HashMap::new();
        let rows = hits
            .into_iter()
            .map(|hit| {
                let display_name = if counts.get(&hit.name).copied().unwrap_or(0) <= 1 {
                    hit.name.clone()
                } else {
                    let candidate = format!("{}/{}", hit.dir_label, hit.name);
                    let seen = used.entry(candidate.clone()).or_insert(0);
                    *seen += 1;
                    if *seen == 1 {
                        candidate
                    } else {
                        format!("{candidate} (#{seen})")
                    }
                };
                (display_name, hit)
            })
            .collect();
        Self {
            mask: mask.into(),
            rows,
        }
    }

    /// Makes the hit shown as `name` available as a local item and passes it to `found`.
    pub(crate) fn download_one(
        &self,
        name: &str,
        stage: &Path,
        found: &mut impl FnMut(Option<f9_core::Node>, &str) -> PanelResult<()>,
        follow: bool,
    ) -> PanelResult<()> {
        let Some(hit) = self.find_hit_by_display_name(name) else {
            return found(None, name);
        };
        let path = match &hit.location {
            FindHitLocation::Local(path) => path.clone(),
            FindHitLocation::ArchiveMember {
                archive_path,
                inner_path,
            } => {
                let format = ArchiveFormat::detect_from_path(archive_path)
                    .ok_or(PanelError::Unsupported("unknown archive format"))?;
                codec_for_format(format).extract(
                    archive_path,
                    std::slice::from_ref(inner_path),
                    stage,
                    None,
                )?;
                stage.join(inner_path)
            }
            FindHitLocation::Remote { .. } => {
                return Err(PanelError::Unsupported(
                    "remote Find Results copy requires navigating to the remote session",
                ));
            }
        };
        found(crate::transfer_route::local_node(&path, follow), name)
    }

    #[must_use]
    pub(crate) fn find_hit_by_display_name(&self, name: &str) -> Option<&FindHit> {
        self.rows
            .iter()
            .find(|(display, _)| display == name)
            .map(|(_, hit)| hit)
    }
}

impl PanelSession for FindResultsPanelSession {
    fn info(&self) -> PanelInfo {
        let title = format!("Find: {}", self.mask);
        PanelInfo {
            module_id: "find",
            display_name: title.clone(),
            host_file: None,
            cur_dir: title.clone(),
            format: "find".to_owned(),
            panel_title: title,
            add_dots: true,
            use_filter: false,
            use_sort_groups: false,
            use_highlighting: true,
            real_names: false,
        }
    }

    fn capabilities(&self) -> PanelCapabilities {
        PanelCapabilities {
            can_copy_out: true,
            can_move_out: false,
            can_copy_in: false,
            can_move_in: false,
            can_rename: false,
            can_delete: false,
            can_make_directory: false,
            custom_delete_confirm: false,
            copy: CopyCapabilities::all(),
            links: LinkCapabilities::none(),
        }
    }

    fn list_directory(&self) -> PanelResult<Vec<PanelEntry>> {
        let mut out = Vec::with_capacity(self.rows.len() + 1);
        out.push(PanelEntry {
            name: "..".into(),
            is_dir: true,
            ..PanelEntry::default()
        });
        for (display, hit) in &self.rows {
            out.push(PanelEntry {
                name: display.clone().into(),
                size: hit.size,
                mtime_sec: hit.mtime_sec,
                mode: hit.mode,
                is_dir: hit.is_dir,
                ..PanelEntry::default()
            });
        }
        Ok(out)
    }

    fn set_directory(&mut self, dir: &str) -> PanelResult<()> {
        if dir == ".." {
            Ok(())
        } else {
            Err(PanelError::Unsupported(
                "open directories directly from Find Results panel",
            ))
        }
    }

    fn download(
        &self,
        names: &[String],
        dest_dir: &Path,
        _move_items: bool,
        _observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        fs::create_dir_all(dest_dir).map_err(|e| PanelError::Io(e.to_string()))?;
        for name in names {
            let Some(hit) = self.find_hit_by_display_name(name) else {
                continue;
            };
            match &hit.location {
                FindHitLocation::Local(path) => {
                    if path.is_file() {
                        let dst = dest_dir.join(&hit.name);
                        fs::copy(path, &dst).map_err(|e| PanelError::Io(e.to_string()))?;
                    }
                }
                FindHitLocation::ArchiveMember {
                    archive_path,
                    inner_path,
                } => {
                    if let Some(format) = ArchiveFormat::detect_from_path(archive_path) {
                        let codec = codec_for_format(format);
                        codec.extract(
                            archive_path,
                            std::slice::from_ref(inner_path),
                            dest_dir,
                            None,
                        )?;
                    }
                }
                FindHitLocation::Remote { .. } => {
                    return Err(PanelError::Unsupported(
                        "remote Find Results copy requires navigating to the remote session",
                    ));
                }
            }
        }
        Ok(())
    }

    fn upload(
        &self,
        _src_dir: &Path,
        _names: &[String],
        _move_items: bool,
        _observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        Err(PanelError::Unsupported(
            "cannot upload into Find Results virtual panel",
        ))
    }

    fn delete(
        &self,
        _names: &[String],
        _observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        Err(PanelError::Unsupported(
            "cannot delete from Find Results virtual panel",
        ))
    }

    fn make_directory(&self, _name: &str) -> PanelResult<()> {
        Err(PanelError::Unsupported(
            "cannot create folders in Find Results virtual panel",
        ))
    }
}
