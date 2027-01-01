//! Side-by-side `DiffView` (`Ctrl+D` / `Ctrl+Shift+D`) rendering aligned diff rows,
//! hunk markers, and directional merge controls (`Left -> Right`, `Right -> Left`, `Save`).

use std::ops::Range;

use f9_contracts::{CellGrid, InputEvent, KeyCode, RgbColor, SyntaxRole, SyntaxSpan};

use crate::buffer::{Rect, char_display_width, fill_rect, put_str_clipped, str_display_width};
use crate::chrome::{ChromePainter, ColorPair, readable};
use crate::doc_view::SyntaxPalette;
use crate::keybar::{FUNCTION_KEYS, KeybarLayer};
use crate::navigation::ListNavigation;
use crate::overlays::end_of;

/// Visual highlight tone for one side-by-side diff row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineTone {
    Equal,
    Delete,
    Insert,
    Replace,
}

/// Aligned left/right row passed into [`DiffViewState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffViewRow {
    pub tone: DiffLineTone,
    pub hunk_index: Option<usize>,
    pub left_line: Option<usize>,
    pub left_text: String,
    pub right_line: Option<usize>,
    pub right_text: String,
    /// Byte ranges of `left_text` that differ from `right_text` in a changed line.
    pub left_changes: Vec<Range<usize>>,
    pub right_changes: Vec<Range<usize>>,
}

/// Action returned by [`DiffViewState::handle_input`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffViewAction {
    None,
    Close,
    MergeLeftToRight(usize),
    MergeRightToLeft(usize),
    SaveMerged,
}

pub(crate) enum DiffFunction {
    Action(DiffViewAction),
    Jump(bool),
}

/// Interactive state for side-by-side file comparison (`Ctrl+D`).
#[derive(Debug, Clone, Default)]
pub struct DiffViewState {
    pub left_title: String,
    pub right_title: String,
    pub left_modified: bool,
    pub right_modified: bool,
    pub rows: Vec<DiffViewRow>,
    pub hunk_count: usize,
    pub current_hunk: usize,
    pub scroll_top: usize,
    pub cursor_row: usize,
    pub show_title_bar: bool,
    pub show_key_bar: bool,
    pub tab_width: u8,
    pub syntax_palette: SyntaxPalette,
    /// Highlight spans of each left and right file line, relative to the line start.
    pub left_syntax: Vec<Vec<SyntaxSpan>>,
    pub right_syntax: Vec<Vec<SyntaxSpan>>,
}

impl DiffViewState {
    #[must_use]
    pub fn new(
        left_title: impl Into<String>,
        right_title: impl Into<String>,
        rows: Vec<DiffViewRow>,
        hunk_count: usize,
    ) -> Self {
        Self {
            left_title: left_title.into(),
            right_title: right_title.into(),
            left_modified: false,
            right_modified: false,
            rows,
            hunk_count,
            current_hunk: 0,
            scroll_top: 0,
            cursor_row: 0,
            show_title_bar: true,
            show_key_bar: true,
            tab_width: 4,
            syntax_palette: SyntaxPalette::default(),
            left_syntax: Vec::new(),
            right_syntax: Vec::new(),
        }
    }

    pub fn handle_input(&mut self, event: &InputEvent, viewport_rows: usize) -> DiffViewAction {
        let InputEvent::Key { code, modifiers } = *event else {
            return DiffViewAction::None;
        };
        let vp = viewport_rows.max(1);
        let max_row = self.rows.len().saturating_sub(1);
        if let KeyCode::Function(key) = code {
            if modifiers.command {
                return DiffViewAction::None;
            }
            return match self.function_binding(KeybarLayer::from_modifiers(modifiers), key) {
                Some((_, DiffFunction::Action(action))) => action,
                Some((_, DiffFunction::Jump(forward))) => {
                    self.jump_hunk(forward, vp);
                    DiffViewAction::None
                }
                None => DiffViewAction::None,
            };
        }
        if let Some(navigation) = ListNavigation::from_key(code) {
            self.cursor_row = navigation.target(self.cursor_row, self.rows.len(), vp);
            self.sync_scroll(vp);
            return DiffViewAction::None;
        }

        match code {
            KeyCode::Escape => DiffViewAction::Close,
            KeyCode::Right if modifiers.control && self.hunk_count > 0 => {
                DiffViewAction::MergeLeftToRight(self.current_hunk)
            }
            KeyCode::Left if modifiers.control && self.hunk_count > 0 => {
                DiffViewAction::MergeRightToLeft(self.current_hunk)
            }
            KeyCode::Down if modifiers.option => {
                self.jump_hunk(true, vp);
                DiffViewAction::None
            }
            KeyCode::Up if modifiers.option => {
                self.jump_hunk(false, vp);
                DiffViewAction::None
            }
            KeyCode::Char('n' | 'N') => {
                self.jump_hunk(true, vp);
                DiffViewAction::None
            }
            KeyCode::Char('p' | 'P') => {
                self.jump_hunk(false, vp);
                DiffViewAction::None
            }
            KeyCode::Down => {
                self.cursor_row = (self.cursor_row + 1).min(max_row);
                self.sync_scroll(vp);
                DiffViewAction::None
            }
            KeyCode::Up => {
                self.cursor_row = self.cursor_row.saturating_sub(1);
                self.sync_scroll(vp);
                DiffViewAction::None
            }
            _ => DiffViewAction::None,
        }
    }

    pub(crate) fn function_binding(
        &self,
        layer: KeybarLayer,
        key: u8,
    ) -> Option<(&'static str, DiffFunction)> {
        use DiffFunction::{Action, Jump};
        Some(match (layer, key) {
            (KeybarLayer::Normal, 2) => ("Save", Action(DiffViewAction::SaveMerged)),
            (KeybarLayer::Normal, 3) if self.hunk_count > 0 => ("Next", Jump(true)),
            (KeybarLayer::Normal, 4) if self.hunk_count > 0 => ("Prev", Jump(false)),
            (KeybarLayer::Normal, 5) if self.hunk_count > 0 => (
                "L→R",
                Action(DiffViewAction::MergeLeftToRight(self.current_hunk)),
            ),
            (KeybarLayer::Normal, 6) if self.hunk_count > 0 => (
                "R→L",
                Action(DiffViewAction::MergeRightToLeft(self.current_hunk)),
            ),
            (KeybarLayer::Normal, 10) => ("Quit", Action(DiffViewAction::Close)),
            _ => return None,
        })
    }

    fn jump_hunk(&mut self, forward: bool, viewport_rows: usize) {
        if self.hunk_count == 0 {
            return;
        }
        self.current_hunk = if forward {
            (self.current_hunk + 1) % self.hunk_count
        } else {
            (self.current_hunk + self.hunk_count - 1) % self.hunk_count
        };
        if let Some(pos) = self
            .rows
            .iter()
            .position(|r| r.hunk_index == Some(self.current_hunk))
        {
            self.cursor_row = pos;
            self.sync_scroll(viewport_rows);
        }
    }

    fn sync_scroll(&mut self, viewport_rows: usize) {
        if self.cursor_row < self.scroll_top {
            self.scroll_top = self.cursor_row;
        } else if self.cursor_row >= self.scroll_top + viewport_rows {
            self.scroll_top = self.cursor_row + 1 - viewport_rows;
        }
        if let Some(h) = self.rows.get(self.cursor_row).and_then(|r| r.hunk_index) {
            self.current_hunk = h;
        }
    }

    fn draw_line(&self, grid: &mut CellGrid, rect: Rect, line: &DiffLine<'_>) {
        let tab = u16::from(self.tab_width.max(1));
        let mut column = 0_u16;
        for (byte, ch) in line.text.char_indices() {
            let width = if ch == '\t' {
                tab - column % tab
            } else {
                char_display_width(ch)
            };
            if column >= rect.width {
                break;
            }
            let bg = if line.changes.iter().any(|range| range.contains(&byte)) {
                line.changed_bg
            } else {
                line.bg
            };
            let role = line
                .spans
                .iter()
                .rfind(|span| (span.start_byte..span.end_byte).contains(&byte))
                .map_or(SyntaxRole::Plain, |span| span.role);
            let fg = if role == SyntaxRole::Plain {
                line.plain
            } else {
                self.syntax_palette.color_for(role)
            };
            let fg = readable(fg, bg);
            let x = rect.x + column;
            if ch.is_control() {
                let blank = Rect::new(x, rect.y, width.min(rect.width - column), 1);
                fill_rect(grid, blank, ' ', fg, bg, 0);
            } else {
                let mut buffer = [0; 4];
                let glyph = ch.encode_utf8(&mut buffer);
                put_str_clipped(grid, rect, x, rect.y, glyph, fg, bg, 0);
            }
            column = column.saturating_add(width);
        }
    }

    /// Renders the full-screen side-by-side diff view with status header and keybar.
    #[allow(clippy::too_many_lines)]
    pub fn render(&self, grid: &mut CellGrid, bounds: Rect, painter: &ChromePainter<'_>) {
        let labels = std::array::from_fn(|index| {
            let layer = KeybarLayer::Normal;
            let key = u8::try_from(index + 1).expect("function key fits u8");
            layer
                .global_label(key)
                .or_else(|| self.function_binding(layer, key).map(|(label, _)| label))
                .unwrap_or("")
        });
        self.render_with_keybar(grid, bounds, painter, labels);
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn render_with_keybar(
        &self,
        grid: &mut CellGrid,
        bounds: Rect,
        painter: &ChromePainter<'_>,
        labels: [&str; FUNCTION_KEYS],
    ) {
        if bounds.width < 24 || bounds.height < 5 {
            return;
        }
        let palette = painter.palette();
        let mid = bounds.x + bounds.width / 2;
        let title_h = u16::from(self.show_title_bar);
        let keybar_h = u16::from(self.show_key_bar);

        // Top header bar
        if self.show_title_bar {
            let hdr = Rect::new(bounds.x, bounds.y, bounds.width, 1);
            fill_rect(
                grid,
                hdr,
                ' ',
                palette.panel_title_selected.fg,
                palette.panel_title_selected.bg,
                0,
            );
            let hunks = match self.hunk_count {
                0 => "no changes".to_owned(),
                count => format!("change {} of {count}", self.current_hunk + 1),
            };
            let mark = |modified: bool| if modified { " *" } else { "" };
            let (left_mark, right_mark) = (mark(self.left_modified), mark(self.right_modified));
            let fixed = format!(" Diff: {left_mark}  ↔  {right_mark}   ({hunks}) ");
            let room = bounds.width.saturating_sub(str_display_width(&fixed));
            let left_width = str_display_width(&self.left_title);
            let right_width = str_display_width(&self.right_title);
            // The shorter title leaves the rest of the room to the longer one.
            let left_room = (room / 2).max(room.saturating_sub(right_width));
            let left = end_of(&self.left_title, usize::from(left_room));
            let right_room = room.saturating_sub(left_width.min(left_room));
            let right = end_of(&self.right_title, usize::from(right_room));
            let status = format!(" Diff: {left}{left_mark}  ↔  {right}{right_mark}   ({hunks})");
            put_str_clipped(
                grid,
                hdr,
                bounds.x,
                bounds.y,
                &status,
                palette.panel_title_selected.fg,
                palette.panel_title_selected.bg,
                0,
            );
        }

        let body_y = bounds.y + title_h;
        let body_h = bounds.height.saturating_sub(title_h + keybar_h);
        let left_w = mid.saturating_sub(bounds.x);
        let right_w = bounds.right().saturating_sub(mid + 1);
        let text = palette.editor.text;
        let number_fg = palette.editor.line_number.fg;
        let tones = palette.diff;

        fill_rect(
            grid,
            Rect::new(bounds.x, body_y, bounds.width, body_h),
            ' ',
            text.fg,
            text.bg,
            0,
        );

        let divider = ColorPair::new(palette.panel_box.fg, text.bg);
        painter.draw_divider(grid, mid, body_y, body_h, divider);
        for row_off in 0..body_h {
            let idx = self.scroll_top + usize::from(row_off);
            let y = body_y + row_off;
            let Some(row) = self.rows.get(idx) else {
                continue;
            };
            let (left_bg, right_bg) = match row.tone {
                DiffLineTone::Equal => (text.bg, text.bg),
                DiffLineTone::Delete => (tones.removed, text.bg),
                DiffLineTone::Insert => (text.bg, tones.added),
                DiffLineTone::Replace => (tones.changed, tones.changed),
            };
            let sides = [
                (
                    Rect::new(bounds.x, y, left_w, 1),
                    row.left_line,
                    &row.left_text,
                    &row.left_changes,
                    &self.left_syntax,
                    left_bg,
                ),
                (
                    Rect::new(mid + 1, y, right_w, 1),
                    row.right_line,
                    &row.right_text,
                    &row.right_changes,
                    &self.right_syntax,
                    right_bg,
                ),
            ];
            for (rect, number, line, changes, syntax, bg) in sides {
                fill_rect(grid, rect, ' ', text.fg, bg, 0);
                let Some(number) = number else {
                    continue;
                };
                let label = format!("{:>4} ", number + 1);
                let fg = readable(number_fg, bg);
                let x = put_str_clipped(grid, rect, rect.x, y, &label, fg, bg, 0);
                let line = DiffLine {
                    text: line,
                    spans: syntax.get(number).map_or(&[][..], Vec::as_slice),
                    changes,
                    plain: text.fg,
                    bg,
                    changed_bg: tones.changed_inline,
                };
                self.draw_line(grid, Rect::new(x, y, rect.right() - x, 1), &line);
            }
        }

        if self.show_key_bar {
            painter.draw_keybar(grid, bounds.bottom() - 1, labels);
        }
    }
}

struct DiffLine<'a> {
    text: &'a str,
    spans: &'a [SyntaxSpan],
    changes: &'a [Range<usize>],
    plain: RgbColor,
    bg: RgbColor,
    changed_bg: RgbColor,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::extract_plain_text;
    use crate::chrome::ThemePalette;

    #[test]
    fn renders_diff_and_dispatches_directional_merge_actions() {
        let rows = vec![
            DiffViewRow {
                tone: DiffLineTone::Equal,
                hunk_index: None,
                left_line: Some(0),
                left_text: "same".to_owned(),
                right_line: Some(0),
                right_text: "same".to_owned(),
                left_changes: Vec::new(),
                right_changes: Vec::new(),
            },
            DiffViewRow {
                tone: DiffLineTone::Replace,
                hunk_index: Some(0),
                left_line: Some(1),
                left_text: "old_val".to_owned(),
                right_line: Some(1),
                right_text: "\tnew_val".to_owned(),
                left_changes: std::iter::once(0..3).collect(),
                right_changes: std::iter::once(1..4).collect(),
            },
        ];
        let mut view = DiffViewState::new("left.rs", "right.rs", rows, 1);
        let palette = ThemePalette::nu8_default();
        let painter = ChromePainter::new(&palette);
        let mut grid = CellGrid::new(80, 10);
        view.render(&mut grid, Rect::new(0, 0, 80, 10), &painter);
        let text = extract_plain_text(&grid, Rect::new(0, 0, 80, 10));
        assert!(text.contains("left.rs") && text.contains("old_val") && text.contains("new_val"));
        let cell = |col: usize| grid.cells()[2 * 80 + col];
        let bg = |col: usize| cell(col).bg;
        assert_eq!(
            cell(40).codepoint,
            f9_contracts::CustomGlyph::InnerVert as u32
        );
        let right = 40 + 1 + 5;
        assert_eq!(bg(right + 4), palette.diff.changed_inline);
        assert_eq!(bg(right + 7), palette.diff.changed);
        assert_eq!(bg(right), palette.diff.changed);
        assert_eq!(
            cell(right + 4).codepoint,
            u32::from('n'),
            "tab expands to the tab width"
        );
        assert!(
            readable(palette.diff.added, palette.diff.added).contrast(palette.diff.added) >= 4.5
        );

        for (code, expected) in [(KeyCode::End, 1), (KeyCode::Home, 0)] {
            let event = InputEvent::Key {
                code,
                modifiers: f9_contracts::Modifiers::NONE,
            };
            assert_eq!(view.handle_input(&event, 1), DiffViewAction::None);
            assert_eq!(view.cursor_row, expected);
            assert_eq!(view.scroll_top, expected);
        }

        let merge = view.handle_input(
            &InputEvent::Key {
                code: KeyCode::Function(5),
                modifiers: f9_contracts::Modifiers::NONE,
            },
            8,
        );
        assert_eq!(merge, DiffViewAction::MergeLeftToRight(0));
    }
}
