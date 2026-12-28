//! Clean TOML-backed theme specification types (preserving full NU8 / Classic visual fidelity).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::grid::RgbColor;

/// Visual chrome style for F9 windows, panels, and dialogs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChromeStyle {
    #[default]
    Classic,
    Nu8,
    F9,
    Custom,
}

/// Rendering mode for a custom 1-cell PUA glyph (`U+E000..=U+E0FF`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlyphMode {
    #[default]
    Vector,
    Mask,
    Rgba,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlyphSpec {
    pub mode: GlyphMode,
    #[serde(default)]
    pub file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeFontSpec {
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub bundled: Option<String>,
    #[serde(default)]
    pub size: Option<u16>,
    #[serde(default = "default_true")]
    pub allow_user_override: bool,
}

impl Default for ThemeFontSpec {
    fn default() -> Self {
        Self {
            family: None,
            bundled: None,
            size: None,
            allow_user_override: true,
        }
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeChromeSpec {
    #[serde(default)]
    pub style: ChromeStyle,
    #[serde(default)]
    pub procedural_box_drawing: bool,
    #[serde(default)]
    pub button_shadows: bool,
    #[serde(default)]
    pub graphical_controls: bool,
    #[serde(default)]
    pub graphical_scrollbars: bool,
    #[serde(default)]
    pub thin_panel_top: bool,
    #[serde(default)]
    pub pixel_art_scaling: bool,
}

/// Foreground and background truecolor pair for a UI or syntax role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeColorPair {
    pub fg: String,
    pub bg: String,
}

impl ThemeColorPair {
    pub fn fg_rgb(&self) -> Option<RgbColor> {
        RgbColor::from_hex(&self.fg)
    }

    pub fn bg_rgb(&self) -> Option<RgbColor> {
        RgbColor::from_hex(&self.bg)
    }
}

/// Canonical name of the base file/folder highlighting rule from which all other rules inherit.
pub const DEFAULT_HIGHLIGHT_RULE_NAME: &str = "Default";

/// Attribute bitmask constants matching theme highlighting rules.
pub mod highlight_attr {
    pub const READ_ONLY: u32 = 0x0000_0001;
    pub const HIDDEN: u32 = 0x0000_0002;
    pub const SYSTEM: u32 = 0x0000_0004;
    pub const DIRECTORY: u32 = 0x0000_0010;
    pub const BLOCK_DEVICE: u32 = 0x0000_0040;
    pub const SYMLINK: u32 = 0x0000_0400;
    pub const BROKEN_SYMLINK: u32 = 0x0020_0000;
    pub const EXECUTABLE: u32 = 0x0040_0000;
    pub const CHAR_DEVICE: u32 = 0x0080_0000;
    pub const FIFO: u32 = 0x0100_0000;
    pub const SOCKET: u32 = 0x0200_0000;
    pub const HARDLINKS: u32 = 0x0800_0000;
}

/// Visual state of a panel row when resolving highlight colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HighlightState {
    Normal = 0,
    Selected = 1,
    Cursor = 2,
    SelectedCursor = 3,
}

impl HighlightState {
    #[must_use]
    pub const fn from_flags(is_cur: bool, is_sel: bool) -> Self {
        match (is_cur, is_sel) {
            (false, false) => Self::Normal,
            (false, true) => Self::Selected,
            (true, false) => Self::Cursor,
            (true, true) => Self::SelectedCursor,
        }
    }
}

/// Color target within a highlighted panel row (`File` name/columns or leading `Mark`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HighlightTarget {
    File,
    Mark,
}

/// Per-slot text style flags for a [`HighlightRule`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightSlotStyle {
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default)]
    pub strikeout: bool,
    #[serde(default)]
    pub inverse: bool,
}

impl HighlightSlotStyle {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.bold && !self.underline && !self.strikeout && !self.inverse
    }
}

/// File highlighting rule inside `highlight.toml`.
/// `None` color fields inherit from the panel base color or preceding `continue_processing` rules.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightRule {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mask: String,
    #[serde(default)]
    pub ignore_mask: bool,
    #[serde(default = "default_true")]
    pub mask_ignore_case: bool,
    #[serde(default)]
    pub continue_processing: bool,
    #[serde(default)]
    pub use_size: bool,
    #[serde(default)]
    pub size_above: String,
    #[serde(default)]
    pub size_below: String,
    #[serde(default)]
    pub include_attributes: u32,
    #[serde(default)]
    pub exclude_attributes: u32,
    #[serde(default)]
    pub mark: String,
    #[serde(default)]
    pub indent: u8,
    #[serde(default = "default_true")]
    pub mark_inherit: bool,
    #[serde(default)]
    pub mark_add: bool,
    #[serde(default)]
    pub normal_fg: Option<String>,
    #[serde(default)]
    pub normal_bg: Option<String>,
    #[serde(default)]
    pub selected_fg: Option<String>,
    #[serde(default)]
    pub selected_bg: Option<String>,
    #[serde(default)]
    pub cursor_fg: Option<String>,
    #[serde(default)]
    pub cursor_bg: Option<String>,
    #[serde(default)]
    pub selected_cursor_fg: Option<String>,
    #[serde(default)]
    pub selected_cursor_bg: Option<String>,
    #[serde(default)]
    pub mark_normal_fg: Option<String>,
    #[serde(default)]
    pub mark_normal_bg: Option<String>,
    #[serde(default)]
    pub mark_selected_fg: Option<String>,
    #[serde(default)]
    pub mark_selected_bg: Option<String>,
    #[serde(default)]
    pub mark_cursor_fg: Option<String>,
    #[serde(default)]
    pub mark_cursor_bg: Option<String>,
    #[serde(default)]
    pub mark_selected_cursor_fg: Option<String>,
    #[serde(default)]
    pub mark_selected_cursor_bg: Option<String>,
    #[serde(default)]
    pub normal_style: Option<HighlightSlotStyle>,
    #[serde(default)]
    pub selected_style: Option<HighlightSlotStyle>,
    #[serde(default)]
    pub cursor_style: Option<HighlightSlotStyle>,
    #[serde(default)]
    pub selected_cursor_style: Option<HighlightSlotStyle>,
    #[serde(default)]
    pub mark_normal_style: Option<HighlightSlotStyle>,
    #[serde(default)]
    pub mark_selected_style: Option<HighlightSlotStyle>,
    #[serde(default)]
    pub mark_cursor_style: Option<HighlightSlotStyle>,
    #[serde(default)]
    pub mark_selected_cursor_style: Option<HighlightSlotStyle>,
}

impl Default for HighlightRule {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            mask: String::new(),
            ignore_mask: false,
            mask_ignore_case: true,
            continue_processing: false,
            use_size: false,
            size_above: String::new(),
            size_below: String::new(),
            include_attributes: 0,
            exclude_attributes: 0,
            mark: String::new(),
            indent: 0,
            mark_inherit: true,
            mark_add: false,
            normal_fg: None,
            normal_bg: None,
            selected_fg: None,
            selected_bg: None,
            cursor_fg: None,
            cursor_bg: None,
            selected_cursor_fg: None,
            selected_cursor_bg: None,
            mark_normal_fg: None,
            mark_normal_bg: None,
            mark_selected_fg: None,
            mark_selected_bg: None,
            mark_cursor_fg: None,
            mark_cursor_bg: None,
            mark_selected_cursor_fg: None,
            mark_selected_cursor_bg: None,
            normal_style: None,
            selected_style: None,
            cursor_style: None,
            selected_cursor_style: None,
            mark_normal_style: None,
            mark_selected_style: None,
            mark_cursor_style: None,
            mark_selected_cursor_style: None,
        }
    }
}

impl HighlightRule {
    #[must_use]
    pub fn is_default_rule(&self) -> bool {
        self.name
            .trim()
            .eq_ignore_ascii_case(DEFAULT_HIGHLIGHT_RULE_NAME)
    }

    #[must_use]
    pub fn fg_hex(&self, target: HighlightTarget, state: HighlightState) -> Option<&str> {
        match (target, state) {
            (HighlightTarget::File, HighlightState::Normal) => self.normal_fg.as_deref(),
            (HighlightTarget::File, HighlightState::Selected) => self.selected_fg.as_deref(),
            (HighlightTarget::File, HighlightState::Cursor) => self.cursor_fg.as_deref(),
            (HighlightTarget::File, HighlightState::SelectedCursor) => {
                self.selected_cursor_fg.as_deref()
            }
            (HighlightTarget::Mark, HighlightState::Normal) => self.mark_normal_fg.as_deref(),
            (HighlightTarget::Mark, HighlightState::Selected) => self.mark_selected_fg.as_deref(),
            (HighlightTarget::Mark, HighlightState::Cursor) => self.mark_cursor_fg.as_deref(),
            (HighlightTarget::Mark, HighlightState::SelectedCursor) => {
                self.mark_selected_cursor_fg.as_deref()
            }
        }
    }

    #[must_use]
    pub fn bg_hex(&self, target: HighlightTarget, state: HighlightState) -> Option<&str> {
        match (target, state) {
            (HighlightTarget::File, HighlightState::Normal) => self.normal_bg.as_deref(),
            (HighlightTarget::File, HighlightState::Selected) => self.selected_bg.as_deref(),
            (HighlightTarget::File, HighlightState::Cursor) => self.cursor_bg.as_deref(),
            (HighlightTarget::File, HighlightState::SelectedCursor) => {
                self.selected_cursor_bg.as_deref()
            }
            (HighlightTarget::Mark, HighlightState::Normal) => self.mark_normal_bg.as_deref(),
            (HighlightTarget::Mark, HighlightState::Selected) => self.mark_selected_bg.as_deref(),
            (HighlightTarget::Mark, HighlightState::Cursor) => self.mark_cursor_bg.as_deref(),
            (HighlightTarget::Mark, HighlightState::SelectedCursor) => {
                self.mark_selected_cursor_bg.as_deref()
            }
        }
    }

    #[must_use]
    pub const fn slot_style(
        &self,
        target: HighlightTarget,
        state: HighlightState,
    ) -> Option<HighlightSlotStyle> {
        match (target, state) {
            (HighlightTarget::File, HighlightState::Normal) => self.normal_style,
            (HighlightTarget::File, HighlightState::Selected) => self.selected_style,
            (HighlightTarget::File, HighlightState::Cursor) => self.cursor_style,
            (HighlightTarget::File, HighlightState::SelectedCursor) => self.selected_cursor_style,
            (HighlightTarget::Mark, HighlightState::Normal) => self.mark_normal_style,
            (HighlightTarget::Mark, HighlightState::Selected) => self.mark_selected_style,
            (HighlightTarget::Mark, HighlightState::Cursor) => self.mark_cursor_style,
            (HighlightTarget::Mark, HighlightState::SelectedCursor) => {
                self.mark_selected_cursor_style
            }
        }
    }
}

/// Parses human-readable highlight rule size bounds (e.g. `512`, `10K`, `1M`, `2G`, `1T`).
#[must_use]
pub fn parse_highlight_size(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    let stripped = upper.strip_suffix('B').unwrap_or(&upper);
    let (num_str, mult) = if let Some(n) = stripped.strip_suffix('K') {
        (n, 1024_u64)
    } else if let Some(n) = stripped.strip_suffix('M') {
        (n, 1024_u64 * 1024)
    } else if let Some(n) = stripped.strip_suffix('G') {
        (n, 1024_u64 * 1024 * 1024)
    } else if let Some(n) = stripped.strip_suffix('T') {
        (n, 1024_u64 * 1024 * 1024 * 1024)
    } else {
        (stripped, 1_u64)
    };
    let val = num_str.trim().parse::<u64>().ok()?;
    val.checked_mul(mult)
}

/// Metadata header for a single-file F9 visual theme (`<Theme Name>.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeManifest {
    #[serde(default = "default_schema")]
    pub schema: u32,
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub font: ThemeFontSpec,
    #[serde(default)]
    pub chrome: ThemeChromeSpec,
    #[serde(default)]
    pub glyphs: BTreeMap<String, GlyphSpec>,
}

/// UI chrome and syntax palette mapping roles to RGB hex pairs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeColorsFile {
    #[serde(default)]
    pub ui: BTreeMap<String, ThemeColorPair>,
    #[serde(default)]
    pub syntax: BTreeMap<String, ThemeColorPair>,
}

/// Ordered panel file/folder highlighting rules starting with the base `"Default"` rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeHighlightFile {
    #[serde(default)]
    pub rules: Vec<HighlightRule>,
}

impl ThemeHighlightFile {
    /// Returns the base `"Default"` file/folder highlighting rule when present.
    #[must_use]
    pub fn default_rule(&self) -> Option<&HighlightRule> {
        self.rules.iter().find(|r| r.is_default_rule())
    }
}

/// Complete loaded visual theme ready for `f9-tui` and Swift `ConsoleView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeSpec {
    pub manifest: ThemeManifest,
    pub colors: ThemeColorsFile,
    pub highlights: ThemeHighlightFile,
}

const fn default_true() -> bool {
    true
}

const fn default_schema() -> u32 {
    3
}
