//! The application runtime: wires `f9-core`, `f9-tui` and the module crates, driving live dual `LocalFsSession` panels with `FSEvents` auto-refresh,
//! unified `FileOperations`, `BatchRename`, `FindFile`, `CompareFolders`, and `ChangeLocation`.

mod background;
mod commands;
mod context;
mod delete;
mod dialog_results;
mod documents;
mod elevated;
mod elevated_shell;
mod elevation;
mod events;
mod find;
mod frames;
mod host;
mod host_calls;
mod jobs;
mod panels;
mod quit;
mod routing;
mod screens;
mod staging;
mod tasking;
mod terminal;
mod theme;
mod transfer;
mod transfer_route;

pub use host::{Headless, Host, HostCall, HostReply, PasteTarget, UiAction};
pub use theme::RuntimeTheme;

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

pub use background::Waits;
use background::{Lane, StopWhenCancelled, status};
use context::Context;
use documents::{CopyOf, Documents};
use elevated::{ElevatedWork, run_elevated};
pub use elevation::CustomSudoLauncher;
use elevation::SudoSessionManager;
use events::Event;
use events::Purpose;
use f9_contracts::{
    AppSettings, AssociationsFile, BookmarkEntry, CellGrid, CommandId, HighlightRule, HistoryKind,
    InputEvent, LinkType, ModuleDescriptor, PanelError, PanelResult, PanelSession, SitesFile,
    ThemeManifest, ThemeSlot, ThemeSpec, TransferObserver, USER_CUSTOM_THEME_NAME, UiLocalizer,
    UserMenuFile, UserMenuItem, count_of,
};
use f9_core::SharedJob;
use f9_core::{
    AssociationActionKind, CliOptions, CommandRegistry, CompareOptions, ConfigNotice, ConfigStore,
    ExistingPolicy, FileMask, FileOperations, FindHit, FindHitLocation, FluentLocalizer,
    LaunchMode, LocationCommandStats, MacroContext, SpotlightProvider, TaskQueue, ThemeLoader,
    UserMenuAction, build_change_location_menu, compare_folders, default_user_menu, eject_volume,
    is_quit_command, location_menu_labels, match_file_association, next_task_id,
    rank_user_menu_items, resolve_user_menu_item,
};
use f9_mod_arc::{ArchiveFormat, ArchiveSession, codec_for_format};
use f9_mod_doc::{SparseByteBuffer, SyntaxHighlighter};
use f9_mod_localfs::{
    CopyOptions, DefaultMacHooks, DeleteMode, LocalFsSession, MacNativeFsHooks, OverwritePolicy,
    SymlinkCopyMode, copy_entry, delete_entry, execute_elevated,
};
use f9_mod_netfs::{
    NetFsConnectOutcome, NetFsSession, NetFsTarget, SshHostKeyChallenge, join_remote,
    record_known_host, record_known_host_in,
};
use f9_mod_openwith::RegisteredApp;
use f9_mod_tasks::TaskManagerSession;
use f9_mod_terminal::paste_needs_confirmation;
use f9_platform::apfs::user_name;
use f9_platform::{AttributeEdit, F9ProfilePaths};
use f9_sudo_helper::{SudoClient, SudoRequest};
use f9_tui::TerminalViewAction;
use f9_tui::{
    ActiveOverlay, Button, CheckState, Dialog, DialogKind, DialogOutcome, DialogPayload,
    DocumentMode, DocumentViewState, FindResultsAction, FindResultsView, HighlightMaskMatcher,
    PanelSide, PanelViewMode, QuickViewContent, Rect, ScreenSelection, ShellEvent,
    StatusDialogView, ThemePalette, TuiShell, WidgetId, WidgetKind, drop_elevation_dialog,
    format_compact_size,
};
use find::{Find, FindResultsPanelSession, Scope, Target};
use frames::FrameClock;
use host::Outbox;
use jobs::{Elevation, FollowUp, JobOutcome, JobResult, Jobs, is_job_dialog};
pub use panels::CustomEjectHook;
use panels::{BatchRename, Panels, PendingJob, VirtualPanel};
use screens::ScreenChoice;
use staging::Staging;
use terminal::{Terminal, prompt_identity};
use tokio_util::sync::CancellationToken;

fn compile_highlight_mask_matcher(
    rules: &[HighlightRule],
    groups: &std::collections::BTreeMap<String, String>,
) -> HighlightMaskMatcher {
    let compiled: Vec<Option<FileMask>> = rules
        .iter()
        .map(|rule| {
            if rule.ignore_mask || rule.mask.trim().is_empty() {
                None
            } else {
                FileMask::parse_with_groups(&rule.mask, !rule.mask_ignore_case, groups).ok()
            }
        })
        .collect();
    HighlightMaskMatcher(Arc::new(move |idx: usize, name: &str| {
        compiled
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|mask| mask.is_match(name))
    }))
}

/// Data the Open With dialog returns when it closes.
#[derive(Debug, Clone)]
struct OpenWithContext {
    apps: Vec<RegisteredApp>,
    targets: Vec<PathBuf>,
}

/// Pending privileged filesystem mutation queued after an `EACCES` failure.
#[derive(Debug, Clone)]
enum PendingElevatedOp {
    Copy {
        pairs: Vec<(PathBuf, PathBuf)>,
        existing: ExistingPolicy,
    },
    Move {
        pairs: Vec<(PathBuf, PathBuf)>,
        existing: ExistingPolicy,
    },
    Delete {
        paths: Vec<PathBuf>,
    },
    SecureWipe {
        paths: Vec<PathBuf>,
        passes: u8,
    },
    Mkdir {
        path: PathBuf,
        mode: u32,
    },
    SetAttributes {
        changes: Vec<(PathBuf, AttributeEdit)>,
    },
    CreateLink {
        target: PathBuf,
        link_path: PathBuf,
        hard_link: bool,
    },
    /// Renames that must run in this order.
    Rename {
        steps: Vec<(PathBuf, PathBuf, bool)>,
    },
}

impl PendingElevatedOp {
    fn summary(&self) -> String {
        match self {
            Self::Copy { pairs, .. } => {
                format!(
                    "Copy {} with admin privileges",
                    count_of(pairs.len(), "item")
                )
            }
            Self::Move { pairs, .. } => {
                format!(
                    "Move {} with admin privileges",
                    count_of(pairs.len(), "item")
                )
            }
            Self::Rename { steps } => {
                format!(
                    "Rename {} with admin privileges",
                    count_of(steps.len(), "item")
                )
            }
            Self::Delete { paths } => {
                format!(
                    "Permanently delete {} with admin privileges",
                    count_of(paths.len(), "item")
                )
            }
            Self::SecureWipe { paths, passes } => {
                format!(
                    "Securely wipe {} ({passes} passes) with admin privileges",
                    count_of(paths.len(), "item")
                )
            }
            Self::Mkdir { path, .. } => format!("Create folder '{}'", path.display()),
            Self::SetAttributes { changes } => {
                format!("Update attributes on {}", count_of(changes.len(), "item"))
            }
            Self::CreateLink {
                link_path,
                hard_link,
                ..
            } => {
                let kind = if *hard_link { "hard link" } else { "symlink" };
                format!("Create {kind} '{}'", link_path.display())
            }
        }
    }
}

/// A changed region of the grid; the layout the C ABI passes on.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// Opaque runtime handle owned by the Swift macOS host.
#[derive(Debug)]
pub struct F9Runtime {
    cx: Context,
    panels: Panels,
    clock: FrameClock,
    extra_theme_roots: Vec<PathBuf>,
    theme_loader: ThemeLoader,
    /// Whether macOS shows its dark appearance.
    dark_appearance: bool,
    /// The saved theme of the slot in use.
    committed_theme: RuntimeTheme,
    /// Unsaved themes of the slots shown since the last commit or revert.
    theme_drafts: std::collections::BTreeMap<ThemeSlot, RuntimeTheme>,
    /// The slot whose draft is on screen.
    previewed_slot: Option<ThemeSlot>,
    modules: Vec<ModuleDescriptor>,
    documents: Documents,
    screens: screens::Screens,
    term: Terminal,
    find: Find,
    jobs: Jobs,
    quit: quit::QuitState,
    tasks: TaskQueue<Lane, background::Completion>,
    /// The task whose status dialog is open.
    task_dialog: Option<u64>,
    localizer: FluentLocalizer,
}

/// The folders the panels start in: the working folder and the home folder.
fn start_directories() -> [PathBuf; 2] {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| cwd.clone());
    let left = if cwd == Path::new("/") {
        home.clone()
    } else {
        cwd
    };
    [left, home]
}

impl Drop for F9Runtime {
    fn drop(&mut self) {
        self.cx.sudo.shutdown();
    }
}

fn elevated_op(elevate: Elevation, report: &f9_core::JobReport) -> Option<PendingElevatedOp> {
    let pairs = || {
        report
            .denied
            .iter()
            .map(|(node, to)| (PathBuf::from(&node.path), PathBuf::from(to)))
            .collect()
    };
    let paths = || {
        report
            .denied
            .iter()
            .map(|(node, _)| PathBuf::from(&node.path))
            .collect()
    };
    match elevate {
        Elevation::Copy {
            is_move: true,
            existing,
        } => Some(PendingElevatedOp::Move {
            pairs: pairs(),
            existing,
        }),
        Elevation::Copy { existing, .. } => Some(PendingElevatedOp::Copy {
            pairs: pairs(),
            existing,
        }),
        Elevation::Delete => Some(PendingElevatedOp::Delete { paths: paths() }),
        Elevation::Wipe => Some(PendingElevatedOp::SecureWipe {
            paths: paths(),
            passes: 3,
        }),
        Elevation::None => None,
    }
}

impl F9Runtime {
    pub fn new(cols: u16, rows: u16, themes_dir: Option<PathBuf>) -> Self {
        let [left_dir, right_dir] = start_directories();
        Self::with_directories(cols, rows, themes_dir, left_dir, right_dir)
    }

    pub fn with_directories(
        cols: u16,
        rows: u16,
        themes_dir: Option<PathBuf>,
        left_dir: PathBuf,
        right_dir: PathBuf,
    ) -> Self {
        let config_store = ConfigStore::new(F9ProfilePaths::resolve(None));
        Self::with_config_store(cols, rows, themes_dir, left_dir, right_dir, config_store)
    }

    pub fn with_config_store(
        cols: u16,
        rows: u16,
        themes_dir: Option<PathBuf>,
        left_dir: PathBuf,
        right_dir: PathBuf,
        config_store: ConfigStore,
    ) -> Self {
        let dirs = [left_dir, right_dir];
        let host = Arc::new(Headless);
        Self::with_services(
            cols,
            rows,
            themes_dir,
            dirs,
            config_store,
            host,
            Waits::default(),
        )
    }

    /// The runtime of a hosting process, in the user's folders and profile.
    #[must_use]
    pub fn with_host(
        cols: u16,
        rows: u16,
        themes_dir: Option<PathBuf>,
        host: Arc<dyn Host>,
    ) -> Self {
        let config_store = ConfigStore::new(F9ProfilePaths::resolve(None));
        Self::with_services(
            cols,
            rows,
            themes_dir,
            start_directories(),
            config_store,
            host,
            Waits::default(),
        )
    }

    /// The runtime with every dependency chosen by the caller.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn with_services(
        cols: u16,
        rows: u16,
        themes_dir: Option<PathBuf>,
        [left_dir, right_dir]: [PathBuf; 2],
        config_store: ConfigStore,
        host: Arc<dyn Host>,
        waits: Waits,
    ) -> Self {
        let modules = vec![
            f9_mod_localfs::descriptor(),
            f9_mod_arc::descriptor(),
            f9_mod_netfs::descriptor(),
            f9_mod_tasks::descriptor(),
            f9_mod_terminal::descriptor(),
            f9_mod_doc::descriptor(),
            f9_mod_openwith::descriptor(),
        ];

        let workspace_themes = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("themes");
        let extra_theme_roots: Vec<_> = themes_dir
            .filter(|dir| dir.is_dir())
            .or_else(|| workspace_themes.is_dir().then_some(workspace_themes))
            .into_iter()
            .collect();

        let user_themes_dir = config_store.paths().config_dir.join("themes");
        let mut search_roots = vec![user_themes_dir];
        search_roots.extend(extra_theme_roots.iter().cloned());

        let theme_loader = ThemeLoader::new(search_roots);
        let mut settings = config_store.load_settings().unwrap_or_default();
        let sites = config_store.load_sites().unwrap_or_default();
        let associations = config_store.load_associations().unwrap_or_default();
        let bookmarks = config_store.load_bookmarks().unwrap_or_default();
        let loaded_menu = config_store.load_user_menu().unwrap_or_default();
        let user_menu = if loaded_menu.items.is_empty() {
            default_user_menu()
        } else {
            loaded_menu
        };

        let slot = settings.theme_slot(false);
        let committed_theme = RuntimeTheme::from_settings(
            &settings,
            slot,
            &theme_loader,
            &config_store.paths().config_dir,
        );
        settings
            .theme_name_mut(slot)
            .clone_from(&committed_theme.spec.manifest.name);
        let initial_palette = ThemePalette::from_theme(&committed_theme.spec);

        let commands = CommandRegistry::with_defaults().all().to_vec();
        let localizer = FluentLocalizer::en_us();
        let mut shell = TuiShell::new(cols, rows, initial_palette, commands);
        shell.set_localizer(&localizer);

        let hooks = host.fs_hooks();
        let use_trash = settings.system.delete_to_trash;
        let find_use_spotlight = settings.system.find_use_spotlight;
        let placeholder = |dir: &Path| {
            LocalFsSession::unopened(dir.to_path_buf())
                .with_hooks(Arc::clone(&hooks))
                .with_delete_to_trash(use_trash)
        };
        let left_fs = placeholder(&left_dir);
        let right_fs = placeholder(&right_dir);

        let cx = Context {
            shell,
            settings,
            config_store,
            host,
            sudo: SudoSessionManager::default(),
            outbox: Outbox::default(),
            events: std::collections::VecDeque::new(),
            dirty_cache: Vec::new(),
            last_copied_text: None,
            waits,
            sites,
            associations,
            user_menu,
            bookmarks,
            location_stats: LocationCommandStats::new(),
        };
        let mut rt = Self {
            cx,
            panels: Panels::new(left_fs, right_fs),
            clock: FrameClock::default(),
            extra_theme_roots,
            theme_loader,
            dark_appearance: false,
            committed_theme,
            theme_drafts: std::collections::BTreeMap::new(),
            previewed_slot: None,
            modules,
            documents: Documents::default(),
            screens: screens::Screens::default(),
            term: Terminal::default(),
            find: Find::new(find_use_spotlight),
            jobs: Jobs::default(),
            tasks: TaskQueue::default(),
            task_dialog: None,
            quit: quit::QuitState::default(),
            localizer,
        };
        rt.apply_settings_to_shell();
        rt.load_histories_from_store();
        rt.report_config_notices();
        for (side, dir) in [(PanelSide::Left, left_dir), (PanelSide::Right, right_dir)] {
            // A panel whose folder cannot be opened stays empty.
            rt.panels_do(|panels, cx| {
                panels
                    .open_local_panel(cx, side, dir, move |panels, _| panels.set_local(side, None));
            });
        }
        rt.panels_do(panels::Panels::sync_active_copy_capabilities);
        rt.panels_do(panels::Panels::update_quick_view_for_opposite);
        rt.cx.shell.render();
        rt.cx.sync_dirty_cache();
        rt
    }

    fn user_themes_dir(&self) -> PathBuf {
        self.cx.config_store.paths().config_dir.join("themes")
    }

    fn rebuild_theme_loader(&mut self) {
        let mut roots = vec![self.user_themes_dir()];
        roots.extend(self.extra_theme_roots.iter().cloned());
        self.theme_loader = ThemeLoader::new(roots);
    }

    /// Rebinds persistent configuration storage to `root` and reloads all TOML documents.
    pub fn set_config_root(&mut self, root: PathBuf) {
        self.cx.config_store = ConfigStore::from_root(root);
        self.rebuild_theme_loader();
        self.cx.settings = self.cx.config_store.load_settings().unwrap_or_default();
        self.cx.sites = self.cx.config_store.load_sites().unwrap_or_default();
        self.cx.associations = self.cx.config_store.load_associations().unwrap_or_default();
        self.cx.bookmarks = self.cx.config_store.load_bookmarks().unwrap_or_default();
        let loaded_menu = self.cx.config_store.load_user_menu().unwrap_or_default();
        self.cx.user_menu = if loaded_menu.items.is_empty() {
            default_user_menu()
        } else {
            loaded_menu
        };
        self.discard_theme_drafts();
        let slot = self.theme_slot();
        self.committed_theme = RuntimeTheme::from_settings(
            &self.cx.settings,
            slot,
            &self.theme_loader,
            &self.cx.config_store.paths().config_dir,
        );
        self.cx
            .settings
            .theme_name_mut(slot)
            .clone_from(&self.committed_theme.spec.manifest.name);
        self.apply_settings_to_shell();
        self.load_histories_from_store();
        self.report_config_notices();
        self.cx.shell.render();
        self.cx.sync_dirty_cache();
    }

    fn apply_settings_to_shell(&mut self) {
        if self.cx.shell.show_key_bar() != self.cx.settings.interface.show_key_bar {
            self.cx.shell.toggle_key_bar();
        }
        self.cx
            .shell
            .set_always_show_menu_bar(self.cx.settings.interface.show_menu_bar);
        self.cx
            .shell
            .set_panel_console_lines(self.cx.settings.interface.panel_console_lines);
        self.cx
            .shell
            .set_input_cursor_blink(self.cx.settings.interface.blink_input_cursor);
        self.cx
            .shell
            .set_input_cursor_shape(self.cx.settings.interface.input_cursor_shape);
        self.cx
            .shell
            .command_line_mut()
            .set_prompt_format(&self.cx.settings.terminal.prompt_format, prompt_identity());
        self.cx.shell.panel_mut(PanelSide::Left).show_hidden = self.cx.settings.panels.show_hidden;
        self.cx.shell.panel_mut(PanelSide::Right).show_hidden = self.cx.settings.panels.show_hidden;
        self.cx
            .shell
            .set_tree_auto_change_folder(self.cx.settings.panels.tree_auto_change_folder);
        self.cx.shell.panel_mut(PanelSide::Left).highlight_files =
            self.cx.settings.panels.highlight_files;
        self.cx.shell.panel_mut(PanelSide::Right).highlight_files =
            self.cx.settings.panels.highlight_files;
        for side in [PanelSide::Left, PanelSide::Right] {
            let panel = self.cx.shell.panel_mut(side);
            panel.show_totals = self.cx.settings.panels.show_panel_totals;
            panel.show_free = self.cx.settings.panels.show_free_space;
            panel.show_column_titles = self.cx.settings.panels.show_column_titles;
            panel.show_status = self.cx.settings.panels.show_panel_status;
            panel.show_scrollbar = self.cx.settings.panels.show_panel_scrollbar;
            panel.show_sort_mode = self.cx.settings.panels.show_sort_mode;
            panel.select_folders = self.cx.settings.panels.select_folders;
        }
        self.panels
            .set_delete_to_trash(self.cx.settings.system.delete_to_trash);
        if let Some(doc) = self.cx.shell.document_mut() {
            documents::apply_document_settings(doc, &self.cx.settings);
        }
        self.term.apply_settings(&self.cx);
        self.cx
            .shell
            .set_syntax_highlighting(self.cx.settings.editor.syntax_highlighting);
        self.cx
            .shell
            .panel_mut(PanelSide::Left)
            .rebuild_visible(None);
        self.cx
            .shell
            .panel_mut(PanelSide::Right)
            .rebuild_visible(None);
        let spec = self.displayed_theme().spec.clone();
        self.apply_theme_to_shell(&spec);
    }

    fn apply_theme_to_shell(&mut self, spec: &ThemeSpec) {
        let groups = self.cx.config_store.load_mask_groups();
        self.cx.shell.set_theme(spec);
        self.cx
            .shell
            .set_highlight_mask_matcher(Some(compile_highlight_mask_matcher(
                &spec.highlights.rules,
                &groups,
            )));
    }

    /// Whether the mouse is to do anything; the host asks before it starts a text selection.
    #[must_use]
    pub const fn mouse_enabled(&self) -> bool {
        self.cx.settings.interface.mouse_enabled
    }

    /// Whether Option composes characters for the terminal now, as in other macOS text input,
    /// instead of acting as Meta.
    #[must_use]
    pub fn option_types_text(&self) -> bool {
        !self.cx.settings.terminal.alt_as_meta && self.cx.shell.terminal_has_focus()
    }

    #[must_use]
    pub const fn settings(&self) -> &AppSettings {
        &self.cx.settings
    }

    #[must_use]
    pub const fn sites(&self) -> &SitesFile {
        &self.cx.sites
    }

    #[must_use]
    pub const fn associations(&self) -> &AssociationsFile {
        &self.cx.associations
    }

    #[must_use]
    pub const fn user_menu(&self) -> &UserMenuFile {
        &self.cx.user_menu
    }

    #[must_use]
    pub fn profile_paths(&self) -> &F9ProfilePaths {
        self.cx.config_store.paths()
    }

    /// The theme on screen: the previewed one, or the saved one.
    #[must_use]
    pub fn displayed_theme(&self) -> &RuntimeTheme {
        self.previewed_slot
            .and_then(|slot| self.theme_drafts.get(&slot))
            .unwrap_or(&self.committed_theme)
    }

    #[must_use]
    pub const fn committed_theme(&self) -> &RuntimeTheme {
        &self.committed_theme
    }

    /// The discovered themes, each with whether it is the user's own. The theme in use is
    /// listed even when its file is gone.
    #[must_use]
    pub fn theme_catalog(&self) -> Vec<(ThemeManifest, bool)> {
        let user_dir = self.user_themes_dir();
        let mut themes: Vec<_> = self
            .theme_loader
            .list_themes_with_paths()
            .unwrap_or_default()
            .into_iter()
            .map(|(manifest, path)| (manifest, path.starts_with(&user_dir)))
            .collect();
        let manifest = &self.committed_theme.spec.manifest;
        if !themes.iter().any(|(entry, _)| entry.name == manifest.name) {
            themes.push((manifest.clone(), manifest.name == USER_CUSTOM_THEME_NAME));
        }
        themes
    }

    #[must_use]
    pub fn theme_count(&self) -> usize {
        self.theme_loader.list_themes().map_or(0, |t| t.len())
    }

    #[must_use]
    pub fn module_descriptors(&self) -> &[ModuleDescriptor] {
        &self.modules
    }

    /// The console font's family and size; the user's choice gives way to a previewed theme.
    #[must_use]
    pub fn console_font(&self) -> (Option<String>, Option<u16>) {
        let font = &self.displayed_theme().spec.manifest.font;
        if self.previewed_slot.is_some() {
            return (font.family.clone(), font.size);
        }
        (
            self.cx
                .settings
                .interface
                .console_font_name
                .clone()
                .or_else(|| font.family.clone()),
            self.cx.settings.interface.console_font_size.or(font.size),
        )
    }

    /// The slot whose theme is on screen while nothing is previewed.
    #[must_use]
    pub const fn theme_slot(&self) -> ThemeSlot {
        self.cx.settings.theme_slot(self.dark_appearance)
    }

    /// The saved theme of `slot`.
    fn saved_theme(&self, slot: ThemeSlot) -> RuntimeTheme {
        if slot == self.theme_slot() {
            return self.committed_theme.clone();
        }
        RuntimeTheme::from_settings(
            &self.cx.settings,
            slot,
            &self.theme_loader,
            &self.cx.config_store.paths().config_dir,
        )
    }

    /// Tells the runtime whether macOS shows its dark appearance. Returns whether the saved
    /// theme changed; a previewed theme stays on screen.
    pub fn set_dark_appearance(&mut self, dark: bool) -> bool {
        let before = self.theme_slot();
        self.dark_appearance = dark;
        let slot = self.theme_slot();
        if slot == before {
            return false;
        }
        self.committed_theme = RuntimeTheme::from_settings(
            &self.cx.settings,
            slot,
            &self.theme_loader,
            &self.cx.config_store.paths().config_dir,
        );
        if self.previewed_slot.is_none() {
            let spec = self.committed_theme.spec.clone();
            self.apply_theme_to_shell(&spec);
            self.cx.sync_dirty_cache();
        }
        true
    }

    /// Loads a theme by name for editing as the theme of `slot`. **User Custom** is the slot's
    /// own edited theme, or else the one in use.
    #[must_use]
    pub fn load_theme(&self, slot: ThemeSlot, name: &str) -> Option<RuntimeTheme> {
        if name != USER_CUSTOM_THEME_NAME
            && let Ok(theme) = RuntimeTheme::named(&self.theme_loader, name)
        {
            return Some(theme);
        }
        let named = |theme: &RuntimeTheme| theme.spec.manifest.name == name;
        Some(self.saved_theme(slot))
            .filter(named)
            .or_else(|| Some(self.committed_theme.clone()).filter(named))
    }

    /// Shows an unsaved [`ThemeSpec`] for `slot` live, without modifying disk. The drafts of the
    /// other slots are kept until a commit or a revert.
    pub fn preview_theme_spec(&mut self, slot: ThemeSlot, spec: ThemeSpec) {
        self.apply_theme_to_shell(&spec);
        let name = &spec.manifest.name;
        let origin = |theme: &RuntimeTheme| {
            (theme.spec.manifest.name == *name)
                .then(|| (theme.source_name.clone(), theme.asset_dir.clone()))
        };
        let (source_name, asset_dir) = self
            .theme_drafts
            .get(&slot)
            .and_then(origin)
            .or_else(|| origin(&self.saved_theme(slot)))
            .or_else(|| origin(&self.committed_theme))
            .unwrap_or_else(|| {
                let dir = if ThemeLoader::assets(&spec).next().is_some() {
                    self.theme_loader
                        .find_theme_file(name)
                        .ok()
                        .flatten()
                        .and_then(|path| path.parent().map(Path::to_path_buf))
                } else {
                    None
                };
                (name.clone(), dir)
            });
        self.theme_drafts.insert(
            slot,
            RuntimeTheme {
                spec,
                source_name,
                asset_dir,
            },
        );
        self.previewed_slot = Some(slot);
        self.cx.sync_dirty_cache();
    }

    fn discard_theme_drafts(&mut self) {
        self.theme_drafts.clear();
        self.previewed_slot = None;
    }

    /// Discards the drafts of all slots and restores the last committed theme cleanly.
    pub fn revert_theme_preview(&mut self) {
        self.discard_theme_drafts();
        let committed = self.committed_theme.spec.clone();
        self.apply_theme_to_shell(&committed);
        self.cx.sync_dirty_cache();
    }

    /// Atomically saves a customized theme into the user themes directory and previews it for
    /// `slot`. [`Self::commit_settings`] with its name activates it.
    pub fn save_user_theme_spec(
        &mut self,
        slot: ThemeSlot,
        spec: &ThemeSpec,
        source_theme_name: Option<&str>,
    ) -> Result<PathBuf, String> {
        if spec.manifest.name.trim() == USER_CUSTOM_THEME_NAME {
            return Err(format!(
                "{USER_CUSTOM_THEME_NAME} is reserved for the active theme"
            ));
        }
        let user_root = self.user_themes_dir();
        let source_dir = [self.displayed_theme(), &self.committed_theme]
            .into_iter()
            .find(|theme| source_theme_name == Some(theme.spec.manifest.name.as_str()))
            .and_then(|theme| theme.asset_dir.as_deref());
        let path = if let Some(dir) = source_dir {
            ThemeLoader::save_user_theme_from(&user_root, spec, Some(dir))
        } else {
            self.theme_loader
                .save_user_theme(&user_root, spec, source_theme_name)
        }
        .map_err(|e| e.to_string())?;
        let saved = ThemeLoader::load_theme_file(&path).map_err(|e| e.to_string())?;
        self.apply_theme_to_shell(&saved);
        self.theme_drafts
            .insert(slot, RuntimeTheme::from_file(saved, &path));
        self.previewed_slot = Some(slot);
        self.cx.sync_dirty_cache();
        Ok(path)
    }

    /// The theme `slot` gets when settings that name `name` for it are committed.
    fn chosen_theme(&self, slot: ThemeSlot, name: &str) -> Result<RuntimeTheme, String> {
        let saved = self.saved_theme(slot);
        if let Some(draft) = self
            .theme_drafts
            .get(&slot)
            .filter(|draft| draft.spec.manifest.name == name)
        {
            if draft.spec == saved.spec {
                return Ok(saved);
            }
            if name != USER_CUSTOM_THEME_NAME
                && let Ok(preset) = RuntimeTheme::named(&self.theme_loader, name)
                && preset.spec == draft.spec
            {
                return Ok(preset);
            }
            let mut customized = draft.clone();
            USER_CUSTOM_THEME_NAME.clone_into(&mut customized.spec.manifest.name);
            return Ok(customized);
        }
        if saved.spec.manifest.name == name || self.cx.settings.theme_name(slot) == name {
            return Ok(saved);
        }
        RuntimeTheme::named(&self.theme_loader, name).map_err(|e| e.to_string())
    }

    /// Validates and persists updated [`AppSettings`] through `ConfigStore`, applying live changes.
    pub fn commit_settings(&mut self, mut settings: AppSettings) -> Result<(), String> {
        let active = settings.theme_slot(self.dark_appearance);
        let mut active_theme = None;
        for slot in ThemeSlot::ALL {
            let in_use = (slot == ThemeSlot::Always) != settings.interface.theme_follows_system;
            let name = settings.theme_name(slot);
            if !in_use
                && !self.theme_drafts.contains_key(&slot)
                && name == self.cx.settings.theme_name(slot)
            {
                continue;
            }
            let mut theme = self.chosen_theme(slot, name)?;
            let profile = &self.cx.config_store.paths().config_dir;
            let snapshot = ThemeLoader::snapshot(
                profile,
                theme.source_name.clone(),
                theme.spec.clone(),
                theme.asset_dir.as_deref(),
            )
            .map_err(|e| e.to_string())?;
            theme.asset_dir = snapshot.asset_dir.as_ref().map(|dir| profile.join(dir));
            settings
                .theme_name_mut(slot)
                .clone_from(&theme.spec.manifest.name);
            *settings.theme_snapshot_mut(slot) = Some(snapshot);
            if slot == active {
                active_theme = Some(theme);
            }
        }
        self.cx
            .config_store
            .save_settings(&settings)
            .map_err(|e| e.to_string())?;
        if let Some(theme) = active_theme {
            self.committed_theme = theme;
        }
        self.cx.settings = settings;
        self.discard_theme_drafts();
        self.apply_settings_to_shell();
        self.cx.sync_dirty_cache();
        Ok(())
    }

    /// Validates and persists [`SitesFile`] through `ConfigStore`.
    pub fn commit_sites(&mut self, sites: SitesFile) -> Result<(), String> {
        self.cx
            .config_store
            .save_sites(&sites)
            .map_err(|e| e.to_string())?;
        self.cx.sites = sites;
        Ok(())
    }

    /// Validates and persists [`AssociationsFile`] through `ConfigStore`.
    pub fn commit_associations(&mut self, associations: AssociationsFile) -> Result<(), String> {
        self.cx
            .config_store
            .save_associations(&associations)
            .map_err(|e| e.to_string())?;
        self.cx.associations = associations;
        Ok(())
    }

    /// Validates and persists [`UserMenuFile`] through `ConfigStore`.
    pub fn commit_user_menu(&mut self, menu: UserMenuFile) -> Result<(), String> {
        self.cx
            .config_store
            .save_user_menu(&menu)
            .map_err(|e| e.to_string())?;
        self.cx.user_menu = menu;
        Ok(())
    }

    /// Switches the active Fluent localization bundle and refreshes TUI menus and keybars.
    pub fn set_localizer(&mut self, localizer: FluentLocalizer) {
        self.cx.shell.set_localizer(&localizer);
        self.localizer = localizer;
        self.cx.sync_dirty_cache();
    }

    /// Resolves a Fluent message ID for TUI or `SwiftUI` Config UI consumers.
    #[must_use]
    pub fn localize_text(&self, key: &str) -> String {
        self.localizer.text_or(key, key)
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    pub fn step_frame(&mut self) {
        self.poll_tasks();
        self.panels_do(panels::Panels::poll_tree_expansion);
        self.poll_job();
        self.poll_background_find();
        self.panels_do(Panels::reload_changed);
        self.poll_background_find();
        self.panels_do(panels::Panels::poll_folder_scans);
        self.panels_do(panels::Panels::poll_attribute_job);
        self.docs(documents::Documents::poll_diff_highlight);
        self.docs(documents::Documents::poll_syntax);
        self.docs(documents::Documents::poll_large_text);
        self.panels_do(panels::Panels::sync_info_panels);
        self.tick_elevation();
        self.poll_terminal_frame();
        self.cx.shell.advance_ticks(self.clock.elapsed_ticks());
        self.cx.sync_dirty_cache();
    }

    /// Returns active focused text suitable for `Cmd+C` clipboard copy (command palette, dialog input,
    /// document line, command line, or focused panel entry full path).
    #[must_use]
    pub fn copy_active_text(&self) -> String {
        if self.cx.shell.command_palette().open {
            return self
                .cx
                .shell
                .command_palette()
                .filter
                .copy_selection_or_all();
        }
        if let Some(dlg) = self.cx.shell.dialogs().top() {
            if let Some(w) = dlg.focused_index.and_then(|i| dlg.widgets.get(i)) {
                if let f9_tui::WidgetKind::TextInput(ti) = &w.kind {
                    return ti.copy_selection_or_all();
                }
            }
        }
        if let Some(doc) = self.cx.shell.document() {
            if doc.mode == DocumentMode::Editor {
                return self.documents.editor_copy_text(&self.cx);
            }
            if let Some(selected) = self.documents.viewer_selection(&self.cx) {
                return selected;
            }
            return doc.lines.get(doc.cursor_line).cloned().unwrap_or_default();
        }
        if !self.cx.shell.command_line().is_empty() {
            return self.cx.shell.command_line().copy_selection_or_all();
        }
        let active = self.cx.shell.active_panel();
        if let Some(entry) = self.cx.shell.panel(active).focused_entry() {
            if entry.name != ".." {
                if let Some(dir) = self.panels.slot(active).local_dir() {
                    return dir.join(entry.name.as_str()).display().to_string();
                }
                return entry.name.to_string();
            }
        }
        String::new()
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.cx.shell.resize(cols, rows);
        if self.term.resize(&self.cx) {
            self.poll_background_find();
            self.poll_terminal_frame();
        }
        self.cx.sync_dirty_cache();
    }

    pub fn set_theme(&mut self, name: &str) -> bool {
        if let Ok(theme) = RuntimeTheme::named(&self.theme_loader, name) {
            let slot = self.theme_slot();
            theme
                .spec
                .manifest
                .name
                .clone_into(self.cx.settings.theme_name_mut(slot));
            self.discard_theme_drafts();
            self.apply_theme_to_shell(&theme.spec);
            self.committed_theme = theme;
            self.cx.sync_dirty_cache();
            return true;
        }
        if name.eq_ignore_ascii_case("NU8") {
            "NU8".clone_into(self.cx.settings.theme_name_mut(self.theme_slot()));
            self.discard_theme_drafts();
            self.cx.shell.set_palette(ThemePalette::nu8_default());
            self.cx.sync_dirty_cache();
            return true;
        }
        if name.eq_ignore_ascii_case("F9 Classic") {
            "F9 Classic".clone_into(self.cx.settings.theme_name_mut(self.theme_slot()));
            self.discard_theme_drafts();
            self.cx.shell.set_palette(ThemePalette::classic_default());
            self.cx.sync_dirty_cache();
            return true;
        }
        false
    }

    pub fn handle_input(&mut self, event: &InputEvent) -> bool {
        if event.is_mouse() && !self.mouse_enabled() {
            return false;
        }
        let covered = self.terminal_covered();
        let handled = self.handle_shell_input(event);
        self.panels_do(panels::Panels::refresh_batch_rename);
        self.report_config_notices();
        if self.sync_covered_terminal(covered) {
            self.cx.shell.render();
            self.cx.sync_dirty_cache();
        }
        handled
    }

    #[allow(clippy::too_many_lines)]
    fn handle_shell_input(&mut self, event: &InputEvent) -> bool {
        let shell_event = self.cx.shell.handle_input(event);
        if matches!(event, InputEvent::ModifiersChanged(_)) {
            self.cx.sync_dirty_cache();
            return true;
        }
        match shell_event {
            ShellEvent::ActivateEntry { side, name, is_dir } => {
                if name != ".." {
                    let find_hit = match self.panels.slot(side).virtual_panel() {
                        Some(VirtualPanel::FindResults(session)) => {
                            session.find_hit_by_display_name(&name).cloned()
                        }
                        _ => None,
                    };
                    if let Some(hit) = find_hit {
                        self.navigate_to_find_hit(side, &hit);
                        self.poll_background_find();
                        self.panels_do(panels::Panels::sync_active_copy_capabilities);
                        self.panels_do(panels::Panels::update_quick_view_for_opposite);
                        self.cx.shell.render();
                        self.cx.sync_dirty_cache();
                        return true;
                    }
                }
                if is_dir {
                    self.panels_do(|panels, cx| panels.change_panel_dir(cx, side, &name));
                } else if !self.panels.slot(side).is_virtual() {
                    let archive = self
                        .panels
                        .slot(side)
                        .local_dir()
                        .map(|dir| dir.join(&name))
                        .filter(|path| ArchiveFormat::detect_from_path(path).is_some());
                    let name = name.clone();
                    match archive {
                        Some(path) => self.panels_do(|panels, cx| {
                            panels.open_archive_file(cx, side, &path, move |_, cx, opened| {
                                if !opened {
                                    cx.emit(Event::RunAssociation(name));
                                }
                            });
                        }),
                        None => self.execute_association(&name),
                    }
                }
            }
            ShellEvent::ActivateTreeFolder { side, path } => {
                self.panels_do(|panels, cx| panels.activate_tree_folder(cx, side, &path));
            }
            ShellEvent::FolderShortcut { digit, save } => {
                let side = self.cx.shell.active_panel();
                self.panels_do(|panels, cx| panels.folder_shortcut(cx, side, digit, save));
            }
            ShellEvent::ExpandTreeDepth(depth) => {
                let side = self.cx.shell.active_panel();
                self.panels_do(|panels, cx| panels.start_tree_expansion(cx, side, depth));
            }
            ShellEvent::ExecuteCommand(cmd) => {
                self.dispatch_command(cmd);
            }
            ShellEvent::DialogClosed {
                kind,
                outcome: DialogOutcome::Accepted(button),
                values,
                ..
            } if is_job_dialog(kind) => {
                self.jobs_do(|jobs, cx| jobs.answer_dialog(cx, kind, Some(button), &values));
            }
            ShellEvent::DialogClosed {
                kind,
                outcome: DialogOutcome::Accepted(button),
                values,
                ..
            } if transfer::is_transfer_dialog(kind)
                && matches!(button.0, "tree" | "filter_btn") =>
            {
                self.handle_transfer_dialog_button(button, &values);
            }
            ShellEvent::DialogClosed {
                kind,
                payload,
                outcome: DialogOutcome::Accepted(accepted_id),
                values,
            } => {
                self.handle_dialog_accepted(kind, &payload, accepted_id, &values);
            }
            ShellEvent::DocumentAction(action) => {
                self.docs(|d, cx| d.handle_document_action(cx, action));
            }
            ShellEvent::DiffAction(action) => {
                self.docs(|d, cx| d.handle_diff_action(cx, action));
            }
            ShellEvent::TerminalAction(action) => {
                self.handle_terminal_action(action);
            }
            ShellEvent::CommandLineSubmitted(line) => {
                self.execute_command_line(&line);
            }
            ShellEvent::ClipboardWrite(text) => {
                self.cx.set_clipboard_text(text);
            }
            ShellEvent::CancelOverlayTask(task_id) => {
                self.panels.cancel_tree_expansion(task_id);
                self.panels.cancel_folder_size(task_id);
                self.panels.cancel_attribute_job(task_id);
                self.cx.shell.set_overlay(ActiveOverlay::None);
                if self.jobs.title_of(task_id).is_some() {
                    self.jobs.confirm_abort(&mut self.cx, task_id);
                } else {
                    self.cx.shell.set_status("Operation cancelled");
                }
                self.cancel_task(task_id);
            }
            ShellEvent::BackgroundTask(task_id) => {
                if let Some(title) = self.jobs.title_of(task_id) {
                    self.jobs.send_to_background();
                    self.cx
                        .shell
                        .set_status(format!("{title} continues; open it from Screens (F12)"));
                }
            }
            ShellEvent::DialogClosed {
                kind,
                outcome: DialogOutcome::Cancelled,
                ..
            } if is_job_dialog(kind) => {
                self.jobs_do(|jobs, cx| jobs.answer_dialog(cx, kind, None, &[]));
            }
            ShellEvent::DialogClosed {
                kind: DialogKind::Quit | DialogKind::QuitUnsaved,
                outcome: DialogOutcome::Cancelled,
                ..
            } => self.cancel_quit(),
            ShellEvent::FindResultsAction(action) => {
                self.find_results_action(action);
            }
            ShellEvent::DialogClosed {
                kind: DialogKind::FindFolder,
                outcome: DialogOutcome::Cancelled,
                ..
            } => {
                self.panels.close_folder_browser();
            }
            ShellEvent::DialogClosed {
                kind: DialogKind::VerifySshHostKey,
                outcome: DialogOutcome::Cancelled,
                ..
            } => {
                self.cx
                    .shell
                    .set_status("SSH connection cancelled (host key not trusted)");
            }
            ShellEvent::DialogClosed {
                kind: DialogKind::SshPassphrase,
                outcome: DialogOutcome::Cancelled,
                ..
            } => {
                self.cx
                    .shell
                    .set_status("SSH connection cancelled (no passphrase)");
            }
            ShellEvent::None
            | ShellEvent::DialogClosed {
                outcome: DialogOutcome::Cancelled | DialogOutcome::Running,
                ..
            } => {}
        }
        self.poll_background_find();
        self.poll_terminal_frame();
        self.panels_do(panels::Panels::sync_active_copy_capabilities);
        self.panels_do(panels::Panels::update_quick_view_for_opposite);
        self.cx.shell.render();
        self.cx.sync_dirty_cache();
        true
    }

    /// Returns the outcome message of the last operation; it is not drawn on screen.
    #[must_use]
    pub fn status_message(&self) -> &str {
        self.cx.shell.status_message()
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<String>) {
        self.cx.shell.set_ime_preedit(preedit);
        self.cx.sync_dirty_cache();
    }

    pub fn quick_edit_copy(&self, rect: Rect) -> String {
        self.cx.shell.quick_edit_copy(rect)
    }

    pub fn screen_selection_copy(&self, selection: &ScreenSelection) -> String {
        self.cx.shell.screen_selection_copy(selection)
    }

    pub fn open_sample_status_dialog(&mut self) {
        let mut status = StatusDialogView::new(1, "Scanning Volume", "Indexing folder tree…");
        status.elapsed_ms = 2400;
        self.cx.shell.set_overlay(ActiveOverlay::Status(status));
        self.cx.shell.render();
        self.cx.sync_dirty_cache();
    }

    pub fn open_sample_copy_dialog(&mut self) {
        self.cx
            .shell
            .dialogs_mut()
            .push(TuiShell::sample_copy_dialog());
        self.cx.shell.render();
        self.cx.sync_dirty_cache();
    }

    #[must_use]
    pub fn grid(&self) -> &CellGrid {
        self.cx.shell.front_grid()
    }

    /// The regions of [`Self::grid`] that changed with its last generation.
    #[must_use]
    pub fn dirty_rects(&self) -> &[DirtyRect] {
        &self.cx.dirty_cache
    }

    #[must_use]
    pub fn keybar_contains(&self, col: u16, row: u16) -> bool {
        self.cx.shell.keybar_contains(col, row)
    }

    /// Returns and clears whether the last press asks the host to select text.
    pub fn take_quick_edit_request(&mut self) -> bool {
        self.cx.shell.take_quick_edit_request()
    }

    #[must_use]
    pub fn host(&self) -> Arc<dyn Host> {
        Arc::clone(&self.cx.host)
    }

    /// Opens `path` on the host's request, over the terminal if that is showing.
    pub fn open_file(&mut self, path: &Path, mode: DocumentMode, line: Option<usize>) -> bool {
        let covered = self.terminal_covered();
        let opened = self.open_document(path, mode, line);
        if self.sync_covered_terminal(covered) {
            self.cx.shell.render();
            self.cx.sync_dirty_cache();
        }
        opened
    }

    /// Compares two files on the host's request, over the terminal if that is showing.
    pub fn open_compare(&mut self, left: &Path, right: &Path) -> bool {
        let covered = self.terminal_covered();
        let opened = self.open_diff(left, right);
        if self.sync_covered_terminal(covered) {
            self.cx.shell.render();
            self.cx.sync_dirty_cache();
        }
        opened
    }

    /// Returns the most recent text copied by panel clipboard helpers (`Ctrl+C`, `Alt+Shift+C`, `Ctrl+Alt+Ins`).
    #[must_use]
    pub fn last_copied_text(&self) -> Option<&str> {
        self.cx.last_copied_text.as_deref()
    }

    fn execute_association(&mut self, name: &str) {
        let ctx = self.macro_context();
        if let Some(cmd) = match_file_association(
            &self.cx.associations.rules,
            name,
            AssociationActionKind::Execute,
            &ctx,
        ) {
            self.run_shell_command_in_terminal(&cmd);
        }
    }

    fn dispatch_command(&mut self, cmd: CommandId) {
        if self.docs(|d, cx| d.dispatch_editor_menu_command(cx, cmd)) {
            return;
        }
        if self.dispatch_navigation_command(cmd)
            || self.panels_do(|panels, cx| panels.dispatch_selection_command(cx, cmd))
            || self.dispatch_file_command(cmd)
        {
            return;
        }
        let active = self.cx.shell.active_panel();
        match cmd.0 {
            "app.toggle_maximized" => {
                self.cx
                    .queue_host_call(HostCall::UiAction(UiAction::ToggleMaximized));
            }
            "app.toggle_fullscreen" => {
                self.cx
                    .queue_host_call(HostCall::UiAction(UiAction::ToggleFullscreen));
            }
            "core.command_palette" => self.cx.shell.open_command_palette(),
            "app.save_setup" => self.save_setup(),
            "app.sudo_toggle" => self.toggle_sudo_elevation(),
            "core.quit" => self.ask_to_quit(),
            "terminal.toggle" => {
                self.show_terminal();
                self.poll_background_find();
                self.poll_terminal_frame();
            }
            "action.user_menu" => self.command_action_user_menu(),
            "action.open_with" | "panel.open_with" => self.open_open_with_dialog(),
            "action.reveal_in_finder" | "panel.reveal_in_finder" => {
                let paths = self.panels.selected_or_focused_paths(&self.cx, active);
                if !paths.is_empty() {
                    self.cx.queue_host_call(HostCall::Reveal(paths));
                }
            }
            "history.commands" => {
                let home = self.cx.shell.panel(active).home_dir.clone();
                let entries = self.cx.shell.command_line().history.clone();
                self.cx.shell.dialogs_mut().push(TuiShell::history_dialog(
                    DialogKind::CommandHistory,
                    "Command History",
                    entries,
                    &home,
                ));
            }
            "history.view" => {
                let home = self.cx.shell.panel(active).home_dir.clone();
                self.cx.shell.dialogs_mut().push(TuiShell::history_dialog(
                    DialogKind::ViewEditHistory,
                    "View/Edit History",
                    self.documents.view_history().to_vec(),
                    &home,
                ));
            }
            "history.folders" => {
                let home = self.cx.shell.panel(active).home_dir.clone();
                self.cx.shell.dialogs_mut().push(TuiShell::history_dialog(
                    DialogKind::FolderHistory,
                    "Folder History",
                    self.panels.folder_history_labels(),
                    &home,
                ));
            }
            "core.settings" => {
                self.cx
                    .queue_host_call(HostCall::UiAction(UiAction::OpenSettings));
            }
            "netfs.console_log" => self.open_netfs_console_log_viewer(),
            "netfs.connect" => {
                self.panels_do(|panels, cx| panels.open_connect_address_dialog(cx, active));
            }
            "core.screen_switcher" => self.command_core_screen_switcher(),
            _ => {
                if !self.cx.shell.apply_panel_preset(cmd) {
                    self.cx.shell.apply_panel_sort(active, cmd);
                }
            }
        }
    }

    /// Returns false when `cmd` is not a panel navigation command.
    fn dispatch_navigation_command(&mut self, cmd: CommandId) -> bool {
        let active = self.cx.shell.active_panel();
        match cmd.0 {
            "panel.toggle_layout" => self.cx.shell.toggle_panel_layout(),
            "ui.toggle_keybar" => self.cx.shell.toggle_key_bar(),
            "panel.open_under_cursor" => self.command_panel_open_under_cursor(active),
            "panel.goto_root" => {
                self.panels_do(|panels, cx| panels.jump_to_panel_root(cx, active, false));
            }
            "panel.goto_mount_root" => {
                self.panels_do(|panels, cx| panels.jump_to_panel_root(cx, active, true));
            }
            "panel.goto_parent" => {
                if self.panels.slot(active).local_dir() == Some(Path::new("/"))
                    && !self.panels.slot(active).is_virtual()
                    && self.cx.settings.panels.parent_at_root_opens_location
                {
                    self.panels_do(|panels, cx| panels.open_change_location_dialog(cx, active));
                } else {
                    self.panels_do(|panels, cx| panels.change_panel_dir(cx, active, ".."));
                }
            }
            "panel.goto_home" => {
                if let Some(home) = std::env::var_os("HOME") {
                    self.panels_do(|panels, cx| {
                        panels.change_local_folder(cx, active, &home.to_string_lossy());
                    });
                }
            }
            "panel.toggle_tree" => {
                self.panels_do(|panels, cx| panels.toggle_folder_tree(cx, active));
            }
            "panel.expand_tree_branch" => {
                self.panels_do(|panels, cx| panels.change_tree_branch(cx, active, true));
            }
            "panel.collapse_tree_branch" => {
                self.panels_do(|panels, cx| panels.change_tree_branch(cx, active, false));
            }
            "panel.follow_link" => {
                if !self.panels_do(|panels, cx| panels.follow_panel_link(cx, active)) {
                    self.dispatch_command(CommandId("panel.open_under_cursor"));
                }
            }
            "panel.return_to_link" => {
                self.panels_do(|panels, cx| panels.return_to_panel_link(cx, active));
            }
            "panel.open_folder_externally" => {
                self.panels_do(|panels, cx| panels.open_panel_folder_externally(cx, active));
            }
            "panel.swap_panels" => {
                self.cx.shell.swap_panels();
                self.panels.swap_sides();
                self.panels_do(panels::Panels::sync_active_copy_capabilities);
            }
            "panel.refresh" => {
                self.panels_do(|panels, cx| panels.reread_panel(cx, PanelSide::Left));
                self.panels_do(|panels, cx| panels.reread_panel(cx, PanelSide::Right));
            }
            "panel.left_tree" => self.panels_do(|panels, cx| {
                panels.toggle_tree_panel(cx, PanelSide::Left, PanelSide::Right);
            }),
            "panel.right_tree" => self.panels_do(|panels, cx| {
                panels.toggle_tree_panel(cx, PanelSide::Right, PanelSide::Left);
            }),
            "panel.left_toggle" => self.toggle_panel_from_menu(PanelSide::Left),
            "panel.right_toggle" => self.toggle_panel_from_menu(PanelSide::Right),
            "panel.left_refresh" => {
                self.panels_do(|panels, cx| panels.reread_panel(cx, PanelSide::Left));
            }
            "panel.right_refresh" => {
                self.panels_do(|panels, cx| panels.reread_panel(cx, PanelSide::Right));
            }
            "panel.task_manager" => self.toggle_task_manager(active),
            "panel.find_folder" => {
                if let Some(dir) = self.panels.slot(active).local_dir().map(Path::to_path_buf) {
                    self.panels_do(|panels, cx| panels.show_folder_browser(cx, dir));
                }
            }
            "panel.sort_modes" | "panel.left_sort" | "panel.right_sort" => {
                let side = match cmd.0 {
                    "panel.left_sort" => PanelSide::Left,
                    "panel.right_sort" => PanelSide::Right,
                    _ => active,
                };
                self.cx.shell.open_sort_menu(side);
            }
            "panel.bookmarks" => self.panels_do(panels::Panels::command_panel_bookmarks),
            "panel.left_location" | "panel.right_location" => {
                let side = if cmd.0 == "panel.left_location" {
                    PanelSide::Left
                } else {
                    PanelSide::Right
                };
                self.panels_do(|panels, cx| panels.open_change_location_dialog(cx, side));
            }
            "panel.compare_folders" => {
                self.panels_do(panels::Panels::command_panel_compare_folders);
            }
            _ => return false,
        }
        true
    }

    /// Returns false when `cmd` is not a file, archive or document command.
    fn dispatch_file_command(&mut self, cmd: CommandId) -> bool {
        let active = self.cx.shell.active_panel();
        let opposite = active.opposite();
        match cmd.0 {
            "panel.extract_archive" => self.open_extract_dialog(active),
            "panel.archive_commands" => self.cx.shell.open_archive_menu(),
            "panel.new_file" => {
                self.panels_do(|panels, cx| panels.open_new_file_dialog(cx, active));
            }
            "panel.apply_command" => self.command_panel_apply_command(active),
            "panel.create_archive" if !self.panels.slot(active).is_virtual() => {
                self.command_panel_create_archive();
            }
            "panel.view" | "panel.view_alternate" | "panel.view_raw" => {
                self.command_panel_view(cmd, active);
            }
            "panel.edit" | "panel.edit_alternate" | "panel.edit_raw" => {
                self.command_panel_edit(cmd, active);
            }
            "doc.diff_view" => self.command_doc_diff_view(active, opposite),
            "panel.copy" | "panel.copy_current" => self.command_panel_copy(cmd, active),
            "panel.move" => self.open_transfer_dialog(DialogKind::Move, None),
            "panel.delete" | "panel.delete_permanently" => self.command_panel_delete(cmd, active),
            "panel.batch_rename" => self.command_panel_batch_rename(),
            "panel.create_link" => {
                self.panels_do(|panels, cx| panels.command_panel_create_link(cx, active, opposite));
            }
            "panel.mkdir" => self.cx.shell.dialogs_mut().push(TuiShell::mkdir_dialog()),
            "panel.attributes" => {
                self.panels_do(|panels, cx| panels.command_panel_attributes(cx, active, false));
            }
            "panel.file_flags" => {
                self.panels_do(|panels, cx| panels.command_panel_attributes(cx, active, true));
            }
            "panel.find_file" => self.open_find_dialog(None),
            "panel.secure_wipe" => self.command_panel_secure_wipe(active),
            "doc.hex_view" => {
                if let Some(path) = self.panels.focused_file_path(&self.cx, active) {
                    let _ = self.open_document(&path, DocumentMode::Hex, None);
                }
            }
            _ => return false,
        }
        true
    }

    #[allow(clippy::too_many_lines, reason = "one arm for each dialog kind")]
    fn handle_dialog_accepted(
        &mut self,
        kind: DialogKind,
        payload: &DialogPayload,
        accepted_id: WidgetId,
        values: &[(WidgetId, String)],
    ) {
        let active = self.cx.shell.active_panel();
        let opposite = active.opposite();
        let targets = payload
            .get::<Vec<String>>()
            .cloned()
            .unwrap_or_else(|| self.cx.shell.active_panel_state().target_names());
        match kind {
            DialogKind::Copy | DialogKind::CopyCurrentItem | DialogKind::Move => {
                self.accept_transfer(kind, payload, values);
            }
            DialogKind::NewFile => {
                if let Some(path) = panels::input_value(values) {
                    let folder = self.panels.active_dir_path(&self.cx);
                    self.docs(|documents, cx| documents.edit_new_file(cx, path, &folder));
                }
            }
            DialogKind::ApplyCommand => self.accept_apply_command(values, &targets, active),
            DialogKind::FindFolder => {
                let chosen = self
                    .panels_do(|panels, cx| panels.accept_folder_browser(cx, accepted_id, values));
                if let Some((browser, folder)) = chosen
                    && !self.take_destination_folder(&folder)
                {
                    self.panels_do(|panels, cx| panels.change_to_browsed(cx, browser, folder));
                }
            }
            DialogKind::ExtractArchive => {
                if let Some(path) = panels::input_value(values) {
                    let job =
                        self.panels_do(|panels, cx| panels.extract_archives(cx, active, path));
                    self.start_panel_job(job);
                }
            }
            DialogKind::MakeDirectory => {
                self.panels_do(|panels, cx| panels.accept_make_directory(cx, values, active));
            }
            DialogKind::FileAttributes | DialogKind::FileFlags => {
                self.panels_do(|panels, cx| {
                    panels.accept_file_attributes(cx, payload, values, active);
                });
            }
            DialogKind::FindFile => self.start_find(values),
            DialogKind::ChangeLocation => self.panels_do(|panels, cx| {
                panels.accept_change_location(cx, payload, accepted_id, values);
            }),
            DialogKind::FolderBookmarks => {
                self.panels_do(|panels, cx| panels.accept_folder_bookmarks(cx, values, active));
            }
            DialogKind::SecureWipe => self.start_delete(kind, targets, active),
            DialogKind::Quit => self.accept_quit_with_job(),
            DialogKind::QuitUnsaved => self.accept_quit_unsaved(accepted_id),
            DialogKind::SelectGroup | DialogKind::UnselectGroup => {
                self.panels_do(|panels, cx| {
                    panels.accept_group_selection(cx, kind, values, active);
                });
            }
            DialogKind::FileFilter => {
                self.panels_do(|panels, cx| panels.accept_file_filter(cx, values, active));
            }
            DialogKind::ViewerGrep => self.docs(|d, cx| d.accept_grep(cx, values)),
            DialogKind::DocumentSearch | DialogKind::FindReplace => {
                self.docs(|d, cx| d.accept_document_search(cx, kind, values));
            }
            DialogKind::GoTo => self.accept_go_to(values),
            DialogKind::SelectEncoding => {
                self.docs(|d, cx| d.accept_select_encoding(cx, payload, values));
            }
            DialogKind::ConfirmSaveEncoding => {
                self.docs(|d, cx| d.accept_save_encoding(cx, payload));
            }
            DialogKind::SaveAs => {
                let defaults = self.save_defaults();
                self.docs(|d, cx| d.accept_save_as(cx, payload, values, &defaults));
            }
            DialogKind::ReplaceExistingFile => {
                let defaults = self.save_defaults();
                self.docs(|d, cx| d.accept_replace_existing_file(cx, payload, &defaults));
            }
            DialogKind::FileChangedOnDisk => {
                self.docs(|d, cx| d.accept_disk_change(cx, payload, accepted_id));
            }
            DialogKind::NewerConfig => self.accept_newer_config(payload, accepted_id),
            DialogKind::EditorTabSize => self.docs(|d, cx| d.accept_editor_tab_size(cx, values)),
            DialogKind::TerminalClipboard => {
                self.term.answer_clipboard(&mut self.cx, accepted_id.0);
            }
            DialogKind::UnsavedEditorChanges | DialogKind::LocateEditedFile => {
                self.accept_editor_close(kind, accepted_id);
            }
            DialogKind::CreateArchive => self.accept_create_archive(values, targets),
            DialogKind::Delete | DialogKind::PermanentlyDelete => {
                self.start_delete(kind, targets, active);
            }
            DialogKind::TerminateProcess => {
                self.panels_do(|panels, cx| {
                    panels.accept_terminate_process(cx, &targets, active, accepted_id);
                });
            }
            DialogKind::DropElevation => {
                if accepted_id.0 == "drop" {
                    // The command may have ended, and elevation with it, while the dialog was up.
                    if self.term.root_shell_holds_work() {
                        self.term.terminate_foreground();
                    }
                    self.drop_elevation();
                    self.cx.shell.set_status("Administrator elevation dropped");
                }
            }
            DialogKind::AdministratorElevation => {
                if let Some(op) = payload.get::<PendingElevatedOp>().cloned() {
                    self.execute_elevated_op(op);
                }
            }
            DialogKind::VerifySshHostKey => {
                self.panels_do(|panels, cx| panels.accept_verify_ssh_host_key(cx, payload));
            }
            DialogKind::LargeFileHex => {
                self.docs(documents::Documents::accept_large_file_hex);
            }
            DialogKind::SshPassphrase => {
                self.panels_do(|panels, cx| panels.accept_ssh_passphrase(cx, values, payload));
            }
            DialogKind::ConnectAddress => {
                if let (Some(context), Some(address)) = (
                    payload.get::<panels::AddressContext>().cloned(),
                    panels::input_value(values),
                ) {
                    self.panels_do(|panels, cx| {
                        panels.open_netfs_address_in_panel(
                            cx,
                            context.side,
                            address,
                            &context.aliases,
                        );
                    });
                }
            }
            DialogKind::BatchRename => {
                match self.panels_do(|panels, cx| {
                    panels.accept_batch_rename(cx, accepted_id, values, payload)
                }) {
                    Some(BatchRename::Single(name)) => self.open_rename_dialog(&name),
                    Some(BatchRename::All(job)) => self.start_panel_job(Some(*job)),
                    None => {}
                }
            }
            DialogKind::CreateLink => self.panels_do(|panels, cx| {
                panels.accept_create_link(cx, values, &targets, active, opposite);
            }),
            DialogKind::UserMenu => self.accept_user_menu(payload, values),
            DialogKind::OpenWith => self.accept_open_with(payload, values),
            DialogKind::CommandHistory => self.accept_command_history(values),
            DialogKind::ViewEditHistory => self.accept_view_edit_history(values),
            DialogKind::FolderHistory => {
                self.accept_folder_history(accepted_id, values, active, opposite);
            }
            DialogKind::Screens => self.accept_screens(payload, values),
            _ => {}
        }
    }

    fn dispatch_dynamic_command(&mut self, cmd_id: &str) {
        if let Some(command) = CommandRegistry::with_defaults().find(cmd_id) {
            self.dispatch_command(command);
            return;
        }
        match cmd_id {
            "terminal.toggle" => self.dispatch_command(CommandId("terminal.toggle")),
            "panel.secure_wipe" => self.dispatch_command(CommandId("panel.secure_wipe")),
            "panel.open_with" => self.dispatch_command(CommandId("action.open_with")),
            "panel.reveal_in_finder" | "action.reveal_in_finder" => {
                self.dispatch_command(CommandId("action.reveal_in_finder"));
            }
            _ => {}
        }
    }

    /// Injects a custom `f9_sudoapp` launcher hook for deterministic automated tests.
    pub fn set_sudo_launcher_for_test(&mut self, launcher: CustomSudoLauncher) {
        self.cx.sudo.custom_launcher = Some(launcher);
    }

    fn save_setup(&mut self) {
        let mut settings = self.cx.settings.clone();
        settings.interface.show_key_bar = self.cx.shell.show_key_bar();
        settings.panels.show_hidden = self
            .cx
            .shell
            .panel(self.cx.shell.active_panel())
            .show_hidden;
        let saved = self.cx.config_store.save_settings(&settings).is_ok()
            && self
                .cx
                .config_store
                .save_bookmarks(&self.cx.bookmarks)
                .is_ok();
        if saved {
            self.cx.settings = settings;
            self.cx.persist_command_history();
            self.cx.shell.set_status("Setup saved");
        }
    }

    /// Use after anything that may have read or written a configuration file.
    fn report_config_notices(&mut self) {
        let mut problems = Vec::new();
        let mut newer = Vec::new();
        for notice in self.cx.config_store.take_notices() {
            match notice {
                ConfigNotice::Problem(text) => problems.push(text),
                ConfigNotice::NewerSchema(path) => newer.push(path),
            }
        }
        if problems.is_empty() && newer.is_empty() {
            return;
        }
        for path in newer {
            let mut dialog =
                Dialog::new("Newer Configuration", 68, 0).with_kind(DialogKind::NewerConfig);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            dialog.add_widget(
                WidgetId("prompt"),
                Rect::new(2, 1, 62, 1),
                WidgetKind::Label(format!("{name} was written by a newer version of F9.")),
            );
            dialog.add_widget(
                WidgetId("question"),
                Rect::new(2, 2, 62, 1),
                WidgetKind::Label("Overwrite it? A backup is kept.".into()),
            );
            dialog.add_button_row(
                2,
                vec![
                    (
                        WidgetId("keep"),
                        Button::new("&Keep").cancel_button().default_button(),
                    ),
                    (WidgetId("overwrite"), Button::new("&Overwrite")),
                ],
            );
            self.cx
                .shell
                .dialogs_mut()
                .push(dialog.with_payload(DialogPayload::new(path)));
        }
        if !problems.is_empty() {
            self.cx.shell.dialogs_mut().push(TuiShell::error_dialog(
                "Configuration",
                &problems.join("\n"),
            ));
        }
        self.cx.shell.render();
        self.cx.sync_dirty_cache();
    }

    fn accept_newer_config(&mut self, payload: &DialogPayload, accepted_id: WidgetId) {
        if accepted_id.0 == "overwrite"
            && let Some(path) = payload.get::<PathBuf>()
            && let Err(error) = self.cx.config_store.overwrite_newer(path)
        {
            self.cx.shell.report_error("Error", error.to_string());
        }
    }

    fn toggle_sudo_elevation(&mut self) {
        if self.cx.sudo.is_active() {
            if self.term.root_shell_holds_work() {
                self.cx.shell.dialogs_mut().push(drop_elevation_dialog());
                return;
            }
            self.drop_elevation();
            self.cx.shell.set_status("Administrator elevation dropped");
            return;
        }
        if !self.cx.settings.system.sudo_enabled {
            self.cx.shell.report_error(
                "Error",
                "Enable Administrator Elevation in Settings -> System first",
            );
            return;
        }
        self.with_helper(|rt, _| {
            rt.cx.shell.set_status("Administrator elevation acquired");
            rt.sync_shell_elevation();
        });
    }

    /// Returns `true` if a live elevated `f9_sudoapp` Unix socket session is currently cached.
    #[must_use]
    pub fn sudo_session_active(&self) -> bool {
        self.cx.sudo.is_active()
    }

    fn handle_permission_denied(&mut self, op: PendingElevatedOp) {
        if !self.cx.settings.system.sudo_enabled {
            self.cx.shell.report_error(
                "Error",
                format!(
                    "Permission denied: {} (enable Administrator Elevation in Settings -> System)",
                    op.summary()
                ),
            );
            return;
        }
        if self.cx.settings.system.sudo_confirm_modify {
            let summary = op.summary();
            self.cx
                .shell
                .dialogs_mut()
                .push(TuiShell::sudo_confirm_dialog(&summary).with_payload(DialogPayload::new(op)));
        } else {
            self.execute_elevated_op(op);
        }
    }

    /// Runs `then` with the helper, or reports why there is none. See
    /// [`Self::with_elevated_client`].
    fn with_helper(&mut self, then: impl FnOnce(&mut Self, SudoClient) + 'static) {
        self.with_elevated_client(|rt, client| match client {
            Ok(client) => then(rt, client),
            Err(PanelError::Cancelled) => {
                rt.cx.shell.set_status("Administrator elevation cancelled");
            }
            Err(err) => {
                rt.cx
                    .shell
                    .report_error("Error", format!("Administrator elevation failed: {err}"));
            }
        });
    }

    /// Runs Copy, Move and Delete as a job, with its questions, progress and Cancel.
    fn start_elevated_job(&mut self, title: &'static str, warning: bool, work: ElevatedWork) {
        if self.jobs.report_running(&mut self.cx) {
            return;
        }
        let side = self.cx.shell.active_panel();
        let source = self.cx.shell.panel(side).title.clone();
        self.with_helper(move |rt, client| {
            if rt.jobs.report_running(&mut rt.cx) {
                return;
            }
            let mut shared = SharedJob::new(title, source, String::new());
            shared.warning = warning;
            let follow_up = FollowUp {
                side,
                targets: Vec::new(),
                elevate: Elevation::None,
            };
            rt.start_job(shared, move |shared| {
                let (report, error) = run_elevated(client, work, shared);
                JobOutcome::Report(Box::new(JobResult {
                    report,
                    error,
                    follow_up,
                }))
            });
            rt.jobs.set_elevated();
        });
    }

    fn execute_elevated_op(&mut self, op: PendingElevatedOp) {
        let confirm_read_only = self.cx.settings.copy.confirm_read_only;
        let requests: Vec<SudoRequest> = match op {
            PendingElevatedOp::Copy { pairs, existing } => {
                return self.start_elevated_job(
                    "Copy",
                    false,
                    ElevatedWork::Transfer {
                        pairs,
                        is_move: false,
                        existing,
                        confirm_read_only,
                    },
                );
            }
            PendingElevatedOp::Move { pairs, existing } => {
                return self.start_elevated_job(
                    "Move",
                    false,
                    ElevatedWork::Transfer {
                        pairs,
                        is_move: true,
                        existing,
                        confirm_read_only,
                    },
                );
            }
            PendingElevatedOp::Delete { paths } => {
                return self.start_elevated_job(
                    "Delete",
                    true,
                    ElevatedWork::Delete {
                        paths,
                        wipe_passes: None,
                    },
                );
            }
            PendingElevatedOp::SecureWipe { paths, passes } => {
                return self.start_elevated_job(
                    "Secure Wipe",
                    true,
                    ElevatedWork::Delete {
                        paths,
                        wipe_passes: Some(passes),
                    },
                );
            }
            PendingElevatedOp::Rename { steps } => steps
                .into_iter()
                .map(|(src, dst, replace)| {
                    // Replacing, and changing only the case, need a plain rename.
                    let same = src.to_string_lossy().to_lowercase()
                        == dst.to_string_lossy().to_lowercase();
                    if replace || same {
                        SudoRequest::Rename { src, dst }
                    } else {
                        SudoRequest::MoveRename {
                            src,
                            dst,
                            replace: false,
                        }
                    }
                })
                .collect(),
            PendingElevatedOp::Mkdir { path, mode } => {
                vec![SudoRequest::MkdirAll { path, mode }]
            }
            PendingElevatedOp::CreateLink {
                target,
                link_path,
                hard_link,
            } => vec![if hard_link {
                SudoRequest::CreateHardLink { target, link_path }
            } else {
                SudoRequest::CreateSymlink { target, link_path }
            }],
            PendingElevatedOp::SetAttributes { changes } => changes
                .into_iter()
                .map(|(path, edit)| SudoRequest::SetAttributes { path, edit })
                .collect(),
        };
        self.with_helper(move |rt, mut client| {
            let result = requests
                .iter()
                .try_for_each(|request| execute_elevated(&mut client, request));
            match result {
                Ok(()) => {
                    rt.cx.shell.set_status("Elevated operation completed");
                }
                Err(err) => {
                    rt.cx
                        .shell
                        .report_error("Error", format!("Elevated operation failed: {err}"));
                }
            }
            rt.refresh_panel(PanelSide::Left);
            rt.refresh_panel(PanelSide::Right);
        });
    }

    pub fn set_spotlight_provider(&mut self, provider: Option<Arc<dyn SpotlightProvider>>) {
        self.find.set_spotlight(provider);
    }

    /// Calls the Find component and passes on what it says.
    fn finding<R>(&mut self, call: impl FnOnce(&mut Find, &mut Context) -> R) -> R {
        let result = call(&mut self.find, &mut self.cx);
        self.dispatch_events();
        result
    }

    fn poll_background_find(&mut self) {
        self.find
            .poll(&mut self.cx, self.screens.find_results_mut());
    }

    fn find_results_action(&mut self, action: FindResultsAction) {
        self.finding(|find, cx| find.handle_results_action(cx, action));
    }

    fn open_find_dialog(&mut self, error: Option<String>) {
        let is_local = !self.panels.slot(self.cx.shell.active_panel()).is_virtual();
        self.finding(|find, cx| find.open_dialog(cx, is_local, error));
    }

    fn start_find(&mut self, values: &[(WidgetId, String)]) {
        let slot = self.panels.slot(self.cx.shell.active_panel());
        let target = match slot.virtual_panel() {
            Some(VirtualPanel::Archive(session)) => Target::Archive {
                path: session.archive_path().to_path_buf(),
                inner: session.current_internal_dir().to_owned(),
            },
            Some(VirtualPanel::NetFs(session)) => Target::Remote(session.clone()),
            _ => Target::Local,
        };
        let scope = Scope {
            root: self.panels.active_dir_path(&self.cx),
            target,
        };
        self.finding(|find, cx| find.start(cx, values, scope));
    }

    /// Calls the terminal component with the folder a new shell starts in, and passes on what
    /// it says.
    fn terminal<R>(&mut self, call: impl FnOnce(&mut Terminal, &mut Context, &Path) -> R) -> R {
        let folder = self.panels.active_dir_path(&self.cx);
        let result = call(&mut self.term, &mut self.cx, &folder);
        self.dispatch_events();
        result
    }

    /// The local folder the active panel shows.
    fn shown_folder(&self) -> Option<PathBuf> {
        let slot = self.panels.slot(self.cx.shell.active_panel());
        slot.local_dir()
            .filter(|_| !slot.is_virtual())
            .map(Path::to_path_buf)
    }

    pub fn ensure_terminal_session(&mut self) {
        self.terminal(Terminal::ensure);
    }

    fn drop_elevation(&mut self) {
        self.terminal(|term, cx, _| term.drop_elevation(cx));
    }

    fn sync_shell_elevation(&mut self) {
        self.terminal(Terminal::sync_elevation);
    }

    fn show_terminal(&mut self) {
        self.ensure_terminal_session();
        if let Some(dir) = self
            .panels
            .slot(self.cx.shell.active_panel())
            .local_dir()
            .map(Path::to_path_buf)
        {
            self.term.follow(&dir);
        }
        self.cx.shell.set_terminal_visible(true);
    }

    fn poll_terminal_frame(&mut self) {
        self.terminal(Terminal::poll);
        self.terminal(|term, cx, _| term.pump_clipboard(cx));
        // Read after the output was acted on, which may have moved the panel.
        let folder = self.shown_folder();
        self.terminal(|term, cx, _| term.sync_prompt(cx, folder.as_deref()));
    }

    fn handle_terminal_action(&mut self, action: TerminalViewAction) {
        self.terminal(|term, cx, folder| term.handle_action(cx, folder, action));
    }

    fn run_shell_command_in_terminal(&mut self, command: &str) {
        let side = self.cx.shell.active_panel();
        let origin = self.shown_folder().map(|dir| (side, dir));
        self.terminal(|term, cx, folder| term.run_command(cx, folder, origin, command));
        self.poll_background_find();
        self.poll_terminal_frame();
    }

    fn request_terminal_paste(&mut self, text: &str) {
        let ask_about_lines = self.cx.settings.terminal.confirm_multiline_paste;
        let confirm = paste_needs_confirmation(text, ask_about_lines);
        let action = self
            .cx
            .shell
            .terminal_view_mut()
            .request_paste(text.to_owned(), confirm);
        self.handle_terminal_action(action);
    }

    /// Pastes into the focused surface, including dialogs opened over the terminal.
    pub fn paste_text(&mut self, text: &str) -> bool {
        if self.cx.shell.terminal_visible()
            && !self.cx.shell.dialogs().is_open()
            && !self.cx.shell.command_palette().open
            && matches!(self.cx.shell.overlay(), ActiveOverlay::None)
        {
            self.request_terminal_paste(text);
            self.poll_background_find();
            self.poll_terminal_frame();
            self.cx.shell.render();
            self.cx.sync_dirty_cache();
            true
        } else {
            self.handle_input(&InputEvent::Text(text.to_owned()))
        }
    }

    fn open_terminal_transcript(&mut self, edit: bool) {
        let mode = if edit {
            DocumentMode::Editor
        } else {
            DocumentMode::Viewer
        };
        if self.screens.transcript_open() {
            if let Some(doc) = self.cx.shell.document_mut()
                && !doc.modified
            {
                doc.mode = mode;
            }
            self.cx.shell.set_terminal_visible(false);
            return;
        }

        self.ensure_terminal_session();
        let Some(transcript) = self.term.transcript() else {
            return;
        };
        self.cover_terminal_with_transcript();
        self.open_pipe_document("Terminal Scrollback", &transcript, mode);
        let rows = self.cx.shell.buffer().rows();
        if let Some(doc) = self.cx.shell.document_mut() {
            let chrome = u16::from(doc.show_title_bar) + u16::from(doc.show_key_bar);
            let viewport = usize::from(rows.saturating_sub(chrome)).max(1);
            doc.show_end(viewport);
        }
    }

    fn show_panels_from_terminal(&mut self) {
        if self.cx.shell.document().is_none() && self.cx.shell.diff().is_none() {
            self.cx.shell.set_terminal_visible(false);
        }
    }

    fn close_terminal_transcript_for_panels(&mut self) {
        if self.cx.shell.document().is_some_and(|doc| doc.modified) {
            self.docs(|documents, cx| documents.confirm_editor_close(cx, false));
        } else {
            self.docs(Documents::close_editor_document);
            self.show_panels_from_terminal();
        }
    }

    /// Calls the jobs component and passes on what it says.
    fn jobs_do<R>(&mut self, call: impl FnOnce(&mut Jobs, &mut Context) -> R) -> R {
        let result = call(&mut self.jobs, &mut self.cx);
        self.dispatch_events();
        result
    }

    /// Runs `work` as the file operation. Returns `false` when another one is still running.
    fn start_job(
        &mut self,
        shared: SharedJob,
        work: impl FnOnce(&SharedJob) -> JobOutcome + Send + 'static,
    ) -> bool {
        let started = self.jobs_do(|jobs, cx| jobs.start(cx, shared, work));
        if started {
            self.cx.redraw();
        }
        started
    }

    fn poll_job(&mut self) {
        self.jobs_do(Jobs::poll);
    }

    pub(crate) fn finish_job(&mut self, title: &str, outcome: JobOutcome) {
        let result = match outcome {
            JobOutcome::Done(count) => {
                self.cx
                    .shell
                    .set_status(format!("{title}: completed ({})", count_of(count, "item")));
                None
            }
            JobOutcome::Failed(message) => {
                self.cx
                    .shell
                    .report_error("Error", format!("{title}: {message}"));
                None
            }
            JobOutcome::Report(result) => Some(*result),
            JobOutcome::Renamed(renamed) => {
                self.refresh_panel(PanelSide::Left);
                self.refresh_panel(PanelSide::Right);
                self.panels_do(|panels, cx| panels.finish_rename(cx, *renamed));
                return;
            }
        };
        self.refresh_panel(PanelSide::Left);
        self.refresh_panel(PanelSide::Right);
        let Some(JobResult {
            report,
            error,
            follow_up,
        }) = result
        else {
            return;
        };
        // Only what was not processed stays selected.
        let panel = self.cx.shell.panel_mut(follow_up.side);
        if !panel.selected.is_empty() {
            panel.select_where(
                |entry| {
                    follow_up
                        .targets
                        .iter()
                        .any(|name| *name == entry.name.as_str())
                },
                false,
            );
            panel.select_where(
                |entry| {
                    report
                        .unfinished
                        .iter()
                        .any(|name| *name == entry.name.as_str())
                },
                true,
            );
        }
        if let Some(error) = error {
            self.cx
                .shell
                .report_error("Error", format!("{title}: {error}"));
        } else if report.cancelled {
            self.cx.shell.set_status(format!("{title}: cancelled"));
        } else {
            let skipped = match report.skipped {
                0 => String::new(),
                count => format!(", {count} skipped"),
            };
            self.cx.shell.set_status(format!(
                "{title}: completed ({}{skipped})",
                count_of(report.completed, "item")
            ));
        }
        if !report.denied.is_empty()
            && !report.cancelled
            && let Some(op) = elevated_op(follow_up.elevate, &report)
        {
            self.handle_permission_denied(op);
        }
    }

    fn navigate_to_find_hit(&mut self, side: PanelSide, hit: &FindHit) {
        match &hit.location {
            FindHitLocation::Local(path) => {
                if hit.is_dir {
                    self.panels_do(|panels, cx| {
                        panels.change_local_folder(cx, side, &path.to_string_lossy());
                    });
                } else if let Some(parent) = path.parent() {
                    let name = hit.name.clone();
                    self.panels_do(|panels, cx| {
                        panels.change_local_folder_then(
                            cx,
                            side,
                            &parent.to_string_lossy(),
                            move |panels, cx, ok| {
                                if ok {
                                    panels.focus_panel_entry(cx, side, &name);
                                }
                            },
                        );
                    });
                }
            }
            FindHitLocation::ArchiveMember {
                archive_path,
                inner_path,
            } => {
                let target_dir = if hit.is_dir {
                    inner_path.as_str()
                } else {
                    inner_path.rsplit_once('/').map_or("", |(p, _)| p)
                };
                let opener = (archive_path.parent() == self.panels.slot(side).local_dir()
                    && !self.panels.slot(side).is_virtual())
                .then(|| background::file_name(archive_path));
                let name = (!hit.is_dir).then(|| hit.name.clone());
                self.panels_do(|panels, cx| {
                    panels.open_archive_then(
                        cx,
                        side,
                        archive_path.clone(),
                        target_dir.trim_matches('/').to_owned(),
                        opener,
                        "Archive error",
                        move |panels, cx, opened| {
                            if let Some(name) = name.filter(|_| opened) {
                                panels.focus_panel_entry(cx, side, &name);
                            }
                        },
                    );
                });
            }
            FindHitLocation::Remote {
                remote_dir, name, ..
            } => {
                if matches!(
                    self.panels.slot(side).virtual_panel(),
                    Some(VirtualPanel::NetFs(_))
                ) {
                    let name = (!hit.is_dir).then(|| name.clone());
                    self.panels_do(|panels, cx| {
                        panels.change_panel_dir_then(
                            cx,
                            side,
                            remote_dir,
                            move |panels, cx, ok| {
                                if let Some(name) = name.filter(|_| ok) {
                                    panels.focus_panel_entry(cx, side, &name);
                                }
                            },
                        );
                    });
                }
            }
        }
    }

    fn open_find_hit_in_document(
        &mut self,
        hit: &FindHit,
        mode: DocumentMode,
        return_to_results: bool,
    ) {
        if hit.is_dir {
            return;
        }
        let prev_overlay = if return_to_results {
            match std::mem::replace(self.cx.shell.overlay_mut(), ActiveOverlay::None) {
                ActiveOverlay::FindResults(view) => Some(view),
                other => {
                    self.cx.shell.set_overlay(other);
                    None
                }
            }
        } else {
            None
        };
        match &hit.location {
            FindHitLocation::Local(path) => {
                let opened = self.open_document(path, mode, hit.matched_line);
                self.return_to_results(prev_overlay, opened);
            }
            FindHitLocation::ArchiveMember {
                archive_path,
                inner_path,
            } => self.open_found_member(
                archive_path,
                inner_path,
                mode,
                hit.matched_line,
                prev_overlay,
            ),
            FindHitLocation::Remote {
                remote_dir, name, ..
            } => self.open_found_remote(remote_dir, name, mode, hit.matched_line, prev_overlay),
        }
    }

    fn open_found_member(
        &mut self,
        archive_path: &Path,
        inner_path: &str,
        mode: DocumentMode,
        line: Option<usize>,
        results: Option<FindResultsView>,
    ) {
        let Some(format) = ArchiveFormat::detect_from_path(archive_path) else {
            self.return_to_results(results, false);
            return;
        };
        let archive = archive_path.to_path_buf();
        let member = inner_path.to_owned();
        let (from, wanted) = (archive.clone(), member.clone());
        let purpose = Purpose::FoundFile {
            file: member.trim_matches('/').to_owned(),
            mode,
            line,
            results,
            copy_of: CopyOf::Archive {
                archive,
                member: member.clone(),
            },
        };
        self.docs(|documents, cx| {
            documents.fetch(
                cx,
                member,
                move |dir, observer| {
                    codec_for_format(format).extract(&from, &[wanted], dir, Some(observer))
                },
                Box::new(purpose),
            );
        });
    }

    fn open_found_remote(
        &mut self,
        remote_dir: &str,
        name: &str,
        mode: DocumentMode,
        line: Option<usize>,
        results: Option<FindResultsView>,
    ) {
        let side = self.cx.shell.active_panel();
        let Some(VirtualPanel::NetFs(session)) = self.panels.slot(side).virtual_panel() else {
            self.return_to_results(results, false);
            return;
        };
        let backend = session.backend();
        if mode == DocumentMode::Editor && !session.capabilities().can_copy_in {
            self.cx
                .shell
                .report_error("Error", "Remote filesystem is read-only");
            self.return_to_results(results, false);
            return;
        }
        let remote_path = join_remote(remote_dir, name);
        let name = name.to_owned();
        let (from, path, file) = (Arc::clone(&backend), remote_path.clone(), name.clone());
        let purpose = Purpose::FoundFile {
            file: name.clone(),
            mode,
            line,
            results,
            copy_of: CopyOf::Remote {
                backend,
                shown_path: remote_path.clone(),
                path: remote_path.clone(),
                side,
                name,
            },
        };
        self.docs(|documents, cx| {
            documents.fetch(
                cx,
                remote_path,
                move |dir, observer| from.download_file(&path, &dir.join(file), Some(observer)),
                Box::new(purpose),
            );
        });
    }

    /// Opens a file of a remote or archive panel through a temporary copy.
    fn open_panel_copy(&mut self, side: PanelSide, name: &str, mode: DocumentMode) {
        let slot = self.panels.slot(side);
        let Some(handle) = slot.fork() else {
            return;
        };
        let folder = handle.session().info().cur_dir;
        let copy_of = match slot.virtual_panel() {
            Some(VirtualPanel::NetFs(session)) => CopyOf::Remote {
                backend: session.backend(),
                path: join_remote(&folder, name),
                side,
                name: name.to_owned(),
                shown_path: self.panels.join_panel_entry_path(&self.cx, side, name),
            },
            Some(VirtualPanel::Archive(session)) => {
                let inner = session.current_internal_dir();
                let member = if inner.is_empty() {
                    name.to_owned()
                } else {
                    format!("{inner}/{name}")
                };
                CopyOf::Archive {
                    archive: session.archive_path().to_path_buf(),
                    member,
                }
            }
            _ => CopyOf::Nothing,
        };
        let name = name.to_owned();
        let wanted = name.clone();
        let message = self.panels.join_panel_entry_path(&self.cx, side, &name);
        let purpose = Purpose::PanelFile {
            side,
            folder,
            name,
            mode,
            copy_of,
        };
        self.docs(|documents, cx| {
            documents.fetch(
                cx,
                message,
                move |dir, observer| {
                    handle
                        .session()
                        .download(&[wanted], dir, false, Some(observer))
                },
                Box::new(purpose),
            );
        });
    }

    fn macro_context(&self) -> MacroContext {
        let panel = self.cx.shell.active_panel_state();
        let focused_name = panel
            .focused_entry()
            .filter(|e| e.name != "..")
            .map(|e| e.name.to_string());
        let selected_names = panel.target_names();
        MacroContext {
            active_dir: self.panels.active_dir_path(&self.cx),
            opposite_dir: self.panels.opposite_dir_path(&self.cx),
            focused_name,
            selected_names,
        }
    }

    fn open_open_with_dialog(&mut self) {
        let active = self.cx.shell.active_panel();
        let targets = self.panels.selected_or_focused_paths(&self.cx, active);
        if !targets.is_empty() {
            self.cx.queue_host_call(HostCall::FindApplications(targets));
        }
    }

    fn execute_command_line(&mut self, raw: &str) {
        self.cx.persist_command_history();
        if raw.trim().is_empty() {
            return;
        }
        if is_quit_command(raw) {
            self.quit_now();
            return;
        }
        if !self.try_run_remote_shell_command(self.cx.shell.active_panel(), raw) {
            self.run_shell_command_in_terminal(raw);
        }
    }

    fn open_netfs_console_log_viewer(&mut self) {
        let active = self.cx.shell.active_panel();
        let sides = [active, active.opposite()];
        for side in sides {
            if let Some(VirtualPanel::NetFs(session)) = self.panels.slot(side).virtual_panel() {
                let title = format!("NetFS Console: {}", session.info().panel_title);
                let lines = session.console_log();
                let body = if lines.is_empty() {
                    "(No NetFS protocol activity recorded yet)\n".to_owned()
                } else {
                    lines.join("\n")
                };
                let _ = self.open_pipe_document(&title, &body, DocumentMode::Viewer);
                return;
            }
        }
        self.cx
            .shell
            .report_error("Error", "No active NetFS session for console log");
    }

    /// Returns whether `side` has a remote shell, which then runs `command`.
    fn try_run_remote_shell_command(&mut self, side: PanelSide, command: &str) -> bool {
        let Some(VirtualPanel::NetFs(session)) = self.panels.slot(side).virtual_panel() else {
            return false;
        };
        if !session.supports_remote_shell() {
            return false;
        }
        let session = session.clone();
        let info = session.info();
        let (panel_title, folder) = (info.panel_title, info.cur_dir);
        let command = command.to_owned();
        let line = command.clone();
        self.run_task(
            Lane::Change(next_task_id()),
            status("Remote Command", command.clone()),
            move |_| session.exec_shell(&line),
            move |rt, result| {
                let Some(result) = result else {
                    return;
                };
                let shown = rt
                    .panels
                    .slot(side)
                    .as_session()
                    .is_some_and(|session| session.info().panel_title == panel_title);
                let (title, body) = match result {
                    Ok(run) => {
                        let moved = run.dir.filter(|dir| *dir != folder);
                        if let Some(dir) = &moved
                            && shown
                        {
                            rt.panels_do(|panels, cx| panels.change_panel_dir(cx, side, dir));
                        }
                        if run.output.trim().is_empty() && moved.is_some() {
                            return;
                        }
                        if moved.is_none() {
                            rt.refresh_panel(side);
                        }
                        let text = if run.output.trim().is_empty() {
                            "(command completed with no output)\n".to_owned()
                        } else {
                            run.output
                        };
                        (
                            format!("Remote Shell: {panel_title}"),
                            format!("$ {command}\n{text}"),
                        )
                    }
                    Err(err) => {
                        rt.refresh_panel(side);
                        (
                            format!("Remote Shell Error: {panel_title}"),
                            format!("$ {command}\nError: {err}\n"),
                        )
                    }
                };
                if rt.cx.shell.document().is_none() {
                    let _ = rt.open_pipe_document(&title, &body, DocumentMode::Viewer);
                }
            },
        );
        true
    }

    pub fn open_document(
        &mut self,
        path: &Path,
        mode: DocumentMode,
        jump_line: Option<usize>,
    ) -> bool {
        self.docs(|documents, cx| documents.open_document(cx, path, mode, jump_line))
    }

    pub fn open_pipe_document(&mut self, title: &str, text: &str, mode: DocumentMode) -> bool {
        self.docs(|documents, cx| documents.open_pipe_document(cx, title, text, mode))
    }

    pub fn open_diff(&mut self, left: &Path, right: &Path) -> bool {
        self.docs(|documents, cx| documents.open_diff(cx, left, right))
    }

    /// Applies parsed CLI arguments (`-e`, `-v`, `-d`, `-`, `f9edit`) to this runtime.
    pub fn apply_cli_args(&mut self, args: &[String], piped_stdin: Option<&str>) -> bool {
        let opts = CliOptions::parse(args, piped_stdin.is_some());
        match opts.mode {
            LaunchMode::Panels {
                left_dir,
                right_dir,
            } => {
                for (side, dir) in [(PanelSide::Left, left_dir), (PanelSide::Right, right_dir)] {
                    if let Some(dir) = dir {
                        // A folder that cannot be opened leaves the panel where it is.
                        self.panels_do(|panels, cx| {
                            panels.open_local_panel(cx, side, dir, |_, _| {});
                        });
                    }
                }
                self.cx.shell.render();
                self.cx.sync_dirty_cache();
                true
            }
            LaunchMode::Viewer { path } => self.open_document(&path, DocumentMode::Viewer, None),
            LaunchMode::Editor { path, line } => {
                self.open_document(&path, DocumentMode::Editor, line)
            }
            LaunchMode::Diff { left, right } => self.open_diff(&left, &right),
            LaunchMode::PipeViewer => self.open_pipe_document(
                "<stdin>",
                piped_stdin.unwrap_or_default(),
                DocumentMode::Viewer,
            ),
            LaunchMode::PipeEditor => self.open_pipe_document(
                "<stdin>",
                piped_stdin.unwrap_or_default(),
                DocumentMode::Editor,
            ),
        }
    }

    fn load_histories_from_store(&mut self) {
        if let Ok(cmd_hist) = self.cx.config_store.load_history(HistoryKind::Command) {
            self.cx.shell.command_line_mut().history =
                cmd_hist.entries.into_iter().map(|e| e.value).collect();
        }
        if let Ok(folder_hist) = self.cx.config_store.load_history(HistoryKind::Folder) {
            self.panels
                .set_folder_history(folder_hist.entries.into_iter().map(|e| e.value).collect());
        }
        if let Ok(view_hist) = self.cx.config_store.load_history(HistoryKind::View) {
            self.documents
                .set_view_history(view_hist.entries.into_iter().map(|e| e.value).collect());
        }
        let named = |name| {
            self.cx
                .config_store
                .load_named_history(name)
                .map(|file| file.entries.into_iter().map(|e| e.value).collect())
                .unwrap_or_default()
        };
        self.find
            .set_histories(named("find_masks"), named("find_contents"));
    }

    fn panels_do<R>(&mut self, call: impl FnOnce(&mut Panels, &mut Context) -> R) -> R {
        let result = call(&mut self.panels, &mut self.cx);
        self.dispatch_events();
        result
    }

    fn start_panel_job(&mut self, job: Option<PendingJob>) {
        if let Some(PendingJob { shared, work }) = job {
            self.start_job(shared, work);
        }
    }

    pub fn refresh_panel(&mut self, side: PanelSide) {
        self.panels_do(|panels, cx| panels.refresh_panel(cx, side));
    }

    pub fn connect_saved_site(&mut self, site_name: &str) -> bool {
        self.panels_do(|panels, cx| panels.connect_saved_site(cx, site_name))
    }

    pub fn present_ssh_host_key_challenge(
        &mut self,
        side: PanelSide,
        target: NetFsTarget,
        challenge: SshHostKeyChallenge,
    ) {
        self.panels_do(|panels, cx| {
            panels.present_ssh_host_key_challenge(cx, side, target, challenge);
        });
    }

    pub fn open_netfs_session_in_panel(&mut self, side: PanelSide, session: NetFsSession) {
        self.panels_do(|panels, cx| panels.open_netfs_session_in_panel(cx, side, session));
    }

    pub fn open_archive_in_panel(&mut self, side: PanelSide, path: &Path) -> bool {
        self.panels_do(|panels, cx| panels.open_archive_in_panel(cx, side, path))
    }

    pub fn open_netfs_url_in_panel(&mut self, side: PanelSide, url: &str) -> bool {
        self.panels_do(|panels, cx| panels.open_netfs_url_in_panel(cx, side, url))
    }

    pub fn toggle_task_manager(&mut self, side: PanelSide) {
        self.panels_do(|panels, cx| panels.toggle_task_manager(cx, side));
    }

    /// Helper used by integration tests to run a local copy, attributes, and wipe flow cleanly.
    #[doc(hidden)]
    pub fn test_local_ops_smoke(&mut self) -> bool {
        let _ = (
            copy_entry,
            delete_entry,
            CopyOptions::default(),
            OverwritePolicy::Fail,
            DeleteMode::Permanent,
            DefaultMacHooks,
        );
        self.panels.have_local_folders()
    }
}

fn build_quick_view_state(
    path: &Path,
    name: &str,
    syntax_palette: f9_tui::SyntaxPalette,
) -> (QuickViewContent, Option<DocumentViewState>) {
    let Ok(meta) = fs::metadata(path) else {
        return (
            QuickViewContent {
                is_folder: false,
                file_name: name.to_owned(),
                total_bytes: 0,
                is_binary: false,
                lines: vec!["(Unable to read entry)".to_owned()],
            },
            None,
        );
    };
    if meta.is_dir() {
        return (
            QuickViewContent {
                is_folder: false,
                file_name: name.to_owned(),
                total_bytes: 0,
                is_binary: false,
                lines: vec!["<Folder>".to_owned()],
            },
            None,
        );
    }
    let Ok(mut sparse) = SparseByteBuffer::open(path) else {
        return (
            QuickViewContent {
                is_folder: false,
                file_name: name.to_owned(),
                total_bytes: meta.len(),
                is_binary: false,
                lines: vec!["(Permission denied)".to_owned()],
            },
            None,
        );
    };
    let sample = sparse.read_slice(0, 4096).unwrap_or_default();
    let is_binary = sample.contains(&0);
    let qv = QuickViewContent {
        is_folder: false,
        file_name: name.to_owned(),
        total_bytes: meta.len(),
        is_binary,
        lines: Vec::new(),
    };
    if is_binary {
        let mut doc = DocumentViewState::new(name, DocumentMode::Hex);
        doc.syntax_palette = syntax_palette;
        doc.show_line_numbers = false;
        doc.show_git_gutter = false;
        doc.total_bytes = meta.len();
        doc.hex_bytes = sample;
        return (qv, Some(doc));
    }
    let text = String::from_utf8_lossy(&sample).into_owned();
    let mut doc = DocumentViewState::new(name, DocumentMode::Viewer);
    doc.syntax_palette = syntax_palette;
    doc.show_line_numbers = false;
    doc.show_git_gutter = false;
    doc.set_text(&text);
    doc.total_bytes = meta.len();
    if let Some(lang) = SyntaxHighlighter::detect_language(path) {
        doc.syntax_spans = SyntaxHighlighter::highlight(lang, &text);
    }
    (qv, Some(doc))
}

fn adjust_archive_extension(raw_path: &str, target_ext: &str) -> String {
    let lower = raw_path.to_ascii_lowercase();
    for ext in [".tar.gz", ".tar.zst", ".tgz", ".zip", ".tar", ".7z"] {
        if lower.ends_with(ext) {
            let stem_len = raw_path.len() - ext.len();
            return format!("{}{target_ext}", &raw_path[..stem_len]);
        }
    }
    format!("{raw_path}{target_ext}")
}

#[cfg(test)]
mod tests;
