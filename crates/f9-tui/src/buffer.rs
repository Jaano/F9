//! Double-buffered `CellGrid` with dirty-rectangle diffing, Unicode display width handling,
//! and `QuickEdit` plain-text extraction (translating PUA chrome glyphs to standard Unicode).

use f9_contracts::{CellGrid, CustomGlyph, RgbColor, TextCell, cell_flags};

/// Axis-aligned rectangle in character-cell coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    #[must_use]
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn right(self) -> u16 {
        self.x.saturating_add(self.width)
    }

    #[must_use]
    pub const fn bottom(self) -> u16 {
        self.y.saturating_add(self.height)
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    #[must_use]
    pub const fn contains(self, col: u16, row: u16) -> bool {
        col >= self.x && col < self.right() && row >= self.y && row < self.bottom()
    }

    #[must_use]
    pub fn inset(self, dx: u16, dy: u16) -> Self {
        Self {
            x: self.x.saturating_add(dx),
            y: self.y.saturating_add(dy),
            width: self.width.saturating_sub(dx.saturating_mul(2)),
            height: self.height.saturating_sub(dy.saturating_mul(2)),
        }
    }

    #[must_use]
    pub fn centered(container: Self, width: u16, height: u16) -> Self {
        let w = width.min(container.width);
        let h = height.min(container.height);
        let x = container.x + (container.width.saturating_sub(w)) / 2;
        let y = container.y + (container.height.saturating_sub(h)) / 2;
        Self::new(x, y, w, h)
    }
}

/// Returns the terminal cell display width (`0`, `1`, or `2`) of a Unicode scalar value.
///
/// - F9 PUA chrome (`U+E000..=U+E0FF`) is strictly 1 cell.
/// - Combining diacritical marks, ZWJ/ZWNJ, and variation selectors are 0 cells.
/// - East Asian Wide / Fullwidth ideographs and common emoji blocks are 2 cells.
#[must_use]
pub const fn char_display_width(ch: char) -> u16 {
    let cp = ch as u32;
    if CustomGlyph::is_custom_glyph(cp) {
        return 1;
    }
    if cp < 0x20 || (cp >= 0x7F && cp < 0xA0) {
        return 0;
    }
    if is_zero_width(cp) {
        return 0;
    }
    if is_wide_char(cp) {
        return 2;
    }
    1
}

/// Computes the total cell width of `text`.
#[must_use]
pub fn str_display_width(text: &str) -> u16 {
    let mut total: u16 = 0;
    for ch in text.chars() {
        total = total.saturating_add(char_display_width(ch));
    }
    total
}

/// The longest run of `chars` that fits `width` cells.
fn fitting(chars: impl Iterator<Item = char>, width: u16) -> Vec<char> {
    let mut used = 0_u16;
    chars
        .take_while(|&ch| {
            used = used.saturating_add(char_display_width(ch));
            used <= width
        })
        .collect()
}

/// `text` cut at the end with `…` when it does not fit `width` cells. Use it for prose and
/// commands.
#[must_use]
pub fn shorten_end(text: &str, width: u16) -> String {
    if str_display_width(text) <= width {
        return text.to_owned();
    }
    let Some(room) = width.checked_sub(1) else {
        return String::new();
    };
    let mut kept = fitting(text.chars(), room);
    kept.push('…');
    kept.into_iter().collect()
}

/// `text` with `…` in place of its middle when it does not fit `width` cells. Use it for names,
/// whose extension or number is at the end. Too few cells for both ends keep only the start.
#[must_use]
pub fn shorten_middle(text: &str, width: u16) -> String {
    if str_display_width(text) <= width {
        return text.to_owned();
    }
    if width < 12 {
        return shorten_end(text, width);
    }
    let room = width - 1;
    let tail = fitting(text.chars().rev(), room / 3);
    let tail_width: u16 = tail.iter().map(|&ch| char_display_width(ch)).sum();
    let mut kept = fitting(text.chars(), room - tail_width);
    kept.push('…');
    kept.extend(tail.into_iter().rev());
    kept.into_iter().collect()
}

const fn is_zero_width(cp: u32) -> bool {
    matches!(
        cp,
        0x0300..=0x036F // Combining Diacritical Marks
        | 0x1AB0..=0x1AFF // Combining Diacritical Marks Extended
        | 0x1DC0..=0x1DFF // Combining Diacritical Marks Supplement
        | 0x200B..=0x200F // ZWSP, ZWNJ, ZWJ, LRM, RLM
        | 0x202A..=0x202E // Bidi embedding controls
        | 0x2060..=0x206F // Word joiner & invisible operators
        | 0x20D0..=0x20FF // Combining Marks for Symbols
        | 0xFE00..=0xFE0F // Variation Selectors
        | 0xFE20..=0xFE2F // Combining Half Marks
        | 0xFEFF          // BOM / ZWNBSP
        | 0xE0100..=0xE01EF // Variation Selectors Supplement
    )
}

const fn is_wide_char(cp: u32) -> bool {
    matches!(
        cp,
        0x1100..=0x115F // Hangul Jamo
        | 0x2329..=0x232A
        | 0x2E80..=0x303E // CJK Radicals / Punctuation
        | 0x3040..=0xA4CF // Hiragana, Katakana, CJK Unified Ideographs
        | 0xAC00..=0xD7A3 // Hangul Syllables
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0xFE10..=0xFE19 // Vertical Forms
        | 0xFE30..=0xFE6F // CJK Compatibility Forms
        | 0xFF00..=0xFF60 // Fullwidth ASCII
        | 0xFFE0..=0xFFE6 // Fullwidth symbols
        | 0x1F300..=0x1FAFF // Emoji & Pictographs
        | 0x20000..=0x3FFFD // CJK Extension B..I
    )
}

/// Writes UTF-8 `text` into `grid` starting at `(col, row)`, clipped to `clip`,
/// with full Unicode wide-character (`WIDE_CONTINUATION`) handling.
///
/// Returns the ending column after the last written cell.
#[allow(clippy::too_many_arguments)]
pub fn put_str_clipped(
    grid: &mut CellGrid,
    clip: Rect,
    col: u16,
    row: u16,
    text: &str,
    fg: RgbColor,
    bg: RgbColor,
    flags: u16,
) -> u16 {
    if row < clip.y || row >= clip.bottom() || row >= grid.rows() {
        return col;
    }
    let max_col = clip.right().min(grid.cols());
    let mut cursor = col;

    for ch in text.chars() {
        let w = char_display_width(ch);
        if w == 0 {
            continue;
        }
        if cursor >= max_col {
            break;
        }
        if w == 2 && cursor.saturating_add(1) >= max_col {
            // Do not split a wide character across the clip boundary.
            if cursor >= clip.x {
                grid.set(
                    cursor,
                    row,
                    TextCell {
                        codepoint: ' ' as u32,
                        fg,
                        bg,
                        flags,
                        grapheme_id: 0,
                    },
                );
            }
            break;
        }
        if cursor >= clip.x {
            grid.set(
                cursor,
                row,
                TextCell {
                    codepoint: ch as u32,
                    fg,
                    bg,
                    flags,
                    grapheme_id: 0,
                },
            );
            if w == 2 {
                grid.set(
                    cursor + 1,
                    row,
                    TextCell {
                        codepoint: ' ' as u32,
                        fg,
                        bg,
                        flags: flags | cell_flags::WIDE_CONTINUATION,
                        grapheme_id: 0,
                    },
                );
            }
        }
        cursor = cursor.saturating_add(w);
    }
    cursor
}

/// Fills `rect` with `ch`, `fg`, `bg`, and `flags`.
pub fn fill_rect(
    grid: &mut CellGrid,
    rect: Rect,
    ch: char,
    fg: RgbColor,
    bg: RgbColor,
    flags: u16,
) {
    let max_r = rect.bottom().min(grid.rows());
    let max_c = rect.right().min(grid.cols());
    let cell = TextCell {
        codepoint: ch as u32,
        fg,
        bg,
        flags,
        grapheme_id: 0,
    };
    for r in rect.y..max_r {
        for c in rect.x..max_c {
            grid.set(c, r, cell);
        }
    }
}

/// Mouse text selection over screen cells, anchored where the drag started.
///
/// Reading-order selections span whole rows between the endpoints; block selections cover the
/// rectangle between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenSelection {
    pub anchor: (u16, u16),
    pub current: (u16, u16),
    pub block: bool,
}

impl ScreenSelection {
    /// Inclusive column span selected in `row` of a grid `cols` wide.
    #[must_use]
    pub fn row_span(&self, row: u16, cols: u16) -> Option<(u16, u16)> {
        let last_col = cols.checked_sub(1)?;
        let ((start_col, start_row), (end_col, end_row)) = if self.block {
            (
                (
                    self.anchor.0.min(self.current.0),
                    self.anchor.1.min(self.current.1),
                ),
                (
                    self.anchor.0.max(self.current.0),
                    self.anchor.1.max(self.current.1),
                ),
            )
        } else if (self.anchor.1, self.anchor.0) <= (self.current.1, self.current.0) {
            (self.anchor, self.current)
        } else {
            (self.current, self.anchor)
        };
        if row < start_row || row > end_row {
            return None;
        }
        let (first, last) = if self.block {
            (start_col, end_col)
        } else {
            (
                if row == start_row { start_col } else { 0 },
                if row == end_row { end_col } else { last_col },
            )
        };
        let last = last.min(last_col);
        (first <= last).then_some((first, last))
    }
}

/// Extracts plain Unicode text covered by `selection` for clipboard copy.
///
/// Any 1-cell PUA glyph (`U+E000..=U+E0FF`) is translated via [`CustomGlyph::fallback_char`],
/// trailing spaces per line are trimmed, and `WIDE_CONTINUATION` slots are skipped.
#[must_use]
pub fn extract_selection_text(grid: &CellGrid, selection: &ScreenSelection) -> String {
    let cols = grid.cols();
    let cells = grid.cells();
    let first_row = selection.anchor.1.min(selection.current.1);
    let last_row = selection
        .anchor
        .1
        .max(selection.current.1)
        .min(grid.rows().saturating_sub(1));
    let mut lines = Vec::new();
    for row in first_row..=last_row {
        let Some((first, last)) = selection.row_span(row, cols) else {
            continue;
        };
        let row_start = usize::from(row) * usize::from(cols);
        let mut line = String::new();
        for col in first..=last {
            let cell = cells[row_start + usize::from(col)];
            if (cell.flags & cell_flags::WIDE_CONTINUATION) != 0 {
                continue;
            }
            if CustomGlyph::is_custom_glyph(cell.codepoint) {
                line.push(CustomGlyph::fallback_char(cell.codepoint));
            } else {
                line.push(char::from_u32(cell.codepoint).unwrap_or(' '));
            }
        }
        lines.push(line.trim_end().to_owned());
    }
    lines.join("\n")
}

/// Extracts plain Unicode text from `rect`; see [`extract_selection_text`].
#[must_use]
pub fn extract_plain_text(grid: &CellGrid, rect: Rect) -> String {
    if rect.width == 0 || rect.height == 0 || rect.y >= grid.rows() || rect.x >= grid.cols() {
        return String::new();
    }
    let selection = ScreenSelection {
        anchor: (rect.x, rect.y),
        current: (
            rect.right().min(grid.cols()) - 1,
            rect.bottom().min(grid.rows()) - 1,
        ),
        block: true,
    };
    extract_selection_text(grid, &selection)
}

/// Double-buffered character grid computing minimal dirty rectangles on swap.
#[derive(Debug, Clone)]
pub struct DoubleBuffer {
    front: CellGrid,
    back: CellGrid,
    last_dirty_rects: Vec<Rect>,
    force_full_redraw: bool,
}

impl DoubleBuffer {
    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            front: CellGrid::new(cols, rows),
            back: CellGrid::new(cols, rows),
            last_dirty_rects: vec![Rect::new(0, 0, cols, rows)],
            force_full_redraw: true,
        }
    }

    #[must_use]
    pub const fn cols(&self) -> u16 {
        self.front.cols()
    }

    #[must_use]
    pub const fn rows(&self) -> u16 {
        self.front.rows()
    }

    #[must_use]
    pub const fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.front.cols(), self.front.rows())
    }

    #[must_use]
    pub const fn front(&self) -> &CellGrid {
        &self.front
    }

    #[must_use]
    pub const fn back(&self) -> &CellGrid {
        &self.back
    }

    pub fn back_mut(&mut self) -> &mut CellGrid {
        &mut self.back
    }

    #[must_use]
    pub fn last_dirty_rects(&self) -> &[Rect] {
        &self.last_dirty_rects
    }

    /// Resizes both front and back buffers and forces a full redraw on next swap.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        if cols == self.front.cols() && rows == self.front.rows() {
            return;
        }
        self.front = CellGrid::new(cols, rows);
        self.back = CellGrid::new(cols, rows);
        self.force_full_redraw = true;
        self.last_dirty_rects = vec![Rect::new(0, 0, cols, rows)];
    }

    /// Diffs `back` against `front`, applies changed cells to `front`, marks only changed rows
    /// dirty on `front`, and returns coalesced dirty rectangles.
    pub fn swap(&mut self) -> &[Rect] {
        let cols = self.front.cols();
        let rows = self.front.rows();
        self.last_dirty_rects.clear();
        self.front.clear_dirty();

        if self.force_full_redraw {
            self.force_full_redraw = false;
            let cols_usize = usize::from(cols);
            for r in 0..rows {
                let row_start = usize::from(r) * cols_usize;
                for c in 0..cols {
                    let cell = self.back.cells()[row_start + usize::from(c)];
                    self.front.set(c, r, cell);
                }
            }
            self.front.mark_all_dirty();
            self.last_dirty_rects.push(Rect::new(0, 0, cols, rows));
            return &self.last_dirty_rects;
        }

        let cols_usize = usize::from(cols);
        for r in 0..rows {
            let row_start = usize::from(r) * cols_usize;
            let mut min_col: Option<u16> = None;
            let mut max_col: u16 = 0;

            for c in 0..cols {
                let idx = row_start + usize::from(c);
                let back_cell = self.back.cells()[idx];
                if self.front.cells()[idx] != back_cell {
                    self.front.set(c, r, back_cell);
                    if min_col.is_none() {
                        min_col = Some(c);
                    }
                    max_col = c;
                }
            }

            if let Some(start_c) = min_col {
                let rect = Rect::new(start_c, r, max_col - start_c + 1, 1);
                // Coalesce vertically adjacent rectangles with identical x and width.
                if let Some(prev) = self.last_dirty_rects.last_mut() {
                    if prev.x == rect.x && prev.width == rect.width && prev.bottom() == rect.y {
                        prev.height = prev.height.saturating_add(1);
                        continue;
                    }
                }
                self.last_dirty_rects.push(rect);
            }
        }

        &self.last_dirty_rects
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_buffer_tracks_minimal_dirty_rects_and_coalesces() {
        let mut db = DoubleBuffer::new(40, 12);
        let initial = db.swap();
        assert_eq!(initial, &[Rect::new(0, 0, 40, 12)]);

        // Unchanged second frame produces zero dirty rects.
        assert_eq!(db.swap(), []);

        let fg = RgbColor::rgb(255, 255, 0);
        let bg = RgbColor::rgb(0, 0, 128);
        let bounds = db.bounds();
        put_str_clipped(db.back_mut(), bounds, 5, 3, "Hello", fg, bg, 0);
        put_str_clipped(db.back_mut(), bounds, 5, 4, "World", fg, bg, 0);

        let dirty = db.swap();
        assert_eq!(dirty, &[Rect::new(5, 3, 5, 2)]);
        assert!(db.front().is_row_dirty(3));
        assert!(db.front().is_row_dirty(4));
        assert!(!db.front().is_row_dirty(2));
    }

    #[test]
    fn unicode_wide_chars_and_quickedit_pua_fallback() {
        let mut grid = CellGrid::new(20, 3);
        let fg = RgbColor::rgb(255, 255, 255);
        let bg = RgbColor::rgb(0, 0, 0);

        // Combining mark has width 0; CJK ideograph has width 2; PUA glyph has width 1.
        assert_eq!(char_display_width('\u{0301}'), 0);
        assert_eq!(char_display_width('漢'), 2);
        assert_eq!(char_display_width('\u{E000}'), 1);

        let end = put_str_clipped(&mut grid, Rect::new(0, 0, 20, 3), 0, 0, "A漢B", fg, bg, 0);
        assert_eq!(end, 4);
        assert_eq!(grid.cells()[1].codepoint, '漢' as u32);
        assert_ne!(grid.cells()[2].flags & cell_flags::WIDE_CONTINUATION, 0);
        assert_eq!(grid.cells()[3].codepoint, 'B' as u32);

        let mut split = grid.clone();
        fill_rect(&mut split, Rect::new(2, 0, 4, 1), '#', fg, bg, 0);
        assert_eq!(extract_plain_text(&split, Rect::new(0, 0, 4, 1)), "A ##");
        let mut split = grid.clone();
        fill_rect(&mut split, Rect::new(0, 0, 2, 1), '#', fg, bg, 0);
        assert_eq!(split.cells()[2].flags & cell_flags::WIDE_CONTINUATION, 0);
        let mut lit = grid.cells()[1];
        lit.bg = fg;
        grid.set(1, 0, lit);
        assert_ne!(grid.cells()[2].flags & cell_flags::WIDE_CONTINUATION, 0);
        lit.bg = bg;
        grid.set(1, 0, lit);

        for (text, width, end, middle) in [
            ("notes.txt", 9, "notes.txt", "notes.txt"),
            ("A long name.tar.gz", 12, "A long name…", "A long n….gz"),
            ("日本語フォルダ", 12, "日本語フォ…", "日本語フ…ダ"),
            ("file001.txt", 8, "file001…", "file001…"),
            ("abc", 1, "…", "…"),
            ("abc", 0, "", ""),
        ] {
            assert_eq!(shorten_end(text, width), end);
            assert_eq!(shorten_middle(text, width), middle);
        }

        // PUA outer box top row translates cleanly to Unicode box-drawing characters.
        grid.set(
            0,
            1,
            TextCell {
                codepoint: CustomGlyph::OuterTopLeft as u32,
                fg,
                bg,
                flags: 0,
                grapheme_id: 0,
            },
        );
        grid.set(
            1,
            1,
            TextCell {
                codepoint: CustomGlyph::OuterTop as u32,
                fg,
                bg,
                flags: 0,
                grapheme_id: 0,
            },
        );
        grid.set(
            2,
            1,
            TextCell {
                codepoint: CustomGlyph::OuterTopRight as u32,
                fg,
                bg,
                flags: 0,
                grapheme_id: 0,
            },
        );

        let extracted = extract_plain_text(&grid, Rect::new(0, 0, 10, 2));
        assert_eq!(extracted, "A漢B\n╔═╗");

        let reading = ScreenSelection {
            anchor: (2, 1),
            current: (1, 0),
            block: false,
        };
        assert_eq!(extract_selection_text(&grid, &reading), "漢B\n╔═╗");
        assert_eq!(reading.row_span(0, 10), Some((1, 9)));
        assert_eq!(reading.row_span(1, 10), Some((0, 2)));
        assert_eq!(reading.row_span(2, 10), None);
        let block = ScreenSelection {
            block: true,
            ..reading
        };
        assert_eq!(extract_selection_text(&grid, &block), "漢\n═╗");
        assert_eq!(block.row_span(0, 10), Some((1, 2)));
        assert_eq!(extract_plain_text(&grid, Rect::new(0, 5, 10, 2)), "");
    }

    mod prop_tests {
        use proptest::prelude::*;

        use super::*;

        fn arb_rich_text() -> impl Strategy<Value = String> {
            prop::collection::vec(
                prop_oneof![
                    any::<char>(),
                    Just('A'),
                    Just('漢'),
                    Just('🚀'),
                    Just('\u{0301}'), // combining acute accent (width 0)
                    Just('\u{200D}'), // ZWJ (width 0)
                    Just('\u{E000}'), // PUA chrome (width 1)
                    Just('\u{E010}'), // PUA chrome (width 1)
                    Just('\u{E0FF}'), // PUA chrome upper bound (width 1)
                    Just('\n'),
                ],
                0..=48,
            )
            .prop_map(|chars| chars.into_iter().collect())
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(128))]

            #[test]
            fn proptest_put_str_clipped_wide_grapheme_bounds_and_quick_edit(
                cols in 1_u16..=64,
                rows in 1_u16..=16,
                clip_x in 0_u16..=64,
                clip_y in 0_u16..=16,
                clip_w in 0_u16..=64,
                clip_h in 0_u16..=16,
                start_col in 0_u16..=64,
                start_row in 0_u16..=16,
                text in arb_rich_text(),
            ) {
                let mut grid = CellGrid::new(cols, rows);
                let baseline = grid.cells().to_vec();
                let clip = Rect::new(clip_x, clip_y, clip_w, clip_h);
                let fg = RgbColor::rgb(0xFF, 0xEE, 0xDD);
                let bg = RgbColor::rgb(0x10, 0x20, 0x30);

                let end_col = put_str_clipped(&mut grid, clip, start_col, start_row, &text, fg, bg, 0);
                let max_col = clip.right().min(cols);
                if start_row >= clip.y && start_row < clip.bottom() && start_row < rows && start_col < max_col {
                    prop_assert!(end_col <= max_col);
                }

                // Cells outside clip must remain completely untouched, and wide continuations
                // must never be orphaned or split across clip/grid edges.
                let cols_usize = usize::from(cols);
                for r in 0..rows {
                    for c in 0..cols {
                        let idx = usize::from(r) * cols_usize + usize::from(c);
                        let cell = grid.cells()[idx];
                        if !clip.contains(c, r) {
                            prop_assert_eq!(cell, baseline[idx]);
                        }
                        if (cell.flags & cell_flags::WIDE_CONTINUATION) != 0 {
                            prop_assert!(c > 0 && clip.contains(c - 1, r));
                            let prev = grid.cells()[idx - 1];
                            let prev_ch = char::from_u32(prev.codepoint).unwrap_or(' ');
                            prop_assert_eq!(char_display_width(prev_ch), 2);
                        }
                    }
                }

                // QuickEdit plain-text extraction never panics and never leaks PUA glyphs.
                let plain = extract_plain_text(&grid, Rect::new(0, 0, cols, rows));
                for ch in plain.chars() {
                    prop_assert!(!CustomGlyph::is_custom_glyph(ch as u32));
                }
            }

            #[test]
            fn proptest_double_buffer_dirty_rects_cover_all_changes(
                cols in 4_u16..=40,
                rows in 2_u16..=12,
                col in 0_u16..=40,
                row in 0_u16..=12,
                text in arb_rich_text(),
            ) {
                let mut db = DoubleBuffer::new(cols, rows);
                let _ = db.swap();
                prop_assert!(db.swap().is_empty());

                let bounds = db.bounds();
                let before = db.front().cells().to_vec();
                put_str_clipped(
                    db.back_mut(),
                    bounds,
                    col,
                    row,
                    &text,
                    RgbColor::rgb(200, 210, 220),
                    RgbColor::rgb(10, 20, 30),
                    0,
                );
                let dirty = db.swap().to_vec();
                let after = db.front().cells();
                let cols_usize = usize::from(cols);

                for r in 0..rows {
                    for c in 0..cols {
                        let idx = usize::from(r) * cols_usize + usize::from(c);
                        if before[idx] != after[idx] {
                            prop_assert!(dirty.iter().any(|rect| rect.contains(c, r)));
                        }
                    }
                }
                prop_assert!(db.swap().is_empty());
            }
        }
    }
}
