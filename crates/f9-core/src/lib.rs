//! Non-visual application core for F9: workspace stack, commands, cancellable tasks,
//! unified file operations, batch rename, find/compare, locations, and TOML config.

#![forbid(unsafe_code)]

pub mod batch_rename;
pub mod cli;
pub mod command_dispatch;
pub mod commands;
mod config_recover;
pub mod config_store;
pub mod file_mask;
pub mod file_ops;
pub mod find_compare;
pub mod i18n;
pub mod job;
pub mod line_filter;
pub mod locations;
pub mod screen_stack;
pub mod tasks;
pub mod theme_loader;
pub mod transfer_job;
pub mod user_actions;

pub use batch_rename::{
    NewMask, RenameFailure, RenamePlan, RenameReport, RenameRow, RenameStep, RowStatus,
    SourcePattern, run_rename,
};
pub use cli::{CliOptions, LaunchMode};
pub use command_dispatch::is_quit_command;
pub use commands::CommandRegistry;
pub use config_store::{ConfigError, ConfigNotice, ConfigStore};
pub use file_mask::{FileFilter, FileMask, FileMaskError, default_mask_groups};
pub use file_ops::{CopyDialogFieldStates, CopyMovePlan, DeletePlan, FileOperations, LinkPlan};
pub use find_compare::{
    ArchiveSearchProvider, CompareOptions, CompiledContentMatcher, DocumentSearchMatch,
    DocumentSearchQuery, FindCompletionStatus, FindError, FindHit, FindHitLocation,
    FindProgressObserver, FindQuery, FolderCompareResult, SearchArea, SpotlightProvider,
    compare_folders, find_files, find_files_streaming, grep_bytes_line, parse_hex_bytes,
    resolve_search_roots, search_document_text, validate_find_query,
};
pub use i18n::{EN_US_FTL, FluentLocalizer};
pub use job::{Answer, Counters, JobSlot, Question, SharedJob};
pub use line_filter::LineFilter;
pub use locations::{LocationItem, build_change_location_menu, eject_volume, location_menu_labels};
pub use screen_stack::{Covered, ScreenStack, TerminalMove};
pub use tasks::{Task, TaskContext, TaskOutcome, TaskQueue, TaskStatus, next_task_id};
pub use theme_loader::{ThemeError, ThemeLoader};
pub use transfer_job::{
    Conflict, ConflictAnswer, ExistingPolicy, FailureChoice, JobMonitor, JobReport, Node, NodeKind,
    ProtectedAnswer, Protection, TransferItem, TransferOptions, TransferRoute, WriteMode,
    run_delete, run_transfer,
};
pub use user_actions::{
    AssociationActionKind, LocationCommandStats, MacroContext, UserMenuAction, default_user_menu,
    expand_f9_macros, match_file_association, rank_user_menu_items, resolve_user_menu_item,
};

#[must_use]
pub const fn core_banner() -> &'static str {
    let _ = f9_platform::descriptor();
    concat!("f9-core ", env!("CARGO_PKG_VERSION"))
}
