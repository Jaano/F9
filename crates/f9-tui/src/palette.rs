//! Modal filterable `CommandPalette` (`F1`) operating over `f9_contracts::CommandDescriptor`.

use f9_contracts::{CellGrid, CommandDescriptor, CommandId, InputEvent, KeyCode, MouseButton};

use crate::buffer::{Rect, fill_rect, put_str_clipped};
use crate::chrome::ChromePainter;
use crate::navigation::ListNavigation;
use crate::widgets::TextInput;

const MAX_WIDTH: u16 = 82;
const MAX_HEIGHT: u16 = 26;
const FILTER_LABEL: &str = " Filter: ";
const FILTER_HINT: &str = "Type to filter commands or hotkeys...";
const CLOSE_LABEL: &str = "  Close  ";

/// Outcome returned when [`CommandPalette`] processes an input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteOutcome {
    Running,
    Execute(CommandId),
    Closed,
}

/// Interactive `F1` Command Palette with a filter over names and shortcuts.
#[derive(Debug, Clone)]
pub struct CommandPalette {
    pub open: bool,
    pub filter: TextInput,
    commands: Vec<CommandDescriptor>,
    /// Name of the screen the commands belong to, shown in the title.
    context: &'static str,
    filtered_indices: Vec<usize>,
    pub selected: usize,
    pub scroll_top: usize,
}

impl Default for CommandPalette {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl CommandPalette {
    #[must_use]
    pub fn new(commands: Vec<CommandDescriptor>) -> Self {
        let mut palette = Self {
            open: false,
            filter: TextInput::new(""),
            commands,
            context: "",
            filtered_indices: Vec::new(),
            selected: 0,
            scroll_top: 0,
        };
        palette.refilter();
        palette
    }

    pub fn open_with(&mut self, context: &'static str, commands: Vec<CommandDescriptor>) {
        self.context = context;
        self.commands = commands;
        self.filter = TextInput::new("");
        self.selected = 0;
        self.scroll_top = 0;
        self.open = true;
        self.refilter();
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// Cuts the active selection (or entire filter text) and refreshes matches (`Cmd+X`).
    pub fn cut_filter_selection(&mut self) -> Option<String> {
        let cut = self.filter.cut_selection_or_all()?;
        self.refilter();
        Some(cut)
    }

    #[must_use]
    pub fn filtered_commands(&self) -> Vec<&CommandDescriptor> {
        self.filtered_indices
            .iter()
            .filter_map(|&idx| self.commands.get(idx))
            .collect()
    }

    pub fn handle_input(&mut self, event: &InputEvent) -> PaletteOutcome {
        self.handle_input_in(event, Rect::new(0, 0, u16::MAX, u16::MAX))
    }

    pub(crate) fn handle_input_in(
        &mut self,
        event: &InputEvent,
        container: Rect,
    ) -> PaletteOutcome {
        if !self.open {
            return PaletteOutcome::Closed;
        }
        let frame = Self::frame_rect(container);
        if let Some(navigation) = self.list_navigation(event) {
            self.selected = navigation.target(
                self.selected,
                self.filtered_indices.len(),
                usize::from(Self::list_rect(frame).height),
            );
            return PaletteOutcome::Running;
        }
        match *event {
            InputEvent::MouseDown {
                col,
                row,
                button: MouseButton::Left,
                ..
            } => {
                let close = Self::close_rect(frame);
                if !frame.contains(col, row) || close.contains(col, row) {
                    self.open = false;
                    return PaletteOutcome::Closed;
                }
                if let Some(index) = self.row_at(frame, col, row) {
                    self.selected = index;
                }
                PaletteOutcome::Running
            }
            InputEvent::MouseDoubleClick { col, row } => match self.row_at(frame, col, row) {
                Some(index) => {
                    self.selected = index;
                    self.execute_selected()
                }
                None => PaletteOutcome::Running,
            },
            InputEvent::Scroll { delta_y, .. } if delta_y != 0 => {
                let step = if delta_y > 0 { -3 } else { 3 };
                self.selected = self
                    .selected
                    .saturating_add_signed(step)
                    .min(self.filtered_indices.len().saturating_sub(1));
                PaletteOutcome::Running
            }
            InputEvent::Key {
                code: KeyCode::Escape,
                ..
            } => {
                self.open = false;
                PaletteOutcome::Closed
            }
            InputEvent::Key {
                code: KeyCode::Enter,
                ..
            } => self.execute_selected(),
            InputEvent::Key {
                code: KeyCode::Down,
                ..
            } => {
                if !self.filtered_indices.is_empty() {
                    self.selected = (self.selected + 1).min(self.filtered_indices.len() - 1);
                }
                PaletteOutcome::Running
            }
            InputEvent::Key {
                code: KeyCode::Up, ..
            } => {
                self.selected = self.selected.saturating_sub(1);
                PaletteOutcome::Running
            }
            _ => {
                let prev = self.filter.value.clone();
                if self.filter.handle_input(event) && self.filter.value != prev {
                    self.refilter();
                }
                PaletteOutcome::Running
            }
        }
    }

    fn list_navigation(&self, event: &InputEvent) -> Option<ListNavigation> {
        if let InputEvent::Key { code, modifiers } = *event
            && modifiers.any_control()
            && !modifiers.any_option()
            && !modifiers.command
            && !modifiers.shift
        {
            return ListNavigation::from_key(code).filter(|navigation| navigation.is_boundary());
        }
        ListNavigation::from_event(event)
            .filter(|navigation| self.filter.value.is_empty() || !navigation.is_boundary())
    }

    fn execute_selected(&mut self) -> PaletteOutcome {
        let chosen = self
            .filtered_indices
            .get(self.selected)
            .and_then(|&idx| self.commands.get(idx))
            .map(|command| command.id);
        self.open = false;
        chosen.map_or(PaletteOutcome::Closed, PaletteOutcome::Execute)
    }

    fn frame_rect(container: Rect) -> Rect {
        let width = MAX_WIDTH.min(container.width.saturating_sub(2));
        let height = MAX_HEIGHT.min(container.height.saturating_sub(2));
        Rect::centered(container, width, height)
    }

    /// Rows between the top border and the separator above the filter.
    fn list_rect(frame: Rect) -> Rect {
        Rect::new(
            frame.x + 1,
            frame.y + 1,
            frame.width.saturating_sub(2),
            frame.height.saturating_sub(4),
        )
    }

    fn close_rect(frame: Rect) -> Rect {
        let width = u16::try_from(CLOSE_LABEL.len()).unwrap_or(0);
        Rect::new(
            frame.right().saturating_sub(width + 2),
            frame.bottom().saturating_sub(1),
            width,
            1,
        )
    }

    fn row_at(&self, frame: Rect, col: u16, row: u16) -> Option<usize> {
        let list = Self::list_rect(frame);
        list.contains(col, row)
            .then(|| self.scroll_top + usize::from(row - list.y))
            .filter(|&index| index < self.filtered_indices.len())
    }

    pub fn render(
        &mut self,
        grid: &mut CellGrid,
        container: Rect,
        painter: &ChromePainter<'_>,
    ) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }
        let frame = Self::frame_rect(container);
        if frame.width < 20 || frame.height < 6 {
            return None;
        }

        let palette = painter.palette();
        painter.draw_drop_shadow(grid, frame);
        fill_rect(
            grid,
            frame,
            ' ',
            palette.menu_text.fg,
            palette.menu_text.bg,
            0,
        );
        let title = format!(
            "Help \u{2014} {} ({}/{})",
            self.context,
            self.filtered_indices.len(),
            self.commands.len()
        );
        painter.draw_outer_box(
            grid,
            frame,
            palette.menu_box,
            palette.menu_title,
            Some(&title),
            false,
        );

        let list = Self::list_rect(frame);
        let vp = usize::from(list.height).max(1);
        if self.selected < self.scroll_top {
            self.scroll_top = self.selected;
        } else if self.selected >= self.scroll_top + vp {
            self.scroll_top = self.selected + 1 - vp;
        }
        self.scroll_top = self
            .scroll_top
            .min(self.filtered_indices.len().saturating_sub(vp));
        self.render_list(grid, list, *painter);
        if self.filtered_indices.len() > vp {
            painter.draw_vscrollbar(
                grid,
                frame.right() - 1,
                list.y,
                list.height,
                self.selected,
                self.filtered_indices.len(),
                palette.menu_box,
            );
        }

        painter.draw_outer_separator(grid, frame, list.bottom(), palette.menu_box);
        let row = list.bottom() + 1;
        let inner = Rect::new(list.x, row, list.width, 1);
        let input_x = put_str_clipped(
            grid,
            inner,
            inner.x,
            row,
            FILTER_LABEL,
            palette.menu_text.fg,
            palette.menu_text.bg,
            0,
        );
        let input = Rect::new(input_x, row, inner.right().saturating_sub(input_x + 1), 1);
        let cursor = self.filter.render(grid, input, painter, true);
        if self.filter.value.is_empty() {
            put_str_clipped(
                grid,
                input,
                input.x,
                row,
                FILTER_HINT,
                palette.menu_text_disabled.fg,
                palette.dialog_edit.bg,
                0,
            );
        }
        let close = Self::close_rect(frame);
        put_str_clipped(
            grid,
            close,
            close.x,
            close.y,
            CLOSE_LABEL,
            palette.menu_text_selected.fg,
            palette.menu_text_selected.bg,
            0,
        );
        cursor
    }

    fn render_list(&self, grid: &mut CellGrid, list: Rect, painter: ChromePainter<'_>) {
        let palette = painter.palette();
        if self.filtered_indices.is_empty() {
            let message = "(No matching commands)";
            let width = u16::try_from(message.len()).unwrap_or(0);
            put_str_clipped(
                grid,
                list,
                list.x + list.width.saturating_sub(width) / 2,
                list.y + list.height / 2,
                message,
                palette.menu_text_disabled.fg,
                palette.menu_text.bg,
                0,
            );
            return;
        }
        for offset in 0..list.height {
            let index = self.scroll_top + usize::from(offset);
            let Some(command) = self
                .filtered_indices
                .get(index)
                .map(|&idx| &self.commands[idx])
            else {
                break;
            };
            let (text, key) = if index == self.selected {
                (palette.menu_text_selected, palette.menu_highlight_selected)
            } else {
                (palette.menu_text, palette.menu_highlight)
            };
            let row = list.y + offset;
            let line = Rect::new(list.x, row, list.width, 1);
            fill_rect(grid, line, ' ', text.fg, text.bg, 0);
            let shortcut = command.shortcut.unwrap_or("");
            let key_width = u16::try_from(shortcut.chars().count()).unwrap_or(0);
            let name = Rect::new(line.x, row, line.width.saturating_sub(key_width + 3), 1);
            put_str_clipped(
                grid,
                name,
                name.x + 1,
                row,
                command.title,
                text.fg,
                text.bg,
                0,
            );
            if key_width > 0 && line.width > key_width + 2 {
                put_str_clipped(
                    grid,
                    line,
                    line.right() - key_width - 1,
                    row,
                    shortcut,
                    key.fg,
                    text.bg,
                    0,
                );
            }
        }
    }

    /// Keeps commands where every word of the filter is in the shortcut, title, category or ID.
    fn refilter(&mut self) {
        let needle = self.filter.value.trim().to_lowercase();
        let words: Vec<&str> = needle.split_whitespace().collect();
        let mut ranked: Vec<(u8, usize)> = self
            .commands
            .iter()
            .enumerate()
            .filter_map(|(idx, command)| {
                let shortcut = command.shortcut.unwrap_or("").to_lowercase();
                let title = command.title.to_lowercase();
                let category = command.category.to_lowercase();
                let id = command.id.0.to_lowercase();
                let fields = [&shortcut, &title, &category, &id];
                if !words
                    .iter()
                    .all(|word| fields.iter().any(|field| field.contains(word)))
                {
                    return None;
                }
                let rank = if words.is_empty() || shortcut == needle {
                    0
                } else if title.starts_with(&needle) {
                    1
                } else if words.iter().all(|word| title.contains(word)) {
                    2
                } else {
                    3
                };
                Some((rank, idx))
            })
            .collect();
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| self.commands[a.1].title.cmp(self.commands[b.1].title))
        });
        self.filtered_indices = ranked.into_iter().map(|(_, idx)| idx).collect();
        self.selected = 0;
        self.scroll_top = 0;
    }
}
