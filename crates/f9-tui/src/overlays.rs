//! Non-blocking cancellable `StatusDialog`, `TransferProgress`, and `FindResultsView` overlays.

use std::fmt::Write as _;

use f9_contracts::{CellGrid, InputEvent, KeyCode, MouseButton, count_of};

use crate::buffer::{Rect, fill_rect, put_str_clipped};
use crate::chrome::{ButtonVisualState, ChromePainter};
use crate::navigation::ListNavigation;
use crate::panels::format_panel_time;
use crate::widgets::{button_spacing, button_width, keyed_label};

/// Outcome emitted by a cancellable overlay when handling input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayOutcome {
    Running,
    CancelRequested,
    /// Hide the progress dialog and keep the job running.
    Background,
}

/// Cancellable status dialog surfaced automatically when a background operation exceeds 2s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusDialogView {
    pub task_id: u64,
    pub title: String,
    pub message: String,
    pub elapsed_ms: u64,
    pub tick: u64,
}

impl StatusDialogView {
    #[must_use]
    pub fn new(task_id: u64, title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            task_id,
            title: title.into(),
            message: message.into(),
            elapsed_ms: 0,
            tick: 0,
        }
    }

    pub fn handle_input(&mut self, event: &InputEvent, container: Rect) -> OverlayOutcome {
        match *event {
            InputEvent::Key {
                code: KeyCode::Escape | KeyCode::Enter | KeyCode::Char(' '),
                ..
            } => OverlayOutcome::CancelRequested,
            InputEvent::MouseDown {
                col,
                row,
                button: MouseButton::Left,
                ..
            } => {
                let frame = self.frame_rect(container);
                let btn_row = frame.bottom().saturating_sub(3);
                if row == btn_row && col >= frame.x + 2 && col < frame.right().saturating_sub(2) {
                    OverlayOutcome::CancelRequested
                } else {
                    OverlayOutcome::Running
                }
            }
            _ => OverlayOutcome::Running,
        }
    }

    #[must_use]
    pub fn frame_rect(&self, container: Rect) -> Rect {
        Rect::centered(container, 52, 8)
    }

    #[allow(clippy::too_many_lines)]
    pub fn render(&self, grid: &mut CellGrid, container: Rect, painter: &ChromePainter<'_>) {
        let frame = self.frame_rect(container);
        if frame.width < 16 || frame.height < 6 {
            return;
        }
        let palette = painter.palette();
        painter.draw_drop_shadow(grid, frame);
        fill_rect(
            grid,
            frame,
            ' ',
            palette.dialog_box.fg,
            palette.dialog_box.bg,
            0,
        );
        painter.draw_outer_box(
            grid,
            frame,
            palette.dialog_box,
            palette.dialog_title,
            Some(&self.title),
            false,
        );

        let spinner_frames = ['|', '/', '-', '\\'];
        let spin = spinner_frames[usize::try_from(self.tick % 4).unwrap_or(0)];
        let secs = self.elapsed_ms / 1000;
        let line = format!("{spin} {} ({secs}s)", self.message);
        let text_rect = Rect::new(frame.x + 2, frame.y + 2, frame.width.saturating_sub(4), 1);
        put_str_clipped(
            grid,
            text_rect,
            text_rect.x,
            text_rect.y,
            &line,
            palette.dialog_text.fg,
            palette.dialog_text.bg,
            0,
        );

        let btn_label = "[Enter/Esc] &Cancel";
        let btn_w = button_width(btn_label, false);
        let btn_x = frame.x + frame.width.saturating_sub(btn_w) / 2;
        let btn_y = frame.bottom().saturating_sub(3);
        let _ = painter.draw_button(
            grid,
            btn_x,
            btn_y,
            btn_label,
            ButtonVisualState {
                focused: true,
                is_default: true,
                disabled: false,
                compact: false,
                on_border: false,
            },
            palette.dialog_box.bg,
        );
    }
}

/// Progress of the running Copy, Move or Delete job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferProgressView {
    pub task_id: u64,
    pub title: String,
    pub source: String,
    /// Empty for jobs that write nowhere, such as Delete.
    pub destination: String,
    pub current_item: String,
    pub file_done: u64,
    pub file_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub items_done: u64,
    pub items_total: u64,
    pub elapsed_ms: u64,
    pub focused_abort: bool,
    /// Uses the warning colours.
    pub warning: bool,
}

const PROGRESS_WIDTH: u16 = 66;
const BACKGROUND_BUTTON: u16 = 24;
const ABORT_BUTTON: u16 = 17;

fn fraction(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64).clamp(0.0, 1.0) as f32
    }
}

fn clock(seconds: u64) -> String {
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

/// The end of `path` when it does not fit `width`.
pub(crate) fn end_of(path: &str, width: usize) -> String {
    let count = path.chars().count();
    if count <= width {
        return path.to_owned();
    }
    let tail: String = path.chars().skip(count + 1 - width).collect();
    format!("…{tail}")
}

impl TransferProgressView {
    #[must_use]
    pub fn new(task_id: u64, title: impl Into<String>) -> Self {
        Self {
            task_id,
            title: title.into(),
            focused_abort: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn byte_fraction(&self) -> f32 {
        fraction(self.bytes_done, self.bytes_total)
    }

    #[must_use]
    pub fn item_fraction(&self) -> f32 {
        fraction(self.items_done, self.items_total)
    }

    /// Elapsed time, remaining time and speed.
    #[must_use]
    pub fn timing(&self) -> String {
        let elapsed = self.elapsed_ms / 1000;
        let mut line = format!("Elapsed {}", clock(elapsed));
        // A speed measured over a very short time would mislead.
        let speed = (self.elapsed_ms >= 500)
            .then(|| self.bytes_done.saturating_mul(1000) / self.elapsed_ms)
            .filter(|speed| *speed > 0);
        if let Some(speed) = speed {
            let left = self.bytes_total.saturating_sub(self.bytes_done) / speed;
            let _ = write!(
                line,
                "  Remaining {}  {}/s",
                clock(left),
                format_bytes(speed)
            );
        }
        line
    }

    #[must_use]
    pub fn frame_rect(&self, container: Rect) -> Rect {
        let height = if self.destination.is_empty() { 11 } else { 14 };
        Rect::centered(container, PROGRESS_WIDTH, height)
    }

    fn button_columns(frame: Rect) -> (u16, u16) {
        let total = BACKGROUND_BUTTON + 2 + ABORT_BUTTON;
        let background = frame.x + frame.width.saturating_sub(total) / 2;
        (background, background + BACKGROUND_BUTTON + 2)
    }

    pub fn handle_input(&mut self, event: &InputEvent, container: Rect) -> OverlayOutcome {
        match *event {
            InputEvent::Key {
                code: KeyCode::Escape | KeyCode::Char('a' | 'A'),
                ..
            } => OverlayOutcome::CancelRequested,
            InputEvent::Key {
                code: KeyCode::Tab | KeyCode::Left | KeyCode::Right,
                ..
            } => {
                self.focused_abort = !self.focused_abort;
                OverlayOutcome::Running
            }
            InputEvent::Key {
                code: KeyCode::Char('b' | 'B'),
                ..
            } => OverlayOutcome::Background,
            InputEvent::Key {
                code: KeyCode::Enter | KeyCode::Char(' '),
                ..
            } => {
                if self.focused_abort {
                    OverlayOutcome::CancelRequested
                } else {
                    OverlayOutcome::Background
                }
            }
            InputEvent::MouseDown {
                col,
                row,
                button: MouseButton::Left,
                ..
            } => {
                let frame = self.frame_rect(container);
                let (background, abort) = Self::button_columns(frame);
                if row != frame.bottom().saturating_sub(3) {
                    OverlayOutcome::Running
                } else if (background..background + BACKGROUND_BUTTON).contains(&col) {
                    OverlayOutcome::Background
                } else if (abort..abort + ABORT_BUTTON).contains(&col) {
                    OverlayOutcome::CancelRequested
                } else {
                    OverlayOutcome::Running
                }
            }
            _ => OverlayOutcome::Running,
        }
    }

    pub fn render(&self, grid: &mut CellGrid, container: Rect, painter: &ChromePainter<'_>) {
        let frame = self.frame_rect(container);
        if frame.width < 36 || frame.height < 9 {
            return;
        }
        let warning = self.warning.then(|| painter.palette().for_warning());
        let warning_painter = warning.as_ref().map(ChromePainter::new);
        let painter = warning_painter.as_ref().unwrap_or(painter);
        let palette = painter.palette();
        painter.draw_drop_shadow(grid, frame);
        fill_rect(
            grid,
            frame,
            ' ',
            palette.dialog_box.fg,
            palette.dialog_box.bg,
            0,
        );
        painter.draw_outer_box(
            grid,
            frame,
            palette.dialog_box,
            palette.dialog_title,
            Some(&self.title),
            false,
        );

        let x = frame.x + 2;
        let inner = frame.width.saturating_sub(4);
        let text = |grid: &mut CellGrid, row: u16, line: &str| {
            put_str_clipped(
                grid,
                Rect::new(x, row, inner, 1),
                x,
                row,
                line,
                palette.dialog_text.fg,
                palette.dialog_text.bg,
                0,
            );
        };
        let bar = |grid: &mut CellGrid, row: u16, value: f32| {
            let width = inner.saturating_sub(6);
            painter.draw_progress_bar(grid, x, row, width, value, palette.dialog_text);
            let percent = format!("{:3}%", (value * 100.0).round() as u32);
            put_str_clipped(
                grid,
                Rect::new(x + width + 1, row, 5, 1),
                x + width + 1,
                row,
                &percent,
                palette.dialog_text.fg,
                palette.dialog_text.bg,
                0,
            );
        };
        let path_width = usize::from(inner.saturating_sub(6));
        let mut row = frame.y + 1;
        if self.destination.is_empty() {
            text(grid, row, &end_of(&self.current_item, usize::from(inner)));
            row += 1;
        } else {
            text(
                grid,
                row,
                &format!("From  {}", end_of(&self.source, path_width)),
            );
            row += 1;
            text(
                grid,
                row,
                &format!("To    {}", end_of(&self.destination, path_width)),
            );
            row += 1;
            text(grid, row, &end_of(&self.current_item, usize::from(inner)));
            row += 1;
            bar(grid, row, fraction(self.file_done, self.file_total));
            row += 1;
        }
        painter.draw_outer_separator(grid, frame, row, palette.dialog_box);
        row += 1;
        let total = if self.bytes_total > 0 {
            self.byte_fraction()
        } else {
            self.item_fraction()
        };
        bar(grid, row, total);
        row += 1;
        let summary = if self.items_total == 0 {
            "Scanning…".to_owned()
        } else if self.destination.is_empty() {
            format!(
                "{} of {}",
                self.items_done,
                count_of(
                    usize::try_from(self.items_total).unwrap_or(usize::MAX),
                    "item"
                )
            )
        } else {
            format!(
                "Files: {} of {}   {} of {}",
                self.items_done,
                self.items_total,
                format_bytes(self.bytes_done),
                format_bytes(self.bytes_total),
            )
        };
        text(grid, row, &summary);
        row += 1;
        text(grid, row, &self.timing());
        row += 1;
        painter.draw_outer_separator(grid, frame, row, palette.dialog_box);

        let (background, abort) = Self::button_columns(frame);
        let button_row = frame.bottom().saturating_sub(3);
        for (column, label, focused) in [
            (
                background,
                keyed_label("[Enter] ", "&Background", !self.focused_abort),
                !self.focused_abort,
            ),
            (abort, "(Esc) &Abort".to_owned(), self.focused_abort),
        ] {
            let _ = painter.draw_button(
                grid,
                column,
                button_row,
                &label,
                ButtonVisualState {
                    focused,
                    is_default: focused,
                    disabled: false,
                    compact: false,
                    on_border: false,
                },
                palette.dialog_box.bg,
            );
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// Lifecycle state of a streaming Find File results window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindResultsStatus {
    Running,
    Completed,
    Stopped,
    Truncated,
}

/// Display row for a single hit inside [`FindResultsView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindResultItem {
    pub dir_label: String,
    pub name: String,
    pub size: u64,
    pub mtime_sec: i64,
    pub mode: u32,
    pub is_dir: bool,
    pub can_edit: bool,
}

/// Action emitted by [`FindResultsView`] back to the shell host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindResultsAction {
    None,
    NewSearch,
    GoTo(usize),
    View(usize),
    Edit(usize),
    SendToPanel,
    Stop,
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FindListRow {
    DirHeader(String),
    Hit(usize),
}

/// Full-grid streaming Find File results window with directory grouping and live actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindResultsView {
    pub mask: String,
    pub items: Vec<FindResultItem>,
    pub files_found: usize,
    pub folders_found: usize,
    pub status: FindResultsStatus,
    pub current_location: String,
    pub content_progress_pct: Option<u8>,
    pub selected_hit: usize,
    pub scroll_row: usize,
    pub focused_button: usize,
    user_moved_button_focus: bool,
    rows: Vec<FindListRow>,
    last_dir_header: Option<String>,
}

const FIND_BUTTON_NEW_SEARCH: usize = 0;
const FIND_BUTTON_GO_TO: usize = 1;
const FIND_BUTTON_VIEW: usize = 2;
const FIND_BUTTON_EDIT: usize = 3;
const FIND_BUTTON_PANEL: usize = 4;
const FIND_BUTTON_STOP_OR_CANCEL: usize = 5;
const FIND_BUTTON_COUNT: usize = 6;

impl FindResultsView {
    /// Creates an initially empty running results window so search feedback appears immediately.
    #[must_use]
    pub fn new(mask: impl Into<String>, initial_location: impl Into<String>) -> Self {
        let mask_str = mask.into();
        let display_mask = if mask_str.trim().is_empty() {
            "*".to_owned()
        } else {
            mask_str
        };
        Self {
            mask: display_mask,
            items: Vec::new(),
            files_found: 0,
            folders_found: 0,
            status: FindResultsStatus::Running,
            current_location: initial_location.into(),
            content_progress_pct: None,
            selected_hit: 0,
            scroll_row: 0,
            focused_button: FIND_BUTTON_STOP_OR_CANCEL,
            user_moved_button_focus: false,
            rows: Vec::new(),
            last_dir_header: None,
        }
    }

    pub fn push_item(&mut self, item: FindResultItem) {
        let was_empty = self.items.is_empty();
        if item.is_dir {
            self.folders_found += 1;
        } else {
            self.files_found += 1;
        }
        if self.last_dir_header.as_deref() != Some(item.dir_label.as_str()) {
            self.last_dir_header = Some(item.dir_label.clone());
            self.rows
                .push(FindListRow::DirHeader(item.dir_label.clone()));
        }
        let idx = self.items.len();
        self.items.push(item);
        self.rows.push(FindListRow::Hit(idx));
        if was_empty && !self.user_moved_button_focus {
            self.selected_hit = 0;
            self.focused_button = FIND_BUTTON_GO_TO;
        }
    }

    pub fn set_progress(&mut self, location: impl Into<String>, content_progress_pct: Option<u8>) {
        self.current_location = location.into();
        self.content_progress_pct = content_progress_pct;
    }

    pub fn finish(&mut self, status: FindResultsStatus) {
        self.status = status;
        self.content_progress_pct = None;
        if !self.is_button_enabled(self.focused_button) {
            self.focused_button = if self.items.is_empty() {
                FIND_BUTTON_NEW_SEARCH
            } else {
                FIND_BUTTON_GO_TO
            };
        }
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.status == FindResultsStatus::Running
    }

    #[must_use]
    pub fn selected_item(&self) -> Option<&FindResultItem> {
        self.items.get(self.selected_hit)
    }

    #[must_use]
    pub fn is_button_enabled(&self, idx: usize) -> bool {
        match idx {
            FIND_BUTTON_NEW_SEARCH | FIND_BUTTON_STOP_OR_CANCEL => true,
            FIND_BUTTON_GO_TO | FIND_BUTTON_PANEL => !self.items.is_empty(),
            FIND_BUTTON_VIEW => self.selected_item().is_some_and(|item| !item.is_dir),
            FIND_BUTTON_EDIT => self
                .selected_item()
                .is_some_and(|item| !item.is_dir && item.can_edit),
            _ => false,
        }
    }

    #[must_use]
    pub fn frame_rect(&self, container: Rect) -> Rect {
        let w = container
            .width
            .saturating_sub(4)
            .max(40)
            .min(container.width);
        let h = container
            .height
            .saturating_sub(2)
            .max(12)
            .min(container.height);
        Rect::new(
            container.x + container.width.saturating_sub(w) / 2,
            container.y + container.height.saturating_sub(h) / 2,
            w,
            h,
        )
    }

    fn list_rect(&self, container: Rect) -> Rect {
        let frame = self.frame_rect(container);
        let list_h = frame.height.saturating_sub(6).max(1);
        Rect::new(
            frame.x + 2,
            frame.y + 1,
            frame.width.saturating_sub(4),
            list_h,
        )
    }

    fn selected_row_index(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row, FindListRow::Hit(idx) if *idx == self.selected_hit))
    }

    fn ensure_selection_visible(&mut self, viewport_rows: usize) {
        let Some(row_idx) = self.selected_row_index() else {
            self.scroll_row = 0;
            return;
        };
        let vp = viewport_rows.max(1);
        let target_top = if row_idx > 0
            && matches!(self.rows.get(row_idx - 1), Some(FindListRow::DirHeader(_)))
        {
            row_idx - 1
        } else {
            row_idx
        };
        if target_top < self.scroll_row {
            self.scroll_row = target_top;
        } else if row_idx >= self.scroll_row + vp {
            self.scroll_row = row_idx + 1 - vp;
        }
    }

    fn move_selection(&mut self, delta: isize, viewport_rows: usize) {
        if self.items.is_empty() {
            return;
        }
        let max_idx = self.items.len().saturating_sub(1);
        self.select_hit(
            self.selected_hit.saturating_add_signed(delta).min(max_idx),
            viewport_rows,
        );
    }

    fn navigate_rows(&mut self, navigation: ListNavigation, viewport_rows: usize) {
        let Some(row) = self.selected_row_index() else {
            return;
        };
        let target = navigation.target(row, self.rows.len(), viewport_rows);
        let hit_index = |row: &FindListRow| match *row {
            FindListRow::Hit(idx) => Some(idx),
            FindListRow::DirHeader(_) => None,
        };
        let selected = if navigation.is_backward() {
            self.rows[..=target]
                .iter()
                .rev()
                .find_map(hit_index)
                .unwrap_or(0)
        } else {
            self.rows[target..]
                .iter()
                .find_map(hit_index)
                .unwrap_or(self.items.len() - 1)
        };
        self.select_hit(selected, viewport_rows);
    }

    fn select_hit(&mut self, index: usize, viewport_rows: usize) {
        self.selected_hit = index;
        self.ensure_selection_visible(viewport_rows);
        if !self.is_button_enabled(self.focused_button) {
            self.focused_button = FIND_BUTTON_GO_TO;
        }
    }

    fn step_button_focus(&mut self, delta: isize) {
        for step in 1..=FIND_BUTTON_COUNT {
            let candidate = if delta >= 0 {
                (self.focused_button + step) % FIND_BUTTON_COUNT
            } else {
                (self.focused_button + FIND_BUTTON_COUNT - (step % FIND_BUTTON_COUNT))
                    % FIND_BUTTON_COUNT
            };
            if self.is_button_enabled(candidate) {
                self.focused_button = candidate;
                self.user_moved_button_focus = true;
                break;
            }
        }
    }

    fn activate_button(&self, idx: usize) -> FindResultsAction {
        if !self.is_button_enabled(idx) {
            return FindResultsAction::None;
        }
        match idx {
            FIND_BUTTON_NEW_SEARCH => FindResultsAction::NewSearch,
            FIND_BUTTON_GO_TO => FindResultsAction::GoTo(self.selected_hit),
            FIND_BUTTON_VIEW => FindResultsAction::View(self.selected_hit),
            FIND_BUTTON_EDIT => FindResultsAction::Edit(self.selected_hit),
            FIND_BUTTON_PANEL => FindResultsAction::SendToPanel,
            FIND_BUTTON_STOP_OR_CANCEL => {
                if self.is_running() {
                    FindResultsAction::Stop
                } else {
                    FindResultsAction::Close
                }
            }
            _ => FindResultsAction::None,
        }
    }

    /// The labels, whether they are drawn compact, and the gap between them. Key hints are
    /// dropped when even a tight row has no room for them.
    fn button_labels(&self, frame: Rect) -> ([String; FIND_BUTTON_COUNT], bool, u16) {
        let last = if self.is_running() { "&Stop" } else { "Cancel" };
        let hinted = [
            "&New search".to_owned(),
            keyed_label(
                "[Enter] ",
                "&Go to",
                self.focused_button == FIND_BUTTON_GO_TO,
            ),
            "(F3) &View".to_owned(),
            "(F4) &Edit".to_owned(),
            "&Panel".to_owned(),
            format!("(Esc) {last}"),
        ];
        let plain = ["&New search", "&Go to", "&View", "&Edit", "&Panel", last].map(str::to_owned);
        let room = frame.width.saturating_sub(2);
        let spacing = |labels: &[String]| {
            button_spacing(room, labels.len(), |compact| {
                labels
                    .iter()
                    .map(|label| button_width(label, compact))
                    .sum()
            })
        };
        if let Some((compact, gap)) = spacing(&hinted) {
            return (hinted, compact, gap);
        }
        let (compact, gap) = spacing(&plain).unwrap_or((true, 0));
        (plain, compact, gap)
    }

    fn button_layout(&self, frame: Rect) -> [(u16, u16); FIND_BUTTON_COUNT] {
        let (labels, compact, gap) = self.button_labels(frame);
        let widths = labels.map(|label| button_width(&label, compact));
        let gaps = gap * u16::try_from(FIND_BUTTON_COUNT - 1).unwrap_or(0);
        let total: u16 = widths.iter().sum::<u16>() + gaps;
        let mut x = frame.x + frame.width.saturating_sub(total) / 2;
        widths.map(|width| {
            let at = x;
            x = x.saturating_add(width + gap);
            (at, width)
        })
    }

    #[allow(clippy::too_many_lines)]
    pub fn handle_input(&mut self, event: &InputEvent, container: Rect) -> FindResultsAction {
        let list_rect = self.list_rect(container);
        let vp = usize::from(list_rect.height).max(1);
        if let Some(navigation) = ListNavigation::from_event(event) {
            self.navigate_rows(navigation, vp);
            return FindResultsAction::None;
        }

        match *event {
            InputEvent::Key { code, modifiers } => {
                if modifiers.option && !modifiers.control && !modifiers.command {
                    if let KeyCode::Char(ch) = code {
                        return match ch.to_ascii_lowercase() {
                            'n' => self.activate_button(FIND_BUTTON_NEW_SEARCH),
                            'g' => self.activate_button(FIND_BUTTON_GO_TO),
                            'v' => self.activate_button(FIND_BUTTON_VIEW),
                            'e' => self.activate_button(FIND_BUTTON_EDIT),
                            'p' => self.activate_button(FIND_BUTTON_PANEL),
                            's' if self.is_running() => FindResultsAction::Stop,
                            _ => FindResultsAction::None,
                        };
                    }
                }
                if !modifiers.control && !modifiers.option && !modifiers.command {
                    match code {
                        KeyCode::Escape => {
                            return if self.is_running() {
                                FindResultsAction::Stop
                            } else {
                                FindResultsAction::Close
                            };
                        }
                        KeyCode::Up => {
                            self.move_selection(-1, vp);
                            return FindResultsAction::None;
                        }
                        KeyCode::Down => {
                            self.move_selection(1, vp);
                            return FindResultsAction::None;
                        }
                        KeyCode::Tab => {
                            self.step_button_focus(if modifiers.shift { -1 } else { 1 });
                            return FindResultsAction::None;
                        }
                        KeyCode::Left => {
                            self.step_button_focus(-1);
                            return FindResultsAction::None;
                        }
                        KeyCode::Right => {
                            self.step_button_focus(1);
                            return FindResultsAction::None;
                        }
                        KeyCode::Function(3) => {
                            return self.activate_button(FIND_BUTTON_VIEW);
                        }
                        KeyCode::Function(4) => {
                            return self.activate_button(FIND_BUTTON_EDIT);
                        }
                        KeyCode::Enter => {
                            return self.activate_button(self.focused_button);
                        }
                        _ => {}
                    }
                }
                FindResultsAction::None
            }
            InputEvent::MouseDown {
                col,
                row,
                button: MouseButton::Left,
                ..
            } => {
                let frame = self.frame_rect(container);
                let btn_row = frame.bottom().saturating_sub(2);
                if row == btn_row {
                    let layout = self.button_layout(frame);
                    for (idx, (bx, bw)) in layout.into_iter().enumerate() {
                        if col >= bx && col < bx.saturating_add(bw) && self.is_button_enabled(idx) {
                            self.focused_button = idx;
                            self.user_moved_button_focus = true;
                            return self.activate_button(idx);
                        }
                    }
                    return FindResultsAction::None;
                }
                if list_rect.contains(col, row) {
                    let row_offset = usize::from(row - list_rect.y);
                    let row_idx = self.scroll_row + row_offset;
                    if let Some(&FindListRow::Hit(hit_idx)) = self.rows.get(row_idx) {
                        self.selected_hit = hit_idx;
                        self.ensure_selection_visible(vp);
                    }
                }
                FindResultsAction::None
            }
            InputEvent::Scroll { delta_y, .. } => {
                if delta_y > 0 {
                    self.move_selection(-3, vp);
                } else if delta_y < 0 {
                    self.move_selection(3, vp);
                }
                FindResultsAction::None
            }
            _ => FindResultsAction::None,
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn render(&self, grid: &mut CellGrid, container: Rect, painter: &ChromePainter<'_>) {
        let palette = painter.palette();
        let frame = self.frame_rect(container);
        let title = format!("Find: {}", self.mask);
        painter.draw_drop_shadow(grid, frame);
        let backdrop = palette.dialog_box;
        fill_rect(grid, frame, ' ', backdrop.fg, backdrop.bg, 0);
        painter.draw_outer_box(
            grid,
            frame,
            palette.dialog_box,
            palette.dialog_title,
            Some(&title),
            false,
        );

        let list_rect = self.list_rect(container);
        let has_scrollbar = self.rows.len() > usize::from(list_rect.height);
        let text_w = if has_scrollbar {
            list_rect.width.saturating_sub(1)
        } else {
            list_rect.width
        };
        let text_clip = Rect::new(list_rect.x, list_rect.y, text_w, list_rect.height);

        fill_rect(
            grid,
            list_rect,
            ' ',
            palette.dialog_list.fg,
            palette.dialog_list.bg,
            0,
        );

        if self.rows.is_empty() {
            let empty_msg = match self.status {
                FindResultsStatus::Running => "Searching…",
                FindResultsStatus::Completed | FindResultsStatus::Truncated => {
                    "(No matching items found)"
                }
                FindResultsStatus::Stopped => "(Search stopped — no matches)",
            };
            put_str_clipped(
                grid,
                text_clip,
                list_rect.x + 1,
                list_rect.y,
                empty_msg,
                palette.dialog_disabled.fg,
                palette.dialog_list.bg,
                0,
            );
        } else {
            for r in 0..list_rect.height {
                let row_idx = self.scroll_row + usize::from(r);
                let Some(row_kind) = self.rows.get(row_idx) else {
                    break;
                };
                let y = list_rect.y + r;
                let row_clip = Rect::new(list_rect.x, y, text_w, 1);
                match row_kind {
                    FindListRow::DirHeader(dir) => {
                        let line = format!("─ {dir} ");
                        put_str_clipped(
                            grid,
                            row_clip,
                            list_rect.x,
                            y,
                            &line,
                            palette.dialog_text_highlight.fg,
                            palette.dialog_list.bg,
                            0,
                        );
                    }
                    FindListRow::Hit(hit_idx) => {
                        let Some(item) = self.items.get(*hit_idx) else {
                            continue;
                        };
                        let selected = *hit_idx == self.selected_hit;
                        let colors = if selected {
                            palette.dialog_list_selected
                        } else {
                            palette.dialog_list
                        };
                        fill_rect(grid, row_clip, ' ', colors.fg, colors.bg, 0);
                        let date_str = format_hit_time(item.mtime_sec);
                        let size_str = if item.is_dir {
                            format!("{:>10}", "<DIR>")
                        } else {
                            format!("{:>10}", format_find_size(item.size))
                        };
                        let attrs = format_posix_mode(item.mode, item.is_dir);
                        let row_text = format!(" {date_str} {size_str} {attrs} {}", item.name);
                        put_str_clipped(
                            grid,
                            row_clip,
                            list_rect.x,
                            y,
                            &row_text,
                            colors.fg,
                            colors.bg,
                            0,
                        );
                    }
                }
            }
        }

        if has_scrollbar {
            let max_scroll = self
                .rows
                .len()
                .saturating_sub(usize::from(list_rect.height));
            painter.draw_vscrollbar(
                grid,
                list_rect.right().saturating_sub(1),
                list_rect.y,
                list_rect.height,
                self.scroll_row,
                max_scroll + 1,
                palette.dialog_box,
            );
        }

        let sep1_row = frame.bottom().saturating_sub(5);
        painter.draw_outer_separator(grid, frame, sep1_row, palette.dialog_box);
        let count_caption = format!(
            " Files: {}, Folders: {} ",
            self.files_found, self.folders_found
        );
        let cap_len = u16::try_from(count_caption.chars().count()).unwrap_or(0);
        let cap_x = frame.x + frame.width.saturating_sub(cap_len) / 2;
        put_str_clipped(
            grid,
            Rect::new(frame.x + 2, sep1_row, frame.width.saturating_sub(4), 1),
            cap_x,
            sep1_row,
            &count_caption,
            palette.dialog_title.fg,
            palette.dialog_box.bg,
            0,
        );

        let status_row = frame.bottom().saturating_sub(4);
        let status_clip = Rect::new(frame.x + 2, status_row, frame.width.saturating_sub(4), 1);
        let status_line = match self.status {
            FindResultsStatus::Running => match self.content_progress_pct {
                Some(pct) => format!("Searching ({pct}%): {}", self.current_location),
                None => format!("Searching: {}", self.current_location),
            },
            FindResultsStatus::Completed => format!(
                "Completed — {}, {}",
                count_of(self.files_found, "file"),
                count_of(self.folders_found, "folder")
            ),
            FindResultsStatus::Stopped => format!(
                "Stopped — {}, {}",
                count_of(self.files_found, "file"),
                count_of(self.folders_found, "folder")
            ),
            FindResultsStatus::Truncated => format!(
                "Truncated — {}, {}",
                count_of(self.files_found, "file"),
                count_of(self.folders_found, "folder")
            ),
        };
        put_str_clipped(
            grid,
            status_clip,
            frame.x + 2,
            status_row,
            &status_line,
            palette.dialog_text.fg,
            palette.dialog_box.bg,
            0,
        );

        let sep2_row = frame.bottom().saturating_sub(3);
        painter.draw_outer_separator(grid, frame, sep2_row, palette.dialog_box);

        let btn_row = frame.bottom().saturating_sub(2);
        let (labels, compact, _) = self.button_labels(frame);
        let layout = self.button_layout(frame);
        let default_btn = if self.items.is_empty() {
            FIND_BUTTON_STOP_OR_CANCEL
        } else {
            FIND_BUTTON_GO_TO
        };
        for (idx, ((bx, _), label)) in layout.into_iter().zip(labels).enumerate() {
            let enabled = self.is_button_enabled(idx);
            let _ = painter.draw_button(
                grid,
                bx,
                btn_row,
                &label,
                ButtonVisualState {
                    focused: idx == self.focused_button,
                    is_default: idx == default_btn,
                    disabled: !enabled,
                    compact,
                    on_border: false,
                },
                palette.dialog_box.bg,
            );
        }
    }
}

fn format_find_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.1}G", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1}M", bytes as f64 / MIB as f64)
    } else if bytes >= 100 * KIB {
        format!("{}K", bytes / KIB)
    } else {
        bytes.to_string()
    }
}

fn format_posix_mode(mode: u32, is_dir: bool) -> String {
    let mut s = String::with_capacity(10);
    s.push(if is_dir { 'd' } else { '-' });
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0o7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

fn format_hit_time(secs: i64) -> String {
    if secs <= 0 {
        return "---- -- -- --:--".to_owned();
    }
    format_panel_time(Some(secs), "%Y-%m-%d %H:%M")
}

#[cfg(test)]
mod tests {
    use f9_contracts::{CellGrid, InputEvent, KeyCode, Modifiers};

    use crate::buffer::{Rect, extract_plain_text};
    use crate::chrome::{ChromePainter, ThemePalette};
    use crate::shell::{FindFileDialogOptions, TuiShell};

    use super::*;

    #[test]
    fn find_results_view_streams_hits_toggles_buttons_and_switches_stop_to_cancel() {
        let mut view = FindResultsView::new("*.rs", "/tmp/work");
        let palette = ThemePalette::nu8_default();
        let painter = ChromePainter::new(&palette);
        let bounds = Rect::new(0, 0, 100, 26);
        let key = |code| InputEvent::Key {
            code,
            modifiers: Modifiers::NONE,
        };

        assert!(view.is_running());
        assert!(!view.is_button_enabled(FIND_BUTTON_GO_TO));
        assert!(!view.is_button_enabled(FIND_BUTTON_VIEW));
        assert!(!view.is_button_enabled(FIND_BUTTON_EDIT));
        assert!(!view.is_button_enabled(FIND_BUTTON_PANEL));

        let mut grid = CellGrid::new(100, 26);
        view.render(&mut grid, bounds, &painter);
        let initial_text = extract_plain_text(&grid, bounds);
        assert!(initial_text.contains("Find: *.rs"));
        assert!(initial_text.contains("Stop"));
        assert!(initial_text.contains("Files: 0, Folders: 0"));

        view.set_progress("/tmp/work/src/main.rs", Some(50));
        for (name, size, mode, is_dir) in [("main.rs", 1024, 0o644, false), ("sub", 0, 0o755, true)]
        {
            view.push_item(FindResultItem {
                dir_label: "/tmp/work/src".to_owned(),
                name: name.to_owned(),
                size,
                mtime_sec: 1_700_000_000,
                mode,
                is_dir,
                can_edit: !is_dir,
            });
        }
        assert!(view.is_button_enabled(FIND_BUTTON_GO_TO));
        assert!(view.is_button_enabled(FIND_BUTTON_VIEW));
        assert!(view.is_button_enabled(FIND_BUTTON_EDIT));
        assert!(view.is_button_enabled(FIND_BUTTON_PANEL));

        view.render(&mut grid, bounds, &painter);
        let live_text = extract_plain_text(&grid, bounds);
        assert!(live_text.contains("Files: 1, Folders: 1"));
        assert!(live_text.contains("/tmp/work/src"));
        assert!(live_text.contains("main.rs"));
        assert!(live_text.contains(&format_panel_time(Some(1_700_000_000), "%Y-%m-%d %H:%M")));
        assert!(live_text.contains("Searching (50%)"));

        for folder in 0..30 {
            view.push_item(FindResultItem {
                dir_label: format!("/tmp/work/folder-{folder}"),
                name: "file.rs".to_owned(),
                size: 0,
                mtime_sec: 0,
                mode: 0o644,
                is_dir: false,
                can_edit: true,
            });
        }
        view.step_button_focus(1);
        let button = view.focused_button;
        let first = view.selected_row_index().unwrap();
        let visible = usize::from(view.list_rect(bounds).height);
        view.handle_input(&key(KeyCode::PageDown), bounds);
        assert_eq!(view.focused_button, button);
        assert_eq!(view.selected_row_index(), Some(first + visible + 1));
        view.handle_input(&key(KeyCode::PageUp), bounds);
        view.handle_input(&key(KeyCode::PageUp), bounds);
        assert_eq!(view.selected_row_index(), Some(first));
        view.handle_input(&key(KeyCode::End), bounds);
        assert_eq!(view.selected_hit, view.items.len() - 1);
        view.handle_input(&key(KeyCode::Home), bounds);
        assert_eq!(view.selected_hit, 0);

        assert_eq!(
            view.handle_input(&key(KeyCode::Escape), bounds),
            FindResultsAction::Stop
        );
        view.finish(FindResultsStatus::Stopped);
        view.render(&mut grid, bounds, &painter);
        let stopped_text = extract_plain_text(&grid, bounds);
        assert!(stopped_text.contains("Stopped"));
        assert!(stopped_text.contains("Cancel"));
        assert_eq!(
            view.handle_input(&key(KeyCode::Escape), bounds),
            FindResultsAction::Close
        );

        let mut shell = TuiShell::new(100, 30, palette, Vec::new());
        shell
            .dialog_host
            .push(TuiShell::find_file_dialog_with_options(
                &FindFileDialogOptions::default(),
            ));
        shell.render();
        let before = extract_plain_text(shell.front_grid(), shell.buffer.bounds());
        assert!(before.contains("Containing text (optional):"));
        let _ = shell.handle_input(&InputEvent::Key {
            code: KeyCode::Char('h'),
            modifiers: Modifiers {
                option: true,
                ..Modifiers::NONE
            },
        });
        let after = extract_plain_text(shell.front_grid(), shell.buffer.bounds());
        assert!(after.contains("Containing hex"));
    }
}
