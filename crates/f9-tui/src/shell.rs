//! Headless `TuiShell` coordinating `DoubleBuffer`, dual `FileListState` panels
//! (`FileList`, `TreeList`, `InfoList`, `QuickView`), `ThemePalette`, `MenuBar`,
//! `CommandPalette` (`F1`), `DialogHost`, and cancellable overlays (`StatusDialog`/`TransferProgress`).

use std::collections::BTreeSet;

use f9_contracts::{
    CellGrid, CommandDescriptor, CommandId, CommandScope, CopyCapabilities, InputEvent, KeyCode,
    LinkCapabilities, Modifiers, MouseButton, PanelEntry, ThemeSpec, UiLocalizer, cell_flags,
};

use crate::buffer::{
    DoubleBuffer, Rect, ScreenSelection, extract_plain_text, extract_selection_text, fill_rect,
    str_display_width,
};
use crate::chrome::{CheckState, ChromePainter, ThemePalette};
use crate::command_line::CommandLineState;
use crate::dialog::{Dialog, DialogHost, DialogKind, DialogOutcome, DialogPayload};
use crate::diff_view::{DiffViewAction, DiffViewState};
use crate::doc_view::{DocumentMode, DocumentViewAction, DocumentViewState, SyntaxPalette};
use crate::i18n::UiStrings;
use crate::keybar::{FUNCTION_KEYS, KeybarLayer, PanelFunction, keybar_key_at};
use crate::menu::{MenuBar, MenuItem, MenuOutcome, PopupMenu};
use crate::navigation::ListNavigation;
use crate::overlays::{
    FindResultsAction, FindResultsView, OverlayOutcome, StatusDialogView, TransferProgressView,
};
use crate::palette::{CommandPalette, PaletteOutcome};
use crate::panels::{FileListState, HighlightMaskMatcher, PanelViewMode, SortMode};
use crate::processes::ProcessColumn;
use crate::shortcut::parse_shortcut;
use crate::terminal_view::{TerminalViewAction, TerminalViewState};
use crate::widgets::{
    Button, Checkbox, ComboBox, ListBox, RowText, TextInput, WidgetId, WidgetKind,
};

// The console pumps the shell every 50 ms.
const INPUT_CURSOR_HALF_PERIOD_TICKS: u64 = 10;

/// Active side in the dual-panel workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PanelSide {
    #[default]
    Left,
    Right,
}

impl PanelSide {
    pub const BOTH: [Self; 2] = [Self::Left, Self::Right];

    /// Position of this side in two-item arrays ordered left, right.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }

    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Active top-most task overlay rendered above dialogs and panels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveOverlay {
    None,
    Status(StatusDialogView),
    Transfer(TransferProgressView),
    FindResults(FindResultsView),
}

/// High-level events surfaced by [`TuiShell`] back to `f9-core` / `f9-ffi`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellEvent {
    None,
    ExecuteCommand(CommandId),
    ActivateEntry {
        side: PanelSide,
        name: String,
        is_dir: bool,
    },
    ActivateTreeFolder {
        side: PanelSide,
        path: String,
    },
    FolderShortcut {
        digit: char,
        save: bool,
    },
    ExpandTreeDepth(usize),
    DialogClosed {
        kind: DialogKind,
        payload: DialogPayload,
        outcome: DialogOutcome,
        values: Vec<(WidgetId, String)>,
    },
    CancelOverlayTask(u64),
    /// Hide the progress dialog of a job that keeps running.
    BackgroundTask(u64),
    FindResultsAction(FindResultsAction),
    DocumentAction(DocumentViewAction),
    DiffAction(DiffViewAction),
    TerminalAction(TerminalViewAction),
    CommandLineSubmitted(String),
    ClipboardWrite(String),
}

#[derive(Debug)]
struct KeybarPress {
    key: u8,
    button: MouseButton,
    modifiers: Modifiers,
}

/// Initial criteria, history, capability flags, and optional inline validation error for `Alt+F7`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindFileDialogOptions {
    pub mask: String,
    pub content: String,
    pub mask_history: Vec<String>,
    pub content_history: Vec<String>,
    pub case_sensitive_mask: bool,
    pub case_sensitive_text: bool,
    pub search_archives: bool,
    pub whole_words: bool,
    pub search_folders: bool,
    pub search_hex: bool,
    pub follow_symlinks: bool,
    pub use_spotlight: bool,
    pub search_area_index: usize,
    pub allow_search_archives: bool,
    pub allow_follow_symlinks: bool,
    pub allow_use_spotlight: bool,
    pub allow_all_areas: bool,
    pub error_message: Option<String>,
}

impl Default for FindFileDialogOptions {
    fn default() -> Self {
        Self {
            mask: "*".to_owned(),
            content: String::new(),
            mask_history: Vec::new(),
            content_history: Vec::new(),
            case_sensitive_mask: false,
            case_sensitive_text: false,
            search_archives: false,
            whole_words: false,
            search_folders: false,
            search_hex: false,
            follow_symlinks: false,
            use_spotlight: false,
            search_area_index: 0,
            allow_search_archives: true,
            allow_follow_symlinks: true,
            allow_use_spotlight: true,
            allow_all_areas: true,
            error_message: None,
        }
    }
}

/// Complete headless character-grid shell usable by both `f9-ffi` (live app) and `TestDriver`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub struct TuiShell {
    pub(crate) buffer: DoubleBuffer,
    pub(crate) palette: ThemePalette,
    pub(crate) syntax_palette: SyntaxPalette,
    /// Left then right; index with `PanelSide::index`.
    pub(crate) panels: [FileListState; 2],
    pub(crate) active_panel: PanelSide,
    pub(crate) panel_visible: [bool; 2],
    pub(crate) horizontal_split: bool,
    /// Changed only through `toggle_key_bar`, which also resizes the terminal.
    pub(crate) show_key_bar: bool,
    keybar_layer: KeybarLayer,
    keybar_press: Option<KeybarPress>,
    pub(crate) show_title_bar: bool,
    pub(crate) tree_auto_change_folder: bool,
    pub(crate) active_copy_capabilities: CopyCapabilities,
    pub(crate) command_line: CommandLineState,
    window_focused: bool,
    blink_input_cursor: bool,
    input_cursor_shape: f9_contracts::InputCursorShape,
    input_cursor_reset_tick: u64,
    restart_blink: bool,
    cursor_blinks: bool,
    pub(crate) terminal: TerminalViewState,
    pub(crate) terminal_visible: bool,
    /// The shell's folder for the fallback prompt while the active panel is not a local folder.
    pub(crate) command_dir: Option<String>,
    pub(crate) active_document: Option<DocumentViewState>,
    pub(crate) active_diff: Option<DiffViewState>,
    pub(crate) menu_bar: MenuBar,
    pub(crate) panel_popup: Option<(PanelSide, PopupMenu)>,
    pub(crate) strings: UiStrings,
    pub(crate) always_show_menu_bar: bool,
    pub(crate) panel_console_lines: u8,
    pub(crate) command_palette: CommandPalette,
    /// The screen behind the document shows until the next key; `true` shows the terminal.
    peek: Option<bool>,
    pub(crate) dialog_host: DialogHost,
    pub(crate) overlay: ActiveOverlay,
    commands: Vec<CommandDescriptor>,
    last_menu_command: Option<CommandId>,
    pub(crate) tick: u64,
    /// Outcome of the last operation; kept for callers, never drawn.
    pub(crate) status_banner: String,
    quick_edit_requested: bool,
}

const MIN_PANEL_HEIGHT: u16 = 6;

fn command_line_row(rows: u16, keybar_height: u16) -> u16 {
    rows.saturating_sub(1 + keybar_height)
}

impl TuiShell {
    #[must_use]
    pub fn new(
        cols: u16,
        rows: u16,
        palette: ThemePalette,
        commands: Vec<CommandDescriptor>,
    ) -> Self {
        let mut left_panel = FileListState::new("/workspace");
        left_panel.set_entries("/workspace", default_sample_entries());
        let mut right_panel = FileListState::new("/");
        right_panel.set_entries(
            "/",
            vec![
                PanelEntry {
                    name: "..".into(),
                    is_dir: true,
                    ..PanelEntry::default()
                },
                PanelEntry {
                    name: "Applications".into(),
                    is_dir: true,
                    mode: 0o755,
                    ..PanelEntry::default()
                },
                PanelEntry {
                    name: "Users".into(),
                    is_dir: true,
                    mode: 0o755,
                    ..PanelEntry::default()
                },
                PanelEntry {
                    name: "README.md".into(),
                    size: 4210,
                    mode: 0o644,
                    ..PanelEntry::default()
                },
            ],
        );

        let cols = cols.max(40);
        let rows = rows.max(12);
        let mut shell = Self {
            buffer: DoubleBuffer::new(cols, rows),
            palette,
            syntax_palette: SyntaxPalette::default(),
            panels: [left_panel, right_panel],
            active_panel: PanelSide::Left,
            panel_visible: [true, true],
            horizontal_split: false,
            show_key_bar: true,
            keybar_layer: KeybarLayer::Normal,
            keybar_press: None,
            show_title_bar: true,
            tree_auto_change_folder: false,
            active_copy_capabilities: CopyCapabilities::all(),
            command_line: CommandLineState::new("/workspace"),
            window_focused: true,
            blink_input_cursor: true,
            input_cursor_shape: f9_contracts::InputCursorShape::Underline,
            input_cursor_reset_tick: 0,
            restart_blink: false,
            cursor_blinks: false,
            terminal: TerminalViewState::new(cols, rows),
            terminal_visible: false,
            command_dir: None,
            quick_edit_requested: false,
            active_document: None,
            active_diff: None,
            menu_bar: MenuBar::default_f9_menus(),
            panel_popup: None,
            strings: UiStrings::default(),
            always_show_menu_bar: false,
            panel_console_lines: 1,
            command_palette: CommandPalette::new(commands.clone()),
            peek: None,
            dialog_host: DialogHost::new(),
            overlay: ActiveOverlay::None,
            commands,
            last_menu_command: None,
            tick: 0,
            status_banner: String::new(),
        };
        shell.render();
        shell
    }

    #[must_use]
    pub const fn panel(&self, side: PanelSide) -> &FileListState {
        &self.panels[side.index()]
    }

    pub const fn panel_mut(&mut self, side: PanelSide) -> &mut FileListState {
        &mut self.panels[side.index()]
    }

    #[must_use]
    pub const fn panel_visible(&self, side: PanelSide) -> bool {
        self.panel_visible[side.index()]
    }

    #[must_use]
    pub const fn active_panel_state(&self) -> &FileListState {
        self.panel(self.active_panel)
    }

    pub fn active_panel_mut(&mut self) -> &mut FileListState {
        self.panel_mut(self.active_panel)
    }

    /// Toggles the left or right panel (`Ctrl+F1`, `Ctrl+F2`, `Ctrl+P`). Hiding the last
    /// visible panel shows the full-screen terminal; from the terminal only `side` comes back.
    pub fn toggle_panel_visibility(&mut self, side: PanelSide) -> ShellEvent {
        if self.terminal_visible {
            self.panel_visible = [false; 2];
            self.panel_visible[side.index()] = true;
            self.active_panel = side;
            self.terminal_visible = false;
            return ShellEvent::TerminalAction(TerminalViewAction::TogglePanels);
        }
        let visible = !self.panel_visible(side);
        let other = side.opposite();
        if !visible && !self.panel_visible(other) {
            self.panel_visible = [true; 2];
            self.terminal_visible = true;
            return ShellEvent::ExecuteCommand(CommandId("terminal.toggle"));
        }
        self.panel_visible[side.index()] = visible;
        if visible != self.panel_visible(other) {
            self.active_panel = if visible { side } else { other };
        }
        ShellEvent::None
    }

    /// Shows a panel that a command switched to another view mode.
    pub const fn show_panel(&mut self, side: PanelSide) {
        self.panel_visible[side.index()] = true;
    }

    /// Swaps the panel states with their visibility; focus moves with the active panel.
    /// The caller swaps its own per-side state with them.
    pub const fn swap_panels(&mut self) {
        self.panels.swap(0, 1);
        self.panel_visible.swap(0, 1);
        self.active_panel = self.active_panel.opposite();
    }

    /// Switches the passive panel to `mode` and shows it, or back to a file list when it already
    /// has that mode; when the active panel has `mode`, that one goes back instead (`Ctrl+L`, `Ctrl+Q`).
    fn toggle_passive_view(&mut self, mode: PanelViewMode) {
        let side = if self.active_panel_state().view_mode == mode {
            self.active_panel
        } else {
            self.active_panel.opposite()
        };
        self.toggle_side_view(side, mode);
    }

    fn toggle_side_view(&mut self, side: PanelSide, mode: PanelViewMode) {
        let panel = self.panel_mut(side);
        panel.view_mode = if panel.view_mode == mode {
            PanelViewMode::Full
        } else {
            mode
        };
        self.show_panel(side);
    }

    /// Toggles vertical vs horizontal panel split (`Ctrl+,`).
    pub fn toggle_panel_layout(&mut self) {
        self.horizontal_split = !self.horizontal_split;
        self.status_banner = if self.horizontal_split {
            "Panel split: Horizontal".to_owned()
        } else {
            "Panel split: Vertical".to_owned()
        };
    }

    /// Toggles bottom F1..F10 keybar visibility across Panels, `DocumentView`, and `DiffView` (`Ctrl+B`).
    pub fn toggle_key_bar(&mut self) {
        self.show_key_bar = !self.show_key_bar;
        let (cols, rows) = self.terminal_size();
        self.terminal.resize(cols, rows);
        if let Some(doc) = &mut self.active_document {
            doc.show_key_bar = self.show_key_bar;
        }
        if let Some(diff) = &mut self.active_diff {
            diff.show_key_bar = self.show_key_bar;
        }
    }

    /// Toggles top titlebar visibility across Panels, `DocumentView`, and `DiffView` (`Ctrl+Shift+B`).
    pub fn toggle_title_bar(&mut self) {
        self.show_title_bar = !self.show_title_bar;
        for panel in &mut self.panels {
            panel.show_title_bar = self.show_title_bar;
        }
        if let Some(doc) = &mut self.active_document {
            doc.show_title_bar = self.show_title_bar;
        }
        if let Some(diff) = &mut self.active_diff {
            diff.show_title_bar = self.show_title_bar;
        }
    }

    pub fn set_theme(&mut self, theme: &ThemeSpec) {
        self.palette = ThemePalette::from_theme(theme);
        self.syntax_palette = SyntaxPalette {
            highlighting: self.syntax_palette.highlighting,
            ..SyntaxPalette::from_theme(theme)
        };
        if let Some(doc) = &mut self.active_document {
            doc.syntax_palette = self.syntax_palette;
        }
        if let Some(diff) = &mut self.active_diff {
            diff.syntax_palette = self.syntax_palette;
        }
        for panel in &mut self.panels {
            if let Some(doc) = &mut panel.quick_view_doc {
                doc.syntax_palette = self.syntax_palette;
            }
            panel.highlight_rules.clone_from(&theme.highlights.rules);
        }
        self.render();
    }

    /// Installs a precompiled mask matcher used by both panels when evaluating highlight rules.
    pub fn set_highlight_mask_matcher(&mut self, matcher: Option<HighlightMaskMatcher>) {
        let [left, right] = &mut self.panels;
        left.highlight_mask_matcher.clone_from(&matcher);
        right.highlight_mask_matcher = matcher;
        self.render();
    }

    pub fn set_palette(&mut self, palette: ThemePalette) {
        self.palette = palette;
        self.render();
    }

    /// Rebuilds menus, keybar labels, and dialog strings from a [`UiLocalizer`] (`fluent-bundle`).
    pub fn set_localizer(&mut self, localizer: &dyn UiLocalizer) {
        self.strings = UiStrings::from_localizer(localizer);
        let was_active = self.menu_bar.active;
        self.menu_bar = MenuBar::from_strings(&self.strings);
        self.menu_bar.active = was_active;
        self.render();
    }

    /// Columns and rows of the screen.
    #[must_use]
    pub fn screen_size(&self) -> (u16, u16) {
        (self.buffer.cols(), self.buffer.rows())
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(40);
        let rows = rows.max(12);
        self.buffer.resize(cols, rows);
        let (cols, rows) = self.terminal_size();
        self.terminal.resize(cols, rows);
        self.render();
    }

    /// Returns the terminal grid size: the window minus the bars the terminal shows at a prompt.
    #[must_use]
    pub fn terminal_size(&self) -> (u16, u16) {
        let (top, bottom) = self.terminal_chrome();
        (
            self.buffer.cols(),
            self.buffer.rows().saturating_sub(top + bottom),
        )
    }

    /// Rows the full-screen terminal leaves for the menu bar above and the key bar below.
    /// A running program gets the whole window.
    fn terminal_chrome(&self) -> (u16, u16) {
        if self.terminal.program_running {
            (0, 0)
        } else {
            (
                u16::from(self.always_show_menu_bar),
                u16::from(self.show_key_bar),
            )
        }
    }

    /// Returns whether the full-screen terminal hands function keys to the hidden panels.
    #[must_use]
    pub fn terminal_panel_keys(&self) -> bool {
        !self.terminal.program_running
            && self.active_document.is_none()
            && self.active_diff.is_none()
    }

    #[must_use]
    pub const fn front_grid(&self) -> &CellGrid {
        self.buffer.front()
    }

    #[must_use]
    pub fn last_dirty_rects(&self) -> &[Rect] {
        self.buffer.last_dirty_rects()
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<String>) {
        self.restart_input_blink();
        if self.command_palette.open {
            self.command_palette.filter.set_ime_preedit(preedit);
        } else if let Some(dlg) = self.dialog_host.top_mut() {
            if let Some(input) = dlg.focused_text_input_mut() {
                input.set_ime_preedit(preedit);
            }
        }
        self.render();
    }

    pub const fn set_input_cursor_shape(&mut self, shape: f9_contracts::InputCursorShape) {
        self.input_cursor_shape = shape;
    }

    pub fn set_input_cursor_blink(&mut self, blink: bool) {
        if self.blink_input_cursor != blink {
            self.blink_input_cursor = blink;
            self.restart_input_blink();
        }
    }

    /// Extracts plain text for a `QuickEdit` selection rectangle, translating PUA chrome glyphs.
    #[must_use]
    pub fn quick_edit_copy(&self, rect: Rect) -> String {
        extract_plain_text(self.buffer.front(), rect)
    }

    /// Extracts plain text for a mouse screen selection, translating PUA chrome glyphs.
    #[must_use]
    pub fn screen_selection_copy(&self, selection: &ScreenSelection) -> String {
        extract_selection_text(self.buffer.front(), selection)
    }

    /// Returns and clears whether the last left press landed where nothing claims the mouse,
    /// so the host should start a mouse text selection.
    pub fn take_quick_edit_request(&mut self) -> bool {
        std::mem::take(&mut self.quick_edit_requested)
    }

    pub fn open_sort_menu(&mut self, side: PanelSide) {
        let panel = self.panel(side);
        let processes = panel.is_process_list();
        let mark = |current: bool, descending: bool| match (current, descending) {
            (false, _) => " ",
            (true, false) => "+",
            (true, true) => "−",
        };
        let mut items: Vec<_> = if processes {
            ProcessColumn::SORTS
                .iter()
                .map(|(column, label, id, _, shortcut)| {
                    let current =
                        mark(panel.process_sort == *column, panel.process_sort_descending);
                    MenuItem::action(format!("{current} {label}"), *shortcut, CommandId(id))
                })
                .collect()
        } else {
            SortMode::MODES
                .iter()
                .map(|(mode, label, shortcut, _, id)| {
                    let current = mark(panel.sort_mode == *mode, panel.sort_descending);
                    MenuItem::action(format!("{current} {label}"), *shortcut, CommandId(id))
                })
                .collect()
        };
        items.push(MenuItem::Separator);
        let options = [
            (
                "Numeric sort",
                panel.numeric_sort,
                None,
                "panel.sort_numeric",
            ),
            (
                "Case sensitive",
                panel.case_sensitive_sort,
                None,
                "panel.sort_case",
            ),
            (
                "Sort groups",
                panel.sort_groups,
                Some("Shift+F11"),
                "panel.sort_groups",
            ),
            (
                "Selected first",
                panel.selected_first,
                Some("Shift+F12"),
                "panel.sort_selected",
            ),
            (
                "Directories first",
                panel.dirs_first,
                None,
                "panel.sort_dirs",
            ),
            (
                "Executables first",
                panel.executables_first,
                None,
                "panel.sort_executables",
            ),
        ];
        // Groups, folders and executables mean nothing to processes.
        for (label, checked, hotkey, id) in options.into_iter().filter(|option| {
            !processes
                || matches!(
                    option.3,
                    "panel.sort_numeric" | "panel.sort_case" | "panel.sort_selected"
                )
        }) {
            let state = if checked { "✓" } else { " " };
            items.push(MenuItem::action(
                format!("{state} {label}"),
                hotkey,
                CommandId(id),
            ));
        }
        let mut menu = PopupMenu::new(Some("Sort Modes".to_owned()), items);
        menu.selected = if processes {
            ProcessColumn::SORTS
                .iter()
                .position(|row| row.0 == panel.process_sort)
        } else {
            SortMode::MODES
                .iter()
                .position(|row| row.0 == panel.sort_mode)
        }
        .unwrap_or(0);
        self.panel_popup = Some((side, menu));
    }

    pub fn open_archive_menu(&mut self) {
        self.panel_popup = Some((
            self.active_panel,
            PopupMenu::new(
                Some("Archive Commands".to_owned()),
                vec![
                    MenuItem::action("&Open archive", None, CommandId("panel.open_under_cursor")),
                    MenuItem::action(
                        "&Add to archive",
                        Some("Shift+F1"),
                        CommandId("panel.create_archive"),
                    ),
                    MenuItem::action(
                        "&Extract archive",
                        Some("Shift+F2"),
                        CommandId("panel.extract_archive"),
                    ),
                ],
            ),
        ));
    }

    pub fn apply_panel_sort(&mut self, side: PanelSide, cmd: CommandId) -> bool {
        let panel = self.panel_mut(side);
        let mode = SortMode::MODES.iter().find(|row| row.4 == cmd.0);
        if panel.is_process_list()
            && (mode.is_some() || ProcessColumn::from_command(cmd.0).is_some())
        {
            panel.sort_processes(cmd.0, None);
        } else if let Some((mode, ..)) = mode {
            panel.choose_sort(*mode);
        } else {
            match cmd.0 {
                "panel.sort_numeric" => panel.numeric_sort = !panel.numeric_sort,
                "panel.sort_case" => panel.case_sensitive_sort = !panel.case_sensitive_sort,
                "panel.sort_selected" => panel.selected_first = !panel.selected_first,
                "panel.sort_groups" => panel.sort_groups = !panel.sort_groups,
                "panel.sort_dirs" => panel.dirs_first = !panel.dirs_first,
                "panel.sort_executables" => panel.executables_first = !panel.executables_first,
                _ => return false,
            }
            panel.relayout_sort();
        }
        true
    }

    pub fn apply_panel_preset(&mut self, cmd: CommandId) -> bool {
        match cmd.0 {
            "panel.left_info" => self.toggle_side_view(PanelSide::Left, PanelViewMode::Info),
            "panel.right_info" => self.toggle_side_view(PanelSide::Right, PanelViewMode::Info),
            "panel.left_quick_view" => {
                self.toggle_side_view(PanelSide::Left, PanelViewMode::QuickView);
            }
            "panel.right_quick_view" => {
                self.toggle_side_view(PanelSide::Right, PanelViewMode::QuickView);
            }
            "panel.invert_selection" => self.active_panel_mut().invert_selection(),
            "panel.restore_selection" => self.active_panel_mut().restore_previous_selection(),
            _ => return self.apply_view_preset(cmd),
        }
        true
    }

    fn apply_view_preset(&mut self, cmd: CommandId) -> bool {
        for (mode, _, _, ids) in PanelViewMode::PRESETS {
            if let Some(side) = ids.iter().position(|id| *id == cmd.0) {
                let side = if side == 0 {
                    PanelSide::Left
                } else {
                    PanelSide::Right
                };
                self.panel_mut(side).view_mode = mode;
                return true;
            }
        }
        false
    }

    pub fn save_failed_dialog(message: &str) -> Dialog {
        Self::error_dialog("Save Failed", message)
    }

    /// Builds the red message box that reports a failed operation.
    #[must_use]
    pub fn error_dialog(title: &str, message: &str) -> Dialog {
        const LINE_IDS: [&str; 8] = [
            "line0", "line1", "line2", "line3", "line4", "line5", "line6", "line7",
        ];
        let lines = wrap_message(message, 64, LINE_IDS.len());
        let text_width = lines
            .iter()
            .map(|line| line.chars().count())
            .chain([title.chars().count() + 4, 20])
            .max()
            .unwrap_or(20);
        let width = u16::try_from(text_width + 6).unwrap_or(70);
        let rows = u16::try_from(lines.len()).unwrap_or(1);
        let mut dlg = Dialog::new(title, width, rows + 6);
        dlg.warning_style = true;
        for (row, (id, line)) in (1..).zip(LINE_IDS.into_iter().zip(lines)) {
            dlg.add_widget(
                WidgetId(id),
                Rect::new(2, row, width - 4, 1),
                WidgetKind::Label(line),
            );
        }
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, rows + 2, width - 2, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new((width - 10) / 2, rows + 3, 10, 1),
            WidgetKind::Button(Button::new("&OK").default_button()),
        );
        dlg
    }

    /// Reports a failed operation in a message box; informational outcomes only set
    /// `status_banner`, which is not drawn.
    pub fn report_error(&mut self, title: &str, message: impl Into<String>) {
        let message = message.into();
        self.dialog_host.push(Self::error_dialog(title, &message));
        self.status_banner = message;
    }

    /// Builds the `F8` dialog of the Task Manager; the button id names the signal.
    #[must_use]
    pub fn terminate_confirm_dialog(message: &str) -> Dialog {
        let mut dlg =
            Dialog::new("Terminate Process", 64, 9).with_kind(DialogKind::TerminateProcess);
        dlg.warning_style = true;
        dlg.add_widget(
            WidgetId("message"),
            Rect::new(2, 1, 58, 2),
            WidgetKind::Label(message.to_owned()),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 4, 62, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(1, 5, 22, 1),
            WidgetKind::Button(Button::new("&Kill (SIGTERM)").default_button()),
        );
        dlg.add_widget(
            WidgetId("force"),
            Rect::new(23, 5, 26, 1),
            WidgetKind::Button(Button::new("&Force Kill (SIGKILL)")),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(49, 5, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds a confirmation dialog for `F8` delete.
    #[must_use]
    pub fn delete_confirm_dialog(
        kind: DialogKind,
        title: &str,
        message: &str,
        confirm_label: &str,
    ) -> Dialog {
        let mut dlg = Dialog::new(title, 58, 9).with_kind(kind);
        dlg.warning_style = matches!(
            kind,
            DialogKind::Delete | DialogKind::PermanentlyDelete | DialogKind::SecureWipe
        );
        dlg.add_widget(
            WidgetId("message"),
            Rect::new(2, 1, 52, 2),
            WidgetKind::Label(message.to_owned()),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 4, 56, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(12, 5, 16, 1),
            WidgetKind::Button(Button::new(confirm_label).default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(32, 5, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the macOS Administrator Elevation (`f9_sudoapp`) confirmation dialog triggered on `EACCES`.
    #[must_use]
    pub fn sudo_confirm_dialog(op_summary: &str) -> Dialog {
        let mut dlg = Dialog::new("Administrator Elevation", 64, 11)
            .with_kind(DialogKind::AdministratorElevation);
        dlg.warning_style = true;
        dlg.add_widget(
            WidgetId("lbl_sudo_title"),
            Rect::new(2, 1, 58, 1),
            WidgetKind::Label("Permission denied (EACCES). Retry as Administrator?".to_owned()),
        );
        dlg.add_widget(
            WidgetId("lbl_sudo_op"),
            Rect::new(2, 3, 58, 2),
            WidgetKind::Label(op_summary.to_owned()),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 6, 62, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(14, 7, 16, 1),
            WidgetKind::Button(Button::new("&Elevate").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(34, 7, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds a titled popup menu without buttons, sized to its rows.
    fn popup_list(
        kind: DialogKind,
        title: &str,
        rows: Vec<String>,
        row_text: RowText,
        empty: &str,
        footer: Option<&str>,
    ) -> Dialog {
        let disabled = rows.is_empty();
        let rows: Vec<String> = if disabled {
            vec![empty.to_owned()]
        } else {
            rows
        };
        let rows: Vec<String> = if row_text == RowText::Hotkeys {
            rows.into_iter().map(|row| format!(" {row}")).collect()
        } else {
            rows
        };
        let framed = |text: &str| str_display_width(text).saturating_add(4);
        let width = rows
            .iter()
            .map(|row| str_display_width(&row_text.fit(row, u16::MAX)).saturating_add(2))
            .fold(framed(title).max(footer.map_or(0, framed)), u16::max);
        let height = u16::try_from(rows.len()).unwrap_or(u16::MAX);
        let mut list = ListBox::menu(rows, BTreeSet::new());
        list.row_text = row_text;
        list.disabled = disabled;
        let mut dlg =
            Dialog::new(title, width.saturating_add(2), height.saturating_add(2)).with_kind(kind);
        dlg.menu_style = true;
        dlg.footer = footer.map(str::to_owned);
        dlg.add_widget(
            WidgetId("items"),
            Rect::new(0, 0, width, height),
            WidgetKind::ListBox(list),
        );
        dlg
    }

    /// Builds the `F2` User Menu; `rows` mark their hotkey with `&`.
    #[must_use]
    pub fn user_menu_dialog(rows: Vec<String>) -> Dialog {
        Self::popup_list(
            DialogKind::UserMenu,
            "User Menu",
            rows,
            RowText::Hotkeys,
            "(No menu entries)",
            None,
        )
    }

    /// Builds a history popup (`Alt+F8` Commands, `Alt+F11` View/Edit, `Alt+F12` Folders).
    /// Entries of the path histories are shown under `home` as `~`.
    #[must_use]
    pub fn history_dialog(
        kind: DialogKind,
        title: &str,
        entries: Vec<String>,
        home: &str,
    ) -> Dialog {
        let row_text = if kind == DialogKind::CommandHistory {
            RowText::Command
        } else {
            RowText::Path {
                home: home.to_owned(),
            }
        };
        let footer = (kind == DialogKind::FolderHistory)
            .then_some("Ctrl+Enter Copy  Shift+Enter Keep order  Ctrl+Shift+Enter Opposite");
        Self::popup_list(
            kind,
            title,
            entries,
            row_text,
            "(No history entries)",
            footer,
        )
    }

    /// Builds the `F12` Screens switcher.
    #[must_use]
    pub fn screens_dialog(screens: Vec<String>) -> Dialog {
        Self::popup_list(
            DialogKind::Screens,
            "Screens",
            screens,
            RowText::Command,
            "(No screens)",
            None,
        )
    }

    /// Builds the `Open With` (`Files -> Open With`) dialog listing macOS `LaunchServices` apps,
    /// a custom app chooser option, and Reveal in Finder.
    #[must_use]
    pub fn open_with_dialog(target_label: &str, mut app_labels: Vec<String>) -> Dialog {
        app_labels.push("Choose Custom Application...".to_owned());
        app_labels.push("Reveal in Finder".to_owned());
        let mut dlg = Dialog::new("Open With", 60, 16).with_kind(DialogKind::OpenWith);
        dlg.add_widget(
            WidgetId("lbl_target"),
            Rect::new(2, 1, 54, 1),
            WidgetKind::Label(format!("Open: {target_label}")),
        );
        dlg.add_widget(
            WidgetId("items"),
            Rect::new(2, 2, 54, 8),
            WidgetKind::ListBox(ListBox::new(app_labels)),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 10, 58, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(14, 11, 14, 1),
            WidgetKind::Button(Button::new("&Open").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(32, 11, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Convenience sample Copy dialog with full local capabilities enabled.
    #[must_use]
    pub fn sample_copy_dialog() -> Dialog {
        crate::transfer::copy_dialog(&crate::transfer::CopyDialogSpec {
            kind: DialogKind::Copy,
            title: "Copy",
            prompt: "Copy selected items to:".to_owned(),
            dest: "/tmp",
            caps: CopyCapabilities::all(),
            choices: &f9_contracts::CopySettings::default(),
        })
    }

    /// Builds the `F7` Make Directory dialog.
    #[must_use]
    pub fn mkdir_dialog() -> Dialog {
        let mut dlg = Dialog::new("Make Directory", 56, 10).with_kind(DialogKind::MakeDirectory);
        dlg.add_widget(
            WidgetId("lbl_mkdir"),
            Rect::new(2, 1, 50, 1),
            WidgetKind::Label("Create directory (supports nested paths):".to_owned()),
        );
        dlg.add_widget(
            WidgetId("dir_name"),
            Rect::new(2, 2, 50, 1),
            WidgetKind::TextInput(TextInput::new("")),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 5, 54, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(14, 6, 12, 1),
            WidgetKind::Button(Button::new("&Create").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(30, 6, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the `Alt+F7` Find File search criteria dialog with full options and inline validation.
    #[allow(clippy::too_many_lines)]
    #[must_use]
    pub fn find_file_dialog_with_options(opts: &FindFileDialogOptions) -> Dialog {
        let has_err = opts.error_message.as_deref().is_some_and(|s| !s.is_empty());
        let height = if has_err { 21 } else { 19 };
        let mut dlg = Dialog::new("Find File", 74, height).with_kind(DialogKind::FindFile);
        dlg.add_widget(
            WidgetId("lbl_mask"),
            Rect::new(2, 1, 68, 1),
            WidgetKind::Label(
                "A file mask or several file masks (*, ?, <group>, /regex/flags):".to_owned(),
            ),
        );
        dlg.add_widget(
            WidgetId("mask"),
            Rect::new(2, 2, 68, 1),
            WidgetKind::TextInput(
                TextInput::new(&opts.mask).with_history(opts.mask_history.clone()),
            ),
        );
        let content_label = if opts.search_hex {
            "Containing hex (e.g. DE AD BE EF):"
        } else {
            "Containing text (optional):"
        };
        dlg.add_widget(
            WidgetId("lbl_content"),
            Rect::new(2, 4, 68, 1),
            WidgetKind::Label(content_label.to_owned()),
        );
        dlg.add_widget(
            WidgetId("content"),
            Rect::new(2, 5, 68, 1),
            WidgetKind::TextInput(
                TextInput::new(&opts.content).with_history(opts.content_history.clone()),
            ),
        );

        dlg.add_widget(
            WidgetId("case_sensitive_mask"),
            Rect::new(2, 7, 34, 1),
            WidgetKind::Checkbox(Checkbox::new(
                "Match case in &file names",
                opts.case_sensitive_mask,
            )),
        );
        dlg.add_widget(
            WidgetId("case_sensitive_text"),
            Rect::new(2, 8, 34, 1),
            WidgetKind::Checkbox(Checkbox::new(
                "&Case sensitive text",
                opts.case_sensitive_text,
            )),
        );
        let mut cb_arc = Checkbox::new(
            "Search in &archives",
            opts.search_archives && opts.allow_search_archives,
        );
        cb_arc.disabled = !opts.allow_search_archives;
        dlg.add_widget(
            WidgetId("search_archives"),
            Rect::new(2, 9, 34, 1),
            WidgetKind::Checkbox(cb_arc),
        );
        dlg.add_widget(
            WidgetId("whole_words"),
            Rect::new(2, 10, 34, 1),
            WidgetKind::Checkbox(Checkbox::new("&Whole words", opts.whole_words)),
        );

        dlg.add_widget(
            WidgetId("search_folders"),
            Rect::new(38, 7, 32, 1),
            WidgetKind::Checkbox(Checkbox::new("Search for f&olders", opts.search_folders)),
        );
        dlg.add_widget(
            WidgetId("search_hex"),
            Rect::new(38, 8, 32, 1),
            WidgetKind::Checkbox(Checkbox::new("Search for &hex", opts.search_hex)),
        );
        let mut cb_sym = Checkbox::new(
            "Follow symbolic &links",
            opts.follow_symlinks && opts.allow_follow_symlinks,
        );
        cb_sym.disabled = !opts.allow_follow_symlinks;
        dlg.add_widget(
            WidgetId("follow_symlinks"),
            Rect::new(38, 9, 32, 1),
            WidgetKind::Checkbox(cb_sym),
        );
        let mut cb_spot = Checkbox::new(
            "Use macOS &Spotlight index",
            opts.use_spotlight && opts.allow_use_spotlight,
        );
        cb_spot.disabled = !opts.allow_use_spotlight;
        dlg.add_widget(
            WidgetId("use_spotlight"),
            Rect::new(38, 10, 32, 1),
            WidgetKind::Checkbox(cb_spot),
        );

        let areas = if opts.allow_all_areas {
            vec![
                "This folder and its subfolders".to_owned(),
                "This folder only".to_owned(),
                "Selected folders".to_owned(),
                "Everything under /".to_owned(),
                "In PATH folders".to_owned(),
                "All local volumes".to_owned(),
                "All fixed volumes".to_owned(),
            ]
        } else {
            vec![
                "This folder and its subfolders".to_owned(),
                "This folder only".to_owned(),
            ]
        };
        let selected_area = opts.search_area_index.min(areas.len().saturating_sub(1));
        dlg.add_widget(
            WidgetId("lbl_area"),
            Rect::new(2, 12, 20, 1),
            WidgetKind::Label("Select search area:".to_owned()),
        );
        dlg.add_widget(
            WidgetId("search_area"),
            Rect::new(23, 12, 47, 1),
            WidgetKind::ComboBox(ComboBox::new(areas, selected_area)),
        );

        let sep_y = if let Some(err) = opts.error_message.as_deref().filter(|s| !s.is_empty()) {
            dlg.add_widget(
                WidgetId("lbl_error"),
                Rect::new(2, 14, 68, 1),
                WidgetKind::Label(format!("Error: {err}")),
            );
            16
        } else {
            14
        };
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, sep_y, 72, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(23, sep_y + 1, 12, 1),
            WidgetKind::Button(Button::new("&Find").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(39, sep_y + 1, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the `Alt+F7` Find File search criteria dialog with default options.
    #[must_use]
    pub fn find_file_dialog(initial_mask: &str, use_spotlight: bool) -> Dialog {
        Self::find_file_dialog_with_options(&FindFileDialogOptions {
            mask: initial_mask.to_owned(),
            use_spotlight,
            ..FindFileDialogOptions::default()
        })
    }

    /// Builds the `Find Results` picker dialog allowing jump-to-panel navigation.
    #[must_use]
    pub fn find_results_dialog(summary: &str, entries: Vec<String>) -> Dialog {
        let mut dlg = Dialog::new("Find Results", 68, 17).with_kind(DialogKind::FindResults);
        dlg.add_widget(
            WidgetId("lbl_summary"),
            Rect::new(2, 1, 62, 1),
            WidgetKind::Label(summary.to_owned()),
        );
        dlg.add_widget(
            WidgetId("items"),
            Rect::new(2, 2, 62, 9),
            WidgetKind::ListBox(ListBox::new(if entries.is_empty() {
                vec!["(No matching files)".to_owned()]
            } else {
                entries
            })),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 12, 66, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(18, 13, 14, 1),
            WidgetKind::Button(Button::new("&Go To").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(36, 13, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the `Alt+F1` / `Alt+F2` Location menu, opened at column `x` and sized to its rows.
    #[must_use]
    pub fn change_location_dialog(
        rows: Vec<String>,
        separators: BTreeSet<usize>,
        x: u16,
    ) -> Dialog {
        const FOOTER: &str = "Ins Ctrl+N Del";
        let footer_width = u16::try_from(FOOTER.len() + 4).unwrap_or(u16::MAX);
        let width = rows
            .iter()
            .map(|row| row.replace("&&", "\0").replace('&', "").replace('\0', "&"))
            .map(|text| str_display_width(&text).saturating_add(2))
            .fold(footer_width, u16::max);
        let height = u16::try_from(rows.len()).unwrap_or(u16::MAX);
        let rows = rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                if separators.contains(&index) {
                    row
                } else {
                    format!(" {row}")
                }
            })
            .collect();
        let mut dlg = Dialog::new(
            "Location",
            width.saturating_add(2),
            height.saturating_add(2),
        )
        .with_kind(DialogKind::ChangeLocation)
        .anchored_at(x);
        dlg.menu_style = true;
        dlg.footer = Some(FOOTER.to_owned());
        dlg.add_widget(
            WidgetId("items"),
            Rect::new(0, 0, width, height),
            WidgetKind::ListBox(ListBox::menu(rows, separators)),
        );
        dlg
    }

    /// Returns the column where menus that belong to `side`'s panel open.
    #[must_use]
    pub fn panel_menu_x(&self, side: PanelSide) -> u16 {
        let cols = self.buffer.cols();
        let rect = self
            .panel_rects(cols, self.buffer.rows())
            .into_iter()
            .find_map(|(panel, rect)| (panel == side).then_some(rect).flatten());
        let x = match rect {
            Some(rect) if side == PanelSide::Right && rect.x == 0 && rect.width > 40 => cols / 2,
            Some(rect) => rect.x,
            None if side == PanelSide::Right && !self.horizontal_split => cols / 2,
            None => 0,
        };
        x + 5
    }

    /// Builds the `Folder Bookmarks` dialog.
    #[must_use]
    pub fn bookmarks_dialog(entries: Vec<String>) -> Dialog {
        let mut dlg =
            Dialog::new("Folder Bookmarks", 64, 16).with_kind(DialogKind::FolderBookmarks);
        dlg.add_widget(
            WidgetId("items"),
            Rect::new(2, 1, 58, 9),
            WidgetKind::ListBox(ListBox::new(entries)),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 11, 62, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(16, 12, 14, 1),
            WidgetKind::Button(Button::new("&Open").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(34, 12, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Shows the screen behind the document until the next key.
    pub const fn start_peek(&mut self, terminal: bool) {
        self.peek = Some(terminal);
    }

    /// Builds the Viewer's `Ctrl+F7` filter dialog.
    #[must_use]
    pub fn grep_dialog(
        pattern: &str,
        exclude: &str,
        context: usize,
        case_sensitive: bool,
        whole_words: bool,
        history: &[String],
        exclude_history: &[String],
    ) -> Dialog {
        let mut dlg = Dialog::new("Grep", 62, 14).with_kind(DialogKind::ViewerGrep);
        let mut add = |id: &'static str, x: u16, y: u16, width: u16, kind: WidgetKind| {
            dlg.add_widget(WidgetId(id), Rect::new(x, y, width, 1), kind);
        };
        add(
            "lbl_pattern",
            2,
            1,
            56,
            WidgetKind::Label("Show lines matching:".to_owned()),
        );
        add(
            "pattern",
            2,
            2,
            56,
            WidgetKind::TextInput(TextInput::new(pattern).with_history(history.to_vec())),
        );
        add(
            "lbl_exclude",
            2,
            3,
            56,
            WidgetKind::Label("Except lines matching:".to_owned()),
        );
        add(
            "exclude",
            2,
            4,
            56,
            WidgetKind::TextInput(TextInput::new(exclude).with_history(exclude_history.to_vec())),
        );
        add(
            "lbl_context",
            2,
            6,
            30,
            WidgetKind::Label("Context lines around:".to_owned()),
        );
        add(
            "context",
            33,
            6,
            6,
            WidgetKind::TextInput(TextInput::new(context.to_string())),
        );
        add(
            "case_sensitive",
            2,
            7,
            26,
            WidgetKind::Checkbox(Checkbox::new("&Case sensitive", case_sensitive)),
        );
        add(
            "whole_words",
            30,
            7,
            26,
            WidgetKind::Checkbox(Checkbox::new("&Whole words", whole_words)),
        );
        add("sep", 0, 9, 60, WidgetKind::Separator);
        add(
            "ok",
            16,
            10,
            14,
            WidgetKind::Button(Button::new("&Filter").default_button()),
        );
        add(
            "cancel",
            34,
            10,
            12,
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the Viewer / Editor / Hex `F7` Search (or `Ctrl+F7` Replace) dialog with regex option and inline errors.
    #[must_use]
    pub fn document_search_dialog_with_options(
        allow_replace: bool,
        initial_query: &str,
        initial_replace: &str,
        case_sensitive: bool,
        use_regex: bool,
        error_message: Option<&str>,
    ) -> Dialog {
        let title = if allow_replace {
            "Find / Replace"
        } else {
            "Search Document"
        };
        let has_err = error_message.is_some_and(|s| !s.is_empty());
        let base_h = if allow_replace { 14 } else { 11 };
        let height = if has_err { base_h + 2 } else { base_h };
        let kind = if allow_replace {
            DialogKind::FindReplace
        } else {
            DialogKind::DocumentSearch
        };
        let mut dlg = Dialog::new(title, 62, height).with_kind(kind);
        dlg.add_widget(
            WidgetId("lbl_find"),
            Rect::new(2, 1, 56, 1),
            WidgetKind::Label("Search for:".to_owned()),
        );
        dlg.add_widget(
            WidgetId("query"),
            Rect::new(2, 2, 56, 1),
            WidgetKind::TextInput(TextInput::new(initial_query)),
        );
        let opt_y = if allow_replace {
            dlg.add_widget(
                WidgetId("lbl_replace"),
                Rect::new(2, 4, 56, 1),
                WidgetKind::Label("Replace with (leave empty for search only):".to_owned()),
            );
            dlg.add_widget(
                WidgetId("replace"),
                Rect::new(2, 5, 56, 1),
                WidgetKind::TextInput(TextInput::new(initial_replace)),
            );
            7
        } else {
            4
        };
        dlg.add_widget(
            WidgetId("case_sensitive"),
            Rect::new(2, opt_y, 26, 1),
            WidgetKind::Checkbox(Checkbox::new("&Case sensitive", case_sensitive)),
        );
        dlg.add_widget(
            WidgetId("use_regex"),
            Rect::new(30, opt_y, 28, 1),
            WidgetKind::Checkbox(Checkbox::new("&Regular expression", use_regex)),
        );
        let sep_y = if let Some(err) = error_message.filter(|s| !s.is_empty()) {
            dlg.add_widget(
                WidgetId("lbl_error"),
                Rect::new(2, opt_y + 2, 56, 1),
                WidgetKind::Label(format!("Error: {err}")),
            );
            opt_y + 4
        } else {
            opt_y + 2
        };
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, sep_y, 60, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(16, sep_y + 1, 14, 1),
            WidgetKind::Button(Button::new("&Search").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(34, sep_y + 1, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the Viewer / Editor / Hex `F7` Search (or `Ctrl+F7` Replace) dialog.
    #[must_use]
    pub fn document_search_dialog(allow_replace: bool, initial_query: &str) -> Dialog {
        Self::document_search_dialog_with_options(
            allow_replace,
            initial_query,
            "",
            false,
            false,
            None,
        )
    }

    /// Builds the `F5` Go To Line / Hex Offset dialog.
    #[must_use]
    pub fn document_goto_dialog(is_hex: bool) -> Dialog {
        let prompt = if is_hex {
            "Go to byte offset (decimal or 0xHEX):"
        } else {
            "Go to 1-based line number:"
        };
        let mut dlg = Dialog::new("Go To", 52, 10).with_kind(DialogKind::GoTo);
        dlg.add_widget(
            WidgetId("lbl_goto"),
            Rect::new(2, 1, 46, 1),
            WidgetKind::Label(prompt.to_owned()),
        );
        dlg.add_widget(
            WidgetId("target"),
            Rect::new(2, 2, 46, 1),
            WidgetKind::TextInput(TextInput::new("")),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 5, 50, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(12, 6, 12, 1),
            WidgetKind::Button(Button::new("&Go").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(28, 6, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the `F8` Select Encoding dialog.
    #[must_use]
    pub fn document_encoding_dialog(encodings: Vec<String>, selected: usize) -> Dialog {
        let mut list = ListBox::new(encodings);
        list.selected = selected;
        let mut dlg = Dialog::new("Select Encoding", 48, 18).with_kind(DialogKind::SelectEncoding);
        dlg.add_widget(
            WidgetId("items"),
            Rect::new(2, 1, 42, 11),
            WidgetKind::ListBox(list),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 13, 46, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(10, 14, 12, 1),
            WidgetKind::Button(Button::new("&Apply").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(26, 14, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Asks for the passphrase of the private key `key` that `host` would accept.
    #[must_use]
    pub fn ssh_passphrase_dialog(host: &str, key: &str, wrong: bool) -> Dialog {
        let mut dlg =
            Dialog::new("SSH Key Passphrase", 70, 14).with_kind(DialogKind::SshPassphrase);
        let question = if wrong {
            "That passphrase did not open the key. Try again:"
        } else {
            "Enter the passphrase of the private key:"
        };
        let lines = [
            ("lbl_host", 1, format!("{host} accepts a protected key.")),
            ("lbl_key", 2, key.to_owned()),
            ("lbl_ask", 4, question.to_owned()),
            (
                "lbl_skip",
                6,
                "Leave it empty to go on without this key.".to_owned(),
            ),
        ];
        for (id, row, text) in lines {
            dlg.add_widget(
                WidgetId(id),
                Rect::new(2, row, 64, 1),
                WidgetKind::Label(text),
            );
        }
        dlg.add_widget(
            WidgetId("passphrase"),
            Rect::new(2, 5, 64, 1),
            WidgetKind::TextInput(TextInput::new("").masked()),
        );
        dlg.add_widget(
            WidgetId("save"),
            Rect::new(2, 7, 40, 1),
            WidgetKind::Checkbox(Checkbox::new("&Save it in the Keychain", false)),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 9, 68, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(18, 10, 14, 1),
            WidgetKind::Button(Button::new("&Unlock").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(36, 10, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Says why a large file is not edited as text and offers the hex editor.
    #[must_use]
    pub fn large_file_dialog() -> Dialog {
        let mut dlg = Dialog::new("Large File", 66, 9).with_kind(DialogKind::LargeFileHex);
        let lines = [
            ("lbl_why", 1, "Files over 16 MiB can't be edited as text."),
            (
                "lbl_offer",
                2,
                "The hex editor edits them without loading them whole.",
            ),
        ];
        for (id, row, text) in lines {
            dlg.add_widget(
                WidgetId(id),
                Rect::new(2, row, 60, 1),
                WidgetKind::Label(text.to_owned()),
            );
        }
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 4, 64, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(14, 5, 18, 1),
            WidgetKind::Button(Button::new("Edit in &Hex").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(36, 5, 14, 1),
            WidgetKind::Button(Button::new("&View Only").cancel_button()),
        );
        dlg
    }

    /// Asks for a server to connect to; `aliases` are completed while typing.
    #[must_use]
    pub fn connect_address_dialog(aliases: Vec<String>) -> Dialog {
        let mut dlg = Self::panel_input_dialog(
            DialogKind::ConnectAddress,
            "Connect to Address",
            "URL or SSH host alias:",
            "",
            "&Connect",
        );
        if let Some(widget) = dlg.widget_mut(WidgetId("path"))
            && let WidgetKind::TextInput(input) = &mut widget.kind
        {
            input.completions = aliases;
        }
        dlg
    }

    pub fn panel_input_dialog(
        kind: DialogKind,
        title: &str,
        label: &str,
        input: &str,
        action: &str,
    ) -> Dialog {
        let mut dlg = Self::save_as_dialog(input).with_kind(kind);
        title.clone_into(&mut dlg.title);
        if let Some(widget) = dlg.widget_mut(WidgetId("lbl_save")) {
            widget.kind = WidgetKind::Label(label.to_owned());
        }
        if let Some(widget) = dlg.widget_mut(WidgetId("ok")) {
            widget.kind = WidgetKind::Button(Button::new(action).default_button());
        }
        dlg
    }

    pub fn find_folder_dialog(entries: Vec<String>, selected: usize) -> Dialog {
        let mut dlg = Dialog::new("Find Folder", 62, 10).with_kind(DialogKind::FindFolder);
        let mut list = ListBox::new(entries);
        list.move_selection(isize::try_from(selected).unwrap_or(0), 8);
        dlg.add_widget(
            WidgetId("items"),
            Rect::new(0, 0, 60, 8),
            WidgetKind::ListBox(list),
        );
        dlg
    }

    fn handle_folder_dialog(&mut self, event: &InputEvent) -> Option<ShellEvent> {
        let dialog = self
            .dialog_host
            .top_mut()
            .filter(|dialog| dialog.kind == DialogKind::FindFolder)?;
        let outcome = match event {
            InputEvent::Key { code, .. } => match code {
                KeyCode::Enter => Some(DialogOutcome::Accepted(WidgetId("ok"))),
                KeyCode::Left => Some(DialogOutcome::Accepted(WidgetId("parent"))),
                KeyCode::Right => Some(DialogOutcome::Accepted(WidgetId("expand"))),
                KeyCode::Function(2) => Some(DialogOutcome::Accepted(WidgetId("refresh"))),
                KeyCode::Function(10) => Some(DialogOutcome::Cancelled),
                _ => None,
            },
            _ => None,
        };
        if let Some(outcome) = outcome {
            let dialog = self.dialog_host.pop()?;
            let values = if outcome == DialogOutcome::Cancelled {
                Vec::new()
            } else {
                collect_dialog_values(&dialog)
            };
            self.render();
            return Some(ShellEvent::DialogClosed {
                kind: dialog.kind,
                payload: dialog.payload,
                values,
                outcome,
            });
        }
        if ListNavigation::from_event(event).is_some() {
            dialog.footer = None;
            return None;
        }
        let mut query = dialog
            .footer
            .as_deref()
            .and_then(|footer| footer.strip_suffix('_'))
            .unwrap_or("")
            .to_owned();
        match event {
            InputEvent::Text(text) => query.extend(text.chars().filter(|ch| !ch.is_control())),
            InputEvent::Key {
                code: KeyCode::Char(ch),
                modifiers,
            } if !modifiers.control && !modifiers.command && !ch.is_control() => query.push(*ch),
            InputEvent::Key {
                code: KeyCode::Backspace,
                ..
            } => {
                query.pop();
            }
            InputEvent::Key {
                code: KeyCode::Up | KeyCode::Down,
                ..
            } => {
                dialog.footer = None;
                return None;
            }
            _ => return None,
        }
        let prefix = query.to_lowercase();
        if let Some(widget) = dialog.widget_mut(WidgetId("items")) {
            if let WidgetKind::ListBox(list) = &mut widget.kind {
                if !query.is_empty() {
                    let position = list.items.iter().skip(1).position(|label| {
                        label
                            .trim_start_matches(['│', '├', '└', '─', ' '])
                            .to_lowercase()
                            .starts_with(&prefix)
                    });
                    if let Some(index) = position {
                        let delta = isize::try_from(index + 1).unwrap_or(0)
                            - isize::try_from(list.selected).unwrap_or(0);
                        list.move_selection(delta, usize::from(widget.rect.height));
                    }
                }
            }
        }
        dialog.footer = (!query.is_empty()).then(|| format!("{query}_"));
        self.render();
        Some(ShellEvent::None)
    }

    /// Builds the `Save As` dialog for untitled (`<stdin>`) documents.
    #[must_use]
    pub fn save_as_dialog(suggested_path: &str) -> Dialog {
        let mut dlg = Dialog::new("Save As", 60, 10).with_kind(DialogKind::SaveAs);
        dlg.add_widget(
            WidgetId("lbl_save"),
            Rect::new(2, 1, 54, 1),
            WidgetKind::Label("Save document to path:".to_owned()),
        );
        dlg.add_widget(
            WidgetId("path"),
            Rect::new(2, 2, 54, 1),
            WidgetKind::TextInput(TextInput::new(suggested_path)),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 5, 58, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(16, 6, 12, 1),
            WidgetKind::Button(Button::new("&Save").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(32, 6, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the `Shift+F1` Create Archive options dialog supporting `.zip`, `.tar.gz`, `.tar.zst`, `.tar`, and `.7z`.
    #[must_use]
    pub fn create_archive_dialog(default_stem_path: &str) -> Dialog {
        let mut dlg = Dialog::new("Create Archive", 60, 13).with_kind(DialogKind::CreateArchive);
        dlg.add_widget(
            WidgetId("lbl_arc"),
            Rect::new(2, 1, 54, 1),
            WidgetKind::Label("Archive path (extension auto-adjusted for format):".to_owned()),
        );
        dlg.add_widget(
            WidgetId("archive_path"),
            Rect::new(2, 2, 54, 1),
            WidgetKind::TextInput(TextInput::new(default_stem_path)),
        );
        dlg.add_widget(
            WidgetId("lbl_fmt"),
            Rect::new(2, 4, 18, 1),
            WidgetKind::Label("Archive format:".to_owned()),
        );
        dlg.add_widget(
            WidgetId("format"),
            Rect::new(20, 4, 24, 1),
            WidgetKind::ComboBox(ComboBox::new(
                vec![
                    "ZIP (.zip)".to_owned(),
                    "TAR+GZIP (.tar.gz)".to_owned(),
                    "TAR+ZSTD (.tar.zst)".to_owned(),
                    "TAR (.tar)".to_owned(),
                    "7-Zip (.7z)".to_owned(),
                ],
                0,
            )),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 8, 58, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(16, 9, 12, 1),
            WidgetKind::Button(Button::new("&Create").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(32, 9, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds a Create Link (`Alt+F6`) dialog with unsupported link types gated by [`LinkCapabilities`].
    #[must_use]
    pub fn create_link_dialog(target: &str, link_name: &str, caps: LinkCapabilities) -> Dialog {
        let mut dlg = Dialog::new("Create Link", 56, 13).with_kind(DialogKind::CreateLink);
        dlg.add_widget(
            WidgetId("lbl_link"),
            Rect::new(2, 1, 50, 1),
            WidgetKind::Label(format!("Link to: {target}")),
        );
        dlg.add_widget(
            WidgetId("link_name"),
            Rect::new(2, 2, 50, 1),
            WidgetKind::TextInput(TextInput::new(link_name)),
        );
        let mut types = Vec::new();
        if caps.symlink_relative {
            types.push("Relative Symlink".to_owned());
        }
        if caps.symlink_absolute {
            types.push("Absolute Symlink".to_owned());
        }
        if caps.hard_link {
            types.push("Hard Link".to_owned());
        }
        if caps.mac_alias {
            types.push("macOS Finder Alias".to_owned());
        }
        if types.is_empty() {
            types.push("(Unsupported)".to_owned());
        }
        let mut combo = ComboBox::new(types, 0);
        combo.disabled = !caps.any();
        dlg.add_widget(
            WidgetId("link_type"),
            Rect::new(2, 4, 34, 1),
            WidgetKind::ComboBox(combo),
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(14, 8, 12, 1),
            WidgetKind::Button(Button::new("&Create").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(30, 8, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the `Num +` ("Select Group") or `Num -` ("Unselect Group") file mask dialog.
    #[must_use]
    pub fn group_selection_dialog(select: bool, default_mask: &str) -> Dialog {
        let title = if select {
            "Select Group"
        } else {
            "Unselect Group"
        };
        let prompt = if select {
            "Select items matching mask (e.g. *.rs,*.toml|*_test.rs):"
        } else {
            "Unselect items matching mask (e.g. *.tmp,*.log):"
        };
        let ok_label = if select { "&Select" } else { "&Unselect" };
        let kind = if select {
            DialogKind::SelectGroup
        } else {
            DialogKind::UnselectGroup
        };
        let mut dlg = Dialog::new(title, 62, 11).with_kind(kind);
        dlg.add_widget(
            WidgetId("lbl_mask"),
            Rect::new(2, 1, 56, 1),
            WidgetKind::Label(prompt.to_owned()),
        );
        dlg.add_widget(
            WidgetId("mask"),
            Rect::new(2, 2, 56, 1),
            WidgetKind::TextInput(TextInput::new(default_mask)),
        );
        dlg.add_widget(
            WidgetId("case_sensitive"),
            Rect::new(2, 4, 34, 1),
            WidgetKind::Checkbox(Checkbox::new("&Case sensitive", false)),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 6, 60, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(16, 7, 14, 1),
            WidgetKind::Button(Button::new(ok_label).default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(34, 7, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the `Ctrl+I` interactive File Filter dialog backed by `f9_core::FileFilter`.
    #[must_use]
    pub fn file_filter_dialog(
        current_mask: &str,
        apply_to_dirs: bool,
        case_sensitive: bool,
        enabled: bool,
    ) -> Dialog {
        let mut dlg = Dialog::new("File Filter", 62, 13).with_kind(DialogKind::FileFilter);
        dlg.add_widget(
            WidgetId("lbl_filter"),
            Rect::new(2, 1, 56, 1),
            WidgetKind::Label("File mask (include|exclude, empty clears filter):".to_owned()),
        );
        dlg.add_widget(
            WidgetId("mask"),
            Rect::new(2, 2, 56, 1),
            WidgetKind::TextInput(TextInput::new(current_mask)),
        );
        dlg.add_widget(
            WidgetId("enabled"),
            Rect::new(2, 4, 36, 1),
            WidgetKind::Checkbox(Checkbox::new("&Enable panel filter", enabled)),
        );
        dlg.add_widget(
            WidgetId("apply_to_dirs"),
            Rect::new(2, 5, 42, 1),
            WidgetKind::Checkbox(Checkbox::new("Apply filter to &directories", apply_to_dirs)),
        );
        dlg.add_widget(
            WidgetId("case_sensitive"),
            Rect::new(2, 6, 36, 1),
            WidgetKind::Checkbox(Checkbox::new("&Case sensitive", case_sensitive)),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 8, 60, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(16, 9, 14, 1),
            WidgetKind::Button(Button::new("&Apply").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(34, 9, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    /// Builds the interactive SSH TOFU host-key confirmation dialog.
    #[must_use]
    pub fn ssh_host_key_dialog(host_pattern: &str, algorithm: &str, fingerprint: &str) -> Dialog {
        let mut dlg =
            Dialog::new("Verify SSH Host Key", 70, 13).with_kind(DialogKind::VerifySshHostKey);
        dlg.warning_style = true;
        dlg.add_widget(
            WidgetId("lbl_warn"),
            Rect::new(2, 1, 64, 1),
            WidgetKind::Label(format!(
                "Authenticity of SSH host '{host_pattern}' cannot be verified."
            )),
        );
        dlg.add_widget(
            WidgetId("lbl_algo"),
            Rect::new(2, 3, 64, 1),
            WidgetKind::Label(format!("Key algorithm: {algorithm}")),
        );
        dlg.add_widget(
            WidgetId("lbl_fp"),
            Rect::new(2, 4, 64, 1),
            WidgetKind::Label(format!("Fingerprint:   {fingerprint}")),
        );
        dlg.add_widget(
            WidgetId("lbl_ask"),
            Rect::new(2, 6, 64, 1),
            WidgetKind::Label("Trust this key and save it to ~/.ssh/known_hosts?".to_owned()),
        );
        dlg.add_widget(
            WidgetId("sep"),
            Rect::new(0, 8, 68, 1),
            WidgetKind::Separator,
        );
        dlg.add_widget(
            WidgetId("ok"),
            Rect::new(16, 9, 18, 1),
            WidgetKind::Button(Button::new("&Trust && Connect").default_button()),
        );
        dlg.add_widget(
            WidgetId("cancel"),
            Rect::new(38, 9, 12, 1),
            WidgetKind::Button(Button::new("Cancel").cancel_button()),
        );
        dlg
    }

    // Accessors for state the runtime reads and drives; invariants live in the dedicated methods.

    #[must_use]
    pub const fn buffer(&self) -> &DoubleBuffer {
        &self.buffer
    }

    #[must_use]
    pub const fn palette(&self) -> &ThemePalette {
        &self.palette
    }

    /// Takes effect with the next [`Self::set_theme`].
    pub const fn set_syntax_highlighting(&mut self, enabled: bool) {
        self.syntax_palette.highlighting = enabled;
    }

    #[must_use]
    pub const fn syntax_palette(&self) -> SyntaxPalette {
        self.syntax_palette
    }

    #[must_use]
    pub const fn active_panel(&self) -> PanelSide {
        self.active_panel
    }

    pub const fn set_active_panel(&mut self, value: PanelSide) {
        self.active_panel = value;
    }

    #[must_use]
    pub const fn horizontal_split(&self) -> bool {
        self.horizontal_split
    }

    pub const fn set_horizontal_split(&mut self, value: bool) {
        self.horizontal_split = value;
    }

    #[must_use]
    pub const fn show_title_bar(&self) -> bool {
        self.show_title_bar
    }

    #[must_use]
    pub const fn tree_auto_change_folder(&self) -> bool {
        self.tree_auto_change_folder
    }

    pub const fn set_tree_auto_change_folder(&mut self, value: bool) {
        self.tree_auto_change_folder = value;
    }

    #[must_use]
    pub const fn copy_capabilities(&self) -> CopyCapabilities {
        self.active_copy_capabilities
    }

    pub const fn set_copy_capabilities(&mut self, value: CopyCapabilities) {
        self.active_copy_capabilities = value;
    }

    #[must_use]
    pub const fn command_line(&self) -> &CommandLineState {
        &self.command_line
    }

    pub const fn command_line_mut(&mut self) -> &mut CommandLineState {
        &mut self.command_line
    }

    #[must_use]
    pub const fn terminal_view(&self) -> &TerminalViewState {
        &self.terminal
    }

    pub const fn terminal_view_mut(&mut self) -> &mut TerminalViewState {
        &mut self.terminal
    }

    #[must_use]
    pub const fn document(&self) -> Option<&DocumentViewState> {
        self.active_document.as_ref()
    }

    pub const fn document_mut(&mut self) -> Option<&mut DocumentViewState> {
        self.active_document.as_mut()
    }

    pub fn set_document(&mut self, value: Option<DocumentViewState>) {
        self.active_document = value;
        if let Some(doc) = &mut self.active_document {
            doc.syntax_palette = self.syntax_palette;
        }
    }

    pub const fn take_document(&mut self) -> Option<DocumentViewState> {
        self.active_document.take()
    }

    #[must_use]
    pub const fn diff(&self) -> Option<&DiffViewState> {
        self.active_diff.as_ref()
    }

    pub const fn diff_mut(&mut self) -> Option<&mut DiffViewState> {
        self.active_diff.as_mut()
    }

    pub fn set_diff(&mut self, value: Option<DiffViewState>) {
        self.active_diff = value;
        if let Some(diff) = &mut self.active_diff {
            diff.syntax_palette = self.syntax_palette;
        }
    }

    pub const fn take_diff(&mut self) -> Option<DiffViewState> {
        self.active_diff.take()
    }

    #[must_use]
    pub const fn menu_bar(&self) -> &MenuBar {
        &self.menu_bar
    }

    pub const fn menu_bar_mut(&mut self) -> &mut MenuBar {
        &mut self.menu_bar
    }

    #[must_use]
    pub const fn panel_popup(&self) -> Option<&(PanelSide, PopupMenu)> {
        self.panel_popup.as_ref()
    }

    pub const fn panel_popup_mut(&mut self) -> Option<&mut (PanelSide, PopupMenu)> {
        self.panel_popup.as_mut()
    }

    pub fn set_panel_popup(&mut self, value: Option<(PanelSide, PopupMenu)>) {
        self.panel_popup = value;
    }

    pub const fn take_panel_popup(&mut self) -> Option<(PanelSide, PopupMenu)> {
        self.panel_popup.take()
    }

    #[must_use]
    pub const fn strings(&self) -> &UiStrings {
        &self.strings
    }

    #[must_use]
    pub const fn always_show_menu_bar(&self) -> bool {
        self.always_show_menu_bar
    }

    pub const fn set_always_show_menu_bar(&mut self, value: bool) {
        self.always_show_menu_bar = value;
    }

    #[must_use]
    pub const fn panel_console_lines(&self) -> u8 {
        self.panel_console_lines
    }

    /// Sets the console rows below the panels, the command line included; clamped to
    /// [`f9_contracts::PANEL_CONSOLE_LINES`].
    pub fn set_panel_console_lines(&mut self, lines: u8) {
        let range = f9_contracts::PANEL_CONSOLE_LINES;
        self.panel_console_lines = lines.clamp(*range.start(), *range.end());
    }

    #[must_use]
    pub const fn command_palette(&self) -> &CommandPalette {
        &self.command_palette
    }

    pub const fn command_palette_mut(&mut self) -> &mut CommandPalette {
        &mut self.command_palette
    }

    #[must_use]
    pub const fn dialogs(&self) -> &DialogHost {
        &self.dialog_host
    }

    pub const fn dialogs_mut(&mut self) -> &mut DialogHost {
        &mut self.dialog_host
    }

    #[must_use]
    pub const fn overlay(&self) -> &ActiveOverlay {
        &self.overlay
    }

    pub const fn overlay_mut(&mut self) -> &mut ActiveOverlay {
        &mut self.overlay
    }

    pub fn set_overlay(&mut self, value: ActiveOverlay) {
        self.overlay = value;
    }

    /// Keeps the input cursor on for a full phase from now.
    const fn restart_input_blink(&mut self) {
        self.input_cursor_reset_tick = self.tick;
        // The ticks of an idle stretch are only counted at the next frame.
        self.restart_blink = true;
    }

    /// Ticks until the input cursor blinks on or off; `None` while none blinks.
    #[must_use]
    pub const fn ticks_to_blink(&self) -> Option<u64> {
        if !self.cursor_blinks {
            return None;
        }
        let shown_for = self.tick.wrapping_sub(self.input_cursor_reset_tick);
        Some(INPUT_CURSOR_HALF_PERIOD_TICKS - shown_for % INPUT_CURSOR_HALF_PERIOD_TICKS)
    }

    #[must_use]
    pub const fn tick(&self) -> u64 {
        self.tick
    }

    #[must_use]
    pub const fn show_key_bar(&self) -> bool {
        self.show_key_bar
    }

    #[must_use]
    pub const fn terminal_visible(&self) -> bool {
        self.terminal_visible
    }

    /// Whether keys go to the terminal and not to something shown over it.
    #[must_use]
    pub fn terminal_has_focus(&self) -> bool {
        self.terminal_visible
            && !self.dialog_host.is_open()
            && !self.command_palette.open
            && !self.menu_bar.active
            && self.panel_popup.is_none()
            && matches!(self.overlay, ActiveOverlay::None)
    }

    pub const fn set_terminal_visible(&mut self, visible: bool) {
        self.terminal_visible = visible;
    }

    #[must_use]
    pub fn command_dir(&self) -> Option<&str> {
        self.command_dir.as_deref()
    }

    pub fn set_command_dir(&mut self, dir: Option<String>) {
        self.command_dir = dir;
    }

    #[must_use]
    pub fn status_message(&self) -> &str {
        &self.status_banner
    }

    /// Records the outcome of an operation for callers; errors go through `report_error`.
    pub fn set_status(&mut self, message: impl Into<String>) {
        self.status_banner = message.into();
    }

    /// Returns the last command chosen from the menu bar, which `Shift+F10` repeats.
    #[must_use]
    pub const fn last_menu_command(&self) -> Option<CommandId> {
        self.last_menu_command
    }

    /// Returns the command scope of the context that currently receives keyboard input.
    #[must_use]
    pub fn command_scope(&self) -> CommandScope {
        if self.dialog_host.is_open() {
            CommandScope::Dialog
        } else if self.terminal_visible {
            CommandScope::Terminal
        } else if self.active_diff.is_some() {
            CommandScope::Diff
        } else if let Some(doc) = &self.active_document {
            if doc.mode == DocumentMode::Viewer {
                CommandScope::Viewer
            } else {
                CommandScope::Editor
            }
        } else {
            CommandScope::Panels
        }
    }

    /// Opens the `F1` Command Palette listing global commands plus those of the active context.
    pub fn open_command_palette(&mut self) {
        let scope = self.command_scope();
        let commands = self
            .commands
            .iter()
            .filter(|command| command.scope == CommandScope::Global || command.scope == scope)
            .copied()
            .collect();
        let context = match scope {
            CommandScope::Viewer => "Viewer",
            CommandScope::Editor => "Editor",
            CommandScope::Diff => "Compare files",
            CommandScope::Terminal => "Terminal",
            CommandScope::Dialog => "Dialog",
            CommandScope::Global | CommandScope::Panels => "File panels",
        };
        self.command_palette.open_with(context, commands);
    }

    fn palette_shortcut_event(&self, event: &InputEvent) -> bool {
        let InputEvent::Key { code, modifiers } = *event else {
            return false;
        };
        if self.menu_bar.active
            || self.panel_popup.is_some()
            || self.terminal.pending_paste.is_some()
        {
            return false;
        }
        match code {
            KeyCode::Function(1) => {
                modifiers == Modifiers::NONE
                    && (!self.terminal_visible || self.terminal_panel_keys())
            }
            KeyCode::Char('p' | 'P') => {
                modifiers.any_control()
                    && modifiers.shift
                    && !modifiers.any_option()
                    && !modifiers.command
            }
            _ => false,
        }
    }

    fn scoped_shortcut_event(&self, cmd: CommandId) -> Option<InputEvent> {
        let descriptor = self.commands.iter().find(|command| command.id == cmd)?;
        if matches!(
            descriptor.scope,
            CommandScope::Global | CommandScope::Panels
        ) {
            return None;
        }
        let (code, modifiers) = parse_shortcut(descriptor.shortcut?)?;
        Some(InputEvent::Key { code, modifiers })
    }

    /// Turns a chosen command into the event surfaced to the runtime, resolving shell-owned
    /// commands (`Shift+F10` repeat) locally.
    fn resolve_command(&mut self, cmd: CommandId) -> ShellEvent {
        if cmd.0 == "menu.repeat_last" {
            return match self.last_menu_command {
                Some(last) => {
                    self.status_banner = format!("Repeat {}", last.0);
                    ShellEvent::ExecuteCommand(last)
                }
                None => {
                    "No menu action to repeat".clone_into(&mut self.status_banner);
                    ShellEvent::None
                }
            };
        }
        if cmd.0 == "core.menu_bar" {
            self.menu_bar.open();
            return ShellEvent::None;
        }
        ShellEvent::ExecuteCommand(cmd)
    }

    /// Processes a single [`InputEvent`], updates active modal or panel state, and re-renders.
    #[allow(clippy::too_many_lines)]
    pub fn handle_input(&mut self, event: &InputEvent) -> ShellEvent {
        let bounds = self.buffer.bounds();

        if let InputEvent::Resize { cols, rows } = *event {
            self.keybar_press = None;
            self.resize(cols, rows);
            return ShellEvent::None;
        }
        if let InputEvent::ModifiersChanged(modifiers) = *event {
            let layer = if modifiers.command {
                KeybarLayer::Normal
            } else {
                KeybarLayer::from_modifiers(modifiers)
            };
            if self.keybar_layer != layer {
                self.keybar_layer = layer;
                self.render();
            }
            return ShellEvent::None;
        }
        if let InputEvent::FocusChanged(focused) = *event {
            self.window_focused = focused;
            self.restart_input_blink();
            if !focused {
                self.keybar_layer = KeybarLayer::Normal;
                self.keybar_press = None;
                for panel in &mut self.panels {
                    panel.clear_quick_search();
                }
            }
            self.render();
            return ShellEvent::None;
        }
        if self.peek.is_some()
            && matches!(
                event,
                InputEvent::Key { .. } | InputEvent::Text(_) | InputEvent::MouseDown { .. }
            )
        {
            self.peek = None;
            self.render();
            return ShellEvent::None;
        }
        if matches!(
            event,
            InputEvent::Key { .. }
                | InputEvent::Text(_)
                | InputEvent::MouseDown { .. }
                | InputEvent::MouseDoubleClick { .. }
        ) {
            self.restart_input_blink();
        }
        if matches!(event, InputEvent::Key { .. }) {
            self.keybar_press = None;
        }
        if let Some(action) = self.handle_keybar_mouse(event) {
            return action;
        }

        // 0. Global window shortcuts active in every view and modal state.
        if let InputEvent::Key { code, modifiers } = *event {
            if modifiers.any_option()
                && !modifiers.any_control()
                && !modifiers.command
                && !modifiers.shift
            {
                match code {
                    KeyCode::Function(9) => {
                        return ShellEvent::ExecuteCommand(CommandId("app.toggle_maximized"));
                    }
                    KeyCode::Enter => {
                        return ShellEvent::ExecuteCommand(CommandId("app.toggle_fullscreen"));
                    }
                    _ => {}
                }
            }
        }

        // 1. Cancellable overlays always take highest priority.
        match &mut self.overlay {
            ActiveOverlay::Status(status) => {
                if status.handle_input(event, bounds) == OverlayOutcome::CancelRequested {
                    let task_id = status.task_id;
                    self.overlay = ActiveOverlay::None;
                    self.status_banner = format!("Cancelled task #{task_id}");
                    self.render();
                    return ShellEvent::CancelOverlayTask(task_id);
                }
                self.render();
                return ShellEvent::None;
            }
            ActiveOverlay::Transfer(transfer) => {
                let task_id = transfer.task_id;
                let request = match transfer.handle_input(event, bounds) {
                    OverlayOutcome::CancelRequested => Some(ShellEvent::CancelOverlayTask(task_id)),
                    OverlayOutcome::Background => {
                        self.overlay = ActiveOverlay::None;
                        Some(ShellEvent::BackgroundTask(task_id))
                    }
                    OverlayOutcome::Running => None,
                };
                self.render();
                return request.unwrap_or(ShellEvent::None);
            }
            ActiveOverlay::FindResults(results) => {
                let action = results.handle_input(event, bounds);
                if action == FindResultsAction::Close {
                    self.overlay = ActiveOverlay::None;
                }
                self.render();
                return ShellEvent::FindResultsAction(action);
            }
            ActiveOverlay::None => {}
        }

        // 2. Active Command Palette (F1).
        if self.command_palette.open {
            if let InputEvent::Key {
                code: KeyCode::Char(ch),
                modifiers,
            } = *event
            {
                if modifiers.command && !modifiers.control && !modifiers.option && !modifiers.shift
                {
                    match ch {
                        'x' | 'X' => {
                            let out = self
                                .command_palette
                                .cut_filter_selection()
                                .map_or(ShellEvent::None, ShellEvent::ClipboardWrite);
                            self.render();
                            return out;
                        }
                        'c' | 'C' => {
                            let copied = self.command_palette.filter.copy_selection_or_all();
                            self.render();
                            return if copied.is_empty() {
                                ShellEvent::None
                            } else {
                                ShellEvent::ClipboardWrite(copied)
                            };
                        }
                        _ => {}
                    }
                }
            }
            let result = match self.command_palette.handle_input_in(event, bounds) {
                PaletteOutcome::Running | PaletteOutcome::Closed => ShellEvent::None,
                PaletteOutcome::Execute(cmd) => {
                    if let Some(key) = self.scoped_shortcut_event(cmd) {
                        return self.handle_input(&key);
                    }
                    self.resolve_command(cmd)
                }
            };
            self.render();
            return result;
        }

        if self.palette_shortcut_event(event) {
            self.open_command_palette();
            self.render();
            return ShellEvent::None;
        }

        // 3. Active modal dialog stack.
        if self.dialog_host.is_open() {
            if let InputEvent::Key {
                code: KeyCode::Enter,
                modifiers,
            } = *event
                && !modifiers.any_option()
                && !modifiers.command
                && (modifiers.any_control() || modifiers.shift)
                && self
                    .dialog_host
                    .top()
                    .is_some_and(|dialog| dialog.kind == DialogKind::FolderHistory)
                && let Some(dialog) = self.dialog_host.pop()
            {
                let mut values = collect_dialog_values(&dialog);
                let mode = match (modifiers.any_control(), modifiers.shift) {
                    (true, true) => "opposite",
                    (true, false) => "command_line",
                    _ => "no_record",
                };
                values.push((WidgetId("history_mode"), mode.to_owned()));
                self.render();
                return ShellEvent::DialogClosed {
                    kind: dialog.kind,
                    payload: dialog.payload,
                    outcome: DialogOutcome::Accepted(WidgetId("ok")),
                    values,
                };
            }
            let location_action = match event {
                InputEvent::Key {
                    code: KeyCode::Delete,
                    modifiers: Modifiers::NONE,
                } => Some(WidgetId("eject")),
                InputEvent::Key {
                    code: KeyCode::Insert,
                    modifiers: Modifiers::NONE,
                } => Some(WidgetId("bookmarks")),
                InputEvent::Key {
                    code: KeyCode::Char('n' | 'N'),
                    modifiers,
                } if modifiers.any_control() && !modifiers.option && !modifiers.command => {
                    Some(WidgetId("bookmarks"))
                }
                _ => None,
            };
            if let Some(action) = location_action
                && self
                    .dialog_host
                    .top()
                    .is_some_and(|d| d.kind == DialogKind::ChangeLocation)
                && let Some(dlg) = self.dialog_host.pop()
            {
                let values = collect_dialog_values(&dlg);
                self.render();
                return ShellEvent::DialogClosed {
                    kind: dlg.kind,
                    payload: dlg.payload,
                    outcome: DialogOutcome::Accepted(action),
                    values,
                };
            }
            if let InputEvent::Key {
                code: KeyCode::Char(ch),
                modifiers,
            } = *event
            {
                if modifiers.command && !modifiers.control && !modifiers.option && !modifiers.shift
                {
                    if let Some(input) = self
                        .dialog_host
                        .top_mut()
                        .and_then(Dialog::focused_text_input_mut)
                    {
                        match ch {
                            'x' | 'X' => {
                                let out = input
                                    .cut_selection_or_all()
                                    .map_or(ShellEvent::None, ShellEvent::ClipboardWrite);
                                self.render();
                                return out;
                            }
                            'c' | 'C' => {
                                let copied = input.copy_selection_or_all();
                                self.render();
                                return if copied.is_empty() {
                                    ShellEvent::None
                                } else {
                                    ShellEvent::ClipboardWrite(copied)
                                };
                            }
                            _ => {}
                        }
                    }
                }
            }
            if let Some(action) = self.handle_transfer_dialog_key(event) {
                return action;
            }
            if let Some(action) = self.handle_folder_dialog(event) {
                return action;
            }
            if let Some((dlg, outcome)) = self.dialog_host.handle_input(event, bounds) {
                let values = collect_dialog_values(&dlg);
                self.render();
                return ShellEvent::DialogClosed {
                    kind: dlg.kind,
                    payload: dlg.payload,
                    outcome,
                    values,
                };
            }
            if let Some(dlg) = self.dialog_host.top_mut() {
                if dlg.kind == DialogKind::FileAttributes {
                    crate::attributes::sync(dlg);
                }
                if dlg.kind == DialogKind::FindFile {
                    let is_hex = matches!(
                        dlg.widget(WidgetId("search_hex")).map(|w| &w.kind),
                        Some(WidgetKind::Checkbox(cb)) if cb.state == CheckState::Checked
                    );
                    if let Some(lbl) = dlg.widget_mut(WidgetId("lbl_content")) {
                        if let WidgetKind::Label(text) = &mut lbl.kind {
                            let target = if is_hex {
                                "Containing hex (e.g. DE AD BE EF):"
                            } else {
                                "Containing text (optional):"
                            };
                            if text != target {
                                target.clone_into(text);
                            }
                        }
                    }
                }
            }
            self.render();
            return ShellEvent::None;
        }

        if let Some((side, menu)) = &mut self.panel_popup {
            let side = *side;
            let x = if side == PanelSide::Right && !self.horizontal_split {
                bounds.width / 2 + 4
            } else {
                4
            };
            let popup_bounds = menu.bounds(bounds.width, bounds.height, x, 2);
            let mut direction = None;
            let outcome = match *event {
                InputEvent::Key {
                    code:
                        code @ (KeyCode::Char('+' | '-' | '*')
                        | KeyCode::KeypadPlus
                        | KeyCode::KeypadMinus
                        | KeyCode::KeypadMultiply),
                    modifiers,
                } if !modifiers.control
                    && !modifiers.option
                    && !modifiers.command
                    && menu.title.as_deref() == Some("Sort Modes")
                    && menu.selected < SortMode::MODES.len() =>
                {
                    direction = match code {
                        KeyCode::Char('+') | KeyCode::KeypadPlus => Some(false),
                        KeyCode::Char('-') | KeyCode::KeypadMinus => Some(true),
                        _ => None,
                    };
                    MenuOutcome::Selected(CommandId(SortMode::MODES[menu.selected].4))
                }
                InputEvent::Key {
                    code: KeyCode::Function(key @ 3..=11),
                    modifiers,
                } if modifiers.control
                    && !modifiers.shift
                    && !modifiers.option
                    && !modifiers.command
                    && menu.title.as_deref() == Some("Sort Modes") =>
                {
                    MenuOutcome::Selected(CommandId(SortMode::function_shortcut(key).4))
                }
                _ => menu.handle_panel_event(event, popup_bounds, bounds.height),
            };
            let out = match outcome {
                MenuOutcome::Running => ShellEvent::None,
                MenuOutcome::Closed => {
                    self.panel_popup = None;
                    ShellEvent::None
                }
                MenuOutcome::Selected(cmd) => {
                    self.panel_popup = None;
                    if let Some(descending) = direction {
                        if self.panel(side).is_process_list() {
                            self.panel_mut(side).sort_processes(cmd.0, Some(descending));
                        } else if let Some((mode, ..)) =
                            SortMode::MODES.iter().find(|row| row.4 == cmd.0)
                        {
                            self.panel_mut(side)
                                .set_sort(*mode, descending && *mode != SortMode::Unsorted);
                        }
                        ShellEvent::None
                    } else if self.apply_panel_sort(side, cmd) {
                        ShellEvent::None
                    } else {
                        self.last_menu_command = Some(cmd);
                        ShellEvent::ExecuteCommand(cmd)
                    }
                }
            };
            self.render();
            return out;
        }

        // 4. Active MenuBar (F9 / standalone Option tap).
        if self.menu_bar.active {
            let result = match self.menu_bar.handle_input_with_rows(event, bounds.height) {
                MenuOutcome::Running | MenuOutcome::Closed => ShellEvent::None,
                MenuOutcome::Selected(cmd) => {
                    if cmd.0 != "menu.repeat_last" {
                        self.last_menu_command = Some(cmd);
                    }
                    self.resolve_command(cmd)
                }
            };
            self.render();
            return result;
        }

        // 5. Isolated Ctrl+O TerminalView if active (strictly intercepts keys before panels).
        if self.terminal_visible {
            if let InputEvent::MouseDown {
                button: f9_contracts::MouseButton::Left,
                modifiers,
                ..
            } = *event
            {
                self.quick_edit_requested = !modifiers.command && !modifiers.any_control();
            }
            if let InputEvent::Key {
                code: KeyCode::Function(key),
                modifiers,
            } = *event
                && !modifiers.command
                && self.terminal_panel_keys()
            {
                let layer = KeybarLayer::from_modifiers(modifiers);
                if TerminalViewState::function_binding(layer, key).is_none()
                    && layer.global_label(key).is_none()
                    && PanelFunction::binding(layer, key).is_some()
                {
                    let out = self.handle_panel_function(layer, key);
                    self.render();
                    return out;
                }
            }
            let action = self.terminal.handle_input(event);
            let out = match action {
                TerminalViewAction::TogglePanels => {
                    self.terminal_visible = false;
                    ShellEvent::TerminalAction(TerminalViewAction::TogglePanels)
                }
                TerminalViewAction::OpenScreens => {
                    ShellEvent::ExecuteCommand(CommandId("core.screen_switcher"))
                }
                TerminalViewAction::OpenCommandHistory => {
                    ShellEvent::ExecuteCommand(CommandId("history.commands"))
                }
                TerminalViewAction::OpenFolderHistory => {
                    ShellEvent::ExecuteCommand(CommandId("history.folders"))
                }
                other => ShellEvent::TerminalAction(other),
            };
            self.render();
            return out;
        }

        // 5b. Global chrome toggles (Ctrl+B keybar, Ctrl+Shift+B titlebar) across DiffView, DocumentView, and Panels.
        if let InputEvent::Key {
            code: KeyCode::Char('b' | 'B'),
            modifiers,
        } = *event
        {
            if modifiers.control && !modifiers.option && !modifiers.command {
                if modifiers.shift {
                    self.toggle_title_bar();
                } else {
                    self.toggle_key_bar();
                }
                self.render();
                return ShellEvent::None;
            }
        }

        if matches!(event, InputEvent::Key { code: KeyCode::Function(12), modifiers }
            if *modifiers == Modifiers::NONE)
        {
            return ShellEvent::ExecuteCommand(CommandId("core.screen_switcher"));
        }

        // 6. Fullscreen DiffView (Ctrl+D / Ctrl+Shift+D) if active.
        if let Some(diff) = &mut self.active_diff {
            let vp = usize::from(self.buffer.rows().saturating_sub(2)).max(1);
            let action = diff.handle_input(event, vp);
            if action == DiffViewAction::Close {
                self.active_diff = None;
            }
            self.render();
            return ShellEvent::DiffAction(action);
        }

        // 7. Fullscreen unified DocumentView (Viewer / Editor / Hex) if active.
        if let Some(doc) = &mut self.active_document {
            let chrome = u16::from(doc.show_title_bar) + u16::from(doc.show_key_bar);
            let vp = usize::from(self.buffer.rows().saturating_sub(chrome)).max(1);
            let action = doc.handle_input(event, vp);
            if action == DocumentViewAction::Close && !doc.modified {
                self.active_document = None;
            }
            self.render();
            return ShellEvent::DocumentAction(action);
        }

        // 8. Base dual-panel navigation, CommandLine, and file operation shortcuts.
        let event_out = self.handle_panel_event(event);
        self.render();
        event_out
    }

    /// Rows of one name column, the number of name columns, and the entries that fit in view.
    fn active_panel_viewport(&self) -> (usize, u16, usize) {
        let panel = self.active_panel_state();
        let panel_size = self
            .panel_rects(self.buffer.cols(), self.buffer.rows())
            .into_iter()
            .find_map(|(side, rect)| (side == self.active_panel).then_some(rect).flatten())
            .unwrap_or_else(|| self.buffer.bounds());
        let column_rows = usize::from(panel.list_rows(panel_size.height)).max(1);
        let name_columns = panel.name_columns(panel_size.width.saturating_sub(2));
        let vp = if panel.view_mode == PanelViewMode::Tree {
            usize::from(panel_size.height.saturating_sub(2)).max(1)
        } else {
            column_rows * usize::from(name_columns)
        };
        (column_rows, name_columns, vp)
    }

    /// Edits or ends an open quick search. `None` means the panel must still act on `event`.
    fn handle_quick_search(&mut self, event: &InputEvent) -> Option<ShellEvent> {
        let (_, _, vp) = self.active_panel_viewport();
        let panel = self.active_panel_mut();
        match event {
            InputEvent::Text(text) => {
                for ch in text.chars().filter(|ch| !ch.is_control()) {
                    panel.push_quick_search_char(ch, vp);
                }
            }
            InputEvent::Key { code, modifiers }
                if !modifiers.any_control() && !modifiers.command =>
            {
                let typed = match *code {
                    KeyCode::Char(ch) if !ch.is_control() => Some(ch),
                    code => code.keypad_ascii_char(),
                };
                match (*code, typed) {
                    (_, Some(ch)) => {
                        panel.push_quick_search_char(ch, vp);
                    }
                    (KeyCode::Backspace, _) => panel.pop_quick_search_char(vp),
                    (KeyCode::Escape, _) => {
                        panel.clear_quick_search();
                        return Some(ShellEvent::None);
                    }
                    (KeyCode::Enter, _) if !modifiers.shift => {
                        let matched = panel.quick_search_matches();
                        panel.clear_quick_search();
                        return Some(if matched {
                            self.activate_focused()
                        } else {
                            ShellEvent::None
                        });
                    }
                    _ => {
                        panel.clear_quick_search();
                        return None;
                    }
                }
            }
            InputEvent::Key { .. }
            | InputEvent::MouseDown { .. }
            | InputEvent::MouseDoubleClick { .. } => {
                panel.clear_quick_search();
                return None;
            }
            _ => return None,
        }
        Some(self.tree_selection_changed())
    }

    #[allow(clippy::too_many_lines)]
    fn handle_panel_event(&mut self, event: &InputEvent) -> ShellEvent {
        if self.active_panel_state().quick_search.is_some()
            && let Some(out) = self.handle_quick_search(event)
        {
            return out;
        }
        if let InputEvent::Text(text) = event {
            self.command_line.insert_str(text);
            return ShellEvent::None;
        }
        match *event {
            InputEvent::Scroll { col, row, delta_y } => {
                let delta = -isize::from(delta_y.clamp(-20, 20));
                for (side, rect) in self.panel_rects(self.buffer.cols(), self.buffer.rows()) {
                    if let Some(rect) = rect.filter(|rect| rect.contains(col, row))
                        && self.panel(side).view_mode == PanelViewMode::Info
                    {
                        let page = usize::from(rect.height.saturating_sub(2));
                        self.panel_mut(side).scroll_info(delta, page);
                    }
                }
                return ShellEvent::None;
            }
            InputEvent::MouseDoubleClick { col, row } => return self.click_panel(col, row, true),
            InputEvent::MouseDown {
                col,
                row,
                button: f9_contracts::MouseButton::Left,
                modifiers,
            } => {
                let (panel_top, _) = self.panel_area(self.buffer.rows());
                let on_console = row >= panel_top
                    && row <= command_line_row(self.buffer.rows(), u16::from(self.show_key_bar))
                    && self
                        .panel_rects(self.buffer.cols(), self.buffer.rows())
                        .iter()
                        .all(|(_, rect)| !rect.is_some_and(|rect| rect.contains(col, row)));
                if on_console {
                    self.quick_edit_requested = !modifiers.command && !modifiers.any_control();
                    return ShellEvent::None;
                }
                return self.click_panel(col, row, false);
            }
            _ => {}
        }
        let InputEvent::Key { code, modifiers } = *event else {
            return ShellEvent::None;
        };
        if let KeyCode::Function(key) = code {
            return if modifiers.command {
                ShellEvent::None
            } else {
                self.handle_panel_function(KeybarLayer::from_modifiers(modifiers), key)
            };
        }
        let panel = self.active_panel_state();
        let (column_rows, name_columns, vp) = self.active_panel_viewport();

        if modifiers.control && modifiers.shift && !modifiers.option && !modifiers.command {
            if let KeyCode::Char(digit) = code
                && digit.is_ascii_digit()
            {
                return ShellEvent::FolderShortcut { digit, save: true };
            }
            let cmd = match code {
                KeyCode::Char('d' | 'D') => "panel.compare_folders",
                KeyCode::PageUp | KeyCode::KeypadDigit(9) => "panel.return_to_link",
                KeyCode::PageDown | KeyCode::KeypadDigit(3) => "panel.follow_link",
                _ => "",
            };
            if !cmd.is_empty() {
                return ShellEvent::ExecuteCommand(CommandId(cmd));
            }
        }

        // Command chords forwarded from macOS AppKit (Cmd+O Open With & unified macOS CommandLine editing).
        if modifiers.command && !modifiers.control && !modifiers.option {
            return match code {
                KeyCode::Char('o' | 'O') if !modifiers.shift => {
                    ShellEvent::ExecuteCommand(CommandId("action.open_with"))
                }
                KeyCode::Char('a' | 'A') if !modifiers.shift => {
                    self.command_line.select_all();
                    ShellEvent::None
                }
                KeyCode::Char('x' | 'X') if !modifiers.shift => self
                    .command_line
                    .cut_selection_or_all()
                    .map_or(ShellEvent::None, ShellEvent::ClipboardWrite),
                KeyCode::Char('c' | 'C') if !modifiers.shift => {
                    let copied = self.command_line.copy_selection_or_all();
                    if copied.is_empty() {
                        ShellEvent::None
                    } else {
                        ShellEvent::ClipboardWrite(copied)
                    }
                }
                KeyCode::Char('z' | 'Z') => {
                    if modifiers.shift {
                        let _ = self.command_line.redo();
                    } else {
                        let _ = self.command_line.undo();
                    }
                    ShellEvent::None
                }
                KeyCode::Left => {
                    self.command_line.move_line_start(modifiers.shift);
                    ShellEvent::None
                }
                KeyCode::Right => {
                    self.command_line.move_line_end(modifiers.shift);
                    ShellEvent::None
                }
                KeyCode::Backspace => {
                    let _ = self.command_line.delete_to_line_start();
                    ShellEvent::None
                }
                _ => ShellEvent::None,
            };
        }

        // Ctrl+Alt chords (Ctrl+Alt+Ins copy focused path, Ctrl+Alt+\ mount root)
        if modifiers.control && modifiers.option && !modifiers.command {
            match code {
                KeyCode::Insert => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.copy_focused_path"));
                }
                KeyCode::Char('\\') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.goto_mount_root"));
                }
                KeyCode::Char('b' | 'B') if !modifiers.shift => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.bookmarks"));
                }
                KeyCode::Char('a' | 'A') if !modifiers.shift => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.file_flags"));
                }
                _ => {}
            }
        }

        // Ctrl-chords for panel modes, layout, selection, terminal toggle, command line, & commands
        if modifiers.control && !modifiers.option && !modifiers.command {
            if modifiers.right_control
                && let KeyCode::Char(digit) = code
                && digit.is_ascii_digit()
            {
                return ShellEvent::FolderShortcut { digit, save: false };
            }
            if panel.view_mode == PanelViewMode::Tree
                && let KeyCode::Char(digit) = code
                && let Some(level) = digit.to_digit(10)
            {
                return ShellEvent::ExpandTreeDepth(if level == 0 { 10 } else { level as usize });
            }
            match code {
                KeyCode::Char('p' | 'P') => {
                    return self.toggle_panel_visibility(self.active_panel.opposite());
                }
                KeyCode::Char(',') => {
                    self.toggle_panel_layout();
                    return ShellEvent::None;
                }
                KeyCode::KeypadPlus => {
                    self.active_panel_mut().select_all();
                    return ShellEvent::None;
                }
                KeyCode::KeypadMinus => {
                    self.active_panel_mut().unselect_all();
                    return ShellEvent::None;
                }
                KeyCode::Char('m' | 'M') => {
                    self.active_panel_mut().restore_previous_selection();
                    return ShellEvent::None;
                }
                KeyCode::Char('i' | 'I') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.file_filter"));
                }
                KeyCode::Char('f' | 'F') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.insert_full_path"));
                }
                KeyCode::Char('[') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.insert_left_path"));
                }
                KeyCode::Char(']') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.insert_right_path"));
                }
                KeyCode::Char('c' | 'C') if !modifiers.shift => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.copy_names"));
                }
                KeyCode::PageUp | KeyCode::KeypadDigit(9) => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.goto_parent"));
                }
                KeyCode::PageDown | KeyCode::KeypadDigit(3) => {
                    if let Some(action) = self.tree_activation() {
                        return action;
                    }
                    return ShellEvent::ExecuteCommand(CommandId("panel.open_under_cursor"));
                }
                KeyCode::Char('`') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.goto_home"));
                }
                KeyCode::Char('\\') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.goto_root"));
                }
                KeyCode::Char('o' | 'O') => {
                    self.terminal_visible = true;
                    return ShellEvent::ExecuteCommand(CommandId("terminal.toggle"));
                }
                KeyCode::Char('e' | 'E') => {
                    self.command_line.history_prev();
                    return ShellEvent::None;
                }
                KeyCode::Char('x' | 'X') => {
                    self.command_line.history_next();
                    return ShellEvent::None;
                }
                KeyCode::Enter => {
                    if let Some(entry) = self.active_panel_state().focused_entry() {
                        if entry.name != ".." {
                            let name = entry.name.clone();
                            self.command_line.insert_filename(&name);
                        }
                    }
                    return ShellEvent::None;
                }
                KeyCode::Char('t' | 'T') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.toggle_tree"));
                }
                KeyCode::Char('l' | 'L') => {
                    self.toggle_passive_view(PanelViewMode::Info);
                    return ShellEvent::None;
                }
                KeyCode::Char('q' | 'Q') => {
                    self.toggle_passive_view(PanelViewMode::QuickView);
                    return ShellEvent::None;
                }
                KeyCode::Char('u' | 'U') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.swap_panels"));
                }
                KeyCode::Char('h' | 'H') => {
                    self.active_panel_mut().toggle_hidden();
                    return ShellEvent::None;
                }
                KeyCode::Char('a' | 'A') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.attributes"));
                }
                KeyCode::Char('d' | 'D') => {
                    return ShellEvent::ExecuteCommand(CommandId("doc.diff_view"));
                }
                KeyCode::Char('r' | 'R') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.refresh"));
                }
                KeyCode::Char('w' | 'W') => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.task_manager"));
                }
                KeyCode::Char(digit @ '0'..='9') if !modifiers.shift => {
                    let index =
                        (usize::from(digit as u8 - b'0') + 9) % PanelViewMode::PRESETS.len();
                    self.active_panel_mut().view_mode = PanelViewMode::PRESETS[index].0;
                    return ShellEvent::None;
                }
                KeyCode::Char('g' | 'G') if !modifiers.shift => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.apply_command"));
                }
                _ => {}
            }
        }

        // Alt+F1 / Alt+F2 / Alt+F6 / Alt+F7 / Alt+Del / Alt+Num+- / Alt+Shift+C / Option word editing
        if modifiers.option && !modifiers.control && !modifiers.command {
            match code {
                KeyCode::Left => {
                    self.command_line.move_word_left(modifiers.shift);
                    return ShellEvent::None;
                }
                KeyCode::Right => {
                    self.command_line.move_word_right(modifiers.shift);
                    return ShellEvent::None;
                }
                KeyCode::Backspace => {
                    let _ = self.command_line.delete_word_left();
                    return ShellEvent::None;
                }
                KeyCode::KeypadPlus => {
                    self.active_panel_mut().select_same_extension(true);
                    return ShellEvent::None;
                }
                KeyCode::KeypadMinus => {
                    self.active_panel_mut().select_same_extension(false);
                    return ShellEvent::None;
                }
                KeyCode::Char('c' | 'C') if modifiers.shift => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.copy_paths"));
                }
                KeyCode::Delete => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.secure_wipe"));
                }
                KeyCode::Char(ch) => {
                    self.active_panel_mut().push_quick_search_char(ch, vp);
                    return self.tree_selection_changed();
                }
                _ => {}
            }
        }

        // Shift+F1/F3/F6, Shift+Arrows/PgUp/PgDn/Home/End panel range selection, and CommandLine Shift+Left/Right
        if modifiers.shift && !modifiers.control && !modifiers.option && !modifiers.command {
            match code {
                KeyCode::Left if !self.command_line.is_empty() => {
                    self.command_line.move_left_selecting();
                    return ShellEvent::None;
                }
                KeyCode::Right if !self.command_line.is_empty() => {
                    self.command_line.move_right_selecting();
                    return ShellEvent::None;
                }
                KeyCode::Up => {
                    self.active_panel_mut().move_cursor_selecting(-1, vp);
                    return ShellEvent::None;
                }
                KeyCode::Down => {
                    self.active_panel_mut().move_cursor_selecting(1, vp);
                    return ShellEvent::None;
                }
                KeyCode::PageUp => {
                    self.active_panel_mut()
                        .move_cursor_selecting(-isize::try_from(vp).unwrap_or(10), vp);
                    return ShellEvent::None;
                }
                KeyCode::PageDown => {
                    self.active_panel_mut()
                        .move_cursor_selecting(isize::try_from(vp).unwrap_or(10), vp);
                    return ShellEvent::None;
                }
                KeyCode::Home => {
                    self.active_panel_mut()
                        .move_cursor_selecting(isize::MIN / 2, vp);
                    return ShellEvent::None;
                }
                KeyCode::End => {
                    self.active_panel_mut()
                        .move_cursor_selecting(isize::MAX / 2, vp);
                    return ShellEvent::None;
                }
                KeyCode::Delete => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.delete_permanently"));
                }
                KeyCode::Enter if self.command_line.is_empty() => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.open_folder_externally"));
                }
                _ => {}
            }
        }

        if modifiers == Modifiers::NONE || (modifiers.shift && matches!(code, KeyCode::Char(_))) {
            match code {
                KeyCode::Left | KeyCode::KeypadDigit(4)
                    if panel.view_mode == PanelViewMode::Tree && self.command_line.is_empty() =>
                {
                    return ShellEvent::ExecuteCommand(CommandId("panel.collapse_tree_branch"));
                }
                KeyCode::Right | KeyCode::KeypadDigit(6)
                    if panel.view_mode == PanelViewMode::Tree && self.command_line.is_empty() =>
                {
                    return ShellEvent::ExecuteCommand(CommandId("panel.expand_tree_branch"));
                }
                KeyCode::KeypadPlus | KeyCode::KeypadMinus
                    if panel.view_mode == PanelViewMode::Tree && self.command_line.is_empty() =>
                {
                    self.active_panel_mut()
                        .move_tree_sibling(code == KeyCode::KeypadPlus);
                    return self.tree_selection_changed();
                }
                KeyCode::Up
                | KeyCode::Down
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Home
                | KeyCode::End
                    if panel.view_mode == PanelViewMode::Info && self.command_line.is_empty() =>
                {
                    let side = self.active_panel;
                    let page = self
                        .panel_rects(self.buffer.cols(), self.buffer.rows())
                        .into_iter()
                        .find_map(|(at, rect)| rect.filter(|_| at == side))
                        .map_or(0, |rect| usize::from(rect.height.saturating_sub(2)));
                    let step = isize::try_from(page).unwrap_or(isize::MAX);
                    let delta = match code {
                        KeyCode::Up => -1,
                        KeyCode::Down => 1,
                        KeyCode::PageUp => -step,
                        KeyCode::PageDown => step,
                        KeyCode::Home => isize::MIN,
                        _ => isize::MAX,
                    };
                    self.panel_mut(side).scroll_info(delta, page);
                    return ShellEvent::None;
                }
                KeyCode::Tab => {
                    if self.command_line.is_empty() {
                        self.active_panel = self.active_panel.opposite();
                    } else {
                        let candidates: Vec<String> = self
                            .active_panel_state()
                            .visible_entries
                            .iter()
                            .filter(|e| e.name != "..")
                            .map(|e| e.name.to_string())
                            .collect();
                        let _ = self.command_line.complete(&candidates);
                    }
                    return ShellEvent::None;
                }
                KeyCode::Backspace => {
                    let _ = self.command_line.backspace();
                    return ShellEvent::None;
                }
                KeyCode::Delete => {
                    let _ = self.command_line.delete();
                    return ShellEvent::None;
                }
                KeyCode::Left if !self.command_line.is_empty() => {
                    self.command_line.move_left();
                    return ShellEvent::None;
                }
                KeyCode::Right if !self.command_line.is_empty() => {
                    self.command_line.move_right();
                    return ShellEvent::None;
                }
                KeyCode::Left | KeyCode::Right
                    if !matches!(
                        panel.view_mode,
                        PanelViewMode::Tree | PanelViewMode::Info | PanelViewMode::QuickView
                    ) =>
                {
                    let delta = isize::try_from(column_rows).unwrap_or(1);
                    let delta = if code == KeyCode::Left { -delta } else { delta };
                    let panel = self.active_panel_mut();
                    let top = panel.scroll_top;
                    panel.move_cursor(delta, vp);
                    if name_columns == 1 && panel.scroll_top != top {
                        let last_page = panel.visible_entries.len().saturating_sub(vp);
                        panel.scroll_top = top.saturating_add_signed(delta).min(last_page);
                    }
                    return ShellEvent::None;
                }
                KeyCode::Up => {
                    self.active_panel_mut().move_cursor(-1, vp);
                    return self.tree_selection_changed();
                }
                KeyCode::Down => {
                    self.active_panel_mut().move_cursor(1, vp);
                    return self.tree_selection_changed();
                }
                KeyCode::PageUp => {
                    self.active_panel_mut()
                        .move_cursor(-isize::try_from(vp).unwrap_or(10), vp);
                    return self.tree_selection_changed();
                }
                KeyCode::PageDown => {
                    self.active_panel_mut()
                        .move_cursor(isize::try_from(vp).unwrap_or(10), vp);
                    return self.tree_selection_changed();
                }
                KeyCode::Home => {
                    self.active_panel_mut().move_cursor(isize::MIN / 2, vp);
                    return self.tree_selection_changed();
                }
                KeyCode::End => {
                    self.active_panel_mut().move_cursor(isize::MAX / 2, vp);
                    return self.tree_selection_changed();
                }
                KeyCode::Insert => {
                    self.active_panel_mut().toggle_select_focused(vp);
                    return ShellEvent::None;
                }
                KeyCode::KeypadMultiply => {
                    self.active_panel_mut().invert_selection();
                    return ShellEvent::None;
                }
                KeyCode::Char('*') if self.command_line.is_empty() => {
                    self.active_panel_mut().invert_selection();
                    return ShellEvent::None;
                }
                KeyCode::KeypadDigit(_)
                | KeyCode::KeypadDivide
                | KeyCode::KeypadDecimal
                | KeyCode::KeypadEquals => {
                    if let Some(ch) = code.keypad_ascii_char() {
                        self.command_line.insert_char(ch);
                    }
                    return ShellEvent::None;
                }
                KeyCode::KeypadPlus if self.command_line.is_empty() => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.select_group"));
                }
                KeyCode::KeypadMinus if self.command_line.is_empty() => {
                    return ShellEvent::ExecuteCommand(CommandId("panel.unselect_group"));
                }
                KeyCode::KeypadPlus | KeyCode::KeypadMinus if !self.command_line.is_empty() => {
                    if let Some(ch) = code.keypad_ascii_char() {
                        self.command_line.insert_char(ch);
                    }
                    return ShellEvent::None;
                }
                KeyCode::Char(ch) if !ch.is_control() => {
                    self.command_line.insert_char(ch);
                    return ShellEvent::None;
                }
                KeyCode::Escape => {
                    self.command_line.clear();
                    return ShellEvent::None;
                }
                KeyCode::Enter => {
                    if let Some(cmd) = self.command_line.take_submission() {
                        return ShellEvent::CommandLineSubmitted(cmd);
                    }
                    return self.activate_focused();
                }
                KeyCode::StandaloneOptionTap => {
                    self.menu_bar.open();
                    return ShellEvent::None;
                }
                _ => {}
            }
        }

        ShellEvent::None
    }

    /// `F3` views a file of a conflict; `F10` opens the folder tree of a Copy dialog.
    fn handle_transfer_dialog_key(&mut self, event: &InputEvent) -> Option<ShellEvent> {
        let InputEvent::Key {
            code: KeyCode::Function(key),
            modifiers: Modifiers::NONE,
        } = *event
        else {
            return None;
        };
        let dialog = self.dialog_host.top()?;
        let focused = dialog
            .focused_index
            .and_then(|index| dialog.widgets.get(index))
            .map(|widget| widget.id);
        let button = match (dialog.kind, key) {
            (DialogKind::TransferConflict, 3) if focused == Some(WidgetId("view_new")) => {
                WidgetId("view_new")
            }
            (DialogKind::TransferConflict, 3) => WidgetId("view_old"),
            (DialogKind::Copy | DialogKind::CopyCurrentItem | DialogKind::Move, 10)
                if dialog.widget(WidgetId("tree")).is_some() =>
            {
                WidgetId("tree")
            }
            _ => return None,
        };
        let dialog = if dialog.stays_open(button) {
            dialog.clone()
        } else {
            self.dialog_host.pop()?
        };
        let values = collect_dialog_values(&dialog);
        self.render();
        Some(ShellEvent::DialogClosed {
            kind: dialog.kind,
            payload: dialog.payload,
            outcome: DialogOutcome::Accepted(button),
            values,
        })
    }

    fn handle_panel_function(&mut self, layer: KeybarLayer, key: u8) -> ShellEvent {
        let Some((_, action)) = PanelFunction::binding(layer, key) else {
            return ShellEvent::None;
        };
        match action {
            PanelFunction::Command(cmd) => {
                if self.apply_panel_sort(self.active_panel, cmd) {
                    ShellEvent::None
                } else {
                    self.resolve_command(cmd)
                }
            }
            PanelFunction::TogglePanel(side) => self.toggle_panel_visibility(side),
            PanelFunction::Sort(mode) => {
                self.active_panel_mut().choose_sort(mode);
                ShellEvent::None
            }
            PanelFunction::CopyDialog => self.resolve_command(CommandId("panel.copy")),
            PanelFunction::Palette => {
                self.open_command_palette();
                ShellEvent::None
            }
            PanelFunction::Menu => {
                self.menu_bar.open();
                ShellEvent::None
            }
        }
    }

    fn keybar_label(&self, layer: KeybarLayer, key: u8) -> Option<&'static str> {
        if self.terminal_visible {
            let panel_keys = self.terminal_panel_keys();
            return TerminalViewState::function_binding(layer, key)
                .map(|(label, _)| label)
                .or_else(|| layer.global_label(key).filter(|_| key != 1 || panel_keys))
                .or_else(|| {
                    PanelFunction::binding(layer, key)
                        .filter(|_| panel_keys)
                        .map(|(label, _)| label)
                });
        }
        layer.global_label(key).or_else(|| {
            if let Some(diff) = &self.active_diff {
                diff.function_binding(layer, key).map(|(label, _)| label)
            } else if let Some(doc) = &self.active_document {
                doc.function_binding(layer, key).map(|(label, _)| label)
            } else {
                PanelFunction::binding(layer, key).map(|(label, _)| label)
            }
        })
    }

    fn keybar_hit(&self, col: u16, row: u16) -> Option<u8> {
        let visible = if self.terminal_visible {
            self.terminal_chrome().1 > 0
        } else if let Some(diff) = &self.active_diff {
            diff.show_key_bar
        } else if let Some(doc) = &self.active_document {
            doc.show_key_bar
        } else {
            self.show_key_bar
        };
        if !visible
            || self.dialog_host.is_open()
            || self.command_palette.open
            || self.menu_bar.active
            || self.panel_popup.is_some()
            || !matches!(self.overlay, ActiveOverlay::None)
            || row != self.buffer.rows().saturating_sub(1)
        {
            return None;
        }
        keybar_key_at(self.buffer.cols(), col)
    }

    #[must_use]
    pub fn keybar_contains(&self, col: u16, row: u16) -> bool {
        self.keybar_hit(col, row).is_some()
    }

    fn handle_keybar_mouse(&mut self, event: &InputEvent) -> Option<ShellEvent> {
        match *event {
            InputEvent::MouseDown {
                col,
                row,
                button,
                mut modifiers,
            } => {
                self.keybar_press = None;
                let key = self.keybar_hit(col, row)?;
                if button == MouseButton::Right {
                    modifiers.option = true;
                }
                if button != MouseButton::Middle
                    && !modifiers.command
                    && self
                        .keybar_label(KeybarLayer::from_modifiers(modifiers), key)
                        .is_some()
                {
                    self.keybar_press = Some(KeybarPress {
                        key,
                        button,
                        modifiers,
                    });
                }
                Some(ShellEvent::None)
            }
            InputEvent::MouseUp { col, row, button } => {
                let press = self.keybar_press.take()?;
                let key = self.keybar_hit(col, row);
                if key == Some(press.key)
                    && button == press.button
                    && self
                        .keybar_label(KeybarLayer::from_modifiers(press.modifiers), press.key)
                        .is_some()
                {
                    Some(self.handle_input(&InputEvent::Key {
                        code: KeyCode::Function(press.key),
                        modifiers: press.modifiers,
                    }))
                } else {
                    Some(ShellEvent::None)
                }
            }
            _ => None,
        }
    }

    fn tree_activation(&self) -> Option<ShellEvent> {
        let panel = self.active_panel_state();
        if panel.view_mode != PanelViewMode::Tree {
            return None;
        }
        Some(
            panel
                .tree_rows
                .get(panel.tree_cursor)
                .map_or(ShellEvent::None, |row| ShellEvent::ActivateTreeFolder {
                    side: self.active_panel,
                    path: row.full_path.clone(),
                }),
        )
    }

    fn activate_focused(&self) -> ShellEvent {
        if let Some(action) = self.tree_activation() {
            return action;
        }
        self.active_panel_state()
            .focused_entry()
            .map_or(ShellEvent::None, |entry| ShellEvent::ActivateEntry {
                side: self.active_panel,
                name: entry.name.to_string(),
                is_dir: entry.is_dir,
            })
    }

    fn tree_selection_changed(&self) -> ShellEvent {
        if self.tree_auto_change_folder {
            self.tree_activation().unwrap_or(ShellEvent::None)
        } else {
            ShellEvent::None
        }
    }

    fn click_panel(&mut self, col: u16, row: u16, activate: bool) -> ShellEvent {
        let Some((side, rect)) = self
            .panel_rects(self.buffer.cols(), self.buffer.rows())
            .into_iter()
            .find_map(|(side, rect)| {
                rect.filter(|rect| rect.contains(col, row))
                    .map(|rect| (side, rect))
            })
        else {
            return ShellEvent::None;
        };
        let panel = self.panel_mut(side);
        if !panel.focus_row_at(rect, col, row) {
            return ShellEvent::None;
        }
        self.active_panel = side;
        if !activate {
            return self.tree_selection_changed();
        }
        if let Some(action) = self.tree_activation() {
            return action;
        }
        let Some(entry) = self.panel(side).focused_entry() else {
            return ShellEvent::None;
        };
        ShellEvent::ActivateEntry {
            side,
            name: entry.name.to_string(),
            is_dir: entry.is_dir,
        }
    }

    /// Returns the top row and height of the panel area.
    fn panel_area(&self, rows: u16) -> (u16, u16) {
        let y = u16::from(self.always_show_menu_bar || self.menu_bar.active);
        let h = rows.saturating_sub(y + 1 + u16::from(self.show_key_bar));
        let console = u16::from(self.panel_console_lines.saturating_sub(1))
            .min(h.saturating_sub(MIN_PANEL_HEIGHT));
        (y, h - console)
    }

    fn panel_rects(&self, cols: u16, rows: u16) -> [(PanelSide, Option<Rect>); 2] {
        let (y, h) = self.panel_area(rows);
        let full = Rect::new(0, y, cols, h);
        let half = |side: PanelSide| match (self.horizontal_split, side) {
            (true, PanelSide::Left) => Rect::new(0, y, cols, h / 2),
            (true, PanelSide::Right) => Rect::new(0, y + h / 2, cols, h - h / 2),
            (false, PanelSide::Left) => Rect::new(0, y, cols / 2, h),
            (false, PanelSide::Right) => Rect::new(cols / 2, y, cols - cols / 2, h),
        };
        let (left, right) = match (self.panel_visible[0], self.panel_visible[1]) {
            _ if h < MIN_PANEL_HEIGHT => (None, None),
            (true, true) if self.active_panel_state().view_mode.full_width() => {
                match self.active_panel {
                    PanelSide::Left => (Some(full), None),
                    PanelSide::Right => (None, Some(full)),
                }
            }
            (true, true) => (Some(half(PanelSide::Left)), Some(half(PanelSide::Right))),
            (left, right) => {
                // A lone panel keeps its half; the console shows where the hidden one was.
                let lone = |side: PanelSide| {
                    if self.panel(side).view_mode.full_width() {
                        full
                    } else {
                        half(side)
                    }
                };
                (
                    left.then(|| lone(PanelSide::Left)),
                    right.then(|| lone(PanelSide::Right)),
                )
            }
        };
        [(PanelSide::Left, left), (PanelSide::Right, right)]
    }

    /// Advances the animations by one tick of 50 ms and renders.
    pub fn step_tick(&mut self) {
        self.advance_ticks(1);
    }

    /// Advances the animations by `ticks` of 50 ms and renders.
    pub fn advance_ticks(&mut self, ticks: u64) {
        self.tick = self.tick.wrapping_add(ticks);
        if std::mem::take(&mut self.restart_blink) {
            // All but one of these passed before the input that restarted the phase.
            self.input_cursor_reset_tick = self.tick.wrapping_sub(ticks.min(1));
        }
        if let ActiveOverlay::Status(s) = &mut self.overlay {
            s.tick = self.tick;
        }
        self.render();
    }

    /// Renders the complete UI hierarchy into the back buffer and swaps dirty rects to front.
    #[allow(clippy::too_many_lines)]
    pub fn render(&mut self) -> &[Rect] {
        let hidden = self.peek.map(|terminal| {
            let visible = std::mem::replace(&mut self.terminal_visible, terminal);
            (self.active_document.take(), visible)
        });
        let bounds = self.buffer.bounds();
        let cols = bounds.width;
        let rows = bounds.height;
        let panel_rects = self.panel_rects(cols, rows);
        let (panel_top, _) = self.panel_area(rows);
        let prompt_dir = self
            .command_dir
            .clone()
            .unwrap_or_else(|| self.active_panel_state().title.clone());
        self.command_line.set_prompt_dir(prompt_dir);
        let label_names: [&'static str; FUNCTION_KEYS] = std::array::from_fn(|index| {
            let key = u8::try_from(index + 1).expect("function key fits u8");
            self.keybar_label(self.keybar_layer, key).unwrap_or("")
        });
        let labels = label_names.map(|label| self.strings.keybar_label(label));
        let palette = self.palette.clone();
        let painter = ChromePainter::new(&palette);
        let (terminal_top, terminal_bottom) = self.terminal_chrome();
        let grid = self.buffer.back_mut();
        let mut workspace_cursor = None;
        let mut workspace_cursor_shape = None;

        // 1. Base workspace: isolated Ctrl+O TerminalView, DiffView, DocumentView, or dual panels.
        if self.terminal_visible {
            self.terminal.render(grid, terminal_top);
            if self.terminal.cursor_visible && self.terminal.pending_paste.is_none() {
                workspace_cursor = Some((
                    self.terminal.cursor_col,
                    terminal_top + self.terminal.cursor_row,
                ));
                workspace_cursor_shape = self.terminal.cursor_shape;
            }
            if terminal_bottom > 0 {
                painter.draw_keybar(grid, rows.saturating_sub(1), labels);
            }
        } else if let Some(diff) = &self.active_diff {
            diff.render_with_keybar(grid, bounds, &painter, labels);
        } else if let Some(doc) = &mut self.active_document {
            workspace_cursor = doc.render_with_keybar(grid, bounds, &painter, labels);
        } else {
            fill_rect(
                grid,
                bounds,
                ' ',
                palette.panel_text.fg,
                palette.panel_text.bg,
                0,
            );

            let keybar_h = u16::from(self.show_key_bar);
            let cmd_row = command_line_row(rows, keybar_h);
            self.terminal
                .render_tail(grid, panel_top, cmd_row.saturating_sub(panel_top));
            for (side, rect) in panel_rects {
                if let Some(rect) = rect {
                    let panel = &mut self.panels[side.index()];
                    panel.render(grid, rect, &painter, self.active_panel == side);
                }
            }

            workspace_cursor = self.command_line.render(grid, cmd_row, &palette);

            // The bottom function keybar follows the held modifiers.
            if self.show_key_bar {
                painter.draw_keybar(grid, rows.saturating_sub(1), labels);
            }

            let active = self.active_panel;
            if let Some((_, Some(rect))) = panel_rects.iter().find(|(side, _)| *side == active) {
                let panel = &self.panels[active.index()];
                workspace_cursor = panel
                    .render_quick_search(grid, *rect, painter)
                    .or(workspace_cursor);
            }
        }

        // 2. Menu bar (if active or always visible).
        if !self.terminal_visible || self.menu_bar.active || terminal_top > 0 {
            self.menu_bar
                .render(grid, self.always_show_menu_bar, &painter);
        }

        // 3. Modal dialogs.
        let dialog_cursor = self.dialog_host.render(grid, bounds, &painter);

        // 4. Command Palette (F1).
        let palette_cursor = self.command_palette.render(grid, bounds, &painter);

        if let Some((side, menu)) = &self.panel_popup {
            let x = if *side == PanelSide::Right && !self.horizontal_split {
                cols / 2 + 4
            } else {
                4
            };
            menu.render(grid, x, 2, &painter);
        }

        // 5. Top-most cancellable overlays.
        match &self.overlay {
            ActiveOverlay::None => {}
            ActiveOverlay::Status(status) => status.render(grid, bounds, &painter),
            ActiveOverlay::Transfer(transfer) => transfer.render(grid, bounds, &painter),
            ActiveOverlay::FindResults(results) => results.render(grid, bounds, &painter),
        }

        let mut cursor_shape = self.input_cursor_shape;
        let cursor = if self.command_palette.open {
            palette_cursor
        } else if self.dialog_host.is_open() {
            dialog_cursor
        } else if !self.menu_bar.active && self.panel_popup.is_none() {
            cursor_shape = workspace_cursor_shape.unwrap_or(cursor_shape);
            workspace_cursor
        } else {
            None
        };
        let blink_phase =
            self.tick.wrapping_sub(self.input_cursor_reset_tick) / INPUT_CURSOR_HALF_PERIOD_TICKS;
        self.cursor_blinks = self.blink_input_cursor
            && self.window_focused
            && matches!(self.overlay, ActiveOverlay::None)
            && cursor.is_some_and(|(col, row)| bounds.contains(col, row));
        if self.window_focused
            && matches!(self.overlay, ActiveOverlay::None)
            && (!self.blink_input_cursor || blink_phase % 2 == 0)
            && let Some((col, row)) = cursor
            && bounds.contains(col, row)
        {
            let index = usize::from(row) * usize::from(cols) + usize::from(col);
            let mut cell = grid.cells()[index];
            cell.flags |= cell_flags::INPUT_CURSOR;
            if cursor_shape == f9_contracts::InputCursorShape::Block {
                cell.flags |= cell_flags::INPUT_CURSOR_BLOCK;
                std::mem::swap(&mut cell.fg, &mut cell.bg);
                if col + 1 < cols {
                    let mut next = grid.cells()[index + 1];
                    if next.flags & cell_flags::WIDE_CONTINUATION != 0 {
                        std::mem::swap(&mut next.fg, &mut next.bg);
                        grid.set(col + 1, row, next);
                    }
                }
            }
            grid.set(col, row, cell);
        }

        if let Some((document, visible)) = hidden {
            self.active_document = document;
            self.terminal_visible = visible;
        }
        self.buffer.swap()
    }
}

/// Word-wraps `message` to `width` columns, splitting words longer than a line and ending the
/// last kept line with an ellipsis when more than `max_lines` are needed.
fn wrap_message(message: &str, width: usize, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for paragraph in message.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let mut word: Vec<char> = word.chars().collect();
            while !word.is_empty() {
                let used = line.chars().count();
                let gap = usize::from(used > 0);
                if used + gap + word.len() <= width {
                    if gap > 0 {
                        line.push(' ');
                    }
                    line.extend(word.drain(..));
                } else if used > 0 {
                    lines.push(std::mem::take(&mut line));
                } else {
                    line.extend(word.drain(..width));
                    lines.push(std::mem::take(&mut line));
                }
            }
        }
        lines.push(line);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            while last.chars().count() + 1 > width {
                last.pop();
            }
            last.push('…');
        }
    }
    lines
}

fn collect_dialog_values(dlg: &Dialog) -> Vec<(WidgetId, String)> {
    let mut values: Vec<_> = dlg
        .widgets
        .iter()
        .filter_map(|w| match &w.kind {
            WidgetKind::TextInput(t) => Some((w.id, t.value.clone())),
            WidgetKind::Checkbox(c) => Some((w.id, format!("{:?}", c.state))),
            WidgetKind::RadioGroup(r) => Some((w.id, r.selected.to_string())),
            WidgetKind::ComboBox(c) => Some((w.id, c.selected_text().to_owned())),
            WidgetKind::ListBox(lb) => lb.items.get(lb.selected).cloned().map(|s| (w.id, s)),
            _ => None,
        })
        .collect();
    let index_id = match dlg.kind {
        DialogKind::FindFolder => Some(WidgetId("folder_index")),
        DialogKind::UserMenu => Some(WidgetId("item_index")),
        DialogKind::FolderHistory => Some(WidgetId("history_index")),
        DialogKind::FolderBookmarks => Some(WidgetId("bookmark_index")),
        DialogKind::ChangeLocation => Some(WidgetId("location_index")),
        _ => None,
    };
    if let Some(id) = index_id
        && let Some(WidgetKind::ListBox(list)) = dlg.widget(WidgetId("items")).map(|w| &w.kind)
    {
        values.push((id, list.selected.to_string()));
    }
    values
}

fn default_sample_entries() -> Vec<PanelEntry> {
    vec![
        PanelEntry {
            name: "..".into(),
            is_dir: true,
            ..PanelEntry::default()
        },
        PanelEntry {
            name: "crates".into(),
            is_dir: true,
            mode: 0o755,
            ..PanelEntry::default()
        },
        PanelEntry {
            name: "docs".into(),
            is_dir: true,
            mode: 0o755,
            ..PanelEntry::default()
        },
        PanelEntry {
            name: "macos".into(),
            is_dir: true,
            mode: 0o755,
            ..PanelEntry::default()
        },
        PanelEntry {
            name: "themes".into(),
            is_dir: true,
            mode: 0o755,
            ..PanelEntry::default()
        },
        PanelEntry {
            name: "Cargo.toml".into(),
            size: 2_310,
            mode: 0o644,
            ..PanelEntry::default()
        },
        PanelEntry {
            name: "build.sh".into(),
            size: 6_840,
            mode: 0o755,
            ..PanelEntry::default()
        },
        PanelEntry {
            name: "deny.toml".into(),
            size: 1_120,
            mode: 0o644,
            ..PanelEntry::default()
        },
    ]
}
