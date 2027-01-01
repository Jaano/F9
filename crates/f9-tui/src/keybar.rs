use f9_contracts::{CommandId, Modifiers};

use crate::{PanelSide, SortMode};

pub(crate) const FUNCTION_KEYS: usize = 12;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum KeybarLayer {
    #[default]
    Normal,
    Shift,
    Control,
    Option,
    ControlShift,
    OptionShift,
    ControlOption,
    ControlOptionShift,
}

impl KeybarLayer {
    pub(crate) const fn from_modifiers(mods: Modifiers) -> Self {
        match (mods.any_control(), mods.any_option(), mods.shift) {
            (false, false, false) => Self::Normal,
            (false, false, true) => Self::Shift,
            (true, false, false) => Self::Control,
            (false, true, false) => Self::Option,
            (true, false, true) => Self::ControlShift,
            (false, true, true) => Self::OptionShift,
            (true, true, false) => Self::ControlOption,
            (true, true, true) => Self::ControlOptionShift,
        }
    }

    pub(crate) const fn global_label(self, key: u8) -> Option<&'static str> {
        match (self, key) {
            (Self::Normal, 1) => Some("Palette"),
            (Self::Option, 9) => Some("Maximize"),
            (Self::Normal, 12) => Some("Screen"),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum PanelFunction {
    Command(CommandId),
    TogglePanel(PanelSide),
    Sort(SortMode),
    CopyDialog,
    Palette,
    Menu,
}

impl PanelFunction {
    pub(crate) fn binding(layer: KeybarLayer, key: u8) -> Option<(&'static str, Self)> {
        let command = |label, id| (label, Self::Command(CommandId(id)));
        let binding = match (layer, key) {
            (KeybarLayer::Normal, 1) => ("Palette", Self::Palette),
            (KeybarLayer::Normal, 2) => command("Menu", "action.user_menu"),
            (KeybarLayer::Normal, 3) => command("View", "panel.view"),
            (KeybarLayer::Normal, 4) => command("Edit", "panel.edit"),
            (KeybarLayer::Normal, 5) => ("Copy", Self::CopyDialog),
            (KeybarLayer::Normal, 6) => command("RenMov", "panel.move"),
            (KeybarLayer::Normal, 7) => command("Mkdir", "panel.mkdir"),
            (KeybarLayer::Normal, 8) => command("Delete", "panel.delete"),
            (KeybarLayer::Normal, 9) => ("Menu", Self::Menu),
            (KeybarLayer::Normal, 10) => command("Quit", "core.quit"),
            (KeybarLayer::Control, 1) => ("Left", Self::TogglePanel(PanelSide::Left)),
            (KeybarLayer::Control, 2) => ("Right", Self::TogglePanel(PanelSide::Right)),
            (KeybarLayer::Control, 3..=11) => {
                let labels = [
                    "Name", "Extens", "Write", "Size", "Unsort", "Creatn", "Access", "Descr",
                    "Owner",
                ];
                (
                    labels[usize::from(key - 3)],
                    Self::Sort(SortMode::function_shortcut(key).0),
                )
            }
            (KeybarLayer::Control, 12) => command("Sort", "panel.sort_modes"),
            (KeybarLayer::Option, 1) => command("Left Loc", "panel.left_location"),
            (KeybarLayer::Option, 2) => command("Right Loc", "panel.right_location"),
            (KeybarLayer::Option, 3) => command("View…", "panel.view_alternate"),
            (KeybarLayer::Option, 4) => command("Edit…", "panel.edit_alternate"),
            (KeybarLayer::Option, 6) => command("Link", "panel.create_link"),
            (KeybarLayer::Option, 7) => command("Find", "panel.find_file"),
            (KeybarLayer::Option, 8) => command("Cmd Hist", "history.commands"),
            (KeybarLayer::Option, 10) => command("Tree", "panel.find_folder"),
            (KeybarLayer::Option, 11) => command("View Hist", "history.view"),
            (KeybarLayer::Option, 12) => command("Fold Hist", "history.folders"),
            (KeybarLayer::Shift, 1) => command("Archive", "panel.create_archive"),
            (KeybarLayer::Shift, 2) => command("Extract", "panel.extract_archive"),
            (KeybarLayer::Shift, 3) => command("Arc Cmd", "panel.archive_commands"),
            (KeybarLayer::Shift, 4) => command("New File", "panel.new_file"),
            (KeybarLayer::Shift, 5) => command("Copy", "panel.copy_current"),
            (KeybarLayer::Shift, 6) => command("Rename", "panel.batch_rename"),
            (KeybarLayer::Shift, 9) => command("Setup", "app.save_setup"),
            (KeybarLayer::Shift, 10) => command("Repeat", "menu.repeat_last"),
            (KeybarLayer::Shift, 11) => command("Group", "panel.sort_groups"),
            (KeybarLayer::Shift, 12) => command("Sel Up", "panel.sort_selected"),
            (KeybarLayer::ControlShift, 3) => command("Raw View", "panel.view_raw"),
            (KeybarLayer::ControlShift, 4) => command("Raw Edit", "panel.edit_raw"),
            _ => return None,
        };
        Some(binding)
    }

    /// The function of a key over a process list, where file actions have no meaning.
    pub(crate) fn process_binding(layer: KeybarLayer, key: u8) -> Option<(&'static str, Self)> {
        let command = |label, id| Some((label, Self::Command(CommandId(id))));
        match (layer, key) {
            (KeybarLayer::Normal, 8) => command("Kill", "panel.delete"),
            (KeybarLayer::Control, 3) => command("Name", "panel.sort_name"),
            (KeybarLayer::Control, 6) => command("Memory", "panel.sort_size"),
            (KeybarLayer::Normal, 4..=7)
            | (KeybarLayer::Shift, 1..=6 | 11)
            | (KeybarLayer::Control, 4..=11)
            | (KeybarLayer::Option, 3 | 4 | 6)
            | (KeybarLayer::ControlShift, _) => None,
            _ => Self::binding(layer, key),
        }
    }
}

/// The form of a key bar label for a slot too narrow for the whole of it.
pub(crate) fn short_label(label: &str) -> Option<&'static str> {
    Some(match label {
        "Palette" => "Cmds",
        "RenMov" => "Move",
        "Delete" => "Del",
        "Screen" => "Scrn",
        "Search" => "Find",
        "Replace" => "Repl",
        "Spaces" => "Spcs",
        "Charset" => "Chars",
        "Extens" => "Ext",
        "Unsort" => "None",
        "Creatn" => "Creat",
        "Access" => "Accs",
        "Sel Up" => "SelUp",
        "Left Loc" => "LLoc",
        "Right Loc" => "RLoc",
        "Cmd Hist" => "CmdH",
        "View Hist" => "ViewH",
        "Fold Hist" => "FoldH",
        "Archive" => "Arch",
        "Extract" => "Extr",
        "Arc Cmd" => "ArcC",
        "New File" => "New",
        "Rename" => "Ren",
        "Raw View" => "RawV",
        "Raw Edit" => "RawE",
        "Maximize" => "Max",
        "Memory" => "Mem",
        "Output" => "Out",
        "Edit Out" => "EdOut",
        _ => return None,
    })
}

pub(crate) fn keybar_slot(cols: u16, index: usize) -> (u16, u16) {
    let count = u16::try_from(FUNCTION_KEYS).expect("function-key count fits u16");
    let base_width = cols / count;
    let spare = cols % count;
    let first_slot_extra = u16::from(spare > 0);
    let first_trailing_wide_slot = count - (spare - first_slot_extra);
    let index = u16::try_from(index).expect("function-key index fits u16");
    let x = index * base_width
        + index.min(first_slot_extra)
        + index.saturating_sub(first_trailing_wide_slot);
    let width =
        base_width + u16::from((index == 0 && spare > 0) || index >= first_trailing_wide_slot);
    (x, width)
}

pub(crate) fn keybar_key_at(cols: u16, col: u16) -> Option<u8> {
    (0..FUNCTION_KEYS)
        .find(|&index| {
            let (x, width) = keybar_slot(cols, index);
            (x..x + width).contains(&col)
        })
        .map(|index| u8::try_from(index + 1).expect("function key fits u8"))
}
