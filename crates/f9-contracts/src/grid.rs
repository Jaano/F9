//! Zero-copy character-grid primitives and 1-cell PUA chrome glyphs (`U+E000..=U+E0FF`).

use serde::{Deserialize, Serialize};

/// 24-bit sRGB color packed for zero-copy FFI rendering.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbColor {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let trimmed = hex.trim().strip_prefix('#')?;
        if trimmed.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&trimmed[0..2], 16).ok()?;
        let g = u8::from_str_radix(&trimmed[2..4], 16).ok()?;
        let b = u8::from_str_radix(&trimmed[4..6], 16).ok()?;
        Some(Self::rgb(r, g, b))
    }

    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// WCAG contrast ratio, from 1 to 21.
    pub fn contrast(self, other: Self) -> f32 {
        let luminance = |color: Self| {
            let channel = |value: u8| {
                let value = f32::from(value) / 255.0;
                if value <= 0.040_45 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
        };
        let (a, b) = (luminance(self), luminance(other));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

/// Style bitflags stored in a single `u16` inside `TextCell`.
pub mod cell_flags {
    pub const BOLD: u16 = 1 << 0;
    pub const ITALIC: u16 = 1 << 1;
    pub const UNDERLINE: u16 = 1 << 2;
    pub const STRIKETHROUGH: u16 = 1 << 3;
    pub const WIDE_CONTINUATION: u16 = 1 << 4;
    pub const THIN_TOP_BORDER: u16 = 1 << 5;
    pub const F9_CHROME: u16 = 1 << 6;
    pub const F9_BUTTON: u16 = 1 << 7;
    pub const F9_CAPTION: u16 = 1 << 8;
    pub const F9_SURFACE_START: u16 = 1 << 9;
    pub const F9_FOCUSED: u16 = 1 << 10;
    pub const INPUT_CURSOR: u16 = 1 << 11;
    /// Set with [`INPUT_CURSOR`] when the caret is a block; the cell's colors are already swapped.
    pub const INPUT_CURSOR_BLOCK: u16 = 1 << 12;
    /// A key drawn as a keycap on a button: solid where its background differs from the
    /// button's, otherwise outlined. The run includes a blank cell at each end.
    pub const KEYCAP: u16 = 1 << 13;
    /// A button that the frame line opens around. The first cell's foreground is the outline
    /// color, the second cell's the outline color under the pointer.
    pub const F9_BEAD: u16 = 1 << 14;
}

/// One styled character of a shell prompt; `None` colors mean the shell's default colors,
/// which the host replaces with its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptCell {
    pub ch: char,
    pub fg: Option<RgbColor>,
    pub bg: Option<RgbColor>,
    pub flags: u16,
}

/// Compact 16-byte C-ABI cell rendered directly by Swift `ConsoleView` with zero per-frame allocation.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextCell {
    pub codepoint: u32,
    pub fg: RgbColor,
    pub bg: RgbColor,
    pub flags: u16,
    pub grapheme_id: u16,
}

impl Default for TextCell {
    fn default() -> Self {
        Self {
            codepoint: ' ' as u32,
            fg: RgbColor::rgb(0xE0, 0xE0, 0xE0),
            bg: RgbColor::rgb(0x00, 0x00, 0x80),
            flags: 0,
            grapheme_id: 0,
        }
    }
}

/// Unicode Private Use Area (`U+E000..=U+E0FF`) reserved exclusively for 1-cell F9 UI chrome.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CustomGlyph {
    OuterTopLeft = 0xE000,
    OuterTopRight = 0xE001,
    OuterBottomLeft = 0xE002,
    OuterBottomRight = 0xE003,
    OuterTop = 0xE004,
    OuterBottom = 0xE005,
    OuterLeft = 0xE006,
    OuterRight = 0xE007,
    OuterTeeLeft = 0xE009,
    OuterTeeRight = 0xE00A,
    OuterTeeTop = 0xE00B,
    OuterTeeBottom = 0xE00C,

    InnerTopLeft = 0xE020,
    InnerTopRight = 0xE021,
    InnerBottomLeft = 0xE022,
    InnerBottomRight = 0xE023,
    InnerHoriz = 0xE024,
    InnerVert = 0xE025,
    InnerTeeLeft = 0xE026,
    InnerTeeRight = 0xE027,
    InnerTeeTop = 0xE028,
    InnerTeeBottom = 0xE029,
    InnerCross = 0xE02A,

    ScrollTrackVert = 0xE030,
    ScrollThumbVert = 0xE031,
    ScrollArrowUp = 0xE032,
    ScrollArrowDown = 0xE033,
    ScrollTrackHoriz = 0xE034,
    ScrollThumbHoriz = 0xE035,
    ScrollArrowLeft = 0xE036,
    ScrollArrowRight = 0xE037,

    CheckboxUnchecked = 0xE040,
    CheckboxChecked = 0xE041,
    CheckboxIndeterminate = 0xE042,
    RadioUnchecked = 0xE043,
    RadioChecked = 0xE044,
    DropdownArrow = 0xE045,
    ButtonShadowRight = 0xE04A,
    ButtonShadowBottom = 0xE04B,
    ButtonShadowCorner = 0xE04C,
    /// `OuterBottom` under a button's shadow.
    OuterBottomShadow = 0xE04D,
    /// `OuterBottom` under the end of a button's shadow.
    OuterBottomShadowCorner = 0xE04E,
}

pub const CUSTOM_GLYPH_BASE: u32 = 0xE000;
pub const CUSTOM_GLYPH_COUNT: usize = 256;

impl CustomGlyph {
    pub const fn is_custom_glyph(codepoint: u32) -> bool {
        (codepoint & !0xFF) == CUSTOM_GLYPH_BASE
    }

    /// Maps any F9 PUA glyph back to a standard Unicode character for clipboard `QuickEdit` export.
    pub const fn fallback_char(codepoint: u32) -> char {
        match codepoint {
            0xE000 => '╔',
            0xE001 => '╗',
            0xE002 => '╚',
            0xE003 => '╝',
            0xE004 | 0xE005 | 0xE04D | 0xE04E => '═',
            0xE006 | 0xE007 => '║',
            0xE009 => '╟',
            0xE00A => '╢',
            0xE00B => '╤',
            0xE00C => '╧',
            0xE020 => '┌',
            0xE021 => '┐',
            0xE022 => '└',
            0xE023 => '┘',
            0xE024 => '─',
            0xE025 => '│',
            0xE026 => '├',
            0xE027 => '┤',
            0xE028 => '┬',
            0xE029 => '┴',
            0xE02A => '┼',
            0xE030 | 0xE034 => '░',
            0xE031 | 0xE035 => '▓',
            0xE032 => '▲',
            0xE033 => '▼',
            0xE036 => '◄',
            0xE037 => '►',
            0xE041 => 'x',
            0xE042 => '?',
            0xE044 => '•',
            0xE045 => '↓',
            0xE040 | 0xE043 | 0xE04A | 0xE04B | 0xE04C => ' ',
            _ => match char::from_u32(codepoint) {
                Some(ch) if !Self::is_custom_glyph(codepoint) => ch,
                _ => ' ',
            },
        }
    }
}

/// Contiguous row-major character grid with dirty-row bitset tracking.
#[derive(Debug, Clone)]
pub struct CellGrid {
    cols: u16,
    rows: u16,
    cells: Vec<TextCell>,
    dirty_rows: Vec<u64>,
    generation: u64,
}

impl CellGrid {
    pub fn new(cols: u16, rows: u16) -> Self {
        let count = usize::from(cols) * usize::from(rows);
        let words = usize::from(rows).div_ceil(64);
        Self {
            cols,
            rows,
            cells: vec![TextCell::default(); count],
            dirty_rows: vec![u64::MAX; words],
            generation: 1,
        }
    }

    pub const fn cols(&self) -> u16 {
        self.cols
    }

    pub const fn rows(&self) -> u16 {
        self.rows
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn cells(&self) -> &[TextCell] {
        &self.cells
    }

    pub fn set(&mut self, col: u16, row: u16, cell: TextCell) {
        if col >= self.cols || row >= self.rows {
            return;
        }
        let idx = usize::from(row) * usize::from(self.cols) + usize::from(col);
        let old = self.cells[idx];
        if old != cell {
            self.cells[idx] = cell;
            // A wide character that loses one of its halves is erased.
            let continues = |cell: TextCell| cell.flags & cell_flags::WIDE_CONTINUATION != 0;
            if continues(old) {
                if !continues(cell) && col > 0 {
                    self.cells[idx - 1].codepoint = ' ' as u32;
                    self.cells[idx - 1].grapheme_id = 0;
                }
            } else if (old.codepoint, old.grapheme_id) != (cell.codepoint, cell.grapheme_id)
                && col + 1 < self.cols
            {
                self.cells[idx + 1].flags &= !cell_flags::WIDE_CONTINUATION;
            }
            let word = usize::from(row) / 64;
            let bit = usize::from(row) % 64;
            self.dirty_rows[word] |= 1_u64 << bit;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub fn put_str(&mut self, col: u16, row: u16, text: &str, fg: RgbColor, bg: RgbColor) {
        for (offset, ch) in text.chars().enumerate() {
            let Ok(offset_u16) = u16::try_from(offset) else {
                break;
            };
            let Some(target_col) = col.checked_add(offset_u16) else {
                break;
            };
            if target_col >= self.cols {
                break;
            }
            self.set(
                target_col,
                row,
                TextCell {
                    codepoint: ch as u32,
                    fg,
                    bg,
                    flags: 0,
                    grapheme_id: 0,
                },
            );
        }
    }

    pub fn is_row_dirty(&self, row: u16) -> bool {
        if row >= self.rows {
            return false;
        }
        let word = usize::from(row) / 64;
        let bit = usize::from(row) % 64;
        (self.dirty_rows[word] & (1_u64 << bit)) != 0
    }

    pub fn clear_dirty(&mut self) {
        self.dirty_rows.fill(0);
    }

    pub fn mark_all_dirty(&mut self) {
        self.dirty_rows.fill(u64::MAX);
        self.generation = self.generation.wrapping_add(1);
    }
}
