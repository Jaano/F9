//! Clean TOML configuration DTOs owned by `f9-core` and edited by `SwiftUI` Config UI via `f9-ffi`.

use serde::{Deserialize, Serialize};

pub const CONFIG_SCHEMA_VERSION: u32 = 1;

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemSettings {
    pub sudo_enabled: bool,
    pub sudo_password_expiration_secs: u32,
    pub sudo_confirm_modify: bool,
    pub delete_to_trash: bool,
    pub find_use_spotlight: bool,
    pub save_history: bool,
    pub history_limit: usize,
    pub auto_save_setup: bool,
}

impl Default for SystemSettings {
    fn default() -> Self {
        Self {
            sudo_enabled: false,
            sudo_password_expiration_secs: 900,
            sudo_confirm_modify: true,
            delete_to_trash: true,
            find_use_spotlight: true,
            save_history: true,
            history_limit: 512,
            auto_save_setup: false,
        }
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelSettings {
    pub parent_at_root_opens_location: bool,
    pub tree_auto_change_folder: bool,
    pub show_hidden: bool,
    pub highlight_files: bool,
    pub select_folders: bool,
    pub auto_update_enabled: bool,
    pub auto_update_limit: usize,
    pub show_column_titles: bool,
    pub show_panel_status: bool,
    pub show_panel_totals: bool,
    pub show_free_space: bool,
    pub show_panel_scrollbar: bool,
    pub show_sort_mode: bool,
}

impl Default for PanelSettings {
    fn default() -> Self {
        Self {
            parent_at_root_opens_location: true,
            tree_auto_change_folder: false,
            show_hidden: true,
            highlight_files: true,
            select_folders: false,
            auto_update_enabled: true,
            auto_update_limit: 2000,
            show_column_titles: true,
            show_panel_status: true,
            show_panel_totals: true,
            show_free_space: true,
            show_panel_scrollbar: false,
            show_sort_mode: true,
        }
    }
}

/// How the insertion point of F9's own text inputs is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputCursorShape {
    #[default]
    Underline,
    Block,
}

/// Allowed values of [`InterfaceSettings::panel_console_lines`].
pub const PANEL_CONSOLE_LINES: std::ops::RangeInclusive<u8> = 1..=10;

/// Default theme name applied when user configuration is empty or omitted.
pub const DEFAULT_THEME_NAME: &str = "F9 Classic";

/// Default of [`InterfaceSettings::dark_theme`].
pub const DEFAULT_DARK_THEME_NAME: &str = "F9 Gold";

/// When a chosen theme is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeSlot {
    /// In both macOS appearances, while the theme does not follow them.
    Always,
    Light,
    Dark,
}

impl ThemeSlot {
    pub const ALL: [Self; 3] = [Self::Always, Self::Light, Self::Dark];
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InterfaceSettings {
    pub theme: String,
    /// Whether `light_theme` and `dark_theme` replace `theme`, by the macOS appearance.
    pub theme_follows_system: bool,
    pub light_theme: String,
    pub dark_theme: String,
    pub show_key_bar: bool,
    pub show_menu_bar: bool,
    /// Console rows below the panels, the command line included; see [`PANEL_CONSOLE_LINES`].
    pub panel_console_lines: u8,
    pub blink_input_cursor: bool,
    pub input_cursor_shape: InputCursorShape,
    pub console_font_name: Option<String>,
    pub console_font_size: Option<u16>,
    pub mouse_enabled: bool,
}

impl Default for InterfaceSettings {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME_NAME.to_owned(),
            theme_follows_system: false,
            light_theme: DEFAULT_THEME_NAME.to_owned(),
            dark_theme: DEFAULT_DARK_THEME_NAME.to_owned(),
            show_key_bar: true,
            show_menu_bar: false,
            panel_console_lines: 3,
            blink_input_cursor: true,
            input_cursor_shape: InputCursorShape::Underline,
            console_font_name: None,
            console_font_size: None,
            mouse_enabled: true,
        }
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorSettings {
    pub tab_size: u8,
    pub expand_tabs: bool,
    pub auto_indent: bool,
    pub syntax_highlighting: bool,
    pub git_gutter: bool,
    pub line_numbers: bool,
    pub scrollbar: bool,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            tab_size: 4,
            expand_tabs: false,
            auto_indent: true,
            syntax_highlighting: true,
            git_gutter: true,
            line_numbers: false,
            scrollbar: true,
        }
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalSettings {
    pub shell_path: String,
    pub shell_args: Vec<String>,
    pub command_separator: bool,
    /// Panel command-line prompt used while the shell's own prompt is unavailable.
    pub prompt_format: String,
    pub scrollback_lines: usize,
    pub confirm_multiline_paste: bool,
    pub bracketed_paste: bool,
    pub alt_as_meta: bool,
}

/// Mirrors the common zsh prompt `%n@%m %1~ %# `.
pub const DEFAULT_PROMPT_FORMAT: &str = "$u@$n $w % ";

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            shell_path: String::new(),
            shell_args: Vec::new(),
            command_separator: true,
            prompt_format: DEFAULT_PROMPT_FORMAT.to_owned(),
            scrollback_lines: 10_000,
            confirm_multiline_paste: true,
            bracketed_paste: true,
            alt_as_meta: true,
        }
    }
}

/// Root `settings.toml` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub schema: u32,
    pub system: SystemSettings,
    pub panels: PanelSettings,
    pub interface: InterfaceSettings,
    pub editor: EditorSettings,
    pub viewer: ViewerSettings,
    pub terminal: TerminalSettings,
    pub copy: CopySettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_theme: Option<ActiveThemeSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_light_theme: Option<ActiveThemeSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_dark_theme: Option<ActiveThemeSnapshot>,
}

impl AppSettings {
    /// The slot in use while macOS shows its dark or light appearance.
    #[must_use]
    pub const fn theme_slot(&self, dark: bool) -> ThemeSlot {
        match (self.interface.theme_follows_system, dark) {
            (false, _) => ThemeSlot::Always,
            (true, false) => ThemeSlot::Light,
            (true, true) => ThemeSlot::Dark,
        }
    }

    #[must_use]
    pub fn theme_name(&self, slot: ThemeSlot) -> &str {
        match slot {
            ThemeSlot::Always => &self.interface.theme,
            ThemeSlot::Light => &self.interface.light_theme,
            ThemeSlot::Dark => &self.interface.dark_theme,
        }
    }

    pub const fn theme_name_mut(&mut self, slot: ThemeSlot) -> &mut String {
        match slot {
            ThemeSlot::Always => &mut self.interface.theme,
            ThemeSlot::Light => &mut self.interface.light_theme,
            ThemeSlot::Dark => &mut self.interface.dark_theme,
        }
    }

    #[must_use]
    pub const fn theme_snapshot(&self, slot: ThemeSlot) -> Option<&ActiveThemeSnapshot> {
        match slot {
            ThemeSlot::Always => self.active_theme.as_ref(),
            ThemeSlot::Light => self.active_light_theme.as_ref(),
            ThemeSlot::Dark => self.active_dark_theme.as_ref(),
        }
    }

    pub const fn theme_snapshot_mut(
        &mut self,
        slot: ThemeSlot,
    ) -> &mut Option<ActiveThemeSnapshot> {
        match slot {
            ThemeSlot::Always => &mut self.active_theme,
            ThemeSlot::Light => &mut self.active_light_theme,
            ThemeSlot::Dark => &mut self.active_dark_theme,
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema: CONFIG_SCHEMA_VERSION,
            system: SystemSettings::default(),
            panels: PanelSettings::default(),
            interface: InterfaceSettings::default(),
            editor: EditorSettings::default(),
            viewer: ViewerSettings::default(),
            terminal: TerminalSettings::default(),
            copy: CopySettings::default(),
            active_theme: None,
            active_light_theme: None,
            active_dark_theme: None,
        }
    }
}

/// Options the Viewer remembers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewerSettings {
    pub line_numbers: bool,
    pub scrollbar: bool,
    /// Grep filter patterns, newest first.
    pub grep_history: Vec<String>,
    pub grep_exclude_history: Vec<String>,
}

impl Default for ViewerSettings {
    fn default() -> Self {
        Self {
            line_numbers: false,
            scrollbar: true,
            grep_history: Vec::new(),
            grep_exclude_history: Vec::new(),
        }
    }
}

/// Options the Copy and Move dialog remembers.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CopySettings {
    /// Index of the choice for existing files; `0` asks.
    pub existing: usize,
    pub confirm_read_only: bool,
    pub access_mode: bool,
    pub extended_attributes: bool,
    pub write_through: bool,
    pub sparse_files: bool,
    pub copy_on_write: bool,
    pub follow_links: bool,
    /// Destinations, newest first.
    pub history: Vec<String>,
    /// Batch Rename's new masks, newest first.
    pub rename_masks: Vec<String>,
}

impl Default for CopySettings {
    fn default() -> Self {
        Self {
            existing: 0,
            confirm_read_only: true,
            access_mode: true,
            extended_attributes: true,
            write_through: false,
            sparse_files: true,
            copy_on_write: true,
            follow_links: false,
            history: Vec::new(),
            rename_masks: Vec::new(),
        }
    }
}

/// Committed appearance and its source preset, stored in the profile settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveThemeSnapshot {
    pub source_name: String,
    pub appearance: crate::ThemeSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_dir: Option<std::path::PathBuf>,
}

pub const USER_CUSTOM_THEME_NAME: &str = "User Custom";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetFsProtocol {
    Sftp,
    Ftp,
    Ftps,
    WebDav,
    WebDavs,
    Adb,
    File,
}

/// Saved remote site entry in `sites.toml` (secrets live exclusively in macOS Keychain).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetFsSite {
    pub name: String,
    pub protocol: NetFsProtocol,
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub remote_path: String,
    #[serde(default)]
    pub pinned: bool,
    /// Keychain account reference key (never stores a plaintext password).
    #[serde(default)]
    pub keychain_account: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitesFile {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub sites: Vec<NetFsSite>,
}

/// File association rule in `associations.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAssociation {
    pub description: String,
    pub mask: String,
    #[serde(default)]
    pub execute: Option<String>,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub edit: Option<String>,
    #[serde(default)]
    pub alternate_view: Option<String>,
    #[serde(default)]
    pub alternate_edit: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssociationsFile {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub rules: Vec<FileAssociation>,
}

/// User menu entry in `user_menu.toml` (`F2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMenuItem {
    pub label: String,
    #[serde(default)]
    pub hotkey: Option<char>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub f9_command: Option<String>,
    #[serde(default)]
    pub children: Vec<UserMenuItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMenuFile {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub items: Vec<UserMenuItem>,
}

/// Folder bookmark entry in `bookmarks.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkEntry {
    pub title: String,
    pub location: String,
    #[serde(default)]
    pub hotkey: Option<char>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarksFile {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub bookmarks: Vec<BookmarkEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryKind {
    Command,
    Folder,
    View,
    Dialog,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub value: String,
    #[serde(default)]
    pub timestamp_sec: u64,
    #[serde(default)]
    pub locked: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFile {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub entries: Vec<HistoryEntry>,
}

const fn default_schema() -> u32 {
    CONFIG_SCHEMA_VERSION
}
