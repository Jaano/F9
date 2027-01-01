//! The Batch Rename dialog and its two-column preview table.

use f9_contracts::{CellGrid, CustomGlyph, InputEvent, KeyCode};

use crate::buffer::{Rect, fill_rect, put_str_clipped};
use crate::chrome::ChromePainter;
use crate::dialog::{Dialog, DialogKind};
use crate::navigation::ListNavigation;
use crate::overlays::end_of;
use crate::widgets::{Button, TextInput, WidgetId, WidgetKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewMark {
    Changed,
    /// Shown dimmed, with a note when there is one.
    Kept(&'static str),
    /// Shown in warning colours with its note.
    Problem(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRow {
    pub current: String,
    pub new: String,
    pub mark: PreviewMark,
}

/// A scrolling "current name → new name" list under a line that says what is wrong.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewTable {
    pub rows: Vec<PreviewRow>,
    pub problem: Option<String>,
    /// What the rows were built from, so that they are rebuilt only when it changes.
    pub source: Option<(String, String)>,
    pub selected: usize,
    scroll_top: usize,
}

/// Rows of the table above the first name.
const HEADING_ROWS: u16 = 3;

impl PreviewTable {
    fn visible(rect: Rect) -> usize {
        usize::from(rect.height.saturating_sub(HEADING_ROWS)).max(1)
    }

    fn select(&mut self, row: usize, rect: Rect) {
        self.selected = row.min(self.rows.len().saturating_sub(1));
        let visible = Self::visible(rect);
        self.scroll_top = self
            .scroll_top
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(visible));
    }

    /// Scrolls for `event`. Arrows and Home and End apply only while the table has focus.
    pub(crate) fn handle_input(&mut self, event: &InputEvent, rect: Rect, focused: bool) -> bool {
        let row = match *event {
            InputEvent::Scroll { delta_y, .. } if delta_y != 0 => {
                let step = if delta_y > 0 { -3 } else { 3 };
                self.selected.saturating_add_signed(step)
            }
            InputEvent::Key {
                code: KeyCode::Up, ..
            } if focused => self.selected.saturating_sub(1),
            InputEvent::Key {
                code: KeyCode::Down,
                ..
            } if focused => self.selected + 1,
            _ => match ListNavigation::from_event(event) {
                Some(navigation) if focused || !navigation.is_boundary() => {
                    navigation.target(self.selected, self.rows.len(), Self::visible(rect))
                }
                _ => return false,
            },
        };
        self.select(row, rect);
        true
    }

    pub(crate) fn click(&mut self, line: u16, rect: Rect) {
        if line >= HEADING_ROWS {
            self.select(self.scroll_top + usize::from(line - HEADING_ROWS), rect);
        }
    }

    pub(crate) fn render(
        &mut self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: &ChromePainter<'_>,
        focused: bool,
    ) {
        if rect.height <= HEADING_ROWS || rect.width < 16 {
            return;
        }
        self.select(self.selected, rect);
        let palette = painter.palette();
        let warning = palette.for_warning();
        let base = palette.dialog_text;
        fill_rect(grid, rect, ' ', base.fg, base.bg, 0);
        let left = (rect.width - 3) / 2;
        let right_x = rect.x + left + 3;
        let right = rect.right().saturating_sub(right_x + 1);
        let line = |grid: &mut CellGrid,
                    x: u16,
                    y: u16,
                    width: u16,
                    text: &str,
                    colors: crate::chrome::ColorPair| {
            let shown = end_of(text, usize::from(width));
            put_str_clipped(
                grid,
                Rect::new(x, y, width, 1),
                x,
                y,
                &shown,
                colors.fg,
                colors.bg,
                0,
            );
        };

        if let Some(problem) = &self.problem {
            let colors = warning.dialog_text;
            fill_rect(
                grid,
                Rect::new(rect.x, rect.y, rect.width, 1),
                ' ',
                colors.fg,
                colors.bg,
                0,
            );
            put_str_clipped(
                grid,
                Rect::new(rect.x, rect.y, rect.width, 1),
                rect.x,
                rect.y,
                &format!("! {problem}"),
                colors.fg,
                colors.bg,
                0,
            );
        }
        line(grid, rect.x, rect.y + 1, left, "Current name", base);
        line(grid, right_x, rect.y + 1, right, "New name", base);
        let divider_x = rect.x + left + 1;
        for x in rect.x..rect.right() {
            let (glyph, use_pua) = if x == divider_x {
                (CustomGlyph::InnerCross, true)
            } else {
                (
                    CustomGlyph::InnerHoriz,
                    palette.chrome.procedural_box_drawing,
                )
            };
            painter.put_chrome_glyph(grid, x, rect.y + 2, glyph, base, 0, use_pua);
        }
        painter.draw_divider(grid, divider_x, rect.y + 1, 1, base);

        let visible = Self::visible(rect);
        for (offset, y) in (rect.y + HEADING_ROWS..rect.bottom()).enumerate() {
            let at = self.scroll_top + offset;
            let Some(row) = self.rows.get(at) else {
                painter.draw_divider(grid, divider_x, y, 1, base);
                continue;
            };
            let selected = focused && at == self.selected;
            let (mut colors, note) = match row.mark {
                PreviewMark::Changed => (base, ""),
                PreviewMark::Kept(note) => (base, note),
                PreviewMark::Problem(note) => (warning.dialog_text, note),
            };
            if selected {
                colors = palette.dialog_list_selected;
            }
            fill_rect(
                grid,
                Rect::new(rect.x, y, rect.width, 1),
                ' ',
                colors.fg,
                colors.bg,
                0,
            );
            line(grid, rect.x, y, left, &row.current, colors);
            painter.draw_divider(grid, divider_x, y, 1, colors);
            let badge = if note.is_empty() {
                String::new()
            } else {
                format!(" [{note}]")
            };
            let badge_width = u16::try_from(badge.chars().count()).unwrap_or(0).min(right);
            let name_width = right - badge_width;
            line(grid, right_x, y, name_width, &row.new, colors);
            if badge_width > 0 {
                let note_colors = if matches!(row.mark, PreviewMark::Problem(_)) && !selected {
                    warning.dialog_text_highlight
                } else {
                    colors
                };
                line(
                    grid,
                    right_x + name_width,
                    y,
                    badge_width,
                    &badge,
                    note_colors,
                );
            }
        }
        if self.rows.len() > visible {
            painter.draw_vscrollbar(
                grid,
                rect.right() - 1,
                rect.y + HEADING_ROWS,
                rect.height - HEADING_ROWS,
                self.selected,
                self.rows.len(),
                palette.panel_scrollbar,
            );
        }
    }
}

/// What a Batch Rename dialog is opened with.
#[derive(Debug, Clone)]
pub struct RenameDialogSpec {
    pub source_mask: String,
    pub new_mask: String,
    /// New masks used before, newest first.
    pub history: Vec<String>,
    /// Without a detected pattern the dialog offers to rename the current item alone.
    pub offer_current: bool,
    /// The screen size.
    pub cols: u16,
    pub rows: u16,
}

#[must_use]
pub fn batch_rename_dialog(spec: &RenameDialogSpec) -> Dialog {
    let width = spec.cols.saturating_sub(4).clamp(60, 110);
    let height = spec.rows.saturating_sub(2).clamp(16, 26);
    let (inner_width, inner_height) = (width - 2, height - 2);
    let mut dlg =
        Dialog::new("Rename Selected Items", width, height).with_kind(DialogKind::BatchRename);
    let add = |dlg: &mut Dialog, id: &'static str, x, y, width, kind| {
        dlg.add_widget(WidgetId(id), Rect::new(x, y, width, 1), kind);
    };
    let field = inner_width.saturating_sub(16);
    add(
        &mut dlg,
        "lbl_source",
        1,
        0,
        12,
        WidgetKind::Label("Source mask".to_owned()),
    );
    add(
        &mut dlg,
        "source",
        14,
        0,
        field,
        WidgetKind::TextInput(TextInput::new(&spec.source_mask)),
    );
    add(
        &mut dlg,
        "lbl_new",
        1,
        1,
        12,
        WidgetKind::Label("New mask".to_owned()),
    );
    let mut history = spec.history.clone();
    history.retain(|mask| mask != &spec.new_mask);
    history.insert(0, spec.new_mask.clone());
    let mut mask = TextInput::new(&spec.new_mask);
    mask.select_all();
    add(
        &mut dlg,
        "mask",
        14,
        1,
        field,
        WidgetKind::TextInput(mask.with_history(history)),
    );
    add(
        &mut dlg,
        "guide",
        1,
        2,
        inner_width - 2,
        WidgetKind::Label(String::new()),
    );
    dlg.add_widget(
        WidgetId("preview"),
        Rect::new(1, 3, inner_width - 2, inner_height - 6),
        WidgetKind::Table(PreviewTable::default()),
    );
    add(
        &mut dlg,
        "sep",
        0,
        inner_height - 3,
        inner_width,
        WidgetKind::Separator,
    );
    add(
        &mut dlg,
        "summary",
        1,
        inner_height - 2,
        inner_width - 2,
        WidgetKind::Label(String::new()),
    );
    let mut choices = vec![("ok", Button::new("&Rename").default_button())];
    if spec.offer_current {
        choices.push(("current", Button::new("Current &item")));
    }
    choices.push(("cancel", Button::new("Cancel").cancel_button()));
    let widths: Vec<u16> = choices
        .iter()
        .map(|(_, button)| {
            u16::try_from(button.label.replace('&', "").chars().count() + 4).unwrap_or(12)
        })
        .collect();
    let total: u16 = widths.iter().map(|width| width + 2).sum();
    let mut x = inner_width.saturating_sub(total) / 2;
    for ((id, button), width) in choices.into_iter().zip(widths) {
        add(
            &mut dlg,
            id,
            x,
            inner_height - 1,
            width,
            WidgetKind::Button(button),
        );
        x += width + 2;
    }
    dlg.focused_index = dlg
        .widgets
        .iter()
        .position(|widget| widget.id == WidgetId("mask"));
    dlg
}
