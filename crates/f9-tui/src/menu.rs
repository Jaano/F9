//! Horizontal F9 `MenuBar` (`F9` / standalone `Option` tap) and nested `PopupMenu`s.

use f9_contracts::{CellGrid, CommandId, InputEvent, KeyCode};

use crate::buffer::{Rect, fill_rect, put_str_clipped};
use crate::chrome::{ChromePainter, draw_hotkey_text, extract_hotkey};
use crate::i18n::UiStrings;
use crate::navigation::ListNavigation;

/// Single entry inside a pull-down or popup menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuItem {
    Action {
        label: String,
        shortcut: Option<String>,
        command: CommandId,
        disabled: bool,
    },
    Submenu {
        label: String,
        items: Vec<MenuItem>,
        disabled: bool,
    },
    Separator,
}

impl MenuItem {
    #[must_use]
    pub fn action(label: impl Into<String>, shortcut: Option<&str>, command: CommandId) -> Self {
        Self::Action {
            label: label.into(),
            shortcut: shortcut.map(str::to_owned),
            command,
            disabled: false,
        }
    }

    #[must_use]
    pub fn submenu(label: impl Into<String>, items: Vec<Self>) -> Self {
        Self::Submenu {
            label: label.into(),
            items,
            disabled: false,
        }
    }

    #[must_use]
    pub const fn is_selectable(&self) -> bool {
        match self {
            Self::Action { disabled, .. } | Self::Submenu { disabled, .. } => !*disabled,
            Self::Separator => false,
        }
    }

    #[must_use]
    pub fn hotkey(&self) -> Option<char> {
        match self {
            Self::Action { label, .. } | Self::Submenu { label, .. } => extract_hotkey(label),
            Self::Separator => None,
        }
    }
}

/// Outcome returned when a [`PopupMenu`] or [`MenuBar`] handles an input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuOutcome {
    Running,
    Selected(CommandId),
    Closed,
}

/// Nested popup menu supporting keyboard navigation, hotkeys, and submenus.
#[derive(Debug, Clone)]
pub struct PopupMenu {
    pub title: Option<String>,
    pub items: Vec<MenuItem>,
    pub selected: usize,
    pub open_submenu: Option<Box<PopupMenu>>,
}

impl PopupMenu {
    #[must_use]
    pub fn new(title: Option<String>, items: Vec<MenuItem>) -> Self {
        let first_sel = items.iter().position(MenuItem::is_selectable).unwrap_or(0);
        Self {
            title,
            items,
            selected: first_sel,
            open_submenu: None,
        }
    }

    pub fn move_selection(&mut self, forward: bool) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len();
        for step in 1..=len {
            let candidate = if forward {
                (self.selected + step) % len
            } else {
                (self.selected + len - step) % len
            };
            if self.items[candidate].is_selectable() {
                self.selected = candidate;
                return;
            }
        }
    }

    pub fn handle_input(&mut self, event: &InputEvent) -> MenuOutcome {
        self.handle_input_at(event, u16::MAX, 0)
    }

    fn handle_input_at(&mut self, event: &InputEvent, rows: u16, anchor_y: u16) -> MenuOutcome {
        let visible_rows = self.height(rows, anchor_y).saturating_sub(2);
        let submenu_y = self.submenu_y(anchor_y, visible_rows);
        if let Some(sub) = &mut self.open_submenu {
            match sub.handle_input_at(event, rows, submenu_y) {
                MenuOutcome::Running => return MenuOutcome::Running,
                MenuOutcome::Selected(cmd) => {
                    self.open_submenu = None;
                    return MenuOutcome::Selected(cmd);
                }
                MenuOutcome::Closed => {
                    self.open_submenu = None;
                    return MenuOutcome::Running;
                }
            }
        }

        if let Some(navigation) = ListNavigation::from_event(event) {
            self.navigate(navigation, usize::from(visible_rows));
            return MenuOutcome::Running;
        }

        let InputEvent::Key { code, modifiers } = *event else {
            return MenuOutcome::Running;
        };
        if modifiers.command || modifiers.control {
            return MenuOutcome::Running;
        }

        match code {
            KeyCode::Escape | KeyCode::Left => MenuOutcome::Closed,
            KeyCode::Down => {
                self.move_selection(true);
                MenuOutcome::Running
            }
            KeyCode::Up => {
                self.move_selection(false);
                MenuOutcome::Running
            }
            KeyCode::Right => {
                if let Some(MenuItem::Submenu {
                    label,
                    items,
                    disabled: false,
                }) = self.items.get(self.selected)
                {
                    let clean_title = label.replace('&', "");
                    self.open_submenu =
                        Some(Box::new(PopupMenu::new(Some(clean_title), items.clone())));
                }
                MenuOutcome::Running
            }
            KeyCode::Enter => self.activate_selected(),
            KeyCode::Char(ch) => {
                let target = ch.to_ascii_lowercase();
                if let Some(idx) = self
                    .items
                    .iter()
                    .position(|item| item.is_selectable() && item.hotkey() == Some(target))
                {
                    self.selected = idx;
                    self.activate_selected()
                } else {
                    MenuOutcome::Running
                }
            }
            _ => MenuOutcome::Running,
        }
    }

    fn navigate(&mut self, navigation: ListNavigation, visible_rows: usize) {
        if self.items.is_empty() {
            return;
        }
        let target = navigation.target(self.selected, self.items.len(), visible_rows);
        let selected = if navigation.is_backward() {
            self.items[..=target]
                .iter()
                .rposition(MenuItem::is_selectable)
                .or_else(|| self.items.iter().position(MenuItem::is_selectable))
        } else {
            self.items[target..]
                .iter()
                .position(MenuItem::is_selectable)
                .map(|offset| target + offset)
                .or_else(|| self.items.iter().rposition(MenuItem::is_selectable))
        };
        if let Some(index) = selected {
            self.selected = index;
        }
    }

    fn activate_selected(&mut self) -> MenuOutcome {
        match self.items.get(self.selected) {
            Some(MenuItem::Action {
                command,
                disabled: false,
                ..
            }) => MenuOutcome::Selected(*command),
            Some(MenuItem::Submenu {
                label,
                items,
                disabled: false,
            }) => {
                let clean_title = label.replace('&', "");
                self.open_submenu =
                    Some(Box::new(PopupMenu::new(Some(clean_title), items.clone())));
                MenuOutcome::Running
            }
            _ => MenuOutcome::Running,
        }
    }

    pub(crate) fn bounds(&self, cols: u16, rows: u16, anchor_x: u16, anchor_y: u16) -> Rect {
        let max_item_w = self
            .items
            .iter()
            .map(|item| match item {
                MenuItem::Action {
                    label, shortcut, ..
                } => {
                    let base = label.replace('&', "").chars().count();
                    let sc = shortcut.as_ref().map_or(0, |s| s.chars().count() + 2);
                    base + sc + 2
                }
                MenuItem::Submenu { label, .. } => label.replace('&', "").chars().count() + 4,
                MenuItem::Separator => 4,
            })
            .max()
            .unwrap_or(12);

        let w = u16::try_from(max_item_w + 4)
            .unwrap_or(28)
            .max(16)
            .min(cols.saturating_sub(2));
        let h = self.height(rows, anchor_y);
        let x = anchor_x.min(cols.saturating_sub(w));
        let y = anchor_y.min(rows.saturating_sub(h));
        Rect::new(x, y, w, h)
    }

    fn height(&self, rows: u16, anchor_y: u16) -> u16 {
        u16::try_from(self.items.len() + 2)
            .unwrap_or(u16::MAX)
            .min(rows.saturating_sub(anchor_y))
    }

    fn first_visible(&self, height: u16) -> usize {
        self.selected
            .saturating_sub(usize::from(height).saturating_sub(1))
    }

    fn submenu_y(&self, anchor_y: u16, visible_rows: u16) -> u16 {
        let offset = self
            .selected
            .saturating_sub(self.first_visible(visible_rows));
        anchor_y.saturating_add(1 + u16::try_from(offset).unwrap_or(0))
    }

    pub(crate) fn handle_panel_event(
        &mut self,
        event: &InputEvent,
        bounds: Rect,
        rows: u16,
    ) -> MenuOutcome {
        match *event {
            InputEvent::MouseDown {
                col,
                row,
                button: f9_contracts::MouseButton::Left,
                ..
            } => {
                let inner = bounds.inset(1, 1);
                if col < inner.x || col >= inner.right() || row < inner.y || row >= inner.bottom() {
                    return MenuOutcome::Closed;
                }
                let selected = self.first_visible(inner.height) + usize::from(row - inner.y);
                if self
                    .items
                    .get(selected)
                    .is_some_and(MenuItem::is_selectable)
                {
                    self.selected = selected;
                    return self.activate_selected();
                }
                MenuOutcome::Running
            }
            InputEvent::Scroll { delta_y, .. } => {
                for _ in 0..delta_y.unsigned_abs().min(20) {
                    self.move_selection(delta_y < 0);
                }
                MenuOutcome::Running
            }
            _ => self.handle_input_at(event, rows, bounds.y),
        }
    }

    /// Computes width/height and draws the popup menu anchored at `(x, y)` (plus any open submenu).
    #[allow(clippy::too_many_lines)]
    pub fn render(
        &self,
        grid: &mut CellGrid,
        anchor_x: u16,
        anchor_y: u16,
        painter: &ChromePainter<'_>,
    ) {
        if self.items.is_empty() {
            return;
        }
        let rect = self.bounds(grid.cols(), grid.rows(), anchor_x, anchor_y);
        if rect.width < 3 || rect.height < 3 {
            return;
        }

        let palette = painter.palette();
        painter.draw_drop_shadow(grid, rect);
        fill_rect(
            grid,
            rect,
            ' ',
            palette.menu_text.fg,
            palette.menu_text.bg,
            0,
        );
        painter.draw_outer_box(
            grid,
            rect,
            palette.menu_box,
            palette.menu_title,
            self.title.as_deref(),
            false,
        );

        let inner = rect.inset(1, 1);
        let first = self.first_visible(inner.height);
        for (offset, item) in self.items.iter().skip(first).enumerate() {
            let i = first + offset;
            let row = inner.y + u16::try_from(offset).unwrap_or(0);
            if row >= inner.bottom() {
                break;
            }
            let is_sel = i == self.selected;
            let row_rect = Rect::new(inner.x, row, inner.width, 1);
            match item {
                MenuItem::Separator => {
                    painter.draw_outer_separator(grid, rect, row, palette.menu_box);
                }
                MenuItem::Action {
                    label,
                    shortcut,
                    disabled,
                    ..
                } => {
                    let (colors, hi_colors) = if *disabled {
                        (palette.menu_text_disabled, palette.menu_text_disabled)
                    } else if is_sel {
                        (palette.menu_text_selected, palette.menu_highlight_selected)
                    } else {
                        (palette.menu_text, palette.menu_highlight)
                    };
                    fill_rect(grid, row_rect, ' ', colors.fg, colors.bg, 0);
                    draw_hotkey_text(grid, row_rect, inner.x + 1, row, label, colors, hi_colors);
                    if let Some(sc) = shortcut {
                        let sc_w = u16::try_from(sc.chars().count()).unwrap_or(0);
                        if inner.width > sc_w + 2 {
                            let sc_x = inner.right().saturating_sub(sc_w + 1);
                            put_str_clipped(grid, row_rect, sc_x, row, sc, colors.fg, colors.bg, 0);
                        }
                    }
                }
                MenuItem::Submenu {
                    label, disabled, ..
                } => {
                    let (colors, hi_colors) = if *disabled {
                        (palette.menu_text_disabled, palette.menu_text_disabled)
                    } else if is_sel {
                        (palette.menu_text_selected, palette.menu_highlight_selected)
                    } else {
                        (palette.menu_text, palette.menu_highlight)
                    };
                    fill_rect(grid, row_rect, ' ', colors.fg, colors.bg, 0);
                    draw_hotkey_text(grid, row_rect, inner.x + 1, row, label, colors, hi_colors);
                    if inner.width >= 3 {
                        put_str_clipped(
                            grid,
                            row_rect,
                            inner.right() - 2,
                            row,
                            "▸",
                            colors.fg,
                            colors.bg,
                            0,
                        );
                    }
                }
            }
        }

        if let Some(sub) = &self.open_submenu {
            let sub_y = self.submenu_y(rect.y, inner.height);
            sub.render(grid, rect.right().saturating_sub(1), sub_y, painter);
        }
    }
}

/// Top-level horizontal menu section (`Left`, `Files`, `Commands`, `Options`, `Right`).
#[derive(Debug, Clone)]
pub struct TopMenuSection {
    pub label: String,
    pub menu: PopupMenu,
}

/// F9 top menu bar activated by `F9` or standalone `Option` tap.
#[derive(Debug, Clone)]
pub struct MenuBar {
    pub sections: Vec<TopMenuSection>,
    pub active: bool,
    pub active_section: usize,
}

fn panel_menu(strings: &UiStrings, right: bool) -> PopupMenu {
    let mut items: Vec<_> = crate::panels::PanelViewMode::PRESETS
        .iter()
        .map(|(mode, label, key, ids)| {
            let label = match mode {
                crate::panels::PanelViewMode::Brief => &strings.menu_item_brief,
                crate::panels::PanelViewMode::Full => &strings.menu_item_full,
                _ => *label,
            };
            MenuItem::action(label, Some(key), CommandId(ids[usize::from(right)]))
        })
        .collect();
    let pick = |ids: [&'static str; 2]| CommandId(ids[usize::from(right)]);
    let action = |label: &str, key: &str, ids| MenuItem::action(label, Some(key), pick(ids));
    items.extend([
        MenuItem::Separator,
        action(
            "&Info panel",
            "Ctrl+L",
            ["panel.left_info", "panel.right_info"],
        ),
        action(
            "&Tree panel",
            "Ctrl+T",
            ["panel.left_tree", "panel.right_tree"],
        ),
        action(
            "&Quick view",
            "Ctrl+Q",
            ["panel.left_quick_view", "panel.right_quick_view"],
        ),
        MenuItem::Separator,
        action(
            "So&rt modes",
            "Ctrl+F12",
            ["panel.left_sort", "panel.right_sort"],
        ),
        action(
            "Toggle &panel on/off",
            if right { "Ctrl+F2" } else { "Ctrl+F1" },
            ["panel.left_toggle", "panel.right_toggle"],
        ),
        action(
            "R&e-read",
            "Ctrl+R",
            ["panel.left_refresh", "panel.right_refresh"],
        ),
        action(
            &strings.menu_item_change_location,
            if right { "Alt+F2" } else { "Alt+F1" },
            ["panel.left_location", "panel.right_location"],
        ),
    ]);
    PopupMenu::new(None, items)
}

fn files_menu(strings: &UiStrings) -> PopupMenu {
    let action = |label: &str, key: &str, id| MenuItem::action(label, Some(key), CommandId(id));
    let open_with = vec![
        action(
            &strings.menu_item_open_with_dots,
            "Cmd+O",
            "action.open_with",
        ),
        MenuItem::action(
            strings.menu_item_hex_editor.clone(),
            None,
            CommandId("doc.hex_view"),
        ),
        MenuItem::action(
            strings.menu_item_reveal_finder.clone(),
            None,
            CommandId("action.reveal_in_finder"),
        ),
    ];
    PopupMenu::new(
        None,
        vec![
            action(&strings.menu_item_view, "F3", "panel.view"),
            action(&strings.menu_item_edit, "F4", "panel.edit"),
            action("&New file", "Shift+F4", "panel.new_file"),
            MenuItem::submenu(strings.menu_item_open_with.clone(), open_with),
            action(&strings.menu_item_copy, "F5", "panel.copy"),
            action(&strings.menu_item_rename_move, "F6", "panel.move"),
            action("&Link", "Alt+F6", "panel.create_link"),
            action("&Make folder", "F7", "panel.mkdir"),
            action(&strings.menu_item_delete, "F8", "panel.delete"),
            action("&Wipe", "Alt+Del", "panel.secure_wipe"),
            MenuItem::Separator,
            action("&Add to archive", "Shift+F1", "panel.create_archive"),
            action("E&xtract archive", "Shift+F2", "panel.extract_archive"),
            action("Arc&hive commands", "Shift+F3", "panel.archive_commands"),
            MenuItem::Separator,
            action("A&ttributes", "Ctrl+A", "panel.attributes"),
            action("File &flags", "Ctrl+Alt+A", "panel.file_flags"),
            action("Appl&y command", "Ctrl+G", "panel.apply_command"),
            MenuItem::Separator,
            action("&Select group", "Num +", "panel.select_group"),
            action("&Unselect group", "Num -", "panel.unselect_group"),
            action("&Invert selection", "Num *", "panel.invert_selection"),
            action(
                "Restore &previous selection",
                "Ctrl+M",
                "panel.restore_selection",
            ),
        ],
    )
}

fn commands_menu(strings: &UiStrings) -> PopupMenu {
    let action = |label: &str, key: &str, id| MenuItem::action(label, Some(key), CommandId(id));
    PopupMenu::new(
        None,
        vec![
            action(
                &strings.menu_item_command_palette,
                "F1",
                "core.command_palette",
            ),
            action(&strings.menu_item_find_file, "Alt+F7", "panel.find_file"),
            action("Command &history", "Alt+F8", "history.commands"),
            action("Fin&d folder", "Alt+F10", "panel.find_folder"),
            action("View and edit histor&y", "Alt+F11", "history.view"),
            action("Folder hist&ory", "Alt+F12", "history.folders"),
            MenuItem::Separator,
            action(
                &strings.menu_item_swap_panels,
                "Ctrl+U",
                "panel.swap_panels",
            ),
            action("Toggle panel &layout", "Ctrl+,", "panel.toggle_layout"),
            action(&strings.menu_item_terminal, "Ctrl+O", "terminal.toggle"),
            action("&Compare folders", "Ctrl+Shift+D", "panel.compare_folders"),
            action("Compare f&iles", "Ctrl+D", "doc.diff_view"),
            MenuItem::Separator,
            action(&strings.menu_item_user_menu, "F2", "action.user_menu"),
            action(
                &strings.menu_item_bookmarks,
                "Ctrl+Alt+B",
                "panel.bookmarks",
            ),
            action("File filte&r", "Ctrl+I", "panel.file_filter"),
            MenuItem::Separator,
            action(
                &strings.menu_item_switch_screens,
                "F12",
                "core.screen_switcher",
            ),
            action("Tas&k manager", "Ctrl+W", "panel.task_manager"),
            MenuItem::action(
                "Administrator &elevation",
                None,
                CommandId("app.sudo_toggle"),
            ),
        ],
    )
}

impl MenuBar {
    #[must_use]
    pub fn new(sections: Vec<TopMenuSection>) -> Self {
        Self {
            sections,
            active: false,
            active_section: 0,
        }
    }

    /// Standard 5-menu F9 bar (`Left`, `Files`, `Commands`, `Options`, `Right`).
    #[must_use]
    pub fn default_f9_menus() -> Self {
        Self::from_strings(&UiStrings::default())
    }

    /// Builds the 5-menu F9 bar using localized [`UiStrings`] populated from `fluent-bundle`.
    #[must_use]
    pub fn from_strings(strings: &UiStrings) -> Self {
        Self::new(vec![
            TopMenuSection {
                label: strings.menu_left.clone(),
                menu: panel_menu(strings, false),
            },
            TopMenuSection {
                label: strings.menu_files.clone(),
                menu: files_menu(strings),
            },
            TopMenuSection {
                label: strings.menu_commands.clone(),
                menu: commands_menu(strings),
            },
            TopMenuSection {
                label: strings.menu_options.clone(),
                menu: PopupMenu::new(
                    None,
                    vec![
                        MenuItem::action(
                            strings.menu_item_settings.clone(),
                            Some("Cmd+,"),
                            CommandId("core.settings"),
                        ),
                        MenuItem::action(
                            "Save se&tup",
                            Some("Shift+F9"),
                            CommandId("app.save_setup"),
                        ),
                    ],
                ),
            },
            TopMenuSection {
                label: strings.menu_right.clone(),
                menu: panel_menu(strings, true),
            },
        ])
    }

    pub fn open(&mut self) {
        self.active = true;
    }

    pub fn close(&mut self) {
        self.active = false;
        for sec in &mut self.sections {
            sec.menu.open_submenu = None;
        }
    }

    pub fn handle_input(&mut self, event: &InputEvent) -> MenuOutcome {
        self.handle_input_with_rows(event, u16::MAX)
    }

    pub(crate) fn handle_input_with_rows(&mut self, event: &InputEvent, rows: u16) -> MenuOutcome {
        if !self.active || self.sections.is_empty() {
            return MenuOutcome::Closed;
        }

        let has_open_submenu = self.sections[self.active_section]
            .menu
            .open_submenu
            .is_some();

        if !has_open_submenu {
            if let InputEvent::Key {
                code: KeyCode::Left,
                ..
            } = event
            {
                self.active_section =
                    (self.active_section + self.sections.len() - 1) % self.sections.len();
                return MenuOutcome::Running;
            }
            if let InputEvent::Key {
                code: KeyCode::Right,
                ..
            } = event
            {
                let cur_is_submenu = matches!(
                    self.sections[self.active_section]
                        .menu
                        .items
                        .get(self.sections[self.active_section].menu.selected),
                    Some(MenuItem::Submenu {
                        disabled: false,
                        ..
                    })
                );
                if !cur_is_submenu {
                    self.active_section = (self.active_section + 1) % self.sections.len();
                    return MenuOutcome::Running;
                }
            }
            if matches!(
                event,
                InputEvent::Key {
                    code: KeyCode::Function(9) | KeyCode::StandaloneOptionTap,
                    ..
                }
            ) {
                self.close();
                return MenuOutcome::Closed;
            }
        }

        match self.sections[self.active_section]
            .menu
            .handle_input_at(event, rows, 1)
        {
            MenuOutcome::Running => MenuOutcome::Running,
            MenuOutcome::Selected(cmd) => {
                self.close();
                MenuOutcome::Selected(cmd)
            }
            MenuOutcome::Closed => {
                self.close();
                MenuOutcome::Closed
            }
        }
    }

    /// Renders the horizontal menu bar on row `0` and, if active, the active pull-down menu.
    pub fn render(&self, grid: &mut CellGrid, always_visible: bool, painter: &ChromePainter<'_>) {
        if !self.active && !always_visible {
            return;
        }
        let palette = painter.palette();
        let bar_rect = Rect::new(0, 0, grid.cols(), 1);
        fill_rect(
            grid,
            bar_rect,
            ' ',
            palette.hmenu_text.fg,
            palette.hmenu_text.bg,
            0,
        );

        let mut col: u16 = 2;
        let mut active_x: u16 = 2;
        for (idx, sec) in self.sections.iter().enumerate() {
            let is_active = self.active && idx == self.active_section;
            if is_active {
                active_x = col;
            }
            let (colors, hi_colors) = if is_active {
                (
                    palette.hmenu_text_selected,
                    palette.hmenu_highlight_selected,
                )
            } else {
                (palette.hmenu_text, palette.hmenu_highlight)
            };
            let padded = format!("  {}  ", sec.label);
            col = draw_hotkey_text(grid, bar_rect, col, 0, &padded, colors, hi_colors);
            col = col.saturating_add(1);
        }

        if self.active {
            if let Some(sec) = self.sections.get(self.active_section) {
                sec.menu.render(grid, active_x, 1, painter);
            }
        }
    }
}
