//! The File Attributes and File Flags dialogs.

use std::path::PathBuf;

use crate::buffer::{Rect, shorten_middle};
use crate::chrome::CheckState;
use crate::dialog::{Dialog, DialogKind, DialogPayload};
use crate::widgets::{Button, Checkbox, ComboBox, TextInput, WidgetId, WidgetKind};

/// Permission bits in the order of [`AttributesForm::mode`].
pub const MODE_BITS: [u32; 12] = [
    0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001, 0o4000, 0o2000, 0o1000,
];
const MODE_IDS: [&str; 12] = [
    "ur", "uw", "ux", "gr", "gw", "gx", "or", "ow", "ox", "suid", "sgid", "sticky",
];

/// A BSD file flag as `chflags(1)` names it.
#[derive(Debug)]
pub struct FileFlag {
    pub bit: u32,
    pub id: &'static str,
    pub description: &'static str,
    /// Set by the system; shown but not editable.
    pub read_only: bool,
}

const fn flag(bit: u32, id: &'static str, description: &'static str, read_only: bool) -> FileFlag {
    FileFlag {
        bit,
        id,
        description,
        read_only,
    }
}

pub const FILE_FLAGS: [FileFlag; 12] = [
    flag(0x0000_0001, "nodump", "Do not dump this file", false),
    flag(0x0000_0002, "uimmutable", "File may not be changed", false),
    flag(0x0000_0004, "uappend", "Writes may only append", false),
    flag(0x0000_0008, "opaque", "Folder is opaque", false),
    flag(
        0x0000_0010,
        "uunlink",
        "Cannot be removed or renamed",
        false,
    ),
    flag(0x0000_0020, "ucompressed", "File is compressed", true),
    flag(0x0000_0040, "utracked", "Track renames and deletes", false),
    flag(0x0000_0080, "datavault", "Requires entitlement", true),
    flag(0x0000_8000, "uhidden", "Hidden from the user", false),
    flag(0x0001_0000, "archived", "File is archived", false),
    flag(0x0002_0000, "simmutable", "System immutable", false),
    flag(0x0004_0000, "sappend", "System append-only", false),
];

/// Flags of the main dialog, by [`FileFlag::id`].
const MAIN_FLAGS: [(&str, &str); 3] = [
    ("uimmutable", "&Immutable"),
    ("uhidden", "&Hidden"),
    ("uappend", "Append onl&y"),
];

/// What the selected items have in common. `None` and `Indeterminate` mean they differ.
#[derive(Debug)]
pub struct AttributesForm {
    pub paths: Vec<PathBuf>,
    pub name: String,
    pub information: String,
    pub owners: Vec<(u32, String)>,
    pub groups: Vec<(u32, String)>,
    pub owner: Option<u32>,
    pub group: Option<u32>,
    pub mode: [CheckState; 12],
    /// In the order of [`FILE_FLAGS`].
    pub flags: [CheckState; 12],
    /// Modified, created, accessed and changed, as shown; empty when they differ.
    pub times: [String; 4],
    pub has_folders: bool,
}

impl AttributesForm {
    /// The account id behind a combo box label.
    #[must_use]
    pub fn owner_of(&self, label: &str) -> Option<u32> {
        id_of(&self.owners, label)
    }

    #[must_use]
    pub fn group_of(&self, label: &str) -> Option<u32> {
        id_of(&self.groups, label)
    }
}

const MIXED: &str = "(unchanged)";

fn label_of((id, name): &(u32, String), ids: bool) -> String {
    if ids {
        format!("{name} ({id})")
    } else {
        name.clone()
    }
}

fn id_of(entries: &[(u32, String)], label: &str) -> Option<u32> {
    entries
        .iter()
        .find(|entry| label_of(entry, false) == label || label_of(entry, true) == label)
        .map(|entry| entry.0)
}

fn account_combo(entries: &[(u32, String)], current: Option<u32>, ids: bool) -> ComboBox {
    let mut items: Vec<String> = entries.iter().map(|entry| label_of(entry, ids)).collect();
    let selected = current.and_then(|id| entries.iter().position(|entry| entry.0 == id));
    if current.is_none() {
        items.insert(0, MIXED.to_owned());
    }
    ComboBox::new(items, selected.unwrap_or(0))
}

fn state_box(label: &str, state: CheckState) -> Checkbox {
    let mut checkbox = Checkbox::new(label, false);
    checkbox.state = state;
    checkbox.three_state = state == CheckState::Indeterminate;
    checkbox
}

fn add(dlg: &mut Dialog, id: &'static str, x: u16, y: u16, width: u16, kind: WidgetKind) {
    dlg.add_widget(WidgetId(id), Rect::new(x, y, width, 1), kind);
}

fn text(dlg: &mut Dialog, id: &'static str, x: u16, y: u16, width: u16, value: impl Into<String>) {
    add(dlg, id, x, y, width, WidgetKind::Label(value.into()));
}

fn check(dlg: &mut Dialog, id: &'static str, x: u16, y: u16, width: u16, checkbox: Checkbox) {
    add(dlg, id, x, y, width, WidgetKind::Checkbox(checkbox));
}

fn separator(dlg: &mut Dialog, y: u16) {
    add(dlg, "sep", 0, y, 62, WidgetKind::Separator);
}

fn buttons(dlg: &mut Dialog, y: u16) {
    let set = Button::new("&Set").default_button();
    add(dlg, "ok", 18, y, 12, WidgetKind::Button(set));
    let cancel = Button::new("Cancel").cancel_button();
    add(dlg, "cancel", 34, y, 12, WidgetKind::Button(cancel));
}

fn flag_state(form: &AttributesForm, id: &str) -> CheckState {
    FILE_FLAGS
        .iter()
        .position(|flag| flag.id == id)
        .map_or(CheckState::Unchecked, |index| form.flags[index])
}

/// The `Ctrl+A` dialog.
#[must_use]
pub fn attributes_dialog(form: AttributesForm) -> Dialog {
    let mut dlg = Dialog::new("File Attributes", 64, 24).with_kind(DialogKind::FileAttributes);
    let target = format!("Change attributes for {}", shorten_middle(&form.name, 38));
    text(&mut dlg, "lbl_name", 1, 0, 60, target);
    let information = format!("Information  {}", form.information);
    text(&mut dlg, "lbl_info", 1, 1, 60, information);
    separator(&mut dlg, 2);
    text(&mut dlg, "lbl_owner", 1, 3, 10, "Owner");
    let owner = account_combo(&form.owners, form.owner, false);
    add(&mut dlg, "owner", 12, 3, 40, WidgetKind::ComboBox(owner));
    text(&mut dlg, "lbl_group", 1, 4, 10, "Group");
    let group = account_combo(&form.groups, form.group, false);
    add(&mut dlg, "group", 12, 4, 40, WidgetKind::ComboBox(group));
    let ids = Checkbox::new("Show owner and group I&Ds", false);
    check(&mut dlg, "ids", 1, 5, 40, ids);
    separator(&mut dlg, 6);
    text(
        &mut dlg,
        "lbl_access",
        1,
        7,
        36,
        "Access     Read   Write  Execute",
    );
    for (row, label) in ["User", "Group", "Other"].into_iter().enumerate() {
        let y = 8 + row as u16;
        text(&mut dlg, "lbl_class", 1, y, 8, label);
        for column in 0..3 {
            let bit = row * 3 + column;
            let x = 12 + column as u16 * 7;
            check(
                &mut dlg,
                MODE_IDS[bit],
                x,
                y,
                4,
                state_box("", form.mode[bit]),
            );
        }
    }
    for (row, label) in ["Set UID", "Set GID", "Stick&y"].into_iter().enumerate() {
        let bit = 9 + row;
        let y = 8 + row as u16;
        check(
            &mut dlg,
            MODE_IDS[bit],
            40,
            y,
            14,
            state_box(label, form.mode[bit]),
        );
    }
    text(&mut dlg, "lbl_mode", 1, 11, 10, "Octal");
    let octal = TextInput::new(octal_of(&form.mode));
    add(&mut dlg, "mode", 12, 11, 8, WidgetKind::TextInput(octal));
    let octal_index = dlg.widgets.len() - 1;
    separator(&mut dlg, 12);
    for (column, (id, label)) in MAIN_FLAGS.into_iter().enumerate() {
        let x = 1 + column as u16 * 20;
        check(
            &mut dlg,
            id,
            x,
            13,
            18,
            state_box(label, flag_state(&form, id)),
        );
    }
    separator(&mut dlg, 14);
    let rows = [
        ("modified", "Modified"),
        ("created", "Created"),
        ("accessed", "Accessed"),
        ("changed", "Changed"),
    ];
    for (index, (id, label)) in rows.into_iter().enumerate() {
        let y = 15 + index as u16;
        text(&mut dlg, "lbl_time", 1, y, 10, label);
        let value = form.times[index].clone();
        if id == "changed" {
            text(&mut dlg, id, 12, y, 22, value);
        } else {
            let input = TextInput::new(value.clone()).with_history(vec![value]);
            add(&mut dlg, id, 12, y, 22, WidgetKind::TextInput(input));
        }
    }
    if form.has_folders {
        let recurse = Checkbox::new("&Process subfolders", false);
        check(&mut dlg, "recurse", 1, 19, 40, recurse);
    }
    separator(&mut dlg, 20);
    buttons(&mut dlg, 21);
    dlg.focused_index = Some(octal_index);
    dlg.with_payload(DialogPayload::new(form))
}

/// The `Ctrl+Alt+A` dialog with every flag.
#[must_use]
pub fn file_flags_dialog(form: AttributesForm) -> Dialog {
    let mut dlg = Dialog::new("File Flags", 64, 18).with_kind(DialogKind::FileFlags);
    text(&mut dlg, "lbl_name", 1, 0, 60, form.name.clone());
    separator(&mut dlg, 1);
    for (index, flag) in FILE_FLAGS.iter().enumerate() {
        let label = format!("{:<12} {}", flag.id, flag.description);
        let mut checkbox = state_box(&label, form.flags[index]);
        checkbox.disabled = flag.read_only;
        check(&mut dlg, flag.id, 1, 2 + index as u16, 60, checkbox);
    }
    separator(&mut dlg, 14);
    buttons(&mut dlg, 15);
    dlg.with_payload(DialogPayload::new(form))
}

/// The octal form of the permission boxes, or empty while some are undetermined.
fn octal_of(mode: &[CheckState; 12]) -> String {
    let mut value = 0;
    for (state, bit) in mode.iter().zip(MODE_BITS) {
        match state {
            CheckState::Checked => value |= bit,
            CheckState::Unchecked => {}
            CheckState::Indeterminate => return String::new(),
        }
    }
    format!("{value:04o}")
}

fn box_state(dlg: &Dialog, index: usize) -> CheckState {
    match dlg.widget(WidgetId(MODE_IDS[index])).map(|w| &w.kind) {
        Some(WidgetKind::Checkbox(checkbox)) => checkbox.state,
        _ => CheckState::Unchecked,
    }
}

/// Keeps the octal field, the permission boxes and the account lists in step after input.
pub(crate) fn sync(dlg: &mut Dialog) {
    let payload = dlg.payload.clone();
    let Some(form) = payload.get::<AttributesForm>() else {
        return;
    };
    let typing = dlg
        .focused_index
        .and_then(|index| dlg.widgets.get(index))
        .is_some_and(|widget| widget.id == WidgetId("mode"));
    if typing {
        let typed = dlg.text_value(WidgetId("mode")).unwrap_or_default();
        let states = if typed.is_empty() {
            Some(form.mode)
        } else {
            u32::from_str_radix(typed, 8)
                .ok()
                .filter(|value| *value <= 0o7777)
                .map(|value| {
                    MODE_BITS.map(|bit| {
                        if value & bit != 0 {
                            CheckState::Checked
                        } else {
                            CheckState::Unchecked
                        }
                    })
                })
        };
        for (id, state) in MODE_IDS.into_iter().zip(states.into_iter().flatten()) {
            if let Some(widget) = dlg.widget_mut(WidgetId(id))
                && let WidgetKind::Checkbox(checkbox) = &mut widget.kind
            {
                checkbox.state = state;
            }
        }
    } else {
        let octal = octal_of(&std::array::from_fn(|index| box_state(dlg, index)));
        if let Some(widget) = dlg.widget_mut(WidgetId("mode"))
            && let WidgetKind::TextInput(input) = &mut widget.kind
            && input.value != octal
        {
            *input = TextInput::new(octal);
        }
    }
    let ids = matches!(
        dlg.widget(WidgetId("ids")).map(|w| &w.kind),
        Some(WidgetKind::Checkbox(checkbox)) if checkbox.state == CheckState::Checked
    );
    for (id, entries) in [("owner", &form.owners), ("group", &form.groups)] {
        if let Some(widget) = dlg.widget_mut(WidgetId(id))
            && let WidgetKind::ComboBox(combo) = &mut widget.kind
        {
            let offset = combo.items.len() - entries.len();
            for (item, entry) in combo.items.iter_mut().skip(offset).zip(entries.iter()) {
                *item = label_of(entry, ids);
            }
        }
    }
}
