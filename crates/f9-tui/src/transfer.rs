//! The Copy, Move and Rename dialog, and the questions a running job asks.

use f9_contracts::{CopyCapabilities, CopySettings};

use crate::buffer::Rect;
use crate::chrome::CheckState;
use crate::dialog::{Dialog, DialogKind};
use crate::overlays::end_of;
use crate::widgets::{Button, Checkbox, ComboBox, TextInput, WidgetId, WidgetKind};

/// Labels of the `existing` combo box, in the order of [`CopySettings::existing`].
pub const EXISTING_CHOICES: [&str; 7] = [
    "Ask",
    "Overwrite",
    "Skip",
    "Rename",
    "Append",
    "Resume",
    "Only newer",
];
/// Labels of the `symlinks` combo box; the second copies what a link points at.
pub const SYMLINK_CHOICES: [&str; 2] = ["Copy symlinks", "Copy link contents"];

/// What a Copy, Move or Rename dialog is opened with.
#[derive(Debug, Clone)]
pub struct CopyDialogSpec<'a> {
    pub kind: DialogKind,
    /// Also the label of the accept button.
    pub title: &'a str,
    pub prompt: String,
    pub dest: &'a str,
    pub caps: CopyCapabilities,
    pub choices: &'a CopySettings,
}

fn add(dlg: &mut Dialog, id: &'static str, x: u16, y: u16, width: u16, kind: WidgetKind) {
    dlg.add_widget(WidgetId(id), Rect::new(x, y, width, 1), kind);
}

fn label(dlg: &mut Dialog, id: &'static str, x: u16, y: u16, width: u16, value: impl Into<String>) {
    add(dlg, id, x, y, width, WidgetKind::Label(value.into()));
}

fn check(dlg: &mut Dialog, id: &'static str, y: u16, text: &str, checked: bool, enabled: bool) {
    let mut checkbox = Checkbox::new(text, checked && enabled);
    checkbox.disabled = !enabled;
    add(dlg, id, 2, y, 58, WidgetKind::Checkbox(checkbox));
}

fn combo(
    dlg: &mut Dialog,
    id: &'static str,
    x: u16,
    y: u16,
    items: &[&str],
    selected: usize,
    enabled: bool,
) {
    let mut combo = ComboBox::new(
        items.iter().map(|&item| item.to_owned()).collect(),
        selected,
    );
    combo.disabled = !enabled;
    add(dlg, id, x, y, 24, WidgetKind::ComboBox(combo));
}

fn separator(dlg: &mut Dialog, y: u16) {
    let width = dlg.width - 2;
    add(dlg, "sep", 0, y, width, WidgetKind::Separator);
}

fn button(dlg: &mut Dialog, id: &'static str, x: u16, y: u16, button: Button) {
    let width = u16::try_from(button.label.replace('&', "").chars().count() + 4).unwrap_or(12);
    add(dlg, id, x, y, width, WidgetKind::Button(button));
}

#[must_use]
#[allow(clippy::too_many_lines, reason = "one row of the layout after another")]
pub fn copy_dialog(spec: &CopyDialogSpec<'_>) -> Dialog {
    let caps = spec.caps;
    let choices = spec.choices;
    let mut dlg = Dialog::new(spec.title, 66, 19).with_kind(spec.kind);
    label(&mut dlg, "lbl_dest", 2, 1, 60, spec.prompt.clone());
    let mut input = TextInput::new(spec.dest);
    // Typing replaces the name of a rename.
    if spec.title == "Rename" {
        input.select_all();
    }
    let mut history = choices.history.clone();
    history.retain(|entry| entry != spec.dest);
    history.insert(0, spec.dest.to_owned());
    add(
        &mut dlg,
        "dest",
        2,
        2,
        60,
        WidgetKind::TextInput(
            input
                .with_history(history.clone())
                .with_completions(history),
        ),
    );
    separator(&mut dlg, 3);
    label(
        &mut dlg,
        "lbl_existing",
        2,
        4,
        24,
        "Already existing files:",
    );
    combo(
        &mut dlg,
        "existing",
        26,
        4,
        &EXISTING_CHOICES,
        choices.existing,
        caps.overwrite_mode,
    );
    check(
        &mut dlg,
        "confirm_ro",
        5,
        "Confirm overwriting &read-only files",
        choices.confirm_read_only,
        true,
    );
    check(
        &mut dlg,
        "multiple",
        6,
        "Process &multiple destinations (split by ;)",
        false,
        caps.multiple_targets,
    );
    check(
        &mut dlg,
        "access_mode",
        7,
        "Keep file a&ccess rights",
        choices.access_mode,
        caps.access_mode,
    );
    check(
        &mut dlg,
        "xattrs",
        8,
        "Copy e&xtended attributes",
        choices.extended_attributes,
        caps.extended_attributes,
    );
    check(
        &mut dlg,
        "no_cache",
        9,
        "Disable &write cache",
        choices.write_through,
        caps.write_through,
    );
    check(
        &mut dlg,
        "sparse",
        10,
        "Produce &sparse files",
        choices.sparse_files,
        caps.sparse_files,
    );
    check(
        &mut dlg,
        "cow",
        11,
        "Make APFS clones when &possible",
        choices.copy_on_write,
        caps.copy_on_write,
    );
    label(&mut dlg, "lbl_symlinks", 2, 12, 24, "With symlinks:");
    combo(
        &mut dlg,
        "symlinks",
        26,
        12,
        &SYMLINK_CHOICES,
        usize::from(choices.follow_links),
        caps.symlink_mode,
    );
    check(
        &mut dlg,
        "use_filter",
        13,
        "&Use filter",
        false,
        caps.filter,
    );
    let mut mask = TextInput::new("*");
    mask.disabled = !caps.filter;
    add(&mut dlg, "filter", 26, 13, 36, WidgetKind::TextInput(mask));
    separator(&mut dlg, 14);
    let accept = format!("&{}", spec.title);
    button(&mut dlg, "ok", 6, 15, Button::new(accept).default_button());
    let mut tree = Button::new("F10-&Tree");
    tree.disabled = !caps.target_tree;
    button(&mut dlg, "tree", 19, 15, tree);
    let mut filter = Button::new("&Filter");
    filter.disabled = !caps.filter;
    button(&mut dlg, "filter_btn", 34, 15, filter);
    button(
        &mut dlg,
        "cancel",
        47,
        15,
        Button::new("Cancel").cancel_button(),
    );
    dlg
}

/// Turns on the file filter and focuses its mask.
pub fn focus_filter(dlg: &mut Dialog) {
    if let Some(widget) = dlg.widget_mut(WidgetId("use_filter"))
        && let WidgetKind::Checkbox(checkbox) = &mut widget.kind
    {
        checkbox.state = CheckState::Checked;
    }
    dlg.focused_index = dlg
        .widgets
        .iter()
        .position(|widget| widget.id == WidgetId("filter"));
}

/// Puts a chosen folder into the destination field.
pub fn set_destination(dlg: &mut Dialog, path: &str) {
    if let Some(widget) = dlg.widget_mut(WidgetId("dest"))
        && let WidgetKind::TextInput(input) = &mut widget.kind
    {
        path.clone_into(&mut input.value);
        input.cursor = input.value.chars().count();
        input.selection_anchor = None;
    }
}

/// The dialog for an existing target. `existing` and `new` describe the two files.
#[must_use]
pub fn conflict_dialog(
    target: &str,
    existing: &str,
    new: &str,
    suggested_name: &str,
    can_append: bool,
    can_resume: bool,
) -> Dialog {
    let mut dlg =
        Dialog::new("File Already Exists", 72, 14).with_kind(DialogKind::TransferConflict);
    dlg.warning_style = true;
    label(&mut dlg, "lbl_target", 2, 1, 66, end_of(target, 66));
    separator(&mut dlg, 2);
    label(&mut dlg, "lbl_new", 2, 3, 56, format!("New:      {new}"));
    button(&mut dlg, "view_new", 59, 3, Button::new("View"));
    label(
        &mut dlg,
        "lbl_old",
        2,
        4,
        56,
        format!("Existing: {existing}"),
    );
    button(&mut dlg, "view_old", 59, 4, Button::new("View"));
    separator(&mut dlg, 5);
    check(&mut dlg, "remember", 6, "Re&member my choice", false, true);
    label(&mut dlg, "lbl_name", 2, 7, 12, "Rename to:");
    add(
        &mut dlg,
        "new_name",
        14,
        7,
        54,
        WidgetKind::TextInput(TextInput::new(suggested_name)),
    );
    separator(&mut dlg, 8);
    let mut x = 2;
    for (id, text, enabled) in [
        ("overwrite", "&Overwrite", true),
        ("skip", "&Skip", true),
        ("rename", "&Rename", true),
        ("append", "&Append", can_append),
        ("resume", "Res&ume", can_resume),
        ("cancel", "Cancel", true),
    ] {
        let mut choice = Button::new(text);
        choice.disabled = !enabled;
        match id {
            "skip" => choice = choice.default_button(),
            "cancel" => choice = choice.cancel_button(),
            _ => {}
        }
        let width = u16::try_from(choice.label.replace('&', "").chars().count() + 4).unwrap_or(12);
        button(&mut dlg, id, x, 9, choice);
        x += width + 1;
    }
    // Enter must not overwrite anything by accident.
    dlg.focused_index = dlg
        .widgets
        .iter()
        .position(|widget| widget.id == WidgetId("skip"));
    dlg
}

fn choice_dialog(
    kind: DialogKind,
    title: &str,
    lines: [String; 2],
    choices: &[(&'static str, &str)],
    default: &str,
) -> Dialog {
    let mut dlg = Dialog::new(title, 66, 9).with_kind(kind);
    dlg.warning_style = true;
    let [first, second] = lines;
    label(&mut dlg, "lbl_first", 2, 1, 60, end_of(&first, 60));
    label(&mut dlg, "lbl_second", 2, 2, 60, second);
    separator(&mut dlg, 4);
    let widths: Vec<u16> = choices
        .iter()
        .map(|(_, text)| u16::try_from(text.replace('&', "").chars().count() + 4).unwrap_or(12))
        .collect();
    let total = widths.iter().sum::<u16>() + 2 * (widths.len() as u16 - 1);
    let mut x = (dlg.width - 2).saturating_sub(total) / 2;
    for (&(id, text), width) in choices.iter().zip(widths) {
        let mut choice = Button::new(text);
        if id == default {
            choice = choice.default_button();
        }
        if id == "cancel" {
            choice = choice.cancel_button();
        }
        button(&mut dlg, id, x, 5, choice);
        x += width + 2;
    }
    dlg
}

/// The dialog for a failed item, with **Retry**, **Skip**, **Skip all** and **Cancel**.
#[must_use]
pub fn failure_dialog(path: &str, error: &str) -> Dialog {
    choice_dialog(
        DialogKind::TransferError,
        "Error",
        [path.to_owned(), error.to_owned()],
        &[
            ("retry", "&Retry"),
            ("skip", "&Skip"),
            ("skip_all", "Skip &all"),
            ("cancel", "Cancel"),
        ],
        "retry",
    )
}

/// The question before a read-only file or a folder that holds items is removed or replaced.
#[must_use]
pub fn protected_dialog(path: &str, question: &str, confirm: &str) -> Dialog {
    choice_dialog(
        DialogKind::TransferProtected,
        "Warning",
        [path.to_owned(), question.to_owned()],
        &[
            ("yes", confirm),
            ("all", "&All"),
            ("skip", "&Skip"),
            ("cancel", "Cancel"),
        ],
        "yes",
    )
}

/// The question before elevation ends while the root shell is still working.
#[must_use]
pub fn drop_elevation_dialog() -> Dialog {
    choice_dialog(
        DialogKind::DropElevation,
        "Administrator Elevation",
        [
            "A command is still running in the root shell.".to_owned(),
            "Stop it and drop elevation?".to_owned(),
        ],
        &[("drop", "&Stop and drop"), ("cancel", "&Keep")],
        "cancel",
    )
}

/// The confirmation before a running job stops.
#[must_use]
pub fn abort_dialog(title: &str) -> Dialog {
    choice_dialog(
        DialogKind::TransferAbort,
        "Abort",
        [
            format!("{title} is paused."),
            "Do you want to stop it?".to_owned(),
        ],
        &[("abort", "&Abort"), ("cancel", "&Continue")],
        "abort",
    )
}
