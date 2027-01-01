//! Headless character-grid Main UI engine for F9.
//!
//! Renders dual panels (`FileList`, `TreeList`, `InfoList`, `QuickView`), declarative dialogs,
//! nested menus, `CommandPalette` (`F1`), and cancellable `StatusDialog` / `TransferProgress`
//! overlays strictly into `f9_contracts::CellGrid` using 1-cell `U+E000..=U+E0FF` PUA glyphs.

#![forbid(unsafe_code)]

pub mod attributes;
pub mod buffer;
pub mod chrome;
pub mod command_line;
pub mod dialog;
pub mod diff_view;
pub mod doc_view;
pub mod i18n;
mod keybar;
pub mod menu;
mod navigation;
pub mod overlays;
pub mod palette;
pub mod panels;
mod processes;
pub mod rename;
pub mod shell;
mod shortcut;
pub mod terminal_view;
pub mod test_driver;
pub mod transfer;
pub mod widgets;

pub use attributes::{AttributesForm, FILE_FLAGS, MODE_BITS, attributes_dialog, file_flags_dialog};
pub use buffer::{
    DoubleBuffer, Rect, ScreenSelection, char_display_width, extract_plain_text,
    extract_selection_text, fill_rect, put_str_clipped, shorten_end, shorten_middle,
    str_display_width,
};
pub use chrome::{
    ButtonVisualState, CheckState, ChromePainter, ColorPair, ThemePalette, draw_hotkey_text,
    extract_hotkey,
};
pub use command_line::{CommandLineState, PromptIdentity, expand_prompt_format};
pub use dialog::{Dialog, DialogHost, DialogKind, DialogOutcome, DialogPayload};
pub use diff_view::{DiffLineTone, DiffViewAction, DiffViewRow, DiffViewState};
pub use doc_view::{
    DocumentMode, DocumentViewAction, DocumentViewState, LineWindow, SyntaxPalette, ViewPosition,
};
pub use i18n::UiStrings;
pub use menu::{MenuBar, MenuItem, MenuOutcome, PopupMenu, TopMenuSection};
pub use overlays::{
    FindResultItem, FindResultsAction, FindResultsStatus, FindResultsView, OverlayOutcome,
    StatusDialogView, TransferProgressView,
};
pub use palette::{CommandPalette, PaletteOutcome};
pub use panels::{
    FileListState, HighlightMaskMatcher, PanelViewMode, PanelVolumeStats, QuickViewContent,
    SortMode, TreeRow, format_compact_size, format_grouped, format_mode_rwx,
};
pub use processes::ProcessColumn;
pub use rename::{PreviewMark, PreviewRow, PreviewTable, RenameDialogSpec, batch_rename_dialog};
pub use shell::{ActiveOverlay, FindFileDialogOptions, PanelSide, ShellEvent, TuiShell};
pub use terminal_view::{TerminalViewAction, TerminalViewState};
pub use test_driver::TestDriver;
pub use transfer::{
    CopyDialogSpec, EXISTING_CHOICES, SYMLINK_CHOICES, abort_dialog, conflict_dialog, copy_dialog,
    drop_elevation_dialog, failure_dialog, focus_filter, protected_dialog, set_destination,
};
pub use widgets::{
    Button, Checkbox, ComboBox, DialogWidget, ListBox, RadioGroup, TextInput, WidgetAction,
    WidgetId, WidgetKind,
};
