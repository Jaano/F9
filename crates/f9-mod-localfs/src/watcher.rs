//! Directory auto-refresh watcher backed by `notify` (macOS `FSEvents`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use f9_contracts::wake::wake;
use f9_contracts::{PanelError, PanelResult};
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};

/// Watches a single local panel directory for filesystem changes via macOS `FSEvents`.
pub struct DirectoryWatcher {
    watcher: RecommendedWatcher,
    watched_dir: PathBuf,
    dirty: Arc<AtomicBool>,
}

impl std::fmt::Debug for DirectoryWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryWatcher")
            .field("watched_dir", &self.watched_dir)
            .field("dirty", &self.dirty.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl DirectoryWatcher {
    /// Starts watching `dir` non-recursively using macOS `FSEvents`.
    ///
    /// # Errors
    /// Returns [`PanelError::Io`] if `FSEvents` cannot attach to `dir`.
    pub fn watch(dir: &Path) -> PanelResult<Self> {
        let dirty = Arc::new(AtomicBool::new(false));
        let dirty_cb = Arc::clone(&dirty);
        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                if res.is_ok() {
                    dirty_cb.store(true, Ordering::Release);
                    wake();
                }
            },
            Config::default(),
        )
        .map_err(|e| PanelError::Io(format!("init directory watcher: {e}")))?;

        watcher
            .watch(dir, RecursiveMode::NonRecursive)
            .map_err(|e| PanelError::Io(format!("watch {}: {e}", dir.display())))?;

        Ok(Self {
            watcher,
            watched_dir: dir.to_path_buf(),
            dirty,
        })
    }

    #[must_use]
    pub fn watched_dir(&self) -> &Path {
        &self.watched_dir
    }

    /// Returns `true` once if filesystem activity was observed since the last call.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    /// Re-targets the watcher to a new directory when the user navigates panels.
    ///
    /// # Errors
    /// Returns [`PanelError::Io`] if watching `new_dir` fails.
    pub fn switch_dir(&mut self, new_dir: &Path) -> PanelResult<()> {
        if self.watched_dir == new_dir {
            return Ok(());
        }
        let _ = self.watcher.unwatch(&self.watched_dir);
        self.watcher
            .watch(new_dir, RecursiveMode::NonRecursive)
            .map_err(|e| PanelError::Io(format!("watch {}: {e}", new_dir.display())))?;
        self.watched_dir = new_dir.to_path_buf();
        self.dirty.store(false, Ordering::Release);
        Ok(())
    }
}
