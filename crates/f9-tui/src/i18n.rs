//! Resolved TUI string catalog populated from [`f9_contracts::UiLocalizer`] (`fluent-bundle`).

use std::collections::BTreeMap;

use f9_contracts::UiLocalizer;

/// Localized display strings consumed by `f9-tui` menus, keybars, and dialogs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiStrings {
    pub menu_left: String,
    pub menu_files: String,
    pub menu_commands: String,
    pub menu_options: String,
    pub menu_right: String,
    pub menu_item_brief: String,
    pub menu_item_full: String,
    pub menu_item_change_location: String,
    pub menu_item_view: String,
    pub menu_item_edit: String,
    pub menu_item_copy: String,
    pub menu_item_rename_move: String,
    pub menu_item_open_with: String,
    pub menu_item_open_with_dots: String,
    pub menu_item_hex_editor: String,
    pub menu_item_reveal_finder: String,
    pub menu_item_delete: String,
    pub menu_item_command_palette: String,
    pub menu_item_user_menu: String,
    pub menu_item_terminal: String,
    pub menu_item_find_file: String,
    pub menu_item_bookmarks: String,
    pub menu_item_switch_screens: String,
    pub menu_item_settings: String,
    pub menu_item_swap_panels: String,
    keybar: BTreeMap<&'static str, String>,
    pub btn_cancel: String,
    pub btn_select: String,
    pub btn_eject: String,
    pub btn_apply: String,
    pub btn_copy: String,
    pub btn_create: String,
}

impl Default for UiStrings {
    fn default() -> Self {
        Self {
            menu_left: "&Left".to_owned(),
            menu_files: "&Files".to_owned(),
            menu_commands: "&Commands".to_owned(),
            menu_options: "&Options".to_owned(),
            menu_right: "&Right".to_owned(),
            menu_item_brief: "&Brief".to_owned(),
            menu_item_full: "&Full".to_owned(),
            menu_item_change_location: "&Change Location".to_owned(),
            menu_item_view: "&View".to_owned(),
            menu_item_edit: "&Edit".to_owned(),
            menu_item_copy: "&Copy".to_owned(),
            menu_item_rename_move: "&Rename or Move".to_owned(),
            menu_item_open_with: "&Open With".to_owned(),
            menu_item_open_with_dots: "&Open With…".to_owned(),
            menu_item_hex_editor: "&Hex Editor".to_owned(),
            menu_item_reveal_finder: "Reveal in &Finder".to_owned(),
            menu_item_delete: "&Delete".to_owned(),
            menu_item_command_palette: "Command &Palette".to_owned(),
            menu_item_user_menu: "&User Menu".to_owned(),
            menu_item_terminal: "&Terminal".to_owned(),
            menu_item_find_file: "&Find File".to_owned(),
            menu_item_bookmarks: "&Bookmarks".to_owned(),
            menu_item_switch_screens: "Switch Scree&ns".to_owned(),
            menu_item_settings: "&Settings…".to_owned(),
            menu_item_swap_panels: "&Swap Panels".to_owned(),
            keybar: BTreeMap::new(),
            btn_cancel: "Cancel".to_owned(),
            btn_select: "&Select".to_owned(),
            btn_eject: "&Eject".to_owned(),
            btn_apply: "&Apply".to_owned(),
            btn_copy: "&Copy".to_owned(),
            btn_create: "&Create".to_owned(),
        }
    }
}

impl UiStrings {
    /// Resolves every TUI string from a [`UiLocalizer`] (`f9-core::FluentLocalizer`),
    /// falling back to English defaults for any key missing in the active bundle.
    #[must_use]
    pub fn from_localizer(loc: &dyn UiLocalizer) -> Self {
        let d = Self::default();
        Self {
            menu_left: loc.text_or("menu-left", &d.menu_left),
            menu_files: loc.text_or("menu-files", &d.menu_files),
            menu_commands: loc.text_or("menu-commands", &d.menu_commands),
            menu_options: loc.text_or("menu-options", &d.menu_options),
            menu_right: loc.text_or("menu-right", &d.menu_right),
            menu_item_brief: loc.text_or("menu-item-brief", &d.menu_item_brief),
            menu_item_full: loc.text_or("menu-item-full", &d.menu_item_full),
            menu_item_change_location: loc
                .text_or("menu-item-change-location", &d.menu_item_change_location),
            menu_item_view: loc.text_or("menu-item-view", &d.menu_item_view),
            menu_item_edit: loc.text_or("menu-item-edit", &d.menu_item_edit),
            menu_item_copy: loc.text_or("menu-item-copy", &d.menu_item_copy),
            menu_item_rename_move: loc.text_or("menu-item-rename-move", &d.menu_item_rename_move),
            menu_item_open_with: loc.text_or("menu-item-open-with", &d.menu_item_open_with),
            menu_item_open_with_dots: loc
                .text_or("menu-item-open-with-dots", &d.menu_item_open_with_dots),
            menu_item_hex_editor: loc.text_or("menu-item-hex-editor", &d.menu_item_hex_editor),
            menu_item_reveal_finder: loc
                .text_or("menu-item-reveal-finder", &d.menu_item_reveal_finder),
            menu_item_delete: loc.text_or("menu-item-delete", &d.menu_item_delete),
            menu_item_command_palette: loc
                .text_or("menu-item-command-palette", &d.menu_item_command_palette),
            menu_item_user_menu: loc.text_or("menu-item-user-menu", &d.menu_item_user_menu),
            menu_item_terminal: loc.text_or("menu-item-terminal", &d.menu_item_terminal),
            menu_item_find_file: loc.text_or("menu-item-find-file", &d.menu_item_find_file),
            menu_item_bookmarks: loc.text_or("menu-item-bookmarks", &d.menu_item_bookmarks),
            menu_item_switch_screens: loc
                .text_or("menu-item-switch-screens", &d.menu_item_switch_screens),
            menu_item_settings: loc.text_or("menu-item-settings", &d.menu_item_settings),
            menu_item_swap_panels: loc.text_or("menu-item-swap-panels", &d.menu_item_swap_panels),
            keybar: KEYBAR_LABELS
                .iter()
                .filter_map(|&(label, id)| loc.message(id).map(|text| (label, text)))
                .collect(),
            btn_cancel: loc.text_or("btn-cancel", &d.btn_cancel),
            btn_select: loc.text_or("btn-select", &d.btn_select),
            btn_eject: loc.text_or("btn-eject", &d.btn_eject),
            btn_apply: loc.text_or("btn-apply", &d.btn_apply),
            btn_copy: loc.text_or("btn-copy", &d.btn_copy),
            btn_create: loc.text_or("btn-create", &d.btn_create),
        }
    }

    pub(crate) fn keybar_label(&self, label: &'static str) -> &str {
        self.keybar.get(label).map_or(label, String::as_str)
    }
}

const KEYBAR_LABELS: &[(&str, &str)] = &[
    ("Palette", "keybar-palette"),
    ("Menu", "keybar-menu"),
    ("View", "keybar-view"),
    ("Edit", "keybar-edit"),
    ("Copy", "keybar-copy"),
    ("RenMov", "keybar-renmov"),
    ("Mkdir", "keybar-mkdir"),
    ("Delete", "keybar-delete"),
    ("Kill", "keybar-kill"),
    ("Memory", "keybar-sort-memory"),
    ("Quit", "keybar-quit"),
    ("Screen", "keybar-screens"),
    ("Left", "keybar-left"),
    ("Right", "keybar-right"),
    ("Name", "keybar-sort-name"),
    ("Extens", "keybar-sort-extension"),
    ("Write", "keybar-sort-written"),
    ("Size", "keybar-sort-size"),
    ("Unsort", "keybar-sort-unsorted"),
    ("Creatn", "keybar-sort-created"),
    ("Access", "keybar-sort-accessed"),
    ("Descr", "keybar-sort-description"),
    ("Owner", "keybar-sort-owner"),
    ("Sort", "keybar-sort"),
    ("Group", "keybar-sort-groups"),
    ("Sel Up", "keybar-sort-selected"),
    ("Left Loc", "keybar-left-location"),
    ("Right Loc", "keybar-right-location"),
    ("View…", "keybar-alternate-view"),
    ("Edit…", "keybar-alternate-edit"),
    ("Link", "keybar-link"),
    ("Find", "keybar-find"),
    ("Cmd Hist", "keybar-command-history"),
    ("Maximize", "keybar-maximize"),
    ("Tree", "keybar-tree"),
    ("View Hist", "keybar-view-history"),
    ("Fold Hist", "keybar-folder-history"),
    ("Archive", "keybar-archive"),
    ("Extract", "keybar-extract"),
    ("Arc Cmd", "keybar-archive-commands"),
    ("New File", "keybar-new-file"),
    ("Rename", "keybar-rename"),
    ("Raw View", "keybar-raw-view"),
    ("Raw Edit", "keybar-raw-edit"),
    ("Wrap", "keybar-wrap"),
    ("Save", "keybar-save"),
    ("Hex", "keybar-hex"),
    ("Text", "keybar-text"),
    ("Goto", "keybar-goto"),
    ("Search", "keybar-search"),
    ("Enc", "keybar-encoding"),
    ("Next", "keybar-next"),
    ("Prev", "keybar-previous"),
    ("Replace", "keybar-replace"),
    ("L→R", "keybar-merge-right"),
    ("R→L", "keybar-merge-left"),
];
