//! Modal declarative `Dialog` and `DialogHost` stack.

use std::any::Any;
use std::sync::Arc;

use f9_contracts::{CellGrid, InputEvent, KeyCode, Modifiers, MouseButton};

use crate::buffer::{Rect, fill_rect, put_str_clipped};
use crate::chrome::ChromePainter;
use crate::navigation::ListNavigation;
use crate::widgets::{
    Button, DialogWidget, TextInput, WidgetId, WidgetKind, button_spacing, button_width,
};

/// Outcome returned when a [`Dialog`] handles an input event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogOutcome {
    Running,
    Accepted(WidgetId),
    Cancelled,
}

/// Identifies what a dialog is for, independent of its visible and translatable title.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum DialogKind {
    /// A message box that only informs and needs no follow-up.
    #[default]
    Message,
    Copy,
    CopyCurrentItem,
    Move,
    TransferConflict,
    TransferError,
    TransferProtected,
    TransferAbort,
    NewFile,
    ApplyCommand,
    FindFolder,
    ExtractArchive,
    MakeDirectory,
    FileAttributes,
    FileFlags,
    FindFile,
    FindResults,
    ChangeLocation,
    FolderBookmarks,
    SecureWipe,
    Quit,
    QuitUnsaved,
    SelectGroup,
    UnselectGroup,
    FileFilter,
    DocumentSearch,
    ViewerGrep,
    FindReplace,
    GoTo,
    SelectEncoding,
    ConfirmSaveEncoding,
    SaveAs,
    ReplaceExistingFile,
    FileChangedOnDisk,
    NewerConfig,
    EditorTabSize,
    TerminalClipboard,
    UnsavedEditorChanges,
    LocateEditedFile,
    CreateArchive,
    Delete,
    PermanentlyDelete,
    TerminateProcess,
    AdministratorElevation,
    DropElevation,
    VerifySshHostKey,
    SshPassphrase,
    ConnectAddress,
    LargeFileHex,
    BatchRename,
    CreateLink,
    UserMenu,
    OpenWith,
    CommandHistory,
    ViewEditHistory,
    FolderHistory,
    Screens,
}

/// Data the opener attaches to a dialog and gets back when it closes.
#[derive(Clone, Default)]
pub struct DialogPayload(Option<Arc<dyn Any + Send + Sync>>);

impl DialogPayload {
    #[must_use]
    pub fn new<T: Any + Send + Sync>(value: T) -> Self {
        Self(Some(Arc::new(value)))
    }

    /// Returns the attached value when it has type `T`.
    #[must_use]
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.as_deref()?.downcast_ref()
    }
}

impl std::fmt::Debug for DialogPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "DialogPayload(..)"
        } else {
            "DialogPayload(None)"
        })
    }
}

impl PartialEq for DialogPayload {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl Eq for DialogPayload {}

/// The narrowest window every dialog must fit.
const MAX_GROWN_WIDTH: u16 = 80;

/// The border button of a popup that `Esc` closes.
pub(crate) const CLOSE_LABEL: &str = "(Esc) Close";

/// Which rows of a dialog show, and where. In a window too short for all of them the buttons
/// stay at the bottom and the rows above scroll.
#[derive(Debug, Clone, Copy)]
struct RowLayout {
    inner: Rect,
    /// First row that does not scroll.
    pinned: u16,
    /// Rows shown above the pinned ones.
    body: u16,
    scroll: u16,
    /// Rows missing in the window.
    missing: u16,
}

impl RowLayout {
    /// The visible part of `rect` on the screen, empty for a row scrolled out.
    fn area(&self, rect: Rect) -> Rect {
        let (top, bottom, lead) = if rect.y >= self.pinned {
            let shown = self.inner.height + self.missing;
            (rect.y, rect.bottom().min(shown), self.missing)
        } else {
            let end = (self.scroll + self.body).min(self.pinned);
            (rect.y.max(self.scroll), rect.bottom().min(end), self.scroll)
        };
        let x = self.inner.x.saturating_add(rect.x);
        if top >= bottom {
            return Rect::new(x, self.inner.y, 0, 0);
        }
        Rect::new(
            x,
            self.inner.y + top - lead,
            rect.width.min(self.inner.right().saturating_sub(x)),
            bottom - top,
        )
    }
}

/// Declarative modal dialog hosting positioned widgets with keyboard, IME, and mouse routing.
#[derive(Debug, Clone)]
pub struct Dialog {
    pub kind: DialogKind,
    pub payload: DialogPayload,
    pub title: String,
    pub footer: Option<String>,
    /// Labels with key hints, drawn as buttons in the bottom border. They take clicks but no
    /// focus; the shell handles their keys. The id `cancel` closes the dialog.
    pub footer_buttons: Vec<(WidgetId, String)>,
    /// Where the last render put the footer buttons; each chrome sizes them differently.
    footer_drawn: Vec<Rect>,
    /// First row shown above the buttons when the window is too short for all rows.
    scroll: u16,
    pub width: u16,
    pub height: u16,
    pub warning_style: bool,
    /// Popup-menu colours instead of dialog colours.
    pub menu_style: bool,
    /// Left edge of the frame; centred horizontally when `None`.
    pub anchor_x: Option<u16>,
    pub widgets: Vec<DialogWidget>,
    pub focused_index: Option<usize>,
}

impl Dialog {
    #[must_use]
    pub fn new(title: impl Into<String>, width: u16, height: u16) -> Self {
        Self {
            kind: DialogKind::Message,
            payload: DialogPayload::default(),
            title: title.into(),
            footer: None,
            footer_buttons: Vec::new(),
            footer_drawn: Vec::new(),
            scroll: 0,
            width,
            height,
            warning_style: false,
            menu_style: false,
            anchor_x: None,
            widgets: Vec::new(),
            focused_index: None,
        }
    }

    /// Whether button `id` only reports a choice and leaves the dialog open.
    #[must_use]
    pub fn stays_open(&self, id: WidgetId) -> bool {
        matches!(
            self.kind,
            DialogKind::Copy | DialogKind::CopyCurrentItem | DialogKind::Move
        ) && matches!(id.0, "tree" | "filter_btn")
    }

    #[must_use]
    pub const fn with_kind(mut self, kind: DialogKind) -> Self {
        self.kind = kind;
        self
    }

    /// Opens the frame at column `x`, as menus that belong to one panel do.
    #[must_use]
    pub const fn anchored_at(mut self, x: u16) -> Self {
        self.anchor_x = Some(x);
        self
    }

    #[must_use]
    pub fn with_payload(mut self, payload: DialogPayload) -> Self {
        self.payload = payload;
        self
    }

    pub fn add_widget(&mut self, id: WidgetId, rect: Rect, kind: WidgetKind) -> &mut Self {
        let idx = self.widgets.len();
        let widget = DialogWidget { id, rect, kind };
        if self.focused_index.is_none() && widget.is_focusable() {
            self.focused_index = Some(idx);
        }
        self.widgets.push(widget);
        self
    }

    /// Closes a dialog below `rows` content rows: a blank row, a separator and `buttons` from
    /// left to right. Call it after the content, which starts in row 1; it sets the height.
    pub fn add_button_row(&mut self, rows: u16, buttons: Vec<(WidgetId, Button)>) -> &mut Self {
        self.height = rows + 6;
        self.add_widget(
            WidgetId("sep"),
            Rect::new(0, rows + 2, self.width - 2, 1),
            WidgetKind::Separator,
        );
        let content_focus = self.focused_index;
        for (x, (id, button)) in (1..).zip(buttons) {
            self.add_widget(id, Rect::new(x, rows + 3, 1, 1), WidgetKind::Button(button));
        }
        self.focused_index = content_focus.or_else(|| self.default_button());
        self
    }

    #[must_use]
    pub fn widget(&self, id: WidgetId) -> Option<&DialogWidget> {
        self.widgets.iter().find(|w| w.id == id)
    }

    pub fn widget_mut(&mut self, id: WidgetId) -> Option<&mut DialogWidget> {
        self.widgets.iter_mut().find(|w| w.id == id)
    }

    #[must_use]
    pub fn text_value(&self, id: WidgetId) -> Option<&str> {
        match &self.widget(id)?.kind {
            WidgetKind::TextInput(t) => Some(t.value.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn focused_text_input_mut(&mut self) -> Option<&mut TextInput> {
        let idx = self.focused_index?;
        match &mut self.widgets.get_mut(idx)?.kind {
            WidgetKind::TextInput(t) => Some(t),
            _ => None,
        }
    }

    #[must_use]
    pub fn frame_rect(&self, container: Rect) -> Rect {
        let centered = Rect::centered(container, self.outer_width(), self.height);
        match self.anchor_x {
            Some(x) => Rect {
                x: x.clamp(container.x, container.right() - centered.width),
                ..centered
            },
            None => centered,
        }
    }

    /// The buttons on row `y` from left to right, unless another control shares the row.
    fn button_row(&self, y: u16) -> Vec<usize> {
        let mut row = Vec::new();
        for (index, widget) in self.widgets.iter().enumerate() {
            if !(widget.rect.y..widget.rect.bottom()).contains(&y) {
                continue;
            }
            if !matches!(widget.kind, WidgetKind::Button(_)) {
                return Vec::new();
            }
            row.push(index);
        }
        row.sort_by_key(|&index| self.widgets[index].rect.x);
        row
    }

    fn button_widths(&self, row: &[usize], compact: bool) -> Vec<u16> {
        row.iter()
            .filter_map(|&index| match &self.widgets[index].kind {
                WidgetKind::Button(button) => Some(button.width(compact)),
                _ => None,
            })
            .collect()
    }

    /// The width with room for every button row.
    pub(crate) fn outer_width(&self) -> u16 {
        self.widgets
            .iter()
            .filter(|widget| matches!(widget.kind, WidgetKind::Button(_)))
            .map(|widget| {
                let row = self.button_row(widget.rect.y);
                let total: u16 = self.button_widths(&row, false).iter().sum();
                let gaps = u16::try_from(row.len().saturating_sub(1)).unwrap_or(0);
                (total + gaps + 4).min(MAX_GROWN_WIDTH)
            })
            .fold(self.width.max(self.footer_width()), u16::max)
    }

    fn footer_width(&self) -> u16 {
        let gaps = u16::try_from(self.footer_buttons.len()).unwrap_or(0);
        let width = |compact| {
            let labels = self.footer_buttons.iter();
            let total: u16 = labels.map(|(_, label)| button_width(label, compact)).sum();
            total + gaps + 3
        };
        // Buttons that do not fit in a narrower window are left out, so this may exceed the limit.
        if width(false) > MAX_GROWN_WIDTH {
            width(true)
        } else {
            width(false)
        }
    }

    /// Where widget `index` goes inside the frame, and whether it is a compact button.
    /// Button rows are centred and spaced by their drawn widths; the declared position of a
    /// button only gives its order. `room` is the width inside the frame.
    pub(crate) fn placed_rect(&self, index: usize, room: u16) -> (Rect, bool) {
        let rect = self.widgets[index].rect;
        if !matches!(self.widgets[index].kind, WidgetKind::Button(_)) {
            return (rect, false);
        }
        let row = self.button_row(rect.y);
        let Some(at) = row.iter().position(|&button| button == index) else {
            return (rect, false);
        };
        // A cell stays free on both sides of the row.
        let (compact, gap) = button_spacing(room.saturating_sub(2), row.len(), |compact| {
            self.button_widths(&row, compact).iter().sum()
        })
        .unwrap_or((true, 0));
        let widths = self.button_widths(&row, compact);
        let total: u16 = widths.iter().sum();
        let gaps = u16::try_from(row.len() - 1).unwrap_or(0);
        let ahead: u16 = widths[..at].iter().map(|width| width + gap).sum();
        let placed = Rect {
            x: room.saturating_sub(total + gap * gaps) / 2 + ahead,
            width: widths[at],
            ..rect
        };
        (placed, compact)
    }

    fn row_layout(&self, container: Rect) -> RowLayout {
        let inner = self.frame_rect(container).inset(1, 1);
        let content = self.height.saturating_sub(2);
        let missing = content.saturating_sub(inner.height);
        let buttons = self
            .widgets
            .iter()
            .filter(|widget| matches!(widget.kind, WidgetKind::Button(_)))
            .map(|widget| widget.rect.y)
            .max()
            .filter(|&row| !self.button_row(row).is_empty());
        let pinned = buttons.map_or(content, |row| {
            let separated = self
                .widgets
                .iter()
                .any(|w| matches!(w.kind, WidgetKind::Separator) && w.rect.y + 1 == row);
            row - u16::from(separated)
        });
        let below = content.saturating_sub(pinned);
        if missing == 0 || below >= inner.height {
            return RowLayout {
                inner,
                pinned: content,
                body: content,
                scroll: 0,
                missing: 0,
            };
        }
        let body = inner.height - below;
        RowLayout {
            inner,
            pinned,
            body,
            scroll: self.scroll.min(pinned.saturating_sub(body)),
            missing,
        }
    }

    /// Scrolls the rows above the buttons so that the focused control and the row above it show.
    fn reveal_focus(&mut self, container: Rect) {
        let layout = self.row_layout(container);
        self.scroll = layout.scroll;
        let Some(rect) = self.focused_index.map(|index| self.widgets[index].rect) else {
            return;
        };
        if layout.missing > 0 && rect.y < layout.pinned {
            let end = rect.bottom().min(layout.pinned);
            self.scroll = self
                .scroll
                .max(end.saturating_sub(layout.body))
                .min(rect.y.saturating_sub(1));
        }
    }

    fn focus_widget(&mut self, index: usize) {
        if self.focused_index != Some(index)
            && let Some(previous) = self.focused_index.and_then(|idx| self.widgets.get_mut(idx))
            && let WidgetKind::ComboBox(combo) = &mut previous.kind
        {
            combo.expanded = false;
        }
        self.focused_index = Some(index);
    }

    fn default_button(&self) -> Option<usize> {
        self.widgets
            .iter()
            .position(|w| matches!(&w.kind, WidgetKind::Button(b) if b.is_default && !b.disabled))
    }

    /// Moves focus forward (`forward = true`) or backward across focusable widgets.
    pub fn move_focus(&mut self, forward: bool) {
        let focusable: Vec<usize> = self
            .widgets
            .iter()
            .enumerate()
            .filter_map(|(i, w)| w.is_focusable().then_some(i))
            .collect();
        if focusable.is_empty() {
            self.focused_index = None;
            return;
        }
        let next = match self
            .focused_index
            .and_then(|cur| focusable.iter().position(|&i| i == cur))
        {
            Some(pos) if forward => focusable[(pos + 1) % focusable.len()],
            Some(pos) => focusable[(pos + focusable.len() - 1) % focusable.len()],
            None => focusable[0],
        };
        self.focus_widget(next);
    }

    /// Moves focus to the next or previous button in reading order, past disabled ones.
    fn move_button_focus(&mut self, forward: bool) {
        let mut buttons: Vec<usize> = (0..self.widgets.len())
            .filter(|&index| {
                let widget = &self.widgets[index];
                matches!(widget.kind, WidgetKind::Button(_)) && widget.is_focusable()
            })
            .collect();
        buttons.sort_by_key(|&index| (self.widgets[index].rect.y, self.widgets[index].rect.x));
        if let Some(at) = buttons
            .iter()
            .position(|&index| Some(index) == self.focused_index)
        {
            let step = if forward { 1 } else { buttons.len() - 1 };
            self.focus_widget(buttons[(at + step) % buttons.len()]);
        }
    }

    fn navigate_list(&mut self, navigation: ListNavigation, layout: RowLayout) {
        let lists = || {
            self.widgets.iter().enumerate().filter(|(_, widget)| {
                matches!(&widget.kind, WidgetKind::ListBox(list) if !list.disabled)
                    && !layout.area(widget.rect).is_empty()
            })
        };
        let target = lists()
            .find(|(index, _)| Some(*index) == self.focused_index)
            .or_else(|| {
                let mut candidates = lists();
                let primary = candidates.next()?;
                candidates.next().is_none().then_some(primary)
            });
        if let Some((index, widget)) = target {
            let rows = usize::from(layout.area(widget.rect).height);
            if let WidgetKind::ListBox(list) = &mut self.widgets[index].kind {
                list.navigate(navigation, rows);
            }
        } else if navigation == ListNavigation::PageDown
            && lists().next().is_none()
            && let Some(index) = self.default_button()
        {
            self.focus_widget(index);
        }
    }

    /// Routes an [`InputEvent`] into the dialog and returns its [`DialogOutcome`].
    #[allow(clippy::too_many_lines)]
    pub fn handle_input(&mut self, event: &InputEvent, container: Rect) -> DialogOutcome {
        let layout = self.row_layout(container);
        let room = layout.inner.width;
        if self.menu_style {
            match *event {
                InputEvent::MouseDown { col, row, .. }
                    if !self.frame_rect(container).contains(col, row) =>
                {
                    return DialogOutcome::Cancelled;
                }
                InputEvent::Scroll { delta_y, .. } => {
                    for widget in &mut self.widgets {
                        let rows = usize::from(layout.area(widget.rect).height);
                        if let WidgetKind::ListBox(list) = &mut widget.kind {
                            let step = if delta_y < 0 { 1 } else { -1 };
                            for _ in 0..delta_y.unsigned_abs().min(20) {
                                list.move_selection(step, rows);
                            }
                        }
                    }
                    return DialogOutcome::Running;
                }
                _ => {}
            }
        }
        // Mouse click hit-testing against widget rects.
        if let InputEvent::MouseDown {
            col,
            row,
            button: MouseButton::Left,
            ..
        } = *event
        {
            let mut footer = self.footer_drawn.iter();
            if let Some(at) = footer.position(|rect| rect.contains(col, row)) {
                return match self.footer_buttons[at].0 {
                    WidgetId("cancel") => DialogOutcome::Cancelled,
                    id => DialogOutcome::Accepted(id),
                };
            }
            if let Some(idx) = (0..self.widgets.len()).find(|&idx| {
                self.widgets[idx].is_focusable()
                    && layout
                        .area(self.placed_rect(idx, room).0)
                        .contains(col, row)
            }) {
                self.focus_widget(idx);
                let widget = &mut self.widgets[idx];
                let area = layout.area(widget.rect);
                if let WidgetKind::Table(table) = &mut widget.kind {
                    table.click(row - area.y, area);
                    return DialogOutcome::Running;
                }
                if let WidgetKind::ListBox(list) = &mut widget.kind {
                    let item = list.scroll_top + usize::from(row - area.y);
                    list.select_row(item, usize::from(area.height));
                    return if list.menu && item < list.items.len() && list.selected == item {
                        DialogOutcome::Accepted(widget.id)
                    } else {
                        DialogOutcome::Running
                    };
                }
                return self.activate_widget_at(idx);
            }
            return DialogOutcome::Running;
        }

        if let InputEvent::Key {
            code: KeyCode::Char(ch),
            modifiers,
        } = *event
            && !modifiers.control
            && !modifiers.command
            && !modifiers.option
            && let Some(idx) = self.focused_index
            && let WidgetKind::ListBox(list) = &mut self.widgets[idx].kind
            && list.menu
            && let Some(row) = list.hotkey_row(ch)
        {
            list.selected = row;
            return DialogOutcome::Accepted(self.widgets[idx].id);
        }

        // Alt+<hotkey> jumps to and triggers matching widget.
        if let InputEvent::Key {
            code: KeyCode::Char(ch),
            modifiers,
        } = *event
        {
            if modifiers.option && !modifiers.control && !modifiers.command {
                let target = ch.to_ascii_lowercase();
                if let Some(idx) = self
                    .widgets
                    .iter()
                    .position(|w| w.is_focusable() && w.hotkey() == Some(target))
                {
                    self.focus_widget(idx);
                    return self.activate_widget_at(idx);
                }
            }
        }

        if let Some(DialogWidget {
            rect,
            kind: WidgetKind::ComboBox(combo),
            ..
        }) = self.focused_index.and_then(|idx| self.widgets.get_mut(idx))
            && combo.expanded
        {
            let anchor = layout.area(*rect);
            let rows = combo.popup_rect(anchor, container).inset(1, 1).height;
            if combo.handle_input_with_rows(event, rows) {
                return DialogOutcome::Running;
            }
        }

        let focused = self.focused_index;
        for (idx, widget) in self.widgets.iter_mut().enumerate() {
            let area = layout.area(widget.rect);
            if let WidgetKind::Table(table) = &mut widget.kind
                && table.handle_input(event, area, focused == Some(idx))
            {
                return DialogOutcome::Running;
            }
        }

        if let Some(navigation) = ListNavigation::from_event(event) {
            let focused_field = self
                .focused_index
                .and_then(|index| self.widgets.get(index))
                .is_some_and(|widget| {
                    widget.is_focusable()
                        && matches!(
                            widget.kind,
                            WidgetKind::TextInput(_) | WidgetKind::ComboBox(_)
                        )
                });
            if !navigation.is_boundary() || !focused_field {
                self.navigate_list(navigation, layout);
                return DialogOutcome::Running;
            }
        }

        match event {
            InputEvent::Key {
                code: KeyCode::Escape,
                ..
            } => return DialogOutcome::Cancelled,
            InputEvent::Key {
                code: KeyCode::Tab,
                modifiers,
            } => {
                self.move_focus(!modifiers.shift);
                return DialogOutcome::Running;
            }
            InputEvent::Key {
                code: KeyCode::Enter,
                ..
            } => {
                if let Some(idx) = self.focused_index {
                    if let WidgetKind::Button(btn) = &self.widgets[idx].kind {
                        return if btn.is_cancel {
                            DialogOutcome::Cancelled
                        } else {
                            DialogOutcome::Accepted(self.widgets[idx].id)
                        };
                    }
                }
                if let Some(index) = self.default_button() {
                    return DialogOutcome::Accepted(self.widgets[index].id);
                }
                if let Some(idx) = self.focused_index
                    && matches!(self.widgets[idx].kind, WidgetKind::ListBox(_))
                {
                    return DialogOutcome::Accepted(self.widgets[idx].id);
                }
                return DialogOutcome::Running;
            }
            _ => {}
        }

        let Some(idx) = self.focused_index else {
            return DialogOutcome::Running;
        };
        let widget = &mut self.widgets[idx];
        match &mut widget.kind {
            WidgetKind::TextInput(input) => {
                let _ = input.handle_input(event);
            }
            WidgetKind::Checkbox(cb) => {
                if matches!(
                    event,
                    InputEvent::Key {
                        code: KeyCode::Char(' '),
                        ..
                    }
                ) {
                    cb.toggle();
                }
            }
            WidgetKind::RadioGroup(rg) => match event {
                InputEvent::Key {
                    code: KeyCode::Down | KeyCode::Right,
                    ..
                } => rg.select_next(),
                InputEvent::Key {
                    code: KeyCode::Up | KeyCode::Left,
                    ..
                } => rg.select_prev(),
                _ => {}
            },
            WidgetKind::ComboBox(combo) => {
                let _ = combo.handle_input(event);
            }
            WidgetKind::ListBox(lb) => {
                let vp = usize::from(layout.area(widget.rect).height);
                match event {
                    InputEvent::Key {
                        code: KeyCode::Down,
                        ..
                    }
                    | InputEvent::Key {
                        code: KeyCode::Right,
                        modifiers: Modifiers::NONE,
                    } => lb.move_selection(1, vp),
                    InputEvent::Key {
                        code: KeyCode::Up, ..
                    }
                    | InputEvent::Key {
                        code: KeyCode::Left,
                        modifiers: Modifiers::NONE,
                    } => lb.move_selection(-1, vp),
                    _ => {}
                }
            }
            WidgetKind::Button(btn) => {
                if let InputEvent::Key {
                    code: code @ (KeyCode::Left | KeyCode::Right),
                    modifiers: Modifiers::NONE,
                } = *event
                {
                    self.move_button_focus(code == KeyCode::Right);
                    return DialogOutcome::Running;
                }
                if matches!(
                    event,
                    InputEvent::Key {
                        code: KeyCode::Char(' '),
                        ..
                    }
                ) {
                    return if btn.is_cancel {
                        DialogOutcome::Cancelled
                    } else {
                        DialogOutcome::Accepted(widget.id)
                    };
                }
            }
            WidgetKind::Label(_) | WidgetKind::Separator | WidgetKind::Table(_) => {}
        }

        DialogOutcome::Running
    }

    fn activate_widget_at(&mut self, idx: usize) -> DialogOutcome {
        let Some(widget) = self.widgets.get_mut(idx) else {
            return DialogOutcome::Running;
        };
        match &mut widget.kind {
            WidgetKind::Checkbox(cb) => {
                cb.toggle();
                DialogOutcome::Running
            }
            WidgetKind::ComboBox(combo) => {
                combo.expanded = !combo.expanded;
                DialogOutcome::Running
            }
            WidgetKind::Button(btn) => {
                if btn.is_cancel {
                    DialogOutcome::Cancelled
                } else {
                    DialogOutcome::Accepted(widget.id)
                }
            }
            _ => DialogOutcome::Running,
        }
    }

    /// Renders the dialog frame, drop shadow, widgets, and any expanded combo popup.
    #[allow(clippy::too_many_lines)]
    pub fn render(
        &mut self,
        grid: &mut CellGrid,
        container: Rect,
        painter: &ChromePainter<'_>,
    ) -> Option<(u16, u16)> {
        let frame = self.frame_rect(container);
        if frame.width < 4 || frame.height < 3 {
            return None;
        }
        let warning = self.warning_style.then(|| painter.palette().for_warning());
        let warning_painter = warning.as_ref().map(ChromePainter::new);
        let painter = warning_painter.as_ref().unwrap_or(painter);
        let palette = painter.palette();
        let (box_colors, title_colors, text_colors) = if self.menu_style {
            (palette.menu_box, palette.menu_title, palette.menu_text)
        } else {
            (
                palette.dialog_box,
                palette.dialog_title,
                palette.dialog_text,
            )
        };

        painter.draw_drop_shadow(grid, frame);
        fill_rect(grid, frame, ' ', box_colors.fg, box_colors.bg, 0);
        painter.draw_outer_box(
            grid,
            frame,
            box_colors,
            title_colors,
            Some(&self.title),
            false,
        );

        if let Some(footer) = &self.footer {
            let text = format!(" {footer} ");
            let width = u16::try_from(text.chars().count())
                .unwrap_or(u16::MAX)
                .min(frame.width - 2);
            let x = frame.x + (frame.width - width) / 2;
            let y = frame.bottom() - 1;
            put_str_clipped(
                grid,
                Rect::new(x, y, width, 1),
                x,
                y,
                &text,
                title_colors.fg,
                title_colors.bg,
                0,
            );
        }

        let labels: Vec<&str> = self
            .footer_buttons
            .iter()
            .map(|(_, label)| label.as_str())
            .collect();
        self.footer_drawn =
            painter.draw_frame_buttons(grid, frame, &labels, box_colors, self.menu_style);

        self.reveal_focus(container);
        let layout = self.row_layout(container);
        let mut expanded_combo: Option<(usize, Rect)> = None;
        let mut cursor = None;
        let enter_index = self
            .focused_index
            .filter(|&idx| matches!(self.widgets[idx].kind, WidgetKind::Button(_)))
            .or_else(|| self.default_button());
        let rects: Vec<(Rect, bool)> = (0..self.widgets.len())
            .map(|idx| {
                let (rect, compact) = self.placed_rect(idx, layout.inner.width);
                (layout.area(rect), compact)
            })
            .collect();

        for (idx, (widget, (abs, compact))) in self.widgets.iter_mut().zip(rects).enumerate() {
            if abs.is_empty() {
                continue;
            }
            let focused = self.focused_index == Some(idx);
            match &mut widget.kind {
                WidgetKind::Label(text) => {
                    put_str_clipped(
                        grid,
                        abs,
                        abs.x,
                        abs.y,
                        text,
                        text_colors.fg,
                        text_colors.bg,
                        0,
                    );
                }
                WidgetKind::Separator => {
                    painter.draw_outer_separator(grid, frame, abs.y, box_colors);
                }
                WidgetKind::TextInput(input) => {
                    if let Some(pos) = input.render(grid, abs, painter, focused) {
                        cursor = Some(pos);
                    }
                }
                WidgetKind::Checkbox(cb) => {
                    painter.draw_checkbox(
                        grid,
                        abs,
                        abs.x,
                        abs.y,
                        cb.state,
                        &cb.label,
                        focused,
                        cb.disabled,
                    );
                }
                WidgetKind::RadioGroup(rg) => {
                    for (opt_i, opt) in rg.options.iter().enumerate() {
                        let row = abs.y + u16::try_from(opt_i).unwrap_or(0);
                        if row >= abs.bottom() {
                            break;
                        }
                        painter.draw_radio(
                            grid,
                            Rect::new(abs.x, row, abs.width, 1),
                            abs.x,
                            row,
                            opt_i == rg.selected,
                            opt,
                            focused && opt_i == rg.selected,
                            rg.disabled,
                        );
                    }
                }
                WidgetKind::ComboBox(combo) => {
                    combo.render(grid, abs, painter, focused);
                    if focused && combo.expanded {
                        expanded_combo = Some((idx, abs));
                    }
                }
                WidgetKind::ListBox(lb) => {
                    lb.render(grid, abs, painter, focused);
                }
                WidgetKind::Table(table) => table.render(grid, abs, painter, focused),
                WidgetKind::Button(btn) => {
                    let _ = btn.render(
                        grid,
                        abs.x,
                        abs.y,
                        painter,
                        focused,
                        enter_index == Some(idx),
                        compact,
                    );
                }
            }
        }

        if layout.missing > 0 && layout.body < layout.pinned {
            let steps = usize::from(layout.pinned - layout.body);
            painter.draw_vscrollbar(
                grid,
                frame.right() - 1,
                layout.inner.y,
                layout.body,
                usize::from(layout.scroll),
                steps + 1,
                box_colors,
            );
        }

        // Render expanded ComboBox popup above sibling widgets.
        if let Some((idx, anchor)) = expanded_combo {
            if let WidgetKind::ComboBox(combo) = &self.widgets[idx].kind {
                combo.render_popup(grid, anchor, painter);
            }
        }
        cursor
    }
}

/// Modal stack hosting zero or more layered [`Dialog`]s.
#[derive(Debug, Default)]
pub struct DialogHost {
    stack: Vec<Dialog>,
}

impl DialogHost {
    #[must_use]
    pub fn new() -> Self {
        Self { stack: Vec::new() }
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.stack.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn push(&mut self, dialog: Dialog) {
        self.stack.push(dialog);
    }

    pub fn pop(&mut self) -> Option<Dialog> {
        self.stack.pop()
    }

    #[must_use]
    pub fn top(&self) -> Option<&Dialog> {
        self.stack.last()
    }

    pub fn top_mut(&mut self) -> Option<&mut Dialog> {
        self.stack.last_mut()
    }

    /// Routes an event to the topmost dialog, popping and returning `(Dialog, DialogOutcome)`
    /// if the dialog closed (`Accepted` or `Cancelled`).
    pub fn handle_input(
        &mut self,
        event: &InputEvent,
        container: Rect,
    ) -> Option<(Dialog, DialogOutcome)> {
        let dialog = self.stack.last_mut()?;
        let outcome = dialog.handle_input(event, container);
        match outcome {
            DialogOutcome::Running => None,
            DialogOutcome::Accepted(id) if dialog.stays_open(id) => Some((dialog.clone(), outcome)),
            DialogOutcome::Accepted(_) | DialogOutcome::Cancelled => {
                self.stack.pop().map(|dlg| (dlg, outcome))
            }
        }
    }

    pub fn render(
        &mut self,
        grid: &mut CellGrid,
        container: Rect,
        painter: &ChromePainter<'_>,
    ) -> Option<(u16, u16)> {
        let mut cursor = None;
        for dialog in &mut self.stack {
            cursor = dialog.render(grid, container, painter);
        }
        cursor
    }
}
