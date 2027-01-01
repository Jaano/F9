//! Dual-panel views for `f9-tui`:
//!
//! - `FileList` (Full and Brief columns, selection, quick-find, sort modes, file highlighting, status footer)
//! - `TreeList` (`Ctrl+T` directory tree with `├─` / `│` / `└─` connectors)
//! - `InfoList` (`Ctrl+L` volume and directory summary)
//! - `QuickView` (`Ctrl+Q` live text/hex preview of the opposite panel's focused file)

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use f9_contracts::{
    CellGrid, CustomGlyph, HighlightRule, HighlightSlotStyle, HighlightState, HighlightTarget,
    InfoRow, InfoSection, PanelEntry, RgbColor, cell_flags, count_of, highlight_attr,
    parse_highlight_size,
};
use rayon::prelude::*;

use crate::buffer::{
    Rect, char_display_width, fill_rect, put_str_clipped, shorten_end, shorten_middle,
    str_display_width,
};
use crate::chrome::{ChromePainter, ColorPair};
use crate::doc_view::DocumentViewState;
use crate::processes::{ProcessColumn, process_layout, process_name};
use crate::widgets::TextInput;

/// Threshold above which panel sorting fans out across `rayon::par_sort_by`.
const PARALLEL_SORT_THRESHOLD: usize = 4096;

const QUICK_SEARCH_WIDTH: u16 = 22;
const QUICK_SEARCH_HEIGHT: u16 = 3;

/// Active view mode for a left or right panel slot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PanelViewMode {
    #[default]
    Full,
    Brief,
    Medium,
    Wide,
    Detailed,
    Descriptions,
    LongDescriptions,
    Owners,
    Links,
    AlternativeFull,
    Tree,
    Info,
    QuickView,
}

impl PanelViewMode {
    pub const PRESETS: [(Self, &str, &str, [&str; 2]); 10] = [
        (
            Self::Brief,
            "Brief",
            "Ctrl+1",
            ["panel.left_brief", "panel.right_brief"],
        ),
        (
            Self::Medium,
            "&Medium",
            "Ctrl+2",
            ["panel.left_medium", "panel.right_medium"],
        ),
        (
            Self::Full,
            "Full",
            "Ctrl+3",
            ["panel.left_full", "panel.right_full"],
        ),
        (
            Self::Wide,
            "&Wide",
            "Ctrl+4",
            ["panel.left_wide", "panel.right_wide"],
        ),
        (
            Self::Detailed,
            "&Detailed",
            "Ctrl+5",
            ["panel.left_detailed", "panel.right_detailed"],
        ),
        (
            Self::Descriptions,
            "De&scriptions",
            "Ctrl+6",
            ["panel.left_descriptions", "panel.right_descriptions"],
        ),
        (
            Self::LongDescriptions,
            "L&ong descriptions",
            "Ctrl+7",
            [
                "panel.left_long_descriptions",
                "panel.right_long_descriptions",
            ],
        ),
        (
            Self::Owners,
            "File ow&ners",
            "Ctrl+8",
            ["panel.left_owners", "panel.right_owners"],
        ),
        (
            Self::Links,
            "File lin&ks",
            "Ctrl+9",
            ["panel.left_links", "panel.right_links"],
        ),
        (
            Self::AlternativeFull,
            "&Alternative full",
            "Ctrl+0",
            [
                "panel.left_alternative_full",
                "panel.right_alternative_full",
            ],
        ),
    ];

    pub const fn full_width(self) -> bool {
        matches!(self, Self::Detailed | Self::LongDescriptions)
    }

    pub(crate) fn name_columns(self, width: u16) -> u16 {
        match self {
            Self::Brief => brief_column_count(width),
            Self::Medium => brief_column_count(width).min(2),
            _ => 1,
        }
    }

    fn metadata_width(self, field: MetadataColumn, width: u16) -> u16 {
        if self == Self::Detailed {
            match field {
                MetadataColumn::Size
                | MetadataColumn::Allocated
                | MetadataColumn::Owner
                | MetadataColumn::Group => 6,
                _ => field.width(width),
            }
        } else {
            field.width(width)
        }
    }

    fn metadata_columns(self) -> &'static [MetadataColumn] {
        use MetadataColumn::{
            Accessed, Allocated, Attributes, Created, Date, Description, Group, Links, Modified,
            Owner, Size, Time,
        };
        match self {
            Self::Full => &[Size, Date, Time],
            Self::Wide => &[Size],
            Self::Detailed => &[
                Size, Allocated, Modified, Created, Accessed, Owner, Group, Attributes,
            ],
            Self::Descriptions => &[Description],
            Self::LongDescriptions => &[Size, Description],
            Self::Owners => &[Size, Owner, Group],
            Self::Links => &[Size, Links],
            Self::AlternativeFull => &[Size, Date],
            _ => &[],
        }
    }
}

/// A column beside the name, of files or of processes.
#[derive(Clone, Copy)]
enum Column {
    File(MetadataColumn),
    Process(ProcessColumn),
}

impl Column {
    fn heading(self) -> &'static str {
        match self {
            Self::File(column) => column.heading(),
            Self::Process(column) => column.heading(),
        }
    }

    fn value(self, entry: &PanelEntry, measured: bool, width: u16) -> String {
        match self {
            Self::File(column) => column.value(entry, measured, width),
            Self::Process(column) => column.value(entry, width),
        }
    }

    const fn align_right(self) -> bool {
        match self {
            Self::File(column) => column.align_right(),
            Self::Process(column) => column.align_right(),
        }
    }
}

#[derive(Clone, Copy)]
enum MetadataColumn {
    Size,
    Allocated,
    Date,
    Time,
    Modified,
    Created,
    Accessed,
    Owner,
    Group,
    Links,
    Attributes,
    Description,
}

impl MetadataColumn {
    fn heading(self) -> &'static str {
        match self {
            Self::Size => "Size",
            Self::Allocated => "Alloc",
            Self::Date => "Date",
            Self::Time => "Time",
            Self::Modified => "Modified",
            Self::Created => "Created",
            Self::Accessed => "Accessed",
            Self::Owner => "Owner",
            Self::Group => "Group",
            Self::Links => "Links",
            Self::Attributes => "Attributes",
            Self::Description => "Description",
        }
    }

    fn width(self, inner_width: u16) -> u16 {
        match self {
            Self::Size | Self::Allocated | Self::Owner | Self::Group => 10,
            Self::Date | Self::Attributes => 11,
            Self::Time | Self::Links => 6,
            Self::Modified | Self::Created | Self::Accessed => 15,
            Self::Description => inner_width.saturating_mul(3) / 5,
        }
    }

    fn value(self, entry: &PanelEntry, measured: bool, width: u16) -> String {
        if entry.name == ".." && !matches!(self, Self::Size) {
            return String::new();
        }
        match self {
            Self::Size if entry.name == ".." => "<UP>".to_owned(),
            Self::Size if entry.is_dir && !measured => "<DIR>".to_owned(),
            Self::Size => format_column_size(entry.size, usize::from(width)),
            Self::Allocated => format_column_size(entry.packed_size, usize::from(width)),
            Self::Date => format_panel_time(Some(entry.mtime_sec), "%Y-%m-%d"),
            Self::Time => format_panel_time(Some(entry.mtime_sec), "%H:%M"),
            Self::Modified => format_panel_time(Some(entry.mtime_sec), "%y-%m-%d %H:%M"),
            Self::Created => format_panel_time(entry.created_sec, "%y-%m-%d %H:%M"),
            Self::Accessed => format_panel_time(entry.accessed_sec, "%y-%m-%d %H:%M"),
            Self::Owner => entry.owner.to_string(),
            Self::Group => entry.group.to_string(),
            Self::Links => entry
                .links
                .map_or_else(String::new, |links| links.to_string()),
            Self::Attributes => format_mode_rwx(entry.mode),
            Self::Description => entry.description.to_string(),
        }
    }

    const fn align_right(self) -> bool {
        matches!(self, Self::Size | Self::Allocated | Self::Links)
    }
}

pub(crate) fn format_panel_time(seconds: Option<i64>, pattern: &str) -> String {
    seconds
        .filter(|seconds| *seconds != 0)
        .and_then(|seconds| jiff::Timestamp::from_second(seconds).ok())
        .map_or_else(String::new, |date| {
            date.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime(pattern)
                .to_string()
        })
}

/// Column sort criterion for [`FileListState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortMode {
    #[default]
    Name,
    Extension,
    Size,
    Modified,
    Unsorted,
    Created,
    Accessed,
    Changed,
    Description,
    Owner,
    Allocated,
    Links,
    FullName,
}

impl SortMode {
    pub const MODES: [(Self, &str, Option<&str>, char, &str); 13] = [
        (Self::Name, "Name", Some("Ctrl+F3"), 'n', "panel.sort_name"),
        (
            Self::Extension,
            "Extension",
            Some("Ctrl+F4"),
            'e',
            "panel.sort_extension",
        ),
        (
            Self::Modified,
            "Modification time",
            Some("Ctrl+F5"),
            'm',
            "panel.sort_modified",
        ),
        (Self::Size, "Size", Some("Ctrl+F6"), 's', "panel.sort_size"),
        (
            Self::Unsorted,
            "Unsorted",
            Some("Ctrl+F7"),
            'u',
            "panel.sort_unsorted",
        ),
        (
            Self::Created,
            "Creation time",
            Some("Ctrl+F8"),
            'c',
            "panel.sort_created",
        ),
        (
            Self::Accessed,
            "Access time",
            Some("Ctrl+F9"),
            'a',
            "panel.sort_accessed",
        ),
        (
            Self::Changed,
            "Change time",
            None,
            'h',
            "panel.sort_changed",
        ),
        (
            Self::Description,
            "Description",
            Some("Ctrl+F10"),
            'd',
            "panel.sort_description",
        ),
        (
            Self::Owner,
            "Owner",
            Some("Ctrl+F11"),
            'o',
            "panel.sort_owner",
        ),
        (
            Self::Allocated,
            "Allocated size",
            None,
            'p',
            "panel.sort_allocated",
        ),
        (
            Self::Links,
            "Number of links",
            None,
            'l',
            "panel.sort_links",
        ),
        (
            Self::FullName,
            "Full name",
            None,
            'f',
            "panel.sort_full_name",
        ),
    ];

    pub(crate) fn function_shortcut(
        key: u8,
    ) -> (Self, &'static str, Option<&'static str>, char, &'static str) {
        let index = usize::from(key - 3) + usize::from(key >= 10);
        Self::MODES[index]
    }

    fn tag(self, descending: bool) -> char {
        let tag = Self::MODES
            .iter()
            .find(|mode| mode.0 == self)
            .map_or(' ', |mode| mode.3);
        if descending {
            tag.to_ascii_uppercase()
        } else {
            tag
        }
    }
}

/// Volume statistics displayed in `InfoList` (`Ctrl+L`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelVolumeStats {
    pub mount_point: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub is_apfs: bool,
}

/// Single flattened row in `TreeList` (`Ctrl+T`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub name: String,
    pub full_path: String,
    pub depth: usize,
    pub is_last: bool,
    pub ancestor_has_more: Vec<bool>,
}

/// Preview payload rendered inside `QuickView` (`Ctrl+Q`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickViewContent {
    /// The lines hold folder totals.
    pub is_folder: bool,
    pub file_name: String,
    pub total_bytes: u64,
    pub is_binary: bool,
    pub lines: Vec<String>,
}

pub type HighlightMaskMatchFn = Arc<dyn Fn(usize, &str) -> bool + Send + Sync>;

/// Precompiled mask-matching callback injected by `f9-ffi` (`f9-core::FileMask`) for highlight rules.
#[derive(Clone)]
pub struct HighlightMaskMatcher(pub HighlightMaskMatchFn);

impl fmt::Debug for HighlightMaskMatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HighlightMaskMatcher(..)")
    }
}

#[derive(Debug, Clone)]
struct ResolvedEntryHighlight {
    file_colors: ColorPair,
    file_flags: u16,
    mark_colors: ColorPair,
    mark_flags: u16,
    mark: String,
    indent: u8,
    matched: bool,
}

/// Stateful model for a single F9 file panel (left or right).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
pub struct FileListState {
    pub title: String,
    /// What the Info panel shows, and its first visible line.
    pub info: Vec<InfoSection>,
    pub info_scroll: usize,
    /// Shown as `~` in the title bar; empty when unknown.
    pub home_dir: String,
    pub raw_entries: Vec<PanelEntry>,
    pub visible_entries: Vec<PanelEntry>,
    pub selected: BTreeSet<String>,
    pub previous_selected: BTreeSet<String>,
    pub filter_active: bool,
    /// Folder sizes calculated on request, as (size, allocated size) by entry name.
    pub measured: BTreeMap<String, (u64, u64)>,
    pub show_title_bar: bool,
    pub cursor: usize,
    pub scroll_top: usize,
    pub view_mode: PanelViewMode,
    pub sort_mode: SortMode,
    pub sort_descending: bool,
    /// Order of a process listing, kept apart from the order of files.
    pub process_sort: ProcessColumn,
    pub process_sort_descending: bool,
    pub show_hidden: bool,
    pub highlight_files: bool,
    /// The bottom border shows the folder's total size and file count.
    pub show_totals: bool,
    /// The bottom border shows the volume's free space, when it is known.
    pub show_free: bool,
    pub show_column_titles: bool,
    /// The line below the files, about the focused entry or the selection.
    pub show_status: bool,
    pub show_scrollbar: bool,
    pub show_sort_mode: bool,
    /// Selecting by mask or extension, selecting all and inverting include folders.
    pub select_folders: bool,
    pub dirs_first: bool,
    pub selected_first: bool,
    pub executables_first: bool,
    pub sort_groups: bool,
    pub numeric_sort: bool,
    pub case_sensitive_sort: bool,
    pub quick_search: Option<String>,
    pub highlight_rules: Vec<HighlightRule>,
    pub highlight_mask_matcher: Option<HighlightMaskMatcher>,
    pub volume_stats: PanelVolumeStats,
    pub tree_rows: Vec<TreeRow>,
    pub tree_cursor: usize,
    tree_scroll_top: usize,
    pub quick_view: QuickViewContent,
    pub quick_view_doc: Option<DocumentViewState>,
}

impl Default for FileListState {
    fn default() -> Self {
        Self::new("")
    }
}

impl FileListState {
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            info: Vec::new(),
            info_scroll: 0,
            title: title.into(),
            home_dir: String::new(),
            raw_entries: Vec::new(),
            visible_entries: Vec::new(),
            selected: BTreeSet::new(),
            previous_selected: BTreeSet::new(),
            filter_active: false,
            measured: BTreeMap::new(),
            show_title_bar: true,
            cursor: 0,
            scroll_top: 0,
            view_mode: PanelViewMode::Full,
            sort_mode: SortMode::Name,
            sort_descending: false,
            process_sort: ProcessColumn::Name,
            process_sort_descending: false,
            show_hidden: true,
            highlight_files: true,
            show_totals: true,
            show_free: true,
            show_column_titles: true,
            show_status: true,
            show_scrollbar: false,
            show_sort_mode: true,
            select_folders: false,
            dirs_first: true,
            selected_first: false,
            executables_first: false,
            sort_groups: false,
            numeric_sort: false,
            case_sensitive_sort: false,
            quick_search: None,
            highlight_rules: Vec::new(),
            highlight_mask_matcher: None,
            volume_stats: PanelVolumeStats::default(),
            tree_rows: Vec::new(),
            tree_cursor: 0,
            tree_scroll_top: 0,
            quick_view: QuickViewContent::default(),
            quick_view_doc: None,
        }
    }

    /// Replaces the raw directory entries and re-applies filtering + sorting while preserving cursor by name.
    pub fn set_entries(&mut self, title: impl Into<String>, entries: Vec<PanelEntry>) {
        let mut prev_name = self.focused_entry().map(|e| e.name.to_string());
        self.follow_processes(&entries, &mut prev_name);
        self.title = title.into();
        self.raw_entries = entries;
        self.apply_measured();
        self.rebuild_visible(prev_name.as_deref());
    }

    /// Keeps the cursor and selection on their processes when one changes its name.
    fn follow_processes(&mut self, entries: &[PanelEntry], cursor: &mut Option<String>) {
        if !self.is_process_list() {
            return;
        }
        let names: HashMap<i32, &str> = entries
            .iter()
            .filter_map(|entry| Some((entry.process.as_ref()?.pid, entry.name.as_str())))
            .collect();
        for old in &self.raw_entries {
            let Some(new) = old.process.as_ref().and_then(|p| names.get(&p.pid)) else {
                continue;
            };
            if old.name == **new {
                continue;
            }
            if self.selected.remove(old.name.as_str()) {
                self.selected.insert((*new).to_owned());
            }
            if cursor.as_deref() == Some(old.name.as_str()) {
                *cursor = Some((*new).to_owned());
            }
        }
    }

    /// Whether the rows are processes, which have their own columns and order.
    #[must_use]
    pub fn is_process_list(&self) -> bool {
        self.raw_entries
            .first()
            .is_some_and(|entry| entry.process.is_some())
    }

    pub(crate) fn name_columns(&self, width: u16) -> u16 {
        if self.is_process_list() {
            1
        } else {
            self.view_mode.name_columns(width)
        }
    }

    /// Applies a sort command to a process listing. `descending` is chosen by the column
    /// when absent, and reversed when the column already orders the list.
    pub(crate) fn sort_processes(&mut self, command: &str, descending: Option<bool>) {
        let Some(column) = ProcessColumn::from_command(command) else {
            return;
        };
        self.process_sort_descending = descending.unwrap_or_else(|| {
            if self.process_sort == column {
                !self.process_sort_descending
            } else {
                column.starts_descending()
            }
        });
        self.process_sort = column;
        self.relayout_sort();
    }

    /// Records the calculated size of the folder `name`, or of this folder for `..`.
    pub fn set_measured(&mut self, name: &str, size: u64, allocated: u64) {
        let prev_name = self.focused_entry().map(|e| e.name.clone());
        self.measured.insert(name.to_owned(), (size, allocated));
        self.apply_measured();
        self.rebuild_visible(prev_name.as_deref());
    }

    fn apply_measured(&mut self) {
        for entry in self.raw_entries.iter_mut().filter(|entry| entry.is_dir) {
            if let Some(&(size, allocated)) = self.measured.get(entry.name.as_str()) {
                entry.size = size;
                entry.packed_size = allocated;
            }
        }
    }

    pub fn set_sort(&mut self, mode: SortMode, descending: bool) {
        let prev_name = self.focused_entry().map(|e| e.name.clone());
        self.sort_mode = mode;
        self.sort_descending = descending;
        self.rebuild_visible(prev_name.as_deref());
    }

    /// File rows that fit into a panel `height` rows high.
    pub(crate) fn list_rows(&self, height: u16) -> u16 {
        height.saturating_sub(
            2 + u16::from(self.show_column_titles) + 2 * u16::from(self.show_status),
        )
    }

    pub(crate) fn focus_row_at(&mut self, rect: Rect, col: u16, row: u16) -> bool {
        let inner = rect.inset(1, 1);
        if self.view_mode == PanelViewMode::Tree {
            if !inner.contains(col, row) {
                return false;
            }
            let index = self.tree_scroll_top + usize::from(row - inner.y);
            if index < self.tree_rows.len() {
                self.tree_cursor = index;
                return true;
            }
            return false;
        }
        if matches!(
            self.view_mode,
            PanelViewMode::Info | PanelViewMode::QuickView
        ) || inner.width < 8
        {
            return false;
        }
        let rows = self.list_rows(rect.height);
        let list_y = inner.y + u16::from(self.show_column_titles);
        let columns = self.name_columns(inner.width);
        let column_width = inner.width / columns;
        let list = Rect::new(inner.x, list_y, column_width * columns, rows);
        if !list.contains(col, row) {
            return false;
        }
        let column = (col - list.x) / column_width;
        let index =
            self.scroll_top + usize::from(column) * usize::from(rows) + usize::from(row - list_y);
        if index < self.visible_entries.len() {
            self.cursor = index;
            return true;
        }
        false
    }

    pub fn choose_sort(&mut self, mode: SortMode) {
        self.set_sort(
            mode,
            mode != SortMode::Unsorted && self.sort_mode == mode && !self.sort_descending,
        );
    }

    fn selection_changed(&mut self) {
        if self.selected_first {
            self.relayout_sort();
        }
    }

    pub fn relayout_sort(&mut self) {
        let prev_name = self.focused_entry().map(|e| e.name.clone());
        self.rebuild_visible(prev_name.as_deref());
    }

    pub fn toggle_hidden(&mut self) {
        let prev_name = self.focused_entry().map(|e| e.name.clone());
        self.show_hidden = !self.show_hidden;
        self.rebuild_visible(prev_name.as_deref());
    }

    pub fn rebuild_visible(&mut self, preserve_cursor_name: Option<&str>) {
        let mut dots: Option<PanelEntry> = None;
        let mut rest: Vec<PanelEntry> = Vec::with_capacity(self.raw_entries.len());

        for entry in &self.raw_entries {
            if entry.name == ".." {
                dots = Some(entry.clone());
                continue;
            }
            if !self.show_hidden && entry.is_hidden {
                continue;
            }
            rest.push(entry.clone());
        }

        self.sort_entries(&mut rest);

        self.visible_entries.clear();
        if let Some(d) = dots {
            self.visible_entries.push(d);
        }
        self.visible_entries.extend(rest);

        // Drop selections that no longer exist in the directory.
        let valid_names: BTreeSet<&str> = self
            .visible_entries
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        self.selected
            .retain(|name| valid_names.contains(name.as_str()));

        if let Some(name) = preserve_cursor_name {
            if let Some(pos) = self.visible_entries.iter().position(|e| e.name == name) {
                self.cursor = pos;
                return;
            }
        }
        if self.visible_entries.is_empty() {
            self.cursor = 0;
        } else {
            self.cursor = self.cursor.min(self.visible_entries.len() - 1);
        }
    }

    #[must_use]
    pub fn focused_entry(&self) -> Option<&PanelEntry> {
        self.visible_entries.get(self.cursor)
    }

    fn sort_entries(&self, rest: &mut [PanelEntry]) {
        let processes = rest.first().is_some_and(|entry| entry.process.is_some());
        if processes {
            let text = |a: &str, b: &str| {
                compare_panel_text(a, b, self.case_sensitive_sort, self.numeric_sort)
            };
            rest.sort_by(|a, b| {
                let selected = |e: &PanelEntry| self.selected.contains(e.name.as_str());
                if self.selected_first && selected(a) != selected(b) {
                    return selected(b).cmp(&selected(a));
                }
                let order = self.process_sort.compare(a, b, text);
                if self.process_sort_descending {
                    order.reverse()
                } else {
                    order
                }
            });
            return;
        }
        if self.sort_mode != SortMode::Unsorted || self.selected_first || self.executables_first {
            let groups: Option<HashMap<_, _>> = (self.sort_groups
                && matches!(
                    self.sort_mode,
                    SortMode::Name | SortMode::Extension | SortMode::FullName
                ))
            .then(|| {
                rest.iter()
                    .map(|entry| {
                        let attrs = entry_highlight_attributes(entry);
                        let index = self
                            .highlight_rules
                            .iter()
                            .enumerate()
                            .find(|(index, rule)| {
                                self.matches_highlight_rule(entry, attrs, *index, rule)
                            })
                            .map_or(usize::MAX, |(index, _)| index);
                        (entry.name.clone(), index)
                    })
                    .collect()
            });
            let cmp_text = |a: &str, b: &str| {
                compare_panel_text(a, b, self.case_sensitive_sort, self.numeric_sort)
            };
            let cmp_entries = |a: &PanelEntry, b: &PanelEntry| {
                if self.selected_first {
                    let order = self
                        .selected
                        .contains(b.name.as_str())
                        .cmp(&self.selected.contains(a.name.as_str()));
                    if !order.is_eq() {
                        return order;
                    }
                }
                if self.dirs_first && a.is_dir != b.is_dir {
                    return b.is_dir.cmp(&a.is_dir);
                }
                if self.executables_first {
                    let is_executable = |e: &PanelEntry| !e.is_dir && e.mode & 0o111 != 0;
                    let order = is_executable(b).cmp(&is_executable(a));
                    if !order.is_eq() {
                        return order;
                    }
                }
                if let Some(groups) = &groups {
                    let order = groups.get(&a.name).cmp(&groups.get(&b.name));
                    if !order.is_eq() {
                        return order;
                    }
                }
                let ord = match self.sort_mode {
                    SortMode::Name => cmp_text(
                        a.name.rsplit('/').next().unwrap_or(&a.name),
                        b.name.rsplit('/').next().unwrap_or(&b.name),
                    ),
                    SortMode::FullName => cmp_text(&a.name, &b.name),
                    SortMode::Extension => {
                        cmp_text(file_extension_slice(&a.name), file_extension_slice(&b.name))
                    }
                    SortMode::Size => a.size.cmp(&b.size),
                    SortMode::Modified => {
                        (a.mtime_sec, a.mtime_nsec).cmp(&(b.mtime_sec, b.mtime_nsec))
                    }
                    SortMode::Created => a.created_sec.cmp(&b.created_sec),
                    SortMode::Accessed => a.accessed_sec.cmp(&b.accessed_sec),
                    SortMode::Changed => a.changed_sec.cmp(&b.changed_sec),
                    SortMode::Description => cmp_text(&a.description, &b.description),
                    SortMode::Owner => cmp_text(&a.owner, &b.owner),
                    SortMode::Allocated => a.packed_size.cmp(&b.packed_size),
                    SortMode::Links => a.links.cmp(&b.links),
                    SortMode::Unsorted => return std::cmp::Ordering::Equal,
                }
                .then_with(|| cmp_text(&a.name, &b.name));
                if self.sort_descending {
                    ord.reverse()
                } else {
                    ord
                }
            };
            if rest.len() >= PARALLEL_SORT_THRESHOLD {
                rest.par_sort_by(cmp_entries);
            } else {
                rest.sort_by(cmp_entries);
            }
        }
    }

    /// Returns selected item names in panel order, or the focused item name (excluding `".."`).
    #[must_use]
    pub fn target_names(&self) -> Vec<String> {
        if !self.selected.is_empty() {
            let mut names: Vec<String> = self
                .visible_entries
                .iter()
                .map(|entry| entry.name.to_string())
                .filter(|name| self.selected.contains(name.as_str()))
                .collect();
            // Items a filter hides are still selected.
            if names.len() < self.selected.len() {
                let shown: std::collections::HashSet<_> = names.iter().cloned().collect();
                let hidden = self.selected.iter().filter(|name| !shown.contains(*name));
                names.extend(hidden.cloned());
            }
            return names;
        }
        self.focused_entry()
            .filter(|e| e.name != "..")
            .map(|e| vec![e.name.to_string()])
            .unwrap_or_default()
    }

    pub fn move_cursor(&mut self, delta: isize, viewport_rows: usize) {
        if self.view_mode == PanelViewMode::Tree {
            if self.tree_rows.is_empty() {
                return;
            }
            let max_idx = self.tree_rows.len() - 1;
            if delta < 0 {
                self.tree_cursor = self.tree_cursor.saturating_sub(delta.unsigned_abs());
            } else {
                self.tree_cursor = (self.tree_cursor + delta.unsigned_abs()).min(max_idx);
            }
            return;
        }
        if self.visible_entries.is_empty() {
            return;
        }
        let max_idx = self.visible_entries.len() - 1;
        if delta < 0 {
            self.cursor = self.cursor.saturating_sub(delta.unsigned_abs());
        } else {
            self.cursor = (self.cursor + delta.unsigned_abs()).min(max_idx);
        }
        let vp = viewport_rows.max(1);
        if self.cursor < self.scroll_top {
            self.scroll_top = self.cursor;
        } else if self.cursor >= self.scroll_top + vp {
            self.scroll_top = self.cursor + 1 - vp;
        }
    }

    pub(crate) fn move_tree_sibling(&mut self, forward: bool) {
        let Some(depth) = self.tree_rows.get(self.tree_cursor).map(|row| row.depth) else {
            return;
        };
        let next = if forward {
            self.tree_rows
                .iter()
                .enumerate()
                .skip(self.tree_cursor + 1)
                .take_while(|(_, row)| row.depth >= depth)
                .find(|(_, row)| row.depth == depth)
        } else {
            self.tree_rows
                .iter()
                .enumerate()
                .take(self.tree_cursor)
                .rev()
                .take_while(|(_, row)| row.depth >= depth)
                .find(|(_, row)| row.depth == depth)
        };
        if let Some((index, _)) = next {
            self.tree_cursor = index;
        }
    }

    /// Saves the current selection set so `Ctrl+M` can restore it later.
    pub fn save_selection_snapshot(&mut self) {
        self.previous_selected.clone_from(&self.selected);
    }

    /// Swaps the current selection with the saved previous selection (`Ctrl+M`),
    /// retaining only entries currently visible in the panel.
    pub fn restore_previous_selection(&mut self) {
        std::mem::swap(&mut self.selected, &mut self.previous_selected);
        let valid_names: BTreeSet<&str> = self
            .visible_entries
            .iter()
            .filter(|e| e.name != "..")
            .map(|e| e.name.as_str())
            .collect();
        self.selected
            .retain(|name| valid_names.contains(name.as_str()));
        self.selection_changed();
    }

    /// Toggles selection on the focused item (`Insert`) and advances cursor by 1.
    pub fn toggle_select_focused(&mut self, viewport_rows: usize) {
        if let Some(name) = self
            .focused_entry()
            .filter(|e| e.name != "..")
            .map(|e| e.name.to_string())
        {
            if !self.selected.remove(&name) {
                self.selected.insert(name);
            }
        }
        self.move_cursor(1, viewport_rows);
        self.selection_changed();
    }

    /// Moves cursor by `delta` while toggling selection across all traversed items (`Shift+Arrows`/`PgUp`/`PgDn`/`Home`/`End`).
    pub fn move_cursor_selecting(&mut self, delta: isize, viewport_rows: usize) {
        if self.view_mode == PanelViewMode::Tree || self.visible_entries.is_empty() {
            self.move_cursor(delta, viewport_rows);
            return;
        }
        self.save_selection_snapshot();
        let start = self.cursor;
        let max_idx = self.visible_entries.len() - 1;
        let end = if delta < 0 {
            start.saturating_sub(delta.unsigned_abs())
        } else {
            (start + delta.unsigned_abs()).min(max_idx)
        };
        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        // Range-selection semantics: apply the inverse of the anchor item's state.
        let select_state = self
            .visible_entries
            .get(start)
            .filter(|e| e.name != "..")
            .is_none_or(|e| !self.selected.contains(e.name.as_str()));
        let indices: Vec<usize> = if start == end {
            vec![start]
        } else if delta.unsigned_abs() == 1 {
            // Single-step Shift+Up / Shift+Down toggles the item left behind (start) and moves to end.
            vec![start]
        } else {
            (lo..=hi).collect()
        };
        for idx in indices {
            if let Some(entry) = self.visible_entries.get(idx) {
                if entry.name == ".." {
                    continue;
                }
                if select_state {
                    self.selected.insert(entry.name.to_string());
                } else {
                    self.selected.remove(entry.name.as_str());
                }
            }
        }
        self.cursor = end;
        let vp = viewport_rows.max(1);
        if self.cursor < self.scroll_top {
            self.scroll_top = self.cursor;
        } else if self.cursor >= self.scroll_top + vp {
            self.scroll_top = self.cursor + 1 - vp;
        }
        self.selection_changed();
    }

    /// Selects all visible non-`..` entries (`Ctrl+Num +`).
    pub fn select_all(&mut self) {
        self.save_selection_snapshot();
        for entry in &self.visible_entries {
            if entry.name != ".." && (self.select_folders || !entry.is_dir) {
                self.selected.insert(entry.name.to_string());
            }
        }
        self.selection_changed();
    }

    /// Clears all selections (`Ctrl+Num -`).
    pub fn unselect_all(&mut self) {
        self.save_selection_snapshot();
        self.selected.clear();
        self.selection_changed();
    }

    /// Selects or unselects all visible items sharing the focused item's extension (`Alt+Num +` / `Alt+Num -`).
    pub fn select_same_extension(&mut self, select: bool) -> usize {
        let Some(focused) = self.focused_entry().filter(|e| e.name != "..") else {
            return 0;
        };
        let target_ext = file_extension(&focused.name);
        self.select_group(|entry| file_extension(&entry.name) == target_ext, select)
    }

    /// Like [`Self::select_where`], leaving out folders as the user has set. Use it for what
    /// matches a pattern.
    pub fn select_group<F>(&mut self, predicate: F, select: bool) -> usize
    where
        F: Fn(&PanelEntry) -> bool,
    {
        let folders = self.select_folders || !select;
        self.select_where(
            |entry| (folders || !entry.is_dir) && predicate(entry),
            select,
        )
    }

    /// Selects or unselects all visible non-`..` entries matching `predicate`.
    pub fn select_where<F>(&mut self, predicate: F, select: bool) -> usize
    where
        F: Fn(&PanelEntry) -> bool,
    {
        self.save_selection_snapshot();
        let mut changed = 0_usize;
        for entry in &self.visible_entries {
            if entry.name == ".." || !predicate(entry) {
                continue;
            }
            if select {
                if self.selected.insert(entry.name.to_string()) {
                    changed += 1;
                }
            } else if self.selected.remove(entry.name.as_str()) {
                changed += 1;
            }
        }
        self.selection_changed();
        changed
    }

    /// Inverts selection across all non-`..` entries (`*` / `Num *`).
    pub fn invert_selection(&mut self) {
        self.save_selection_snapshot();
        for entry in &self.visible_entries {
            if entry.name == ".." {
                continue;
            }
            if !self.selected.remove(entry.name.as_str()) && (self.select_folders || !entry.is_dir)
            {
                self.selected.insert(entry.name.to_string());
            }
        }
        self.selection_changed();
    }

    /// Opens quick search or extends its prefix, and jumps the cursor to the first match.
    pub fn push_quick_search_char(&mut self, ch: char, viewport_rows: usize) -> bool {
        self.quick_search.get_or_insert_default().push(ch);
        self.find_quick_search(viewport_rows)
    }

    /// Whether the entry under the cursor starts with the open quick-search prefix.
    pub(crate) fn quick_search_matches(&self) -> bool {
        let needle = self.quick_search.as_deref().unwrap_or("").to_lowercase();
        let name = if self.view_mode == PanelViewMode::Tree {
            self.tree_rows
                .get(self.tree_cursor)
                .map(|row| row.name.as_str())
        } else {
            self.focused_entry().map(|entry| entry.name.as_str())
        };
        name.is_some_and(|name| name.to_lowercase().starts_with(&needle))
    }

    pub(crate) fn pop_quick_search_char(&mut self, viewport_rows: usize) {
        if let Some(query) = &mut self.quick_search
            && query.pop().is_some()
        {
            self.find_quick_search(viewport_rows);
        }
    }

    fn find_quick_search(&mut self, viewport_rows: usize) -> bool {
        let needle = self.quick_search.as_deref().unwrap_or("").to_lowercase();
        if needle.is_empty() {
            return false;
        }
        let matches = |name: &str| name.to_lowercase().starts_with(&needle);
        if self.view_mode == PanelViewMode::Tree {
            let found = self.tree_rows.iter().position(|row| matches(&row.name));
            self.tree_cursor = found.unwrap_or(self.tree_cursor);
            return found.is_some();
        }
        let found = self
            .visible_entries
            .iter()
            .position(|entry| entry.name != ".." && matches(&entry.name));
        if let Some(index) = found {
            self.cursor = index;
            self.move_cursor(0, viewport_rows);
        }
        found.is_some()
    }

    pub fn clear_quick_search(&mut self) {
        self.quick_search = None;
    }

    /// Renders this panel in its active [`PanelViewMode`] inside `rect`.
    pub fn render(
        &mut self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: &ChromePainter<'_>,
        is_active: bool,
    ) {
        if rect.width < 10 || rect.height < 6 {
            return;
        }
        let palette = painter.palette();
        fill_rect(
            grid,
            rect,
            ' ',
            palette.panel_text.fg,
            palette.panel_text.bg,
            0,
        );
        let title_colors = if is_active {
            palette.panel_title_selected
        } else {
            palette.panel_title
        };
        let panel_title = self.title_bar_text(rect.width.saturating_sub(6));
        painter.draw_outer_box(
            grid,
            rect,
            palette.panel_box,
            title_colors,
            self.show_title_bar.then_some(panel_title.as_str()),
            palette.chrome.thin_panel_top,
        );

        match self.view_mode {
            PanelViewMode::Tree => self.render_tree(grid, rect, *painter, is_active),
            PanelViewMode::Info => self.render_info(grid, rect, *painter),
            PanelViewMode::QuickView => self.render_quick_view(grid, rect, *painter),
            _ => self.render_file_list(grid, rect, *painter, is_active),
        }
    }

    /// The bottom border's text and the column of its separator. Short units save room, and the
    /// free space is left out where even they do not fit.
    fn totals_text(&self, room: u16) -> (String, Option<usize>) {
        [(false, true), (true, true), (true, false)]
            .into_iter()
            .map(|(short, free)| self.totals_with(short, free))
            .find(|(text, _)| str_display_width(text) <= room)
            .unwrap_or_default()
    }

    fn totals_with(&self, short: bool, with_free: bool) -> (String, Option<usize>) {
        let free = (with_free && self.show_free && self.volume_stats.total_bytes > 0)
            .then(|| format_compact_size(self.volume_stats.available_bytes));
        if !self.show_totals {
            return (
                free.map_or_else(String::new, |free| format!(" {free} free ")),
                None,
            );
        }
        let files = self.visible_entries.iter().filter(|entry| !entry.is_dir);
        let (count, bytes) = files.fold((0_usize, 0_u64), |(count, bytes), entry| {
            (count + 1, bytes.saturating_add(entry.size))
        });
        let size = if short {
            format_compact_size(bytes)
        } else {
            format_grouped(bytes)
        };
        let totals = format!(" {size} ({count}) ");
        match free {
            Some(free) => {
                let separator = str_display_width(&totals);
                (format!("{totals}═══ {free} "), Some(usize::from(separator)))
            }
            None => (totals, None),
        }
    }

    fn selection_text(&self) -> String {
        let bytes: u64 = self
            .visible_entries
            .iter()
            .filter(|e| self.selected.contains(e.name.as_str()))
            .map(|e| e.size)
            .sum();
        format!(
            "Selected: {}, {} bytes",
            count_of(self.selected.len(), "item"),
            format_grouped(bytes)
        )
    }

    fn render_totals(&self, grid: &mut CellGrid, rect: Rect, painter: ChromePainter<'_>) {
        let palette = painter.palette();
        let room = rect.width.saturating_sub(2);
        let (text, separator) = if !self.show_status && !self.selected.is_empty() {
            let text = format!(" {} ", self.selection_text());
            (shorten_end(&text, room), None)
        } else {
            self.totals_text(room)
        };
        if text.is_empty() {
            return;
        }
        let y = rect.bottom() - 1;
        let start = rect.x + 1 + room.saturating_sub(str_display_width(&text)) / 2;
        let row = Rect::new(rect.x + 1, y, room, 1);
        put_str_clipped(
            grid,
            row,
            start,
            y,
            &text,
            palette.panel_text_highlight.fg,
            palette.panel_box.bg,
            0,
        );
        if let Some(column) = separator {
            let left = start + u16::try_from(column).unwrap_or(0);
            for x in left..(left + 3).min(row.right()) {
                painter.put_chrome_glyph(
                    grid,
                    x,
                    y,
                    CustomGlyph::OuterBottom,
                    palette.panel_box,
                    0,
                    palette.chrome.procedural_box_drawing,
                );
            }
        }
    }

    fn title_bar_text(&self, width: u16) -> String {
        let (lead, path, home) = match self.view_mode {
            PanelViewMode::Info => ("", "Info", ""),
            PanelViewMode::QuickView => ("QuickView: ", self.quick_view.file_name.as_str(), ""),
            PanelViewMode::Tree => ("Tree: ", self.title.as_str(), self.home_dir.as_str()),
            _ => ("", self.title.as_str(), self.home_dir.as_str()),
        };
        let mark = if self.filter_active { " [Filter]" } else { "" };
        let room = width.saturating_sub(str_display_width(lead) + str_display_width(mark));
        format!("{lead}{}{mark}", fit_path(path, home, room))
    }

    #[allow(clippy::too_many_lines)]
    fn render_file_list(
        &mut self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: ChromePainter<'_>,
        is_active: bool,
    ) {
        let palette = painter.palette();
        let inner = rect.inset(1, 1);
        if inner.height < 4 || inner.width < 8 {
            return;
        }

        let hdr_y = inner.y;
        let titles = u16::from(self.show_column_titles);
        let list_y = hdr_y + titles;
        let list_h = self.list_rows(rect.height);
        let divider_h = list_h + titles;
        let columns = self.name_columns(inner.width);
        let vp = (usize::from(list_h) * usize::from(columns)).max(1);
        if self.cursor < self.scroll_top {
            self.scroll_top = self.cursor;
        } else if self.cursor >= self.scroll_top + vp {
            self.scroll_top = self.cursor + 1 - vp;
        }

        let col_w = inner.width / columns;
        let hdr_colors = ColorPair::new(palette.panel_text_highlight.fg, palette.panel_box.bg);
        let processes = self.is_process_list();
        let sort_tag = if processes {
            self.process_sort.tag(self.process_sort_descending)
        } else {
            self.sort_mode.tag(self.sort_descending)
        };
        if self.show_sort_mode && !self.show_column_titles {
            put_str_clipped(
                grid,
                Rect::new(inner.x, rect.y, 1, 1),
                inner.x,
                rect.y,
                &sort_tag.to_string(),
                hdr_colors.fg,
                hdr_colors.bg,
                0,
            );
        }
        let mut name_width = col_w;
        let metadata: Vec<(Column, u16)> = if processes {
            process_layout(inner.width)
                .into_iter()
                .map(|(column, width)| {
                    name_width -= width + 1;
                    (Column::Process(column), width)
                })
                .collect()
        } else {
            let mut fitting = Vec::new();
            for column in self.view_mode.metadata_columns() {
                let width = self.view_mode.metadata_width(*column, inner.width);
                if name_width < width + 9 {
                    break;
                }
                name_width -= width + 1;
                fitting.push((Column::File(*column), width));
            }
            fitting
        };
        let mut dividers = Vec::new();
        for col in 0..columns {
            let (col_x, cell_w) = name_column_span(inner, columns, col);
            let name_w = if metadata.is_empty() {
                cell_w
            } else {
                name_width
            };
            if col > 0 {
                painter.draw_divider(grid, col_x - 1, hdr_y, divider_h, palette.panel_box);
                dividers.push(col_x - 1);
            }
            if self.show_column_titles {
                let label = if col == 0 && self.show_sort_mode {
                    format!("{sort_tag} Name")
                } else {
                    "Name".to_owned()
                };
                put_str_clipped(
                    grid,
                    Rect::new(col_x, hdr_y, name_w, 1),
                    col_x + 1,
                    hdr_y,
                    &label,
                    hdr_colors.fg,
                    hdr_colors.bg,
                    0,
                );
            }

            let mut field_x = col_x + name_w;
            for &(field, width) in &metadata {
                painter.draw_divider(grid, field_x, hdr_y, divider_h, palette.panel_box);
                dividers.push(field_x);
                if self.show_column_titles {
                    put_str_clipped(
                        grid,
                        Rect::new(field_x + 1, hdr_y, width, 1),
                        field_x + 2,
                        hdr_y,
                        field.heading(),
                        hdr_colors.fg,
                        hdr_colors.bg,
                        0,
                    );
                }
                field_x += width + 1;
            }

            for row in 0..list_h {
                let idx =
                    self.scroll_top + usize::from(col) * usize::from(list_h) + usize::from(row);
                let Some(entry) = self.visible_entries.get(idx) else {
                    break;
                };
                let y = list_y + row;
                let hl = self.resolve_entry_highlight(
                    entry,
                    is_active && idx == self.cursor,
                    self.selected.contains(entry.name.as_str()),
                    palette,
                );
                let row_rect = Rect::new(col_x, y, cell_w, 1);
                fill_rect(
                    grid,
                    row_rect,
                    ' ',
                    hl.file_colors.fg,
                    hl.file_colors.bg,
                    hl.file_flags,
                );
                let shown = processes.then(|| PanelEntry {
                    name: process_name(entry).into(),
                    ..entry.clone()
                });
                draw_highlighted_entry_name(
                    grid,
                    Rect::new(col_x, y, name_w, 1),
                    col_x,
                    y,
                    shown.as_ref().unwrap_or(entry),
                    &hl,
                );
                let mut field_x = col_x + name_w;
                for &(field, width) in &metadata {
                    painter.draw_divider(grid, field_x, y, 1, palette.panel_box);
                    let measured = self.measured.contains_key(entry.name.as_str());
                    let value = field.value(entry, measured, width);
                    let offset = if field.align_right() {
                        width.saturating_sub(str_display_width(&value).saturating_add(1))
                    } else {
                        1
                    };
                    put_str_clipped(
                        grid,
                        Rect::new(field_x + 1, y, width, 1),
                        field_x + 1 + offset,
                        y,
                        &value,
                        hl.file_colors.fg,
                        hl.file_colors.bg,
                        hl.file_flags,
                    );
                    field_x += width + 1;
                }
            }
        }

        if self.show_scrollbar && self.visible_entries.len() > vp {
            painter.draw_vscrollbar(
                grid,
                rect.right() - 1,
                list_y,
                list_h,
                self.cursor,
                self.visible_entries.len(),
                palette.panel_scrollbar,
            );
        }

        if self.show_status {
            self.render_status(grid, rect, painter);
        }
        let (end_y, rule, tee) = if self.show_status {
            (
                rect.bottom() - 3,
                CustomGlyph::InnerHoriz,
                CustomGlyph::InnerTeeBottom,
            )
        } else {
            (
                rect.bottom() - 1,
                CustomGlyph::OuterBottom,
                CustomGlyph::OuterTeeBottom,
            )
        };
        for x in dividers {
            painter.join_divider(
                grid,
                x,
                rect.y,
                CustomGlyph::OuterTop,
                CustomGlyph::OuterTeeTop,
            );
            painter.join_divider(grid, x, end_y, rule, tee);
        }
        self.render_totals(grid, rect, painter);
    }

    /// Draws the quick-search box below the column that holds the cursor and returns its
    /// insertion point.
    /// Call it after everything around the panel: without a status area the box extends below.
    pub(crate) fn render_quick_search(
        &self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: ChromePainter<'_>,
    ) -> Option<(u16, u16)> {
        let query = self.quick_search.as_deref()?;
        let inner = rect.inset(1, 1);
        let columns = self.name_columns(inner.width);
        let rows = usize::from(self.list_rows(rect.height)).max(1);
        let column = u16::try_from(self.cursor.saturating_sub(self.scroll_top) / rows)
            .unwrap_or(u16::MAX)
            .min(columns - 1);
        let (left, column_width) = name_column_span(inner, columns, column);
        let width = QUICK_SEARCH_WIDTH.min(column_width);
        if width < 6 || grid.rows() < QUICK_SEARCH_HEIGHT {
            return None;
        }
        // Never cover a list row, which could hold the match.
        let rows_below_list = if self.show_status && self.view_mode != PanelViewMode::Tree {
            3
        } else {
            1
        };
        let frame = Rect::new(
            left,
            rect.bottom()
                .saturating_sub(rows_below_list)
                .min(grid.rows() - QUICK_SEARCH_HEIGHT),
            width,
            QUICK_SEARCH_HEIGHT,
        );
        let palette = painter.palette();
        let colors = palette.dialog_box;
        painter.draw_drop_shadow(grid, frame);
        fill_rect(grid, frame, ' ', colors.fg, colors.bg, 0);
        painter.draw_outer_box(
            grid,
            frame,
            colors,
            palette.dialog_title,
            Some("Quick search"),
            false,
        );
        TextInput::new(query).render(grid, frame.inset(2, 1), &painter, true)
    }

    fn render_status(&self, grid: &mut CellGrid, rect: Rect, painter: ChromePainter<'_>) {
        let palette = painter.palette();
        let inner = rect.inset(1, 1);
        painter.draw_outer_separator(grid, rect, rect.bottom() - 3, palette.panel_box);
        let y = rect.bottom() - 2;
        let text = if !self.selected.is_empty() {
            self.selection_text()
        } else if let Some((cur, process)) = self
            .focused_entry()
            .and_then(|cur| Some((cur, cur.process.as_deref()?)))
        {
            let room = inner.width.saturating_sub(str_display_width(&cur.name) + 4);
            format!("{}  {}", cur.name, fit_path(&process.path, "", room))
        } else if let Some(cur) = self.focused_entry() {
            let perm = format_mode_rwx(cur.mode);
            let details = if cur.is_dir && !self.measured.contains_key(cur.name.as_str()) {
                format!("  <DIR>  {perm}")
            } else {
                format!("  {}  {perm}", format_grouped(cur.size))
            };
            let room = inner.width.saturating_sub(str_display_width(&details) + 2);
            format!("{}{details}", shorten_middle(&cur.name, room))
        } else {
            "Empty folder".to_owned()
        };
        put_str_clipped(
            grid,
            Rect::new(inner.x, y, inner.width, 1),
            inner.x + 1,
            y,
            &text,
            palette.panel_text_highlight.fg,
            palette.panel_box.bg,
            0,
        );
    }

    fn matches_highlight_rule(
        &self,
        entry: &PanelEntry,
        attrs: u32,
        index: usize,
        rule: &HighlightRule,
    ) -> bool {
        if rule.is_default_rule()
            || !rule.enabled
            || attrs & rule.include_attributes != rule.include_attributes
            || attrs & rule.exclude_attributes != 0
        {
            return false;
        }
        if rule.use_size
            && (parse_highlight_size(&rule.size_above).is_some_and(|min| entry.size < min)
                || parse_highlight_size(&rule.size_below).is_some_and(|max| entry.size > max))
        {
            return false;
        }
        if rule.ignore_mask || rule.mask.is_empty() {
            return true;
        }
        self.highlight_mask_matcher.as_ref().map_or_else(
            || fallback_mask_match(&rule.mask, &entry.name, rule.mask_ignore_case),
            |matcher| (matcher.0)(index, &entry.name),
        )
    }

    #[allow(clippy::too_many_lines, clippy::similar_names)]
    fn resolve_entry_highlight(
        &self,
        entry: &PanelEntry,
        is_cur: bool,
        is_sel: bool,
        palette: &crate::chrome::ThemePalette,
    ) -> ResolvedEntryHighlight {
        let state = HighlightState::from_flags(is_cur, is_sel);
        let base = match state {
            HighlightState::Normal => palette.panel_text,
            HighlightState::Selected => palette.panel_text_selected,
            HighlightState::Cursor => palette.panel_cursor,
            HighlightState::SelectedCursor => palette.panel_cursor_selected,
        };

        let mut file_fg = base.fg;
        let mut file_bg = base.bg;
        let mut file_style = HighlightSlotStyle::default();
        let mut mark_fg: Option<RgbColor> = None;
        let mut mark_bg: Option<RgbColor> = None;
        let mut mark_style: Option<HighlightSlotStyle> = None;
        let mut mark = String::new();
        let mut indent: u8 = 0;
        let mut matched = false;

        if let Some(default_rule) = self.highlight_rules.iter().find(|r| r.is_default_rule()) {
            if let Some(fg) = default_rule
                .fg_hex(HighlightTarget::File, state)
                .and_then(RgbColor::from_hex)
            {
                file_fg = fg;
            }
            if let Some(bg) = default_rule
                .bg_hex(HighlightTarget::File, state)
                .and_then(RgbColor::from_hex)
            {
                file_bg = bg;
            }
            if let Some(st) = default_rule.slot_style(HighlightTarget::File, state) {
                file_style = st;
            }
            if let Some(fg) = default_rule
                .fg_hex(HighlightTarget::Mark, state)
                .and_then(RgbColor::from_hex)
            {
                mark_fg = Some(fg);
            }
            if let Some(bg) = default_rule
                .bg_hex(HighlightTarget::Mark, state)
                .and_then(RgbColor::from_hex)
            {
                mark_bg = Some(bg);
            }
            if let Some(st) = default_rule.slot_style(HighlightTarget::Mark, state) {
                mark_style = Some(st);
            }
            if !default_rule.mark.is_empty() {
                mark.clone_from(&default_rule.mark);
            }
            if default_rule.indent > 0 {
                indent = default_rule.indent.min(8);
            }
        }

        if self.highlight_files {
            let entry_attrs = entry_highlight_attributes(entry);
            for (rule_idx, rule) in self.highlight_rules.iter().enumerate() {
                if !self.matches_highlight_rule(entry, entry_attrs, rule_idx, rule) {
                    continue;
                }

                if let Some(fg) = rule
                    .fg_hex(HighlightTarget::File, state)
                    .and_then(RgbColor::from_hex)
                {
                    file_fg = fg;
                }
                if let Some(bg) = rule
                    .bg_hex(HighlightTarget::File, state)
                    .and_then(RgbColor::from_hex)
                {
                    file_bg = bg;
                }
                if let Some(st) = rule.slot_style(HighlightTarget::File, state) {
                    file_style = st;
                }

                if let Some(fg) = rule
                    .fg_hex(HighlightTarget::Mark, state)
                    .and_then(RgbColor::from_hex)
                {
                    mark_fg = Some(fg);
                }
                if let Some(bg) = rule
                    .bg_hex(HighlightTarget::Mark, state)
                    .and_then(RgbColor::from_hex)
                {
                    mark_bg = Some(bg);
                }
                if let Some(st) = rule.slot_style(HighlightTarget::Mark, state) {
                    mark_style = Some(st);
                }

                if !rule.mark.is_empty() {
                    if rule.mark_inherit && rule.mark_add && !mark.is_empty() {
                        mark.push_str(&rule.mark);
                        if mark.chars().count() > 8 {
                            mark = mark.chars().take(8).collect();
                        }
                    } else {
                        mark.clone_from(&rule.mark);
                    }
                } else if !rule.mark_inherit {
                    mark.clear();
                }
                if rule.indent > 0 {
                    indent = rule.indent.min(8);
                }

                matched = true;
                if !rule.continue_processing {
                    break;
                }
            }
        }

        let resolved_file_colors = if file_style.inverse {
            ColorPair::new(file_bg, file_fg)
        } else {
            ColorPair::new(file_fg, file_bg)
        };
        let eff_mark_style = mark_style.unwrap_or(file_style);
        let raw_mark_fg = mark_fg.unwrap_or(file_fg);
        let raw_mark_bg = mark_bg.unwrap_or(file_bg);
        let resolved_mark_colors = if eff_mark_style.inverse {
            ColorPair::new(raw_mark_bg, raw_mark_fg)
        } else {
            ColorPair::new(raw_mark_fg, raw_mark_bg)
        };

        ResolvedEntryHighlight {
            file_colors: resolved_file_colors,
            file_flags: style_to_cell_flags(file_style),
            mark_colors: resolved_mark_colors,
            mark_flags: style_to_cell_flags(eff_mark_style),
            mark,
            indent,
            matched,
        }
    }

    fn render_tree(
        &mut self,
        grid: &mut CellGrid,
        rect: Rect,
        painter: ChromePainter<'_>,
        is_active: bool,
    ) {
        let palette = painter.palette();
        let inner = rect.inset(1, 1);
        self.tree_cursor = self.tree_cursor.min(self.tree_rows.len().saturating_sub(1));
        self.tree_scroll_top = self.tree_scroll_top.min(self.tree_cursor).max(
            self.tree_cursor
                .saturating_add(1)
                .saturating_sub(usize::from(inner.height.max(1))),
        );
        for row_off in 0..inner.height {
            let idx = self.tree_scroll_top + usize::from(row_off);
            let Some(node) = self.tree_rows.get(idx) else {
                break;
            };
            let y = inner.y + row_off;
            let colors = if is_active && idx == self.tree_cursor {
                palette.panel_cursor
            } else {
                palette.panel_text
            };
            let row_rect = Rect::new(inner.x, y, inner.width, 1);
            fill_rect(grid, row_rect, ' ', colors.fg, colors.bg, 0);

            let mut line = String::new();
            for &has_more in &node.ancestor_has_more {
                line.push_str(if has_more { "│  " } else { "   " });
            }
            if node.depth > 0 {
                line.push_str(if node.is_last { "└─ " } else { "├─ " });
            }
            let connector_w = str_display_width(&line).min(inner.width.saturating_sub(1));
            line.push_str(&node.name);
            put_str_clipped(
                grid,
                row_rect,
                inner.x + 1,
                y,
                &line,
                colors.fg,
                colors.bg,
                0,
            );
            painter.connect_text_lines(grid, Rect::new(inner.x + 1, y, connector_w, 1));
        }
        if self.show_scrollbar && self.tree_rows.len() > usize::from(inner.height) {
            painter.draw_vscrollbar(
                grid,
                rect.right() - 1,
                inner.y,
                inner.height,
                self.tree_cursor,
                self.tree_rows.len(),
                palette.panel_scrollbar,
            );
        }
    }

    fn info_lines(&self) -> impl Iterator<Item = InfoLine<'_>> {
        self.info.iter().flat_map(|section| {
            std::iter::once(InfoLine::Heading(&section.title))
                .chain(section.rows.iter().map(InfoLine::Row))
        })
    }

    /// Scrolls the Info panel by `delta` lines in a body `page` lines high.
    pub fn scroll_info(&mut self, delta: isize, page: usize) {
        let last = self.info_lines().count().saturating_sub(page);
        self.info_scroll = self.info_scroll.saturating_add_signed(delta).min(last);
    }

    fn render_info(&self, grid: &mut CellGrid, rect: Rect, painter: ChromePainter<'_>) {
        let palette = painter.palette();
        let inner = rect.inset(1, 1);
        let lines: Vec<InfoLine<'_>> = self.info_lines().collect();
        let page = usize::from(inner.height);
        let top = self.info_scroll.min(lines.len().saturating_sub(page));
        let (name, value_colors) = (palette.panel_text, palette.panel_text_highlight);
        for (y, line) in (inner.y..inner.bottom()).zip(lines.iter().skip(top)) {
            let row = Rect::new(inner.x, y, inner.width, 1);
            let mut put = |x: u16, text: &str, colors: ColorPair| {
                put_str_clipped(grid, row, x, y, text, colors.fg, name.bg, 0);
            };
            match line {
                InfoLine::Heading(title) => {
                    painter.draw_outer_separator(grid, rect, y, palette.panel_box);
                    let title = format!(" {title} ");
                    let width = str_display_width(&title).min(inner.width);
                    let x = inner.x + (inner.width - width) / 2;
                    let colors = value_colors;
                    put_str_clipped(grid, row, x, y, &title, colors.fg, name.bg, 0);
                }
                InfoLine::Row(InfoRow::Text(text)) => put(inner.x + 1, text, name),
                InfoLine::Row(InfoRow::Field(label, value) | InfoRow::Path(label, value)) => {
                    let used = str_display_width(label) + 3;
                    let room = inner.width.saturating_sub(used);
                    let value = if matches!(line, InfoLine::Row(InfoRow::Path(..))) {
                        fit_path(value, &self.home_dir, room)
                    } else {
                        value.clone()
                    };
                    let width = str_display_width(&value).min(room);
                    put(inner.x + 1, label, name);
                    put(
                        inner.right().saturating_sub(width + 1),
                        &value,
                        value_colors,
                    );
                }
            }
        }
        if self.show_scrollbar && lines.len() > page {
            painter.draw_vscrollbar(
                grid,
                rect.right() - 1,
                inner.y,
                inner.height,
                top,
                lines.len() - page + 1,
                palette.panel_scrollbar,
            );
        }
    }

    fn render_quick_view(&self, grid: &mut CellGrid, rect: Rect, painter: ChromePainter<'_>) {
        let palette = painter.palette();
        let inner = rect.inset(1, 1);
        if inner.height < 2 {
            return;
        }
        let header = format!(
            "{} ({}, {})",
            self.quick_view.file_name,
            format_compact_size(self.quick_view.total_bytes),
            if self.quick_view.is_folder {
                "Folder"
            } else if self.quick_view.is_binary {
                "Hex"
            } else {
                "Text"
            }
        );
        put_str_clipped(
            grid,
            Rect::new(inner.x, inner.y, inner.width, 1),
            inner.x + 1,
            inner.y,
            &header,
            palette.panel_text_highlight.fg,
            palette.panel_box.bg,
            0,
        );
        painter.draw_outer_separator(grid, rect, inner.y + 1, palette.panel_box);

        if let Some(doc) = &self.quick_view_doc {
            let body_h = inner.height.saturating_sub(2);
            if body_h > 0 {
                let body_rect = Rect::new(inner.x, inner.y + 2, inner.width, body_h);
                doc.render_embedded(grid, body_rect, &painter);
            }
            return;
        }

        for (i, line) in self.quick_view.lines.iter().enumerate() {
            let y = inner.y + 2 + u16::try_from(i).unwrap_or(0);
            if y >= inner.bottom() {
                break;
            }
            put_str_clipped(
                grid,
                Rect::new(inner.x, y, inner.width, 1),
                inner.x + 1,
                y,
                line,
                palette.panel_text.fg,
                palette.panel_text.bg,
                0,
            );
        }
    }
}

enum InfoLine<'a> {
    Heading(&'a str),
    Row(&'a InfoRow),
}

/// Cuts a folder title from the start so the current folder stays, keeping an archive or site
/// name in front when both fit.
pub(crate) fn fit_path(path: &str, home: &str, width: u16) -> String {
    let path = match path.strip_prefix(home.trim_end_matches('/')) {
        Some(rest) if home.len() > 1 && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    };
    if str_display_width(&path) <= width {
        return path;
    }
    let head_end = if path.starts_with(['/', '~']) {
        0
    } else {
        path.find(':').map_or(0, |colon| {
            let name = colon
                + if path[colon..].starts_with("://") {
                    3
                } else {
                    1
                };
            path[name..].find('/').map_or(0, |slash| name + slash)
        })
    };
    let (head, tail) = path.split_at(head_end);
    let folder = tail.rfind('/').map_or(tail, |slash| &tail[slash..]);
    let head_width = str_display_width(head);
    let (head, tail, room) = if head_width + 1 + str_display_width(folder) <= width {
        (head, tail, width - head_width - 1)
    } else {
        ("", path.as_str(), width.saturating_sub(1))
    };
    let mut used = 0;
    let start = tail
        .char_indices()
        .rev()
        .take_while(|&(_, ch)| {
            used += char_display_width(ch);
            used <= room
        })
        .last()
        .map_or(tail.len(), |(index, _)| index);
    format!("{head}…{}", &tail[start..])
}

/// Left edge and width of a name column, without the divider before it.
fn name_column_span(inner: Rect, columns: u16, column: u16) -> (u16, u16) {
    let column_width = inner.width / columns;
    let divider = u16::from(column > 0);
    let left = inner.x + column * column_width + divider;
    let width = if column + 1 == columns {
        inner.right().saturating_sub(left)
    } else {
        column_width.saturating_sub(divider)
    };
    (left, width)
}

fn brief_column_count(inner_width: u16) -> u16 {
    if inner_width >= 60 {
        3
    } else if inner_width >= 36 {
        2
    } else {
        1
    }
}

fn style_to_cell_flags(style: HighlightSlotStyle) -> u16 {
    let mut flags = 0_u16;
    if style.bold {
        flags |= cell_flags::BOLD;
    }
    if style.underline {
        flags |= cell_flags::UNDERLINE;
    }
    if style.strikeout {
        flags |= cell_flags::STRIKETHROUGH;
    }
    flags
}

fn entry_highlight_attributes(entry: &PanelEntry) -> u32 {
    let mut attrs = 0_u32;
    if entry.is_dir {
        attrs |= highlight_attr::DIRECTORY;
    }
    if entry.is_hidden || (entry.name.starts_with('.') && entry.name != "..") {
        attrs |= highlight_attr::HIDDEN;
    }
    if entry.is_symlink {
        attrs |= highlight_attr::SYMLINK;
    }
    if !entry.is_dir && (entry.mode & 0o111) != 0 {
        attrs |= highlight_attr::EXECUTABLE;
    }
    if entry.mode != 0 && (entry.mode & 0o222) == 0 {
        attrs |= highlight_attr::READ_ONLY;
    }
    if (entry.bsd_flags & 0x0002_0002) != 0 {
        attrs |= highlight_attr::SYSTEM;
    }
    match entry.mode & 0o170_000 {
        0o020_000 => attrs |= highlight_attr::CHAR_DEVICE,
        0o060_000 => attrs |= highlight_attr::BLOCK_DEVICE,
        0o010_000 => attrs |= highlight_attr::FIFO,
        0o140_000 => attrs |= highlight_attr::SOCKET,
        _ => {}
    }
    attrs
}

fn draw_highlighted_entry_name(
    grid: &mut CellGrid,
    clip: Rect,
    x: u16,
    y: u16,
    entry: &PanelEntry,
    hl: &ResolvedEntryHighlight,
) {
    if entry.name == ".." {
        put_str_clipped(
            grid,
            clip,
            x,
            y,
            "..",
            hl.file_colors.fg,
            hl.file_colors.bg,
            hl.file_flags,
        );
        return;
    }
    if !hl.matched {
        let room = clip.right().saturating_sub(x + 1);
        let display_name = format!("{}{}", entry_mark(entry), shorten_middle(&entry.name, room));
        put_str_clipped(
            grid,
            clip,
            x,
            y,
            &display_name,
            hl.file_colors.fg,
            hl.file_colors.bg,
            hl.file_flags,
        );
        return;
    }

    let mut cur_x = x.saturating_add(u16::from(hl.indent));
    if hl.mark.is_empty() {
        cur_x = put_str_clipped(
            grid,
            clip,
            cur_x,
            y,
            " ",
            hl.file_colors.fg,
            hl.file_colors.bg,
            hl.file_flags,
        );
    } else {
        cur_x = put_str_clipped(
            grid,
            clip,
            cur_x,
            y,
            &hl.mark,
            hl.mark_colors.fg,
            hl.mark_colors.bg,
            hl.mark_flags,
        );
    }
    let _ = put_str_clipped(
        grid,
        clip,
        cur_x,
        y,
        &shorten_middle(&entry.name, clip.right().saturating_sub(cur_x)),
        hl.file_colors.fg,
        hl.file_colors.bg,
        hl.file_flags,
    );
}

const fn entry_mark(entry: &PanelEntry) -> &'static str {
    if entry.is_symlink {
        "@"
    } else if entry.is_dir {
        "/"
    } else if (entry.mode & 0o111) != 0 {
        "*"
    } else {
        " "
    }
}

fn compare_panel_text(a: &str, b: &str, case_sensitive: bool, numeric: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let char_order = |a: u8, b: u8| {
        if case_sensitive {
            a.cmp(&b)
        } else {
            a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())
        }
    };
    let mut a = a.as_bytes();
    let mut b = b.as_bytes();
    while let (Some(&first_a), Some(&first_b)) = (a.first(), b.first()) {
        if numeric && first_a.is_ascii_digit() && first_b.is_ascii_digit() {
            let end_a = a
                .iter()
                .position(|byte| !byte.is_ascii_digit())
                .unwrap_or(a.len());
            let end_b = b
                .iter()
                .position(|byte| !byte.is_ascii_digit())
                .unwrap_or(b.len());
            let trim_a = a[..end_a]
                .iter()
                .position(|byte| *byte != b'0')
                .unwrap_or(end_a);
            let trim_b = b[..end_b]
                .iter()
                .position(|byte| *byte != b'0')
                .unwrap_or(end_b);
            let digits_a = &a[trim_a..end_a];
            let digits_b = &b[trim_b..end_b];
            let order = digits_a
                .len()
                .cmp(&digits_b.len())
                .then_with(|| digits_a.cmp(digits_b));
            if order != Ordering::Equal {
                return order;
            }
            a = &a[end_a..];
            b = &b[end_b..];
        } else {
            let order = char_order(first_a, first_b);
            if order != Ordering::Equal {
                return order;
            }
            a = &a[1..];
            b = &b[1..];
        }
    }
    a.len().cmp(&b.len())
}

fn file_extension_slice(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, ext)| ext)
}

fn file_extension(name: &str) -> String {
    name.rsplit_once('.')
        .map_or_else(String::new, |(_, ext)| ext.to_ascii_lowercase())
}

fn fallback_group_expansion(token: &str) -> Option<&'static str> {
    match token {
        "<src>" => Some(
            "*.rs,*.c,*.h,*.cc,*.cpp,*.hpp,*.mm,*.m,*.swift,*.py,*.js,*.ts,*.tsx,*.jsx,*.go,*.java,*.kt,*.toml,*.json,*.yaml,*.yml,*.xml,*.html,*.css,*.sql,*.sh,*.zsh,Makefile,CMakeLists.txt,Cargo.toml",
        ),
        "<exec>" => Some("*.sh,*.zsh,*.bash,*.py,*.rb,*.pl,*.command,*.app"),
        "<arc>" => Some(
            "*.zip,*.tar,*.tgz,*.tar.gz,*.tar.zst,*.tzst,*.7z,*.rar,*.bz2,*.xz,*.gz,*.zst,*.jar,*.dmg,*.pkg",
        ),
        "<doc>" => Some(
            "*.txt,*.md,*.markdown,*.rst,*.pdf,*.doc,*.docx,*.rtf,*.csv,*.log,README*,LICENSE*",
        ),
        "<pic>" => Some("*.png,*.jpg,*.jpeg,*.gif,*.webp,*.svg,*.bmp,*.ico,*.icns,*.tiff,*.heic"),
        "<3d>" => Some("*.obj,*.stl,*.fbx,*.gltf,*.glb,*.blend,*.usdz,*.3mf,*.step,*.stp"),
        "<temp>" => Some("*.tmp,*.temp,*.bak,*.swp,*.swo,*~,*.orig,*.DS_Store"),
        "<sound>" => Some("*.mp3,*.wav,*.flac,*.aac,*.m4a,*.ogg,*.opus,*.aiff"),
        "<video>" => Some("*.mp4,*.mov,*.mkv,*.avi,*.webm,*.m4v,*.mpeg,*.mpg"),
        "<shared>" => Some("*.dylib,*.so,*.a,*.framework"),
        _ => None,
    }
}

fn fallback_glob_match(pattern: &str, text: &str, ignore_case: bool) -> bool {
    let p: Vec<char> = if ignore_case {
        pattern.to_lowercase().chars().collect()
    } else {
        pattern.chars().collect()
    };
    let s: Vec<char> = if ignore_case {
        text.to_lowercase().chars().collect()
    } else {
        text.chars().collect()
    };
    let (mut p_idx, mut s_idx) = (0_usize, 0_usize);
    let mut star_pattern: Option<usize> = None;
    let mut star_text = 0_usize;
    while s_idx < s.len() {
        if p_idx < p.len() && (p[p_idx] == '?' || p[p_idx] == s[s_idx]) {
            p_idx += 1;
            s_idx += 1;
        } else if p_idx < p.len() && p[p_idx] == '*' {
            star_pattern = Some(p_idx);
            star_text = s_idx;
            p_idx += 1;
        } else if let Some(sp) = star_pattern {
            p_idx = sp + 1;
            star_text += 1;
            s_idx = star_text;
        } else {
            return false;
        }
    }
    while p_idx < p.len() && p[p_idx] == '*' {
        p_idx += 1;
    }
    p_idx == p.len()
}

fn fallback_clause_match(clause: &str, name: &str, ignore_case: bool) -> bool {
    for raw in clause.split([',', ';']) {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(expanded) = fallback_group_expansion(token) {
            if fallback_clause_match(expanded, name, ignore_case) {
                return true;
            }
        } else if fallback_glob_match(token, name, ignore_case) {
            return true;
        }
    }
    false
}

fn fallback_mask_match(mask: &str, name: &str, ignore_case: bool) -> bool {
    let trimmed = mask.trim();
    if trimmed.is_empty() {
        return true;
    }
    let (include, exclude) = match trimmed.split_once('|') {
        Some((inc, exc)) => (inc.trim(), Some(exc.trim())),
        None => (trimmed, None),
    };
    let included = include.is_empty() || fallback_clause_match(include, name, ignore_case);
    if !included {
        return false;
    }
    if let Some(exc) = exclude.filter(|e| !e.is_empty()) {
        if fallback_clause_match(exc, name, ignore_case) {
            return false;
        }
    }
    true
}

/// Formats byte size into compact human-readable form (`B`, `KiB`, `MiB`, `GiB`).
#[must_use]
pub fn format_compact_size(bytes: u64) -> String {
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

/// `bytes` with thousands separators, as `4,804`.
#[must_use]
pub fn format_grouped(bytes: u64) -> String {
    let digits = bytes.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// The exact size when it fits `width` cells, else the smallest binary unit that does.
#[must_use]
pub fn format_column_size(bytes: u64, width: usize) -> String {
    let exact = format_grouped(bytes);
    if exact.len() <= width {
        return exact;
    }
    let mut tenths = u128::from(bytes) * 10;
    let mut rounded = String::new();
    for unit in ['K', 'M', 'G', 'T'] {
        tenths = (tenths + 512) / 1024;
        let whole = u64::try_from(tenths / 10).unwrap_or(u64::MAX);
        let fraction = tenths % 10;
        rounded = format!(
            "{}{unit}",
            format_grouped(whole.saturating_add(u64::from(fraction >= 5)))
        );
        for text in [
            format!("{}.{fraction} {unit}", format_grouped(whole)),
            format!("{}.{fraction}{unit}", format_grouped(whole)),
            rounded.clone(),
        ] {
            if text.len() <= width {
                return text;
            }
        }
    }
    rounded
}

/// `bytes` with one decimal in the largest unit that keeps a digit before it, as `115.7M`.
/// Use it where the rows of a column must look alike.
#[must_use]
pub fn format_rounded_size(bytes: u64) -> String {
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    if bytes >= GIB {
        format!("{:.1}G", bytes as f64 / GIB as f64)
    } else {
        format!("{:.1}M", bytes as f64 / MIB as f64)
    }
}

/// The nine permission characters of `mode`, as `rwxr-xr-x`.
#[must_use]
pub fn format_mode_rwx(mode: u32) -> String {
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    bits.iter()
        .map(|&(bit, ch)| if (mode & bit) != 0 { ch } else { '-' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::extract_plain_text;
    use crate::chrome::ThemePalette;
    use crate::keybar::KeybarLayer;

    #[test]
    fn file_list_sort_selection_quick_search_and_panel_modes() {
        let mut panel = FileListState::new("/Users/alice/Projects");
        panel.set_entries(
            "/Users/alice/Projects",
            vec![
                PanelEntry {
                    name: "..".into(),
                    is_dir: true,
                    ..PanelEntry::default()
                },
                PanelEntry {
                    name: "zeta.rs".into(),
                    size: 200,
                    ..PanelEntry::default()
                },
                PanelEntry {
                    name: "alpha.toml".into(),
                    size: 50,
                    ..PanelEntry::default()
                },
                PanelEntry {
                    name: "src".into(),
                    is_dir: true,
                    ..PanelEntry::default()
                },
                PanelEntry {
                    name: ".env".into(),
                    is_hidden: true,
                    size: 10,
                    ..PanelEntry::default()
                },
            ],
        );

        // Dirs first, then alphabetical.
        assert_eq!(panel.visible_entries[0].name, "..");
        assert_eq!(panel.visible_entries[1].name, "src");
        assert_eq!(panel.visible_entries[2].name, ".env");

        // Toggle hidden hides `.env`.
        panel.toggle_hidden();
        assert!(!panel.visible_entries.iter().any(|e| e.name == ".env"));

        // Quick-search "ze" jumps to `zeta.rs`.
        assert!(panel.push_quick_search_char('z', 10));
        assert_eq!(
            panel.focused_entry().map(|e| e.name.as_str()),
            Some("zeta.rs")
        );

        // Toggle selection selects `zeta.rs`.
        panel.toggle_select_focused(10);
        assert_eq!(panel.target_names(), vec!["zeta.rs".to_owned()]);

        // Render FileList, Tree, Info, and QuickView cleanly.
        let palette = ThemePalette::nu8_default();
        let painter = ChromePainter::new(&palette);
        let mut grid = CellGrid::new(50, 16);
        let rect = Rect::new(0, 0, 50, 16);

        panel.volume_stats = PanelVolumeStats {
            total_bytes: 1 << 40,
            available_bytes: 49_284_000_000,
            ..PanelVolumeStats::default()
        };
        panel.render(&mut grid, rect, &painter, true);
        assert!(extract_plain_text(&grid, rect).contains("Selected: 1 item, 200 bytes"));
        let default_mode = panel.view_mode;
        for (view_mode, show_status, area, frame) in [
            (
                default_mode,
                true,
                Rect::new(0, 0, 50, 12),
                Rect::new(1, 9, 22, 3),
            ),
            (
                default_mode,
                false,
                Rect::new(0, 0, 50, 12),
                Rect::new(1, 11, 22, 3),
            ),
            (
                PanelViewMode::Brief,
                true,
                Rect::new(0, 0, 50, 7),
                Rect::new(26, 4, 22, 3),
            ),
            (
                PanelViewMode::Brief,
                true,
                Rect::new(0, 0, 40, 7),
                Rect::new(21, 4, 18, 3),
            ),
        ] {
            panel.view_mode = view_mode;
            panel.show_status = show_status;
            let mut searched = CellGrid::new(50, 16);
            panel.render(&mut searched, area, &painter, true);
            let caret = panel.render_quick_search(&mut searched, area, painter);
            assert_eq!(caret, Some((frame.x + 3, frame.y + 1)));
            let title = extract_plain_text(&searched, Rect::new(frame.x, frame.y, frame.width, 1));
            assert!(title.contains(" Quick search "));
            let (right, bottom) = (frame.right() - 1, frame.bottom() - 1);
            for (col, row, glyph) in [
                (frame.x, frame.y, CustomGlyph::OuterTopLeft),
                (right, frame.y, CustomGlyph::OuterTopRight),
                (frame.x, frame.y + 1, CustomGlyph::OuterLeft),
                (frame.x, bottom, CustomGlyph::OuterBottomLeft),
                (right, bottom, CustomGlyph::OuterBottomRight),
            ] {
                let cell = searched.cells()[usize::from(row) * 50 + usize::from(col)];
                assert_eq!(cell.codepoint, glyph as u32);
                assert_eq!(cell.bg, palette.dialog_box.bg);
            }
        }
        let selected = std::mem::take(&mut panel.selected);
        let (totals, free) = (panel.show_totals, panel.show_free);
        (panel.show_title_bar, panel.show_totals, panel.show_free) = (false, false, false);
        for procedural in [true, false] {
            let mut palette = ThemePalette::nu8_default();
            palette.chrome.procedural_box_drawing = procedural;
            let codepoint = |glyph: CustomGlyph| {
                if procedural || matches!(glyph, CustomGlyph::InnerTeeBottom) {
                    glyph as u32
                } else {
                    CustomGlyph::fallback_char(glyph as u32) as u32
                }
            };
            for (view_mode, show_status, end_y, tee) in [
                (default_mode, true, 9, CustomGlyph::InnerTeeBottom),
                (default_mode, false, 11, CustomGlyph::OuterTeeBottom),
                (PanelViewMode::Brief, true, 9, CustomGlyph::InnerTeeBottom),
                (PanelViewMode::Brief, false, 11, CustomGlyph::OuterTeeBottom),
            ] {
                panel.view_mode = view_mode;
                panel.show_status = show_status;
                let mut joined = CellGrid::new(50, 12);
                let area = Rect::new(0, 0, 50, 12);
                panel.render(&mut joined, area, &ChromePainter::new(&palette), true);
                let columns_with = |row: usize, glyph: CustomGlyph| -> Vec<usize> {
                    (1..49)
                        .filter(|col| joined.cells()[row * 50 + col].codepoint == codepoint(glyph))
                        .collect()
                };
                let dividers: Vec<usize> = (1..49)
                    .filter(|col| {
                        joined.cells()[(end_y - 1) * 50 + col].codepoint
                            == CustomGlyph::InnerVert as u32
                    })
                    .collect();
                assert!(!dividers.is_empty());
                assert_eq!(columns_with(0, CustomGlyph::OuterTeeTop), dividers);
                assert_eq!(columns_with(end_y, tee), dividers);
            }
        }
        panel.selected = selected;
        (panel.show_title_bar, panel.show_totals, panel.show_free) = (true, totals, free);
        panel.view_mode = default_mode;
        panel.show_status = true;
        assert!(extract_plain_text(&grid, rect).contains(" 250 (2) ═══ 45.9 GiB "));
        assert!(
            grid.cells()
                .iter()
                .all(|cell| cell.codepoint != u32::from('═'))
        );
        assert_eq!(format_column_size(4_804, 6), "4,804");
        assert_eq!(format_column_size(10_240, 6), "10,240");
        assert_eq!(format_column_size(12_586_213, 10), "12,586,213");
        assert_eq!(format_column_size(12_586_213, 6), "12.0 M");
        assert_eq!(format_column_size(10_380_902, 6), "9.9 M");
        assert_eq!(format_column_size(51_754_000_000, 6), "48.2 G");
        assert_eq!(format_column_size(1_047_552, 6), "1,023K");
        assert_eq!(format_column_size(u64::MAX, 6), "16,777,216T");

        panel.view_mode = PanelViewMode::Tree;
        panel.tree_rows = vec![
            TreeRow {
                name: "Projects".to_owned(),
                full_path: "/Projects".to_owned(),
                depth: 0,
                is_last: true,
                ancestor_has_more: vec![],
            },
            TreeRow {
                name: "F9".to_owned(),
                full_path: "/Projects/F9".to_owned(),
                depth: 1,
                is_last: true,
                ancestor_has_more: vec![false],
            },
        ];
        panel.render(&mut grid, rect, &painter, true);
        assert!(extract_plain_text(&grid, rect).contains("└─ F9"));
        for (col, glyph) in [
            (5, CustomGlyph::InnerBottomLeft),
            (6, CustomGlyph::InnerHoriz),
        ] {
            assert_eq!(grid.cells()[2 * 50 + col].codepoint, glyph as u32);
        }

        panel.view_mode = PanelViewMode::Info;
        panel.info = vec![f9_contracts::InfoSection {
            title: "Filesystem (apfs)".to_owned(),
            rows: std::iter::once(f9_contracts::InfoRow::Path(
                "Folder".to_owned(),
                "/Projects/a/very/long/folder/name/that/never/fits/the/panel/F9".to_owned(),
            ))
            .chain((0..40).map(|row| f9_contracts::InfoRow::Text(format!("line {row}"))))
            .collect(),
        }];
        panel.render(&mut grid, rect, &painter, true);
        let shown = extract_plain_text(&grid, rect);
        assert!(shown.contains(" Filesystem (apfs) ") && shown.contains("panel/F9"));
        panel.scroll_info(isize::MAX, usize::from(rect.height - 2));
        panel.render(&mut grid, rect, &painter, true);
        let shown = extract_plain_text(&grid, rect);
        assert!(shown.contains("line 39") && !shown.contains("Filesystem"));

        panel.view_mode = PanelViewMode::QuickView;
        panel.quick_view = QuickViewContent {
            is_folder: false,
            file_name: "Cargo.toml".to_owned(),
            total_bytes: 128,
            is_binary: false,
            lines: vec!["[workspace]".to_owned(), "resolver = \"2\"".to_owned()],
        };
        panel.render(&mut grid, rect, &painter, true);
        assert!(extract_plain_text(&grid, rect).contains("[workspace]"));

        let home = "/Users/me";
        for (path, width, shown) in [
            ("/Users/me/Projects", 20, "~/Projects"),
            ("/Users/meta/x", 20, "/Users/meta/x"),
            ("/private/tmp/work/left", 10, "…work/left"),
            ("sftp://host/srv/data/logs", 18, "sftp://host…a/logs"),
            ("Zip:a.zip/docs/guide", 8, "…s/guide"),
            ("/tmp/日本語フォルダ", 8, "…ォルダ"),
        ] {
            assert_eq!(fit_path(path, home, width), shown, "{path}");
        }

        let process = |name: &str, pid: i32, cpu_tenths: u32, memory: u64| PanelEntry {
            name: format!("{name} [{pid}]").into(),
            size: memory,
            owner: "root".into(),
            process: Some(Box::new(f9_contracts::ProcessColumns {
                pid,
                parent_pid: 1,
                cpu_tenths: Some(cpu_tenths),
                memory_bytes: Some(memory),
                threads: Some(3),
                path: format!("/usr/libexec/{name}").into(),
            })),
            ..PanelEntry::default()
        };
        let mut tasks = FileListState::new("Processes");
        tasks.view_mode = PanelViewMode::Brief;
        tasks.set_entries(
            "Processes",
            vec![
                process("zsh", 7, 5, 4096),
                process("cron", 900, 125, 2048),
                process("syslogd", 80, 0, 8192),
            ],
        );
        let order = |panel: &FileListState| {
            panel
                .visible_entries
                .iter()
                .map(|e| e.process.as_ref().map_or(0, |p| p.pid))
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&tasks), [900, 80, 7]);
        tasks.show_free = true;
        tasks.volume_stats.total_bytes = 1 << 40;
        tasks.volume_stats.available_bytes = 72_477_573_120;
        for (room, text) in [
            (40, " 14,336 (3) ═══ 67.5 GiB "),
            (24, " 14.0 KiB (3) "),
            (6, ""),
        ] {
            assert_eq!(tasks.totals_text(room).0, text);
        }
        let label = |layer, key| {
            crate::keybar::PanelFunction::process_binding(layer, key).map(|(label, _)| label)
        };
        assert_eq!(label(KeybarLayer::Normal, 8), Some("Kill"));
        assert_eq!(label(KeybarLayer::Normal, 5), None);
        assert_eq!(label(KeybarLayer::Control, 12), Some("Sort"));
        for (command, expected) in [
            ("panel.sort_pid", [7, 80, 900]),
            ("panel.sort_cpu", [900, 7, 80]),
            ("panel.sort_size", [80, 7, 900]),
            ("panel.sort_size", [900, 7, 80]),
            ("panel.sort_modified", [900, 7, 80]),
        ] {
            tasks.sort_processes(command, None);
            assert_eq!(order(&tasks), expected, "{command}");
        }
        assert_eq!(tasks.sort_mode, SortMode::Name);

        // A new name, as after `exec`, keeps the cursor and selection on the process.
        tasks.sort_processes("panel.sort_name", None);
        tasks.cursor = 2;
        tasks.toggle_select_focused(10);
        tasks.cursor = 2;
        tasks.set_entries(
            "Processes",
            vec![
                process("zsh", 7, 5, 4096),
                process("cron", 900, 125, 2048),
                process("vim", 80, 0, 8192),
            ],
        );
        let focused = tasks.focused_entry().and_then(|e| e.process.as_ref());
        assert_eq!(focused.map(|p| p.pid), Some(7));
        assert_eq!(tasks.target_names(), ["zsh [7]".to_owned()]);

        let narrow = Rect::new(0, 0, 40, 10);
        let mut grid = CellGrid::new(120, 10);
        tasks.render(&mut grid, narrow, &painter, true);
        let shown = extract_plain_text(&grid, narrow);
        for expected in ["n Name", "PID", "CPU%", "Memory", "12.5"] {
            assert!(shown.contains(expected), "{expected} missing in\n{shown}");
        }
        assert!(
            !shown.contains("Owner") && !shown.contains("cron [900]"),
            "{shown}"
        );
        let wide = Rect::new(0, 0, 120, 10);
        tasks.render(&mut grid, wide, &painter, true);
        let shown = extract_plain_text(&grid, wide);
        for expected in [
            "PPID",
            "Thr",
            "Owner",
            "Path",
            "/usr/libexec/cron",
            "4,096 bytes",
        ] {
            assert!(shown.contains(expected), "{expected} missing in\n{shown}");
        }
    }

    #[test]
    fn highlight_rules_support_bg_inheritance_cursor_states_marks_and_stacking() {
        let mut panel = FileListState::new("/work");
        panel.set_entries(
            "/work",
            vec![
                PanelEntry {
                    name: "run.sh".into(),
                    size: 2048,
                    mode: 0o755,
                    ..PanelEntry::default()
                },
                PanelEntry {
                    name: "lib.rs".into(),
                    size: 512,
                    mode: 0o644,
                    ..PanelEntry::default()
                },
            ],
        );
        panel.highlight_rules = vec![
            HighlightRule {
                name: f9_contracts::DEFAULT_HIGHLIGHT_RULE_NAME.to_owned(),
                mask: "*".to_owned(),
                ignore_mask: true,
                continue_processing: true,
                normal_fg: Some("#CCCCCC".to_owned()),
                normal_bg: Some("#0A1428".to_owned()),
                cursor_fg: Some("#FFFF00".to_owned()),
                cursor_bg: Some("#000000".to_owned()),
                ..HighlightRule::default()
            },
            HighlightRule {
                name: "Executable".to_owned(),
                ignore_mask: true,
                continue_processing: true,
                include_attributes: highlight_attr::EXECUTABLE,
                mark: "*".to_owned(),
                normal_fg: Some("#00FF00".to_owned()),
                normal_bg: Some("#112233".to_owned()),
                mark_normal_fg: Some("#FFFF00".to_owned()),
                normal_style: Some(HighlightSlotStyle {
                    bold: true,
                    ..HighlightSlotStyle::default()
                }),
                ..HighlightRule::default()
            },
            HighlightRule {
                name: "Shell script".to_owned(),
                mask: "*.sh".to_owned(),
                mark: "+".to_owned(),
                mark_inherit: true,
                mark_add: true,
                cursor_bg: Some("#440044".to_owned()),
                ..HighlightRule::default()
            },
            HighlightRule {
                name: "Rust".to_owned(),
                mask: "<src>".to_owned(),
                normal_fg: Some("#ACBCFF".to_owned()),
                ..HighlightRule::default()
            },
        ];

        let palette = ThemePalette::nu8_default();
        let sh_entry = &panel.visible_entries[1];
        let normal_hl = panel.resolve_entry_highlight(sh_entry, false, false, &palette);
        assert_eq!(normal_hl.file_colors.fg, RgbColor::rgb(0x00, 0xFF, 0x00));
        assert_eq!(normal_hl.file_colors.bg, RgbColor::rgb(0x11, 0x22, 0x33));
        assert_eq!(normal_hl.mark_colors.fg, RgbColor::rgb(0xFF, 0xFF, 0x00));
        assert_eq!(normal_hl.mark_colors.bg, RgbColor::rgb(0x11, 0x22, 0x33));
        assert_eq!(normal_hl.mark, "*+");
        assert_eq!(normal_hl.file_flags & cell_flags::BOLD, cell_flags::BOLD);

        let cur_hl = panel.resolve_entry_highlight(sh_entry, true, false, &palette);
        assert_eq!(cur_hl.file_colors.fg, RgbColor::rgb(0xFF, 0xFF, 0x00));
        assert_eq!(cur_hl.file_colors.bg, RgbColor::rgb(0x44, 0x00, 0x44));

        let rs_entry = &panel.visible_entries[0];
        let rs_hl = panel.resolve_entry_highlight(rs_entry, false, false, &palette);
        assert_eq!(rs_hl.file_colors.fg, RgbColor::rgb(0xAC, 0xBC, 0xFF));
        assert_eq!(rs_hl.file_colors.bg, RgbColor::rgb(0x0A, 0x14, 0x28));
    }
}
