//! Unified `DocumentView` in `f9-tui` supporting:
//!
//! - Text Viewer (`F3`) and Text Editor (`F4`) with F9 theme `[syntax]` highlighting
//! - Matching pair highlight, CST outline status, and Git Gutter (`+`/`~`/`▾`)
//! - Hex Viewer / Hex Editor with 16 or 8 bytes per row (`F4` mode switch)
//! - Embedded `QuickView` rendering inside a panel slot (`render_embedded`)

use std::cmp::Ordering;
use std::fmt::Write;
use std::ops::Range;

use f9_contracts::{
    CellGrid, GutterKind, GutterMark, InputEvent, KeyCode, Modifiers, MouseButton, OutlineItem,
    RgbColor, SyntaxRole, SyntaxSpan, TextEdit, ThemeColorPair, ThemeSpec,
};

use crate::buffer::{Rect, char_display_width, fill_rect, put_str_clipped};
use crate::chrome::{ChromePainter, ColorPair, DocumentColors};
use crate::keybar::{FUNCTION_KEYS, KeybarLayer};
use crate::overlays::end_of;
use crate::widgets::{char_to_byte_index, next_word_boundary, prev_word_boundary};

/// Width of the `{addr:08X}: ` column in front of each hex row.
const HEX_ADDRESS_WIDTH: u16 = 10;
/// Width of a 16-byte row: address, hex digits, separator and text column.
const HEX_WIDE_ROW: u16 = HEX_ADDRESS_WIDTH + 16 * 3 + 2 + 16;

/// Bytes a hex row of `width` cells holds. Page offsets stay multiples of 16, which suits both.
const fn hex_row_bytes(width: u16) -> u16 {
    if width >= HEX_WIDE_ROW { 16 } else { 8 }
}

/// Active presentation mode inside [`DocumentViewState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DocumentMode {
    #[default]
    Viewer,
    Editor,
    Hex,
}

impl DocumentMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Viewer => "View",
            Self::Editor => "Edit",
            Self::Hex => "Hex",
        }
    }
}

/// Action emitted by [`DocumentViewState::handle_input`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentViewAction {
    None,
    Close,
    ToggleMode(DocumentMode),
    SwitchHexAccess,
    ToggleWrap,
    /// Switches between wrapping at the window edge and at word boundaries.
    ToggleWordWrap,
    ToggleScrollbar,
    GrepRequested,
    ClearFilter,
    /// Shows the screen behind the document until the next key.
    Peek,
    NextFile,
    PreviousFile,
    SaveRequested,
    SaveAsRequested,
    SaveAndClose,
    LocateFile,
    CopySelection,
    CutSelection,
    PasteRequested,
    DeleteForward,
    DeleteLine,
    DuplicateLine,
    Indent(bool),
    InsertPath,
    ConfigureTabSize,
    ToggleExpandTabs,
    ToggleLineNumbers,
    ToggleWhitespace,
    OpenEditorMenu,
    Refresh,
    InsertTab,
    SearchRequested,
    ReplaceRequested,
    RepeatSearchForward,
    RepeatSearchBackward,
    GotoRequested,
    EncodingRequested,
    CycleEncoding,
    RevertGitHunk(usize),
    JumpToOutline(usize),
    /// `Home` of a view that holds only a part of the text.
    TextStart,
    /// `End` of a view that holds only a part of the text.
    TextEnd,
    CancelSearch,
    InsertText(String),
    InsertNewline,
    Backspace,
    Undo,
    Redo,
    HexPageRequested(u64),
    HexWriteNibble {
        offset: u64,
        nibble: u8,
        high: bool,
    },
    CursorMoved,
}

/// Resolved semantic syntax colors loaded from a theme's `[syntax]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxPalette {
    pub plain: RgbColor,
    pub comment: RgbColor,
    pub keyword: RgbColor,
    pub string: RgbColor,
    pub number: RgbColor,
    pub type_name: RgbColor,
    pub function_name: RgbColor,
    pub variable: RgbColor,
    pub operator: RgbColor,
    pub punctuation: RgbColor,
    pub constant: RgbColor,
    pub preprocessor: RgbColor,
    pub attribute: RgbColor,
    pub error: RgbColor,
    pub pair_match_bg: RgbColor,
    /// Without it code is drawn as plain text.
    pub highlighting: bool,
}

impl Default for SyntaxPalette {
    fn default() -> Self {
        Self {
            plain: RgbColor::rgb(0xFF, 0xFF, 0xFF),
            comment: RgbColor::rgb(0x88, 0x99, 0xBB),
            keyword: RgbColor::rgb(0xFF, 0xFF, 0x55),
            string: RgbColor::rgb(0x55, 0xFF, 0x55),
            number: RgbColor::rgb(0xFF, 0xAA, 0x55),
            type_name: RgbColor::rgb(0x55, 0xFF, 0xFF),
            function_name: RgbColor::rgb(0x82, 0xAA, 0xFF),
            variable: RgbColor::rgb(0xE0, 0xE0, 0xFF),
            operator: RgbColor::rgb(0x89, 0xDD, 0xFF),
            punctuation: RgbColor::rgb(0xCC, 0xCC, 0xCC),
            constant: RgbColor::rgb(0xFF, 0x96, 0x6C),
            preprocessor: RgbColor::rgb(0xFF, 0x55, 0xFF),
            attribute: RgbColor::rgb(0xFF, 0xC7, 0x77),
            error: RgbColor::rgb(0xFF, 0x55, 0x55),
            pair_match_bg: RgbColor::rgb(0x3B, 0x42, 0x61),
            highlighting: true,
        }
    }
}

impl SyntaxPalette {
    /// Resolves syntax foregrounds from a loaded TOML [`ThemeSpec`], falling back cleanly.
    #[must_use]
    pub fn from_theme(theme: &ThemeSpec) -> Self {
        let base = Self::default();
        let fg = |role: &str, fallback: RgbColor| -> RgbColor {
            theme
                .colors
                .syntax
                .get(role)
                .and_then(ThemeColorPair::fg_rgb)
                .unwrap_or(fallback)
        };
        let bg = |role: &str, fallback: RgbColor| -> RgbColor {
            theme
                .colors
                .syntax
                .get(role)
                .and_then(ThemeColorPair::bg_rgb)
                .unwrap_or(fallback)
        };
        Self {
            plain: theme
                .colors
                .ui
                .get("Editor.Text")
                .and_then(ThemeColorPair::fg_rgb)
                .unwrap_or(base.plain),
            comment: fg("Syntax.Comment", base.comment),
            keyword: fg("Syntax.Keyword", base.keyword),
            string: fg("Syntax.String", base.string),
            number: fg("Syntax.Number", base.number),
            type_name: fg("Syntax.Type", base.type_name),
            function_name: fg("Syntax.Function", base.function_name),
            variable: fg("Syntax.Identifier", base.variable),
            operator: fg("Syntax.Operator", base.operator),
            punctuation: fg("Syntax.Operator", base.punctuation),
            constant: fg("Syntax.Constant", base.constant),
            preprocessor: fg("Syntax.Directive", base.preprocessor),
            attribute: fg("Syntax.Attribute", base.attribute),
            error: fg("Syntax.Error", base.error),
            pair_match_bg: bg("Syntax.PairMatch", base.pair_match_bg),
            highlighting: base.highlighting,
        }
    }

    #[must_use]
    pub const fn color_for(self, role: SyntaxRole) -> RgbColor {
        if !self.highlighting {
            return self.plain;
        }
        match role {
            SyntaxRole::Plain => self.plain,
            SyntaxRole::Comment => self.comment,
            SyntaxRole::Keyword => self.keyword,
            SyntaxRole::StringLiteral => self.string,
            SyntaxRole::Number => self.number,
            SyntaxRole::TypeName => self.type_name,
            SyntaxRole::FunctionName => self.function_name,
            SyntaxRole::Variable => self.variable,
            SyntaxRole::Operator => self.operator,
            SyntaxRole::Punctuation => self.punctuation,
            SyntaxRole::Constant => self.constant,
            SyntaxRole::Preprocessor => self.preprocessor,
            SyntaxRole::Attribute => self.attribute,
            SyntaxRole::Error => self.error,
        }
    }
}

/// Scroll and cursor position, for returning to earlier places.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewPosition {
    pub scroll_top: usize,
    scroll_row: usize,
    scroll_left: usize,
    pub cursor_line: usize,
    pub cursor_col: usize,
}

const POSITION_HISTORY: usize = 64;

/// Where the lines of a view that holds only a part of a text are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineWindow {
    /// The byte of the file each line starts at.
    pub offsets: Vec<u64>,
    /// The number, from zero, of the first line, once it is known.
    pub first_line: Option<u64>,
    pub at_start: bool,
    pub at_end: bool,
}

/// Complete display state for unified Viewer / Editor / Hex / `QuickView` rendering.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
pub struct DocumentViewState {
    pub title: String,
    pub mode: DocumentMode,
    pub encoding_label: String,
    pub line_ending_label: String,
    pub modified: bool,
    pub lines: Vec<String>,
    pub line_byte_starts: Vec<usize>,
    /// Colored byte ranges, in order and without overlaps.
    pub syntax_spans: Vec<SyntaxSpan>,
    pub gutter_marks: Vec<GutterMark>,
    pub outline: Vec<OutlineItem>,
    pub matching_pair: Option<(usize, usize)>,
    pub hex_base_offset: u64,
    /// Bytes per row of the last full-screen hex render; cursor movement follows it.
    hex_row: u16,
    pub hex_cursor_offset: u64,
    pub hex_nibble_high: bool,
    pub hex_bytes: Vec<u8>,
    /// The view hex was opened from; hex is read-only unless that is the Editor.
    pub hex_origin: DocumentMode,
    /// Hex cursor offset when hex was opened, so an unmoved cursor keeps the text position.
    pub hex_entry_offset: u64,
    /// The text can't be edited as it is shown.
    pub preview_only: bool,
    /// The lines are the part of a large file around the view.
    pub window: Option<LineWindow>,
    /// A search is running, which `Esc` stops.
    pub searching: bool,
    pub total_bytes: u64,
    /// The caret of the Editor. The Viewer has none: this is where its searches start.
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub selection_anchor: Option<usize>,
    pub scroll_top: usize,
    /// Wrapped rows of the top line that are above the view; only the Viewer has them.
    scroll_row: usize,
    scroll_left: usize,
    /// Cells of text per row in the last full-screen render of the Viewer.
    text_width: usize,
    pub word_wrap: bool,
    /// The Viewer wraps at word boundaries.
    pub wrap_words: bool,
    /// The Viewer draws a scrollbar.
    pub show_scrollbar: bool,
    /// The Editor draws a scrollbar.
    pub editor_scrollbar: bool,
    /// Where the last render drew the scrollbar, for the mouse.
    scrollbar_rect: Rect,
    /// Only the lines a grep filter kept are shown.
    pub filtered: bool,
    positions: Vec<ViewPosition>,
    seen_position: Option<ViewPosition>,
    pub show_whitespace: bool,
    pub read_only: bool,
    pub tab_size: u8,
    pub expand_tabs: bool,
    /// The Viewer shows line numbers.
    pub show_line_numbers: bool,
    /// The Editor shows line numbers.
    pub editor_line_numbers: bool,
    pub show_git_gutter: bool,
    pub show_title_bar: bool,
    pub show_key_bar: bool,
    pub syntax_palette: SyntaxPalette,
}

impl Default for DocumentViewState {
    fn default() -> Self {
        Self::new("Untitled", DocumentMode::Viewer)
    }
}

impl DocumentViewState {
    #[must_use]
    pub fn new(title: impl Into<String>, mode: DocumentMode) -> Self {
        Self {
            title: title.into(),
            mode,
            encoding_label: "UTF-8".to_owned(),
            line_ending_label: "LF".to_owned(),
            modified: false,
            lines: Vec::new(),
            line_byte_starts: Vec::new(),
            syntax_spans: Vec::new(),
            gutter_marks: Vec::new(),
            outline: Vec::new(),
            matching_pair: None,
            hex_base_offset: 0,
            hex_row: 16,
            hex_cursor_offset: 0,
            hex_nibble_high: true,
            hex_bytes: Vec::new(),
            hex_origin: DocumentMode::Viewer,
            hex_entry_offset: 0,
            preview_only: false,
            window: None,
            searching: false,
            total_bytes: 0,
            cursor_line: 0,
            cursor_col: 0,
            selection_anchor: None,
            scroll_top: 0,
            scroll_row: 0,
            scroll_left: 0,
            text_width: 0,
            word_wrap: false,
            wrap_words: false,
            show_scrollbar: false,
            editor_scrollbar: false,
            scrollbar_rect: Rect::new(0, 0, 0, 0),
            filtered: false,
            positions: Vec::new(),
            seen_position: None,
            show_whitespace: false,
            read_only: false,
            tab_size: 4,
            expand_tabs: false,
            show_line_numbers: false,
            editor_line_numbers: false,
            show_git_gutter: true,
            show_title_bar: true,
            show_key_bar: true,
            syntax_palette: SyntaxPalette::default(),
        }
    }

    #[must_use]
    pub const fn position(&self) -> ViewPosition {
        ViewPosition {
            scroll_top: self.scroll_top,
            scroll_row: self.scroll_row,
            scroll_left: self.scroll_left,
            cursor_line: self.cursor_line,
            cursor_col: self.cursor_col,
        }
    }

    /// Goes to `position` without adding the current one to the history.
    pub fn set_position(&mut self, position: ViewPosition) {
        self.scroll_top = position.scroll_top.min(self.lines.len().saturating_sub(1));
        self.scroll_row = position.scroll_row;
        self.scroll_left = position.scroll_left;
        self.cursor_line = position.cursor_line.min(self.lines.len().saturating_sub(1));
        self.cursor_col = position.cursor_col;
        self.seen_position = Some(self.position());
    }

    /// Moves the remembered positions after `dropped` lines left the start of the window, or
    /// came to it when negative.
    pub fn shift_positions(&mut self, dropped: isize) {
        let shift = |position: &mut ViewPosition| {
            let top = position.scroll_top.checked_add_signed(-dropped)?;
            let cursor = position.cursor_line.checked_add_signed(-dropped)?;
            (position.scroll_top, position.cursor_line) = (top, cursor);
            Some(())
        };
        self.positions
            .retain_mut(|position| shift(position).is_some());
        if let Some(mut seen) = self.seen_position.take()
            && shift(&mut seen).is_some()
        {
            self.seen_position = Some(seen);
        }
    }

    /// Drops the position history; use it when the text is replaced.
    pub fn forget_positions(&mut self) {
        self.positions.clear();
        self.seen_position = None;
    }

    /// Remembers the previous position once the view has scrolled away from it.
    fn record_position(&mut self) {
        let now = self.position();
        let place = |at: ViewPosition| (at.scroll_top, at.scroll_row, at.scroll_left);
        if let Some(seen) = self.seen_position
            && place(seen) != place(now)
        {
            if self.positions.len() == POSITION_HISTORY {
                self.positions.remove(0);
            }
            self.positions.push(seen);
        }
        self.seen_position = Some(now);
    }

    /// Puts the cursor on the text byte `at` and scrolls it into view.
    pub fn show_byte(&mut self, at: usize) {
        self.move_cursor_to_byte(at);
        let context = if self.mode == DocumentMode::Editor {
            4
        } else {
            0
        };
        self.show_cursor(context);
    }

    /// Shows the cursor's row `context` rows below the top. Use after a jump, not to scroll.
    pub fn show_cursor(&mut self, context: usize) {
        self.scroll_top = self.cursor_line;
        self.scroll_row = 0;
        self.scroll_left = 0;
        let glyph = self.lines.get(self.cursor_line).and_then(|line| {
            line_glyphs(line, self.wrap_width(), self.tab(), true, self.wrap_words)
                .nth(self.cursor_col)
        });
        if let Some(glyph) = glyph.filter(|_| self.mode == DocumentMode::Viewer) {
            self.scroll_row = glyph.row;
            if self.text_width > 0 && glyph.col >= self.text_width {
                self.scroll_left = glyph.col - self.text_width / 2;
            }
        }
        self.rows_up(context);
    }

    /// Shows the start of the text.
    pub fn show_start(&mut self) {
        (self.cursor_line, self.cursor_col) = (0, 0);
        self.show_cursor(0);
    }

    /// Shows the end of the text at the bottom of a view of `viewport_rows`.
    pub fn show_end(&mut self, viewport_rows: usize) {
        self.cursor_line = self.lines.len().saturating_sub(1);
        self.cursor_col = 0;
        self.scroll_left = 0;
        self.scroll_top = self.cursor_line;
        self.scroll_row = self.line_rows(self.scroll_top, usize::MAX) - 1;
        self.rows_up(viewport_rows.saturating_sub(1));
    }

    /// Populates text lines and byte offsets from a UTF-8 text string.
    /// Puts in the text after `edit`, keeping colors, outline and git marks on what they belong
    /// to until new ones are known.
    pub fn edit_text(&mut self, text: &str, edit: TextEdit) {
        let old_starts = std::mem::take(&mut self.line_byte_starts);
        self.set_text(text);
        self.syntax_spans.retain_mut(|span| {
            let kept = edit.map_range(span.start_byte, span.end_byte);
            if let Some((start, end)) = kept {
                (span.start_byte, span.end_byte) = (start, end);
            }
            kept.is_some()
        });
        let starts = &self.line_byte_starts;
        let line_of = |offset: usize| {
            starts
                .partition_point(|&start| start <= offset)
                .saturating_sub(1)
        };
        for mark in &mut self.gutter_marks {
            if let Some(&start) = old_starts.get(mark.line) {
                mark.line = line_of(edit.map(start));
            }
        }
        for item in &mut self.outline {
            item.byte_offset = edit.map(item.byte_offset);
            item.line = line_of(item.byte_offset);
        }
    }

    pub fn set_text(&mut self, text: &str) {
        self.total_bytes = text.len() as u64;
        self.lines.clear();
        self.line_byte_starts.clear();
        let mut offset = 0;
        for raw_line in text.split('\n') {
            self.line_byte_starts.push(offset);
            self.lines.push(raw_line.to_owned());
            offset += raw_line.len() + 1;
        }
        if self.lines.is_empty() {
            self.lines.push(String::new());
            self.line_byte_starts.push(0);
        }
    }

    /// Returns the UTF-8 byte offset corresponding to `(cursor_line, cursor_col)`.
    #[must_use]
    pub fn cursor_byte_offset(&self) -> usize {
        let base = self
            .line_byte_starts
            .get(self.cursor_line)
            .copied()
            .unwrap_or(0);
        let Some(line) = self.lines.get(self.cursor_line) else {
            return base;
        };
        let col_bytes = char_to_byte_index(line, self.cursor_col);
        base + col_bytes
    }

    pub fn move_cursor_to_byte(&mut self, offset: usize) {
        let line = self
            .line_byte_starts
            .partition_point(|&start| start <= offset)
            .saturating_sub(1);
        let start = self.line_byte_starts.get(line).copied().unwrap_or(0);
        self.cursor_line = line;
        self.cursor_col = self.lines.get(line).map_or(0, |text| {
            text.char_indices()
                .take_while(|&(idx, _)| idx < offset - start)
                .count()
        });
    }

    pub fn selection_range(&self) -> Option<Range<usize>> {
        let anchor = self.selection_anchor?;
        let cursor = self.cursor_byte_offset();
        (anchor != cursor).then_some(anchor.min(cursor)..anchor.max(cursor))
    }

    pub fn editor_tab_padding(&self) -> usize {
        let offset = self
            .selection_range()
            .map_or_else(|| self.cursor_byte_offset(), |range| range.start);
        let line = self
            .line_byte_starts
            .partition_point(|&start| start <= offset)
            .saturating_sub(1);
        let byte = offset.saturating_sub(self.line_byte_starts.get(line).copied().unwrap_or(0));
        let tab = usize::from(self.tab_size.max(1));
        let col = self.lines.get(line).map_or(0, |text| {
            line_glyphs(text, None, tab, false, false)
                .take_while(|glyph| glyph.byte < byte)
                .last()
                .map_or(0, |glyph| glyph.col + glyph.width)
        });
        tab - col % tab
    }

    /// Handles navigation, editing, and mode-switch keys (`F2` Save, `F4` Hex toggle, `F6` Viewer/Editor toggle, `Esc`/`F10` Close).
    #[allow(clippy::too_many_lines)]
    pub fn handle_input(&mut self, event: &InputEvent, viewport_rows: usize) -> DocumentViewAction {
        if let Some(rows) = self.mouse_scroll(event, viewport_rows) {
            return self.scroll_by(rows, viewport_rows);
        }
        if let InputEvent::Text(text) = event {
            if self.mode == DocumentMode::Viewer && !text.is_empty() {
                self.selection_anchor = None;
                if text == " " {
                    return DocumentViewAction::RepeatSearchForward;
                }
            }
            if self.mode == DocumentMode::Editor && !text.is_empty() {
                return DocumentViewAction::InsertText(text.clone());
            }
            return DocumentViewAction::None;
        }
        let InputEvent::Key { code, modifiers } = *event else {
            return DocumentViewAction::None;
        };
        if let KeyCode::Function(key) = code {
            if modifiers.command {
                return DocumentViewAction::None;
            }
            let Some((_, action)) =
                self.function_binding(KeybarLayer::from_modifiers(modifiers), key)
            else {
                return DocumentViewAction::None;
            };
            if self.mode == DocumentMode::Viewer {
                self.selection_anchor = None;
            }
            match action {
                DocumentViewAction::ToggleWrap => self.word_wrap = !self.word_wrap,
                DocumentViewAction::ToggleWordWrap => {
                    self.wrap_words = !self.wrap_words;
                    self.word_wrap = true;
                }
                DocumentViewAction::ToggleLineNumbers => {
                    self.editor_line_numbers = !self.editor_line_numbers
                }
                DocumentViewAction::ToggleWhitespace => {
                    self.show_whitespace = !self.show_whitespace
                }
                DocumentViewAction::ToggleMode(mode) => {
                    if mode == DocumentMode::Hex {
                        self.hex_origin = self.mode;
                    }
                    self.mode = mode;
                    self.selection_anchor = None;
                }
                DocumentViewAction::SwitchHexAccess => {
                    self.hex_origin = if self.hex_origin == DocumentMode::Editor {
                        DocumentMode::Viewer
                    } else {
                        DocumentMode::Editor
                    };
                }
                _ => {}
            }
            return action;
        }
        let vp = viewport_rows.max(1);
        let max_line = self.lines.len().saturating_sub(1);
        if self.mode == DocumentMode::Editor
            && let Some(action) = self.handle_editor_key(code, modifiers, vp)
        {
            return action;
        }

        if self.mode == DocumentMode::Viewer
            && let Some(action) = self.handle_viewer_key(code, modifiers, vp)
        {
            return action;
        }

        match code {
            KeyCode::Escape if self.searching => DocumentViewAction::CancelSearch,
            KeyCode::Escape if self.filtered => DocumentViewAction::ClearFilter,
            KeyCode::Escape => DocumentViewAction::Close,
            KeyCode::Char('o' | 'O') if modifiers.control && !modifiers.shift => {
                DocumentViewAction::Peek
            }
            KeyCode::Up if self.mode == DocumentMode::Hex => {
                self.hex_cursor_offset = self
                    .hex_cursor_offset
                    .saturating_sub(u64::from(self.hex_row));
                self.hex_nibble_high = true;
                self.maybe_request_hex_page(vp)
            }
            KeyCode::Down if self.mode == DocumentMode::Hex => {
                let max_off = self.total_bytes.saturating_sub(1);
                self.hex_cursor_offset = self
                    .hex_cursor_offset
                    .saturating_add(u64::from(self.hex_row))
                    .min(max_off);
                self.hex_nibble_high = true;
                self.maybe_request_hex_page(vp)
            }
            KeyCode::Left if self.mode == DocumentMode::Hex => {
                self.hex_cursor_offset = self.hex_cursor_offset.saturating_sub(1);
                self.hex_nibble_high = true;
                self.maybe_request_hex_page(vp)
            }
            KeyCode::Right if self.mode == DocumentMode::Hex => {
                let max_off = self.total_bytes.saturating_sub(1);
                self.hex_cursor_offset = self.hex_cursor_offset.saturating_add(1).min(max_off);
                self.hex_nibble_high = true;
                self.maybe_request_hex_page(vp)
            }
            KeyCode::PageUp if self.mode == DocumentMode::Hex => {
                let step = (vp as u64).saturating_mul(u64::from(self.hex_row));
                self.hex_cursor_offset = self.hex_cursor_offset.saturating_sub(step);
                self.hex_nibble_high = true;
                self.maybe_request_hex_page(vp)
            }
            KeyCode::PageDown if self.mode == DocumentMode::Hex => {
                let step = (vp as u64).saturating_mul(u64::from(self.hex_row));
                let max_off = self.total_bytes.saturating_sub(1);
                self.hex_cursor_offset = self.hex_cursor_offset.saturating_add(step).min(max_off);
                self.hex_nibble_high = true;
                self.maybe_request_hex_page(vp)
            }
            KeyCode::Home if self.mode == DocumentMode::Hex => {
                self.hex_cursor_offset = 0;
                self.hex_nibble_high = true;
                self.maybe_request_hex_page(vp)
            }
            KeyCode::End if self.mode == DocumentMode::Hex => {
                self.hex_cursor_offset = self.total_bytes.saturating_sub(1);
                self.hex_nibble_high = true;
                self.maybe_request_hex_page(vp)
            }
            KeyCode::Char(ch)
                if self.mode == DocumentMode::Hex
                    && self.hex_origin == DocumentMode::Editor
                    && !modifiers.control
                    && !modifiers.option
                    && !modifiers.command =>
            {
                if let Some(nibble) = hex_digit_value(ch) {
                    let offset = self.hex_cursor_offset;
                    let high = self.hex_nibble_high;
                    if high {
                        self.hex_nibble_high = false;
                    } else {
                        self.hex_nibble_high = true;
                        let max_off = self.total_bytes.saturating_sub(1);
                        self.hex_cursor_offset = offset.saturating_add(1).min(max_off);
                    }
                    DocumentViewAction::HexWriteNibble {
                        offset,
                        nibble,
                        high,
                    }
                } else {
                    DocumentViewAction::None
                }
            }
            KeyCode::Char('z' | 'Z') if self.mode == DocumentMode::Editor && modifiers.option => {
                DocumentViewAction::RevertGitHunk(self.cursor_line)
            }
            KeyCode::Char('z' | 'Z')
                if (modifiers.control || modifiers.command)
                    && !modifiers.shift
                    && matches!(self.mode, DocumentMode::Editor | DocumentMode::Hex) =>
            {
                DocumentViewAction::Undo
            }
            KeyCode::Char('y' | 'Y')
                if (modifiers.control || modifiers.command)
                    && matches!(self.mode, DocumentMode::Editor | DocumentMode::Hex) =>
            {
                DocumentViewAction::Redo
            }
            KeyCode::Char('z' | 'Z')
                if (modifiers.control || modifiers.command)
                    && modifiers.shift
                    && matches!(self.mode, DocumentMode::Editor | DocumentMode::Hex) =>
            {
                DocumentViewAction::Redo
            }
            KeyCode::Char('o' | 'O')
                if modifiers.control && modifiers.shift && !self.outline.is_empty() =>
            {
                let next_idx = self
                    .outline
                    .iter()
                    .position(|item| item.line > self.cursor_line)
                    .unwrap_or(0);
                let target_line = self.outline[next_idx].line.min(max_line);
                self.cursor_line = target_line;
                self.cursor_col = 0;
                if self.mode == DocumentMode::Viewer {
                    self.show_cursor(4);
                } else {
                    self.sync_scroll(vp);
                }
                DocumentViewAction::JumpToOutline(target_line)
            }
            KeyCode::Enter if self.mode == DocumentMode::Editor => {
                DocumentViewAction::InsertNewline
            }
            KeyCode::Backspace if self.mode == DocumentMode::Editor => {
                DocumentViewAction::Backspace
            }
            KeyCode::Char(ch)
                if self.mode == DocumentMode::Editor
                    && !modifiers.control
                    && !modifiers.option
                    && !modifiers.command =>
            {
                DocumentViewAction::InsertText(ch.to_string())
            }
            other
                if self.mode == DocumentMode::Editor
                    && !modifiers.control
                    && !modifiers.option
                    && !modifiers.command =>
            {
                if let Some(ch) = other.keypad_ascii_char() {
                    DocumentViewAction::InsertText(ch.to_string())
                } else {
                    DocumentViewAction::None
                }
            }
            _ => DocumentViewAction::None,
        }
    }

    /// Keys only the Viewer has: scrolling, the search selection, going back and the
    /// neighbouring files.
    fn handle_viewer_key(
        &mut self,
        code: KeyCode,
        mods: Modifiers,
        viewport: usize,
    ) -> Option<DocumentViewAction> {
        use DocumentViewAction as Action;
        let primary = (mods.any_control() || mods.command) && !mods.any_option();
        let copy = primary && matches!(code, KeyCode::Char('c' | 'C') | KeyCode::Insert);
        if let Some(range) = self.selection_range() {
            if copy {
                return Some(Action::CopySelection);
            }
            if mods.shift && !primary && matches!(code, KeyCode::Left | KeyCode::Right) {
                self.extend_selection(range, code == KeyCode::Left);
                return Some(Action::CursorMoved);
            }
            self.selection_anchor = None;
        }
        let page = isize::try_from(viewport).unwrap_or(isize::MAX);
        let columns = if mods.any_control() || mods.any_option() {
            20
        } else {
            1
        };
        match code {
            KeyCode::Up => Some(self.scroll_by(-1, viewport)),
            KeyCode::Down => Some(self.scroll_by(1, viewport)),
            KeyCode::PageUp => Some(self.scroll_by(-page, viewport)),
            KeyCode::PageDown => Some(self.scroll_by(page, viewport)),
            KeyCode::Left => Some(self.scroll_sideways(-columns, viewport)),
            KeyCode::Right => Some(self.scroll_sideways(columns, viewport)),
            KeyCode::Home if self.window.is_some() => Some(Action::TextStart),
            KeyCode::End if self.window.is_some() => Some(Action::TextEnd),
            KeyCode::Home => {
                self.show_start();
                Some(Action::CursorMoved)
            }
            KeyCode::End => {
                self.show_end(viewport);
                Some(Action::CursorMoved)
            }
            KeyCode::Char(' ') if mods == Modifiers::NONE => Some(Action::RepeatSearchForward),
            KeyCode::Char('u' | 'U') if primary => Some(Action::CursorMoved),
            KeyCode::Char('z' | 'Z') if primary && !mods.shift => Some(self.go_back()),
            KeyCode::Backspace if mods.any_option() => Some(self.go_back()),
            KeyCode::Char('s' | 'S') if primary && !mods.shift => {
                self.show_scrollbar = !self.show_scrollbar;
                Some(Action::ToggleScrollbar)
            }
            KeyCode::KeypadPlus => Some(Action::NextFile),
            KeyCode::KeypadMinus => Some(Action::PreviousFile),
            _ => None,
        }
    }

    fn go_back(&mut self) -> DocumentViewAction {
        if let Some(position) = self.positions.pop() {
            self.set_position(position);
        }
        DocumentViewAction::CursorMoved
    }

    /// Grows the selection by one character; the cursor stays at its start.
    fn extend_selection(&mut self, range: Range<usize>, leftward: bool) {
        let text_end = self.line_byte_starts.last().copied().unwrap_or(0)
            + self.lines.last().map_or(0, String::len);
        let (mut start, mut end) = (range.start, range.end);
        if leftward && start > 0 {
            self.move_cursor_to_byte(start);
            if self.cursor_col > 0 {
                self.cursor_col -= 1;
            } else if self.cursor_line > 0 {
                self.cursor_line -= 1;
                self.cursor_col = self.lines[self.cursor_line].chars().count();
            }
            start = self.cursor_byte_offset();
        } else if !leftward && end < text_end {
            self.move_cursor_to_byte(end);
            let line = &self.lines[self.cursor_line];
            end += line
                .get(char_to_byte_index(line, self.cursor_col)..)
                .and_then(|rest| rest.chars().next())
                .map_or(1, char::len_utf8);
        }
        self.selection_anchor = Some(end);
        self.move_cursor_to_byte(start);
    }

    fn handle_editor_key(
        &mut self,
        code: KeyCode,
        mods: Modifiers,
        viewport: usize,
    ) -> Option<DocumentViewAction> {
        use DocumentViewAction as Action;
        if let KeyCode::Char(ch) = code {
            let ch = ch.to_ascii_lowercase();
            if (mods.any_control() || mods.command) && !mods.any_option() && !mods.shift {
                return Some(match ch {
                    'a' => {
                        self.selection_anchor = Some(0);
                        self.move_cursor_to_byte(self.total_bytes as usize);
                        Action::CursorMoved
                    }
                    'x' => Action::CutSelection,
                    'c' => Action::CopySelection,
                    'v' => Action::PasteRequested,
                    'u' if !mods.command => {
                        self.selection_anchor = None;
                        Action::Refresh
                    }
                    'y' if !mods.command => Action::DeleteLine,
                    'd' if !mods.command => Action::DuplicateLine,
                    'f' if !mods.command => Action::InsertPath,
                    'l' if !mods.command => {
                        self.read_only = !self.read_only;
                        Action::Refresh
                    }
                    _ => return None,
                });
            }
            if mods.any_option() && !mods.any_control() && !mods.command && !mods.shift {
                return Some(match ch {
                    'i' => Action::Indent(true),
                    'u' => Action::Indent(false),
                    'w' => {
                        self.word_wrap = !self.word_wrap;
                        Action::ToggleWrap
                    }
                    _ => return None,
                });
            }
        }
        match code {
            KeyCode::Delete => return Some(Action::DeleteForward),
            KeyCode::Tab if mods == Modifiers::NONE => return Some(Action::InsertTab),
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown => {}
            _ => return None,
        }

        let offset = self.cursor_byte_offset();
        if mods.shift {
            self.selection_anchor.get_or_insert(offset);
        } else if let Some(range) = self.selection_range().filter(|_| mods == Modifiers::NONE) {
            match code {
                KeyCode::Left => self.move_cursor_to_byte(range.start),
                KeyCode::Right => self.move_cursor_to_byte(range.end),
                _ => {}
            }
            self.selection_anchor = None;
            if matches!(code, KeyCode::Left | KeyCode::Right) {
                return Some(Action::CursorMoved);
            }
        } else {
            self.selection_anchor = None;
        }

        let last_line = self.lines.len().saturating_sub(1);
        let line = self.lines.get(self.cursor_line).map_or("", String::as_str);
        let control = mods.any_control();
        match code {
            KeyCode::Home if control => self.move_cursor_to_byte(0),
            KeyCode::End if control => self.move_cursor_to_byte(self.total_bytes as usize),
            KeyCode::Up if mods.command => self.move_cursor_to_byte(0),
            KeyCode::Down if mods.command => self.move_cursor_to_byte(self.total_bytes as usize),
            KeyCode::Home | KeyCode::Left if code == KeyCode::Home || mods.command => {
                self.cursor_col = 0
            }
            KeyCode::End | KeyCode::Right if code == KeyCode::End || mods.command => {
                self.cursor_col = line.chars().count()
            }
            KeyCode::Left if self.cursor_col == 0 && self.cursor_line > 0 => {
                self.cursor_line -= 1;
                self.cursor_col = self.lines[self.cursor_line].chars().count();
            }
            KeyCode::Right
                if self.cursor_col == line.chars().count() && self.cursor_line < last_line =>
            {
                self.cursor_line += 1;
                self.cursor_col = 0;
            }
            KeyCode::Left if control || mods.any_option() => {
                self.cursor_col = prev_word_boundary(line, self.cursor_col)
            }
            KeyCode::Right if control || mods.any_option() => {
                self.cursor_col = next_word_boundary(line, self.cursor_col)
            }
            KeyCode::Left => self.cursor_col = self.cursor_col.saturating_sub(1),
            KeyCode::Right => self.cursor_col = (self.cursor_col + 1).min(line.chars().count()),
            KeyCode::Up => self.cursor_line = self.cursor_line.saturating_sub(1),
            KeyCode::Down => self.cursor_line = (self.cursor_line + 1).min(last_line),
            KeyCode::PageUp => self.cursor_line = self.cursor_line.saturating_sub(viewport),
            KeyCode::PageDown => self.cursor_line = (self.cursor_line + viewport).min(last_line),
            _ => unreachable!(),
        }
        self.clamp_cursor_col();
        self.sync_scroll(viewport);
        Some(Action::CursorMoved)
    }

    pub(crate) fn function_binding(
        &self,
        layer: KeybarLayer,
        key: u8,
    ) -> Option<(&'static str, DocumentViewAction)> {
        use DocumentViewAction as Action;
        Some(match (layer, key) {
            (KeybarLayer::Normal, 2) if self.mode == DocumentMode::Viewer => {
                let label = if self.word_wrap {
                    "Unwrap"
                } else if self.wrap_words {
                    "WWrap"
                } else {
                    "Wrap"
                };
                (label, Action::ToggleWrap)
            }
            (KeybarLayer::Shift, 2) if self.mode == DocumentMode::Viewer => {
                let label = if self.wrap_words { "Wrap" } else { "WWrap" };
                (label, Action::ToggleWordWrap)
            }
            (KeybarLayer::Control, 7) if self.mode == DocumentMode::Viewer => {
                ("Grep", Action::GrepRequested)
            }
            (KeybarLayer::Control, 10) if self.mode == DocumentMode::Viewer => {
                ("Locate", Action::LocateFile)
            }
            (KeybarLayer::Normal, 2)
                if self.mode == DocumentMode::Hex && self.hex_origin != DocumentMode::Editor =>
            {
                return None;
            }
            (KeybarLayer::Normal, 2) => ("Save", Action::SaveRequested),
            (KeybarLayer::Shift, 2) if self.mode == DocumentMode::Editor => {
                ("Save As", Action::SaveAsRequested)
            }
            (KeybarLayer::Normal, 3) if self.mode == DocumentMode::Editor => {
                ("Wrap", Action::ToggleWrap)
            }
            (KeybarLayer::Control, 3) if self.mode == DocumentMode::Editor => {
                ("Line Nos", Action::ToggleLineNumbers)
            }
            (KeybarLayer::Normal, 4) if self.mode == DocumentMode::Hex => {
                ("Text", Action::ToggleMode(self.hex_origin))
            }
            (KeybarLayer::Normal, 4) => ("Hex", Action::ToggleMode(DocumentMode::Hex)),
            (KeybarLayer::Normal, 5) if self.mode == DocumentMode::Editor => {
                ("Spaces", Action::ToggleWhitespace)
            }
            (KeybarLayer::Shift, 5) if self.mode == DocumentMode::Editor => {
                ("Tab Size", Action::ConfigureTabSize)
            }
            (KeybarLayer::Control, 5) if self.mode == DocumentMode::Editor => {
                ("Tabs", Action::ToggleExpandTabs)
            }
            (KeybarLayer::Normal, 5) => ("Goto", Action::GotoRequested),
            (KeybarLayer::Normal, 6) if self.mode == DocumentMode::Hex => {
                let label = if self.hex_origin == DocumentMode::Editor {
                    "View"
                } else {
                    "Edit"
                };
                (label, Action::SwitchHexAccess)
            }
            (KeybarLayer::Normal, 6) if self.mode == DocumentMode::Viewer => {
                ("Edit", Action::ToggleMode(DocumentMode::Editor))
            }
            (KeybarLayer::Normal, 6) => ("View", Action::ToggleMode(DocumentMode::Viewer)),
            (KeybarLayer::Normal, 7) => ("Search", Action::SearchRequested),
            (KeybarLayer::Normal, 8) if self.mode == DocumentMode::Editor => {
                ("Enc", Action::EncodingRequested)
            }
            (KeybarLayer::Normal, 8) => ("Enc", Action::CycleEncoding),
            (KeybarLayer::Shift, 8) => ("Charset", Action::EncodingRequested),
            (KeybarLayer::Option, 8) if self.mode != DocumentMode::Hex => {
                ("Goto", Action::GotoRequested)
            }
            (KeybarLayer::Normal, 9) if self.mode == DocumentMode::Editor => {
                ("Menu", Action::OpenEditorMenu)
            }
            (KeybarLayer::Normal, 10) => ("Quit", Action::Close),
            (KeybarLayer::Shift, 10) if self.mode == DocumentMode::Editor => {
                ("Save+Quit", Action::SaveAndClose)
            }
            (KeybarLayer::Control, 10) if self.mode == DocumentMode::Editor => {
                ("Locate", Action::LocateFile)
            }
            (KeybarLayer::Shift, 7) => ("Next", Action::RepeatSearchForward),
            (KeybarLayer::Option, 7) => ("Prev", Action::RepeatSearchBackward),
            (KeybarLayer::Control, 7) if self.mode == DocumentMode::Editor => {
                ("Replace", Action::ReplaceRequested)
            }
            _ => return None,
        })
    }

    /// First shown row and total rows, as the scrollbar counts them.
    fn scroll_position(&self) -> (usize, usize) {
        if self.mode == DocumentMode::Hex {
            let row = u64::from(self.hex_row);
            let count = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
            (
                count(self.hex_base_offset / row),
                count(self.total_bytes.div_ceil(row).max(1)),
            )
        } else if let Some(window) = &self.window {
            let count = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
            let top = window.offsets.get(self.scroll_top).copied().unwrap_or(0);
            (count(top), count(self.total_bytes.max(1)))
        } else {
            (self.scroll_top, self.lines.len())
        }
    }

    /// How far the view is through the text: nothing above it is 0%, its end on screen 100%.
    fn viewed_percent(&self, rows: usize) -> u64 {
        let ends = self.rows_below_top(rows + 1) <= rows;
        let starts = (self.scroll_top, self.scroll_row) == (0, 0);
        if let Some(window) = &self.window {
            if window.at_start && starts {
                0
            } else if window.at_end && ends {
                100
            } else {
                let top = window.offsets.get(self.scroll_top).copied().unwrap_or(0);
                top.saturating_mul(100) / self.total_bytes.max(1)
            }
        } else if starts {
            0
        } else if ends {
            100
        } else {
            let last_top = self.lines.len().saturating_sub(rows).max(1);
            (self.scroll_top * 100 / last_top).min(99) as u64
        }
    }

    /// Rows the wheel or a click on the scrollbar asks to move by.
    fn mouse_scroll(&self, event: &InputEvent, viewport_rows: usize) -> Option<isize> {
        let page = isize::try_from(viewport_rows.max(1)).unwrap_or(isize::MAX);
        match *event {
            InputEvent::Scroll { delta_y, .. } if delta_y != 0 => {
                Some(if delta_y > 0 { -3 } else { 3 })
            }
            InputEvent::MouseDown {
                col,
                row,
                button: MouseButton::Left,
                ..
            } if self.scrollbar_rect.contains(col, row) => {
                let bar = self.scrollbar_rect;
                if row == bar.y {
                    return Some(-1);
                }
                if row + 1 == bar.bottom() {
                    return Some(1);
                }
                let (position, total) = self.scroll_position();
                let track = usize::from(bar.height.saturating_sub(2)).max(1);
                let thumb = position.min(total.saturating_sub(1)) * (track - 1)
                    / total.saturating_sub(1).max(1);
                let clicked = usize::from(row - bar.y - 1);
                match clicked.cmp(&thumb) {
                    Ordering::Less => Some(-page),
                    Ordering::Greater => Some(page),
                    Ordering::Equal => Some(0),
                }
            }
            _ => None,
        }
    }

    const fn tab(&self) -> usize {
        if self.tab_size == 0 {
            1
        } else {
            self.tab_size as usize
        }
    }

    /// Cells the Viewer wraps at. The Editor scrolls by whole lines.
    fn wrap_width(&self) -> Option<usize> {
        (self.word_wrap && self.mode == DocumentMode::Viewer && self.text_width > 0)
            .then_some(self.text_width)
    }

    /// Rows line `index` takes, counting no further than `most`.
    fn line_rows(&self, index: usize, most: usize) -> usize {
        let Some(wrap) = self.wrap_width() else {
            return 1;
        };
        self.lines.get(index).map_or(1, |line| {
            line_glyphs(line, Some(wrap), self.tab(), false, self.wrap_words)
                .take_while(|glyph| glyph.row < most)
                .last()
                .map_or(1, |glyph| glyph.row + 1)
        })
    }

    /// Rows from the top of the view to the end of the text, counting no further than `most`.
    fn rows_below_top(&self, most: usize) -> usize {
        let mut rows = 0;
        let mut above = self.scroll_row;
        for index in self.scroll_top..self.lines.len() {
            if rows >= most {
                break;
            }
            rows += self
                .line_rows(index, above + most - rows)
                .saturating_sub(above);
            above = 0;
        }
        rows
    }

    /// The last line a view of `viewport` rows shows a part of.
    fn last_shown_line(&self, viewport: usize) -> usize {
        let mut rows = 0;
        let mut above = self.scroll_row;
        for index in self.scroll_top..self.lines.len() {
            rows += self
                .line_rows(index, above + viewport - rows)
                .saturating_sub(above);
            above = 0;
            if rows >= viewport {
                return index;
            }
        }
        self.lines.len().saturating_sub(1)
    }

    fn rows_up(&mut self, mut rows: usize) {
        while rows > self.scroll_row && self.scroll_top > 0 {
            rows -= self.scroll_row + 1;
            self.scroll_top -= 1;
            self.scroll_row = self.line_rows(self.scroll_top, usize::MAX) - 1;
        }
        self.scroll_row = self.scroll_row.saturating_sub(rows);
    }

    /// The text must have at least `rows` more rows below the top.
    fn rows_down(&mut self, mut rows: usize) {
        while rows > 0 {
            let wanted = self.scroll_row + rows;
            let shown = self.line_rows(self.scroll_top, wanted + 1);
            if wanted < shown {
                self.scroll_row = wanted;
                return;
            }
            rows = wanted - shown;
            self.scroll_top += 1;
            self.scroll_row = 0;
        }
    }

    /// Scrolls the view. The Editor's caret stays on screen; the Viewer's place in the text
    /// becomes the top line once it is off screen.
    fn scroll_by(&mut self, rows: isize, viewport_rows: usize) -> DocumentViewAction {
        let viewport = viewport_rows.max(1);
        if self.mode == DocumentMode::Hex {
            let step = (rows.unsigned_abs() as u64).saturating_mul(u64::from(self.hex_row));
            let last = self.total_bytes.saturating_sub(1);
            self.hex_cursor_offset = if rows < 0 {
                self.hex_cursor_offset.saturating_sub(step)
            } else {
                self.hex_cursor_offset.saturating_add(step).min(last)
            };
            self.hex_nibble_high = true;
            return self.maybe_request_hex_page(viewport_rows);
        }
        self.selection_anchor = None;
        let step = rows.unsigned_abs();
        if rows < 0 {
            self.rows_up(step);
        } else {
            let below = self.rows_below_top(viewport + step);
            self.rows_down(below.saturating_sub(viewport));
        }
        let shown = self.scroll_top..=self.last_shown_line(viewport);
        if self.mode == DocumentMode::Editor {
            self.cursor_line = self.cursor_line.clamp(*shown.start(), *shown.end());
            self.clamp_cursor_col();
        } else if !shown.contains(&self.cursor_line) {
            (self.cursor_line, self.cursor_col) = (self.scroll_top, 0);
        }
        DocumentViewAction::CursorMoved
    }

    /// Scrolls the unwrapped lines of the Viewer, as far as the end of the longest one shown.
    fn scroll_sideways(&mut self, columns: isize, viewport: usize) -> DocumentViewAction {
        let wanted = self.scroll_left.saturating_add_signed(columns);
        if columns < 0 {
            self.scroll_left = wanted;
        } else if !self.word_wrap {
            let end = wanted + self.text_width;
            let widest = self.lines[self.scroll_top..]
                .iter()
                .take(viewport)
                .filter_map(|line| {
                    line_glyphs(line, None, self.tab(), false, false)
                        .take_while(|glyph| glyph.col < end)
                        .last()
                })
                .map(|glyph| glyph.col + glyph.width)
                .max()
                .unwrap_or(0);
            let furthest = widest.saturating_sub(self.text_width);
            self.scroll_left = self.scroll_left.max(wanted.min(furthest));
        }
        DocumentViewAction::CursorMoved
    }

    /// Takes the text width of this render and keeps the scroll position inside the text.
    fn fit_scroll(&mut self, rect: Rect) {
        if self.mode == DocumentMode::Hex {
            return;
        }
        self.text_width = usize::from(rect.right().saturating_sub(self.text_x(rect)));
        self.scroll_top = self.scroll_top.min(self.lines.len().saturating_sub(1));
        let rows = self.line_rows(self.scroll_top, self.scroll_row + 1);
        self.scroll_row = self.scroll_row.min(rows - 1);
        if self.wrap_width().is_some() {
            self.scroll_left = 0;
        }
    }

    /// Name and state for the left of the title, then the droppable and the fixed right fields.
    fn title_fields(&self, rows: usize) -> (String, Vec<String>, Vec<String>) {
        let mod_flag = if self.modified { "*" } else { "" };
        let mut state = mod_flag.to_owned();
        let mut extras = Vec::new();
        let locked = self.read_only || self.preview_only;
        let fields = match self.mode {
            DocumentMode::Hex => {
                state.push_str("   Hex");
                if locked && self.hex_origin == DocumentMode::Editor {
                    extras.push("[Read Only]".to_owned());
                }
                vec![format!("0x{:08X}", self.hex_cursor_offset)]
            }
            DocumentMode::Editor => {
                if locked {
                    extras.push("[Read Only]".to_owned());
                }
                let indent = if self.expand_tabs { "Spaces" } else { "Tabs" };
                extras.push(self.line_ending_label.clone());
                extras.push(format!("{indent}: {}", self.tab_size));
                vec![
                    self.encoding_label.clone(),
                    format!("Ln {}/{}", self.cursor_line + 1, self.lines.len()),
                    format!("Col {}", self.cursor_col + 1),
                    format!("{}%", self.cursor_line * 100 / self.lines.len().max(1)),
                ]
            }
            DocumentMode::Viewer => {
                if self.filtered {
                    state.push_str(" [Grep]");
                }
                extras.push(self.line_ending_label.clone());
                let percent = self.viewed_percent(rows);
                vec![self.encoding_label.clone(), format!("{percent}%")]
            }
        };
        (state, extras, fields)
    }

    fn render_title(&self, grid: &mut CellGrid, bounds: Rect, colors: DocumentColors, rows: usize) {
        let title_rect = Rect::new(bounds.x, bounds.y, bounds.width, 1);
        fill_rect(grid, title_rect, ' ', colors.status.fg, colors.status.bg, 0);
        let indent = u16::from(self.mode != DocumentMode::Editor);
        let (state, mut extras, fields) = self.title_fields(rows);
        let width = usize::from(bounds.width.saturating_sub(indent + 2));
        let left_width = self.title.chars().count() + state.chars().count();
        let joined = |extras: &[String]| {
            extras
                .iter()
                .chain(&fields)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("   ")
        };
        let mut right = joined(&extras);
        while left_width + right.chars().count() + 3 > width && extras.pop().is_some() {
            right = joined(&extras);
        }
        let right_width = right.chars().count().min(width);
        let room = width
            .saturating_sub(right_width + 3 + state.chars().count())
            .max(8);
        let left = format!("{}{state}", end_of(&self.title, room));
        let mut put = |col: u16, text: &str| {
            put_str_clipped(
                grid,
                title_rect,
                col,
                bounds.y,
                text,
                colors.status.fg,
                colors.status.bg,
                0,
            );
        };
        put(bounds.x + indent, &left);
        let right_width = u16::try_from(right_width).unwrap_or(0);
        put(bounds.right().saturating_sub(right_width + 2), &right);
    }

    fn maybe_request_hex_page(&self, viewport_rows: usize) -> DocumentViewAction {
        let vp_bytes = (viewport_rows.max(1) as u64).saturating_mul(u64::from(self.hex_row));
        let loaded_end = self.hex_base_offset + self.hex_bytes.len() as u64;
        if self.hex_cursor_offset < self.hex_base_offset
            || self.hex_cursor_offset >= loaded_end
            || self.hex_cursor_offset >= self.hex_base_offset + vp_bytes
        {
            let aligned = (self.hex_cursor_offset / 16) * 16;
            DocumentViewAction::HexPageRequested(aligned)
        } else {
            DocumentViewAction::CursorMoved
        }
    }

    fn clamp_cursor_col(&mut self) {
        let line_chars = self
            .lines
            .get(self.cursor_line)
            .map_or(0, |l| l.chars().count());
        self.cursor_col = self.cursor_col.min(line_chars);
    }

    fn sync_scroll(&mut self, viewport_rows: usize) {
        if self.cursor_line < self.scroll_top {
            self.scroll_top = self.cursor_line;
        } else if self.cursor_line >= self.scroll_top + viewport_rows {
            self.scroll_top = self.cursor_line + 1 - viewport_rows;
        }
    }

    /// Renders full-screen Viewer / Editor / Hex workspace with status bar and bottom keybar.
    pub fn render_fullscreen(
        &mut self,
        grid: &mut CellGrid,
        bounds: Rect,
        painter: &ChromePainter<'_>,
    ) {
        let labels = std::array::from_fn(|index| {
            let layer = KeybarLayer::Normal;
            let key = u8::try_from(index + 1).expect("function key fits u8");
            layer
                .global_label(key)
                .or_else(|| self.function_binding(layer, key).map(|(label, _)| label))
                .unwrap_or("")
        });
        let _ = self.render_with_keybar(grid, bounds, painter, labels);
    }

    pub(crate) fn render_with_keybar(
        &mut self,
        grid: &mut CellGrid,
        bounds: Rect,
        painter: &ChromePainter<'_>,
        labels: [&str; FUNCTION_KEYS],
    ) -> Option<(u16, u16)> {
        if bounds.width < 20 || bounds.height < 4 {
            return None;
        }
        let palette = painter.palette();

        let title_h = u16::from(self.show_title_bar);
        let keybar_h = u16::from(self.show_key_bar);

        let colors = if self.mode == DocumentMode::Editor {
            palette.editor
        } else {
            palette.viewer
        };

        // Top status bar
        let body_rect = Rect::new(
            bounds.x,
            bounds.y + title_h,
            bounds.width,
            bounds.height.saturating_sub(title_h + keybar_h),
        );
        let reading = self.mode == DocumentMode::Viewer
            || (self.mode == DocumentMode::Hex && self.hex_origin == DocumentMode::Viewer);
        let mut text_rect = body_rect;
        let scrollbar = if reading {
            self.show_scrollbar
        } else {
            self.editor_scrollbar
        };
        self.scrollbar_rect = Rect::new(0, 0, 0, 0);
        if scrollbar && text_rect.width > 1 {
            text_rect.width -= 1;
            self.scrollbar_rect = Rect::new(text_rect.right(), body_rect.y, 1, body_rect.height);
        }
        if self.mode == DocumentMode::Hex {
            self.hex_row = hex_row_bytes(text_rect.width);
        }
        self.fit_scroll(text_rect);
        if self.show_title_bar {
            self.render_title(grid, bounds, colors, usize::from(body_rect.height));
        }
        let (left, top, cursor) = match self.mode {
            DocumentMode::Editor => self.editor_viewport(text_rect),
            DocumentMode::Hex => (0, 0, self.hex_cursor(text_rect)),
            DocumentMode::Viewer => (self.scroll_left, self.scroll_row, None),
        };
        if !self.scrollbar_rect.is_empty() {
            let (position, total) = self.scroll_position();
            painter.draw_vscrollbar(
                grid,
                text_rect.right(),
                body_rect.y,
                body_rect.height,
                position,
                total,
                colors.scrollbar,
            );
        }
        self.render_body(grid, text_rect, painter, colors, left, top);
        if self.mode == DocumentMode::Viewer {
            self.record_position();
        }

        if self.show_key_bar {
            painter.draw_keybar(grid, bounds.bottom() - 1, labels);
        }
        cursor
    }

    /// Renders only the document body (usable inside both full-screen views and `QuickView`).
    pub fn render_embedded(&self, grid: &mut CellGrid, rect: Rect, painter: &ChromePainter<'_>) {
        let palette = painter.palette();
        let panel = DocumentColors {
            text: ColorPair::new(self.syntax_palette.plain, palette.panel_box.bg),
            selected: palette.dialog_edit_selected,
            status: palette.panel_title_selected,
            line_number: ColorPair::new(palette.panel_text_highlight.fg, palette.panel_box.bg),
            scrollbar: palette.panel_box,
        };
        self.render_body(grid, rect, painter, panel, 0, 0);
    }

    fn render_body(
        &self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: &ChromePainter<'_>,
        colors: DocumentColors,
        left: usize,
        top: usize,
    ) {
        if rect.is_empty() {
            return;
        }
        let palette = painter.palette();
        let bg = colors.text.bg;
        fill_rect(grid, rect, ' ', colors.text.fg, bg, 0);

        if self.mode == DocumentMode::Hex {
            self.render_hex_body(grid, rect, bg, palette.panel_text_highlight);
        } else {
            self.render_text_body(grid, rect, colors, left, top);
        }
    }

    fn has_line_numbers(&self) -> bool {
        if self.mode == DocumentMode::Editor {
            self.editor_line_numbers
        } else {
            self.show_line_numbers
        }
    }

    /// Cells of the line number column: the largest number and a space.
    fn number_width(&self) -> u16 {
        if !self.has_line_numbers() {
            return 0;
        }
        let first = self
            .window
            .as_ref()
            .and_then(|window| window.first_line)
            .unwrap_or(0);
        let last = first.saturating_add(self.lines.len() as u64).max(1);
        u16::try_from(last.ilog10() + 1).unwrap_or(u16::MAX).max(4) + 1
    }

    fn text_x(&self, rect: Rect) -> u16 {
        rect.x
            .saturating_add(u16::from(self.show_git_gutter) + self.number_width())
    }

    fn editor_viewport(&mut self, rect: Rect) -> (usize, usize, Option<(u16, u16)>) {
        let text_x = self.text_x(rect);
        let width = usize::from(rect.right().saturating_sub(text_x));
        let height = usize::from(rect.height);
        if width == 0 || height == 0 || self.cursor_line >= self.lines.len() {
            return (0, 0, None);
        }
        self.sync_scroll(height);
        let tab = usize::from(self.tab_size.max(1));
        let wrap = self.word_wrap.then_some(width);
        let line = &self.lines[self.cursor_line];
        let cursor = line_glyphs(line, wrap, tab, true, false)
            .nth(self.cursor_col)
            .expect("cursor is within the editor line");
        let (left, top, row) = if self.word_wrap {
            let rows_before: usize = self.lines[self.scroll_top..self.cursor_line]
                .iter()
                .map(|line| {
                    line_glyphs(line, wrap, tab, false, false)
                        .last()
                        .map_or(1, |g| g.row + 1)
                })
                .sum();
            let row = rows_before + cursor.row;
            (0, row.saturating_sub(height - 1), row)
        } else {
            self.scroll_left = self
                .scroll_left
                .clamp(cursor.col.saturating_sub(width - 1), cursor.col);
            (self.scroll_left, 0, self.cursor_line - self.scroll_top)
        };
        (
            left,
            top,
            Some((
                text_x + (cursor.col - left) as u16,
                rect.y + (row - top) as u16,
            )),
        )
    }

    fn render_text_body(
        &self,
        grid: &mut CellGrid,
        rect: Rect,
        colors: DocumentColors,
        left: usize,
        top: usize,
    ) {
        let gutter_w: u16 = u16::from(self.show_git_gutter);
        let text_x = self.text_x(rect);
        let text_w = rect.right().saturating_sub(text_x);
        if text_w == 0 {
            return;
        }
        let number_w = self.number_width();
        // Line numbers of a window stay blank until its place in the file is known.
        let first_number = self
            .window
            .as_ref()
            .map_or(Some(0), |window| window.first_line);
        let bg = colors.text.bg;
        let lineno_fg = colors.line_number.fg;
        let words = self.wrap_words && self.mode == DocumentMode::Viewer;
        let selection = (self.mode != DocumentMode::Hex)
            .then(|| self.selection_range())
            .flatten();
        let pair = self
            .matching_pair
            .filter(|_| self.mode == DocumentMode::Editor);
        let wrap = self.word_wrap.then_some(usize::from(text_w));
        let tab = usize::from(self.tab_size.max(1));
        let end_row = top + usize::from(rect.height);
        let right = left + usize::from(text_w);

        let mut display_row = 0;
        'lines: for (line_idx, line) in self.lines.iter().enumerate().skip(self.scroll_top) {
            if display_row >= end_row {
                break;
            }
            let y = rect.y + display_row.saturating_sub(top) as u16;

            // Git Gutter column
            if display_row >= top && self.show_git_gutter {
                if let Some(mark) = self.gutter_marks.iter().find(|m| m.line == line_idx) {
                    let (ch, fg) = match mark.kind {
                        GutterKind::Added => ("+", RgbColor::rgb(0x55, 0xFF, 0x55)),
                        GutterKind::Modified => ("~", RgbColor::rgb(0xFF, 0xFF, 0x55)),
                        GutterKind::DeletedAbove => ("▾", RgbColor::rgb(0xFF, 0x55, 0x55)),
                    };
                    put_str_clipped(grid, Rect::new(rect.x, y, 1, 1), rect.x, y, ch, fg, bg, 0);
                }
            }

            // Line number column
            if display_row >= top && number_w > 0 {
                let digits = usize::from(number_w - 1);
                let num = first_number.map_or_else(
                    || " ".repeat(digits + 1),
                    |first| format!("{:>digits$} ", first + line_idx as u64 + 1),
                );
                put_str_clipped(
                    grid,
                    Rect::new(rect.x + gutter_w, y, number_w, 1),
                    rect.x + gutter_w,
                    y,
                    &num,
                    lineno_fg,
                    colors.line_number.bg,
                    0,
                );
            }

            let line_start_byte = self.line_byte_starts.get(line_idx).copied().unwrap_or(0);
            let caret_at_end = self.mode == DocumentMode::Editor
                && line_idx == self.cursor_line
                && self.cursor_byte_offset() == line_start_byte + line.len();
            let mut line_rows = 1;
            let mut line_end_col = 0;
            for glyph in line_glyphs(line, wrap, tab, caret_at_end, words) {
                let row = display_row + glyph.row;
                if row >= end_row {
                    break 'lines;
                }
                line_rows = glyph.row + 1;
                if glyph.col >= right {
                    break;
                }
                line_end_col = glyph.col + glyph.width;
                if row < top || glyph.width == 0 || glyph.col + glyph.width <= left {
                    continue;
                }
                let cur_y = rect.y + (row - top) as u16;
                let line_clip = Rect::new(text_x, cur_y, text_w, 1);
                let abs_byte = line_start_byte + glyph.byte;
                let (fg, cell_bg) = if selection
                    .as_ref()
                    .is_some_and(|range| range.contains(&abs_byte))
                {
                    (colors.selected.fg, colors.selected.bg)
                } else if pair.is_some_and(|(a, b)| abs_byte == a || abs_byte == b) {
                    (
                        self.color_at_byte(abs_byte),
                        self.syntax_palette.pair_match_bg,
                    )
                } else {
                    (self.color_at_byte(abs_byte), bg)
                };
                let col = text_x + glyph.col.saturating_sub(left) as u16;
                if glyph.ch == '\t' {
                    let end = (glyph.col + glyph.width).min(right);
                    let visible_width = end - glyph.col.max(left);
                    fill_rect(
                        grid,
                        Rect::new(col, cur_y, visible_width as u16, 1),
                        ' ',
                        fg,
                        cell_bg,
                        0,
                    );
                    if self.show_whitespace && glyph.col >= left {
                        put_str_clipped(grid, line_clip, col, cur_y, "→", fg, cell_bg, 0);
                    }
                    continue;
                }
                if glyph.col < left {
                    continue;
                }
                let ch = if self.show_whitespace && glyph.ch == ' ' && glyph.byte < line.len() {
                    '·'
                } else {
                    glyph.ch
                };
                let mut buf = [0_u8; 4];
                put_str_clipped(
                    grid,
                    line_clip,
                    col,
                    cur_y,
                    ch.encode_utf8(&mut buf),
                    fg,
                    cell_bg,
                    0,
                );
            }
            if !caret_at_end
                && line_idx + 1 < self.lines.len()
                && selection
                    .as_ref()
                    .is_some_and(|range| range.contains(&(line_start_byte + line.len())))
                && (left..right).contains(&line_end_col)
                && display_row + line_rows - 1 >= top
            {
                let col = text_x + (line_end_col - left) as u16;
                let row = rect.y + (display_row + line_rows - 1 - top) as u16;
                fill_rect(
                    grid,
                    Rect::new(col, row, 1, 1),
                    ' ',
                    colors.selected.fg,
                    colors.selected.bg,
                    0,
                );
            }
            display_row += line_rows;
        }
    }

    /// Cell of the hex digit the next typed nibble replaces, when it is on screen.
    fn hex_cursor(&self, rect: Rect) -> Option<(u16, u16)> {
        let relative = self.hex_cursor_offset.checked_sub(self.hex_base_offset)?;
        let row = u16::try_from(relative / u64::from(self.hex_row)).ok()?;
        let byte_col = u16::try_from(relative % u64::from(self.hex_row)).ok()?;
        let col = rect.x + HEX_ADDRESS_WIDTH + byte_col * 3 + u16::from(!self.hex_nibble_high);
        (row < rect.height && col < rect.right()).then_some((col, rect.y + row))
    }

    fn render_hex_body(&self, grid: &mut CellGrid, rect: Rect, bg: RgbColor, accent: ColorPair) {
        let row_bytes = usize::from(hex_row_bytes(rect.width));
        for row_off in 0..rect.height {
            let chunk_start = usize::from(row_off) * row_bytes;
            if chunk_start >= self.hex_bytes.len() && row_off > 0 {
                break;
            }
            let chunk_end = (chunk_start + row_bytes).min(self.hex_bytes.len());
            let slice = if chunk_start < self.hex_bytes.len() {
                &self.hex_bytes[chunk_start..chunk_end]
            } else {
                &[]
            };
            let addr = self.hex_base_offset + chunk_start as u64;
            let mut hex_part = String::with_capacity(48);
            let mut ascii_part = String::with_capacity(16);
            for i in 0..row_bytes {
                if let Some(&b) = slice.get(i) {
                    let _ = write!(hex_part, "{b:02X} ");
                    let ch = if (0x20..=0x7E).contains(&b) {
                        char::from(b)
                    } else {
                        '.'
                    };
                    ascii_part.push(ch);
                } else {
                    hex_part.push_str("   ");
                    ascii_part.push(' ');
                }
            }
            let y = rect.y + row_off;
            let addr_str = format!("{addr:08X}: ");
            let row_rect = Rect::new(rect.x, y, rect.width, 1);
            let after_addr =
                put_str_clipped(grid, row_rect, rect.x, y, &addr_str, accent.fg, bg, 0);
            let after_hex = put_str_clipped(
                grid,
                row_rect,
                after_addr,
                y,
                &hex_part,
                self.syntax_palette.plain,
                bg,
                0,
            );
            let _ = put_str_clipped(
                grid,
                row_rect,
                after_hex,
                y,
                &format!("| {ascii_part}"),
                self.syntax_palette.string,
                bg,
                0,
            );
        }
    }

    fn color_at_byte(&self, byte_offset: usize) -> RgbColor {
        // `syntax_spans` are in order and do not overlap.
        let after = self
            .syntax_spans
            .partition_point(|span| span.start_byte <= byte_offset);
        let role = self.syntax_spans[..after]
            .last()
            .filter(|span| byte_offset < span.end_byte)
            .map_or(SyntaxRole::Plain, |span| span.role);
        self.syntax_palette.color_for(role)
    }
}

struct LineGlyph {
    byte: usize,
    ch: char,
    row: usize,
    col: usize,
    width: usize,
}

fn line_glyphs(
    line: &str,
    wrap: Option<usize>,
    tab: usize,
    include_end: bool,
    words: bool,
) -> impl Iterator<Item = LineGlyph> + '_ {
    line.char_indices()
        .chain(include_end.then_some((line.len(), ' ')))
        .scan((0, 0, false), move |(row, col, space), (byte, ch)| {
            let word_start = *space && !ch.is_whitespace();
            *space = ch.is_whitespace();
            if let Some(limit) = wrap.filter(|_| words && word_start && *col > 0) {
                let word: usize = line[byte..]
                    .chars()
                    .take_while(|next| !next.is_whitespace())
                    .map(|next| usize::from(char_display_width(next)))
                    .sum();
                // A word longer than a row is cut where it overflows.
                if *col + word > limit && word <= limit {
                    *row += 1;
                    *col = 0;
                }
            }
            let cells = |col| {
                if ch == '\t' {
                    tab - col % tab
                } else {
                    usize::from(char_display_width(ch))
                }
            };
            let mut width = cells(*col);
            // A space that overflows a word-wrapped row is not carried to the next one.
            if words && ch == ' ' && wrap.is_some_and(|limit| *col >= limit) {
                return Some(None);
            }
            if let Some(limit) = wrap {
                if *col > 0 && (*col >= limit || *col + width > limit) {
                    *row += 1;
                    *col = 0;
                    width = cells(0);
                }
                if ch == '\t' {
                    width = width.min(limit);
                }
            }
            let glyph = LineGlyph {
                byte,
                ch,
                row: *row,
                col: *col,
                width,
            };
            *col += width;
            Some(Some(glyph))
        })
        .flatten()
}

fn hex_digit_value(ch: char) -> Option<u8> {
    match ch {
        '0'..='9' => Some((ch as u8) - b'0'),
        'a'..='f' => Some((ch as u8) - b'a' + 10),
        'A'..='F' => Some((ch as u8) - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::extract_plain_text;
    use crate::chrome::ThemePalette;

    #[test]
    fn renders_syntax_git_gutter_and_hex_modes() {
        let mut doc = DocumentViewState::new("main.rs", DocumentMode::Editor);
        doc.editor_line_numbers = true;
        doc.set_text("fn main() {\n    let x = 42;\n}");
        doc.syntax_spans = vec![SyntaxSpan {
            start_byte: 0,
            end_byte: 2,
            role: SyntaxRole::Keyword,
        }];
        doc.gutter_marks = vec![GutterMark {
            line: 1,
            kind: GutterKind::Added,
        }];
        doc.hex_bytes = b"fn main()".to_vec();

        let palette = ThemePalette::nu8_default();
        let painter = ChromePainter::new(&palette);
        let mut grid = CellGrid::new(80, 12);
        let bounds = Rect::new(0, 0, 80, 12);

        doc.render_fullscreen(&mut grid, bounds, &painter);
        let text = extract_plain_text(&grid, bounds);
        assert!(text.contains("main.rs"));
        assert!(text.contains("+   2     let x = 42;"));

        doc.outline = vec![OutlineItem {
            label: "main".into(),
            kind: "fn",
            line: 0,
            byte_offset: 0,
        }];
        let edited = "// new\nfn main() {\n    let x = 42;\n}";
        let edit = TextEdit::between("fn main() {\n    let x = 42;\n}", edited).unwrap();
        doc.edit_text(edited, edit);
        assert_eq!(doc.lines.len(), 4);
        assert_eq!(
            (doc.syntax_spans[0].start_byte, doc.syntax_spans[0].end_byte),
            (7, 9)
        );
        assert_eq!(doc.gutter_marks[0].line, 2);
        assert_eq!((doc.outline[0].line, doc.outline[0].byte_offset), (1, 7));

        doc.set_text(&"日".repeat(800));
        doc.cursor_col = 800;
        let labels = [""; FUNCTION_KEYS];
        assert_eq!(
            doc.render_with_keybar(&mut grid, bounds, &painter, labels),
            Some((79, 1))
        );
        doc.word_wrap = true;
        let (col, row) = doc
            .render_with_keybar(&mut grid, bounds, &painter, labels)
            .expect("wrapped caret");
        assert_eq!(row, bounds.bottom() - 2);
        assert!((6..80).contains(&col));

        // Switch to Hex mode via F4.
        let action = doc.handle_input(
            &InputEvent::Key {
                code: KeyCode::Function(4),
                modifiers: f9_contracts::Modifiers::NONE,
            },
            10,
        );
        assert_eq!(action, DocumentViewAction::ToggleMode(DocumentMode::Hex));
        doc.render_fullscreen(&mut grid, bounds, &painter);
        let hex_text = extract_plain_text(&grid, bounds);
        assert!(hex_text.contains("00000000: 66 6E 20 6D 61 69 6E 28 29"));

        // A narrow view shows eight bytes a row, and the cursor moves by as many.
        doc.hex_bytes = b"abcdefghijklmnopqrstuvwx".to_vec();
        doc.total_bytes = 24;
        let narrow = Rect::new(0, 0, 60, 8);
        doc.render_fullscreen(&mut grid, narrow, &painter);
        let narrow_text = extract_plain_text(&grid, narrow);
        assert!(narrow_text.contains("68 | abcdefgh"), "{narrow_text}");
        assert!(narrow_text.contains("00000008: 69"), "{narrow_text}");
        let down = InputEvent::Key {
            code: KeyCode::Down,
            modifiers: f9_contracts::Modifiers::NONE,
        };
        doc.handle_input(&down, 10);
        assert_eq!(doc.hex_cursor_offset, 8);
        doc.render_fullscreen(&mut grid, bounds, &painter);
        assert!(extract_plain_text(&grid, bounds).contains("70 | abcdefghijklmnop"));

        let mut editor = DocumentViewState::new("README.md", DocumentMode::Editor);
        editor.set_text(&"line\n".repeat(30));
        editor.encoding_label = "UTF-8".to_owned();
        editor.line_ending_label = "LF".to_owned();
        editor.editor_scrollbar = true;
        editor.cursor_line = 6;
        let wide = Rect::new(0, 0, 70, 12);
        editor.render_fullscreen(&mut grid, wide, &painter);
        let title = |grid: &CellGrid, width| extract_plain_text(grid, Rect::new(0, 0, width, 1));
        let shown = title(&grid, 70);
        assert!(shown.starts_with("README.md "), "{shown}");
        assert!(
            shown.contains("LF   Tabs: 4   UTF-8   Ln 7/31   Col 1   19%"),
            "{shown}"
        );
        // A narrow window drops the tab width and line ending first.
        editor.render_fullscreen(&mut grid, Rect::new(0, 0, 48, 12), &painter);
        let shown = title(&grid, 48);
        assert!(shown.contains("README.md"), "{shown}");
        assert!(!shown.contains("Tabs"), "{shown}");
        assert!(shown.contains("UTF-8   Ln 7/31   Col 1   19%"), "{shown}");

        // The scrollbar answers the mouse: its bottom arrow scrolls a line, the wheel three.
        editor.render_fullscreen(&mut grid, wide, &painter);
        let click = |row| InputEvent::MouseDown {
            col: 69,
            row,
            button: MouseButton::Left,
            modifiers: f9_contracts::Modifiers::NONE,
        };
        editor.handle_input(&click(10), 10);
        assert_eq!(editor.scroll_top, 1);
        editor.handle_input(
            &InputEvent::Scroll {
                col: 3,
                row: 3,
                delta_y: -1,
            },
            10,
        );
        assert_eq!((editor.scroll_top, editor.cursor_line), (4, 6));
        editor.handle_input(&click(9), 10);
        assert_eq!((editor.scroll_top, editor.cursor_line), (14, 14));

        let mut viewer = DocumentViewState::new("notes.txt", DocumentMode::Viewer);
        viewer.set_text("alpha beta gamma");
        viewer.show_line_numbers = true;
        let narrow = Rect::new(0, 0, 20, 6);
        let press = |viewer: &mut DocumentViewState, key, shift| {
            viewer.handle_input(
                &InputEvent::Key {
                    code: KeyCode::Function(key),
                    modifiers: f9_contracts::Modifiers {
                        shift,
                        ..f9_contracts::Modifiers::NONE
                    },
                },
                10,
            )
        };
        let label =
            |viewer: &DocumentViewState, layer| viewer.function_binding(layer, 2).unwrap().0;
        assert_eq!(label(&viewer, KeybarLayer::Normal), "Wrap");
        press(&mut viewer, 2, false);
        assert_eq!(label(&viewer, KeybarLayer::Normal), "Unwrap");
        viewer.render_fullscreen(&mut grid, narrow, &painter);
        assert!(extract_plain_text(&grid, narrow).contains("alpha beta g"));
        press(&mut viewer, 2, true);
        assert_eq!(label(&viewer, KeybarLayer::Shift), "Wrap");
        viewer.render_fullscreen(&mut grid, narrow, &painter);
        let wrapped = extract_plain_text(&grid, narrow);
        assert!(!wrapped.contains("beta g"), "{wrapped}");
        assert!(wrapped.contains("gamma"), "{wrapped}");
    }

    #[test]
    fn viewer_keys_scroll_the_view_at_once() {
        let palette = ThemePalette::nu8_default();
        let painter = ChromePainter::new(&palette);
        let bounds = Rect::new(0, 0, 20, 7);
        let mut grid = CellGrid::new(20, 7);
        let mut viewer = DocumentViewState::new("notes.txt", DocumentMode::Viewer);
        viewer.show_line_numbers = false;
        viewer.show_git_gutter = false;
        let lines: Vec<String> = (0..12).map(|line| format!("({line})")).collect();
        viewer.set_text(&lines.join("\n"));
        viewer.render_fullscreen(&mut grid, bounds, &painter);
        let mut press = |viewer: &mut DocumentViewState, code, control| {
            let modifiers = f9_contracts::Modifiers {
                control,
                ..f9_contracts::Modifiers::NONE
            };
            viewer.handle_input(&InputEvent::Key { code, modifiers }, 5);
            viewer.render_fullscreen(&mut grid, bounds, &painter);
            extract_plain_text(&grid, Rect::new(0, 1, 20, 5))
                .lines()
                .map(|row| row.trim_end().to_owned())
                .collect::<Vec<_>>()
        };
        for (code, top) in [
            (KeyCode::Down, 1),
            (KeyCode::Down, 2),
            (KeyCode::Up, 1),
            (KeyCode::PageDown, 6),
            (KeyCode::PageDown, 7),
            (KeyCode::Down, 7),
            (KeyCode::PageUp, 2),
            (KeyCode::End, 7),
            (KeyCode::Home, 0),
            (KeyCode::Up, 0),
        ] {
            let rows = press(&mut viewer, code, false);
            assert_eq!(rows[0], format!("({top})"), "{code:?}");
            assert_eq!(rows[4], format!("({})", top + 4), "{code:?}");
        }

        viewer.cursor_line = 11;
        viewer.show_cursor(1);
        assert_eq!(press(&mut viewer, KeyCode::Down, false)[0], "(10)");

        let letters: String = ('a'..='z').cycle().take(130).collect();
        viewer.set_text(&format!("{letters}\nlast"));
        viewer.show_start();
        assert_eq!(
            press(&mut viewer, KeyCode::Right, false)[0],
            &letters[1..21]
        );
        assert_eq!(
            press(&mut viewer, KeyCode::Right, true)[0],
            &letters[21..41]
        );
        assert_eq!(press(&mut viewer, KeyCode::Left, true)[0], &letters[1..21]);
        for _ in 0..8 {
            press(&mut viewer, KeyCode::Right, true);
        }
        assert_eq!(
            press(&mut viewer, KeyCode::Right, false)[0],
            &letters[110..]
        );

        press(&mut viewer, KeyCode::Function(2), false);
        assert_eq!(
            press(&mut viewer, KeyCode::Down, false)[0],
            &letters[20..40]
        );
        assert_eq!(press(&mut viewer, KeyCode::Up, false)[0], &letters[..20]);
        let rows = press(&mut viewer, KeyCode::End, false);
        assert_eq!(
            (rows[0].as_str(), rows[4].as_str()),
            (&letters[60..80], "last")
        );
        assert_eq!(viewer.viewed_percent(5), 100);
        viewer.cursor_line = 0;
        viewer.cursor_col = 105;
        viewer.show_cursor(0);
        assert_eq!(press(&mut viewer, KeyCode::Up, false)[0], &letters[80..100]);
        press(&mut viewer, KeyCode::Function(2), false);
        viewer.show_cursor(0);
        assert!(press(&mut viewer, KeyCode::Left, false)[0].contains(&letters[105..108]));
    }
}
