//! Headless deterministic `TestDriver` for `f9-tui` supporting scripted keystrokes,
//! IME text injection, cell/text assertions, and snapshot diffs.

use std::fmt::Write;

use f9_contracts::{CommandDescriptor, InputEvent, KeyCode, Modifiers, TextCell};

use crate::buffer::{Rect, extract_plain_text};
use crate::chrome::ThemePalette;
use crate::shell::{ShellEvent, TuiShell};

/// Headless UI test harness driving [`TuiShell`] with zero windowing dependencies.
#[derive(Debug)]
pub struct TestDriver {
    pub shell: TuiShell,
}

impl TestDriver {
    #[must_use]
    pub fn new(
        cols: u16,
        rows: u16,
        palette: ThemePalette,
        commands: Vec<CommandDescriptor>,
    ) -> Self {
        Self {
            shell: TuiShell::new(cols, rows, palette, commands),
        }
    }

    pub fn send_input(&mut self, event: &InputEvent) -> ShellEvent {
        self.shell.handle_input(event)
    }

    pub fn send_key(&mut self, code: KeyCode) -> ShellEvent {
        self.send_input(&InputEvent::Key {
            code,
            modifiers: Modifiers::NONE,
        })
    }

    pub fn send_key_with(&mut self, code: KeyCode, modifiers: Modifiers) -> ShellEvent {
        self.send_input(&InputEvent::Key { code, modifiers })
    }

    /// Simulates typing or committing UTF-8 IME text.
    pub fn type_text(&mut self, text: &str) -> ShellEvent {
        self.send_input(&InputEvent::Text(text.to_owned()))
    }

    #[must_use]
    pub fn cell_at(&self, col: u16, row: u16) -> Option<TextCell> {
        let grid = self.shell.front_grid();
        if col >= grid.cols() || row >= grid.rows() {
            return None;
        }
        let idx = usize::from(row) * usize::from(grid.cols()) + usize::from(col);
        grid.cells().get(idx).copied()
    }

    #[must_use]
    pub fn row_text(&self, row: u16) -> String {
        let grid = self.shell.front_grid();
        extract_plain_text(grid, Rect::new(0, row, grid.cols(), 1))
    }

    /// Extracts the entire visible screen as plain Unicode text (PUA chrome converted to Unicode).
    #[must_use]
    pub fn snapshot_text(&self) -> String {
        let grid = self.shell.front_grid();
        extract_plain_text(grid, Rect::new(0, 0, grid.cols(), grid.rows()))
    }

    #[must_use]
    pub fn contains_text(&self, needle: &str) -> bool {
        self.snapshot_text().contains(needle)
    }

    /// Computes a compact line-by-line diff between two screen snapshots, returning `None` if identical.
    #[must_use]
    pub fn diff_snapshots(before: &str, after: &str) -> Option<String> {
        if before == after {
            return None;
        }
        let mut out = String::new();
        let a_lines: Vec<&str> = before.lines().collect();
        let b_lines: Vec<&str> = after.lines().collect();
        let max_len = a_lines.len().max(b_lines.len());
        for i in 0..max_len {
            let a = a_lines.get(i).copied().unwrap_or("");
            let b = b_lines.get(i).copied().unwrap_or("");
            if a != b {
                let _ = write!(out, "row {i:02}:\n- {a}\n+ {b}\n");
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Instant;

    use f9_contracts::{CommandId, CommandScope, MouseButton, PanelEntry};

    use super::*;
    use crate::dialog::{Dialog, DialogKind, DialogOutcome};
    use crate::menu::{MenuBar, MenuItem, PopupMenu, TopMenuSection};
    use crate::overlays::StatusDialogView;
    use crate::panels::PanelViewMode;
    use crate::shell::ActiveOverlay;
    use crate::widgets::{Button, ListBox, RowText, TextInput};
    use crate::widgets::{WidgetId, WidgetKind};

    fn sample_commands() -> Vec<CommandDescriptor> {
        vec![
            CommandDescriptor {
                id: CommandId("core.command_palette"),
                title: "Command Palette",
                category: "Core",
                shortcut: Some("F1"),
                scope: CommandScope::Global,
            },
            CommandDescriptor {
                id: CommandId("panel.copy"),
                title: "Copy Files",
                category: "Files",
                shortcut: Some("F5"),
                scope: CommandScope::Panels,
            },
            CommandDescriptor {
                id: CommandId("panel.find_file"),
                title: "Find Files",
                category: "Panels",
                shortcut: Some("Alt+F7"),
                scope: CommandScope::Panels,
            },
            CommandDescriptor {
                id: CommandId("core.settings"),
                title: "Open Settings",
                category: "Core",
                shortcut: Some("Cmd+,"),
                scope: CommandScope::Global,
            },
        ]
    }

    #[test]
    fn scripted_ui_flow_completes_under_50ms() {
        let start = Instant::now();
        let mut driver = TestDriver::new(100, 30, ThemePalette::nu8_default(), sample_commands());

        let base_snapshot = driver.snapshot_text();
        assert!(base_snapshot.contains("/workspace"));

        // 1. Open Command Palette (F1), filter for "Find", and execute.
        driver.send_key(KeyCode::Function(1));
        assert!(driver.shell.command_palette.open);
        assert!(driver.contains_text("Help \u{2014} File panels (4/4)"));
        assert!(driver.contains_text("Type to filter commands or hotkeys…"));
        driver.type_text("f5 copy");
        assert!(driver.contains_text("File panels (1/4)"));
        driver.send_key(KeyCode::Escape);
        driver.send_key(KeyCode::Function(1));
        driver.type_text("zzz");
        assert!(driver.contains_text("(No matching commands)"));
        driver.send_key(KeyCode::Escape);
        driver.send_key(KeyCode::Function(1));
        // A click outside closes it.
        driver.shell.handle_input(&InputEvent::MouseDown {
            col: 0,
            row: 0,
            button: MouseButton::Left,
            modifiers: Modifiers::NONE,
        });
        assert!(!driver.shell.command_palette.open);
        driver.send_key(KeyCode::Function(1));
        driver.type_text("alt find");
        let palette_evt = driver.send_key(KeyCode::Enter);
        assert_eq!(
            palette_evt,
            ShellEvent::ExecuteCommand(CommandId("panel.find_file"))
        );
        assert!(!driver.shell.command_palette.open);

        // 2. Standalone Option tap opens F9 MenuBar; navigate to Files -> Open With -> Hex Editor.
        driver.send_key(KeyCode::StandaloneOptionTap);
        assert!(driver.shell.menu_bar.active);
        assert!(driver.contains_text("Left"));
        for section in &driver.shell.menu_bar.sections {
            let mut keys: Vec<_> = section
                .menu
                .items
                .iter()
                .filter(|item| **item != MenuItem::Separator)
                .map(|item| item.hotkey().expect("menu hotkey"))
                .collect();
            let entries = keys.len();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), entries, "{}", section.label);
        }
        driver.send_key(KeyCode::Right); // Switch to Files menu
        assert!(driver.contains_text("Rename or Move"));
        driver.send_key(KeyCode::Char('o'));
        assert!(driver.contains_text("Hex Editor"));
        driver.send_key(KeyCode::Down); // Hex Editor
        let menu_evt = driver.send_key(KeyCode::Enter);
        assert_eq!(
            menu_evt,
            ShellEvent::ExecuteCommand(CommandId("doc.hex_view"))
        );
        assert!(!driver.shell.menu_bar.active);

        // 3. F5 asks for the Copy dialog; fill its TextInput (including IME UTF-8 text),
        //    pick a ComboBox option, toggle a Checkbox, and accept.
        assert_eq!(
            driver.send_key(KeyCode::Function(5)),
            ShellEvent::ExecuteCommand(CommandId("panel.copy"))
        );
        driver
            .shell
            .dialog_host
            .push(crate::TuiShell::sample_copy_dialog());
        driver.shell.render();
        assert!(driver.contains_text("Copy selected items to:"));
        driver.shell.set_ime_preedit(Some("かな".to_owned()));
        assert!(driver.contains_text("かな"));
        driver.type_text("dest_日本語");
        driver.send_key(KeyCode::Tab); // Existing files
        driver.send_key(KeyCode::Char(' ')); // Expand combo
        driver.send_key(KeyCode::Down); // Overwrite
        driver.send_key(KeyCode::Enter); // Collapse combo
        driver.send_key(KeyCode::Tab); // Read-only confirmation
        driver.send_key(KeyCode::Char(' ')); // Toggle unchecked
        let dlg_evt = driver.send_key(KeyCode::Enter); // Default Copy button
        match dlg_evt {
            ShellEvent::DialogClosed {
                kind,
                outcome,
                values,
                ..
            } => {
                assert_eq!(kind, crate::DialogKind::Copy);
                assert_eq!(outcome, DialogOutcome::Accepted(WidgetId("ok")));
                assert!(
                    values
                        .iter()
                        .any(|(id, v)| *id == WidgetId("dest") && v.ends_with("dest_日本語"))
                );
                assert!(
                    values
                        .iter()
                        .any(|(id, v)| *id == WidgetId("existing") && v == "Overwrite")
                );
                assert!(
                    values
                        .iter()
                        .any(|(id, v)| *id == WidgetId("confirm_ro") && v == "Unchecked")
                );
            }
            other => panic!("unexpected dialog event: {other:?}"),
        }

        // 4. Surface >2s StatusDialog overlay and cancel via Esc.
        let mut status = StatusDialogView::new(99, "Deep Search", "Scanning directory tree...");
        status.elapsed_ms = 2400;
        driver.shell.overlay = ActiveOverlay::Status(status);
        driver.shell.render();
        assert!(driver.contains_text("Deep Search"));
        assert!(driver.contains_text("Cancel"));
        let status_snapshot = driver.snapshot_text();
        assert!(TestDriver::diff_snapshots(&base_snapshot, &status_snapshot).is_some());

        let cancel_evt = driver.send_key(KeyCode::Escape);
        assert_eq!(cancel_evt, ShellEvent::CancelOverlayTask(99));
        assert_eq!(driver.shell.overlay, ActiveOverlay::None);

        let elapsed = start.elapsed();
        assert!(
            elapsed.as_millis() < 50,
            "Scripted UI flow took {elapsed:?}, expected <50ms",
        );
    }

    #[test]
    fn dialog_list_navigation_respects_focus_and_visible_rows() {
        let rows: Vec<_> = (0..30).map(|row| format!("Row {row}")).collect();
        let mut driver = TestDriver::new(100, 30, ThemePalette::nu8_default(), sample_commands());
        let mut dialog = Dialog::new("Preview", 64, 16);
        dialog.add_widget(
            WidgetId("pattern"),
            Rect::new(2, 2, 58, 1),
            WidgetKind::TextInput(TextInput::new("[N]")),
        );
        dialog.add_widget(
            WidgetId("preview"),
            Rect::new(2, 4, 58, 6),
            WidgetKind::ListBox(ListBox::new(rows.clone())),
        );
        driver.shell.dialog_host.push(dialog);
        driver.send_key(KeyCode::PageDown);
        driver.send_key(KeyCode::Home);
        let dialog = driver.shell.dialog_host.top_mut().unwrap();
        assert_eq!(dialog.focused_text_input_mut().unwrap().cursor, 0);
        assert_eq!(
            dialog.widgets[dialog.focused_index.unwrap()].id,
            WidgetId("pattern")
        );
        assert!(matches!(
            &dialog.widget(WidgetId("preview")).unwrap().kind,
            WidgetKind::ListBox(list) if list.selected == 6
        ));
        driver.send_key(KeyCode::Escape);

        driver
            .shell
            .dialog_host
            .push(TuiShell::find_file_dialog("*", false));
        driver.send_key(KeyCode::PageDown);
        let dialog = driver.shell.dialog_host.top_mut().unwrap();
        assert_eq!(
            dialog.widgets[dialog.focused_index.unwrap()].id,
            WidgetId("ok")
        );
        dialog.focused_index = dialog
            .widgets
            .iter()
            .position(|widget| widget.id == WidgetId("search_area"));
        driver.send_key(KeyCode::Function(4));
        for (code, expected) in [
            (KeyCode::PageDown, None),
            (KeyCode::PageUp, Some(0)),
            (KeyCode::End, None),
            (KeyCode::Home, Some(0)),
            (KeyCode::Right, Some(1)),
            (KeyCode::Left, Some(0)),
        ] {
            driver.send_key(code);
            let dialog = driver.shell.dialog_host.top().unwrap();
            let WidgetKind::ComboBox(combo) = &dialog.widget(WidgetId("search_area")).unwrap().kind
            else {
                panic!("expected a Search Area combo box");
            };
            assert!(combo.expanded);
            assert_eq!(combo.selected, expected.unwrap_or(combo.items.len() - 1));
        }
        driver.send_key(KeyCode::Tab);
        let dialog = driver.shell.dialog_host.top().unwrap();
        assert!(matches!(
            &dialog.widget(WidgetId("search_area")).unwrap().kind,
            WidgetKind::ComboBox(combo) if !combo.expanded
        ));
        driver.send_key(KeyCode::Escape);

        let mut dialog = TuiShell::history_dialog(DialogKind::FolderHistory, "History", rows, "");
        let clipped_bounds = Rect::new(0, 0, 100, 8);
        for (code, expected) in [
            (KeyCode::Right, 1),
            (KeyCode::Left, 0),
            (KeyCode::Tab, 0),
            (KeyCode::PageDown, 6),
            (KeyCode::End, 29),
            (KeyCode::Home, 0),
        ] {
            let event = InputEvent::Key {
                code,
                modifiers: Modifiers::NONE,
            };
            assert_eq!(
                dialog.handle_input(&event, clipped_bounds),
                DialogOutcome::Running
            );
            assert!(matches!(
                &dialog.widget(WidgetId("items")).unwrap().kind,
                WidgetKind::ListBox(list) if list.selected == expected
            ));
        }
        let wheel = InputEvent::Scroll {
            col: 10,
            row: 3,
            delta_y: -2,
        };
        assert_eq!(
            dialog.handle_input(&wheel, clipped_bounds),
            DialogOutcome::Running
        );
        let frame = dialog.frame_rect(clipped_bounds);
        let click = |col, row| InputEvent::MouseDown {
            col,
            row,
            button: MouseButton::Left,
            modifiers: Modifiers::NONE,
        };
        assert_eq!(
            dialog.handle_input(&click(frame.x + 2, frame.y + 1), clipped_bounds),
            DialogOutcome::Accepted(WidgetId("items"))
        );
        assert_eq!(
            dialog.handle_input(&click(0, 0), clipped_bounds),
            DialogOutcome::Cancelled
        );

        let empty = TuiShell::history_dialog(DialogKind::CommandHistory, "History", Vec::new(), "");
        assert_eq!(empty.focused_index, None);
        let path = RowText::Path {
            home: "/Users/me".into(),
        };
        assert_eq!(path.fit("/Users/me/Projects/f9/crates", 12), "…s/f9/crates");
        assert_eq!(
            RowText::Command.fit("cargo build\n--release", 12),
            "cargo build…"
        );

        let mut rows: Vec<_> = (0..30).map(|row| format!("Row {row}")).collect();
        rows[5] = "&q Quick".to_owned();
        rows[12] = "R&&D wide row".repeat(4);
        let mut menu = TuiShell::change_location_dialog(rows, BTreeSet::from([0, 3]), 95);
        let screen = Rect::new(0, 0, 100, 30);
        assert_eq!(menu.width, 48 + 4);
        assert_eq!(menu.frame_rect(screen).x, 100 - menu.outer_width());
        menu.anchor_x = Some(5);
        assert_eq!(menu.frame_rect(screen).x, 5);
        for (code, expected) in [
            (KeyCode::Up, 1),
            (KeyCode::Down, 2),
            (KeyCode::Down, 4),
            (KeyCode::Up, 2),
            (KeyCode::Home, 1),
            (KeyCode::End, 29),
        ] {
            let event = InputEvent::Key {
                code,
                modifiers: Modifiers::NONE,
            };
            assert_eq!(
                menu.handle_input(&event, clipped_bounds),
                DialogOutcome::Running
            );
            assert!(matches!(
                &menu.widget(WidgetId("items")).unwrap().kind,
                WidgetKind::ListBox(list) if list.selected == expected
            ));
        }
        for (code, expected) in [(KeyCode::Char('Q'), 5), (KeyCode::Enter, 5)] {
            let event = InputEvent::Key {
                code,
                modifiers: Modifiers::NONE,
            };
            assert_eq!(
                menu.handle_input(&event, clipped_bounds),
                DialogOutcome::Accepted(WidgetId("items"))
            );
            assert!(matches!(
                &menu.widget(WidgetId("items")).unwrap().kind,
                WidgetKind::ListBox(list) if list.selected == expected
            ));
        }

        let user_menu = TuiShell::user_menu_dialog(vec!["&g Git".to_owned()]);
        let screens = TuiShell::screens_dialog(vec!["Panels".to_owned()]);
        let mut nu8 = ThemePalette::nu8_default();
        for style in [
            f9_contracts::ChromeStyle::F9,
            f9_contracts::ChromeStyle::Nu8,
            f9_contracts::ChromeStyle::Classic,
        ] {
            nu8.chrome.style = style;
            let classic = style == f9_contracts::ChromeStyle::Classic;
            let beads = style == f9_contracts::ChromeStyle::F9;
            let location = vec![
                ("(Ctrl+N) Bookmarks", "bookmarks"),
                ("(Del) Eject", "eject"),
                ("(Esc) Close", "cancel"),
            ];
            let folders = vec![
                ("(Ctrl+Enter) Copy", "command_line"),
                ("(Shift+Enter) Keep", "no_record"),
                ("(Ctrl+Shift+Enter) Opposite", "opposite"),
                ("(Esc) Close", "cancel"),
            ];
            let close = vec![("(Esc) Close", "cancel")];
            for (menu, buttons, cols, labels, padding) in [
                (&user_menu, &close, 100, 1, 3),
                (&screens, &close, 100, 1, 3),
                (&empty, &close, 100, 1, 3),
                (&menu, &location, 100, 3, 3),
                (&menu, &location, 44, 2, 2),
                (&menu, &location, 40, if beads { 2 } else { 1 }, 3),
                (&dialog, &folders, 100, 4, 2),
                (&dialog, &folders, 80, if beads { 4 } else { 3 }, 2),
                (&dialog, &folders, 60, 2, 3),
            ] {
                let mut menu = menu.clone();
                let screen = Rect::new(0, 0, cols, 12);
                let mut grid = f9_contracts::CellGrid::new(cols, 12);
                menu.render(&mut grid, screen, &crate::chrome::ChromePainter::new(&nu8));
                let frame = menu.frame_rect(screen);
                let row = frame.bottom() - 1;
                let line: Vec<char> = extract_plain_text(&grid, Rect::new(0, row, cols, 1))
                    .chars()
                    .collect();
                assert_eq!(menu.widgets[0].rect.width, menu.outer_width() - 2);
                for (index, (label, id)) in buttons.iter().enumerate() {
                    let label: Vec<char> = if classic {
                        label.chars().collect()
                    } else if beads {
                        let label = label.replace('(', " ").replace(')', "");
                        format!("{label} ").chars().collect()
                    } else {
                        label.replace(['(', ')'], " ").chars().collect()
                    };
                    let col = line.windows(label.len()).position(|text| text == label);
                    assert_eq!(col.is_some(), index < labels, "{style:?} {cols} {id}");
                    let Some(col) = col else { continue };
                    let cell = grid.cells()[usize::from(row) * usize::from(cols) + col];
                    let keycap = cell.flags & f9_contracts::cell_flags::KEYCAP != 0;
                    assert_eq!(keycap, !classic && !beads);
                    if beads {
                        let start = f9_contracts::cell_flags::F9_SURFACE_START;
                        assert_ne!(cell.flags & start, 0);
                        assert_eq!(cell.fg, nu8.menu_box.fg);
                        let end = col + label.len();
                        assert!([line[col - 1], line[end]].iter().all(|&ch| ch == '═'));
                    }
                    for col in [col, col + label.len() - 1] {
                        let col = u16::try_from(col).unwrap();
                        let expected = if *id == "cancel" {
                            DialogOutcome::Cancelled
                        } else {
                            DialogOutcome::Accepted(WidgetId(id))
                        };
                        assert_eq!(
                            menu.clone().handle_input(&click(col, row), screen),
                            expected
                        );
                    }
                }
                assert!(matches!(line[usize::from(frame.x)], '╚' | '╰'), "{line:?}");
                assert_eq!(
                    menu.clone().handle_input(&click(frame.x, row), screen),
                    DialogOutcome::Running
                );
                let start = line.iter().position(|ch| !matches!(ch, ' ' | '╚' | '═'));
                if beads {
                    let end: String = line[..usize::from(frame.right())].iter().collect();
                    let corner = if cols == 80 {
                        " ═╝"
                    } else {
                        " ═══╝"
                    };
                    assert!(end.ends_with(corner), "{end}");
                }
                let padding = if beads { 0 } else { padding };
                let beside = line[start.unwrap() - usize::from(!classic) - padding - 1];
                assert_eq!(beside == '═', !classic, "{line:?}");
                let shadow = f9_contracts::CustomGlyph::ButtonShadowBottom as u32;
                assert!(grid.cells().iter().all(|cell| cell.codepoint != shadow));
            }
        }

        let long = format!(
            "Cannot open folder: {} {}",
            "x".repeat(150),
            "word ".repeat(200)
        );
        for (message, expected) in [
            ("Already exists", vec!["Already exists"]),
            (long.as_str(), Vec::new()),
        ] {
            let dialog = TuiShell::error_dialog("Error", message);
            let lines: Vec<&str> = dialog
                .widgets
                .iter()
                .filter_map(|widget| match &widget.kind {
                    WidgetKind::Label(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert!(dialog.warning_style && dialog.widget(WidgetId("ok")).is_some());
            assert!(
                lines.iter().all(|line| line.chars().count() <= 64),
                "{lines:?}"
            );
            if expected.is_empty() {
                assert_eq!(lines.len(), 8);
                assert!(
                    lines[0].ends_with(':') && lines[7].ends_with('…'),
                    "{lines:?}"
                );
            } else {
                assert_eq!(lines, expected);
            }
        }

        let palette = ThemePalette::nu8_default();
        for (kind, red) in [
            (crate::dialog::DialogKind::Delete, true),
            (crate::dialog::DialogKind::Quit, false),
        ] {
            let mut dialog = TuiShell::delete_confirm_dialog(kind, "T", "?", "&OK");
            let mut grid = f9_contracts::CellGrid::new(80, 25);
            let container = Rect::new(0, 0, 80, 25);
            dialog.render(
                &mut grid,
                container,
                &crate::chrome::ChromePainter::new(&palette),
            );
            let used = |color| grid.cells().iter().any(|cell| cell.bg == color);
            assert_eq!(used(palette.warn_box.bg), red);
            assert_eq!(used(palette.dialog_box.bg), !red);
        }
        let name = format!("{}end.txt", "long ".repeat(12));
        let links = f9_contracts::LinkCapabilities::all_local();
        for mut dialog in [
            TuiShell::open_with_dialog(&name, Vec::new()),
            TuiShell::create_link_dialog(&name, "l", links),
        ] {
            let mut grid = f9_contracts::CellGrid::new(80, 25);
            let container = Rect::new(0, 0, 80, 25);
            let painter = crate::chrome::ChromePainter::new(&palette);
            dialog.render(&mut grid, container, &painter);
            assert!(extract_plain_text(&grid, container).contains("end.txt"));
        }

        let screen = Rect::new(0, 0, 80, 25);
        let conflict =
            || crate::transfer::conflict_dialog("/tmp/a", "old", "new", "a (2)", true, true);
        for (mut dialog, hints) in [
            (
                TuiShell::terminate_confirm_dialog("?"),
                vec![
                    (
                        " Enter  Kill (SIGTERM)",
                        DialogOutcome::Accepted(WidgetId("ok")),
                    ),
                    ("Force Kill", DialogOutcome::Accepted(WidgetId("force"))),
                    (" Esc  Cancel", DialogOutcome::Cancelled),
                ],
            ),
            (
                conflict(),
                vec![
                    ("Overwrite", DialogOutcome::Accepted(WidgetId("overwrite"))),
                    (" Enter  Skip", DialogOutcome::Accepted(WidgetId("skip"))),
                    ("Resume", DialogOutcome::Accepted(WidgetId("resume"))),
                    (" Esc  Cancel", DialogOutcome::Cancelled),
                ],
            ),
        ] {
            let painter = crate::chrome::ChromePainter::new(&palette);
            let mut grid = f9_contracts::CellGrid::new(80, 25);
            dialog.render(&mut grid, screen, &painter);
            let lines: Vec<Vec<char>> = extract_plain_text(&grid, screen)
                .lines()
                .map(|line| line.chars().collect())
                .collect();
            let frame = dialog.frame_rect(screen);
            for row in frame.y + 1..frame.bottom() - 1 {
                let border = lines[usize::from(row)][usize::from(frame.right() - 1)];
                assert!(matches!(border, '║' | '╢'), "{border}");
            }
            let buttons: Vec<_> = (0..dialog.widgets.len())
                .filter(|&index| matches!(dialog.widgets[index].kind, WidgetKind::Button(_)))
                .map(|index| dialog.placed_rect(index, dialog.outer_width() - 2))
                .collect();
            for pair in buttons.windows(2) {
                let [(left, compact), (right, _)] = [pair[0], pair[1]];
                assert!(!compact);
                assert!(left.y + 1 < right.y || left.right() < right.x);
            }
            for (hint, expected) in hints {
                let hint: Vec<char> = hint.chars().collect();
                let (row, col) = lines
                    .iter()
                    .enumerate()
                    .find_map(|(row, line)| {
                        let col = line.windows(hint.len()).position(|text| text == hint)?;
                        Some((row, col))
                    })
                    .unwrap_or_else(|| panic!("{hint:?} is drawn"));
                let cells = &grid.cells()[row * usize::from(grid.cols()) + col..][..hint.len()];
                let keycap: Vec<_> = cells
                    .iter()
                    .take_while(|cell| cell.flags & f9_contracts::cell_flags::KEYCAP != 0)
                    .collect();
                let key: String = hint[..keycap.len()].iter().collect();
                assert_eq!(key.is_empty(), hint[0] != ' ');
                if !key.is_empty() {
                    assert!(matches!(key.as_str(), " Enter " | " Esc "), "{key:?}");
                    let solid = keycap[0].bg != cells[keycap.len()].bg;
                    assert_eq!(solid, key == " Enter ");
                }
                for col in [col, col + hint.len() - 1] {
                    let click = InputEvent::MouseDown {
                        col: u16::try_from(col).unwrap(),
                        row: u16::try_from(row).unwrap(),
                        button: f9_contracts::MouseButton::Left,
                        modifiers: Modifiers::NONE,
                    };
                    assert_eq!(dialog.clone().handle_input(&click, screen), expected);
                }
            }
            dialog.focused_index = dialog
                .widgets
                .iter()
                .position(|widget| widget.id == WidgetId("cancel"));
            let mut grid = f9_contracts::CellGrid::new(80, 25);
            dialog.render(&mut grid, screen, &painter);
            assert!(!extract_plain_text(&grid, screen).contains("Enter"));

            let mut classic = palette.clone();
            classic.chrome.style = f9_contracts::ChromeStyle::Classic;
            dialog.render(
                &mut grid,
                screen,
                &crate::chrome::ChromePainter::new(&classic),
            );
            let text = extract_plain_text(&grid, screen);
            assert!(text.contains("(Esc) Cancel") && !text.contains("Enter"));
            dialog.focused_index = None;
            dialog.render(
                &mut grid,
                screen,
                &crate::chrome::ChromePainter::new(&classic),
            );
            assert!(extract_plain_text(&grid, screen).contains("[Enter] "));
        }

        let window = Rect::new(0, 0, 60, 16);
        let mut dialog = TuiShell::sample_copy_dialog();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..dialog.widgets.len() {
            let mut grid = f9_contracts::CellGrid::new(60, 16);
            let painter = crate::chrome::ChromePainter::new(&palette);
            dialog.render(&mut grid, window, &painter);
            let text = extract_plain_text(&grid, window);
            assert!(text.contains("Cancel"), "{text}");
            assert!(text.contains(['▲', '▼']), "{text}");
            for word in ["Copy selected items to", "With symlinks", "Use filter"] {
                if text.contains(word) {
                    seen.insert(word);
                }
            }
            dialog.move_focus(true);
        }
        assert_eq!(seen.len(), 3, "{seen:?}");

        let mut dialog = Dialog::new("Buttons", 60, 9);
        let mut disabled = Button::new("Off");
        disabled.disabled = true;
        for (id, x, y, kind) in [
            ("name", 2, 1, WidgetKind::TextInput(TextInput::new("ab"))),
            ("below", 2, 4, WidgetKind::Button(Button::new("Below"))),
            ("second", 32, 3, WidgetKind::Button(Button::new("Second"))),
            ("off", 17, 3, WidgetKind::Button(disabled)),
            ("first", 2, 3, WidgetKind::Button(Button::new("First"))),
        ] {
            dialog.add_widget(WidgetId(id), Rect::new(x, y, 12, 1), kind);
        }
        for (code, expected) in [
            (KeyCode::Right, "name"),
            (KeyCode::Left, "name"),
            (KeyCode::Tab, "below"),
            (KeyCode::Right, "first"),
            (KeyCode::Right, "second"),
            (KeyCode::Right, "below"),
            (KeyCode::Left, "second"),
            (KeyCode::Left, "first"),
            (KeyCode::Left, "below"),
            (KeyCode::Left, "second"),
        ] {
            let event = InputEvent::Key {
                code,
                modifiers: Modifiers::NONE,
            };
            let outcome = dialog.handle_input(&event, Rect::new(0, 0, 80, 25));
            assert_eq!(outcome, DialogOutcome::Running);
            let focused = dialog.widgets[dialog.focused_index.unwrap()].id;
            assert_eq!(focused, WidgetId(expected), "{code:?}");
        }
        let enter = InputEvent::Key {
            code: KeyCode::Enter,
            modifiers: Modifiers::NONE,
        };
        assert_eq!(
            dialog.handle_input(&enter, Rect::new(0, 0, 80, 25)),
            DialogOutcome::Accepted(WidgetId("second"))
        );
    }

    #[test]
    fn horizontal_panel_arrows_page_single_columns_and_respect_command_input() {
        let mut driver = TestDriver::new(100, 30, ThemePalette::nu8_default(), sample_commands());
        let entries = (0..100)
            .map(|index| PanelEntry {
                name: format!("File {index:03}").into(),
                ..PanelEntry::default()
            })
            .collect();
        driver.shell.panels[0].set_entries("Files", entries);
        driver.send_key(KeyCode::PageDown);
        let rows_per_page = driver.shell.panels[0].cursor;
        assert!(rows_per_page > 1);
        driver.send_key(KeyCode::Home);
        driver.send_key(KeyCode::Down);
        driver.send_key(KeyCode::Right);
        assert_eq!(driver.shell.panels[0].cursor, rows_per_page + 1);
        assert_eq!(driver.shell.panels[0].scroll_top, rows_per_page);
        driver.send_key(KeyCode::Left);
        assert_eq!(driver.shell.panels[0].cursor, 1);
        assert_eq!(driver.shell.panels[0].scroll_top, 0);

        driver.shell.panels[0].view_mode = PanelViewMode::Brief;
        driver.send_key(KeyCode::Right);
        assert_eq!(driver.shell.panels[0].cursor, rows_per_page + 1);
        assert_eq!(driver.shell.panels[0].scroll_top, 0);

        driver.type_text("ls");
        driver.send_key(KeyCode::Left);
        assert_eq!(driver.shell.command_line.cursor, 1);
        assert_eq!(driver.shell.panels[0].cursor, rows_per_page + 1);
        driver.send_key(KeyCode::Right);
        assert_eq!(driver.shell.command_line.cursor, 2);
        assert_eq!(driver.shell.panels[0].cursor, rows_per_page + 1);
    }

    #[test]
    fn popup_and_palette_navigate_by_boundaries_and_rendered_height() {
        let commands = sample_commands().repeat(10);
        let mut driver = TestDriver::new(100, 14, ThemePalette::nu8_default(), commands);
        driver.send_key(KeyCode::Function(1));
        for (code, expected) in [
            (KeyCode::PageDown, 8),
            (KeyCode::PageUp, 0),
            (KeyCode::End, 39),
            (KeyCode::Home, 0),
        ] {
            driver.send_key(code);
            assert_eq!(driver.shell.command_palette.selected, expected);
        }
        driver.type_text("Find");
        driver.send_key(KeyCode::Home);
        assert_eq!(driver.shell.command_palette.filter.cursor, 0);
        driver.send_key_with(
            KeyCode::End,
            Modifiers {
                control: true,
                ..Modifiers::NONE
            },
        );
        assert_eq!(driver.shell.command_palette.selected, 9);
        assert_eq!(driver.shell.command_palette.filter.cursor, 0);

        let mut theme = ThemePalette::nu8_default();
        for (style, close) in [
            (f9_contracts::ChromeStyle::F9, "═ Esc Close ═"),
            (f9_contracts::ChromeStyle::Nu8, "═    Esc  Close   ═"),
            (f9_contracts::ChromeStyle::Classic, "═    (Esc) Close    ═"),
        ] {
            theme.chrome.style = style;
            let mut palette = driver.shell.command_palette.clone();
            let screen = Rect::new(0, 0, 100, 14);
            let mut grid = f9_contracts::CellGrid::new(100, 14);
            palette.render(
                &mut grid,
                screen,
                &crate::chrome::ChromePainter::new(&theme),
            );
            let row: Vec<char> = extract_plain_text(&grid, Rect::new(0, 12, 100, 1))
                .chars()
                .collect();
            let close: Vec<char> = close.chars().collect();
            let col = row.windows(close.len()).position(|text| text == close);
            let col = col.unwrap_or_else(|| panic!("{style:?}: {row:?}"));
            for (col, open) in [(col, true), (col + close.len() / 2, false)] {
                let click = InputEvent::MouseDown {
                    col: u16::try_from(col).unwrap(),
                    row: 12,
                    button: f9_contracts::MouseButton::Left,
                    modifiers: Modifiers::NONE,
                };
                palette.handle_input_in(&click, screen);
                assert_eq!(palette.open, open);
            }
        }
        driver.send_key(KeyCode::Escape);

        let items: Vec<_> = (0..30)
            .map(|row| match row {
                10 | 29 => MenuItem::Separator,
                0 | 11 => MenuItem::Action {
                    label: "Disabled".into(),
                    shortcut: None,
                    command: CommandId("example"),
                    disabled: true,
                },
                _ => MenuItem::action(format!("Item {row}"), None, CommandId("example")),
            })
            .collect();
        driver.shell.menu_bar = MenuBar::new(vec![TopMenuSection {
            label: "Files".into(),
            menu: PopupMenu::new(None, vec![MenuItem::submenu("Options", items)]),
        }]);
        driver.send_key(KeyCode::Function(9));
        driver.send_key(KeyCode::Right);
        for (code, expected) in [
            (KeyCode::PageDown, 12),
            (KeyCode::PageUp, 2),
            (KeyCode::End, 28),
            (KeyCode::Home, 1),
        ] {
            driver.send_key(code);
            let menu = driver.shell.menu_bar.sections[0]
                .menu
                .open_submenu
                .as_ref()
                .unwrap();
            assert_eq!(menu.selected, expected);
        }
    }

    #[test]
    fn quick_edit_translates_pua_chrome_for_clipboard_copy() {
        let driver = TestDriver::new(80, 24, ThemePalette::classic_default(), sample_commands());
        let top_left_copy = driver.shell.quick_edit_copy(Rect::new(0, 0, 40, 2));
        // PUA OuterTopLeft (U+E000) translates to standard Unicode '╔' on clipboard.
        assert!(top_left_copy.starts_with('╔'));
        assert!(
            !top_left_copy
                .chars()
                .any(|c| ((c as u32) & !0xFF) == 0xE000)
        );
    }
}
