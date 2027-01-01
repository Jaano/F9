use std::collections::BTreeSet;

use super::*;
use crate::panels::{FolderLocation, LocationContext, PanelSlot};
use f9_contracts::{KeyCode, Modifiers, MouseButton, RgbColor};
use f9_core::LocationItem;
use f9_mod_doc::RopeDocument;
use f9_mod_openwith::OpenWithProvider;
use f9_mod_terminal::TerminalSession;
use f9_platform::{UF_HIDDEN_FLAG, lstat_meta, set_bsd_flags};
use f9_tui::{DiffViewAction, WidgetKind};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

impl F9Runtime {
    fn slot(&self, side: PanelSide) -> &PanelSlot {
        self.panels.slot(side)
    }

    fn panel_dir_string(&self, side: PanelSide) -> String {
        self.panels.panel_dir_string(&self.cx, side)
    }

    fn active_dir_path(&self) -> PathBuf {
        self.panels.active_dir_path(&self.cx)
    }

    fn focus_panel_entry(&mut self, side: PanelSide, name: &str) {
        self.panels_do(|panels, cx| panels.focus_panel_entry(cx, side, name));
    }

    fn change_local_folder(&mut self, side: PanelSide, target: &str) {
        self.panels_do(|panels, cx| panels.change_local_folder(cx, side, target));
    }

    fn change_panel_dir(&mut self, side: PanelSide, target: &str) {
        self.panels_do(|panels, cx| panels.change_panel_dir(cx, side, target));
    }

    fn command_panel_attributes(&mut self, side: PanelSide, flags_only: bool) {
        self.panels_do(|panels, cx| panels.command_panel_attributes(cx, side, flags_only));
    }

    fn render_panel_tree(&mut self, side: PanelSide, focus: Option<&Path>) {
        self.panels_do(|panels, cx| panels.render_panel_tree(cx, side, focus));
    }

    fn open_folder_history_entry(&mut self, side: PanelSide, index: usize) {
        self.panels_do(|panels, cx| panels.open_folder_history_entry(cx, side, index));
    }

    fn handle_diff_action(&mut self, action: DiffViewAction) {
        self.docs(|documents, cx| documents.handle_diff_action(cx, action));
    }

    fn close_editor_document(&mut self) {
        self.docs(Documents::close_editor_document);
    }

    fn editor_selection(&self) -> Option<String> {
        self.documents.editor_selection(&self.cx)
    }
}

/// Makes the queued host calls as the C ABI does.
fn run_host_calls(rt: &mut F9Runtime) {
    while let Some(call) = rt.take_host_call() {
        if let Some(reply) = call.perform(rt.host().as_ref()) {
            rt.accept_host_reply(reply);
        }
    }
}

/// A host that records what the runtime asks of it.
#[derive(Debug, Default)]
struct RecordingHost {
    actions: std::sync::Mutex<Vec<UiAction>>,
    notifications: std::sync::Mutex<Vec<String>>,
    choosers: std::sync::Mutex<Vec<u64>>,
}

impl Host for RecordingHost {
    fn ui_action(&self, action: UiAction) {
        self.actions.lock().unwrap().push(action);
    }

    fn notify(&self, title: &str, body: &str) {
        self.notifications
            .lock()
            .unwrap()
            .push(format!("{title}|{body}"));
    }

    fn choose_application(&self, request: u64) -> bool {
        self.choosers.lock().unwrap().push(request);
        true
    }
}

fn record_host(rt: &mut F9Runtime) -> Arc<RecordingHost> {
    let host = Arc::new(RecordingHost::default());
    rt.cx.host = Arc::clone(&host) as Arc<dyn Host>;
    host
}

/// Hides a running job, reopens it from Screens, and stops it through the confirmation.
fn check_background_and_abort(rt: &mut F9Runtime) {
    let press = |rt: &mut F9Runtime, code| {
        rt.handle_input(&InputEvent::Key {
            code,
            modifiers: Modifiers::NONE,
        });
        rt.step_frame();
    };
    let progress = |rt: &F9Runtime| matches!(rt.cx.shell.overlay(), ActiveOverlay::Transfer(_));
    let title = |rt: &F9Runtime| {
        rt.cx
            .shell
            .dialogs()
            .top()
            .map(|dialog| dialog.title.clone())
    };
    rt.cx.waits.job = Duration::ZERO;
    let shared = SharedJob::new("Copy", "from".into(), "to".into());
    assert!(rt.start_job(shared, |job| {
        while !job.is_cancelled() {
            std::thread::sleep(Duration::from_millis(2));
        }
        jobs::JobOutcome::Done(0)
    }));
    assert!(progress(rt));

    press(rt, KeyCode::Escape);
    assert_eq!(title(rt).as_deref(), Some("Abort"));
    let paused = |rt: &F9Runtime| {
        let job = rt.jobs.current().expect("job");
        job.paused.load(Ordering::Relaxed)
    };
    assert!(paused(rt) && !progress(rt));
    press(rt, KeyCode::Escape);
    assert!(!paused(rt) && progress(rt));

    press(rt, KeyCode::Char('b'));
    assert!(!progress(rt) && rt.jobs.is_running());
    press(rt, KeyCode::Function(12));
    press(rt, KeyCode::End);
    press(rt, KeyCode::Enter);
    assert!(progress(rt));

    press(rt, KeyCode::Escape);
    press(rt, KeyCode::Enter);
    let deadline = Instant::now() + Duration::from_secs(3);
    while rt.jobs.is_running() && Instant::now() < deadline {
        rt.step_frame();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!rt.jobs.is_running() && !progress(rt));
    rt.cx.waits = Waits::PATIENT;
}

/// Following links copies their contents and ends at a loop; a move takes only the link.
fn check_followed_links(rt: &mut F9Runtime, scratch: &std::path::Path) {
    let target = scratch.join("target");
    let from = scratch.join("from");
    fs::create_dir_all(&target).unwrap();
    fs::create_dir_all(&from).unwrap();
    fs::write(target.join("kept.txt"), b"kept").unwrap();
    std::os::unix::fs::symlink(&target, from.join("link")).unwrap();
    std::os::unix::fs::symlink(&target, target.join("loop")).unwrap();
    rt.panels.close_virtual(PanelSide::Left);
    rt.change_local_folder(PanelSide::Left, &from.to_string_lossy());
    rt.cx.shell.set_active_panel(PanelSide::Left);
    let mut transfer = |kind, to: &str| {
        let dest = scratch.join(to).to_string_lossy().into_owned();
        rt.accept_transfer(
            kind,
            &DialogPayload::new(vec!["link".to_owned()]),
            &[
                (WidgetId("dest"), dest + "/"),
                (WidgetId("symlinks"), f9_tui::SYMLINK_CHOICES[1].to_owned()),
            ],
        );
        assert!(!rt.jobs.is_running() && !rt.cx.shell.dialogs().is_open());
    };
    transfer(DialogKind::Copy, "copied");
    assert_eq!(
        fs::read(scratch.join("copied/link/kept.txt")).unwrap(),
        b"kept"
    );
    assert!(scratch.join("copied/link/loop").is_symlink());
    transfer(DialogKind::Move, "moved");
    assert!(scratch.join("moved/link").is_symlink() && !from.join("link").is_symlink());
    assert_eq!(fs::read(target.join("kept.txt")).unwrap(), b"kept");
}

fn check_silent_server(rt: &mut F9Runtime, folder: &std::path::Path) {
    fs::create_dir_all(folder).unwrap();
    fs::write(folder.join("a.txt"), b"a").unwrap();
    fs::write(folder.join("b.txt"), b"b").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let side = PanelSide::Left;
    rt.cx.shell.set_active_panel(side);
    rt.change_local_folder(side, &folder.to_string_lossy());
    rt.cx.waits = Waits::all(Duration::ZERO);
    let title = rt.cx.shell.panel(side).title.clone();
    let key = |rt: &mut F9Runtime, code| {
        rt.handle_input(&InputEvent::Key {
            code,
            modifiers: Modifiers::NONE,
        });
    };

    let started = Instant::now();
    for scheme in ["sftp", "webdav", "ftp"] {
        let url = format!("{scheme}://user@127.0.0.1:{port}/");
        assert!(rt.open_netfs_url_in_panel(side, &url));
    }
    assert!(started.elapsed() < Duration::from_secs(1));

    key(rt, KeyCode::Home);
    key(rt, KeyCode::Down);
    assert_eq!(rt.cx.shell.panel(side).cursor, 1);
    assert_eq!(rt.cx.shell.panel(side).title, title);

    let status = |rt: &F9Runtime| matches!(rt.cx.shell.overlay(), ActiveOverlay::Status(_));
    while !status(rt) && started.elapsed() < Duration::from_secs(5) {
        rt.step_frame();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(status(rt) && started.elapsed() >= Duration::from_secs(2));

    key(rt, KeyCode::Escape);
    rt.step_frame();
    assert!(!status(rt) && !rt.slot(side).is_virtual());
    assert_eq!(rt.cx.shell.panel(side).title, title);
    key(rt, KeyCode::Down);
    assert_eq!(rt.cx.shell.panel(side).cursor, 2);
    rt.cx.waits = Waits::PATIENT;
}

fn in_process_sudo_launcher(launches: Arc<std::sync::atomic::AtomicUsize>) -> CustomSudoLauncher {
    Arc::new(move |sock_path, uid, _timeout| {
        launches.fetch_add(1, Ordering::SeqCst);
        let sock_srv = sock_path.to_path_buf();
        let me = f9_sudo_helper::own_process().expect("own audit token");
        let client = f9_sudo_helper::Client::new(uid, me);
        std::thread::spawn(move || {
            let _ = f9_sudo_helper::serve_socket_with_timeout(
                &sock_srv,
                client,
                std::time::Duration::from_secs(15),
            );
        });
        let ready = || {
            fs::symlink_metadata(sock_path)
                .is_ok_and(|socket| socket.permissions().mode() & 0o777 == 0o600)
        };
        for _ in 0..100 {
            if ready() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        ready()
    })
}

fn input_cursor_index(rt: &F9Runtime) -> Option<usize> {
    let mut positions = rt
        .cx
        .shell
        .front_grid()
        .cells()
        .iter()
        .enumerate()
        .filter(|(_, cell)| cell.flags & f9_contracts::cell_flags::INPUT_CURSOR != 0);
    let position = positions.next().map(|(index, _)| index);
    assert!(positions.next().is_none());
    position
}

#[test]
fn outside_changes_and_quitting_never_lose_edits() {
    let base = std::env::temp_dir().join(format!("f9-unsaved-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        base.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    let key =
        |rt: &mut F9Runtime, code, modifiers| rt.handle_input(&InputEvent::Key { code, modifiers });
    let option = Modifiers {
        option: true,
        ..Modifiers::NONE
    };
    let none = Modifiers::NONE;
    let text = |rt: &F9Runtime| rt.documents.rope().expect("editor buffer").text();
    let modified = |rt: &F9Runtime| rt.cx.shell.document().unwrap().modified;
    let row = Rect::new(0, 0, 100, 30);

    let shared = base.join("shared.txt");
    fs::write(&shared, "mine\n").unwrap();
    assert!(rt.open_document(&shared, DocumentMode::Editor, None));
    assert!(rt.paste_text("edit "));
    fs::write(&shared, "theirs, longer\n").unwrap();
    key(&mut rt, KeyCode::Function(2), none);
    assert!(rt.quick_edit_copy(row).contains("File Changed on Disk"));
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(fs::read(&shared).unwrap(), b"theirs, longer\n");
    assert!(modified(&rt));
    key(&mut rt, KeyCode::Function(2), none);
    key(&mut rt, KeyCode::Char('r'), option);
    assert_eq!(text(&rt), "theirs, longer\n");
    assert!(!modified(&rt));
    assert!(rt.paste_text("edit "));
    fs::write(&shared, "again\n").unwrap();
    key(&mut rt, KeyCode::Function(2), none);
    key(&mut rt, KeyCode::Char('o'), option);
    assert_eq!(fs::read(&shared).unwrap(), b"edit theirs, longer\n");
    assert!(!modified(&rt));
    key(&mut rt, KeyCode::Function(10), none);

    let locked = base.join("locked");
    fs::create_dir(&locked).unwrap();
    let (old, new) = (base.join("old.txt"), locked.join("new.txt"));
    fs::write(&old, "a\nb\n").unwrap();
    fs::write(&new, "a\nc\n").unwrap();
    let twin = locked.join("old.txt");
    fs::write(&twin, "a\nd\n").unwrap();
    assert!(rt.open_diff(&old, &twin));
    let diff = rt.cx.shell.diff().unwrap();
    assert_eq!(diff.right_title, "locked/old.txt");
    assert!(diff.left_title.ends_with("/old.txt"));
    assert!(rt.open_diff(&old, &new));
    rt.handle_diff_action(DiffViewAction::MergeLeftToRight(0));
    assert!(rt.cx.shell.diff().unwrap().right_modified);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    rt.handle_diff_action(DiffViewAction::SaveMerged);
    rt.cx.shell.render();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(rt.quick_edit_copy(row).contains("Save Failed"));
    assert!(rt.cx.shell.diff().unwrap().right_modified);
    key(&mut rt, KeyCode::Enter, none);
    fs::write(&new, "outside change\n").unwrap();
    rt.handle_diff_action(DiffViewAction::SaveMerged);
    rt.cx.shell.render();
    assert!(rt.quick_edit_copy(row).contains("File Changed on Disk"));
    key(&mut rt, KeyCode::Char('o'), option);
    assert_eq!(fs::read(&new).unwrap(), b"a\nb\n");
    assert!(!rt.cx.shell.diff().unwrap().right_modified);
    rt.handle_diff_action(DiffViewAction::Close);
    rt.cx.shell.set_diff(None);

    let title = |rt: &F9Runtime| {
        rt.cx
            .shell
            .dialogs()
            .top()
            .map(|dialog| dialog.title.clone())
    };
    assert!(rt.open_document(&shared, DocumentMode::Editor, None));
    assert!(rt.request_quit());
    assert!(rt.paste_text("kept "));
    assert!(!rt.request_quit());
    assert_eq!(title(&rt).as_deref(), Some("Quit F9"));
    key(&mut rt, KeyCode::Escape, none);
    assert!(!rt.request_quit());
    key(&mut rt, KeyCode::Char('s'), option);
    assert!(fs::read_to_string(&shared).unwrap().starts_with("kept "));
    assert!(rt.request_quit());
    rt.quit = quit::QuitState::default();
    let saved_text = fs::read(&shared).unwrap();
    assert!(rt.paste_text("lost "));
    assert!(!rt.request_quit());
    key(&mut rt, KeyCode::Char('d'), option);
    assert!(rt.request_quit());
    assert_eq!(fs::read(&shared).unwrap(), saved_text);
    rt.quit = quit::QuitState::default();
    rt.close_editor_document();

    assert!(rt.open_diff(&old, &new));
    fs::write(&new, "a\nc\n").unwrap();
    assert!(rt.open_diff(&old, &new));
    rt.handle_diff_action(DiffViewAction::MergeLeftToRight(0));
    assert!(!rt.request_quit());
    key(&mut rt, KeyCode::Char('s'), option);
    assert_eq!(fs::read(&new).unwrap(), b"a\nb\n");
    assert!(rt.request_quit());
    rt.quit = quit::QuitState::default();
    rt.handle_diff_action(DiffViewAction::Close);
    rt.cx.shell.set_diff(None);

    rt.cx.waits.job = Duration::ZERO;
    let job = SharedJob::new("Copy", String::new(), String::new());
    assert!(rt.start_job(job, |job| {
        while !job.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        JobOutcome::Done(0)
    }));
    assert!(!rt.request_quit());
    assert_eq!(title(&rt).as_deref(), Some("Quit F9"));
    key(&mut rt, KeyCode::Char('q'), option);
    for _ in 0..500 {
        rt.step_frame();
        if !rt.jobs.is_running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!rt.jobs.is_running());
    assert!(rt.request_quit());
    rt.quit = quit::QuitState::default();
    rt.cx.waits = Waits::PATIENT;
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn editor_shortcuts_keep_selection_caret_and_document_in_sync() {
    let base = std::env::temp_dir().join(format!("f9-editor-shortcuts-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let output = base.join("output");
    fs::create_dir_all(&output).expect("create editor test directory");
    let path = base.join("source.txt");
    fs::write(&path, "alpha\n日本語\nomega").expect("write source");
    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        base.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    let key = |rt: &mut F9Runtime, code, modifiers| {
        let handled = rt.handle_input(&InputEvent::Key { code, modifiers });
        run_host_calls(rt);
        handled
    };
    let control = Modifiers {
        control: true,
        ..Modifiers::NONE
    };
    let shift = Modifiers {
        shift: true,
        ..Modifiers::NONE
    };
    let option = Modifiers {
        option: true,
        ..Modifiers::NONE
    };
    let command = Modifiers {
        command: true,
        ..Modifiers::NONE
    };
    let none = Modifiers::NONE;
    let text = |rt: &F9Runtime| rt.documents.rope().expect("editor buffer").text();
    let row = Rect::new(0, 0, 100, 30);

    assert!(rt.open_document(&path, DocumentMode::Editor, None));
    let start = input_cursor_index(&rt).expect("editor caret");
    key(&mut rt, KeyCode::End, shift);
    assert_eq!(rt.copy_active_text(), "alpha");
    assert_eq!(input_cursor_index(&rt), Some(start + 5));
    key(&mut rt, KeyCode::Char('c'), control);
    assert_eq!(rt.last_copied_text(), Some("alpha"));
    key(&mut rt, KeyCode::Char('x'), command);
    assert_eq!(text(&rt), "\n日本語\nomega");
    key(&mut rt, KeyCode::Char('v'), control);
    assert_eq!(text(&rt), "alpha\n日本語\nomega");
    key(&mut rt, KeyCode::Home, shift);
    key(&mut rt, KeyCode::Char('u'), control);
    assert!(rt.editor_selection().is_none());
    key(&mut rt, KeyCode::Down, none);
    key(&mut rt, KeyCode::Right, shift);
    assert_eq!(rt.copy_active_text(), "日");
    assert_eq!(input_cursor_index(&rt), Some(start + 102));
    let blink = rt.next_frame_in().expect("a blinking cursor needs frames");
    assert!(blink <= std::time::Duration::from_millis(500));
    for _ in 0..10 {
        rt.cx.shell.step_tick();
    }
    assert_eq!(input_cursor_index(&rt), None);
    rt.cx.shell.set_input_cursor_blink(false);
    for _ in 0..10 {
        rt.cx.shell.step_tick();
    }
    assert_eq!(input_cursor_index(&rt), Some(start + 102));
    assert_eq!(rt.next_frame_in(), None);
    let caret_cells = |rt: &F9Runtime| {
        let cells = rt.cx.shell.front_grid().cells();
        (cells[start + 102], cells[start + 103])
    };
    let (underline, underline_tail) = caret_cells(&rt);
    assert_ne!(
        underline_tail.flags & f9_contracts::cell_flags::WIDE_CONTINUATION,
        0
    );
    rt.cx
        .shell
        .set_input_cursor_shape(f9_contracts::InputCursorShape::Block);
    rt.cx.shell.render();
    let (block, block_tail) = caret_cells(&rt);
    assert_ne!(
        block.flags & f9_contracts::cell_flags::INPUT_CURSOR_BLOCK,
        0
    );
    assert_eq!((block.fg, block.bg), (underline.bg, underline.fg));
    assert_eq!(
        (block_tail.fg, block_tail.bg),
        (underline_tail.bg, underline_tail.fg)
    );
    rt.cx
        .shell
        .set_input_cursor_shape(f9_contracts::InputCursorShape::Underline);

    key(&mut rt, KeyCode::Home, control);
    key(&mut rt, KeyCode::Delete, none);
    assert_eq!(text(&rt), "lpha\n日本語\nomega");
    key(&mut rt, KeyCode::Char('y'), control);
    assert_eq!(text(&rt), "日本語\nomega");
    key(&mut rt, KeyCode::Char('d'), control);
    assert_eq!(text(&rt), "日本語\n日本語\nomega");
    key(&mut rt, KeyCode::Char('a'), command);
    assert_eq!(rt.copy_active_text(), text(&rt));
    key(&mut rt, KeyCode::Char('i'), option);
    assert_eq!(text(&rt), "\t日本語\n\t日本語\n\tomega");
    key(&mut rt, KeyCode::Char('u'), option);
    assert_eq!(text(&rt), "日本語\n日本語\nomega");
    key(&mut rt, KeyCode::Char('z'), command);
    assert_eq!(text(&rt), "\t日本語\n\t日本語\n\tomega");

    key(&mut rt, KeyCode::Char('a'), control);
    assert!(rt.paste_text("first\r\nsecond\nlast"));
    assert_eq!(text(&rt), "first\nsecond\nlast");
    key(&mut rt, KeyCode::End, control);
    key(&mut rt, KeyCode::Char('l'), control);
    key(&mut rt, KeyCode::Char('f'), control);
    assert_eq!(text(&rt), "first\nsecond\nlast");
    assert!(rt.quick_edit_copy(row).contains("Read Only"));
    key(&mut rt, KeyCode::Char('l'), control);
    key(&mut rt, KeyCode::Char('f'), control);
    assert!(text(&rt).ends_with(path.to_str().unwrap()));

    key(&mut rt, KeyCode::Function(8), option);
    assert!(rt.quick_edit_copy(row).contains("Go To"));
    assert!(rt.paste_text("2"));
    key(&mut rt, KeyCode::Enter, none);
    assert!(rt.quick_edit_copy(row).contains("Ln 2/"));
    assert!(rt.quick_edit_copy(row).contains("Col 1"));
    key(&mut rt, KeyCode::Function(3), none);
    assert!(rt.cx.shell.document().unwrap().word_wrap);
    key(&mut rt, KeyCode::Char('w'), option);
    assert!(!rt.cx.shell.document().unwrap().word_wrap);
    key(&mut rt, KeyCode::Function(3), control);
    assert!(rt.cx.shell.document().unwrap().editor_line_numbers);
    key(&mut rt, KeyCode::Function(5), none);
    key(&mut rt, KeyCode::Function(5), shift);
    assert!(rt.quick_edit_copy(row).contains("Editor Tab Size"));
    assert!(rt.paste_text("3"));
    key(&mut rt, KeyCode::Enter, none);
    key(&mut rt, KeyCode::Function(5), control);
    key(&mut rt, KeyCode::Tab, none);
    assert!(text(&rt).contains("\n   second\n"));
    assert!(rt.quick_edit_copy(row).contains("···second"));
    assert!(rt.quick_edit_copy(row).contains("Spaces: 3"));

    key(&mut rt, KeyCode::Function(9), none);
    assert_eq!(
        rt.cx.shell.panel_popup().unwrap().1.title.as_deref(),
        Some("Editor")
    );
    assert_eq!(input_cursor_index(&rt), None);
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(fs::read_to_string(&path).unwrap(), text(&rt));

    let saved_name = format!("{}renamed.txt", "long ".repeat(12));
    let saved = output.join(&saved_name);
    fs::write(&saved, "existing").expect("create overwrite fixture");
    key(&mut rt, KeyCode::Function(2), shift);
    assert!(rt.quick_edit_copy(row).contains("Save As"));
    key(&mut rt, KeyCode::Char('a'), command);
    assert!(rt.paste_text(saved.to_str().unwrap()));
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(fs::read_to_string(&saved).unwrap(), "existing");
    let shown = rt.quick_edit_copy(row);
    assert!(shown.contains("Replace Existing File") && shown.contains("renamed.txt?"));
    key(&mut rt, KeyCode::Tab, none);
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(fs::read_to_string(&saved).unwrap(), text(&rt));

    assert!(rt.paste_text("changed"));
    key(&mut rt, KeyCode::Function(10), control);
    assert!(rt.quick_edit_copy(row).contains("Locate Edited File"));
    key(&mut rt, KeyCode::Escape, none);
    assert!(text(&rt).contains("changed"));
    key(&mut rt, KeyCode::Function(10), shift);
    assert!(rt.cx.shell.document().is_none());
    assert!(fs::read_to_string(&saved).unwrap().contains("changed"));
    let cwd = std::env::current_dir().unwrap();
    let root_relative: PathBuf = cwd.ancestors().skip(1).map(|_| "..").collect();
    let relative = root_relative.join(saved.strip_prefix("/").unwrap());
    assert!(rt.open_document(&relative, DocumentMode::Editor, None));
    key(&mut rt, KeyCode::Function(10), control);
    assert!(rt.cx.shell.document().is_none());
    assert_eq!(
        rt.cx
            .shell
            .active_panel_state()
            .focused_entry()
            .unwrap()
            .name,
        saved_name
    );

    assert!(rt.open_pipe_document("Untitled", "buffer", DocumentMode::Editor));
    assert!(rt.paste_text("draft "));
    key(&mut rt, KeyCode::Function(10), shift);
    key(&mut rt, KeyCode::Char('a'), command);
    assert!(rt.paste_text(&format!("{}/child", saved.display())));
    key(&mut rt, KeyCode::Enter, none);
    assert!(rt.quick_edit_copy(row).contains("Save Failed"));
    assert_eq!(text(&rt), "draft buffer");

    while !rt.cx.shell.dialogs().is_empty() {
        key(&mut rt, KeyCode::Escape, none);
    }

    let binary = base.join("binary.dat");
    fs::write(&binary, b"ab\r\ncd\n\xff").unwrap();
    let hex = |rt: &F9Runtime| rt.cx.shell.document().unwrap().hex_bytes.clone();
    let modified = |rt: &F9Runtime| rt.cx.shell.document().unwrap().modified;
    assert!(rt.open_document(&binary, DocumentMode::Editor, None));
    assert!(rt.paste_text("xy"));
    key(&mut rt, KeyCode::Function(4), none);
    assert_eq!(hex(&rt), b"xyab\r\ncd\n\xff");
    key(&mut rt, KeyCode::Home, none);
    key(&mut rt, KeyCode::Char('4'), none);
    key(&mut rt, KeyCode::Char('1'), none);
    key(&mut rt, KeyCode::Function(4), none);
    assert!(text(&rt).starts_with("Ayab"));
    key(&mut rt, KeyCode::Function(4), none);
    for _ in 0..3 {
        key(&mut rt, KeyCode::Char('z'), control);
    }
    assert_eq!(hex(&rt), b"ab\r\ncd\n\xff");
    assert!(!modified(&rt));
    for _ in 0..3 {
        key(&mut rt, KeyCode::Char('y'), control);
    }
    key(&mut rt, KeyCode::Escape, none);
    assert!(rt.quick_edit_copy(row).contains("Unsaved Editor Changes"));
    key(&mut rt, KeyCode::Escape, none);
    key(&mut rt, KeyCode::Function(2), none);
    assert!(!modified(&rt));
    assert_eq!(fs::read(&binary).unwrap(), b"Ayab\r\ncd\n\xff");

    let view = |rt: &F9Runtime| {
        let doc = rt.cx.shell.document().unwrap();
        (
            doc.mode,
            doc.cursor_line,
            doc.cursor_col,
            doc.hex_cursor_offset,
        )
    };
    let lines = base.join("lines.txt");
    fs::write(&lines, b"one\r\ntwo\r\n").unwrap();
    assert!(rt.open_document(&lines, DocumentMode::Editor, Some(2)));
    key(&mut rt, KeyCode::Right, none);
    key(&mut rt, KeyCode::Function(4), none);
    assert_eq!(view(&rt), (DocumentMode::Hex, 1, 1, 6));
    key(&mut rt, KeyCode::Left, none);
    key(&mut rt, KeyCode::Left, none);
    key(&mut rt, KeyCode::Left, none);
    key(&mut rt, KeyCode::Function(4), none);
    assert_eq!(view(&rt), (DocumentMode::Editor, 0, 3, 3));
    key(&mut rt, KeyCode::Function(4), none);
    key(&mut rt, KeyCode::Function(6), none);
    key(&mut rt, KeyCode::Char('4'), none);
    key(&mut rt, KeyCode::Char('1'), none);
    assert!(!modified(&rt));
    key(&mut rt, KeyCode::Function(4), none);
    assert_eq!(view(&rt).0, DocumentMode::Viewer);

    // A file too large for the text editor is patched in place.
    let large = base.join("large.bin");
    let size = 17 * 1024 * 1024;
    fs::File::create(&large).unwrap().set_len(size).unwrap();
    assert!(rt.open_document(&large, DocumentMode::Editor, None));
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Large File")
    );
    key(&mut rt, KeyCode::Enter, none);
    key(&mut rt, KeyCode::Char('4'), none);
    key(&mut rt, KeyCode::Char('1'), none);
    key(&mut rt, KeyCode::Char('z'), control);
    assert_eq!(hex(&rt)[0], 0x40);
    key(&mut rt, KeyCode::Char('y'), control);
    key(&mut rt, KeyCode::Function(2), none);
    let saved_large = fs::read(&large).unwrap();
    assert_eq!((saved_large.len() as u64, saved_large[0]), (size, 0x41));

    // F8 reads the file again; unsaved text only changes its save encoding.
    let cyrillic = base.join("cyrillic.txt");
    let raw = [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2, b'\n'].repeat(20);
    fs::write(&cyrillic, &raw).unwrap();
    let shown = |rt: &F9Runtime| {
        let doc = rt.cx.shell.document().unwrap();
        (doc.encoding_label.clone(), doc.lines[0].clone())
    };
    let pick = |rt: &mut F9Runtime, from: &str, to: &str| {
        let index = |label| {
            f9_mod_doc::TextEncoding::CHOICES
                .iter()
                .position(|choice| choice.label() == label)
                .unwrap()
        };
        key(
            rt,
            KeyCode::Function(8),
            Modifiers {
                shift: true,
                ..none
            },
        );
        let (from, to) = (index(from), index(to));
        let step = if to > from {
            KeyCode::Down
        } else {
            KeyCode::Up
        };
        for _ in 0..from.abs_diff(to) {
            key(rt, step, none);
        }
        key(rt, KeyCode::Enter, none);
    };
    assert!(rt.open_document(&cyrillic, DocumentMode::Viewer, None));
    assert_eq!(shown(&rt), ("CP1251".to_owned(), "Привет".to_owned()));
    pick(&mut rt, "CP1251", "UTF-8");
    assert!(rt.cx.shell.document().unwrap().preview_only);
    key(&mut rt, KeyCode::Escape, none);
    key(&mut rt, KeyCode::Function(8), none);
    let ansi = f9_mod_doc::TextEncoding::system_codepages().0;
    assert_eq!(shown(&rt).0, ansi.label());
    pick(&mut rt, ansi.label(), "CP866");
    assert!(rt.open_document(&cyrillic, DocumentMode::Editor, None));
    assert_eq!(shown(&rt).0, "CP866");
    key(&mut rt, KeyCode::Char('!'), none);
    let typed = shown(&rt).1;
    key(&mut rt, KeyCode::Function(8), none);
    let index = |label| {
        f9_mod_doc::TextEncoding::CHOICES
            .iter()
            .position(|choice| choice.label() == label)
            .unwrap()
    };
    for _ in index("CP1251")..index("CP866") {
        key(&mut rt, KeyCode::Up, none);
    }
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(shown(&rt).0, "CP866");
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(shown(&rt), ("CP1251".to_owned(), typed));
    assert!(modified(&rt));
    assert_eq!(fs::read(&cyrillic).unwrap(), raw);
    rt.close_editor_document();
    assert!(rt.cx.shell.document().is_none());

    // The Viewer filters, selects, returns to earlier places and walks its panel's files.
    let logs = base.join("logs");
    fs::create_dir_all(&logs).unwrap();
    let filler = "filler\n".repeat(200);
    let content = format!("alpha one\nbeta two\nalpha three\n{filler}");
    fs::write(logs.join("a.log"), &content).unwrap();
    fs::write(logs.join("b.log"), "second\n").unwrap();
    let active = rt.cx.shell.active_panel();
    rt.change_local_folder(active, &logs.to_string_lossy());
    rt.focus_panel_entry(active, "a.log");
    key(&mut rt, KeyCode::Function(3), none);
    let doc = |rt: &F9Runtime| rt.cx.shell.document().unwrap().clone();
    let type_text = |rt: &mut F9Runtime, value: &str| {
        for ch in value.chars() {
            key(rt, KeyCode::Char(ch), Modifiers::NONE);
        }
        key(rt, KeyCode::Enter, Modifiers::NONE);
    };
    key(&mut rt, KeyCode::PageDown, none);
    let paged = doc(&rt).scroll_top;
    assert!(paged > 0);
    key(&mut rt, KeyCode::Char('z'), control);
    assert_eq!(doc(&rt).scroll_top, 0);

    key(&mut rt, KeyCode::Function(7), control);
    type_text(&mut rt, "alpha");
    assert_eq!(doc(&rt).lines, ["alpha one", "alpha three"]);
    assert_eq!(rt.cx.settings.viewer.grep_history, ["alpha"]);
    key(&mut rt, KeyCode::Function(7), none);
    type_text(&mut rt, "three");
    assert_eq!(doc(&rt).cursor_line, 1);
    key(&mut rt, KeyCode::Left, shift);
    key(&mut rt, KeyCode::Char('c'), control);
    assert_eq!(rt.cx.last_copied_text.as_deref(), Some(" three"));
    assert_eq!(rt.copy_active_text(), " three");
    key(&mut rt, KeyCode::Char('u'), control);
    assert_eq!(doc(&rt).selection_range(), None);
    key(&mut rt, KeyCode::Escape, none);
    assert_eq!((doc(&rt).filtered, doc(&rt).scroll_top), (false, 0));
    assert!(doc(&rt).lines.len() > 200);
    key(&mut rt, KeyCode::Char(' '), none);
    assert_eq!(doc(&rt).cursor_line, 2);
    let option = Modifiers {
        option: true,
        ..none
    };
    key(&mut rt, KeyCode::Function(8), option);
    assert!(!rt.cx.shell.dialogs().is_empty());
    key(&mut rt, KeyCode::Escape, none);

    assert!(doc(&rt).show_scrollbar);
    key(&mut rt, KeyCode::Char('s'), control);
    assert!(!doc(&rt).show_scrollbar && !rt.cx.settings.viewer.scrollbar);
    key(&mut rt, KeyCode::Char('s'), control);

    let screen = |rt: &mut F9Runtime| rt.quick_edit_copy(Rect::new(0, 0, 100, 2));
    key(&mut rt, KeyCode::Char('o'), control);
    assert!(!screen(&mut rt).contains("UTF-8"));
    key(&mut rt, KeyCode::Down, none);
    assert!(screen(&mut rt).contains("UTF-8"));

    key(&mut rt, KeyCode::KeypadPlus, none);
    assert_eq!(doc(&rt).title, "b.log");
    key(&mut rt, KeyCode::KeypadMinus, none);
    assert_eq!(doc(&rt).title, "a.log");
    rt.change_local_folder(active, &base.to_string_lossy());
    key(&mut rt, KeyCode::Function(10), control);
    assert_eq!(doc(&rt).title, "a.log");
    assert_eq!(
        rt.cx
            .shell
            .active_panel_state()
            .focused_entry()
            .unwrap()
            .name,
        "a.log"
    );

    // A file too large to hold is filtered from disk.
    let huge = base.join("huge.log");
    let padding = format!("{}\n", "x".repeat(1023)).repeat(17 * 1024);
    fs::write(&huge, format!("{padding}needle\n")).unwrap();
    assert!(rt.open_document(&huge, DocumentMode::Viewer, None));
    key(&mut rt, KeyCode::Function(7), control);
    for _ in 0.."alpha".len() {
        key(&mut rt, KeyCode::Backspace, none);
    }
    type_text(&mut rt, "needle");
    assert_eq!(doc(&rt).lines, ["needle"]);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn runtime_wires_all_modules_themes_and_quick_edit() {
    let mut rt = F9Runtime::new(100, 30, None);
    assert_eq!(rt.module_count(), 7);
    assert!(rt.test_local_ops_smoke());
    let view = rt.grid();
    assert_eq!(view.cols(), 100);
    assert_eq!(view.rows(), 30);
    assert_eq!(view.cells().len(), 3000);
    assert!(!rt.dirty_rects().is_empty());

    assert!(rt.set_theme("F9 Classic"));
    let copied = rt.quick_edit_copy(Rect::new(0, 0, 30, 1));
    assert!(copied.starts_with('╔'));

    // Standalone Option tap opens F9 Menu Bar; Esc closes it.
    assert!(rt.handle_input(&InputEvent::Key {
        code: KeyCode::StandaloneOptionTap,
        modifiers: Modifiers::NONE,
    }));
    let bar = rt.quick_edit_copy(Rect::new(0, 0, 60, 1));
    assert!(bar.contains("Left") && bar.contains("Files"));

    let themes = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../themes");
    let light = |color: RgbColor| color.contrast(RgbColor::rgb(0, 0, 0));
    let mut dark = 0;
    for (manifest, path) in f9_core::ThemeLoader::new(vec![themes])
        .list_themes_with_paths()
        .expect("bundled themes")
    {
        let spec = f9_core::ThemeLoader::load_theme_file(&path).expect("theme loads");
        let palette = f9_tui::ThemePalette::from_theme(&spec);
        if spec.manifest.chrome.style == f9_contracts::ChromeStyle::F9 {
            for p in [&palette.for_warning(), &palette] {
                for hotkey in [
                    p.menu_highlight,
                    p.menu_highlight_selected,
                    p.hmenu_highlight,
                    p.hmenu_highlight_selected,
                    p.dialog_text_highlight,
                    p.dialog_button_highlight,
                    p.dialog_button_highlight_selected,
                    p.dialog_default_button_highlight,
                    p.dialog_default_button_highlight_selected,
                ] {
                    let ratio = hotkey.fg.contrast(hotkey.bg);
                    assert!(ratio >= 4.5, "{}: {hotkey:?}", manifest.name);
                }
            }
        }
        for p in [palette.for_warning(), palette] {
            let (list, focused, row) = (
                p.dialog_list,
                p.dialog_list_selected,
                p.dialog_list_unfocused,
            );
            if list.fg.contrast(list.bg) < 4.5 {
                continue;
            }
            let name = &manifest.name;
            assert!(row.fg.contrast(row.bg) >= 4.5, "{name}: {row:?}");
            assert!(row != focused && row.bg != list.bg, "{name}: {row:?}");
            if light(list.bg) < light(list.fg) {
                dark += 1;
                assert!(light(row.bg) > light(list.bg), "{name}: {row:?}");
                assert!(row.bg.contrast(list.bg) < 2.5, "{name}: {row:?}");
                assert!(
                    light(focused.bg) <= light(list.bg) || light(row.bg) < light(focused.bg) * 1.02,
                    "{name}: {row:?}"
                );
            }
        }
    }
    assert!(dark > 0);
}

#[test]
fn end_to_end_dual_panel_local_file_operations_flow() {
    let base = std::env::temp_dir().join(format!("f9-quick-view-e2e-{}", std::process::id()));
    let left_dir = base.join("left");
    let right_dir = base.join("right");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&left_dir).expect("mkdir left");
    fs::create_dir_all(&right_dir).expect("mkdir right");
    fs::write(left_dir.join("alpha.txt"), b"hello quick view").expect("write alpha");
    fs::write(left_dir.join("beta.txt"), b"second file").expect("write beta");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        left_dir.clone(),
        right_dir.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    let screen = rt.quick_edit_copy(Rect::new(0, 0, 100, 30));
    assert!(screen.contains("alpha.txt") && screen.contains("beta.txt"));

    // Move cursor to alpha.txt (index 1, after ".."), press F5 (Copy), press Enter (OK).
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(5),
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(right_dir.join("alpha.txt").is_file());
    assert_eq!(
        fs::read(right_dir.join("alpha.txt")).expect("read copied alpha"),
        b"hello quick view"
    );

    // Toggle QuickView (Ctrl+Q) on opposite panel to inspect alpha.txt contents!
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('q'),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    });
    let qv_screen = rt.quick_edit_copy(Rect::new(50, 0, 50, 15));
    assert!(qv_screen.contains("hello quick view"));

    let tree = left_dir.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("sub/data.rs"), [7_u8; 3000]).unwrap();
    fs::hard_link(tree.join("sub/data.rs"), tree.join("again.rs")).unwrap();
    std::os::unix::fs::symlink(&base, tree.join("loop")).unwrap();
    let plain = |rt: &mut F9Runtime, code| {
        rt.handle_input(&InputEvent::Key {
            code,
            modifiers: Modifiers::NONE,
        });
    };
    let settle = |rt: &mut F9Runtime, done: &dyn Fn(&F9Runtime) -> bool| {
        for _ in 0..200 {
            rt.step_frame();
            if done(rt) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("background work did not finish");
    };
    rt.refresh_panel(PanelSide::Left);
    plain(&mut rt, KeyCode::Home);
    plain(&mut rt, KeyCode::Down);
    settle(&mut rt, &|rt| {
        let lines = &rt.cx.shell.panel(PanelSide::Right).quick_view.lines;
        lines.iter().any(|line| line.starts_with(".rs"))
            && !lines.iter().any(|line| line == "Scanning…")
    });
    let totals = rt.cx.shell.panel(PanelSide::Right).quick_view.lines.clone();
    assert_eq!(totals[0..2], ["Folders:   1", "Files:     3"]);
    assert!(
        totals
            .iter()
            .any(|line| line.starts_with(".rs") && line.contains(" 2 "))
    );
    plain(&mut rt, KeyCode::Function(3));
    settle(&mut rt, &|rt| !rt.panels.size_scan_runs());
    assert!(rt.cx.shell.document().is_none());
    rt.refresh_panel(PanelSide::Left);
    let panel = rt.cx.shell.panel(PanelSide::Left);
    let measured = panel.focused_entry().unwrap();
    assert_eq!(measured.name, "tree");
    assert!(measured.size > 6000 && measured.size < 7000);
    assert!(measured.packed_size < 8192);
    fs::remove_dir_all(&tree).unwrap();
    rt.refresh_panel(PanelSide::Left);
    plain(&mut rt, KeyCode::Home);
    plain(&mut rt, KeyCode::Down);

    // Toggle InfoList (Ctrl+L) on opposite panel to verify APFS volume info!
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('l'),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    });
    for _ in 0..500 {
        rt.step_frame();
        if !rt.cx.shell.panel(PanelSide::Right).info.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let info_screen = rt.quick_edit_copy(Rect::new(50, 0, 50, 15));
    assert!(info_screen.contains("Filesystem (") && info_screen.contains("Computer name"));

    // Select both alpha.txt and beta.txt with Insert, trigger Shift+F6 BatchRename,
    // apply the new mask "item_00{c}.txt".
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Insert,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Insert,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(6),
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    });
    rt.handle_input(&InputEvent::Text("item_00{c}.txt".to_owned()));
    let cols = usize::from(rt.grid().cols());
    let cells = rt.grid().cells();
    let glyph_at = |index: usize| cells[index].codepoint;
    let cross = (0..cells.len())
        .find(|&index| glyph_at(index) == f9_contracts::CustomGlyph::InnerCross as u32)
        .expect("the preview heading crosses the column divider");
    for index in [cross - cols, cross + cols] {
        assert_eq!(glyph_at(index), f9_contracts::CustomGlyph::InnerVert as u32);
    }
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(left_dir.join("item_001.txt").is_file());
    assert!(left_dir.join("item_002.txt").is_file());

    use std::os::unix::fs::PermissionsExt as _;
    let locked = left_dir.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("secret.txt"), b"x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    rt.change_local_folder(PanelSide::Left, &locked.to_string_lossy());
    let names: Vec<_> = rt
        .cx
        .shell
        .panel(PanelSide::Left)
        .visible_entries
        .iter()
        .map(|entry| entry.name.to_string())
        .collect();
    assert_eq!(names, [".."]);
    let status = rt.cx.shell.status_message().to_owned();
    assert!(
        status.starts_with("Cannot read folder contents") && status.contains("Settings -> System"),
        "{status}"
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    rt.refresh_panel(PanelSide::Left);
    assert!(!rt.cx.shell.dialogs().is_open());

    let mut settings = rt.settings().clone();
    settings.system.sudo_enabled = true;
    rt.commit_settings(settings).unwrap();
    let launches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (allow, asked) = std::sync::mpsc::channel::<()>();
    let asked = Mutex::new(asked);
    let serve = in_process_sudo_launcher(Arc::clone(&launches));
    rt.set_sudo_launcher_for_test(Arc::new(move |socket, uid, timeout| {
        asked.lock().unwrap().recv().unwrap();
        serve(socket, uid, timeout)
    }));
    rt.change_local_folder(PanelSide::Left, &left_dir.to_string_lossy());
    rt.cx.waits = Waits::all(Duration::ZERO);
    rt.change_local_folder(PanelSide::Left, &locked.to_string_lossy());
    let pump_until = |rt: &mut F9Runtime, text: &str| {
        let started = Instant::now();
        while !rt.cx.shell.status_message().contains(text) && started.elapsed().as_secs() < 5 {
            rt.step_frame();
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let waiting = "Waiting for the administrator password";
    pump_until(&mut rt, waiting);
    assert_eq!(rt.cx.shell.status_message(), waiting);
    assert_eq!(rt.cx.shell.panel(PanelSide::Left).visible_entries.len(), 1);
    rt.toggle_sudo_elevation();
    assert_eq!(rt.cx.shell.status_message(), waiting);
    assert!(!rt.sudo_session_active());
    rt.cx.waits = Waits::PATIENT;
    allow.send(()).unwrap();
    pump_until(&mut rt, "list ");
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    assert!(rt.sudo_session_active());
    assert!(rt.cx.shell.status_message().contains("list "));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    rt.refresh_panel(PanelSide::Left);
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    assert!(!rt.cx.shell.dialogs().is_open());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    rt.refresh_panel(PanelSide::Left);
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .visible_entries
            .iter()
            .any(|entry| entry.name == "secret.txt")
    );

    let mixed = base.join("mixed");
    fs::create_dir_all(mixed.join("dir")).unwrap();
    fs::write(mixed.join("run.sh"), b"x").unwrap();
    fs::write(mixed.join(".hidden"), b"x").unwrap();
    let names = [".hidden", "dir", "run.sh"];
    for (name, mode) in names.iter().zip([0o600, 0o755, 0o700]) {
        fs::set_permissions(mixed.join(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    set_bsd_flags(&mixed.join(".hidden"), UF_HIDDEN_FLAG).unwrap();
    rt.change_local_folder(PanelSide::Left, &mixed.to_string_lossy());
    for name in names {
        rt.cx
            .shell
            .panel_mut(PanelSide::Left)
            .selected
            .insert(name.into());
    }
    let state = || {
        names.map(|name| {
            let meta = lstat_meta(&mixed.join(name)).unwrap();
            (meta.mode & 0o7777, meta.bsd_flags & UF_HIDDEN_FLAG != 0)
        })
    };
    let before = state();
    let enter = InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    };
    rt.command_panel_attributes(PanelSide::Left, false);
    let dialog = rt.cx.shell.dialogs().top().expect("attributes dialog");
    assert!(matches!(
        &dialog.widget(WidgetId("mode")).unwrap().kind,
        WidgetKind::TextInput(input) if input.value.is_empty()
    ));
    assert!(matches!(
        &dialog.widget(WidgetId("uhidden")).unwrap().kind,
        WidgetKind::Checkbox(cb) if cb.state == CheckState::Indeterminate
    ));
    rt.handle_input(&enter);
    assert!(!rt.cx.shell.dialogs().is_open());
    assert_eq!(state(), before);

    rt.command_panel_attributes(PanelSide::Left, false);
    rt.handle_input(&InputEvent::Text("750".to_owned()));
    let boxed = |rt: &F9Runtime, id| match &rt
        .cx
        .shell
        .dialogs()
        .top()
        .unwrap()
        .widget(WidgetId(id))
        .unwrap()
        .kind
    {
        WidgetKind::Checkbox(cb) => cb.state == CheckState::Checked,
        _ => unreachable!(),
    };
    assert!(boxed(&rt, "gx") && !boxed(&rt, "or"));
    rt.handle_input(&enter);
    assert_eq!(state(), before.map(|(_, hidden)| (0o750, hidden)));

    // Subfolders get only the edited values.
    let nested = mixed.join("dir/inner.txt");
    fs::write(&nested, b"x").unwrap();
    set_bsd_flags(&nested, UF_HIDDEN_FLAG).unwrap();
    rt.refresh_panel(PanelSide::Left);
    rt.focus_panel_entry(PanelSide::Left, "dir");
    rt.cx.shell.panel_mut(PanelSide::Left).selected.clear();
    rt.command_panel_attributes(PanelSide::Left, false);
    let set = |rt: &mut F9Runtime, id, value: &str| {
        let dialog = rt.cx.shell.dialogs_mut().top_mut().unwrap();
        match &mut dialog.widget_mut(WidgetId(id)).unwrap().kind {
            WidgetKind::Checkbox(cb) => cb.toggle(),
            WidgetKind::TextInput(input) => *input = f9_tui::widgets::TextInput::new(value),
            _ => unreachable!(),
        }
    };
    set(&mut rt, "or", "");
    set(&mut rt, "modified", "2001-02-03 04:05:06");
    set(&mut rt, "recurse", "");
    rt.handle_input(&enter);
    for _ in 0..200 {
        rt.step_frame();
        std::thread::sleep(std::time::Duration::from_millis(5));
        if !rt.panels.attribute_job_runs() {
            break;
        }
    }
    let changed = lstat_meta(&nested).unwrap();
    assert_eq!(changed.mode & 0o004, 0o004);
    assert!(changed.bsd_flags & UF_HIDDEN_FLAG != 0);
    assert_eq!(
        changed.mtime_sec,
        lstat_meta(&mixed.join("dir")).unwrap().mtime_sec
    );
    assert!(changed.mtime_sec < 1_000_000_000);

    rt.focus_panel_entry(PanelSide::Left, "dir");
    rt.command_panel_attributes(PanelSide::Left, true);
    set(&mut rt, "nodump", "");
    rt.handle_input(&enter);
    assert_eq!(lstat_meta(&mixed.join("dir")).unwrap().bsd_flags & 1, 1);

    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn end_to_end_document_syntax_git_diff_and_cli() {
    let base = std::env::temp_dir().join(format!("f9-documents-e2e-{}", std::process::id()));
    let left_dir = base.join("left");
    let right_dir = base.join("right");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&left_dir).expect("mkdir left");
    fs::create_dir_all(&right_dir).expect("mkdir right");

    // 1. Initialize a real Git repo in left_dir to verify GitGutter + Alt+Z revert.
    let src_path = left_dir.join("demo.rs");
    fs::write(&src_path, "fn alpha() {\n    let x = 1;\n}\n").expect("write initial demo.rs");
    let git_ok = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&left_dir)
        .status()
        .is_ok_and(|s| s.success());
    if git_ok {
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "f9@example.test"])
            .current_dir(&left_dir)
            .status();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "F9 Test"])
            .current_dir(&left_dir)
            .status();
        let _ = std::process::Command::new("git")
            .args(["add", "demo.rs"])
            .current_dir(&left_dir)
            .status();
        let _ = std::process::Command::new("git")
            .args(["commit", "-q", "-m", "initial"])
            .current_dir(&left_dir)
            .status();
        // Modify line 2 in worktree
        fs::write(&src_path, "fn alpha() {\n    let x = 999;\n}\n").expect("edit demo.rs");
    }

    // Write a UTF-16 LE + CRLF file in right_dir for Ctrl+D diff + merge encoding check.
    let right_path = right_dir.join("demo.rs");
    let right_utf16_text = "fn alpha() {\r\n    let x = 2;\r\n}\r\n";
    let mut utf16_bytes = vec![0xFF_u8, 0xFE_u8];
    for u in right_utf16_text.encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }
    fs::write(&right_path, &utf16_bytes).expect("write utf16 right");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        left_dir.clone(),
        right_dir.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    // Focus demo.rs in left panel (skipping ".." and ".git" when git init succeeded)
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && rt
            .cx
            .shell
            .active_panel_state()
            .focused_entry()
            .is_none_or(|e| e.name != "demo.rs")
    {
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Down,
            modifiers: Modifiers::NONE,
        });
        rt.step_frame();
    }
    assert_eq!(
        rt.cx
            .shell
            .active_panel_state()
            .focused_entry()
            .map(|e| e.name.as_str()),
        Some("demo.rs")
    );

    // QuickView (Ctrl+Q) renders syntax-highlighted embedded DocumentView
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('q'),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    });
    let qv_doc = rt
        .cx
        .shell
        .panel(PanelSide::Right)
        .quick_view_doc
        .as_ref()
        .expect("embedded quick_view_doc");
    assert!(
        !qv_doc.syntax_spans.is_empty(),
        "QuickView should carry tree-sitter syntax spans"
    );

    // Press F4 to open Editor, verify syntax spans + outline + GitGutter
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(4),
        modifiers: Modifiers::NONE,
    });
    {
        let doc = rt.cx.shell.document().expect("active editor");
        assert_eq!(doc.mode, DocumentMode::Editor);
        assert!(!doc.syntax_spans.is_empty(), "expected syntax spans");
        assert!(doc.outline.iter().any(|o| o.label.contains("alpha")));
        let spans = doc.syntax_spans.clone();
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Enter,
            modifiers: Modifiers::NONE,
        });
        let doc = rt.cx.shell.document().expect("active editor");
        assert_eq!(doc.syntax_spans.len(), spans.len());
        assert_eq!(doc.syntax_spans[0].start_byte, spans[0].start_byte + 1);
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Backspace,
            modifiers: Modifiers::NONE,
        });
        let doc = rt.cx.shell.document().expect("active editor");
        assert_eq!(doc.syntax_spans, spans);
        if git_ok {
            assert!(
                !doc.gutter_marks.is_empty(),
                "GitGutter should mark modified line 2"
            );
        }
    }

    // Revert Git hunk on line 2 via Down + Alt+Z, then F2 save!
    if git_ok {
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Down,
            modifiers: Modifiers::NONE,
        });
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Char('z'),
            modifiers: Modifiers {
                option: true,
                ..Modifiers::NONE
            },
        });
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Function(2),
            modifiers: Modifiers::NONE,
        });
        let saved = fs::read_to_string(&src_path).expect("read reverted demo.rs");
        assert!(
            saved.contains("let x = 1;"),
            "Alt+Z should revert hunk back to HEAD (got {saved:?})"
        );
    }

    // Switch to Hex mode (F4 inside doc), verify Hex view renders, then Esc to close.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(4),
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        rt.cx.shell.document().map(|d| d.mode),
        Some(DocumentMode::Hex)
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Home,
        modifiers: Modifiers::NONE,
    });
    let hex_caret = input_cursor_index(&rt).expect("hex caret");
    let cols = usize::from(rt.cx.shell.front_grid().cols());
    assert_eq!(hex_caret % cols, 10);
    assert!(
        char::from_u32(rt.cx.shell.front_grid().cells()[hex_caret].codepoint)
            .is_some_and(|ch| ch.is_ascii_hexdigit())
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.document().is_none());

    // Press Ctrl+D to open DiffView comparing left demo.rs (UTF-8 LF) vs right demo.rs (UTF-16 LE CRLF)
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('d'),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    });
    assert!(rt.cx.shell.diff().is_some());
    for _ in 0..500 {
        rt.step_frame();
        if !rt.cx.shell.diff().unwrap().left_syntax.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        rt.cx.shell.diff().unwrap().left_syntax[0]
            .iter()
            .any(|span| span.role == f9_contracts::SyntaxRole::Keyword && span.start_byte == 0)
    );
    // Merge hunk 0 Left -> Right (F5) and Save (F2)
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(5),
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(2),
        modifiers: Modifiers::NONE,
    });
    let raw_right = fs::read(&right_path).expect("read merged right");
    assert_eq!(
        &raw_right[..2],
        &[0xFF, 0xFE],
        "Merged right file must preserve UTF-16 LE BOM"
    );
    let reloaded_right = RopeDocument::open(&right_path).expect("reopen merged right");
    assert!(reloaded_right.text().contains("let x = 1;"));
    assert_eq!(reloaded_right.line_ending(), f9_mod_doc::LineEnding::CrLf);

    // Verify CLI -e +2, f9edit, and piped stdin launch modes
    assert!(rt.apply_cli_args(
        &["f9edit".to_owned(), format!("{}:2", src_path.display()),],
        None
    ));
    assert_eq!(
        rt.cx.shell.document().map(|d| (d.mode, d.cursor_line)),
        Some((DocumentMode::Editor, 1))
    );
    assert!(rt.apply_cli_args(
        &["f9".to_owned(), "-v".to_owned(), "-".to_owned()],
        Some("piped hello\nsecond line\n")
    ));
    assert_eq!(
        rt.cx.shell.document().map(|d| d.mode),
        Some(DocumentMode::Viewer)
    );
    assert!(
        rt.quick_edit_copy(Rect::new(0, 0, 100, 10))
            .contains("piped hello")
    );
    let missing = base.join("missing");
    let listed = rt.panels.listed_directory(PanelSide::Left);
    assert!(rt.apply_cli_args(&["f9".to_owned(), missing.display().to_string()], None));
    assert_eq!(rt.panels.listed_directory(PanelSide::Left), listed);
    let unopened = F9Runtime::with_config_store(
        80,
        24,
        None,
        missing,
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    assert!(unopened.slot(PanelSide::Left).local_dir().is_none());
    assert!(unopened.slot(PanelSide::Right).local_dir().is_some());

    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn shell_and_panels_follow_each_other_and_background_commands_notify() {
    use std::os::unix::fs::PermissionsExt;

    let base = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("f9-shell-follow-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let left = base.join("left");
    let inner = left.join("inner");
    fs::create_dir_all(&inner).unwrap();
    fs::create_dir_all(base.join("right")).unwrap();
    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        left.clone(),
        base.join("right"),
        ConfigStore::from_root(base.join("config")),
    );
    let hook = rt
        .cx
        .config_store
        .paths()
        .config_dir
        .join("post-command.sh");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let hook_out = base.join("hook.out");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho \"$1 $2 $F9_EXIT_STATUS\" >> '{}'\n",
            hook_out.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let notified = record_host(&mut rt);

    let pump = |rt: &mut F9Runtime, done: &dyn Fn(&mut F9Runtime) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline && !done(rt) {
            rt.step_frame();
            run_host_calls(rt);
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    };
    let active_is = |rt: &mut F9Runtime, dir: &Path| {
        fs::canonicalize(rt.active_dir_path()).is_ok_and(|path| path == dir)
    };

    rt.run_shell_command_in_terminal("cd inner");
    assert!(rt.cx.shell.terminal_visible());
    pump(&mut rt, &|rt| active_is(rt, &inner));
    assert!(active_is(&mut rt, &inner));
    pump(&mut rt, &|_| {
        fs::read_to_string(&hook_out).is_ok_and(|text| text.ends_with('\n'))
    });
    assert_eq!(fs::read_to_string(&hook_out).unwrap(), "cd inner 0 0\n");

    rt.run_shell_command_in_terminal("cd ..; false");
    pump(&mut rt, &|rt| active_is(rt, &left));
    assert!(active_is(&mut rt, &left), "the panel follows any change");
    rt.run_shell_command_in_terminal("cd no-such-folder");
    pump(&mut rt, &|rt| {
        !rt.term.session().unwrap().is_command_running()
    });
    assert!(active_is(&mut rt, &left));
    let transcript = rt.term.session().unwrap().transcript();
    assert!(
        transcript.to_lowercase().contains("no such file"),
        "{transcript}"
    );

    rt.change_local_folder(PanelSide::Left, &left.to_string_lossy());
    rt.cx.shell.set_terminal_visible(false);
    rt.show_terminal();
    pump(&mut rt, &|rt| {
        let marker = base.join("shell-dir.out");
        let term = rt.term.session_mut().unwrap();
        if !marker.exists() && !term.is_command_running() {
            let _ = term.run_command(None, &format!("pwd -P > '{}'", marker.display()));
        }
        fs::read_to_string(&marker).is_ok_and(|text| text.trim_end() == left.to_str().unwrap())
    });
    assert_eq!(
        fs::read_to_string(base.join("shell-dir.out"))
            .unwrap()
            .trim_end(),
        left.to_str().unwrap()
    );

    pump(&mut rt, &|rt| {
        !rt.term.session().unwrap().is_command_running()
    });
    rt.run_shell_command_in_terminal("sleep 0.4");
    pump(&mut rt, &|rt| {
        rt.term.session().unwrap().is_command_running()
    });
    rt.handle_terminal_action(f9_tui::TerminalViewAction::Background);
    assert!(!rt.cx.shell.terminal_visible());
    pump(&mut rt, &|_| {
        !notified.notifications.lock().unwrap().is_empty()
    });
    assert_eq!(
        notified.notifications.lock().unwrap().as_slice(),
        ["F9: command finished|sleep 0.4\nExit status 0"]
    );

    fs::write(left.join("note.txt"), "hello\n").unwrap();
    rt.change_local_folder(PanelSide::Left, &left.to_string_lossy());
    rt.cx
        .shell
        .panel_mut(PanelSide::Left)
        .rebuild_visible(Some("note.txt"));
    rt.show_terminal();
    let f3 = InputEvent::Key {
        code: KeyCode::Function(3),
        modifiers: Modifiers::NONE,
    };
    let keybar = |rt: &F9Runtime| rt.quick_edit_copy(Rect::new(0, 29, 100, 1));
    rt.cx.shell.set_input_cursor_blink(false);
    pump(&mut rt, &|rt| {
        let term = rt.term.session().unwrap();
        !term.program_running()
            && term.hooks_installed()
            && keybar(rt).contains("View")
            && input_cursor_index(rt).is_some()
    });
    assert_eq!(rt.cx.shell.terminal_view().grid.rows(), 29);
    let terminal_caret = input_cursor_index(&rt).expect("terminal caret");
    assert_eq!(terminal_caret / 100, 28);
    assert_eq!(
        rt.cx.shell.front_grid().cells()[terminal_caret].flags
            & f9_contracts::cell_flags::INPUT_CURSOR_BLOCK,
        0
    );
    let typed = "echo f9-typed-in-shell";
    rt.term
        .session_mut()
        .unwrap()
        .send_text(&format!("{typed}\r"))
        .unwrap();
    pump(&mut rt, &|rt| {
        !rt.term.session().unwrap().program_running()
            && rt
                .cx
                .shell
                .command_line()
                .history
                .first()
                .map(String::as_str)
                == Some(typed)
    });
    let history = &rt.cx.shell.command_line().history;
    assert_eq!(history.first().map(String::as_str), Some(typed));
    assert!(!history.iter().any(|command| command.contains("9977")));
    assert!(
        keybar(&rt).contains("View") && keybar(&rt).contains("Scrn"),
        "{}",
        keybar(&rt)
    );
    rt.cx.shell.set_always_show_menu_bar(true);
    rt.poll_terminal_frame();
    rt.cx.shell.render();
    let menu_label = rt.cx.shell.menu_bar().sections[0].label.replace('&', "");
    assert_eq!(rt.cx.shell.terminal_view().grid.rows(), 28);
    assert!(
        rt.quick_edit_copy(Rect::new(0, 0, 100, 1))
            .contains(&menu_label)
    );
    rt.cx.shell.set_always_show_menu_bar(false);
    rt.poll_terminal_frame();
    rt.handle_input(&f3);
    assert!(rt.cx.shell.document().is_some() && !rt.cx.shell.terminal_visible());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.document().is_none() && rt.cx.shell.terminal_visible());
    rt.run_shell_command_in_terminal("sleep 0.5");
    rt.cx.shell.set_always_show_menu_bar(true);
    pump(&mut rt, &|rt| {
        rt.cx.shell.terminal_view().program_running && !keybar(rt).contains("Scrn")
    });
    assert_eq!(rt.cx.shell.terminal_view().grid.rows(), 30);
    assert!(
        !rt.quick_edit_copy(Rect::new(0, 0, 100, 1))
            .contains(&menu_label)
    );
    rt.cx.shell.set_always_show_menu_bar(false);
    rt.handle_input(&f3);
    assert!(rt.cx.shell.document().is_none() && rt.cx.shell.terminal_visible());
    pump(&mut rt, &|rt| {
        !rt.term.session().unwrap().is_command_running() && keybar(rt).contains("View")
    });
    assert_eq!(rt.cx.shell.terminal_view().grid.rows(), 29);
    rt.cx.shell.set_terminal_visible(false);
    let console_strip = |rt: &F9Runtime| rt.quick_edit_copy(Rect::new(0, 26, 100, 2));
    assert_eq!(rt.cx.shell.panel_console_lines(), 3);
    rt.run_shell_command_in_terminal("sleep 0.3; echo f9-ran-from-panels");
    assert!(rt.cx.shell.terminal_visible());
    pump(&mut rt, &|rt| {
        !rt.cx.shell.terminal_visible() && console_strip(rt).contains("f9-ran-from-panels")
    });
    assert!(!rt.cx.shell.terminal_visible());
    assert!(
        console_strip(&rt).contains("f9-ran-from-panels"),
        "{}",
        console_strip(&rt)
    );
    rt.cx.shell.set_panel_console_lines(0);
    rt.cx.shell.render();
    assert_eq!(rt.cx.shell.panel_console_lines(), 1);
    assert!(!console_strip(&rt).contains("f9-ran-from-panels"));
    let shell_line = |rt: &F9Runtime| {
        let transcript = rt.term.session().unwrap().transcript();
        transcript
            .lines()
            .map(str::trim_end)
            .rfind(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned()
    };
    let recalled = |rt: &F9Runtime| shell_line(rt).ends_with("echo f9-ran-from-panels");
    rt.term.session_mut().unwrap().send_text("\x1b[A").unwrap();
    pump(&mut rt, &|rt| recalled(rt));
    assert!(recalled(&rt), "{}", shell_line(&rt));
    rt.term.session_mut().unwrap().send_text("\x15").unwrap();
    pump(&mut rt, &|rt| !recalled(rt));
    assert!(!recalled(&rt), "{}", shell_line(&rt));
    rt.cx.shell.set_panel_console_lines(20);
    assert_eq!(rt.cx.shell.panel_console_lines(), 10);
    rt.cx.shell.set_panel_console_lines(3);

    rt.term
        .session_mut()
        .unwrap()
        .feed_bytes(b"\x1b]52;c;aGVsbG8=\x07");
    rt.poll_terminal_frame();
    assert_eq!(
        rt.cx.shell.dialogs().top().unwrap().title,
        "Terminal Clipboard"
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    rt.poll_terminal_frame();
    assert!(!rt.cx.shell.dialogs().is_open());
    assert!(rt.term.clipboard_queue_is_empty());

    rt.run_shell_command_in_terminal("exit");
    pump(&mut rt, &|rt| {
        rt.cx.shell.status_message().contains("Started a new shell")
    });
    let transcript = rt.term.session().unwrap().transcript();
    assert!(
        transcript.contains("Shell exited with status 0. Started a new shell in")
            && transcript.contains("Type 'exit f9' to quit F9."),
        "{transcript}"
    );
    assert!(!rt.term.session().unwrap().has_exited());
    rt.run_shell_command_in_terminal("cd inner");
    pump(&mut rt, &|rt| active_is(rt, &inner));
    assert!(active_is(&mut rt, &inner));

    rt.cx.shell.set_terminal_visible(false);
    rt.change_local_folder(PanelSide::Left, &left.to_string_lossy());
    let shell_kind = f9_mod_terminal::ShellLaunch::resolve("", &[]).kind();
    let shell_has_prompt = matches!(
        shell_kind,
        f9_mod_terminal::ShellKind::Zsh | f9_mod_terminal::ShellKind::Fish
    );
    let mirrored = |rt: &mut F9Runtime| {
        let shown = rt.quick_edit_copy(Rect::new(0, 28, 100, 1));
        let prompt = rt
            .term
            .session()
            .and_then(|term| term.prompt_for(&left))
            .map(|cells| cells.iter().map(|cell| cell.ch).collect::<String>());
        prompt.map_or(!shell_has_prompt, |prompt| {
            shown.starts_with(prompt.trim_end())
        })
    };
    pump(&mut rt, &mirrored);
    assert!(
        mirrored(&mut rt),
        "{}",
        rt.quick_edit_copy(Rect::new(0, 28, 100, 1))
    );
    rt.toggle_task_manager(PanelSide::Left);
    rt.step_frame();
    let shown = rt.quick_edit_copy(Rect::new(0, 28, 100, 1));
    assert!(mirrored(&mut rt) && !shown.contains("Processes"), "{shown}");
    rt.toggle_task_manager(PanelSide::Left);
    rt.step_frame();
    assert!(
        mirrored(&mut rt),
        "{}",
        rt.quick_edit_copy(Rect::new(0, 28, 100, 1))
    );
    let transcript = rt.term.session().unwrap().transcript();
    assert!(!transcript.contains("cd -- "), "{transcript}");
    if shell_kind != f9_mod_terminal::ShellKind::Posix {
        pump(&mut rt, &|rt| {
            let term = rt.term.session().unwrap();
            term.cwd() == Some(left.as_path()) && !term.program_running()
        });
        rt.term
            .session_mut()
            .unwrap()
            .run_shell_line("cd inner")
            .unwrap();
        pump(&mut rt, &|rt| active_is(rt, &inner));
        assert!(active_is(&mut rt, &inner));
    }

    check_root_shell(&mut rt, &base, &pump);

    let _ = fs::remove_dir_all(&base);
}

fn check_root_shell(
    rt: &mut F9Runtime,
    base: &Path,
    pump: &impl Fn(&mut F9Runtime, &dyn Fn(&mut F9Runtime) -> bool),
) {
    let report = base.join("root-shell.out");
    let inner = base.join("left").join("inner");
    let user = std::env::var("USER").unwrap_or_default();
    let idle = |rt: &mut F9Runtime| !rt.term.session().unwrap().is_command_running();
    let elevated = |rt: &mut F9Runtime| rt.term.session().unwrap().is_elevated();
    let run = |rt: &mut F9Runtime, command: &str| {
        pump(rt, &idle);
        rt.run_shell_command_in_terminal(command);
        pump(rt, &idle);
    };
    let environment = format!(
        "env | grep -E '^(F9_MARK|USER|SUDO_USER)=' | sort > '{}'",
        report.display()
    );

    rt.change_local_folder(PanelSide::Left, &base.join("left").to_string_lossy());
    run(rt, "export F9_MARK=mine");
    rt.cx.settings.system.sudo_enabled = true;
    rt.set_sudo_launcher_for_test(in_process_sudo_launcher(Arc::default()));
    rt.toggle_sudo_elevation();
    assert!(rt.sudo_session_active());
    pump(rt, &elevated);
    assert!(elevated(rt), "{}", rt.cx.shell.status_message());

    run(rt, &environment);
    assert_eq!(
        fs::read_to_string(&report).unwrap(),
        format!("SUDO_USER={user}\nUSER=root\n")
    );
    run(rt, "cd inner");
    pump(rt, &|rt| rt.active_dir_path() == inner);
    assert_eq!(rt.active_dir_path(), inner);
    rt.cx.shell.set_terminal_visible(false);
    rt.step_frame();
    let command_line = rt.quick_edit_copy(Rect::new(0, 28, 100, 1));
    assert!(command_line.starts_with("[root] "), "{command_line}");

    rt.run_shell_command_in_terminal("sleep 20");
    pump(rt, &|rt| {
        let term = rt.term.session().unwrap();
        term.holds_work() && term.program_running()
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    rt.toggle_sudo_elevation();
    let key = |rt: &mut F9Runtime, code, option| {
        rt.handle_input(&InputEvent::Key {
            code,
            modifiers: Modifiers {
                option,
                ..Modifiers::NONE
            },
        });
    };
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|dialog| dialog.kind),
        Some(DialogKind::DropElevation)
    );
    key(rt, KeyCode::Escape, false);
    assert!(rt.sudo_session_active() && elevated(rt));
    rt.toggle_sudo_elevation();
    key(rt, KeyCode::Char('s'), true);
    assert!(!rt.sudo_session_active() && !elevated(rt));

    run(
        rt,
        &format!("{environment}; pwd -P >> '{}'", report.display()),
    );
    assert_eq!(
        fs::read_to_string(&report).unwrap(),
        format!("F9_MARK=mine\nUSER={user}\n{}\n", inner.display())
    );

    rt.toggle_sudo_elevation();
    pump(rt, &elevated);
    run(rt, "exit");
    pump(rt, &|rt| !elevated(rt));
    assert!(!rt.sudo_session_active() && !elevated(rt));
    assert!(!rt.term.session().unwrap().has_exited());

    rt.cx.settings.system.sudo_password_expiration_secs = 1;
    rt.toggle_sudo_elevation();
    assert!(rt.sudo_session_active());
    pump(rt, &|rt| !rt.sudo_session_active() && !elevated(rt));
    assert!(!rt.sudo_session_active() && !elevated(rt));
    assert_eq!(
        rt.cx.shell.status_message(),
        "Administrator elevation expired"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn end_to_end_terminal_cmdline_usermenu_and_openwith() {
    use std::sync::Mutex;

    struct TestOpenWith {
        opened: Mutex<Vec<(PathBuf, Vec<PathBuf>)>>,
        revealed: Mutex<Vec<Vec<PathBuf>>>,
    }
    impl OpenWithProvider for TestOpenWith {
        fn applications_for_file(&self, _path: &Path) -> Vec<RegisteredApp> {
            vec![
                RegisteredApp {
                    display_name: "TextEdit".to_owned(),
                    bundle_path: PathBuf::from("/System/Applications/TextEdit.app"),
                    is_default: true,
                },
                RegisteredApp {
                    display_name: "Preview".to_owned(),
                    bundle_path: PathBuf::from("/System/Applications/Preview.app"),
                    is_default: false,
                },
            ]
        }
        fn open_files_with_app(&self, app: &Path, files: &[PathBuf]) -> io::Result<()> {
            self.opened
                .lock()
                .expect("lock")
                .push((app.to_path_buf(), files.to_vec()));
            Ok(())
        }
        fn reveal_in_finder(&self, paths: &[PathBuf]) -> io::Result<()> {
            self.revealed.lock().expect("lock").push(paths.to_vec());
            Ok(())
        }
    }

    let base = std::env::temp_dir().join(format!("f9-terminal-e2e-{}", std::process::id()));
    let left_dir = base.join("left");
    let right_dir = base.join("right");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&left_dir).expect("mkdir left");
    fs::create_dir_all(&right_dir).expect("mkdir right");
    fs::write(left_dir.join("notes.txt"), b"hello terminal").expect("write notes.txt");

    let provider = Arc::new(TestOpenWith {
        opened: Mutex::new(Vec::new()),
        revealed: Mutex::new(Vec::new()),
    });
    f9_mod_openwith::register_provider(provider.clone());

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        left_dir.clone(),
        right_dir.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    // Focus notes.txt (index 1 after "..")
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    });

    // 1. Open Files -> Open With via command dispatch, verify TextEdit + Reveal in Finder
    rt.dispatch_command(CommandId("action.open_with"));
    run_host_calls(&mut rt);
    let ow_screen = rt.quick_edit_copy(Rect::new(0, 0, 100, 30));
    assert!(ow_screen.contains("Open With") && ow_screen.contains("TextEdit"));
    // Press Enter to launch default app (TextEdit)
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    run_host_calls(&mut rt);
    assert_eq!(provider.opened.lock().expect("lock").len(), 1);
    assert_eq!(
        provider.opened.lock().expect("lock")[0].0,
        PathBuf::from("/System/Applications/TextEdit.app")
    );

    let chooser = record_host(&mut rt);
    rt.dispatch_command(CommandId("action.open_with"));
    run_host_calls(&mut rt);
    for code in [KeyCode::End, KeyCode::Up, KeyCode::Enter] {
        rt.handle_input(&InputEvent::Key {
            code,
            modifiers: Modifiers::NONE,
        });
    }
    run_host_calls(&mut rt);
    let request = *chooser.choosers.lock().unwrap().last().expect("a request");
    let chosen = Path::new("/Applications/Other.app");
    rt.application_chosen(request + 1, Some(chosen));
    run_host_calls(&mut rt);
    assert_eq!(provider.opened.lock().expect("lock").len(), 1);
    rt.application_chosen(request, Some(chosen));
    run_host_calls(&mut rt);
    assert_eq!(
        provider.opened.lock().expect("lock")[1].0,
        PathBuf::from("/Applications/Other.app")
    );
    assert!(rt.cx.shell.status_message().contains("Opened with"));

    // 2. F2 User Menu: run "Compare Folders" (F9 command) and verify LocationCommandStats increments
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(2),
        modifiers: Modifiers::NONE,
    });
    let um_screen = rt.quick_edit_copy(Rect::new(0, 0, 100, 30));
    assert!(um_screen.contains("User Menu") && um_screen.contains("Git Status"));
    // Select item #2 ("Compare Folders") and press Enter
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    let active_canon = rt.active_dir_path();
    assert_eq!(
        rt.cx.location_stats.count(&active_canon, "Compare Folders"),
        1
    );

    // 3. F3 records View History (Alt+F11)
    rt.focus_panel_entry(PanelSide::Left, "notes.txt");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(3),
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        rt.cx.shell.document().map(|d| d.mode),
        Some(DocumentMode::Viewer)
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(
        !rt.documents.view_history().is_empty(),
        "expected view history"
    );

    // 4. Ctrl+O isolated Terminal: zero theme PUA leakage, Command stays in F9, F12 switches screens
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('o'),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    });
    assert!(rt.cx.shell.terminal_visible());
    // Verify ZERO PUA glyphs (U+E000..=U+E0FF) in the rendered Ctrl+O CellGrid!
    for cell in rt.cx.shell.front_grid().cells() {
        assert!(
            !f9_contracts::CustomGlyph::is_custom_glyph(cell.codepoint),
            "Ctrl+O terminal leaked PUA glyph U+{:04X}",
            cell.codepoint
        );
    }
    // Multiline paste guard activates on newline paste
    assert!(rt.paste_text("echo one\necho two"));
    assert!(rt.cx.shell.terminal_view().pending_paste.is_some());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.terminal_view().pending_paste.is_none());

    let mut term = TerminalSession::headless(100, 30);
    for i in 0..70 {
        term.feed_bytes(format!("scroll-{i:02}\r\n").as_bytes());
    }
    rt.term.set_session(term);
    rt.step_frame();
    let none = Modifiers::NONE;
    let shift = Modifiers {
        shift: true,
        ..none
    };
    let option = Modifiers {
        right_option: true,
        ..none
    };
    let ctrl_shift = Modifiers {
        right_control: true,
        shift: true,
        ..none
    };
    let ctrl = Modifiers {
        control: true,
        ..none
    };
    let key = |rt: &mut F9Runtime, code, modifiers| {
        let handled = rt.handle_input(&InputEvent::Key { code, modifiers });
        run_host_calls(rt);
        handled
    };
    let viewport = Rect::new(0, 0, 100, 30);
    let top = Rect::new(0, 0, 100, 1);
    assert!(rt.quick_edit_copy(viewport).contains("scroll-69"));
    key(&mut rt, KeyCode::PageUp, shift);
    assert!(rt.quick_edit_copy(top).starts_with("scroll-13"));
    assert!(!rt.quick_edit_copy(viewport).contains("scroll-69"));
    rt.handle_input(&InputEvent::Scroll {
        col: 12,
        row: 9,
        delta_y: 1,
    });
    assert!(rt.quick_edit_copy(top).starts_with("scroll-12"));
    key(&mut rt, KeyCode::PageDown, shift);
    rt.handle_input(&InputEvent::Scroll {
        col: 12,
        row: 9,
        delta_y: -1,
    });
    assert!(rt.quick_edit_copy(top).starts_with("scroll-42"));

    key(&mut rt, KeyCode::Function(3), ctrl_shift);
    assert_eq!(rt.cx.shell.document().unwrap().mode, DocumentMode::Viewer);
    assert!(rt.quick_edit_copy(viewport).contains("Terminal Scrollback"));
    assert!(rt.quick_edit_copy(viewport).contains("scroll-69"));
    assert!(
        rt.documents
            .rope()
            .unwrap()
            .text()
            .starts_with("scroll-00\n")
    );
    key(&mut rt, KeyCode::Escape, none);
    assert!(rt.cx.shell.terminal_visible());

    rt.cx.last_copied_text = Some("first\nsecond".into());
    key(&mut rt, KeyCode::Char('v'), ctrl_shift);
    assert_eq!(
        rt.cx.shell.terminal_view().pending_paste.as_deref(),
        Some("first\nsecond")
    );
    assert!(rt.quick_edit_copy(top).contains("Paste Guard"));
    assert!(rt.paste_text("second paste"));
    assert_eq!(
        rt.cx.shell.terminal_view().pending_paste.as_deref(),
        Some("first\nsecond")
    );
    key(&mut rt, KeyCode::Enter, none);
    assert!(rt.cx.shell.terminal_view().pending_paste.is_none());

    rt.cx
        .shell
        .command_line_mut()
        .history
        .insert(0, "history one\nhistory two".into());
    rt.cx.shell.command_line_mut().set_input("panel draft");
    key(&mut rt, KeyCode::Function(8), option);
    assert_eq!(
        rt.cx.shell.dialogs().top().unwrap().title,
        "Command History"
    );
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(
        rt.cx.shell.terminal_view().pending_paste.as_deref(),
        Some("history one\nhistory two")
    );
    assert_eq!(rt.cx.shell.command_line().input, "panel draft");
    key(&mut rt, KeyCode::Escape, none);

    rt.panels.add_folder_history(
        0,
        FolderLocation::Local(right_dir.to_string_lossy().into_owned()),
    );
    key(&mut rt, KeyCode::Function(12), option);
    assert_eq!(rt.cx.shell.dialogs().top().unwrap().title, "Folder History");
    key(&mut rt, KeyCode::Enter, ctrl);
    assert!(rt.cx.shell.terminal_visible());
    assert_eq!(rt.cx.shell.command_line().input, "panel draft");
    key(&mut rt, KeyCode::Function(12), option);
    key(&mut rt, KeyCode::Enter, none);
    assert!(!rt.cx.shell.terminal_visible());
    assert_eq!(
        fs::canonicalize(rt.active_dir_path()).unwrap(),
        fs::canonicalize(&right_dir).unwrap()
    );
    key(&mut rt, KeyCode::Function(12), option);
    key(&mut rt, KeyCode::Enter, ctrl);
    let copied = rt.cx.shell.command_line().input.clone();
    assert!(copied.contains("right"), "{copied}");
    rt.cx.shell.command_line_mut().set_input("panel draft");
    key(&mut rt, KeyCode::Function(12), option);
    let grid = rt.cx.shell.front_grid();
    let cols = usize::from(grid.cols());
    let label: Vec<u32> = "Copy".chars().map(u32::from).collect();
    let at = grid
        .cells()
        .windows(label.len())
        .position(|cells| {
            cells
                .iter()
                .map(|cell| cell.codepoint)
                .eq(label.iter().copied())
        })
        .expect("the Copy button is drawn");
    rt.handle_input(&InputEvent::MouseDown {
        col: u16::try_from(at % cols).unwrap(),
        row: u16::try_from(at / cols).unwrap(),
        button: MouseButton::Left,
        modifiers: none,
    });
    assert!(!rt.cx.shell.dialogs().is_open());
    assert_eq!(rt.cx.shell.command_line().input, copied);
    rt.cx.shell.command_line_mut().set_input("panel draft");

    assert!(rt.open_pipe_document("Parked editor", "draft", DocumentMode::Editor));
    rt.handle_input(&InputEvent::Text("unsaved ".into()));
    key(&mut rt, KeyCode::Function(12), none);
    key(&mut rt, KeyCode::Down, none);
    key(&mut rt, KeyCode::Enter, none);
    assert!(rt.cx.shell.terminal_visible());
    key(&mut rt, KeyCode::Function(4), ctrl_shift);
    assert_eq!(rt.cx.shell.document().unwrap().mode, DocumentMode::Editor);
    assert!(rt.documents.path().is_none());
    rt.handle_input(&InputEvent::Text("edited transcript ".into()));
    key(&mut rt, KeyCode::Function(10), shift);
    assert_eq!(rt.cx.shell.dialogs().top().unwrap().title, "Save As");
    key(
        &mut rt,
        KeyCode::Char('a'),
        Modifiers {
            command: true,
            ..none
        },
    );
    let exported = base.join("scrollback.txt");
    assert!(rt.paste_text(exported.to_str().unwrap()));
    key(&mut rt, KeyCode::Enter, none);
    assert!(rt.cx.shell.terminal_visible());
    let saved = fs::read_to_string(&exported).unwrap();
    assert!(saved.starts_with("scroll-00\n") && saved.contains("edited transcript "));
    assert!(
        !rt.term
            .session()
            .unwrap()
            .transcript()
            .contains("edited transcript ")
    );
    assert_eq!(rt.cx.shell.document().unwrap().title, "Parked editor");
    assert_eq!(rt.documents.rope().unwrap().text(), "unsaved draft");
    key(&mut rt, KeyCode::Char('o'), ctrl);
    key(&mut rt, KeyCode::Escape, none);
    key(
        &mut rt,
        KeyCode::Char('d'),
        Modifiers {
            option: true,
            ..none
        },
    );
    key(&mut rt, KeyCode::Char('o'), ctrl);
    assert!(rt.cx.shell.terminal_visible());

    // F12 opens Screens switcher and selects "1. Panels" back to dual panels
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(12),
        modifiers: Modifiers::NONE,
    });
    assert!(
        rt.quick_edit_copy(Rect::new(0, 0, 100, 30))
            .contains("Screens")
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(!rt.cx.shell.terminal_visible());

    f9_mod_openwith::clear_registered_provider();
    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn end_to_end_archives_netfs_cross_module_and_task_manager() {
    let base = std::env::temp_dir().join(format!("f9-archives-e2e-{}", std::process::id()));
    let left_dir = base.join("left");
    let right_dir = base.join("right");
    let net_a = base.join("net_a");
    let net_b = base.join("net_b");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&left_dir).expect("mkdir left");
    fs::create_dir_all(&right_dir).expect("mkdir right");
    fs::create_dir_all(&net_a).expect("mkdir net_a");
    fs::create_dir_all(&net_b).expect("mkdir net_b");
    fs::write(left_dir.join("hello.txt"), b"hello archive + netfs").expect("write hello.txt");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        left_dir.clone(),
        right_dir.clone(),
        ConfigStore::from_root(base.join("config")),
    );

    // 1. Shift+F1 creates hello.zip in opposite (right) panel
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(1),
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    });
    // Confirm Create Archive dialog
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(
        right_dir.join("hello.zip").is_file(),
        "Shift+F1 must create hello.zip in opposite panel"
    );

    // 2. Switch to right panel, focus hello.zip, press Enter to enter ArchiveSession
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Tab,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.slot(PanelSide::Right).is_virtual());
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Right)
            .visible_entries
            .iter()
            .any(|e| e.name == "hello.txt")
    );

    // 3. Connect Left panel to NetFs (`file://...`), then F5 copy
    //    from ArchiveSession (Right) -> NetFsSession (Left) through Core staging!
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Tab,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.open_netfs_url_in_panel(PanelSide::Left, &format!("file://{}", net_a.display())));
    assert!(rt.slot(PanelSide::Left).is_virtual());

    // Switch back to ArchiveSession (Right), focus hello.txt, press F5 -> Enter to copy into NetFs (Left)
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Tab,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(5),
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.dialogs().is_open());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        fs::read(net_a.join("hello.txt")).expect("read staged archive -> netfs file"),
        b"hello archive + netfs"
    );

    // 4. NetFS <-> NetFS cross-module copy via Core staging
    assert!(rt.open_netfs_url_in_panel(PanelSide::Right, &format!("file://{}", net_b.display())));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Tab,
        modifiers: Modifiers::NONE,
    }); // Left = net_a
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    }); // hello.txt
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(5),
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        fs::read(net_b.join("hello.txt")).expect("read staged netfs -> netfs file"),
        b"hello archive + netfs"
    );

    fs::create_dir_all(net_a.join("sub")).expect("mkdir sub");
    fs::write(net_a.join("x.txt"), "top\n").expect("write top");
    fs::write(net_a.join("sub/x.txt"), "nested\n").expect("write nested");
    let hit = FindHit {
        path: net_a.join("sub/x.txt"),
        dir_label: "sub".to_owned(),
        name: "x.txt".to_owned(),
        size: 7,
        mtime_sec: 0,
        mode: 0o644,
        is_dir: false,
        matched_line: None,
        location: FindHitLocation::Remote {
            panel_title: String::new(),
            remote_dir: net_a.join("sub").display().to_string(),
            name: "x.txt".to_owned(),
        },
    };
    rt.open_find_hit_in_document(&hit, DocumentMode::Editor, false);
    let staged = rt
        .documents
        .path()
        .map(Path::to_path_buf)
        .expect("staged copy");
    assert!(rt.paste_text("edited "));
    rt.panels.close_virtual(PanelSide::Left);
    rt.refresh_panel(PanelSide::Left);
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(2),
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        fs::read_to_string(net_a.join("sub/x.txt")).unwrap(),
        "edited nested\n"
    );
    assert_eq!(fs::read_to_string(net_a.join("x.txt")).unwrap(), "top\n");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(10),
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.document().is_none());
    assert!(!staged.parent().unwrap().exists());

    rt.panels.close_virtual(PanelSide::Left);
    rt.panels.close_virtual(PanelSide::Right);
    rt.refresh_panel(PanelSide::Left);
    rt.refresh_panel(PanelSide::Right);
    let extract_dest = base.join("extracted");
    fs::create_dir_all(&extract_dest).expect("mkdir extracted");
    rt.panels.set_local(
        PanelSide::Left,
        LocalFsSession::open(extract_dest.clone()).ok(),
    );
    rt.refresh_panel(PanelSide::Left);
    rt.cx.shell.set_active_panel(PanelSide::Right);
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    }); // focus hello.zip
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(2),
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    });
    assert_eq!(
        rt.cx
            .shell
            .dialogs()
            .top()
            .map(|dialog| dialog.title.as_str()),
        Some("Extract Archive")
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    let deadline = Instant::now() + std::time::Duration::from_secs(3);
    while rt.jobs.is_running() && Instant::now() < deadline {
        rt.step_frame();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!rt.jobs.is_running());
    assert_eq!(
        fs::read(extract_dest.join("hello.txt")).expect("read extracted file"),
        b"hello archive + netfs"
    );
    check_background_and_abort(&mut rt);

    // 6. Ctrl+W Task Manager: list live macOS processes, inspect via F3, and kill a spawned
    //    /bin/sleep child process via F8 confirmation dialog!
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn /bin/sleep");
    let child_pid = child.id();

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('w'),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    });
    assert!(rt.slot(PanelSide::Right).is_virtual());
    let child_pid_i32 = i32::try_from(child_pid).expect("pid fits i32");
    let child_idx = rt
        .cx
        .shell
        .panel(PanelSide::Right)
        .visible_entries
        .iter()
        .position(|e| TaskManagerSession::parse_pid_from_entry(&e.name) == Some(child_pid_i32))
        .expect("Task Manager must list spawned sleep child");
    rt.cx.shell.panel_mut(PanelSide::Right).cursor = child_idx;
    assert!(rt.cx.shell.panel(PanelSide::Right).is_process_list());

    // Ctrl+R reads the list again and stays on the same process.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('r'),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    });
    assert_eq!(
        rt.cx
            .shell
            .panel(PanelSide::Right)
            .focused_entry()
            .and_then(|e| TaskManagerSession::parse_pid_from_entry(&e.name)),
        Some(child_pid_i32)
    );

    // Inspect with F3 -> DocumentView Viewer shows PID report
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(3),
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.document().is_some());
    assert!(
        rt.quick_edit_copy(Rect::new(0, 0, 100, 12))
            .contains(&format!("PID:               {child_pid}"))
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });

    // Terminate with F8 -> confirmation dialog -> Enter
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(8),
        modifiers: Modifiers::NONE,
    });
    let confirm_text = rt.quick_edit_copy(Rect::new(0, 0, 100, 30));
    assert!(confirm_text.contains("Terminate Process"));
    assert!(
        confirm_text.contains("Kill (SIGTERM)") && confirm_text.contains("Force Kill (SIGKILL)")
    );
    assert!(
        rt.cx
            .shell
            .dialogs()
            .top()
            .is_some_and(|dialog| dialog.warning_style)
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });

    let mut exited = false;
    for _ in 0..40 {
        if child.try_wait().expect("try_wait").is_some() {
            exited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    if !exited {
        let _ = child.kill();
    }
    let _ = child.wait();
    assert!(
        exited,
        "F8 confirmation dialog must terminate child process"
    );

    check_followed_links(&mut rt, &extract_dest);
    check_silent_server(&mut rt, &base.join("silent"));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn applied_themes_survive_a_reload_and_follow_the_macos_appearance() {
    let profile = std::env::temp_dir().join(format!("f9-theme-snapshot-{}", std::process::id()));
    fs::create_dir_all(&profile).expect("create profile");
    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        profile.clone(),
        profile.clone(),
        ConfigStore::from_root(profile.clone()),
    );
    let always = ThemeSlot::Always;
    let gold = rt.load_theme(always, "F9 Gold").expect("load preset").spec;
    assert!(!rt.set_dark_appearance(true));
    rt.preview_theme_spec(always, gold.clone());
    let mut settings = rt.cx.settings.clone();
    "F9 Gold".clone_into(&mut settings.interface.theme);
    rt.commit_settings(settings).expect("apply preset");
    assert_eq!(rt.cx.settings.interface.theme, "F9 Gold");
    let snapshot = rt
        .cx
        .config_store
        .load_settings()
        .unwrap()
        .active_theme
        .unwrap();
    assert_eq!(snapshot.appearance, gold);

    let mut edited = gold.clone();
    edited.manifest.font.size = Some(19);
    rt.preview_theme_spec(always, edited);
    assert_eq!(
        rt.cx.config_store.load_settings().unwrap().interface.theme,
        "F9 Gold"
    );
    rt.commit_settings(rt.cx.settings.clone())
        .expect("apply edited theme");
    let snapshot = rt
        .cx
        .config_store
        .load_settings()
        .unwrap()
        .active_theme
        .unwrap();
    assert_eq!(snapshot.appearance.manifest.name, USER_CUSTOM_THEME_NAME);
    assert_eq!(snapshot.source_name, "F9 Gold");
    assert_eq!(snapshot.appearance.manifest.font.size, Some(19));
    assert!(!profile.join("themes/User Custom.toml").exists());

    let mut light = rt.load_theme(ThemeSlot::Light, "NU8").expect("NU8").spec;
    light.manifest.font.size = Some(21);
    rt.preview_theme_spec(ThemeSlot::Light, light);
    let nu8 = rt.load_theme(ThemeSlot::Dark, "NU8").expect("NU8").spec;
    rt.preview_theme_spec(ThemeSlot::Dark, nu8);
    let mut settings = rt.cx.settings.clone();
    settings.interface.theme_follows_system = true;
    "NU8".clone_into(&mut settings.interface.light_theme);
    rt.commit_settings(settings).expect("follow macOS");
    assert_eq!(rt.theme_slot(), ThemeSlot::Dark);
    assert_eq!(rt.displayed_theme().spec, gold);

    rt.preview_theme_spec(ThemeSlot::Dark, snapshot.appearance.clone());
    assert!(rt.set_dark_appearance(false));
    assert_eq!(rt.displayed_theme().spec, snapshot.appearance);
    rt.revert_theme_preview();
    assert_eq!(rt.console_font().1, Some(21));

    rt.extra_theme_roots.clear();
    rt.set_config_root(profile.clone());
    let edited_light = rt.displayed_theme().clone();
    assert_eq!(edited_light.source_name, "NU8");
    assert_eq!(edited_light.spec.manifest.name, USER_CUSTOM_THEME_NAME);
    assert!(rt.set_dark_appearance(true));
    assert_eq!(rt.displayed_theme().spec, gold);
    let mut settings = rt.cx.settings.clone();
    settings.panels.show_hidden = false;
    rt.commit_settings(settings).expect("commit in dark mode");
    assert!(rt.set_dark_appearance(false));
    assert_eq!(rt.displayed_theme().spec, edited_light.spec);

    let mut settings = rt.cx.settings.clone();
    settings.interface.theme_follows_system = false;
    rt.commit_settings(settings).expect("stop following macOS");
    assert_eq!(rt.settings().interface.theme, USER_CUSTOM_THEME_NAME);
    assert_eq!(rt.displayed_theme().spec, snapshot.appearance);
    assert_eq!(rt.console_font().1, Some(19));
    assert!(
        rt.theme_catalog()
            .iter()
            .any(|(entry, _)| entry.name == USER_CUSTOM_THEME_NAME)
    );
    fs::remove_dir_all(&profile).expect("remove test profile");
}

#[test]
#[allow(clippy::too_many_lines)]
fn end_to_end_config_round_trip_and_live_theme_preview_revert() {
    let base = std::env::temp_dir().join(format!("f9-config-e2e-{}", std::process::id()));
    let cfg_root = base.join("config");
    let left_dir = base.join("left");
    let right_dir = base.join("right");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&cfg_root).expect("mkdir cfg");
    fs::create_dir_all(&left_dir).expect("mkdir left");
    fs::create_dir_all(&right_dir).expect("mkdir right");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        left_dir.clone(),
        right_dir.clone(),
        ConfigStore::from_root(cfg_root.clone()),
    );

    // 1. Snapshot includes bundled themes, settings, user menu, and About diagnostics
    assert!(rt.theme_catalog().len() >= 3);
    assert_eq!(rt.module_count(), 7);
    let active = rt.displayed_theme().spec.clone();
    assert_eq!(active.manifest.name, "F9 Classic");
    let without_files = crate::theme::RuntimeTheme::from_settings(
        &AppSettings::default(),
        ThemeSlot::Always,
        &f9_core::ThemeLoader::new(Vec::new()),
        &cfg_root,
    );
    assert_eq!(without_files.spec, active);
    assert!(rt.settings().interface.blink_input_cursor);

    // 2. Live theme preview changes panel background RGB immediately, and Cancel reverts cleanly
    let orig_bg = rt.cx.shell.front_grid().cells()[0].bg;
    let mut preview_spec = active;
    preview_spec.colors.ui.insert(
        "Panel.Box".to_owned(),
        f9_contracts::ThemeColorPair {
            fg: "#FFE066".to_owned(),
            bg: "#112233".to_owned(),
        },
    );
    rt.preview_theme_spec(ThemeSlot::Always, preview_spec.clone());
    let preview_bg = rt.cx.shell.front_grid().cells()[0].bg;
    assert_eq!(preview_bg, f9_contracts::RgbColor::rgb(0x11, 0x22, 0x33));
    assert_ne!(preview_bg, orig_bg);

    rt.revert_theme_preview();
    let reverted_bg = rt.cx.shell.front_grid().cells()[0].bg;
    assert_eq!(reverted_bg, orig_bg);

    "My Custom Theme".clone_into(&mut preview_spec.manifest.name);
    let saved_file = rt
        .save_user_theme_spec(ThemeSlot::Always, &preview_spec, Some("F9 Classic"))
        .expect("save user theme");
    assert!(saved_file.is_file());
    assert_eq!(
        saved_file.file_name().and_then(|n| n.to_str()),
        Some("My Custom Theme.toml")
    );
    assert_eq!(
        rt.cx.shell.front_grid().cells()[0].bg,
        f9_contracts::RgbColor::rgb(0x11, 0x22, 0x33)
    );

    // 4. Commit Settings, Sites (Keychain ref only), Associations, and UserMenu through ConfigStore
    let mut new_settings = rt.cx.settings.clone();
    "My Custom Theme".clone_into(&mut new_settings.interface.theme);
    new_settings.editor.tab_size = 2;
    new_settings.terminal.scrollback_lines = 25_000;
    new_settings.panels.show_hidden = false;
    new_settings.interface.show_menu_bar = true;
    new_settings.interface.panel_console_lines = 5;
    new_settings.interface.blink_input_cursor = false;
    new_settings.interface.input_cursor_shape = f9_contracts::InputCursorShape::Block;
    new_settings.terminal.prompt_format = "F9 $u$g ".to_owned();
    rt.commit_settings(new_settings.clone())
        .expect("commit settings");
    assert!(rt.cx.shell.always_show_menu_bar());
    assert_eq!(rt.cx.shell.panel_console_lines(), 5);
    assert!(!rt.cx.shell.panel(PanelSide::Left).show_hidden);

    let sites = SitesFile {
        schema: f9_contracts::CONFIG_SCHEMA_VERSION,
        sites: vec![f9_contracts::NetFsSite {
            name: "Local Test".to_owned(),
            protocol: f9_contracts::NetFsProtocol::File,
            host: "localhost".to_owned(),
            port: None,
            username: None,
            remote_path: left_dir.display().to_string(),
            pinned: true,
            keychain_account: Some("f9-site-local-test".to_owned()),
        }],
    };
    rt.commit_sites(sites.clone()).expect("commit sites");
    assert!(rt.connect_saved_site("Local Test"));
    assert!(rt.slot(PanelSide::Left).is_virtual());

    let assoc = AssociationsFile {
        schema: f9_contracts::CONFIG_SCHEMA_VERSION,
        rules: vec![f9_contracts::FileAssociation {
            description: "Markdown".to_owned(),
            mask: "*.md".to_owned(),
            execute: Some("open !.!".to_owned()),
            view: None,
            edit: None,
            alternate_view: None,
            alternate_edit: None,
        }],
    };
    rt.commit_associations(assoc.clone())
        .expect("commit associations");

    let menu = UserMenuFile {
        schema: f9_contracts::CONFIG_SCHEMA_VERSION,
        items: vec![UserMenuItem {
            label: "Build Rust".to_owned(),
            hotkey: Some('B'),
            command: Some("cargo check".to_owned()),
            f9_command: None,
            children: Vec::new(),
        }],
    };
    rt.commit_user_menu(menu.clone()).expect("commit user menu");

    // 5. Fresh F9Runtime pointed at cfg_root reloads every single persisted setting and user theme
    let mut rt2 = F9Runtime::with_config_store(
        100,
        30,
        None,
        left_dir,
        right_dir,
        ConfigStore::from_root(cfg_root),
    );
    let reloaded = rt2.settings();
    assert_eq!(reloaded.editor.tab_size, 2);
    assert_eq!(reloaded.terminal.scrollback_lines, 25_000);
    assert!(!reloaded.interface.blink_input_cursor);
    assert_eq!(
        reloaded.interface.input_cursor_shape,
        f9_contracts::InputCursorShape::Block
    );
    let cursor = input_cursor_index(&rt2).expect("command line cursor");
    for _ in 0..10 {
        rt2.cx.shell.step_tick();
    }
    assert_eq!(input_cursor_index(&rt2), Some(cursor));
    let user = std::env::var("USER").unwrap_or_default();
    assert!(
        rt2.quick_edit_copy(Rect::new(0, 28, 100, 1))
            .starts_with(&format!("F9 {user}>"))
    );
    assert_eq!(rt2.settings().interface.theme, "My Custom Theme");
    assert_eq!(rt2.sites().sites.len(), 1);
    assert_eq!(rt2.associations().rules.len(), 1);
    assert_eq!(rt2.user_menu().items.len(), 1);
    assert!(
        rt2.theme_catalog()
            .iter()
            .any(|(theme, own)| theme.name == "My Custom Theme" && *own)
    );
    // With `show_menu_bar = true`, row 0 is the MenuBar and row 1 is the panel top border.
    assert_eq!(
        rt2.cx.shell.front_grid().cells()[100].bg,
        f9_contracts::RgbColor::rgb(0x11, 0x22, 0x33)
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn insert_numpad_selection_and_focus_reset() {
    // Insert selects focused file without typing into command line; KeypadMultiply inverts selection;
    //    FocusChanged(false) clears active panel quick search.
    let base = std::env::temp_dir().join(format!("f9-input-trans-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temp dir");
    fs::write(base.join("a.txt"), "aaa").expect("write a");
    fs::write(base.join("b.txt"), "bbb").expect("write b");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        base.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Insert,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(rt.cx.shell.active_panel_state().selected.len(), 1);
    assert!(rt.cx.shell.command_line().is_empty());

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::KeypadMultiply,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(rt.cx.shell.active_panel_state().selected.len(), 1);

    let key =
        |rt: &mut F9Runtime, code, modifiers| rt.handle_input(&InputEvent::Key { code, modifiers });
    let option = Modifiers {
        option: true,
        ..Modifiers::NONE
    };
    fs::create_dir(base.join("_sub")).expect("create sub");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('r'),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    });
    for (query, end, dir) in [
        ("B.t", KeyCode::Escape, &base),
        ("B.tz", KeyCode::Enter, &base),
        ("_s", KeyCode::Enter, &base.join("_sub")),
    ] {
        key(&mut rt, KeyCode::Char('a'), option);
        rt.handle_input(&InputEvent::ModifiersChanged(Modifiers::NONE));
        key(&mut rt, KeyCode::Backspace, Modifiers::NONE);
        rt.handle_input(&InputEvent::Text(query[..1].into()));
        for ch in query[1..].chars() {
            key(&mut rt, KeyCode::Char(ch), Modifiers::NONE);
        }
        let panel = rt.cx.shell.active_panel_state();
        assert_eq!(panel.quick_search.as_deref(), Some(query));
        let found = if query == "_s" { "_sub" } else { "b.txt" };
        assert_eq!(panel.focused_entry().unwrap().name, found);
        key(&mut rt, end, Modifiers::NONE);
        let shell = &rt.cx.shell;
        assert!(shell.active_panel_state().quick_search.is_none());
        assert!(shell.command_line().is_empty() && !shell.dialogs().is_open());
        let shown = fs::canonicalize(&shell.active_panel_state().title).unwrap();
        assert_eq!(shown, fs::canonicalize(dir).unwrap());
    }
    key(&mut rt, KeyCode::Enter, Modifiers::NONE);
    key(&mut rt, KeyCode::Char('b'), option);
    key(&mut rt, KeyCode::Up, Modifiers::NONE);
    let panel = rt.cx.shell.active_panel_state();
    assert!(panel.quick_search.is_none());
    assert_eq!(panel.focused_entry().unwrap().name, "a.txt");

    // Quick search is cleared on focus loss.
    key(&mut rt, KeyCode::Char('a'), option);
    assert!(rt.cx.shell.active_panel_state().quick_search.is_some());
    let search_caret = input_cursor_index(&rt).expect("quick search caret");
    assert_eq!(
        rt.cx.shell.front_grid().cells()[search_caret - 1].codepoint,
        u32::from('a')
    );
    rt.handle_input(&InputEvent::FocusChanged(false));
    assert!(rt.cx.shell.active_panel_state().quick_search.is_none());

    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn global_window_shortcuts_panel_layout_and_chrome_toggles() {
    let base = std::env::temp_dir().join(format!("f9-layout-chrome-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temp dir");
    let sample_file = base.join("sample.rs");
    fs::write(&sample_file, "fn main() {}\n").expect("write sample");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        base.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    let ui = record_host(&mut rt);
    let asked = || std::mem::take(&mut *ui.actions.lock().unwrap());

    let alt = Modifiers {
        option: true,
        ..Modifiers::NONE
    };
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::NONE
    };
    let ctrl_shift = Modifiers {
        control: true,
        shift: true,
        ..Modifiers::NONE
    };
    let keybar = Rect::new(0, 29, 100, 1);
    assert!(rt.handle_input(&InputEvent::ModifiersChanged(Modifiers {
        control: true,
        right_control: true,
        ..Modifiers::NONE
    })));
    let row = rt.quick_edit_copy(keybar);
    for label in ["Left", "Name", "Size", "Owner", "Sort"] {
        assert!(row.contains(label), "{label} missing from {row:?}");
    }
    assert!(!row.contains("Cmds"));
    let press = InputEvent::MouseDown {
        col: 42,
        row: 29,
        button: MouseButton::Left,
        modifiers: ctrl,
    };
    let release = InputEvent::MouseUp {
        col: 42,
        row: 29,
        button: MouseButton::Left,
    };
    rt.handle_input(&press);
    rt.handle_input(&InputEvent::MouseUp {
        col: 50,
        row: 29,
        button: MouseButton::Left,
    });
    assert_eq!(
        rt.cx.shell.active_panel_state().sort_mode,
        f9_tui::SortMode::Name
    );
    rt.handle_input(&press);
    rt.handle_input(&release);
    assert_eq!(
        rt.cx.shell.active_panel_state().sort_mode,
        f9_tui::SortMode::Size
    );
    rt.handle_input(&InputEvent::ModifiersChanged(ctrl_shift));
    let row = rt.quick_edit_copy(keybar);
    assert!(row.contains("RawV") && !row.contains("Sort"));
    rt.handle_input(&InputEvent::ModifiersChanged(Modifiers {
        option: true,
        ..ctrl_shift
    }));
    assert!(!rt.quick_edit_copy(keybar).contains("Raw Vi"));
    rt.handle_input(&InputEvent::ModifiersChanged(Modifiers::NONE));
    assert!(rt.quick_edit_copy(keybar).contains("Cmds"));

    rt.handle_input(&InputEvent::MouseDown {
        col: 99,
        row: 29,
        button: MouseButton::Right,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::MouseUp {
        col: 99,
        row: 29,
        button: MouseButton::Right,
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().expect("folder history").title,
        "Folder History"
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });

    let left_press = |rt: &mut F9Runtime, row: u16, modifiers: Modifiers| {
        rt.handle_input(&InputEvent::MouseDown {
            col: 3,
            row,
            button: MouseButton::Left,
            modifiers,
        });
        rt.handle_input(&InputEvent::MouseUp {
            col: 3,
            row,
            button: MouseButton::Left,
        });
        rt.take_quick_edit_request()
    };
    assert!(left_press(&mut rt, 28, alt));
    assert!(!rt.take_quick_edit_request());
    assert!(!left_press(&mut rt, 28, ctrl));
    assert!(!left_press(&mut rt, 5, Modifiers::NONE));
    rt.cx.shell.set_terminal_visible(true);
    assert!(left_press(&mut rt, 5, Modifiers::NONE));
    rt.cx.shell.set_terminal_visible(false);
    let whole = |row: u16| rt.quick_edit_copy(Rect::new(0, row, 100, 1));
    let (top, middle, bottom) = (whole(1), whole(2), whole(3));
    let reading = rt.screen_selection_copy(&ScreenSelection {
        anchor: (4, 3),
        current: (10, 1),
        block: false,
    });
    let tail: String = top.chars().skip(10).collect();
    let head: String = bottom.chars().take(5).collect();
    assert_eq!(reading, format!("{tail}\n{middle}\n{}", head.trim_end()));
    let block = rt.screen_selection_copy(&ScreenSelection {
        anchor: (4, 3),
        current: (10, 1),
        block: true,
    });
    assert_eq!(block, rt.quick_edit_copy(Rect::new(4, 1, 7, 3)));

    // 1. Global Alt+F9 (zoom/maximize) and Alt+Enter (fullscreen) in dual panels.
    asked();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(9),
        modifiers: alt,
    });
    run_host_calls(&mut rt);
    assert_eq!(asked(), [UiAction::ToggleMaximized]);

    asked();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: alt,
    });
    run_host_calls(&mut rt);
    assert_eq!(asked(), [UiAction::ToggleFullscreen]);

    // 2. Global Alt+F9 and Alt+Enter remain active inside modal dialogs without closing them.
    rt.open_sample_copy_dialog();
    assert!(rt.cx.shell.dialogs().is_open());
    asked();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(9),
        modifiers: alt,
    });
    run_host_calls(&mut rt);
    assert_eq!(asked(), [UiAction::ToggleMaximized]);
    assert!(rt.cx.shell.dialogs().is_open());
    asked();
    rt.execute_command_line("exit F9");
    run_host_calls(&mut rt);
    assert_eq!(asked(), [UiAction::Quit]);
    assert!(rt.term.session().is_none());
    // Typed at the shell prompt of the full-screen terminal it quits too.
    asked();
    rt.show_terminal();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let mut typed = false;
    let quit = || ui.actions.lock().unwrap().contains(&UiAction::Quit);
    while !quit() && std::time::Instant::now() < deadline {
        rt.step_frame();
        run_host_calls(&mut rt);
        let term = rt.term.session_mut().unwrap();
        if !typed && term.hooks_installed() {
            typed = term.send_text("exit f9\r").is_ok();
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    run_host_calls(&mut rt);
    assert_eq!(asked(), [UiAction::Quit]);
    rt.cx.shell.set_terminal_visible(false);
    asked();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: alt,
    });
    run_host_calls(&mut rt);
    assert_eq!(asked(), [UiAction::ToggleFullscreen]);
    assert!(rt.cx.shell.dialogs().is_open());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(!rt.cx.shell.dialogs().is_open());

    // 3. Global Alt+F9 and Alt+Enter work inside DocumentView, plus Ctrl+B / Ctrl+Shift+B chrome toggles.
    assert!(rt.open_document(&sample_file, DocumentMode::Viewer, None));
    asked();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(9),
        modifiers: alt,
    });
    run_host_calls(&mut rt);
    assert_eq!(asked(), [UiAction::ToggleMaximized]);
    asked();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: alt,
    });
    run_host_calls(&mut rt);
    assert_eq!(asked(), [UiAction::ToggleFullscreen]);

    let full_rect = Rect::new(0, 0, 100, 30);
    let doc_before = rt.quick_edit_copy(full_rect);
    assert!(doc_before.contains("sample.rs") && doc_before.contains("Wrap"));
    rt.handle_input(&InputEvent::ModifiersChanged(Modifiers {
        right_option: true,
        ..Modifiers::NONE
    }));
    assert!(rt.quick_edit_copy(keybar).contains("Prev"));
    assert!(!rt.quick_edit_copy(keybar).contains("Wrap"));
    rt.handle_input(&InputEvent::FocusChanged(false));
    assert!(rt.quick_edit_copy(keybar).contains("Wrap"));

    // Ctrl+B hides keybar in DocumentView; Ctrl+Shift+B hides top titlebar in DocumentView.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('b'),
        modifiers: ctrl,
    });
    assert!(!rt.cx.shell.show_key_bar());
    assert!(
        !rt.quick_edit_copy(Rect::new(0, 29, 100, 1))
            .contains("Wrap")
    );

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('B'),
        modifiers: ctrl_shift,
    });
    assert!(!rt.cx.shell.show_title_bar());
    assert!(
        !rt.quick_edit_copy(Rect::new(0, 0, 100, 1))
            .contains("sample.rs")
    );

    // Restore keybar & titlebar and close DocumentView.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('b'),
        modifiers: ctrl,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('B'),
        modifiers: ctrl_shift,
    });
    assert!(rt.cx.shell.show_key_bar() && rt.cx.shell.show_title_bar());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.document().is_none());

    // 4. Panel layout & visibility shortcuts: Ctrl+F1, Ctrl+F2, Ctrl+P, Ctrl+,, Ctrl+B, Ctrl+Shift+B.
    assert!(
        rt.cx.shell.panel_visible(PanelSide::Left) && rt.cx.shell.panel_visible(PanelSide::Right)
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(1),
        modifiers: ctrl,
    });
    assert!(
        !rt.cx.shell.panel_visible(PanelSide::Left) && rt.cx.shell.panel_visible(PanelSide::Right)
    );
    assert_eq!(rt.cx.shell.active_panel(), PanelSide::Right);
    let half_text = |rt: &F9Runtime, col: u16| rt.quick_edit_copy(Rect::new(col, 1, 50, 20));
    assert!(half_text(&rt, 0).trim().is_empty(), "{}", half_text(&rt, 0));
    assert!(!half_text(&rt, 50).trim().is_empty());

    let ctrl_key = |rt: &mut F9Runtime, code: KeyCode| {
        rt.handle_input(&InputEvent::Key {
            code,
            modifiers: ctrl,
        });
    };
    let visible = |rt: &F9Runtime| {
        [PanelSide::Left, PanelSide::Right].map(|side| rt.cx.shell.panel_visible(side))
    };
    ctrl_key(&mut rt, KeyCode::Function(2));
    assert!(rt.cx.shell.terminal_visible());
    assert_eq!(visible(&rt), [true, true]);
    ctrl_key(&mut rt, KeyCode::Function(1));
    assert!(!rt.cx.shell.terminal_visible());
    assert_eq!(visible(&rt), [true, false]);
    assert_eq!(rt.cx.shell.active_panel(), PanelSide::Left);
    let left_dir = rt.active_dir_path();
    ctrl_key(&mut rt, KeyCode::Char('u'));
    assert_eq!(visible(&rt), [false, true]);
    assert_eq!(rt.cx.shell.active_panel(), PanelSide::Right);
    assert_eq!(rt.active_dir_path(), left_dir);
    rt.dispatch_command(CommandId("panel.swap_panels"));
    assert_eq!(visible(&rt), [true, false]);
    assert_eq!(rt.active_dir_path(), left_dir);
    ctrl_key(&mut rt, KeyCode::Char('l'));
    assert_eq!(visible(&rt), [true, true]);
    assert_eq!(
        rt.cx.shell.panel(PanelSide::Right).view_mode,
        PanelViewMode::Info
    );
    for _ in 0..500 {
        rt.step_frame();
        if !rt.cx.shell.panel(PanelSide::Right).info.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let info = &rt.cx.shell.panel(PanelSide::Right).info;
    assert!(info.iter().any(|section| section.title == "Memory"));
    assert!(info.iter().any(|section| {
        section.rows.contains(&f9_contracts::InfoRow::Path(
            "Folder".into(),
            left_dir.to_string_lossy().into_owned(),
        ))
    }));
    ctrl_key(&mut rt, KeyCode::Char('l'));
    assert_eq!(
        rt.cx.shell.panel(PanelSide::Right).view_mode,
        PanelViewMode::Full
    );
    for (command, mode) in [
        ("panel.right_info", PanelViewMode::Info),
        ("panel.right_info", PanelViewMode::Full),
        ("panel.right_quick_view", PanelViewMode::QuickView),
        ("panel.right_tree", PanelViewMode::Tree),
        ("panel.right_tree", PanelViewMode::Full),
    ] {
        rt.dispatch_command(CommandId(command));
        assert_eq!(
            rt.cx.shell.panel(PanelSide::Right).view_mode,
            mode,
            "{command}"
        );
    }
    rt.dispatch_command(CommandId("panel.left_refresh"));
    ctrl_key(&mut rt, KeyCode::Char('p'));
    assert_eq!(visible(&rt), [true, false]);
    rt.dispatch_command(CommandId("panel.right_toggle"));
    assert_eq!(visible(&rt), [true, true]);
    rt.dispatch_command(CommandId("panel.right_toggle"));
    assert_eq!(visible(&rt), [true, false]);
    ctrl_key(&mut rt, KeyCode::Char('o'));
    assert!(rt.cx.shell.terminal_visible());
    ctrl_key(&mut rt, KeyCode::Char('o'));
    assert!(!rt.cx.shell.terminal_visible());
    assert_eq!(visible(&rt), [true, false]);
    ctrl_key(&mut rt, KeyCode::Char('p'));
    assert_eq!(visible(&rt), [true, true]);

    // Ctrl+F2 hides right panel -> active panel switches to Left.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(2),
        modifiers: ctrl,
    });
    assert!(
        rt.cx.shell.panel_visible(PanelSide::Left) && !rt.cx.shell.panel_visible(PanelSide::Right)
    );
    assert_eq!(rt.cx.shell.active_panel(), PanelSide::Left);

    // Restore right panel and toggle horizontal split (Ctrl+,).
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(2),
        modifiers: ctrl,
    });
    assert!(!rt.cx.shell.horizontal_split());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char(','),
        modifiers: ctrl,
    });
    assert!(rt.cx.shell.horizontal_split());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char(','),
        modifiers: ctrl,
    });
    assert!(!rt.cx.shell.horizontal_split());

    // Ctrl+B hides bottom keybar in Panels; Ctrl+Shift+B hides panel titles.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('b'),
        modifiers: ctrl,
    });
    assert!(!rt.cx.shell.show_key_bar());
    assert!(
        !rt.quick_edit_copy(Rect::new(0, 29, 100, 1))
            .contains("Cmds")
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('b'),
        modifiers: ctrl,
    });
    assert!(rt.cx.shell.show_key_bar());
    assert!(
        rt.quick_edit_copy(Rect::new(0, 29, 100, 1))
            .contains("Cmds")
    );
    assert!(rt.open_document(&sample_file, DocumentMode::Editor, None));
    rt.handle_input(&InputEvent::ModifiersChanged(ctrl));
    assert!(rt.quick_edit_copy(keybar).contains("Repl"));
    rt.handle_input(&InputEvent::MouseDown {
        col: 50,
        row: 29,
        button: MouseButton::Left,
        modifiers: ctrl,
    });
    rt.handle_input(&InputEvent::MouseUp {
        col: 50,
        row: 29,
        button: MouseButton::Left,
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().expect("replace dialog").title,
        "Find / Replace"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn group_selection_masks_filter_path_clipboard_and_quick_nav() {
    let base = std::env::temp_dir().join(format!("f9-panel-nav-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let left_dir = base.join("left");
    let right_dir = base.join("right");
    let sub_dir = left_dir.join("sub");
    fs::create_dir_all(&sub_dir).expect("create sub");
    fs::create_dir_all(&right_dir).expect("create right");
    fs::write(left_dir.join("alpha.rs"), "fn alpha() {}").expect("alpha");
    fs::write(left_dir.join("beta.rs"), "fn beta() {}").expect("beta");
    fs::write(left_dir.join("notes.txt"), "hello").expect("notes");
    fs::write(sub_dir.join("inside.txt"), "inside").expect("inside");
    fs::write(sub_dir.join("notes.txt"), "other notes").expect("child notes");
    fs::create_dir(sub_dir.join("sub")).expect("create same-named child");

    // Create a real zip archive to verify Ctrl+PgDn opens archives even with non-empty CommandLine.
    let zip_path = left_dir.join("pack.zip");
    f9_mod_arc::create_archive(
        &zip_path,
        ArchiveFormat::Zip,
        &left_dir,
        &["notes.txt".to_owned(), "sub".to_owned()],
        None,
    )
    .expect("create zip");

    let left_canon = fs::canonicalize(&left_dir).expect("canon left");
    let right_canon = fs::canonicalize(&right_dir).expect("canon right");
    let mut rt = F9Runtime::with_config_store(
        110,
        32,
        None,
        left_dir.clone(),
        right_dir.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::NONE
    };
    let alt = Modifiers {
        option: true,
        ..Modifiers::NONE
    };
    let shift = Modifiers {
        shift: true,
        ..Modifiers::NONE
    };
    let alt_shift = Modifiers {
        option: true,
        shift: true,
        ..Modifiers::NONE
    };
    let ctrl_alt = Modifiers {
        control: true,
        option: true,
        ..Modifiers::NONE
    };

    // 1. Num + opens "Select Group" dialog -> mask "*.rs" selects alpha.rs and beta.rs.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::KeypadPlus,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Select Group")
    );
    // Clear default "*" with Backspace and type "*.rs" then Enter.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Backspace,
        modifiers: Modifiers::NONE,
    });
    rt.handle_input(&InputEvent::Text("*.rs".to_owned()));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(rt.cx.shell.panel(PanelSide::Left).selected.len(), 2);
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .selected
            .contains("alpha.rs")
    );
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .selected
            .contains("beta.rs")
    );

    // 2. Num - opens "Unselect Group" dialog -> mask "alpha.*" unselects alpha.rs.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::KeypadMinus,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Unselect Group")
    );
    for _ in 0..8 {
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Backspace,
            modifiers: Modifiers::NONE,
        });
    }
    rt.handle_input(&InputEvent::Text("alpha.*".to_owned()));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(rt.cx.shell.panel(PanelSide::Left).selected.len(), 1);
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .selected
            .contains("beta.rs")
    );

    // 3. Ctrl+Num + selects all files; Ctrl+Num - unselects all; Ctrl+M restores previous selection.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::KeypadPlus,
        modifiers: ctrl,
    });
    let files = rt
        .cx
        .shell
        .panel(PanelSide::Left)
        .visible_entries
        .iter()
        .filter(|e| !e.is_dir)
        .count();
    assert_eq!(rt.cx.shell.panel(PanelSide::Left).selected.len(), files);

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::KeypadMinus,
        modifiers: ctrl,
    });
    assert!(rt.cx.shell.panel(PanelSide::Left).selected.is_empty());

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('m'),
        modifiers: ctrl,
    });
    assert_eq!(rt.cx.shell.panel(PanelSide::Left).selected.len(), files);

    // Clear all, focus alpha.rs, and verify Alt+Num + / Alt+Num - select/unselect same extension (.rs).
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::KeypadMinus,
        modifiers: ctrl,
    });
    let alpha_idx = rt
        .cx
        .shell
        .panel(PanelSide::Left)
        .visible_entries
        .iter()
        .position(|e| e.name == "alpha.rs")
        .expect("alpha.rs index");
    rt.cx.shell.panel_mut(PanelSide::Left).cursor = alpha_idx;

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::KeypadPlus,
        modifiers: alt,
    });
    assert_eq!(rt.cx.shell.panel(PanelSide::Left).selected.len(), 2);
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .selected
            .contains("alpha.rs")
    );
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .selected
            .contains("beta.rs")
    );

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::KeypadMinus,
        modifiers: alt,
    });
    assert!(rt.cx.shell.panel(PanelSide::Left).selected.is_empty());

    // 4. Shift+Down range selection selects each stepped item (and Shift+End selects through end).
    rt.cx.shell.panel_mut(PanelSide::Left).cursor = alpha_idx;
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: shift,
    });
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .selected
            .contains("alpha.rs")
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Down,
        modifiers: shift,
    });
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .selected
            .contains("beta.rs")
    );

    // 5. Clipboard helpers: Ctrl+C (names), Alt+Shift+C (full paths), Ctrl+Alt+Ins (focused full path).
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('c'),
        modifiers: ctrl,
    });
    let copied_names = rt.last_copied_text().expect("copied names").to_owned();
    assert!(copied_names.contains("alpha.rs") && copied_names.contains("beta.rs"));

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('C'),
        modifiers: alt_shift,
    });
    let copied_paths = rt.last_copied_text().expect("copied paths").to_owned();
    assert!(copied_paths.contains(&left_dir.join("alpha.rs").display().to_string()));
    assert!(copied_paths.contains(&left_dir.join("beta.rs").display().to_string()));

    rt.cx.shell.panel_mut(PanelSide::Left).cursor = alpha_idx;
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Insert,
        modifiers: ctrl_alt,
    });
    assert_eq!(
        rt.last_copied_text(),
        Some(left_canon.join("alpha.rs").display().to_string().as_str())
    );

    // 6. Path insertion helpers: Ctrl+F, Ctrl+[, Ctrl+].
    rt.cx.shell.command_line_mut().clear();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('f'),
        modifiers: ctrl,
    });
    assert!(
        rt.cx
            .shell
            .command_line()
            .input
            .contains(&left_canon.join("alpha.rs").display().to_string())
    );

    rt.cx.shell.command_line_mut().clear();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('['),
        modifiers: ctrl,
    });
    assert!(
        rt.cx
            .shell
            .command_line()
            .input
            .contains(&left_canon.display().to_string())
    );

    rt.cx.shell.command_line_mut().clear();
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char(']'),
        modifiers: ctrl,
    });
    assert!(
        rt.cx
            .shell
            .command_line()
            .input
            .contains(&right_canon.display().to_string())
    );

    // 7. Ctrl+I interactive File Filter dialog backed by f9_core::FileFilter.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('i'),
        modifiers: ctrl,
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("File Filter")
    );
    rt.handle_input(&InputEvent::Text("*.rs".to_owned()));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.panel(PanelSide::Left).filter_active);
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .visible_entries
            .iter()
            .any(|e| e.name == "alpha.rs")
    );
    assert!(
        !rt.cx
            .shell
            .panel(PanelSide::Left)
            .visible_entries
            .iter()
            .any(|e| e.name == "notes.txt")
    );
    // Clear filter via empty mask in Ctrl+I dialog.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('i'),
        modifiers: ctrl,
    });
    for _ in 0..8 {
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Backspace,
            modifiers: Modifiers::NONE,
        });
    }
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(!rt.cx.shell.panel(PanelSide::Left).filter_active);
    assert!(
        rt.cx
            .shell
            .panel(PanelSide::Left)
            .visible_entries
            .iter()
            .any(|e| e.name == "notes.txt")
    );

    let enter = InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    };
    let ctrl_page_down = InputEvent::Key {
        code: KeyCode::PageDown,
        modifiers: ctrl,
    };
    let ctrl_page_up = InputEvent::Key {
        code: KeyCode::PageUp,
        modifiers: ctrl,
    };
    let side = PanelSide::Left;
    let sub_canon = left_canon.join("sub");
    rt.focus_panel_entry(side, "sub");
    for (down, up, command_line) in [
        (&enter, &enter, ""),
        (&ctrl_page_down, &ctrl_page_up, "keep-me"),
    ] {
        rt.cx.shell.command_line_mut().set_input(command_line);
        let panel = rt.cx.shell.panel_mut(side);
        panel.select_where(|entry| entry.name == "notes.txt", true);
        panel.save_selection_snapshot();
        rt.refresh_panel(side);
        rt.change_panel_dir(side, "missing");
        assert_eq!(rt.cx.shell.dialogs().top().unwrap().title, "Error");
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Escape,
            modifiers: Modifiers::NONE,
        });
        assert!(rt.cx.shell.panel(side).selected.contains("notes.txt"));
        rt.handle_input(down);
        assert_eq!(rt.slot(side).local_dir(), Some(sub_canon.as_path()));
        assert_eq!(rt.cx.shell.panel(side).focused_entry().unwrap().name, "..");
        assert_eq!(rt.cx.shell.panel(side).scroll_top, 0);
        assert!(rt.cx.shell.panel(side).selected.is_empty());
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Char('m'),
            modifiers: ctrl,
        });
        assert!(rt.cx.shell.panel(side).selected.is_empty());
        rt.cx
            .shell
            .panel_mut(side)
            .select_where(|entry| entry.name == "notes.txt", true);
        if !command_line.is_empty() {
            rt.focus_panel_entry(side, "inside.txt");
        }
        rt.handle_input(up);
        assert_eq!(rt.slot(side).local_dir(), Some(left_canon.as_path()));
        assert_eq!(rt.cx.shell.panel(side).focused_entry().unwrap().name, "sub");
        assert!(rt.cx.shell.panel(side).selected.is_empty());
        assert_eq!(rt.cx.shell.command_line().input, command_line);
    }

    rt.refresh_panel(side);
    assert_eq!(rt.cx.shell.panel(side).focused_entry().unwrap().name, "sub");

    rt.cx
        .shell
        .panel_mut(side)
        .select_where(|entry| entry.name == "notes.txt", true);
    rt.focus_panel_entry(side, "pack.zip");
    rt.handle_input(&ctrl_page_down);
    assert!(rt.slot(PanelSide::Left).is_virtual());
    assert!(rt.cx.shell.panel(side).selected.is_empty());
    rt.cx
        .shell
        .panel_mut(side)
        .select_where(|entry| entry.name == "notes.txt", true);
    rt.focus_panel_entry(side, "sub");
    let f3 = InputEvent::Key {
        code: KeyCode::Function(3),
        modifiers: Modifiers::NONE,
    };
    rt.handle_input(&f3);
    for _ in 0..200 {
        if !rt.panels.size_scan_runs() {
            break;
        }
        rt.step_frame();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rt.cx.shell.panel(side).measured["sub"].0, 17);
    rt.handle_input(&ctrl_page_down);
    assert_eq!(rt.panel_dir_string(side), "sub");
    assert!(rt.cx.shell.panel(side).selected.is_empty());

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('\\'),
        modifiers: ctrl,
    });
    assert!(rt.slot(PanelSide::Left).is_virtual());
    assert_eq!(rt.panel_dir_string(side), "");
    assert_eq!(rt.cx.shell.panel(side).focused_entry().unwrap().name, "sub");
    rt.handle_input(&ctrl_page_up);
    assert!(!rt.slot(PanelSide::Left).is_virtual());
    assert_eq!(rt.slot(side).local_dir(), Some(left_canon.as_path()));
    assert_eq!(
        rt.cx.shell.panel(side).focused_entry().unwrap().name,
        "pack.zip"
    );
    let archive_folder_index = rt.panels.folder_history().iter()
        .position(|entry| matches!(entry, FolderLocation::Archive { directory, .. } if directory == "sub"))
        .expect("archive folder in history");
    rt.open_folder_history_entry(side, archive_folder_index);
    assert_eq!(rt.panel_dir_string(side), "sub");
    rt.handle_input(&ctrl_page_up);
    rt.cx.shell.command_line_mut().clear();
    rt.focus_panel_entry(side, "..");
    rt.handle_input(&enter);
    assert!(!rt.slot(PanelSide::Left).is_virtual());

    // Navigate back to left_dir, then Ctrl+Alt+\ jumps to mount-point root ("/").
    rt.change_panel_dir(PanelSide::Left, &left_dir.display().to_string());
    assert_ne!(rt.panel_dir_string(PanelSide::Left), "/");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('\\'),
        modifiers: ctrl_alt,
    });
    assert_eq!(rt.panel_dir_string(PanelSide::Left), "/");

    rt.change_panel_dir(side, &left_canon.to_string_lossy());
    rt.cx
        .shell
        .panel_mut(side)
        .select_where(|entry| entry.name == "notes.txt", true);
    assert!(rt.open_netfs_url_in_panel(side, &format!("file://{}", left_canon.display())));
    assert!(rt.cx.shell.panel(side).selected.is_empty());
    rt.cx
        .shell
        .panel_mut(side)
        .select_where(|entry| entry.name == "notes.txt", true);
    rt.focus_panel_entry(side, "sub");
    rt.handle_input(&f3);
    for _ in 0..200 {
        if !rt.panels.size_scan_runs() {
            break;
        }
        rt.step_frame();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rt.cx.shell.panel(side).measured["sub"].0, 17);
    rt.handle_input(&ctrl_page_down);
    assert_eq!(rt.panel_dir_string(side), sub_canon.to_string_lossy());
    assert!(rt.cx.shell.panel(side).selected.is_empty());
    assert!(
        matches!(rt.panels.folder_history().first(), Some(FolderLocation::Remote(site))
        if site.remote_path == sub_canon.to_string_lossy())
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('\\'),
        modifiers: ctrl,
    });
    assert!(rt.slot(PanelSide::Left).is_virtual());
    assert_eq!(rt.panel_dir_string(side), "/");
    rt.handle_input(&ctrl_page_up);
    assert_eq!(rt.slot(side).local_dir(), Some(left_canon.as_path()));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn folder_shortcuts_mouse_tree_and_history_share_navigation() {
    let base = std::env::temp_dir().join(format!("f9-folder-parity-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let parent = base.join("parent");
    let other = base.join("other");
    let destination = other.join("destination");
    fs::create_dir_all(parent.join("sub/deeper")).unwrap();
    fs::create_dir_all(&destination).unwrap();
    std::os::unix::fs::symlink(&destination, parent.join("alias")).unwrap();
    for i in 0..28 {
        fs::create_dir(parent.join(format!("middle-{i:02}"))).unwrap();
    }
    let parent = fs::canonicalize(parent).unwrap();
    let other = fs::canonicalize(other).unwrap();
    let destination = other.join("destination");
    let mut rt = F9Runtime::with_config_store(
        120,
        25,
        None,
        parent.clone(),
        other.clone(),
        ConfigStore::from_root(base.join("profile")),
    );
    let side = PanelSide::Left;
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::NONE
    };
    let ctrl_shift = Modifiers {
        shift: true,
        ..ctrl
    };
    let right_ctrl = Modifiers {
        right_control: true,
        ..ctrl
    };
    let send = |rt: &mut F9Runtime, code, modifiers| {
        rt.handle_input(&InputEvent::Key { code, modifiers });
    };

    rt.focus_panel_entry(side, "sub");
    rt.cx.shell.render();
    let parent_scroll = rt.cx.shell.panel(side).scroll_top;
    assert!(parent_scroll > 0);
    send(&mut rt, KeyCode::PageDown, ctrl);
    send(&mut rt, KeyCode::PageUp, ctrl);
    assert_eq!(rt.cx.shell.panel(side).scroll_top, parent_scroll);
    assert_eq!(rt.cx.shell.panel(side).focused_entry().unwrap().name, "sub");

    send(&mut rt, KeyCode::Home, Modifiers::NONE);
    let text = rt.quick_edit_copy(Rect::new(0, 0, 60, 25));
    let alias_row = u16::try_from(
        text.lines()
            .position(|line| line.contains("alias"))
            .unwrap(),
    )
    .unwrap();
    rt.handle_input(&InputEvent::MouseDoubleClick {
        col: 5,
        row: alias_row,
    });
    assert_eq!(
        rt.slot(side).local_dir(),
        Some(parent.join("alias").as_path())
    );
    assert_eq!(rt.cx.shell.panel(side).focused_entry().unwrap().name, "..");
    send(&mut rt, KeyCode::KeypadDigit(9), ctrl);
    assert_eq!(rt.slot(side).local_dir(), Some(parent.as_path()));
    assert_eq!(
        rt.cx.shell.panel(side).focused_entry().unwrap().name,
        "alias"
    );
    send(&mut rt, KeyCode::PageDown, ctrl_shift);
    assert_eq!(rt.slot(side).local_dir(), Some(other.as_path()));
    assert_eq!(
        rt.cx.shell.panel(side).focused_entry().unwrap().name,
        "destination"
    );
    send(&mut rt, KeyCode::PageUp, ctrl_shift);
    assert_eq!(
        rt.cx.shell.panel(side).focused_entry().unwrap().name,
        "alias"
    );

    send(&mut rt, KeyCode::Function(2), ctrl);
    send(&mut rt, KeyCode::Char('t'), ctrl);
    let tree = PanelSide::Right;
    assert_eq!(rt.cx.shell.panel(tree).view_mode, PanelViewMode::Tree);
    assert!(rt.cx.shell.panel_visible(tree));
    rt.panels.set_folder_tree(tree, parent.clone());
    rt.render_panel_tree(tree, Some(&parent));
    send(&mut rt, KeyCode::Tab, Modifiers::NONE);
    send(&mut rt, KeyCode::Char('2'), ctrl);
    assert!(rt.panels.tree_expansion_runs());
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    while rt.panels.tree_expansion_runs() && Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(2));
        rt.step_frame();
    }
    assert!(!rt.panels.tree_expansion_runs());
    assert!(
        rt.cx
            .shell
            .panel(tree)
            .tree_rows
            .iter()
            .any(|row| row.full_path.ends_with("/sub/deeper"))
    );
    send(&mut rt, KeyCode::Char('2'), ctrl);
    send(&mut rt, KeyCode::Escape, Modifiers::NONE);
    assert!(!rt.panels.tree_expansion_runs());
    let node = rt
        .cx
        .shell
        .panel(tree)
        .tree_rows
        .iter()
        .position(|row| Path::new(&row.full_path) == parent.join("sub"))
        .unwrap();
    rt.cx.shell.panel_mut(tree).tree_cursor = node;
    send(&mut rt, KeyCode::Enter, Modifiers::NONE);
    assert_eq!(
        rt.slot(side).local_dir(),
        Some(parent.join("sub").as_path())
    );
    rt.cx.shell.set_tree_auto_change_folder(true);
    send(&mut rt, KeyCode::Home, Modifiers::NONE);
    assert_eq!(rt.slot(side).local_dir(), Some(parent.as_path()));
    rt.cx.shell.set_tree_auto_change_folder(false);
    rt.cx.shell.panel_mut(tree).tree_cursor = node;
    send(&mut rt, KeyCode::Enter, Modifiers::NONE);
    send(&mut rt, KeyCode::Char('t'), ctrl);
    assert_eq!(rt.cx.shell.panel(tree).view_mode, PanelViewMode::Full);
    send(&mut rt, KeyCode::Char('4'), ctrl_shift);
    rt.change_local_folder(tree, &destination.to_string_lossy());
    send(&mut rt, KeyCode::Char('4'), right_ctrl);
    assert_eq!(
        rt.slot(tree).local_dir(),
        Some(parent.join("sub").as_path())
    );

    rt.load_histories_from_store();
    assert_eq!(
        rt.panels.folder_history().first(),
        Some(&FolderLocation::Local(
            parent.join("sub").display().to_string()
        ))
    );
    let alt = Modifiers {
        option: true,
        ..Modifiers::NONE
    };
    send(&mut rt, KeyCode::Function(12), alt);
    send(&mut rt, KeyCode::Enter, ctrl);
    assert_eq!(
        rt.cx.shell.command_line().input,
        parent.join("sub").to_string_lossy()
    );
    rt.cx.shell.command_line_mut().clear();
    rt.change_local_folder(tree, &destination.to_string_lossy());
    send(&mut rt, KeyCode::Function(12), alt);
    send(&mut rt, KeyCode::Enter, ctrl_shift);
    assert_eq!(rt.slot(side).local_dir(), Some(destination.as_path()));
    rt.change_local_folder(tree, "/");
    send(&mut rt, KeyCode::PageUp, ctrl);
    let menu = rt.cx.shell.dialogs().top().unwrap();
    assert_eq!(menu.title, "Location");
    assert_eq!(menu.anchor_x, Some(rt.cx.shell.panel_menu_x(tree)));
    let Some(WidgetKind::ListBox(list)) = menu.widget(WidgetId("items")).map(|w| &w.kind) else {
        panic!("Location menu has no list");
    };
    assert!(list.items[0].starts_with(" &- ") && list.items[0].contains("Other panel"));
    send(&mut rt, KeyCode::Char('-'), Modifiers::NONE);
    assert!(!rt.cx.shell.dialogs().is_open());
    assert_eq!(rt.slot(tree).local_dir(), Some(destination.as_path()));
    rt.change_local_folder(tree, "/");
    rt.cx.settings.panels.parent_at_root_opens_location = false;
    send(&mut rt, KeyCode::PageUp, ctrl);
    assert!(!rt.cx.shell.dialogs().is_open());
    assert_eq!(rt.slot(tree).local_dir(), Some(Path::new("/")));
    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn macos_text_editing_in_command_line_and_dialog_inputs() {
    let base = std::env::temp_dir().join(format!("f9-text-edit-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temp dir");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        base.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    rt.cx.shell.set_input_cursor_blink(true);
    let initial_cursor = input_cursor_index(&rt).expect("empty command line cursor");
    for _ in 0..10 {
        rt.cx.shell.step_tick();
    }
    assert_eq!(input_cursor_index(&rt), None);
    let cmd = Modifiers {
        command: true,
        ..Modifiers::NONE
    };
    let cmd_shift = Modifiers {
        command: true,
        shift: true,
        ..Modifiers::NONE
    };
    let opt = Modifiers {
        option: true,
        ..Modifiers::NONE
    };

    // 1. CommandLine: typing, Option+Left/Right/Backspace, Cmd+Left/Right, Cmd+Shift+Left/Right,
    //    Cmd+A, Cmd+C, Cmd+X, Cmd+V (paste), Cmd+Z (undo), Cmd+Shift+Z (redo).
    rt.handle_input(&InputEvent::Text("cargo build release".to_owned()));
    assert_eq!(rt.cx.shell.command_line().input, "cargo build release");
    assert_eq!(input_cursor_index(&rt), Some(initial_cursor + 19));

    // Option+Left moves before "release"; Option+Backspace deletes "build ".
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Left,
        modifiers: opt,
    });
    assert_eq!(rt.cx.shell.command_line().cursor, 12);
    assert_eq!(input_cursor_index(&rt), Some(initial_cursor + 12));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Backspace,
        modifiers: opt,
    });
    assert_eq!(rt.cx.shell.command_line().input, "cargo release");

    // Cmd+Z undoes word delete; Cmd+Shift+Z redoes it; Cmd+Z restores again.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('z'),
        modifiers: cmd,
    });
    assert_eq!(rt.cx.shell.command_line().input, "cargo build release");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('z'),
        modifiers: cmd_shift,
    });
    assert_eq!(rt.cx.shell.command_line().input, "cargo release");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('z'),
        modifiers: cmd,
    });
    assert_eq!(rt.cx.shell.command_line().input, "cargo build release");

    // Cmd+Left -> start, Option+Right -> after "cargo", Cmd+Shift+Right -> select " build release".
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Left,
        modifiers: cmd,
    });
    assert_eq!(rt.cx.shell.command_line().cursor, 0);
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Right,
        modifiers: opt,
    });
    assert_eq!(rt.cx.shell.command_line().cursor, 5);
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Right,
        modifiers: cmd_shift,
    });
    assert_eq!(rt.copy_active_text(), " build release");

    // Cmd+C copies selected slice; Cmd+X cuts selected slice; Cmd+V replaces / pastes.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('c'),
        modifiers: cmd,
    });
    assert_eq!(rt.last_copied_text(), Some(" build release"));

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('x'),
        modifiers: cmd,
    });
    assert_eq!(rt.last_copied_text(), Some(" build release"));
    assert_eq!(rt.cx.shell.command_line().input, "cargo");

    // Cmd+A selects "cargo", Cmd+X cuts entire CommandLine, Cmd+Z restores even from empty!
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('a'),
        modifiers: cmd,
    });
    assert_eq!(rt.cx.shell.command_line().selected_text(), Some("cargo"));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('x'),
        modifiers: cmd,
    });
    assert!(rt.cx.shell.command_line().is_empty());
    assert_eq!(rt.last_copied_text(), Some("cargo"));

    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('z'),
        modifiers: cmd,
    });
    assert_eq!(rt.cx.shell.command_line().input, "cargo");

    // Cmd+Shift+Left from end selects all, paste replaces selection cleanly.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Right,
        modifiers: cmd,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Left,
        modifiers: cmd_shift,
    });
    assert_eq!(rt.cx.shell.command_line().selected_text(), Some("cargo"));
    assert!(rt.paste_text("ls -la"));
    assert_eq!(rt.cx.shell.command_line().input, "ls -la");

    // 2. Dialog TextInput (Copy dialog dest field): all unified macOS shortcuts.
    rt.open_sample_copy_dialog();
    assert!(rt.cx.shell.dialogs().is_open());
    assert!(input_cursor_index(&rt).expect("copy dialog cursor") < initial_cursor);
    rt.handle_input(&InputEvent::FocusChanged(false));
    assert_eq!(input_cursor_index(&rt), None);
    rt.handle_input(&InputEvent::FocusChanged(true));
    assert!(input_cursor_index(&rt).is_some());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('a'),
        modifiers: cmd,
    });
    assert!(rt.paste_text("/Users/alice/old_dir/file.txt"));
    assert_eq!(rt.copy_active_text(), "/Users/alice/old_dir/file.txt");

    // Option+Backspace deletes "txt", then Option+Backspace deletes "file.".
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Backspace,
        modifiers: opt,
    });
    assert_eq!(rt.copy_active_text(), "/Users/alice/old_dir/file.");

    // Cmd+Z undoes, Cmd+Shift+Z redoes, Cmd+Z restores.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('z'),
        modifiers: cmd,
    });
    assert_eq!(rt.copy_active_text(), "/Users/alice/old_dir/file.txt");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('z'),
        modifiers: cmd_shift,
    });
    assert_eq!(rt.copy_active_text(), "/Users/alice/old_dir/file.");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('z'),
        modifiers: cmd,
    });
    assert_eq!(rt.copy_active_text(), "/Users/alice/old_dir/file.txt");

    // Cmd+Left -> start, Option+Right -> after "/Users", Cmd+Shift+Left -> selects "/Users".
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Left,
        modifiers: cmd,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Right,
        modifiers: opt,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Left,
        modifiers: cmd_shift,
    });
    assert_eq!(rt.copy_active_text(), "/Users");

    // Cmd+X cuts "/Users", paste "/tmp" replaces nothing (inserts at 0), verify result.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('x'),
        modifiers: cmd,
    });
    assert_eq!(rt.last_copied_text(), Some("/Users"));
    assert!(rt.paste_text("/tmp"));
    assert_eq!(rt.copy_active_text(), "/tmp/alice/old_dir/file.txt");

    // Cmd+Right -> end, Cmd+A -> select all, paste replaces entire dialog field.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Right,
        modifiers: cmd,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('a'),
        modifiers: cmd,
    });
    assert!(rt.paste_text("/dest/clean"));
    assert_eq!(rt.copy_active_text(), "/dest/clean");

    // Dismiss dialog.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(!rt.cx.shell.dialogs().is_open());

    // 3. Command Palette filter TextInput also supports Cmd+A / Cmd+X / Cmd+Z.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(1),
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.command_palette().open);
    assert!(input_cursor_index(&rt).expect("palette cursor") < initial_cursor);
    assert!(rt.paste_text("filter"));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('a'),
        modifiers: cmd,
    });
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('x'),
        modifiers: cmd,
    });
    assert_eq!(rt.last_copied_text(), Some("filter"));
    assert!(rt.cx.shell.command_palette().filter.value.is_empty());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Char('z'),
        modifiers: cmd,
    });
    assert_eq!(rt.cx.shell.command_palette().filter.value, "filter");

    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn tofu_prompt_remote_sftp_shell_and_netfs_console_log() {
    use f9_contracts::{NetFsProtocol, PanelCapabilities, PanelEntry};
    use f9_mod_netfs::{
        KnownHostStatus, NetFsBackend, NetFsConsoleLog, check_known_host_in, format_host_pattern,
    };

    struct MockSftpRemoteBackend {
        console: Arc<NetFsConsoleLog>,
    }

    impl NetFsBackend for MockSftpRemoteBackend {
        fn protocol(&self) -> NetFsProtocol {
            NetFsProtocol::Sftp
        }
        fn display_host(&self) -> String {
            "prod.example.com".to_owned()
        }
        fn server_key(&self) -> Option<String> {
            Some("sftp://deploy@prod.example.com:22".to_owned())
        }
        fn capabilities(&self) -> PanelCapabilities {
            f9_mod_netfs::backend::remote_panel_capabilities(true)
        }
        fn home_dir(&self) -> String {
            "/srv/app".to_owned()
        }
        fn check_dir(&self, _dir: &str) -> PanelResult<()> {
            Ok(())
        }
        fn list(&self, _dir: &str) -> PanelResult<Vec<PanelEntry>> {
            Ok(vec![PanelEntry {
                name: "deploy.sh".into(),
                size: 128,
                mode: 0o755,
                ..PanelEntry::default()
            }])
        }
        fn download_file(
            &self,
            _remote_path: &str,
            _local_dest: &Path,
            _observer: Option<&dyn TransferObserver>,
        ) -> PanelResult<()> {
            Ok(())
        }
        fn upload_file(
            &self,
            _local_src: &Path,
            _remote_path: &str,
            _observer: Option<&dyn TransferObserver>,
        ) -> PanelResult<()> {
            Ok(())
        }
        fn mkdir(&self, _remote_path: &str) -> PanelResult<()> {
            Ok(())
        }
        fn rename(&self, _old_path: &str, _new_path: &str) -> PanelResult<()> {
            Ok(())
        }
        fn delete(&self, _remote_path: &str, _is_dir: bool) -> PanelResult<()> {
            Ok(())
        }
        fn supports_remote_shell(&self) -> bool {
            true
        }
        fn exec_shell(&self, script: &str) -> PanelResult<String> {
            let command = script.lines().last().unwrap_or_default();
            let start = script.split('\'').nth(1).unwrap_or_default();
            if let Some(dir) = command.strip_prefix("cd ") {
                return Ok(format!("\n\u{1e}F9DIR:{start}/{dir}"));
            }
            let out = format!("REMOTE_OK[{start}: {command}]\n");
            self.console.push(format!("  {}", out.trim()));
            Ok(out)
        }
    }

    let base = std::env::temp_dir().join(format!("f9-sftp-tofu-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temp dir");
    let kh_path = base.join(".ssh").join("known_hosts");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        base.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    rt.panels.set_known_hosts(kh_path.clone());

    // 1. Interactive TOFU dialog displays host & fingerprint; Cancel must NOT write known_hosts.
    let target =
        NetFsTarget::parse_url("sftp://deploy@prod.example.com:22/srv/app").expect("parse target");
    let challenge = SshHostKeyChallenge {
        host: "prod.example.com".to_owned(),
        port: 22,
        host_pattern: format_host_pattern("prod.example.com", 22),
        algorithm: "ssh-ed25519".to_owned(),
        key_base64: "AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ"
            .to_owned(),
        fingerprint_sha256: "SHA256:AbCdEf1234567890".to_owned(),
        known_hosts: None,
    };

    rt.present_ssh_host_key_challenge(PanelSide::Left, target.clone(), challenge.clone());
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Verify SSH Host Key")
    );
    let dlg_text = rt.quick_edit_copy(Rect::new(0, 0, 100, 30));
    assert!(dlg_text.contains("prod.example.com"));
    assert!(dlg_text.contains("SHA256:AbCdEf1234567890"));

    // Press Escape -> cancels without writing known_hosts.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(!kh_path.exists());
    assert!(!rt.cx.shell.dialogs().is_open());

    // Re-present and Accept (Enter) -> persists host key into known_hosts!
    rt.present_ssh_host_key_challenge(PanelSide::Left, target, challenge.clone());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        check_known_host_in(&kh_path, &challenge),
        KnownHostStatus::Trusted
    );
    assert_eq!(
        rt.cx.shell.dialogs().top().unwrap().title,
        "Error",
        "{}",
        rt.cx.shell.status_message()
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });

    // 2. Attach SFTP NetFsSession, run shell command from panel CommandLine -> executes remotely!
    let console = Arc::new(NetFsConsoleLog::new());
    console.push("SSH authenticated via ssh-agent (deploy@workstation)");
    console.push("SFTP connected (/srv/app)");
    let backend = Box::new(MockSftpRemoteBackend {
        console: Arc::clone(&console),
    });
    rt.open_netfs_session_in_panel(
        PanelSide::Left,
        NetFsSession::from_backend(backend, console),
    );

    rt.handle_input(&InputEvent::Text("uname -a".to_owned()));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    let remote_doc = rt
        .cx
        .shell
        .document()
        .expect("remote shell output opened in DocumentView");
    assert!(remote_doc.title.contains("Remote Shell"));
    let joined_out = remote_doc.lines.join("\n");
    assert!(joined_out.contains("$ uname -a"));
    assert!(joined_out.contains("REMOTE_OK[/srv/app: uname -a]"));

    // Close remote output viewer with Escape.
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.document().is_none());

    // A remote `cd` moves the panel and opens no output.
    rt.handle_input(&InputEvent::Text("cd logs".to_owned()));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(rt.cx.shell.document().is_none());
    assert!(
        rt.quick_edit_copy(Rect::new(0, 0, 50, 2))
            .contains("/srv/app/logs")
    );

    // 3. Invoke registered `netfs.console_log` command -> opens NetFS transcript in DocumentView (Viewer).
    rt.dispatch_command(CommandId("netfs.console_log"));
    let log_doc = rt
        .cx
        .shell
        .document()
        .expect("netfs.console_log opened in DocumentView");
    assert_eq!(log_doc.mode, DocumentMode::Viewer);
    assert!(log_doc.title.contains("NetFS Console"));
    let log_text = log_doc.lines.join("\n");
    assert!(log_text.contains("SSH authenticated via ssh-agent"));
    assert!(log_text.contains("$ uname -a"));
    assert!(log_text.contains("REMOTE_OK[/srv/app: uname -a]"));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });

    let request = f9_mod_netfs::PassphraseRequest {
        key: PathBuf::from("/keys/id_locked"),
        host: "deploy@prod.example.com".to_owned(),
        wrong: false,
    };
    let target = NetFsTarget::parse_url("sftp://deploy@prod.example.com/").expect("parse target");
    rt.panels_do(|panels, cx| {
        panels.present_ssh_passphrase_request(cx, PanelSide::Right, target, request);
    });
    rt.handle_input(&InputEvent::Text("open sesame".to_owned()));
    let prompt = rt.quick_edit_copy(Rect::new(0, 0, 100, 30));
    assert!(prompt.contains("id_locked") && prompt.contains("\u{2022}\u{2022}\u{2022}"));
    assert!(!prompt.contains("sesame"));
    assert_eq!(rt.copy_active_text(), "");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    assert!(!rt.cx.shell.dialogs().is_open());
    assert!(rt.cx.shell.status_message().contains("no passphrase"));

    rt.dispatch_command(CommandId("netfs.connect"));
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Connect to Address")
    );
    rt.handle_input(&InputEvent::Text(format!("file://{}", base.display())));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert!(!rt.cx.shell.dialogs().is_open());
    assert!(rt.slot(PanelSide::Left).is_virtual());

    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn eject_elevation_perf_and_fluent_i18n() {
    use std::os::unix::fs::PermissionsExt;

    let base = std::env::temp_dir().join(format!("f9-eject-sudo-i18n-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let left_dir = base.join("left");
    let ro_dir = base.join("readonly_dst");
    fs::create_dir_all(&left_dir).expect("left");
    fs::create_dir_all(&ro_dir).expect("ro_dir");
    fs::write(left_dir.join("payload.bin"), vec![b'x'; 1024]).expect("write payload");
    fs::write(ro_dir.join("locked.txt"), "protected").expect("write locked");
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).expect("chmod 0555");

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        left_dir.clone(),
        ro_dir.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    rt.cx.settings.system.sudo_enabled = true;
    rt.cx.settings.system.sudo_confirm_modify = true;

    let ejected = Arc::new(Mutex::new(Vec::<String>::new()));
    let ejected_cap = Arc::clone(&ejected);
    rt.panels.set_eject_hook(Arc::new(move |mp: &str| {
        ejected_cap.lock().expect("lock").push(mp.to_owned());
        Ok(())
    }));
    let items = vec![LocationItem::Volume {
        mount_point: "/Volumes/USBDrive".to_owned(),
        device: "/dev/disk9s1".to_owned(),
        total_bytes: 4 * 1024 * 1024,
        available_bytes: 1024 * 1024,
        read_only: false,
    }];
    let labels = location_menu_labels(&items, None);
    rt.cx.shell.dialogs_mut().push(
        TuiShell::change_location_dialog(labels, BTreeSet::new(), 5).with_payload(
            DialogPayload::new(LocationContext {
                side: PanelSide::Left,
                items,
                other_panel: None,
            }),
        ),
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Delete,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        ejected.lock().expect("lock").as_slice(),
        &["/Volumes/USBDrive".to_owned()]
    );
    assert!(
        rt.cx
            .shell
            .status_message()
            .contains("Ejected volume /Volumes/USBDrive")
    );
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Location")
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });

    // 2. Background transfer EACCES surfaces "Administrator Elevation" prompt cleanly.
    rt.focus_panel_entry(PanelSide::Left, "payload.bin");
    rt.accept_transfer(
        DialogKind::CopyCurrentItem,
        &DialogPayload::new(vec!["payload.bin".to_owned()]),
        &[(WidgetId("dest"), ro_dir.to_string_lossy().into_owned())],
    );
    for _ in 0..100 {
        rt.step_frame();
        if rt.cx.shell.dialogs().is_open() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Administrator Elevation")
    );
    assert!(matches!(
        rt.cx
            .shell
            .dialogs()
            .top()
            .and_then(|d| d.payload.get::<PendingElevatedOp>()),
        Some(PendingElevatedOp::Copy { .. })
    ));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });

    // Create Link (Alt+F6) into read-only right panel surfaces "Administrator Elevation".
    rt.focus_panel_entry(PanelSide::Left, "payload.bin");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Function(6),
        modifiers: Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Create Link")
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Administrator Elevation")
    );
    assert!(matches!(
        rt.cx
            .shell
            .dialogs()
            .top()
            .and_then(|d| d.payload.get::<PendingElevatedOp>()),
        Some(PendingElevatedOp::CreateLink { .. })
    ));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });

    // Secure Wipe (Alt+Del) inside read-only dir surfaces "Administrator Elevation".
    rt.cx.shell.set_active_panel(PanelSide::Right);
    rt.focus_panel_entry(PanelSide::Right, "locked.txt");
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Delete,
        modifiers: Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Secure Wipe")
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Enter,
        modifiers: Modifiers::NONE,
    });
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Administrator Elevation")
    );
    assert!(matches!(
        rt.cx
            .shell
            .dialogs()
            .top()
            .and_then(|d| d.payload.get::<PendingElevatedOp>()),
        Some(PendingElevatedOp::SecureWipe { .. })
    ));
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });

    while rt.cx.shell.dialogs().is_open() {
        rt.handle_input(&InputEvent::Key {
            code: KeyCode::Escape,
            modifiers: Modifiers::NONE,
        });
    }
    rt.set_sudo_launcher_for_test(in_process_sudo_launcher(Arc::default()));
    let (from, into) = (base.join("elevated_from"), base.join("elevated_into"));
    fs::create_dir_all(from.join("tree")).expect("source tree");
    fs::create_dir_all(into.join("tree")).expect("target tree");
    fs::write(from.join("tree/same.txt"), "new").expect("source file");
    fs::write(from.join("tree/added.txt"), "added").expect("source file");
    fs::write(into.join("tree/same.txt"), "old").expect("target file");
    fs::write(into.join("tree/kept.txt"), "kept").expect("target file");
    let read = |name: &str| fs::read_to_string(into.join(name)).unwrap_or_default();
    let copy = |existing| PendingElevatedOp::Copy {
        pairs: vec![(from.join("tree"), into.join("tree"))],
        existing,
    };
    rt.execute_elevated_op(copy(ExistingPolicy::Ask));
    assert!(rt.cx.shell.dialogs().is_open());
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    for _ in 0..500 {
        rt.step_frame();
        if !rt.jobs.is_running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!rt.jobs.is_running());
    assert_eq!(read("tree/same.txt"), "old");
    rt.execute_elevated_op(copy(ExistingPolicy::Overwrite));
    assert_eq!(read("tree/same.txt"), "new");
    assert_eq!(read("tree/added.txt"), "added");
    assert_eq!(read("tree/kept.txt"), "kept");
    rt.execute_elevated_op(PendingElevatedOp::Copy {
        pairs: vec![(from.join("missing"), into.join("tree/kept.txt"))],
        existing: ExistingPolicy::Overwrite,
    });
    assert_eq!(read("tree/kept.txt"), "kept");
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Error")
    );
    rt.handle_input(&InputEvent::Key {
        code: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    });
    rt.execute_elevated_op(PendingElevatedOp::Move {
        pairs: vec![(from.join("tree"), into.join("moved"))],
        existing: ExistingPolicy::Ask,
    });
    assert!(!from.join("tree").exists());
    assert_eq!(read("moved/added.txt"), "added");
    rt.execute_elevated_op(PendingElevatedOp::SecureWipe {
        paths: vec![into.join("moved")],
        passes: 1,
    });
    assert!(!into.join("moved").exists());

    // 3. memchr/aho-corasick content grep + CompactString + rayon parallel panel sort.
    let haystack = b"line one\nLine Two NeedleHere\nline three\n";
    assert_eq!(
        f9_core::grep_bytes_line(haystack, "NeedleHere", true),
        Some(2)
    );
    assert_eq!(
        f9_core::grep_bytes_line(haystack, "needlehere", false),
        Some(2)
    );
    assert_eq!(f9_core::grep_bytes_line(haystack, "needlehere", true), None);
    assert_eq!(
        f9_core::grep_bytes_line(b"\0\0needlehere", "needlehere", false),
        None
    );

    let mut big_panel = f9_tui::FileListState::new("/big");
    let entries: Vec<f9_contracts::PanelEntry> = (0..5000_usize)
        .map(|i| f9_contracts::PanelEntry {
            name: format!("item_{:05}.rs", 5000 - i).into(),
            size: i as u64,
            ..f9_contracts::PanelEntry::default()
        })
        .collect();
    big_panel.set_entries("/big", entries);
    assert_eq!(big_panel.visible_entries.len(), 5000);
    assert_eq!(big_panel.visible_entries[0].name, "item_00001.rs");
    assert_eq!(big_panel.visible_entries[4999].name, "item_05000.rs");

    // 4. Fluent localization service drives TUI menus, keybars, and FFI lookup.
    assert_eq!(rt.localize_text("menu-files"), "&Files");
    assert_eq!(rt.localize_text("ui-settings-title"), "F9 Settings");
    let es = FluentLocalizer::from_ftl(
        "es-ES",
        "menu-files = &Archivos\nkeybar-quit = Salir\nui-about-title = Acerca de F9\n",
    )
    .expect("es ftl");
    rt.set_localizer(es);
    assert_eq!(rt.localize_text("ui-about-title"), "Acerca de F9");
    let keybar_row = rt.quick_edit_copy(Rect::new(0, 29, 100, 1));
    assert!(keybar_row.contains("Salir"));

    let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn command_palette_scopes_setup_repeat_and_sudo_toggle() {
    use std::sync::atomic::AtomicUsize;

    let base = std::env::temp_dir().join(format!("f9-palette-scopes-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create palette test directory");
    let path = base.join("source.txt");
    fs::write(&path, "alpha\nomega").expect("write source");
    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        base.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    let key =
        |rt: &mut F9Runtime, code, modifiers| rt.handle_input(&InputEvent::Key { code, modifiers });
    let none = Modifiers::NONE;
    let control = Modifiers {
        control: true,
        ..Modifiers::NONE
    };
    let control_shift = Modifiers {
        shift: true,
        ..control
    };
    let shift = Modifiers {
        shift: true,
        ..Modifiers::NONE
    };
    let titles = |rt: &F9Runtime| -> Vec<&'static str> {
        assert!(rt.cx.shell.command_palette().open);
        rt.cx
            .shell
            .command_palette()
            .filtered_commands()
            .iter()
            .map(|command| command.title)
            .collect()
    };
    let run = |rt: &mut F9Runtime, query: &str| {
        rt.handle_input(&InputEvent::Text(query.to_owned()));
        key(rt, KeyCode::Enter, none);
        assert!(!rt.cx.shell.command_palette().open);
    };

    key(&mut rt, KeyCode::Function(1), none);
    let panel_titles = titles(&rt);
    for expected in [
        "Save Setup",
        "Repeat Last Menu Action",
        "Compare Folders",
        "Folder Bookmarks",
        "Acquire or Drop Administrator Elevation",
    ] {
        assert!(panel_titles.contains(&expected), "{expected}");
    }
    assert!(!panel_titles.contains(&"Duplicate Line"));
    key(&mut rt, KeyCode::Escape, none);

    key(&mut rt, KeyCode::Function(10), shift);
    assert_eq!(rt.cx.shell.status_message(), "No menu action to repeat");
    key(&mut rt, KeyCode::Function(9), none);
    key(&mut rt, KeyCode::Enter, none);
    let menu_command = rt
        .cx
        .shell
        .last_menu_command()
        .expect("menu selection recorded")
        .0;
    while rt.cx.shell.dialogs().is_open() || rt.cx.shell.menu_bar().active {
        key(&mut rt, KeyCode::Escape, none);
    }
    key(&mut rt, KeyCode::Function(10), shift);
    assert_eq!(
        rt.cx.shell.status_message(),
        format!("Repeat {menu_command}")
    );
    while rt.cx.shell.dialogs().is_open() || rt.cx.shell.menu_bar().active {
        key(&mut rt, KeyCode::Escape, none);
    }

    key(&mut rt, KeyCode::Char('b'), control);
    assert!(!rt.cx.shell.show_key_bar());
    key(&mut rt, KeyCode::Function(9), shift);
    assert_eq!(rt.cx.shell.status_message(), "Setup saved");
    let saved = ConfigStore::from_root(base.join("config"))
        .load_settings()
        .expect("load saved settings");
    assert!(!saved.interface.show_key_bar);
    key(&mut rt, KeyCode::Char('b'), control);
    assert!(rt.cx.shell.show_key_bar());

    key(&mut rt, KeyCode::Function(1), none);
    run(&mut rt, "Administrator Elevation");
    assert!(rt.cx.shell.status_message().contains("Settings -> System"));
    assert_eq!(rt.cx.shell.dialogs().top().unwrap().title, "Error");
    key(&mut rt, KeyCode::Escape, none);
    let mut settings = rt.settings().clone();
    settings.system.sudo_enabled = true;
    rt.commit_settings(settings).expect("commit sudo settings");
    let launches = Arc::new(AtomicUsize::new(0));
    rt.set_sudo_launcher_for_test(in_process_sudo_launcher(Arc::clone(&launches)));
    key(&mut rt, KeyCode::Function(1), none);
    run(&mut rt, "Administrator Elevation");
    assert_eq!(
        rt.cx.shell.status_message(),
        "Administrator elevation acquired"
    );
    assert!(rt.sudo_session_active());
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    key(&mut rt, KeyCode::Function(1), none);
    run(&mut rt, "Administrator Elevation");
    assert_eq!(
        rt.cx.shell.status_message(),
        "Administrator elevation dropped"
    );
    assert!(!rt.sudo_session_active());

    assert!(rt.open_document(&path, DocumentMode::Viewer, None));
    key(&mut rt, KeyCode::Function(1), none);
    let viewer_titles = titles(&rt);
    assert!(viewer_titles.contains(&"Switch to Editor"));
    assert!(!viewer_titles.contains(&"Duplicate Line"));
    assert!(!viewer_titles.contains(&"Save Setup"));
    run(&mut rt, "Switch to Editor");
    assert_eq!(
        rt.cx.shell.document().map(|doc| doc.mode),
        Some(DocumentMode::Editor)
    );

    key(&mut rt, KeyCode::Function(1), none);
    let editor_titles = titles(&rt);
    assert!(editor_titles.contains(&"Duplicate Line"));
    assert!(!editor_titles.contains(&"Switch to Editor"));
    run(&mut rt, "Duplicate Line");
    assert_eq!(
        rt.documents.rope().expect("editor buffer").text(),
        "alpha\nalpha\nomega"
    );
    key(&mut rt, KeyCode::Escape, none);
    assert!(rt.cx.shell.dialogs().is_open());
    key(&mut rt, KeyCode::Function(1), none);
    let dialog_titles = titles(&rt);
    assert!(dialog_titles.contains(&"Accept Dialog"));
    assert!(!dialog_titles.contains(&"Duplicate Line"));
    run(&mut rt, "Cancel Dialog");
    assert!(!rt.cx.shell.dialogs().is_open());
    assert!(rt.cx.shell.document().is_some());

    rt.cx.shell.set_document(None);
    rt.cx.shell.set_terminal_visible(true);
    key(&mut rt, KeyCode::Function(1), none);
    assert!(rt.cx.shell.command_palette().open);
    key(&mut rt, KeyCode::Escape, none);
    rt.cx.shell.terminal_view_mut().program_running = true;
    key(&mut rt, KeyCode::Function(1), none);
    assert!(!rt.cx.shell.command_palette().open);
    key(&mut rt, KeyCode::Char('p'), control_shift);
    let terminal_titles = titles(&rt);
    assert!(terminal_titles.contains(&"Scroll Back One Page"));
    assert!(terminal_titles.contains(&"Paste from Clipboard"));
    assert!(!terminal_titles.contains(&"Save Setup"));
    key(&mut rt, KeyCode::Escape, none);

    let _ = fs::remove_dir_all(&base);
    let profile = base.join("broken");
    fs::create_dir_all(&profile).expect("broken profile");
    fs::write(profile.join("bookmarks.toml"), "schema = 99\n").expect("newer");
    fs::write(profile.join("sites.toml"), "bad [").expect("broken");
    while rt.cx.shell.dialogs().is_open() {
        key(&mut rt, KeyCode::Escape, none);
    }
    rt.set_config_root(profile.clone());
    let report = rt.quick_edit_copy(Rect::new(0, 0, 100, 30));
    assert!(
        report.contains("sites.toml") && report.contains("line 1"),
        "{report}"
    );
    assert!(report.contains("newer version"), "{report}");
    assert!(profile.join("sites.toml.bak").exists());
    key(&mut rt, KeyCode::Enter, none);
    key(&mut rt, KeyCode::Function(9), shift);
    assert_eq!(
        rt.cx.shell.dialogs().top().unwrap().title,
        "Newer Configuration"
    );
    assert_eq!(
        fs::read_to_string(profile.join("bookmarks.toml")).unwrap(),
        "schema = 99\n"
    );
    key(
        &mut rt,
        KeyCode::Char('o'),
        Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    );
    assert!(!rt.cx.shell.dialogs().is_open());
    assert!(
        !fs::read_to_string(profile.join("bookmarks.toml"))
            .unwrap()
            .contains("99")
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn viewer_pages_through_a_large_text() {
    const LINES: u64 = 280_000;
    let base = std::env::temp_dir().join(format!("f9-large-view-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let path = base.join("big.log");
    let line = |number: u64| format!("line {number:07} {}", "-".repeat(50));
    let text: String = (1..=LINES).map(|number| line(number) + "\n").collect();
    assert!(text.len() > 16 * 1024 * 1024);
    fs::write(&path, text).unwrap();

    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        base.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );
    rt.cx.settings.viewer.line_numbers = true;
    let key = |rt: &mut F9Runtime, code, modifiers| {
        rt.handle_input(&InputEvent::Key { code, modifiers });
    };
    let none = Modifiers::NONE;
    let until = |rt: &mut F9Runtime, done: &dyn Fn(&F9Runtime) -> bool| {
        let started = Instant::now();
        while !done(rt) {
            assert!(started.elapsed() < Duration::from_secs(8));
            rt.step_frame();
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    // The number of the line under the cursor, checked against the gutter's.
    let at_cursor = |rt: &F9Runtime| {
        let doc = rt.cx.shell.document().unwrap();
        let shown = &doc.lines[doc.cursor_line];
        let number: u64 = shown.get(5..12).map_or(0, |digits| digits.parse().unwrap());
        let first = doc.window.as_ref().unwrap().first_line;
        if let Some(first) = first.filter(|_| number > 0) {
            assert_eq!(first + doc.cursor_line as u64 + 1, number);
        }
        assert!(doc.lines.len() <= 1200);
        number
    };
    let numbered = |rt: &F9Runtime| {
        rt.cx
            .shell
            .document()
            .unwrap()
            .window
            .as_ref()
            .unwrap()
            .first_line
            .is_some()
    };

    assert!(rt.open_document(&path, DocumentMode::Viewer, None));
    assert_eq!(at_cursor(&rt), 1);
    for _ in 0..45 {
        key(&mut rt, KeyCode::PageDown, none);
    }
    let paged = at_cursor(&rt);
    assert!(paged > 1200, "{paged}");
    for _ in 0..45 {
        key(&mut rt, KeyCode::PageUp, none);
    }
    assert_eq!(at_cursor(&rt), 1);

    key(&mut rt, KeyCode::End, none);
    until(&mut rt, &numbered);
    let doc = rt.cx.shell.document().unwrap();
    assert_eq!(doc.lines[doc.lines.len() - 2], line(LINES));
    let screen = rt.quick_edit_copy(Rect::new(0, 0, 100, 30));
    assert!(
        screen.contains("280000 line 0280000") && screen.contains("100%"),
        "{screen}"
    );
    key(&mut rt, KeyCode::PageUp, none);
    assert!(at_cursor(&rt) > LINES - 60);
    key(&mut rt, KeyCode::Home, none);
    assert_eq!(at_cursor(&rt), 1);

    key(&mut rt, KeyCode::Function(5), none);
    rt.handle_input(&InputEvent::Text("200000".to_owned()));
    key(&mut rt, KeyCode::Enter, none);
    until(&mut rt, &|rt| at_cursor(rt) == 200_000);

    let search = |rt: &mut F9Runtime, pattern: &str| {
        key(rt, KeyCode::Function(7), none);
        key(
            rt,
            KeyCode::Char('a'),
            Modifiers {
                command: true,
                ..none
            },
        );
        rt.handle_input(&InputEvent::Text(pattern.to_owned()));
        key(rt, KeyCode::Enter, none);
        until(rt, &|rt| !rt.cx.shell.document().unwrap().searching);
    };
    // Behind the cursor, so the search wraps through the end.
    search(&mut rt, "LINE 0150000");
    assert_eq!(at_cursor(&rt), 150_000);
    assert_eq!(rt.copy_active_text(), "line 0150000");
    assert!(rt.cx.shell.status_message().contains("wrapped"));
    key(
        &mut rt,
        KeyCode::Right,
        Modifiers {
            shift: true,
            ..none
        },
    );
    assert_eq!(rt.copy_active_text(), "line 0150000 ");
    key(
        &mut rt,
        KeyCode::Function(7),
        Modifiers {
            option: true,
            ..none
        },
    );
    until(&mut rt, &|rt| !rt.cx.shell.document().unwrap().searching);
    assert_eq!(at_cursor(&rt), 150_000);
    search(&mut rt, "0270000");
    assert_eq!(at_cursor(&rt), 270_000);

    // Hex and back, and a grep filter and back, keep the place in the file.
    let top = |rt: &F9Runtime| {
        let doc = rt.cx.shell.document().unwrap();
        doc.lines[doc.scroll_top].clone()
    };
    let shown = top(&rt);
    key(&mut rt, KeyCode::Function(4), none);
    assert_eq!(rt.cx.shell.document().unwrap().mode, DocumentMode::Hex);
    key(&mut rt, KeyCode::Function(4), none);
    assert_eq!(rt.cx.shell.document().unwrap().mode, DocumentMode::Viewer);
    assert_eq!(top(&rt), shown);
    key(
        &mut rt,
        KeyCode::Function(7),
        Modifiers {
            control: true,
            ..none
        },
    );
    rt.handle_input(&InputEvent::Text("0000042".to_owned()));
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(rt.cx.shell.document().unwrap().lines, [line(42)]);
    key(&mut rt, KeyCode::Escape, none);
    assert_eq!(top(&rt), shown);

    // Editing is refused with the reason.
    key(&mut rt, KeyCode::Function(6), none);
    assert_eq!(
        rt.cx.shell.dialogs().top().map(|d| d.title.as_str()),
        Some("Large File")
    );
    key(&mut rt, KeyCode::Escape, none);
    assert_eq!(rt.cx.shell.document().unwrap().mode, DocumentMode::Viewer);

    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn every_settings_switch_takes_effect() {
    let base = std::env::temp_dir().join(format!("f9-switches-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let dir = base.join("files");
    fs::create_dir_all(dir.join("sub")).unwrap();
    for index in 0..60 {
        fs::write(dir.join(format!("file{index:02}.txt")), "x").unwrap();
    }
    let source = base.join("code.rs");
    fs::write(&source, "// note\n").unwrap();
    let mut rt = F9Runtime::with_config_store(
        100,
        30,
        None,
        dir.clone(),
        base.clone(),
        ConfigStore::from_root(base.join("config")),
    );

    let none = Modifiers::NONE;
    let control = Modifiers {
        control: true,
        ..none
    };
    let option = Modifiers {
        option: true,
        ..none
    };
    let key =
        |rt: &mut F9Runtime, code, modifiers| rt.handle_input(&InputEvent::Key { code, modifiers });
    let change = |rt: &mut F9Runtime, edit: &dyn Fn(&mut AppSettings)| {
        let mut settings = rt.settings().clone();
        edit(&mut settings);
        rt.commit_settings(settings).unwrap();
    };
    let screen = |rt: &F9Runtime| rt.quick_edit_copy(Rect::new(0, 0, 50, 27));
    let line = |rt: &F9Runtime, row| rt.quick_edit_copy(Rect::new(0, row, 50, 1));
    let border = |rt: &F9Runtime| rt.quick_edit_copy(Rect::new(49, 1, 1, 24));
    let wait = |rt: &mut F9Runtime, done: &dyn Fn(&F9Runtime) -> bool| {
        let started = Instant::now();
        while !done(rt) && started.elapsed() < Duration::from_secs(4) {
            rt.step_frame();
            std::thread::sleep(Duration::from_millis(5));
        }
        done(rt)
    };

    assert!(line(&rt, 1).contains("n Name"));
    change(&mut rt, &|s| s.panels.show_sort_mode = false);
    assert!(line(&rt, 1).contains("Name") && !line(&rt, 1).contains("n Name"));
    let shown = |rt: &F9Runtime| screen(rt).matches("file").count();
    let files = shown(&rt);
    change(&mut rt, &|s| {
        s.panels.show_column_titles = false;
        s.panels.show_sort_mode = true;
    });
    assert!(!screen(&rt).contains("Name") && line(&rt, 1).contains(".."));
    assert_eq!(line(&rt, 0).chars().nth(1), Some('n'));
    assert_eq!(shown(&rt), files + 1);
    rt.handle_input(&InputEvent::MouseDown {
        col: 3,
        row: 2,
        button: MouseButton::Left,
        modifiers: none,
    });
    assert_eq!(rt.cx.shell.panel(PanelSide::Left).cursor, 1);
    change(&mut rt, &|s| s.interface.mouse_enabled = false);
    let press = InputEvent::MouseDown {
        col: 3,
        row: 4,
        button: MouseButton::Left,
        modifiers: none,
    };
    assert!(!rt.handle_input(&press) && !rt.mouse_enabled());
    assert_eq!(rt.cx.shell.panel(PanelSide::Left).cursor, 1);

    assert!(screen(&rt).contains("rwx"));
    change(&mut rt, &|s| s.panels.show_panel_status = false);
    assert!(!screen(&rt).contains("rwx"));
    assert_eq!(shown(&rt), files + 3);
    assert!(!border(&rt).contains(['▲', '▼']));
    change(&mut rt, &|s| s.panels.show_panel_scrollbar = true);
    assert!(border(&rt).contains(['▲', '▼']));

    let selected = |rt: &F9Runtime| rt.cx.shell.panel(PanelSide::Left).selected.len();
    key(&mut rt, KeyCode::KeypadMultiply, none);
    assert_eq!(selected(&rt), 60);
    assert!(screen(&rt).contains("Selected: 60 items"));
    change(&mut rt, &|s| s.panels.select_folders = true);
    key(&mut rt, KeyCode::KeypadPlus, none);
    key(&mut rt, KeyCode::Enter, none);
    assert_eq!(selected(&rt), 61);
    key(&mut rt, KeyCode::KeypadMinus, control);

    change(&mut rt, &|s| s.panels.auto_update_enabled = false);
    fs::write(dir.join("new-one"), "").unwrap();
    std::thread::sleep(Duration::from_millis(600));
    let has = |rt: &F9Runtime, name: &str| {
        let entries = &rt.cx.shell.panel(PanelSide::Left).raw_entries;
        entries.iter().any(|entry| entry.name == name)
    };
    rt.step_frame();
    assert!(!has(&rt, "new-one"));
    change(&mut rt, &|s| {
        s.panels.auto_update_enabled = true;
        s.panels.auto_update_limit = 10;
    });
    rt.step_frame();
    assert!(!has(&rt, "new-one"));
    change(&mut rt, &|s| s.panels.auto_update_limit = 100);
    assert!(wait(&mut rt, &|rt| has(rt, "new-one")));

    assert!(rt.open_document(&source, DocumentMode::Viewer, None));
    let color = |rt: &F9Runtime| {
        let cells = rt.cx.shell.front_grid().cells();
        let comment = cells[100..200]
            .iter()
            .find(|cell| cell.codepoint == u32::from('/'));
        comment.expect("comment").fg
    };
    let plain = rt.cx.shell.syntax_palette().plain;
    assert!(wait(&mut rt, &|rt| color(rt) != plain));
    change(&mut rt, &|s| s.editor.syntax_highlighting = false);
    assert_eq!(color(&rt), plain);
    assert!(line(&rt, 1).starts_with(" // note"));
    change(&mut rt, &|s| s.viewer.line_numbers = true);
    assert!(line(&rt, 1).starts_with("    1 // note"));
    key(&mut rt, KeyCode::Function(6), none);
    assert!(line(&rt, 1).starts_with(" // note"));
    change(&mut rt, &|s| {
        s.viewer.line_numbers = false;
        s.editor.line_numbers = true;
    });
    assert!(line(&rt, 1).starts_with("    1 // note"));
    key(&mut rt, KeyCode::Function(6), none);
    assert!(line(&rt, 1).starts_with(" // note"));
    key(&mut rt, KeyCode::Escape, none);
    assert!(rt.open_document(&source, DocumentMode::Editor, None));
    assert!(line(&rt, 1).starts_with("    1 // note"));
    key(&mut rt, KeyCode::Escape, none);

    change(&mut rt, &|s| {
        s.terminal.shell_path = "/bin/cat".into();
        s.terminal.alt_as_meta = false;
        s.terminal.confirm_multiline_paste = false;
        s.terminal.bracketed_paste = false;
    });
    rt.ensure_terminal_session();
    key(&mut rt, KeyCode::Char('o'), control);
    assert!(rt.option_types_text());
    let bracketed = InputEvent::Text("\u{1b}[?2004h\r".into());
    rt.handle_input(&bracketed);
    assert!(wait(&mut rt, &|rt| rt
        .cx
        .shell
        .terminal_view()
        .bracketed_paste));
    key(&mut rt, KeyCode::Char('a'), option);
    assert!(rt.paste_text("1\n"));
    let terminal = |rt: &F9Runtime| rt.quick_edit_copy(Rect::new(0, 0, 100, 29));
    assert!(wait(&mut rt, &|rt| terminal(rt).matches("a1").count() == 2));
    assert!(!terminal(&rt).contains("^[a") && !terminal(&rt).contains("[200~"));
    change(&mut rt, &|s| {
        s.terminal.alt_as_meta = true;
        s.terminal.confirm_multiline_paste = true;
        s.terminal.bracketed_paste = true;
    });
    assert!(!rt.option_types_text());
    key(&mut rt, KeyCode::Char('d'), option);
    assert!(wait(&mut rt, &|rt| terminal(rt).contains("^[d")));
    assert!(rt.paste_text("e"));
    assert!(wait(&mut rt, &|rt| terminal(rt).contains("^[[200~e^[[201~")));
    assert!(rt.paste_text("f\ng"));
    assert!(rt.cx.shell.terminal_view().pending_paste.is_some());
    key(&mut rt, KeyCode::Escape, none);
    key(&mut rt, KeyCode::Char('o'), control);

    let saved = |rt: &F9Runtime| {
        let store = f9_core::ConfigStore::from_root(rt.profile_paths().config_dir.clone());
        store.load_settings().unwrap().interface.show_key_bar
    };
    key(&mut rt, KeyCode::Char('b'), control);
    assert!(rt.request_quit() && saved(&rt));
    change(&mut rt, &|s| {
        s.system.auto_save_setup = true;
        s.interface.show_key_bar = true;
    });
    key(&mut rt, KeyCode::Char('b'), control);
    assert!(rt.request_quit() && !saved(&rt));
    let _ = fs::remove_dir_all(&base);
}
