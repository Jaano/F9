//! Loads what the Info panel says about the other panel's folder, off the UI thread.

#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use super::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use f9_core::Task;

use f9_contracts::{InfoRow, InfoSection};
use f9_mod_doc::{description_section, editorconfig_section, git_section};
use f9_tui::{PanelSide, PanelViewMode, format_grouped};

/// The sections loaded so far, and whether they are all there will be.
type Update = (Vec<InfoSection>, bool);

/// The load behind one Info panel. Dropping it abandons the git scan.
#[derive(Debug)]
pub(crate) struct InfoJob {
    /// The folder or virtual location described.
    source: String,
    /// The folder changed since the load started.
    stale: bool,
    /// Reloads of a shown folder wait for all sections, so none flickers away.
    reload: bool,
    /// `None` once all sections are shown.
    load: Option<Task<(), InfoProgress>>,
}

#[derive(Debug, Default)]
struct InfoProgress {
    /// Set to abandon the git scan.
    interrupt: Arc<AtomicBool>,
    updates: Mutex<Vec<Update>>,
}

impl InfoProgress {
    fn send(&self, sections: Vec<InfoSection>, complete: bool) {
        self.updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((sections, complete));
    }
}

impl Drop for InfoJob {
    fn drop(&mut self) {
        if let Some(load) = &self.load {
            load.progress().interrupt.store(true, Ordering::Relaxed);
        }
    }
}

impl InfoJob {
    pub(super) const fn is_loading(&self) -> bool {
        self.load.is_some()
    }

    pub(crate) const fn mark_stale(&mut self) {
        self.stale = true;
    }
}

fn section(title: impl Into<String>, rows: Vec<InfoRow>) -> InfoSection {
    InfoSection {
        title: title.into(),
        rows,
    }
}

fn field(label: &str, value: impl Into<String>) -> InfoRow {
    InfoRow::Field(label.to_owned(), value.into())
}

fn computer_section() -> InfoSection {
    let mut rows = Vec::new();
    if let Some(host) = f9_platform::host_name() {
        rows.push(field("Computer name", host));
    }
    if let Ok(user) = std::env::var("USER") {
        rows.push(field("User name", user));
    }
    section("Computer", rows)
}

fn memory_section() -> Option<InfoSection> {
    let memory = f9_platform::memory_status()?;
    let load = 100 - memory.free.saturating_mul(100) / memory.total.max(1);
    Some(section(
        "Memory",
        vec![
            field("Load", format!("{load}%")),
            field("Total", format_grouped(memory.total)),
            field("Free", format_grouped(memory.free)),
        ],
    ))
}

fn filesystem_section(dir: &Path, counts: Vec<InfoRow>) -> InfoSection {
    let mut title = "Filesystem".to_owned();
    let mut rows = vec![InfoRow::Path(
        "Folder".to_owned(),
        dir.to_string_lossy().into_owned(),
    )];
    if let Ok(volume) = f9_platform::stat_volume(dir) {
        title = format!("Filesystem ({})", volume.fs_type);
        rows.push(InfoRow::Path("Mount point".to_owned(), volume.mount_point));
        rows.push(field("Total", format_grouped(volume.total_bytes)));
        rows.push(field("Free", format_grouped(volume.available_bytes)));
        rows.push(field("Flags", if volume.is_readonly { "ro" } else { "rw" }));
    }
    rows.extend(counts);
    section(title, rows)
}

/// Sends the quick sections first and the git status when the scan ends.
fn load(dir: &Path, counts: Vec<InfoRow>, progress: &InfoProgress) {
    let mut sections = vec![computer_section(), filesystem_section(dir, counts)];
    sections.extend(memory_section());
    sections.extend(editorconfig_section(dir));
    let description = description_section(dir);
    let mut early = sections.clone();
    early.extend(description.clone());
    progress.send(early, false);
    sections.extend(git_section(dir, Arc::clone(&progress.interrupt)));
    sections.extend(description);
    progress.send(sections, true);
}

impl Panels {
    pub(crate) fn start_info_job(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        source: String,
        reload: bool,
    ) {
        let other = side.opposite();
        let entries = &cx.shell.panel(other).visible_entries;
        let folders = entries
            .iter()
            .filter(|entry| entry.is_dir && entry.name != "..")
            .count();
        let files = entries.iter().filter(|entry| !entry.is_dir);
        let bytes: u64 = files.clone().map(|entry| entry.size).sum();
        let counts = vec![
            field("Folders", folders.to_string()),
            field(
                "Files",
                format!("{} ({})", files.count(), format_grouped(bytes)),
            ),
        ];
        let dir: Option<PathBuf> = self.slot(other).local_dir().map(Path::to_path_buf);
        if !reload {
            let panel = cx.shell.panel_mut(side);
            panel.info.clear();
            panel.info_scroll = 0;
        }
        let load = if let Some(dir) = dir {
            Some(Task::spawn(
                "f9-info-panel",
                InfoProgress::default(),
                move |context| load(&dir, counts, &context.progress),
            ))
        } else {
            let mut rows = vec![InfoRow::Path("Folder".to_owned(), source.clone())];
            rows.extend(counts);
            let mut sections = vec![computer_section(), section("Location", rows)];
            sections.extend(memory_section());
            cx.shell.panel_mut(side).info = sections;
            cx.shell.render();
            None
        };
        self.info_jobs[side.index()] = Some(InfoJob {
            source,
            stale: false,
            reload,
            load,
        });
    }

    /// Follows the other panel's folder for each Info panel and shows what has loaded.
    pub(crate) fn sync_info_panels(&mut self, cx: &mut Context) {
        for side in [PanelSide::Left, PanelSide::Right] {
            if cx.shell.panel(side).view_mode != PanelViewMode::Info {
                self.info_jobs[side.index()] = None;
                continue;
            }
            let other = side.opposite();
            let source = self.slot(other).local_dir().map_or_else(
                || cx.shell.panel(other).title.clone(),
                |dir| dir.to_string_lossy().into_owned(),
            );
            match &self.info_jobs[side.index()] {
                Some(job) if job.source == source => {
                    if job.stale && job.load.is_none() {
                        self.start_info_job(cx, side, source, true);
                    }
                }
                _ => self.start_info_job(cx, side, source, false),
            }
            self.poll_info_job(cx, side);
        }
    }

    pub(crate) fn poll_info_job(&mut self, cx: &mut Context, side: PanelSide) {
        let Some(job) = self.info_jobs[side.index()].as_mut() else {
            return;
        };
        let Some(load) = &job.load else {
            return;
        };
        // Read first, so that the last sections are not left behind.
        let finished = load.is_finished();
        let updates = std::mem::take(
            &mut *load
                .progress()
                .updates
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let mut shown = None;
        for (sections, complete) in updates {
            if complete || !job.reload {
                shown = Some(sections);
            }
        }
        if finished {
            job.load = None;
        }
        if let Some(sections) = shown {
            cx.shell.panel_mut(side).info = sections;
            cx.shell.render();
        }
    }
}
