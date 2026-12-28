//! Central `CommandRegistry` powering `F1` Command Palette, `F2` User Menu, menus, and keybars.

use f9_contracts::{CommandDescriptor, CommandId, CommandScope};

pub const CMD_COMMAND_PALETTE: CommandId = CommandId("core.command_palette");
pub const CMD_USER_MENU: CommandId = CommandId("action.user_menu");
pub const CMD_VIEW: CommandId = CommandId("panel.view");
pub const CMD_EDIT: CommandId = CommandId("panel.edit");
pub const CMD_COPY: CommandId = CommandId("panel.copy");
pub const CMD_MOVE: CommandId = CommandId("panel.move");
pub const CMD_MKDIR: CommandId = CommandId("panel.mkdir");
pub const CMD_DELETE: CommandId = CommandId("panel.delete");
pub const CMD_MENU_BAR: CommandId = CommandId("core.menu_bar");
pub const CMD_QUIT: CommandId = CommandId("core.quit");
pub const CMD_SCREEN_SWITCHER: CommandId = CommandId("core.screen_switcher");
pub const CMD_LEFT_LOCATION: CommandId = CommandId("panel.left_location");
pub const CMD_RIGHT_LOCATION: CommandId = CommandId("panel.right_location");
pub const CMD_FIND_FILE: CommandId = CommandId("panel.find_file");
pub const CMD_BOOKMARKS: CommandId = CommandId("panel.bookmarks");
pub const CMD_TOGGLE_USER_SCREEN: CommandId = CommandId("terminal.toggle");
pub const CMD_SWAP_PANELS: CommandId = CommandId("panel.swap_panels");
pub const CMD_REFRESH_PANEL: CommandId = CommandId("panel.refresh");
pub const CMD_CREATE_LINK: CommandId = CommandId("panel.create_link");
pub const CMD_FILE_ATTRIBUTES: CommandId = CommandId("panel.attributes");
pub const CMD_OPEN_WITH: CommandId = CommandId("action.open_with");
pub const CMD_HEX_VIEW: CommandId = CommandId("doc.hex_view");
pub const CMD_DIFF_VIEW: CommandId = CommandId("doc.diff_view");
pub const CMD_SETTINGS: CommandId = CommandId("core.settings");
pub const CMD_EDITOR_SAVE: CommandId = CommandId("editor.save");
pub const CMD_EDITOR_FIND: CommandId = CommandId("editor.find");
pub const CMD_TASK_MANAGER: CommandId = CommandId("panel.task_manager");
pub const CMD_EXTRACT_ARCHIVE: CommandId = CommandId("panel.extract_archive");
pub const CMD_CREATE_ARCHIVE: CommandId = CommandId("panel.create_archive");
pub const CMD_TOGGLE_MAXIMIZED: CommandId = CommandId("app.toggle_maximized");
pub const CMD_TOGGLE_FULLSCREEN: CommandId = CommandId("app.toggle_fullscreen");
pub const CMD_TOGGLE_LAYOUT: CommandId = CommandId("panel.toggle_layout");
pub const CMD_TOGGLE_KEYBAR: CommandId = CommandId("ui.toggle_keybar");
pub const CMD_FILE_FILTER: CommandId = CommandId("panel.file_filter");
pub const CMD_NETFS_CONSOLE_LOG: CommandId = CommandId("netfs.console_log");
pub const CMD_NETFS_CONNECT: CommandId = CommandId("netfs.connect");
pub const CMD_SAVE_SETUP: CommandId = CommandId("app.save_setup");
pub const CMD_REPEAT_LAST_MENU: CommandId = CommandId("menu.repeat_last");
pub const CMD_SUDO_TOGGLE: CommandId = CommandId("app.sudo_toggle");

const fn entry(
    id: &'static str,
    title: &'static str,
    category: &'static str,
    shortcut: Option<&'static str>,
    scope: CommandScope,
) -> CommandDescriptor {
    CommandDescriptor {
        id: CommandId(id),
        title,
        category,
        shortcut,
        scope,
    }
}

const BUILTIN_COMMANDS: &[CommandDescriptor] = &[
    CommandDescriptor {
        id: CMD_COMMAND_PALETTE,
        title: "Command Palette",
        category: "Core",
        shortcut: Some("F1"),
        scope: CommandScope::Global,
    },
    CommandDescriptor {
        id: CMD_USER_MENU,
        title: "User Menu",
        category: "Core",
        shortcut: Some("F2"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_VIEW,
        title: "View File",
        category: "Files",
        shortcut: Some("F3"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_EDIT,
        title: "Edit File",
        category: "Files",
        shortcut: Some("F4"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_COPY,
        title: "Copy Files",
        category: "Files",
        shortcut: Some("F5"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_MOVE,
        title: "Rename or Move",
        category: "Files",
        shortcut: Some("F6"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_MKDIR,
        title: "Create Directory",
        category: "Files",
        shortcut: Some("F7"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_DELETE,
        title: "Delete Files",
        category: "Files",
        shortcut: Some("F8"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.new_file"),
        title: "New File",
        category: "Files",
        shortcut: Some("Shift+F4"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.copy_current"),
        title: "Copy Focused Item",
        category: "Files",
        shortcut: Some("Shift+F5"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.delete_permanently"),
        title: "Permanently Delete",
        category: "Files",
        shortcut: Some("Shift+Del"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.compare_folders"),
        title: "Compare Folders",
        category: "Panels",
        shortcut: Some("Ctrl+Shift+D"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.apply_command"),
        title: "Apply Command",
        category: "Files",
        shortcut: Some("Ctrl+G"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.find_folder"),
        title: "Find Folder",
        category: "Navigation",
        shortcut: Some("Alt+F10"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.sort_modes"),
        title: "Sort Modes",
        category: "Panels",
        shortcut: Some("Ctrl+F12"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.archive_commands"),
        title: "Archive Commands",
        category: "Archives",
        shortcut: Some("Shift+F3"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.view_alternate"),
        title: "Alternate View",
        category: "Files",
        shortcut: Some("Alt+F3"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.edit_alternate"),
        title: "Alternate Edit",
        category: "Files",
        shortcut: Some("Alt+F4"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.view_raw"),
        title: "View in Internal Viewer",
        category: "Files",
        shortcut: Some("Ctrl+Shift+F3"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.edit_raw"),
        title: "Edit in Internal Editor",
        category: "Files",
        shortcut: Some("Ctrl+Shift+F4"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_MENU_BAR,
        title: "Menu Bar",
        category: "Core",
        shortcut: Some("F9"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_QUIT,
        title: "Quit F9",
        category: "Core",
        shortcut: Some("F10"),
        scope: CommandScope::Global,
    },
    CommandDescriptor {
        id: CMD_SCREEN_SWITCHER,
        title: "Switch Screens",
        category: "Workspace",
        shortcut: Some("F12"),
        scope: CommandScope::Global,
    },
    CommandDescriptor {
        id: CMD_LEFT_LOCATION,
        title: "Change Left Panel Location",
        category: "Panels",
        shortcut: Some("Alt+F1"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_RIGHT_LOCATION,
        title: "Change Right Panel Location",
        category: "Panels",
        shortcut: Some("Alt+F2"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_FIND_FILE,
        title: "Find Files",
        category: "Panels",
        shortcut: Some("Alt+F7"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_BOOKMARKS,
        title: "Folder Bookmarks",
        category: "Navigation",
        shortcut: Some("Ctrl+Alt+B"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_TOGGLE_USER_SCREEN,
        title: "Toggle User Screen",
        category: "Terminal",
        shortcut: Some("Ctrl+O"),
        scope: CommandScope::Global,
    },
    CommandDescriptor {
        id: CMD_SWAP_PANELS,
        title: "Swap Panels",
        category: "Panels",
        shortcut: Some("Ctrl+U"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_REFRESH_PANEL,
        title: "Refresh Panel",
        category: "Panels",
        shortcut: Some("Ctrl+R"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_TASK_MANAGER,
        title: "Task Manager (Processes)",
        category: "Panels",
        shortcut: Some("Ctrl+W"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_CREATE_ARCHIVE,
        title: "Add to Archive",
        category: "Archives",
        shortcut: Some("Shift+F1"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_EXTRACT_ARCHIVE,
        title: "Extract Archive",
        category: "Archives",
        shortcut: Some("Shift+F2"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_CREATE_LINK,
        title: "Create Symlink / Hardlink / Alias",
        category: "Files",
        shortcut: Some("Alt+F6"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_FILE_ATTRIBUTES,
        title: "File Attributes & Permissions",
        category: "Files",
        shortcut: Some("Ctrl+A"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.file_flags"),
        title: "File Flags",
        category: "Files",
        shortcut: Some("Ctrl+Alt+A"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_OPEN_WITH,
        title: "Open With macOS Application",
        category: "Actions",
        shortcut: Some("Cmd+O"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_HEX_VIEW,
        title: "Open in Hex Editor",
        category: "Document",
        shortcut: None,
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_DIFF_VIEW,
        title: "Compare Files (Diff)",
        category: "Document",
        shortcut: Some("Ctrl+D"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_SETTINGS,
        title: "Open Settings",
        category: "Core",
        shortcut: Some("Cmd+,"),
        scope: CommandScope::Global,
    },
    CommandDescriptor {
        id: CMD_EDITOR_SAVE,
        title: "Save File",
        category: "Editor",
        shortcut: Some("F2"),
        scope: CommandScope::Editor,
    },
    CommandDescriptor {
        id: CMD_EDITOR_FIND,
        title: "Find in Document",
        category: "Editor",
        shortcut: Some("F7"),
        scope: CommandScope::Editor,
    },
    CommandDescriptor {
        id: CMD_TOGGLE_MAXIMIZED,
        title: "Toggle Maximized Window",
        category: "Window",
        shortcut: Some("Alt+F9"),
        scope: CommandScope::Global,
    },
    CommandDescriptor {
        id: CMD_TOGGLE_FULLSCREEN,
        title: "Toggle Full Screen",
        category: "Window",
        shortcut: Some("Alt+Enter"),
        scope: CommandScope::Global,
    },
    CommandDescriptor {
        id: CMD_TOGGLE_LAYOUT,
        title: "Toggle Horizontal / Vertical Panels",
        category: "Panels",
        shortcut: Some("Ctrl+,"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_TOGGLE_KEYBAR,
        title: "Toggle Key Bar",
        category: "View",
        shortcut: Some("Ctrl+B"),
        scope: CommandScope::Global,
    },
    CommandDescriptor {
        id: CMD_FILE_FILTER,
        title: "File Filter",
        category: "Panels",
        shortcut: Some("Ctrl+I"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_NETFS_CONNECT,
        title: "Connect to Address",
        category: "NetFS",
        shortcut: None,
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CMD_NETFS_CONSOLE_LOG,
        title: "NetFS Protocol Console Log",
        category: "NetFS",
        shortcut: None,
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.goto_parent"),
        title: "Go to Parent Folder",
        category: "Panels",
        shortcut: Some("Ctrl+PgUp"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.open_under_cursor"),
        title: "Open Folder or Archive",
        category: "Panels",
        shortcut: Some("Ctrl+PgDn"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.goto_root"),
        title: "Go to Root",
        category: "Panels",
        shortcut: Some("Ctrl+\\"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.goto_mount_root"),
        title: "Go to Mount Root",
        category: "Panels",
        shortcut: Some("Ctrl+Alt+\\"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.goto_home"),
        title: "Go to Home Folder",
        category: "Panels",
        shortcut: Some("Ctrl+`"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.follow_link"),
        title: "Go to Symbolic Link Target",
        category: "Panels",
        shortcut: Some("Ctrl+Shift+PgDn"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.return_to_link"),
        title: "Return to Symbolic Link",
        category: "Panels",
        shortcut: Some("Ctrl+Shift+PgUp"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("panel.toggle_tree"),
        title: "Toggle Folder Tree",
        category: "Panels",
        shortcut: Some("Ctrl+T"),
        scope: CommandScope::Panels,
    },
    CommandDescriptor {
        id: CommandId("history.folders"),
        title: "Folder History",
        category: "Panels",
        shortcut: Some("Alt+F12"),
        scope: CommandScope::Panels,
    },
    entry(
        "history.commands",
        "Command History",
        "Panels",
        Some("Alt+F8"),
        CommandScope::Panels,
    ),
    entry(
        "history.view",
        "View and Edit History",
        "Panels",
        Some("Alt+F11"),
        CommandScope::Panels,
    ),
    entry(
        "panel.batch_rename",
        "Batch Rename",
        "Files",
        Some("Shift+F6"),
        CommandScope::Panels,
    ),
    entry(
        "panel.sort_groups",
        "Sort Groups",
        "Panels",
        Some("Shift+F11"),
        CommandScope::Panels,
    ),
    entry(
        "panel.sort_selected",
        "Selected Files Up",
        "Panels",
        Some("Shift+F12"),
        CommandScope::Panels,
    ),
    entry(
        "panel.copy_names",
        "Copy Names to Clipboard",
        "Files",
        Some("Ctrl+C"),
        CommandScope::Panels,
    ),
    entry(
        "panel.copy_paths",
        "Copy Full Paths to Clipboard",
        "Files",
        Some("Alt+Shift+C"),
        CommandScope::Panels,
    ),
    entry(
        "panel.copy_focused_path",
        "Copy Focused Path",
        "Files",
        Some("Ctrl+Alt+Ins"),
        CommandScope::Panels,
    ),
    entry(
        "panel.secure_wipe",
        "Secure Wipe",
        "Files",
        Some("Alt+Del"),
        CommandScope::Panels,
    ),
    entry(
        "panel.insert_full_path",
        "Insert Full Path in Command Line",
        "Command Line",
        Some("Ctrl+F"),
        CommandScope::Panels,
    ),
    entry(
        "panel.insert_left_path",
        "Insert Left Panel Path",
        "Command Line",
        Some("Ctrl+["),
        CommandScope::Panels,
    ),
    entry(
        "panel.insert_right_path",
        "Insert Right Panel Path",
        "Command Line",
        Some("Ctrl+]"),
        CommandScope::Panels,
    ),
    entry(
        "panel.select_group",
        "Select Group",
        "Panels",
        None,
        CommandScope::Panels,
    ),
    entry(
        "panel.unselect_group",
        "Unselect Group",
        "Panels",
        None,
        CommandScope::Panels,
    ),
    entry(
        "app.save_setup",
        "Save Setup",
        "Core",
        Some("Shift+F9"),
        CommandScope::Panels,
    ),
    entry(
        "menu.repeat_last",
        "Repeat Last Menu Action",
        "Core",
        Some("Shift+F10"),
        CommandScope::Panels,
    ),
    entry(
        "app.sudo_toggle",
        "Acquire or Drop Administrator Elevation",
        "Core",
        None,
        CommandScope::Global,
    ),
    entry(
        "viewer.wrap",
        "Toggle Line Wrap",
        "Viewer",
        Some("F2"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.hex",
        "Switch to Hex Mode",
        "Viewer",
        Some("F4"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.goto",
        "Go To Offset, Line or Percent",
        "Viewer",
        Some("F5"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.edit",
        "Switch to Editor",
        "Viewer",
        Some("F6"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.find",
        "Search",
        "Viewer",
        Some("F7"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.find_next",
        "Find Next",
        "Viewer",
        Some("Shift+F7"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.find_prev",
        "Find Previous",
        "Viewer",
        Some("Alt+F7"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.next_encoding",
        "Next Encoding",
        "Viewer",
        Some("F8"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.encoding",
        "Select Encoding",
        "Viewer",
        Some("Shift+F8"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.wrap_words",
        "Wrap at Words or at the Edge",
        "Viewer",
        Some("Shift+F2"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.grep",
        "Filter Lines (Grep)",
        "Viewer",
        Some("Ctrl+F7"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.locate",
        "Locate in Panel",
        "Viewer",
        Some("Ctrl+F10"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.scrollbar",
        "Toggle Scrollbar",
        "Viewer",
        Some("Ctrl+S"),
        CommandScope::Viewer,
    ),
    entry(
        "viewer.background",
        "Show the Screen Behind",
        "Viewer",
        Some("Ctrl+O"),
        CommandScope::Viewer,
    ),
    entry(
        "editor.background",
        "Show the Screen Behind",
        "Editor",
        Some("Ctrl+O"),
        CommandScope::Editor,
    ),
    entry(
        "viewer.close",
        "Close Viewer",
        "Viewer",
        Some("F10"),
        CommandScope::Viewer,
    ),
    entry(
        "editor.save_as",
        "Save As",
        "Editor",
        Some("Shift+F2"),
        CommandScope::Editor,
    ),
    entry(
        "editor.save_close",
        "Save and Close",
        "Editor",
        Some("Shift+F10"),
        CommandScope::Editor,
    ),
    entry(
        "editor.locate",
        "Locate in Panel",
        "Editor",
        Some("Ctrl+F10"),
        CommandScope::Editor,
    ),
    entry(
        "editor.cut",
        "Cut",
        "Editor",
        Some("Ctrl+X"),
        CommandScope::Editor,
    ),
    entry(
        "editor.copy",
        "Copy Selection",
        "Editor",
        Some("Ctrl+C"),
        CommandScope::Editor,
    ),
    entry(
        "editor.paste",
        "Paste",
        "Editor",
        Some("Ctrl+V"),
        CommandScope::Editor,
    ),
    entry(
        "editor.select_all",
        "Select All",
        "Editor",
        Some("Ctrl+A"),
        CommandScope::Editor,
    ),
    entry(
        "editor.unmark",
        "Unmark",
        "Editor",
        Some("Ctrl+U"),
        CommandScope::Editor,
    ),
    entry(
        "editor.delete_line",
        "Delete Line",
        "Editor",
        Some("Ctrl+Y"),
        CommandScope::Editor,
    ),
    entry(
        "editor.duplicate_line",
        "Duplicate Line",
        "Editor",
        Some("Ctrl+D"),
        CommandScope::Editor,
    ),
    entry(
        "editor.indent",
        "Indent",
        "Editor",
        Some("Alt+I"),
        CommandScope::Editor,
    ),
    entry(
        "editor.unindent",
        "Unindent",
        "Editor",
        Some("Alt+U"),
        CommandScope::Editor,
    ),
    entry(
        "editor.lock",
        "Toggle Read Only",
        "Editor",
        Some("Ctrl+L"),
        CommandScope::Editor,
    ),
    entry(
        "editor.wrap",
        "Toggle Word Wrap",
        "Editor",
        Some("F3"),
        CommandScope::Editor,
    ),
    entry(
        "editor.line_numbers",
        "Toggle Line Numbers",
        "Editor",
        Some("Ctrl+F3"),
        CommandScope::Editor,
    ),
    entry(
        "editor.whitespace",
        "Show Whitespace",
        "Editor",
        Some("F5"),
        CommandScope::Editor,
    ),
    entry(
        "editor.tab_size",
        "Tab Size",
        "Editor",
        Some("Shift+F5"),
        CommandScope::Editor,
    ),
    entry(
        "editor.expand_tabs",
        "Tabs or Spaces",
        "Editor",
        Some("Ctrl+F5"),
        CommandScope::Editor,
    ),
    entry(
        "editor.goto",
        "Go To Line",
        "Editor",
        Some("Alt+F8"),
        CommandScope::Editor,
    ),
    entry(
        "editor.find_next",
        "Find Next",
        "Editor",
        Some("Shift+F7"),
        CommandScope::Editor,
    ),
    entry(
        "editor.find_prev",
        "Find Previous",
        "Editor",
        Some("Alt+F7"),
        CommandScope::Editor,
    ),
    entry(
        "editor.replace",
        "Replace",
        "Editor",
        Some("Ctrl+F7"),
        CommandScope::Editor,
    ),
    entry(
        "editor.encoding",
        "Select Encoding",
        "Editor",
        Some("F8"),
        CommandScope::Editor,
    ),
    entry(
        "editor.hex",
        "Switch to Hex Mode",
        "Editor",
        Some("F4"),
        CommandScope::Editor,
    ),
    entry(
        "editor.view",
        "Switch to Viewer",
        "Editor",
        Some("F6"),
        CommandScope::Editor,
    ),
    entry(
        "editor.menu",
        "Editor Menu",
        "Editor",
        Some("F9"),
        CommandScope::Editor,
    ),
    entry(
        "editor.undo",
        "Undo",
        "Editor",
        Some("Ctrl+Z"),
        CommandScope::Editor,
    ),
    entry(
        "editor.redo",
        "Redo",
        "Editor",
        Some("Ctrl+Shift+Z"),
        CommandScope::Editor,
    ),
    entry(
        "editor.close",
        "Close Editor",
        "Editor",
        Some("F10"),
        CommandScope::Editor,
    ),
    entry(
        "terminal.scroll_up",
        "Scroll Back One Page",
        "Terminal",
        Some("Shift+PgUp"),
        CommandScope::Terminal,
    ),
    entry(
        "terminal.scroll_down",
        "Scroll Forward One Page",
        "Terminal",
        Some("Shift+PgDn"),
        CommandScope::Terminal,
    ),
    entry(
        "terminal.transcript_view",
        "View Output in Viewer",
        "Terminal",
        Some("Ctrl+Shift+F3"),
        CommandScope::Terminal,
    ),
    entry(
        "terminal.transcript_edit",
        "Edit Output in Editor",
        "Terminal",
        Some("Ctrl+Shift+F4"),
        CommandScope::Terminal,
    ),
    entry(
        "terminal.paste",
        "Paste from Clipboard",
        "Terminal",
        Some("Ctrl+Shift+V"),
        CommandScope::Terminal,
    ),
    entry(
        "terminal.command_history",
        "Command History",
        "Terminal",
        Some("Alt+F8"),
        CommandScope::Terminal,
    ),
    entry(
        "terminal.folder_history",
        "Folder History",
        "Terminal",
        Some("Alt+F12"),
        CommandScope::Terminal,
    ),
    entry(
        "dialog.accept",
        "Accept Dialog",
        "Dialog",
        Some("Enter"),
        CommandScope::Dialog,
    ),
    entry(
        "dialog.cancel",
        "Cancel Dialog",
        "Dialog",
        Some("Esc"),
        CommandScope::Dialog,
    ),
    entry(
        "dialog.next_field",
        "Next Field",
        "Dialog",
        Some("Tab"),
        CommandScope::Dialog,
    ),
    entry(
        "dialog.prev_field",
        "Previous Field",
        "Dialog",
        Some("Shift+Tab"),
        CommandScope::Dialog,
    ),
    entry(
        "dialog.toggle",
        "Toggle or Press Focused Control",
        "Dialog",
        Some("Space"),
        CommandScope::Dialog,
    ),
];

/// Central registry of F9 commands supporting scope filtering, shortcut lookup, and palette search.
#[derive(Debug, Clone, Default)]
pub struct CommandRegistry {
    commands: Vec<CommandDescriptor>,
}

impl CommandRegistry {
    #[must_use]
    pub fn with_defaults() -> Self {
        Self {
            commands: BUILTIN_COMMANDS.to_vec(),
        }
    }

    /// Registers or replaces a command descriptor by its [`CommandId`].
    pub fn register(&mut self, descriptor: CommandDescriptor) {
        if let Some(existing) = self.commands.iter_mut().find(|c| c.id == descriptor.id) {
            *existing = descriptor;
        } else {
            self.commands.push(descriptor);
        }
    }

    #[must_use]
    pub fn find(&self, id: &str) -> Option<CommandId> {
        self.commands
            .iter()
            .find(|command| command.id.0 == id)
            .map(|command| command.id)
    }

    #[must_use]
    pub fn all(&self) -> &[CommandDescriptor] {
        &self.commands
    }

    #[must_use]
    pub fn get(&self, id: CommandId) -> Option<&CommandDescriptor> {
        self.commands.iter().find(|c| c.id == id)
    }

    /// Returns commands applicable in `scope` (`Global` commands plus `scope`-specific ones).
    #[must_use]
    pub fn for_scope(&self, scope: CommandScope) -> Vec<&CommandDescriptor> {
        self.commands
            .iter()
            .filter(|c| c.scope == CommandScope::Global || c.scope == scope)
            .collect()
    }

    /// Finds the first command matching `shortcut` (case-insensitive) in `scope` (preferring
    /// scope-specific bindings over `Global` ones).
    #[must_use]
    pub fn find_by_shortcut(
        &self,
        scope: CommandScope,
        shortcut: &str,
    ) -> Option<&CommandDescriptor> {
        let needle = shortcut.trim();
        self.commands
            .iter()
            .find(|c| {
                c.scope == scope && c.shortcut.is_some_and(|s| s.eq_ignore_ascii_case(needle))
            })
            .or_else(|| {
                self.commands.iter().find(|c| {
                    c.scope == CommandScope::Global
                        && c.shortcut.is_some_and(|s| s.eq_ignore_ascii_case(needle))
                })
            })
    }

    /// Fuzzy/substring search over commands in `scope`, ordered by match quality.
    #[must_use]
    pub fn search(&self, scope: CommandScope, query: &str) -> Vec<&CommandDescriptor> {
        let needle = query.trim().to_ascii_lowercase();
        let candidates = self.for_scope(scope);
        if needle.is_empty() {
            return candidates;
        }

        let mut scored: Vec<(u8, &CommandDescriptor)> = candidates
            .into_iter()
            .filter_map(|cmd| score_command(cmd, &needle).map(|score| (score, cmd)))
            .collect();
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.title.cmp(b.1.title)));
        scored.into_iter().map(|(_, cmd)| cmd).collect()
    }
}

fn score_command(cmd: &CommandDescriptor, needle: &str) -> Option<u8> {
    let title = cmd.title.to_ascii_lowercase();
    if title.starts_with(needle) {
        return Some(0);
    }
    if title.contains(needle) {
        return Some(1);
    }
    let category = cmd.category.to_ascii_lowercase();
    if category.contains(needle) || cmd.id.0.to_ascii_lowercase().contains(needle) {
        return Some(2);
    }
    if cmd
        .shortcut
        .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
    {
        return Some(3);
    }
    if is_subsequence(needle, &title) {
        return Some(4);
    }
    None
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut hay_chars = haystack.chars();
    for nc in needle.chars() {
        if !hay_chars.any(|hc| hc == nc) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_filtering_shortcut_precedence_and_palette_search() {
        let registry = CommandRegistry::with_defaults();

        // F2 means User Menu in Panels, but Save File in Editor.
        assert_eq!(
            registry
                .find_by_shortcut(CommandScope::Panels, "F2")
                .map(|c| c.id),
            Some(CMD_USER_MENU)
        );
        assert_eq!(
            registry
                .find_by_shortcut(CommandScope::Editor, "F2")
                .map(|c| c.id),
            Some(CMD_EDITOR_SAVE)
        );
        // Global F12 resolves in every scope.
        assert_eq!(
            registry
                .find_by_shortcut(CommandScope::Editor, "f12")
                .map(|c| c.id),
            Some(CMD_SCREEN_SWITCHER)
        );

        // Fuzzy subsequence search "cpal" matches "Command Palette".
        let hits = registry.search(CommandScope::Panels, "cpal");
        assert!(hits.iter().any(|c| c.id == CMD_COMMAND_PALETTE));

        // Prefix match ranks first.
        let copy_hits = registry.search(CommandScope::Panels, "copy");
        assert_eq!(copy_hits.first().map(|c| c.id), Some(CMD_COPY));

        // Ctrl+D compares files in Panels but duplicates a line in the Editor.
        let panel_chord = |chord| {
            registry
                .find_by_shortcut(CommandScope::Panels, chord)
                .map(|c| c.id.0)
        };
        assert_eq!(panel_chord("Ctrl+D"), Some("doc.diff_view"));
        assert_eq!(panel_chord("Ctrl+Shift+D"), Some("panel.compare_folders"));
        assert_eq!(panel_chord("Ctrl+Alt+B"), Some("panel.bookmarks"));
        assert_eq!(panel_chord("Shift+F9"), Some("app.save_setup"));
        assert_eq!(panel_chord("Shift+F10"), Some("menu.repeat_last"));
        assert_eq!(
            registry
                .find_by_shortcut(CommandScope::Editor, "Ctrl+D")
                .map(|c| c.id.0),
            Some("editor.duplicate_line")
        );
        assert_eq!(
            registry
                .find("app.sudo_toggle")
                .and_then(|id| registry.get(id))
                .map(|c| c.scope),
            Some(CommandScope::Global)
        );

        // Every context exposes commands, and no shortcut is bound twice within one scope.
        for scope in [
            CommandScope::Panels,
            CommandScope::Editor,
            CommandScope::Viewer,
            CommandScope::Terminal,
            CommandScope::Dialog,
        ] {
            let own: Vec<_> = registry.all().iter().filter(|c| c.scope == scope).collect();
            assert!(own.len() >= 5, "{scope:?}");
            let mut seen = std::collections::HashSet::new();
            for command in own {
                if let Some(shortcut) = command.shortcut {
                    assert!(
                        seen.insert(shortcut.to_ascii_lowercase()),
                        "{scope:?} binds {shortcut} twice"
                    );
                }
            }
        }
        let mut ids = std::collections::HashSet::new();
        assert!(registry.all().iter().all(|c| ids.insert(c.id.0)));
    }
}
