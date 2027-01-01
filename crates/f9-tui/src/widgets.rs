//! Declarative widget kit for F9 dialogs and panels:
//!
//! - `TextInput` (cursor, horizontal scrolling, IME `InputEvent::Text`, history, autocomplete)
//! - `Checkbox` (2-state or 3-state)
//! - `RadioGroup`
//! - `ComboBox` (expandable dropdown list)
//! - `ListBox` (scrollable selectable list)
//! - `Button` (normal, default, cancel, disabled)
//! - `Label` and `Separator`

use std::borrow::Cow;
use std::collections::BTreeSet;

use f9_contracts::{CellGrid, CustomGlyph, InputEvent, KeyCode, Modifiers};

use crate::buffer::{
    Rect, char_display_width, fill_rect, put_str_clipped, shorten_end, str_display_width,
};
use crate::chrome::{
    ButtonVisualState, CheckState, ChromePainter, draw_hotkey_text, extract_hotkey,
};
use crate::navigation::ListNavigation;
use crate::panels::fit_path;
use crate::rename::PreviewTable;

/// Stable widget identifier within a declarative dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WidgetId(pub &'static str);

/// Event emitted by a widget when interacted with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetAction {
    None,
    Changed(WidgetId),
    Activated(WidgetId),
}

/// Single-line text editor with selection, undo/redo, word navigation, history, autocomplete, and IME composition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInput {
    pub value: String,
    pub cursor: usize, // character index
    pub selection_anchor: Option<usize>,
    pub scroll_offset: usize,
    pub placeholder: String,
    /// A secret: shown as bullets and never copied.
    pub masked: bool,
    pub history: Vec<String>,
    pub history_index: Option<usize>,
    pub completions: Vec<String>,
    pub disabled: bool,
    pub ime_preedit: Option<String>,
    undo_stack: Vec<(String, usize)>,
    redo_stack: Vec<(String, usize)>,
}

const MAX_UNDO_HISTORY: usize = 128;

impl Default for TextInput {
    fn default() -> Self {
        Self::new("")
    }
}

impl TextInput {
    #[must_use]
    pub fn new(initial: impl Into<String>) -> Self {
        let value = initial.into();
        let cursor = value.chars().count();
        Self {
            value,
            cursor,
            selection_anchor: None,
            scroll_offset: 0,
            placeholder: String::new(),
            masked: false,
            history: Vec::new(),
            history_index: None,
            completions: Vec::new(),
            disabled: false,
            ime_preedit: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_history(mut self, history: Vec<String>) -> Self {
        self.history = history;
        self
    }

    #[must_use]
    pub fn with_completions(mut self, completions: Vec<String>) -> Self {
        self.completions = completions;
        self
    }

    #[must_use]
    pub const fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// Returns the ordered `(start_char, end_char)` selection range if non-empty.
    #[must_use]
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?;
        let len = self.value.chars().count();
        let a = anchor.min(len);
        let c = self.cursor.min(len);
        match a.cmp(&c) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Less => Some((a, c)),
            std::cmp::Ordering::Greater => Some((c, a)),
        }
    }

    /// Returns the currently selected substring, if any.
    #[must_use]
    pub fn selected_text(&self) -> Option<&str> {
        let (lo, hi) = self.selection_range()?;
        let start = char_to_byte_index(&self.value, lo);
        let end = char_to_byte_index(&self.value, hi);
        self.value.get(start..end)
    }

    /// Returns the selected substring if active, or the full input value otherwise (`Cmd+C`).
    #[must_use]
    pub fn copy_selection_or_all(&self) -> String {
        if self.masked {
            return String::new();
        }
        self.selected_text()
            .map_or_else(|| self.value.clone(), str::to_owned)
    }

    /// Selects the entire field contents (`Cmd+A`).
    pub fn select_all(&mut self) {
        let len = self.value.chars().count();
        if len == 0 {
            self.selection_anchor = None;
            self.cursor = 0;
        } else {
            self.selection_anchor = Some(0);
            self.cursor = len;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    fn push_undo_snapshot(&mut self) {
        let snap = (self.value.clone(), self.cursor);
        if self.undo_stack.last() != Some(&snap) {
            self.undo_stack.push(snap);
            if self.undo_stack.len() > MAX_UNDO_HISTORY {
                self.undo_stack.remove(0);
            }
        }
        self.redo_stack.clear();
    }

    fn delete_selection_internal(&mut self) -> bool {
        let Some((lo, hi)) = self.selection_range() else {
            self.selection_anchor = None;
            return false;
        };
        let start = char_to_byte_index(&self.value, lo);
        let end = char_to_byte_index(&self.value, hi);
        self.value.replace_range(start..end, "");
        self.cursor = lo;
        self.selection_anchor = None;
        self.history_index = None;
        true
    }

    /// Cuts the selected text (or the entire field if no selection is active) and returns it (`Cmd+X`).
    pub fn cut_selection_or_all(&mut self) -> Option<String> {
        if self.disabled || self.masked || self.value.is_empty() {
            return None;
        }
        self.ime_preedit = None;
        if let Some(selected) = self.selected_text().map(str::to_owned) {
            self.push_undo_snapshot();
            self.delete_selection_internal();
            return Some(selected);
        }
        self.push_undo_snapshot();
        let all = std::mem::take(&mut self.value);
        self.cursor = 0;
        self.selection_anchor = None;
        self.history_index = None;
        Some(all)
    }

    /// Reverts to the previous edit state (`Cmd+Z`).
    pub fn undo(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let Some((prev_val, prev_cur)) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push((self.value.clone(), self.cursor));
        self.value = prev_val;
        self.cursor = prev_cur.min(self.value.chars().count());
        self.selection_anchor = None;
        self.ime_preedit = None;
        self.history_index = None;
        true
    }

    /// Re-applies an undone edit state (`Cmd+Shift+Z`).
    pub fn redo(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        let Some((next_val, next_cur)) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push((self.value.clone(), self.cursor));
        self.value = next_val;
        self.cursor = next_cur.min(self.value.chars().count());
        self.selection_anchor = None;
        self.ime_preedit = None;
        self.history_index = None;
        true
    }

    fn move_cursor_to(&mut self, target: usize, extend_selection: bool) {
        let len = self.value.chars().count();
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor.min(len));
            }
        } else {
            self.selection_anchor = None;
        }
        self.cursor = target.min(len);
        if self.selection_anchor == Some(self.cursor) {
            self.selection_anchor = None;
        }
    }

    pub fn move_line_start(&mut self, extend_selection: bool) {
        self.move_cursor_to(0, extend_selection);
    }

    pub fn move_line_end(&mut self, extend_selection: bool) {
        let len = self.value.chars().count();
        self.move_cursor_to(len, extend_selection);
    }

    pub fn move_word_left(&mut self, extend_selection: bool) {
        let target = prev_word_boundary(&self.value, self.cursor);
        self.move_cursor_to(target, extend_selection);
    }

    pub fn move_word_right(&mut self, extend_selection: bool) {
        let target = next_word_boundary(&self.value, self.cursor);
        self.move_cursor_to(target, extend_selection);
    }

    /// Deletes the word before the cursor (or active selection) (`Option+Backspace`).
    pub fn delete_word_left(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        self.ime_preedit = None;
        if self.selection_range().is_some() {
            self.push_undo_snapshot();
            return self.delete_selection_internal();
        }
        let target = prev_word_boundary(&self.value, self.cursor);
        if target >= self.cursor {
            return false;
        }
        self.push_undo_snapshot();
        let start = char_to_byte_index(&self.value, target);
        let end = char_to_byte_index(&self.value, self.cursor);
        self.value.replace_range(start..end, "");
        self.cursor = target;
        self.history_index = None;
        true
    }

    /// Deletes from the start of the line to the cursor (or active selection) (`Cmd+Backspace`).
    pub fn delete_to_line_start(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        self.ime_preedit = None;
        if self.selection_range().is_some() {
            self.push_undo_snapshot();
            return self.delete_selection_internal();
        }
        if self.cursor == 0 {
            return false;
        }
        self.push_undo_snapshot();
        let end = char_to_byte_index(&self.value, self.cursor);
        self.value.replace_range(0..end, "");
        self.cursor = 0;
        self.history_index = None;
        true
    }

    /// Inserts UTF-8 text (from normal typing, paste, or macOS IME commit) at the current cursor position,
    /// replacing any active selection.
    pub fn insert_str(&mut self, text: &str) {
        if self.disabled || text.is_empty() {
            return;
        }
        self.push_undo_snapshot();
        self.ime_preedit = None;
        self.history_index = None;
        let _ = self.delete_selection_internal();
        let byte_idx = char_to_byte_index(&self.value, self.cursor);
        self.value.insert_str(byte_idx, text);
        self.cursor += text.chars().count();
    }

    /// Sets or clears active macOS IME marked/preedit text without committing yet.
    pub fn set_ime_preedit(&mut self, preedit: Option<String>) {
        self.ime_preedit = preedit.filter(|s| !s.is_empty());
    }

    /// Returns the best matching autocomplete suggestion for the current text, if any.
    #[must_use]
    pub fn best_completion(&self) -> Option<&str> {
        if self.value.is_empty() {
            return None;
        }
        let needle = self.value.to_ascii_lowercase();
        self.completions
            .iter()
            .chain(self.history.iter().rev())
            .find(|cand| {
                cand.len() > self.value.len() && cand.to_ascii_lowercase().starts_with(&needle)
            })
            .map(String::as_str)
    }

    /// Accepts the active autocomplete suggestion (e.g. on `Right` at end of input or `Ctrl+Space`).
    pub fn accept_completion(&mut self) -> bool {
        if let Some(suggestion) = self.best_completion().map(str::to_owned) {
            self.push_undo_snapshot();
            self.value = suggestion;
            self.cursor = self.value.chars().count();
            self.selection_anchor = None;
            true
        } else {
            false
        }
    }

    /// Handles keyboard and IME text input for this field, including macOS `Cmd+*` and `Option+*` shortcuts.
    #[allow(clippy::too_many_lines)]
    pub fn handle_input(&mut self, event: &InputEvent) -> bool {
        if self.disabled {
            return false;
        }
        match event {
            InputEvent::Text(text) => {
                self.insert_str(text);
                true
            }
            InputEvent::Key { code, modifiers } => {
                // macOS Command chords: Cmd+A, Cmd+Z, Cmd+Shift+Z, Cmd+[Shift]+Left/Right, Cmd+Backspace.
                if modifiers.command && !modifiers.control && !modifiers.option {
                    return match code {
                        KeyCode::Char('a' | 'A') if !modifiers.shift => {
                            self.select_all();
                            true
                        }
                        KeyCode::Char('z' | 'Z') => {
                            if modifiers.shift {
                                self.redo()
                            } else {
                                self.undo()
                            }
                        }
                        KeyCode::Left => {
                            self.move_line_start(modifiers.shift);
                            true
                        }
                        KeyCode::Right => {
                            self.move_line_end(modifiers.shift);
                            true
                        }
                        KeyCode::Backspace => self.delete_to_line_start(),
                        _ => false,
                    };
                }

                // macOS Option chords: Option+[Shift]+Left/Right word navigation, Option+Backspace word delete.
                if modifiers.option && !modifiers.control && !modifiers.command {
                    return match code {
                        KeyCode::Left => {
                            self.move_word_left(modifiers.shift);
                            true
                        }
                        KeyCode::Right => {
                            self.move_word_right(modifiers.shift);
                            true
                        }
                        KeyCode::Backspace => self.delete_word_left(),
                        _ => false,
                    };
                }

                match code {
                    KeyCode::Char(' ') if modifiers.control => self.accept_completion(),
                    KeyCode::Char(ch) if !modifiers.control => {
                        let mut buf = [0_u8; 4];
                        self.insert_str(ch.encode_utf8(&mut buf));
                        true
                    }
                    other if !modifiers.control && other.keypad_ascii_char().is_some() => {
                        if let Some(ch) = other.keypad_ascii_char() {
                            let mut buf = [0_u8; 4];
                            self.insert_str(ch.encode_utf8(&mut buf));
                        }
                        true
                    }
                    KeyCode::Backspace => {
                        if self.selection_range().is_some() {
                            self.push_undo_snapshot();
                            let _ = self.delete_selection_internal();
                        } else if self.cursor > 0 {
                            self.push_undo_snapshot();
                            self.cursor -= 1;
                            let start = char_to_byte_index(&self.value, self.cursor);
                            let end = char_to_byte_index(&self.value, self.cursor + 1);
                            self.value.replace_range(start..end, "");
                            self.history_index = None;
                        }
                        true
                    }
                    KeyCode::Delete => {
                        let len = self.value.chars().count();
                        if self.selection_range().is_some() {
                            self.push_undo_snapshot();
                            let _ = self.delete_selection_internal();
                        } else if self.cursor < len {
                            self.push_undo_snapshot();
                            let start = char_to_byte_index(&self.value, self.cursor);
                            let end = char_to_byte_index(&self.value, self.cursor + 1);
                            self.value.replace_range(start..end, "");
                            self.history_index = None;
                        }
                        true
                    }
                    KeyCode::Left => {
                        if modifiers.shift {
                            self.move_cursor_to(self.cursor.saturating_sub(1), true);
                        } else if let Some((lo, _)) = self.selection_range() {
                            self.move_cursor_to(lo, false);
                        } else {
                            self.move_cursor_to(self.cursor.saturating_sub(1), false);
                        }
                        true
                    }
                    KeyCode::Right => {
                        let len = self.value.chars().count();
                        if modifiers.shift {
                            self.move_cursor_to((self.cursor + 1).min(len), true);
                            true
                        } else if let Some((_, hi)) = self.selection_range() {
                            self.move_cursor_to(hi, false);
                            true
                        } else if self.cursor < len {
                            self.move_cursor_to(self.cursor + 1, false);
                            true
                        } else {
                            self.accept_completion()
                        }
                    }
                    KeyCode::Home => {
                        self.move_line_start(modifiers.shift);
                        true
                    }
                    KeyCode::End => {
                        self.move_line_end(modifiers.shift);
                        true
                    }
                    KeyCode::Up => self.navigate_history_prev(),
                    KeyCode::Down => self.navigate_history_next(),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn navigate_history_prev(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        self.push_undo_snapshot();
        let next_idx = match self.history_index {
            None => self.history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_index = Some(next_idx);
        self.value.clone_from(&self.history[next_idx]);
        self.cursor = self.value.chars().count();
        self.selection_anchor = None;
        true
    }

    fn navigate_history_next(&mut self) -> bool {
        let Some(cur) = self.history_index else {
            return false;
        };
        self.push_undo_snapshot();
        if cur + 1 < self.history.len() {
            let next_idx = cur + 1;
            self.history_index = Some(next_idx);
            self.value.clone_from(&self.history[next_idx]);
            self.cursor = self.value.chars().count();
        } else {
            self.history_index = None;
            self.value.clear();
            self.cursor = 0;
        }
        self.selection_anchor = None;
        true
    }

    /// Renders a one-row field and returns the focused insertion point in grid coordinates.
    #[allow(clippy::too_many_lines)]
    pub fn render(
        &mut self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: &ChromePainter<'_>,
        focused: bool,
    ) -> Option<(u16, u16)> {
        if rect.is_empty() {
            return None;
        }
        let palette = painter.palette();
        let colors = if self.disabled {
            palette.dialog_disabled
        } else {
            palette.dialog_edit
        };

        fill_rect(grid, rect, ' ', colors.fg, colors.bg, 0);

        let display_text = if let Some(preedit) = &self.ime_preedit {
            let byte_idx = char_to_byte_index(&self.value, self.cursor);
            let mut composed = String::with_capacity(self.value.len() + preedit.len());
            composed.push_str(&self.value[..byte_idx]);
            composed.push_str(preedit);
            composed.push_str(&self.value[byte_idx..]);
            Cow::Owned(composed)
        } else {
            Cow::Borrowed(self.value.as_str())
        };
        let display_text = if self.masked {
            Cow::Owned("\u{2022}".repeat(display_text.chars().count()))
        } else {
            display_text
        };
        let (visible, cursor_col) = input_viewport(
            &display_text,
            self.cursor,
            &mut self.scroll_offset,
            rect.width,
        );
        if visible.is_empty() && !self.placeholder.is_empty() && !focused {
            put_str_clipped(
                grid,
                rect,
                rect.x,
                rect.y,
                &self.placeholder,
                palette.dialog_disabled.fg,
                colors.bg,
                0,
            );
            return None;
        }

        let end_x = if focused && self.ime_preedit.is_none() {
            if let Some((sel_lo, sel_hi)) = self.selection_range() {
                let b0 = char_to_byte_index(visible, sel_lo.saturating_sub(self.scroll_offset));
                let b1 = char_to_byte_index(visible, sel_hi.saturating_sub(self.scroll_offset));
                let x1 = put_str_clipped(
                    grid,
                    rect,
                    rect.x,
                    rect.y,
                    &visible[..b0],
                    colors.fg,
                    colors.bg,
                    0,
                );
                let x2 = put_str_clipped(
                    grid,
                    rect,
                    x1,
                    rect.y,
                    &visible[b0..b1],
                    palette.dialog_edit_selected.fg,
                    palette.dialog_edit_selected.bg,
                    0,
                );
                put_str_clipped(
                    grid,
                    rect,
                    x2,
                    rect.y,
                    &visible[b1..],
                    colors.fg,
                    colors.bg,
                    0,
                )
            } else {
                put_str_clipped(grid, rect, rect.x, rect.y, visible, colors.fg, colors.bg, 0)
            }
        } else {
            put_str_clipped(grid, rect, rect.x, rect.y, visible, colors.fg, colors.bg, 0)
        };

        // Render ghost autocomplete suffix when focused and cursor is at end.
        if focused && self.ime_preedit.is_none() && self.cursor == self.value.chars().count() {
            if let Some(suggestion) = self.best_completion() {
                let suffix: String = suggestion
                    .chars()
                    .skip(self.value.chars().count())
                    .collect();
                if !suffix.is_empty() && end_x < rect.right() {
                    put_str_clipped(
                        grid,
                        rect,
                        end_x,
                        rect.y,
                        &suffix,
                        palette.dialog_disabled.fg,
                        colors.bg,
                        0,
                    );
                }
            }
        }
        (focused && !self.disabled).then_some((rect.x + cursor_col, rect.y))
    }
}

/// Checkbox widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkbox {
    pub label: String,
    pub state: CheckState,
    pub three_state: bool,
    pub disabled: bool,
}

impl Checkbox {
    #[must_use]
    pub fn new(label: impl Into<String>, checked: bool) -> Self {
        Self {
            label: label.into(),
            state: if checked {
                CheckState::Checked
            } else {
                CheckState::Unchecked
            },
            three_state: false,
            disabled: false,
        }
    }

    pub fn toggle(&mut self) {
        if self.disabled {
            return;
        }
        self.state = match (self.state, self.three_state) {
            (CheckState::Unchecked, _) => CheckState::Checked,
            (CheckState::Checked, true) => CheckState::Indeterminate,
            (CheckState::Checked, false) | (CheckState::Indeterminate, _) => CheckState::Unchecked,
        };
    }

    #[must_use]
    pub fn is_checked(&self) -> bool {
        self.state == CheckState::Checked
    }
}

/// Mutually exclusive radio button group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioGroup {
    pub options: Vec<String>,
    pub selected: usize,
    pub disabled: bool,
}

impl RadioGroup {
    #[must_use]
    pub fn new(options: Vec<String>, selected: usize) -> Self {
        let clamped = if options.is_empty() {
            0
        } else {
            selected.min(options.len() - 1)
        };
        Self {
            options,
            selected: clamped,
            disabled: false,
        }
    }

    pub fn select_next(&mut self) {
        if !self.disabled && !self.options.is_empty() {
            self.selected = (self.selected + 1) % self.options.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.disabled && !self.options.is_empty() {
            self.selected = (self.selected + self.options.len() - 1) % self.options.len();
        }
    }
}

/// Dropdown combo box with selectable popup list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComboBox {
    pub items: Vec<String>,
    pub selected: usize,
    pub expanded: bool,
    pub disabled: bool,
}

impl ComboBox {
    #[must_use]
    pub fn new(items: Vec<String>, selected: usize) -> Self {
        let clamped = if items.is_empty() {
            0
        } else {
            selected.min(items.len() - 1)
        };
        Self {
            items,
            selected: clamped,
            expanded: false,
            disabled: false,
        }
    }

    #[must_use]
    pub fn selected_text(&self) -> &str {
        self.items.get(self.selected).map_or("", String::as_str)
    }

    pub fn handle_input(&mut self, event: &InputEvent) -> bool {
        self.handle_input_with_rows(event, self.popup_rows())
    }

    pub(crate) fn handle_input_with_rows(&mut self, event: &InputEvent, rows: u16) -> bool {
        if self.disabled || self.items.is_empty() {
            return false;
        }
        if let Some(navigation) = ListNavigation::from_event(event)
            && (self.expanded || navigation.is_boundary())
        {
            self.selected = navigation.target(self.selected, self.items.len(), usize::from(rows));
            return true;
        }
        let InputEvent::Key { code, modifiers } = *event else {
            return false;
        };
        match (code, modifiers) {
            (KeyCode::Char(' ') | KeyCode::Function(4), _) => {
                self.expanded = !self.expanded;
                true
            }
            (KeyCode::Down, _) | (KeyCode::Right, Modifiers::NONE) => {
                self.selected = (self.selected + 1) % self.items.len();
                true
            }
            (KeyCode::Up, _) | (KeyCode::Left, Modifiers::NONE) => {
                self.selected = (self.selected + self.items.len() - 1) % self.items.len();
                true
            }
            (KeyCode::Enter | KeyCode::Escape, _) if self.expanded => {
                self.expanded = false;
                true
            }
            _ => false,
        }
    }

    pub fn render(
        &self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: &ChromePainter<'_>,
        focused: bool,
    ) {
        if rect.is_empty() {
            return;
        }
        let palette = painter.palette();
        let colors = if self.disabled {
            palette.dialog_disabled
        } else if focused {
            palette.dialog_list_selected
        } else {
            palette.dialog_edit
        };
        fill_rect(grid, rect, ' ', colors.fg, colors.bg, 0);
        let text_clip = Rect::new(rect.x, rect.y, rect.width.saturating_sub(2), 1);
        put_str_clipped(
            grid,
            text_clip,
            rect.x,
            rect.y,
            self.selected_text(),
            colors.fg,
            colors.bg,
            0,
        );
        if rect.width >= 2 {
            painter.put_chrome_glyph(
                grid,
                rect.right() - 1,
                rect.y,
                CustomGlyph::DropdownArrow,
                colors,
                0,
                palette.chrome.graphical_controls,
            );
        }
    }

    fn popup_rows(&self) -> u16 {
        u16::try_from(self.items.len().min(8)).unwrap_or(8)
    }

    pub(crate) fn popup_rect(&self, anchor: Rect, container: Rect) -> Rect {
        if anchor.is_empty() {
            return Rect::default();
        }
        let wanted = self.popup_rows() + 2;
        let below = container.bottom().saturating_sub(anchor.bottom());
        let above = anchor.y.saturating_sub(container.y);
        let open_above = below < wanted && above > below;
        let height = wanted.min(if open_above { above } else { below });
        let y = if open_above {
            anchor.y - height
        } else {
            anchor.bottom()
        };
        let width = anchor
            .width
            .max(12)
            .min(container.right().saturating_sub(anchor.x));
        Rect::new(anchor.x, y, width, height)
    }

    /// Renders the expanded dropdown next to its anchor.
    pub fn render_popup(&self, grid: &mut CellGrid, anchor: Rect, painter: &ChromePainter<'_>) {
        if !self.expanded || self.items.is_empty() {
            return;
        }
        let popup_rect = self.popup_rect(anchor, Rect::new(0, 0, grid.cols(), grid.rows()));
        let inner = popup_rect.inset(1, 1);
        if inner.is_empty() {
            return;
        }
        let palette = painter.palette();

        fill_rect(
            grid,
            popup_rect,
            ' ',
            palette.menu_text.fg,
            palette.menu_text.bg,
            0,
        );
        painter.draw_outer_box(
            grid,
            popup_rect,
            palette.menu_box,
            palette.menu_title,
            None,
            false,
        );
        let rows = usize::from(inner.height);
        let first = self.selected.saturating_sub(rows - 1);
        for (offset, item) in self.items.iter().skip(first).take(rows).enumerate() {
            let row = inner.y + u16::try_from(offset).unwrap_or(0);
            let colors = if first + offset == self.selected {
                palette.menu_text_selected
            } else {
                palette.menu_text
            };
            let row_rect = Rect::new(inner.x, row, inner.width, 1);
            fill_rect(grid, row_rect, ' ', colors.fg, colors.bg, 0);
            put_str_clipped(grid, row_rect, inner.x, row, item, colors.fg, colors.bg, 0);
        }
    }
}

/// Scrollable list box control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListBox {
    pub items: Vec<String>,
    pub selected: usize,
    pub scroll_top: usize,
    pub disabled: bool,
    /// Popup menu colours; a menu list must fill its dialog's inner width.
    pub menu: bool,
    pub row_text: RowText,
    /// Rows drawn as titled separators, which cannot be selected.
    pub separators: BTreeSet<usize>,
}

impl ListBox {
    #[must_use]
    pub fn new(items: Vec<String>) -> Self {
        Self {
            items,
            selected: 0,
            scroll_top: 0,
            disabled: false,
            menu: false,
            row_text: RowText::default(),
            separators: BTreeSet::new(),
        }
    }

    /// A list styled as a popup menu, with titled separators at `separators`.
    #[must_use]
    pub fn menu(items: Vec<String>, separators: BTreeSet<usize>) -> Self {
        let mut list = Self {
            menu: true,
            separators,
            ..Self::new(items)
        };
        list.selected = list.selectable_from(0, true);
        list
    }

    pub fn move_selection(&mut self, delta: isize, viewport_rows: usize) {
        if self.disabled || self.items.is_empty() {
            return;
        }
        let index = self
            .selected
            .saturating_add_signed(delta)
            .min(self.items.len() - 1);
        let index = self.selectable_from(index, delta >= 0);
        self.select(index, viewport_rows);
    }

    pub(crate) fn navigate(&mut self, navigation: ListNavigation, viewport_rows: usize) {
        if self.disabled || self.items.is_empty() {
            return;
        }
        let index = navigation.target(self.selected, self.items.len(), viewport_rows);
        let index = self.selectable_from(index, index >= self.selected);
        self.select(index, viewport_rows);
    }

    /// Selects the row at `index` unless it is a separator.
    pub fn select_row(&mut self, index: usize, viewport_rows: usize) {
        if index < self.items.len() && !self.separators.contains(&index) {
            self.select(index, viewport_rows);
        }
    }

    /// Returns the menu row whose `&` hotkey is `key`.
    #[must_use]
    pub fn hotkey_row(&self, key: char) -> Option<usize> {
        let key = key.to_ascii_lowercase();
        (0..self.items.len()).find(|index| {
            !self.separators.contains(index) && extract_hotkey(&self.items[*index]) == Some(key)
        })
    }

    fn selectable_from(&self, index: usize, forward: bool) -> usize {
        let selectable = |i: &usize| !self.separators.contains(i);
        let ahead = if forward {
            (index..self.items.len()).find(selectable)
        } else {
            (0..=index).rev().find(selectable)
        };
        let behind = || {
            if forward {
                (0..index).rev().find(selectable)
            } else {
                (index..self.items.len()).find(selectable)
            }
        };
        ahead.or_else(behind).unwrap_or(index)
    }

    fn select(&mut self, index: usize, viewport_rows: usize) {
        self.selected = index;
        let vp = viewport_rows.max(1);
        if self.selected < self.scroll_top {
            self.scroll_top = self.selected;
        } else if self.selected >= self.scroll_top + vp {
            self.scroll_top = self.selected + 1 - vp;
        }
    }

    pub fn render(
        &self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: &ChromePainter<'_>,
        focused: bool,
    ) {
        if rect.is_empty() {
            return;
        }
        let palette = painter.palette();
        let base = if self.menu {
            palette.menu_text
        } else {
            palette.dialog_list
        };
        fill_rect(grid, rect, ' ', base.fg, base.bg, 0);
        let has_sb =
            self.items.len() > usize::from(rect.height) && rect.height >= 3 && rect.width > 2;
        let text_w = if has_sb { rect.width - 1 } else { rect.width };

        for row_off in 0..rect.height {
            let idx = self.scroll_top + usize::from(row_off);
            let Some(item) = self.items.get(idx) else {
                break;
            };
            let y = rect.y + row_off;
            if self.separators.contains(&idx) {
                let line = Rect::new(rect.x.saturating_sub(1), y, rect.width + 2, 1);
                painter.draw_outer_separator(grid, line, y, palette.menu_box);
                let title = format!(" {item} ");
                let width = u16::try_from(title.chars().count()).unwrap_or(u16::MAX);
                if !item.is_empty() && width < rect.width {
                    let x = rect.x + (rect.width - width) / 2;
                    let colors = palette.menu_title;
                    put_str_clipped(grid, rect, x, y, &title, colors.fg, colors.bg, 0);
                }
                continue;
            }
            let is_sel = idx == self.selected;
            let row_rect = Rect::new(rect.x, y, text_w, 1);
            if self.menu {
                let (colors, highlight) = if self.disabled {
                    (palette.menu_text_disabled, palette.menu_text_disabled)
                } else if is_sel {
                    (palette.menu_text_selected, palette.menu_highlight_selected)
                } else {
                    (palette.menu_text, palette.menu_highlight)
                };
                fill_rect(grid, row_rect, ' ', colors.fg, colors.bg, 0);
                if self.row_text == RowText::Hotkeys {
                    draw_hotkey_text(grid, row_rect, rect.x, y, item, colors, highlight);
                    painter.connect_text_lines(grid, row_rect);
                } else {
                    let shown = self.row_text.fit(item, text_w.saturating_sub(2));
                    let x = rect.x + 1;
                    put_str_clipped(grid, row_rect, x, y, &shown, colors.fg, colors.bg, 0);
                }
                continue;
            }
            let colors = if is_sel && focused {
                palette.dialog_list_selected
            } else if is_sel {
                palette.dialog_list_unfocused
            } else {
                palette.dialog_list
            };
            fill_rect(grid, row_rect, ' ', colors.fg, colors.bg, 0);
            put_str_clipped(grid, row_rect, rect.x, y, item, colors.fg, colors.bg, 0);
            painter.connect_text_lines(grid, row_rect);
        }
        if self.menu {
            join_menu_dividers(grid, rect, painter);
        }

        if has_sb {
            painter.draw_vscrollbar(
                grid,
                rect.right() - 1,
                rect.y,
                rect.height,
                self.selected,
                self.items.len(),
                palette.panel_scrollbar,
            );
        }
    }
}

/// Joins the column dividers of menu rows to the separators and the frame around them.
fn join_menu_dividers(grid: &mut CellGrid, rect: Rect, painter: &ChromePainter<'_>) {
    for y in rect.y..rect.bottom().min(grid.rows()) {
        for x in rect.x..rect.right().min(grid.cols()) {
            let index = usize::from(y) * usize::from(grid.cols()) + usize::from(x);
            if grid.cells()[index].codepoint != CustomGlyph::InnerVert as u32 {
                continue;
            }
            if let Some(above) = y.checked_sub(1) {
                painter.join_divider(
                    grid,
                    x,
                    above,
                    CustomGlyph::OuterTop,
                    CustomGlyph::OuterTeeTop,
                );
                painter.join_divider(
                    grid,
                    x,
                    above,
                    CustomGlyph::InnerHoriz,
                    CustomGlyph::InnerTeeTop,
                );
            }
            let below = index + 2 * usize::from(grid.cols());
            let continues = y + 2 < rect.bottom()
                && grid
                    .cells()
                    .get(below)
                    .is_some_and(|cell| cell.codepoint == CustomGlyph::InnerVert as u32);
            let tee = if continues {
                CustomGlyph::InnerCross
            } else {
                CustomGlyph::InnerTeeBottom
            };
            painter.join_divider(grid, x, y + 1, CustomGlyph::InnerHoriz, tee);
            painter.join_divider(
                grid,
                x,
                y + 1,
                CustomGlyph::OuterBottom,
                CustomGlyph::OuterTeeBottom,
            );
        }
    }
}

/// How a menu list draws its rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RowText {
    /// `&` marks the hotkey and `&&` draws a literal ampersand.
    #[default]
    Hotkeys,
    /// Literal text, cut at the end.
    Command,
    /// Literal path, shown under `~` and cut at the start.
    Path { home: String },
}

impl RowText {
    /// The text that stands for `row` in `width` cells.
    #[must_use]
    pub fn fit(&self, row: &str, width: u16) -> String {
        match self {
            Self::Hotkeys => row.replace("&&", "\0").replace('&', "").replace('\0', "&"),
            Self::Command => shorten_end(&row.replace(char::is_control, " "), width),
            Self::Path { home } => fit_path(&row.replace(char::is_control, " "), home, width),
        }
    }
}

/// Cells a drawn button takes besides its label.
const BUTTON_PADDING: u16 = 6;

/// A button label behind the keys that press it.
/// Without `shown` blanks stand in for the keys, so that the button keeps its width.
pub(crate) fn keyed_label(keys: &str, label: &str, shown: bool) -> String {
    if shown {
        return format!("{keys}{label}");
    }
    let left = keys.len() / 2;
    let right = keys.len() - left;
    format!("{:left$}{label}{:right$}", "", "")
}

/// The width of a drawn button with an `&` hotkey label.
pub(crate) fn button_width(label: &str, compact: bool) -> u16 {
    let padding = if compact {
        BUTTON_PADDING - 2
    } else {
        BUTTON_PADDING
    };
    str_display_width(&RowText::Hotkeys.fit(label, 0)) + padding
}

/// Picks compact buttons and the gap for a row of `count` buttons in `room` cells, where `total`
/// gives their summed width. Buttons shrink before they touch; `None` when nothing fits.
pub(crate) fn button_spacing(
    room: u16,
    count: usize,
    total: impl Fn(bool) -> u16,
) -> Option<(bool, u16)> {
    let gaps = u16::try_from(count.saturating_sub(1)).unwrap_or(0);
    [(false, 2), (false, 1), (true, 1), (true, 0)]
        .into_iter()
        .find(|&(compact, gap)| total(compact) + gap * gaps <= room)
}

/// Push button control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    pub is_default: bool,
    pub is_cancel: bool,
    pub disabled: bool,
}

impl Button {
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            is_default: false,
            is_cancel: false,
            disabled: false,
        }
    }

    #[must_use]
    pub const fn default_button(mut self) -> Self {
        self.is_default = true;
        self
    }

    #[must_use]
    pub const fn cancel_button(mut self) -> Self {
        self.is_cancel = true;
        self
    }

    /// The label with its key hints; `enter` tells whether Enter presses this button now.
    /// Square brackets mark what Enter does, parentheses a key that has to be pressed.
    #[must_use]
    pub fn caption(&self, enter: bool) -> String {
        let label = &self.label;
        match (self.is_default, self.is_cancel) {
            (true, true) if enter => format!("[Enter/Esc] {label}"),
            (true, true) => keyed_label("Enter/", &format!("(Esc) {label}"), false),
            (true, false) => keyed_label("[Enter] ", label, enter),
            (false, true) => format!("(Esc) {label}"),
            (false, false) => label.clone(),
        }
    }

    /// The drawn width, the same whether or not Enter presses the button.
    #[must_use]
    pub fn width(&self, compact: bool) -> u16 {
        button_width(&self.caption(true), compact)
    }

    /// Draws the button; `enter` tells whether Enter presses it now.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        grid: &mut CellGrid,
        x: u16,
        y: u16,
        painter: &ChromePainter<'_>,
        focused: bool,
        enter: bool,
        compact: bool,
    ) -> u16 {
        painter.draw_button(
            grid,
            x,
            y,
            &self.caption(enter),
            ButtonVisualState {
                focused,
                is_default: self.is_default,
                disabled: self.disabled,
                compact,
                on_border: false,
            },
            painter.palette().dialog_box.bg,
        )
    }
}

/// Uniform declarative widget union hosted inside `DialogHost`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetKind {
    Label(String),
    Separator,
    TextInput(TextInput),
    Checkbox(Checkbox),
    RadioGroup(RadioGroup),
    ComboBox(ComboBox),
    ListBox(ListBox),
    Table(PreviewTable),
    Button(Button),
}

/// Positioned widget entry inside a declarative dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogWidget {
    pub id: WidgetId,
    pub rect: Rect,
    pub kind: WidgetKind,
}

impl DialogWidget {
    #[must_use]
    pub fn is_focusable(&self) -> bool {
        match &self.kind {
            WidgetKind::Label(_) | WidgetKind::Separator => false,
            WidgetKind::TextInput(t) => !t.disabled,
            WidgetKind::Checkbox(c) => !c.disabled,
            WidgetKind::RadioGroup(r) => !r.disabled && !r.options.is_empty(),
            WidgetKind::ComboBox(c) => !c.disabled,
            WidgetKind::ListBox(l) => !l.disabled,
            WidgetKind::Table(t) => !t.rows.is_empty(),
            WidgetKind::Button(b) => !b.disabled,
        }
    }

    #[must_use]
    pub fn hotkey(&self) -> Option<char> {
        match &self.kind {
            WidgetKind::Checkbox(c) => extract_hotkey(&c.label),
            WidgetKind::Button(b) => extract_hotkey(&b.label),
            _ => None,
        }
    }
}

pub(crate) fn char_to_byte_index(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

pub(crate) fn input_viewport<'a>(
    text: &'a str,
    cursor: usize,
    offset: &mut usize,
    width: u16,
) -> (&'a str, u16) {
    *offset = (*offset).min(cursor);
    let mut start = char_to_byte_index(text, *offset);
    let end = char_to_byte_index(text, cursor);
    let prefix = &text[start..end];
    let mut col: usize = prefix
        .chars()
        .map(|ch| usize::from(char_display_width(ch)))
        .sum();
    for ch in prefix.chars() {
        if col < usize::from(width) {
            break;
        }
        start += ch.len_utf8();
        *offset += 1;
        col -= usize::from(char_display_width(ch));
    }
    (
        &text[start..],
        u16::try_from(col).expect("cursor fits the field"),
    )
}

#[inline]
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Computes the previous macOS word boundary (character index) before `cursor` (`Option+Left` / `Option+Backspace`).
pub(crate) fn prev_word_boundary(text: &str, cursor: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut idx = cursor.min(chars.len());
    while idx > 0 && !is_word_char(chars[idx - 1]) {
        idx -= 1;
    }
    while idx > 0 && is_word_char(chars[idx - 1]) {
        idx -= 1;
    }
    idx
}

/// Computes the next macOS word boundary (character index) after `cursor` (`Option+Right`).
pub(crate) fn next_word_boundary(text: &str, cursor: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut idx = cursor.min(len);
    while idx < len && !is_word_char(chars[idx]) {
        idx += 1;
    }
    while idx < len && is_word_char(chars[idx]) {
        idx += 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use f9_contracts::Modifiers;

    use super::*;

    #[test]
    fn text_input_supports_ime_history_and_autocomplete() {
        let mut input = TextInput::new("")
            .with_history(vec!["/Users/alice".to_owned(), "/tmp/build".to_owned()])
            .with_completions(vec!["/Users/alice/Projects/f9".to_owned()]);

        // History Up recalls most recent item.
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Up,
            modifiers: Modifiers::NONE,
        }));
        assert_eq!(input.value, "/tmp/build");

        // Clear and type prefix + IME UTF-8 text.
        input.value.clear();
        input.cursor = 0;
        assert!(input.handle_input(&InputEvent::Text("/Users/alice/P".to_owned())));
        assert_eq!(input.best_completion(), Some("/Users/alice/Projects/f9"));

        // Right arrow at end accepts autocomplete suggestion.
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Right,
            modifiers: Modifiers::NONE,
        }));
        assert_eq!(input.value, "/Users/alice/Projects/f9");

        // IME multi-byte composition inserts cleanly at cursor.
        input.insert_str("日本語");
        assert!(input.value.ends_with("日本語"));

        let palette = crate::chrome::ThemePalette::classic_default();
        let painter = ChromePainter::new(&palette);
        let rect = Rect::new(0, 0, 5, 1);
        let mut grid = CellGrid::new(5, 1);
        assert_eq!(input.render(&mut grid, rect, &painter, true), Some((4, 0)));
        assert_eq!(crate::buffer::extract_plain_text(&grid, rect), "本語");
        assert_eq!(input.render(&mut grid, rect, &painter, false), None);
    }

    #[test]
    fn text_input_supports_macos_selection_word_editing_and_undo_redo() {
        let mut input = TextInput::new("alpha beta gamma");
        let cmd = Modifiers {
            command: true,
            ..Modifiers::NONE
        };
        let cmd_shift = Modifiers {
            command: true,
            shift: true,
            ..Modifiers::NONE
        };
        let opt = Modifiers {
            option: true,
            ..Modifiers::NONE
        };

        // Option+Left moves back by words; Option+Backspace deletes previous word.
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Left,
            modifiers: opt,
        }));
        assert_eq!(input.cursor, 11); // before "gamma"
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Backspace,
            modifiers: opt,
        }));
        assert_eq!(input.value, "alpha gamma");

        // Cmd+Z undoes word delete; Cmd+Shift+Z redoes it.
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Char('z'),
            modifiers: cmd,
        }));
        assert_eq!(input.value, "alpha beta gamma");
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Char('z'),
            modifiers: cmd_shift,
        }));
        assert_eq!(input.value, "alpha gamma");
        assert!(input.undo());
        assert_eq!(input.value, "alpha beta gamma");

        // Cmd+Left -> start, Option+Right -> end of "alpha", Cmd+Shift+Right -> selects " beta gamma".
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Left,
            modifiers: cmd,
        }));
        assert_eq!(input.cursor, 0);
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Right,
            modifiers: opt,
        }));
        assert_eq!(input.cursor, 5);
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Right,
            modifiers: cmd_shift,
        }));
        assert_eq!(input.selected_text(), Some(" beta gamma"));

        // Cutting selection leaves "alpha", and Cmd+A selects all.
        assert_eq!(input.cut_selection_or_all().as_deref(), Some(" beta gamma"));
        assert_eq!(input.value, "alpha");
        assert!(input.handle_input(&InputEvent::Key {
            code: KeyCode::Char('a'),
            modifiers: cmd,
        }));
        assert_eq!(input.selected_text(), Some("alpha"));
        input.insert_str("replaced");
        assert_eq!(input.value, "replaced");

        let mut secret = TextInput::new("hunter2").masked();
        assert_eq!(secret.copy_selection_or_all(), "");
        assert_eq!(secret.cut_selection_or_all(), None);
        assert_eq!(secret.value, "hunter2");
    }

    #[test]
    fn checkbox_radio_and_combobox_interactions() {
        let mut cb = Checkbox::new("&Preserve xattrs", false);
        cb.toggle();
        assert!(cb.is_checked());

        let mut rg = RadioGroup::new(vec!["Overwrite".to_owned(), "Skip".to_owned()], 0);
        rg.select_next();
        assert_eq!(rg.selected, 1);

        let mut combo = ComboBox::new(vec!["NU8".to_owned(), "F9 Classic".to_owned()], 0);
        assert!(combo.handle_input(&InputEvent::Key {
            code: KeyCode::Char(' '),
            modifiers: Modifiers::NONE,
        }));
        assert!(combo.expanded);
        assert!(combo.handle_input(&InputEvent::Key {
            code: KeyCode::Down,
            modifiers: Modifiers::NONE,
        }));
        assert_eq!(combo.selected_text(), "F9 Classic");
    }

    #[test]
    fn list_lines_are_procedural_and_join_menu_separators() {
        for procedural in [true, false] {
            let mut palette = crate::chrome::ThemePalette::nu8_default();
            palette.chrome.procedural_box_drawing = procedural;
            let painter = ChromePainter::new(&palette);
            let mut grid = CellGrid::new(12, 5);
            painter.draw_outer_box(
                &mut grid,
                Rect::new(0, 0, 12, 5),
                palette.menu_box,
                palette.menu_title,
                None,
                false,
            );
            let rows = ["a │ b", "", "c │ d"].map(str::to_owned).to_vec();
            let list = Rect::new(1, 1, 10, 3);
            ListBox::menu(rows, BTreeSet::from([1])).render(&mut grid, list, &painter, true);
            let glyphs: Vec<u32> = (0..5).map(|y| grid.cells()[y * 12 + 3].codepoint).collect();
            let framed = |glyph: CustomGlyph| {
                if procedural {
                    glyph as u32
                } else {
                    CustomGlyph::fallback_char(glyph as u32) as u32
                }
            };
            assert_eq!(
                glyphs,
                [
                    framed(CustomGlyph::OuterTeeTop),
                    CustomGlyph::InnerVert as u32,
                    CustomGlyph::InnerCross as u32,
                    CustomGlyph::InnerVert as u32,
                    framed(CustomGlyph::OuterTeeBottom),
                ]
            );

            let tree = vec!["├── src".to_owned(), "│   └── f9".to_owned()];
            ListBox::new(tree).render(&mut grid, list, &painter, true);
            for (x, y, glyph) in [
                (1, 1, CustomGlyph::InnerTeeLeft),
                (2, 1, CustomGlyph::InnerHoriz),
                (1, 2, CustomGlyph::InnerVert),
                (5, 2, CustomGlyph::InnerBottomLeft),
            ] {
                assert_eq!(grid.cells()[y * 12 + x].codepoint, glyph as u32);
            }
        }
    }
}
