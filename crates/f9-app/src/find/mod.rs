//! Find File: the search that runs and what the next one starts from.

mod search;

use std::path::PathBuf;
use std::sync::Arc;

use f9_contracts::PanelSession;
use f9_core::{
    FindCompletionStatus, FindHit, FindProgressObserver, FindQuery, SpotlightProvider, Task,
    find_files_streaming, resolve_search_roots,
};
use f9_mod_netfs::NetFsSession;
use f9_tui::{
    ActiveOverlay, DocumentMode, FindFileDialogOptions, FindResultsAction, FindResultsStatus,
    FindResultsView, TuiShell, WidgetId,
};

use f9_core::SearchArea;

pub(crate) use search::FindResultsPanelSession;
use search::{
    BackgroundFindObserver, BackgroundFindShared, F9ArchiveSearchProvider, compile_find_query,
    completion_to_view_status, find_hit_to_result_item, search_archive_entries,
    search_remote_entries,
};

use crate::context::Context;
use crate::events::Event;

/// What a new search looks through.
#[derive(Debug)]
pub(crate) enum Target {
    Local,
    Archive { path: PathBuf, inner: String },
    Remote(NetFsSession),
}

/// Where a new search starts.
#[derive(Debug)]
pub(crate) struct Scope {
    /// The folder of the active panel.
    pub root: PathBuf,
    pub target: Target,
}

struct SpotlightHook(Arc<dyn SpotlightProvider>);

impl std::fmt::Debug for SpotlightHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SpotlightHook(..)")
    }
}

#[derive(Debug, Default)]
pub(crate) struct Find {
    hits: Vec<FindHit>,
    running: Option<Task<(), BackgroundFindShared>>,
    remote_read_only: bool,
    last_options: FindFileDialogOptions,
    mask_history: Vec<String>,
    content_history: Vec<String>,
    /// Replaces the system's Spotlight search.
    spotlight: Option<SpotlightHook>,
}

impl Find {
    pub(crate) fn new(use_spotlight: bool) -> Self {
        Self {
            last_options: FindFileDialogOptions {
                use_spotlight,
                ..FindFileDialogOptions::default()
            },
            ..Self::default()
        }
    }

    pub(crate) fn set_histories(&mut self, masks: Vec<String>, contents: Vec<String>) {
        self.mask_history = masks;
        self.content_history = contents;
    }

    pub(crate) fn open_dialog(
        &mut self,
        cx: &mut Context,
        is_local: bool,
        error_message: Option<String>,
    ) {
        let mut opts = self.last_options.clone();
        opts.mask_history.clone_from(&self.mask_history);
        opts.content_history.clone_from(&self.content_history);
        opts.allow_search_archives = is_local;
        opts.allow_follow_symlinks = is_local;
        opts.allow_use_spotlight = is_local;
        opts.allow_all_areas = is_local;
        if !is_local && opts.search_area_index > 1 {
            opts.search_area_index = 0;
        }
        opts.error_message = error_message;
        cx.shell
            .dialogs_mut()
            .push(TuiShell::find_file_dialog_with_options(&opts));
    }

    #[allow(clippy::too_many_lines)]
    /// Starts the search the dialog asks for, over what `scope` describes.
    pub(crate) fn start(&mut self, cx: &mut Context, values: &[(WidgetId, String)], scope: Scope) {
        let get_str = |name: &'static str| -> String {
            values
                .iter()
                .find(|(id, _)| *id == WidgetId(name))
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let get_checked = |name: &'static str| -> bool {
            values
                .iter()
                .find(|(id, _)| *id == WidgetId(name))
                .is_some_and(|(_, v)| v == "Checked")
        };

        let raw_mask = get_str("mask");
        let raw_content = get_str("content");
        let case_sensitive_mask = get_checked("case_sensitive_mask");
        let case_sensitive_text = get_checked("case_sensitive_text");
        let search_archives = get_checked("search_archives");
        let whole_words = get_checked("whole_words");
        let search_folders = get_checked("search_folders");
        let search_hex = get_checked("search_hex");
        let follow_symlinks = get_checked("follow_symlinks");
        let use_spotlight = get_checked("use_spotlight");
        let area_label = get_str("search_area");
        let search_area = SearchArea::from_label(&area_label);
        let search_area_index = SearchArea::ALL
            .iter()
            .position(|&a| a == search_area)
            .unwrap_or(0);

        self.last_options = FindFileDialogOptions {
            mask: raw_mask.clone(),
            content: raw_content.clone(),
            mask_history: self.mask_history.clone(),
            content_history: self.content_history.clone(),
            case_sensitive_mask,
            case_sensitive_text,
            search_archives,
            whole_words,
            search_folders,
            search_hex,
            follow_symlinks,
            use_spotlight,
            search_area_index,
            allow_search_archives: true,
            allow_follow_symlinks: true,
            allow_use_spotlight: true,
            allow_all_areas: true,
            error_message: None,
        };

        let root = scope.root;
        let selected_folders: Vec<PathBuf> = cx
            .shell
            .active_panel_state()
            .selected
            .iter()
            .filter_map(|name| {
                let candidate = root.join(name.as_str());
                candidate.is_dir().then_some(candidate)
            })
            .collect();

        let mask_groups = cx.config_store.load_mask_groups();
        let mut query = FindQuery::new(root.clone(), raw_mask.clone());
        query.named_groups = mask_groups;
        query.case_sensitive_mask = case_sensitive_mask;
        query.content_needle = (!raw_content.is_empty()).then_some(raw_content.clone());
        query.case_sensitive_content = case_sensitive_text;
        query.whole_words = whole_words;
        query.search_hex = search_hex;
        query.search_folders = search_folders;
        query.search_archives = search_archives;
        query.follow_symlinks = follow_symlinks;
        query.use_spotlight = use_spotlight;
        query.search_area = search_area;
        query.roots = resolve_search_roots(search_area, &root, &selected_folders);
        query.include_hidden = cx.settings.panels.show_hidden;

        let (compiled_mask, compiled_content) = match compile_find_query(&query) {
            Ok(pair) => pair,
            Err(err) => {
                let is_local = matches!(scope.target, Target::Local);
                self.open_dialog(cx, is_local, Some(err.to_string()));
                return;
            }
        };

        self.record_history(cx, raw_mask.trim(), raw_content.trim());

        self.running = None;
        self.hits.clear();
        cx.emit(Event::ForgetFindResults);

        let initial_location = cx.shell.active_panel_state().title.clone();
        let results_view = FindResultsView::new(raw_mask.trim(), initial_location.clone());
        cx.shell
            .set_overlay(ActiveOverlay::FindResults(results_view));

        if let Target::Archive {
            path: archive_path,
            inner: internal_dir,
        } = scope.target
        {
            self.remote_read_only = false;
            let recursive = search_area != SearchArea::CurrentFolderOnly;
            self.start_task(
                "f9-find-archive",
                BackgroundFindShared::new(initial_location),
                move |worker| {
                    let observer = BackgroundFindObserver {
                        shared: Arc::clone(worker),
                    };
                    let truncated = search_archive_entries(
                        &archive_path,
                        &internal_dir,
                        recursive,
                        &compiled_mask,
                        compiled_content.as_ref(),
                        query.search_folders,
                        query.include_hidden,
                        query.max_results,
                        &worker.cancel,
                        Some(&observer),
                        &mut |hit| observer.on_hit(hit),
                    );
                    if worker.cancel.is_cancelled() {
                        FindCompletionStatus::Stopped
                    } else if truncated {
                        FindCompletionStatus::Truncated
                    } else {
                        FindCompletionStatus::Completed
                    }
                },
            );
        } else if let Target::Remote(session) = scope.target {
            self.remote_read_only = !session.capabilities().can_copy_in;
            let recursive = search_area != SearchArea::CurrentFolderOnly;
            self.start_task(
                "f9-find-remote",
                BackgroundFindShared::new(initial_location),
                move |worker| {
                    let observer = BackgroundFindObserver {
                        shared: Arc::clone(worker),
                    };
                    let truncated = search_remote_entries(
                        session,
                        recursive,
                        &compiled_mask,
                        compiled_content.as_ref(),
                        &query,
                        &worker.cancel,
                        &observer,
                    );
                    if worker.cancel.is_cancelled() {
                        FindCompletionStatus::Stopped
                    } else if truncated {
                        FindCompletionStatus::Truncated
                    } else {
                        FindCompletionStatus::Completed
                    }
                },
            );
        } else {
            self.remote_read_only = false;
            let custom_spotlight = self.spotlight.as_ref().map(|h| Arc::clone(&h.0));
            let host = Arc::clone(&cx.host);
            self.start_task(
                "f9-find-local",
                BackgroundFindShared::new(initial_location),
                move |worker| {
                    let observer = BackgroundFindObserver {
                        shared: Arc::clone(worker),
                    };
                    let spotlight = host.spotlight();
                    let spotlight_ref: Option<&dyn SpotlightProvider> = custom_spotlight
                        .as_deref()
                        .or(spotlight.as_deref())
                        .filter(|_| query.use_spotlight);
                    let archive_provider = F9ArchiveSearchProvider;
                    let archive_ref = query
                        .search_archives
                        .then_some(&archive_provider as &dyn f9_core::ArchiveSearchProvider);
                    find_files_streaming(
                        &query,
                        spotlight_ref,
                        archive_ref,
                        &observer,
                        &worker.cancel,
                    )
                    .unwrap_or(FindCompletionStatus::Stopped)
                },
            );
        }
    }

    fn start_task(
        &mut self,
        name: &str,
        shared: BackgroundFindShared,
        search: impl FnOnce(&Arc<BackgroundFindShared>) -> FindCompletionStatus + Send + 'static,
    ) {
        let cancel = shared.cancel.clone();
        self.running = Some(Task::spawn_shared(
            name,
            cancel,
            Arc::new(shared),
            move |context| {
                let status = search(&context.progress);
                if let Ok(mut guard) = context.progress.state.lock() {
                    guard.finished = Some(status);
                }
            },
        ));
    }

    /// Takes the hits found so far into the results, which are on screen or `hidden`.
    pub(crate) const fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub(crate) fn poll(&mut self, cx: &mut Context, hidden: Option<&mut FindResultsView>) {
        let Some(shared) = self
            .running
            .as_ref()
            .map(|task| Arc::clone(task.progress()))
        else {
            return;
        };
        let (drained_hits, loc, pct, finished) = {
            let Ok(mut guard) = shared.state.lock() else {
                return;
            };
            (
                std::mem::take(&mut guard.new_hits),
                guard.current_location.clone(),
                guard.content_progress_pct,
                guard.finished,
            )
        };
        let remote_ro = self.remote_read_only;
        let view_opt = if let ActiveOverlay::FindResults(view) = cx.shell.overlay_mut() {
            Some(view)
        } else {
            hidden
        };
        if let Some(view) = view_opt {
            for hit in drained_hits {
                view.push_item(find_hit_to_result_item(&hit, remote_ro));
                self.hits.push(hit);
            }
            view.set_progress(loc, pct);
            if let Some(done) = finished {
                view.finish(completion_to_view_status(done));
                self.running = None;
            }
        } else if finished.is_some() {
            self.running = None;
        }
    }

    pub(crate) fn handle_results_action(&mut self, cx: &mut Context, action: FindResultsAction) {
        match action {
            FindResultsAction::None => {}
            FindResultsAction::Stop => {
                if let Some(bg) = self.running.as_ref() {
                    bg.cancel();
                }
                if let ActiveOverlay::FindResults(view) = cx.shell.overlay_mut() {
                    view.finish(FindResultsStatus::Stopped);
                }
            }
            FindResultsAction::Close => {
                self.running = None;
                cx.emit(Event::ForgetFindResults);
                cx.shell.set_overlay(ActiveOverlay::None);
            }
            FindResultsAction::NewSearch => {
                self.running = None;
                cx.emit(Event::ForgetFindResults);
                cx.shell.set_overlay(ActiveOverlay::None);
                cx.emit(Event::NewSearch);
            }
            FindResultsAction::GoTo(idx) => {
                self.running = None;
                cx.emit(Event::ForgetFindResults);
                cx.shell.set_overlay(ActiveOverlay::None);
                if let Some(hit) = self.hits.get(idx).cloned() {
                    cx.emit(Event::GoToHit(Box::new(hit)));
                }
            }
            FindResultsAction::View(idx) => {
                if let Some(hit) = self.hits.get(idx).cloned() {
                    cx.emit(Event::OpenHit {
                        hit: Box::new(hit),
                        mode: DocumentMode::Viewer,
                    });
                }
            }
            FindResultsAction::Edit(idx) => {
                if let Some(hit) = self.hits.get(idx).cloned() {
                    cx.emit(Event::OpenHit {
                        hit: Box::new(hit),
                        mode: DocumentMode::Editor,
                    });
                }
            }
            FindResultsAction::SendToPanel => {
                self.running = None;
                let mask = match cx.shell.overlay() {
                    ActiveOverlay::FindResults(view) => view.mask.clone(),
                    _ => "*".to_owned(),
                };
                cx.emit(Event::ForgetFindResults);
                cx.shell.set_overlay(ActiveOverlay::None);
                let session = FindResultsPanelSession::new(mask, self.hits.clone());
                cx.emit(Event::ResultsToPanel(Box::new(session)));
            }
        }
    }

    /// Injects a custom Spotlight index provider (used for deterministic verification tests).
    pub(crate) fn set_spotlight(&mut self, provider: Option<Arc<dyn SpotlightProvider>>) {
        self.spotlight = provider.map(SpotlightHook);
    }

    fn record_history(&mut self, cx: &mut Context, mask: &str, content: &str) {
        let limit = cx.settings.system.history_limit.max(1);
        if !mask.is_empty() {
            self.mask_history.retain(|h| h != mask);
            self.mask_history.insert(0, mask.to_owned());
            self.mask_history.truncate(limit);
            cx.persist_named_history_list("find_masks", &self.mask_history);
        }
        if !content.is_empty() {
            self.content_history.retain(|h| h != content);
            self.content_history.insert(0, content.to_owned());
            self.content_history.truncate(limit);
            cx.persist_named_history_list("find_contents", &self.content_history);
        }
    }
}
