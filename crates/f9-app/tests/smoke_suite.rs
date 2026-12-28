//! Consolidated Rust smoke test suite running as a single integration binary.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use f9_app::{F9Runtime, HostCall, UiAction};
use f9_contracts::{InputEvent, KeyCode, Modifiers};
use f9_core::{FindQuery, SpotlightProvider, find_files};
use f9_mod_arc::{ArchiveFormat, create_archive};
use f9_mod_doc::SparseByteBuffer;
use f9_tui::{DocumentMode, PanelSide, Rect};
use tokio_util::sync::CancellationToken;

static SMOKE_SEQ: AtomicU64 = AtomicU64::new(0);

struct SmokeSandbox {
    base: PathBuf,
    left: PathBuf,
    right: PathBuf,
}

impl SmokeSandbox {
    fn new(name: &str) -> Self {
        let seq = SMOKE_SEQ.fetch_add(1, Ordering::Relaxed);
        let base =
            std::env::temp_dir().join(format!("f9-smoke-{name}-{}-{seq}", std::process::id()));
        let left = base.join("left");
        let right = base.join("right");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&left).expect("create left dir");
        fs::create_dir_all(&right).expect("create right dir");
        Self { base, left, right }
    }

    fn runtime(&self) -> F9Runtime {
        let mut rt =
            F9Runtime::with_directories(100, 30, None, self.left.clone(), self.right.clone());
        rt.set_config_root(self.base.join("config"));
        rt.set_job_grace_for_test(std::time::Duration::from_secs(8));
        rt
    }
}

impl Drop for SmokeSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn send_key(rt: &mut F9Runtime, code: KeyCode) {
    assert!(rt.handle_input(&InputEvent::Key {
        code,
        modifiers: Modifiers::NONE,
    }));
}

fn send_mod_key(rt: &mut F9Runtime, code: KeyCode, modifiers: Modifiers) {
    assert!(rt.handle_input(&InputEvent::Key { code, modifiers }));
}

fn send_text(rt: &mut F9Runtime, text: &str) {
    assert!(rt.handle_input(&InputEvent::Text(text.to_owned())));
}

fn screen_text(rt: &F9Runtime) -> String {
    rt.quick_edit_copy(Rect::new(0, 0, 100, 30))
}

#[test]
fn smoke_0001_run_and_exit() {
    let sb = SmokeSandbox::new("0001");
    let rt = sb.runtime();

    let grid = rt.grid();
    assert_eq!(grid.cols(), 100);
    assert_eq!(grid.rows(), 30);
    assert_eq!(rt.module_count(), 7);
    let snap = screen_text(&rt);
    assert!(snap.contains("Name"));
    assert!(snap.contains("Palette"));
}

#[test]
fn smoke_0002_copy_files() {
    let sb = SmokeSandbox::new("0002");
    fs::write(sb.left.join("alpha.txt"), b"alpha-payload").expect("write alpha");
    fs::write(sb.left.join("beta.txt"), b"beta-payload").expect("write beta");
    let mut rt = sb.runtime();

    // Select both alpha.txt and beta.txt with Insert, then F5 -> Enter
    send_key(&mut rt, KeyCode::Down); // alpha.txt
    send_key(&mut rt, KeyCode::Insert);
    send_mod_key(
        &mut rt,
        KeyCode::Function(5),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Copy beta.txt to:"));
    send_key(&mut rt, KeyCode::Enter);
    assert!(!sb.right.join("alpha.txt").exists());
    assert_eq!(
        fs::read(sb.right.join("beta.txt")).unwrap(),
        b"beta-payload"
    );
    fs::remove_file(sb.right.join("beta.txt")).unwrap();
    send_key(&mut rt, KeyCode::Insert); // beta.txt
    send_key(&mut rt, KeyCode::Function(5));
    assert!(screen_text(&rt).contains("Copy 2 items to:"));
    send_key(&mut rt, KeyCode::Enter);

    assert_eq!(
        fs::read(sb.right.join("alpha.txt")).expect("copied alpha"),
        b"alpha-payload"
    );
    assert_eq!(
        fs::read(sb.right.join("beta.txt")).expect("copied beta"),
        b"beta-payload"
    );
    assert!(sb.left.join("alpha.txt").is_file());
}

#[test]
fn smoke_0003_move_files() {
    let sb = SmokeSandbox::new("0003");
    fs::write(sb.left.join("moving.txt"), b"move-me").expect("write moving");
    let mut rt = sb.runtime();

    send_key(&mut rt, KeyCode::Down); // moving.txt
    send_key(&mut rt, KeyCode::Function(6));
    assert!(screen_text(&rt).contains("Move"));
    send_key(&mut rt, KeyCode::Enter);

    assert!(!sb.left.join("moving.txt").exists());
    assert_eq!(
        fs::read(sb.right.join("moving.txt")).expect("moved file"),
        b"move-me"
    );
}

#[test]
fn smoke_0004_vt_shell() {
    let sb = SmokeSandbox::new("0004");
    let mut rt = sb.runtime();

    send_text(&mut rt, "printf 'F9_SMOKE_0004_OK\\n'");
    send_key(&mut rt, KeyCode::Enter);

    let mut saw_output = false;
    for _ in 0..80 {
        rt.step_frame();
        if screen_text(&rt).contains("F9_SMOKE_0004_OK") {
            saw_output = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(saw_output, "Ctrl+O VT shell did not render command output");

    // Toggle back to dual panels with Ctrl+O
    send_mod_key(
        &mut rt,
        KeyCode::Char('o'),
        Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Palette"));
}

#[test]
fn smoke_0005_view_file() {
    let sb = SmokeSandbox::new("0005");
    fs::write(
        sb.left.join("readme.txt"),
        "Line 1: Hello F9\nLine 2: Viewer\n",
    )
    .expect("write");
    let mut rt = sb.runtime();

    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Function(3));
    let view = screen_text(&rt);
    assert!(view.contains("Line 1: Hello F9"));
    assert!(view.contains("Line 2: Viewer"));
    send_key(&mut rt, KeyCode::Escape);
}

#[test]
fn smoke_0006_view_file_word_wrap_and_large_sparse_open() {
    let sb = SmokeSandbox::new("0006");
    let long_line = "WrapSegment_".repeat(30);
    fs::write(
        sb.left.join("long.txt"),
        format!("{long_line}\nsecond line\n"),
    )
    .expect("write");
    let mut rt = sb.runtime();

    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Function(3));
    assert!(screen_text(&rt).contains("WrapSegment_"));
    send_key(&mut rt, KeyCode::PageDown);
    send_key(&mut rt, KeyCode::Escape);

    // Section 3 performance gate: opening a 1 GiB sparse file in Viewer/Hex mode < 50 ms
    let sparse_path = sb.base.join("sparse-1gb.bin");
    let f = fs::File::create(&sparse_path).expect("create sparse");
    f.set_len(1024 * 1024 * 1024).expect("set_len 1 GiB");
    drop(f);

    let start = Instant::now();
    let mut buf = SparseByteBuffer::open(&sparse_path).expect("open 1 GiB sparse");
    let slice = buf.read_slice(0, 4096).expect("read viewport");
    let opened = rt.open_document(&sparse_path, DocumentMode::Hex, None);
    let elapsed = start.elapsed();

    assert!(opened);
    assert_eq!(slice.len(), 4096);
    assert_eq!(buf.len(), 1024 * 1024 * 1024);
    assert!(
        elapsed.as_millis() < 50,
        "Opening 1 GiB file in Hex/Viewer took {elapsed:?} (budget < 50 ms)"
    );
}

#[test]
fn smoke_0007_vt_view() {
    let sb = SmokeSandbox::new("0007");
    fs::write(sb.left.join("notes.md"), "# VT View Smoke\n").expect("write");
    let mut rt = sb.runtime();

    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Function(3));
    assert!(screen_text(&rt).contains("# VT View Smoke"));
    send_key(&mut rt, KeyCode::Escape);
}

#[test]
fn smoke_000a_edit_file() {
    let sb = SmokeSandbox::new("000a");
    let target = sb.left.join("editme.txt");
    fs::write(&target, "hello\n").expect("write");
    let mut rt = sb.runtime();

    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Function(4)); // F4 Edit
    send_text(&mut rt, "F9 ");
    send_key(&mut rt, KeyCode::Function(2)); // F2 Save
    send_key(&mut rt, KeyCode::Escape);

    let saved = fs::read_to_string(&target).expect("read saved");
    assert!(saved.starts_with("F9 hello"));
}

fn pump_find_until_done(rt: &mut F9Runtime) -> String {
    for _ in 0..200 {
        rt.step_frame();
        let snap = screen_text(rt);
        if snap.contains("Completed") || snap.contains("Stopped") || snap.contains("Truncated") {
            return snap;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    screen_text(rt)
}

struct TestSpotlight(Vec<PathBuf>);
impl SpotlightProvider for TestSpotlight {
    fn search(
        &self,
        _root: &Path,
        _mask_pattern: &str,
        _max_results: usize,
    ) -> Option<Vec<PathBuf>> {
        Some(self.0.clone())
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn smoke_000b_find_file() {
    let sb = SmokeSandbox::new("000b");
    let nested = sb.left.join("sub/deep");
    fs::create_dir_all(&nested).expect("mkdir nested");
    fs::write(nested.join("needle.rs"), "fn find_me_alpha() {}\n").expect("write needle");
    fs::write(nested.join("other.txt"), "hello world\n").expect("write other");
    fs::write(nested.join("REPORT-2026.CSV"), "col1,col2\n").expect("write csv");
    fs::write(nested.join("draft-notes.txt"), "skip me\n").expect("write draft");

    let arc_src = sb.base.join("arc_src");
    fs::create_dir_all(&arc_src).expect("mkdir arc_src");
    fs::write(arc_src.join("inside.txt"), "archive_needle_token\n").expect("write inside");
    let zip_path = sb.left.join("bundle.zip");
    create_archive(
        &zip_path,
        ArchiveFormat::Zip,
        &arc_src,
        &["inside.txt".to_owned()],
        None,
    )
    .expect("create zip");

    let cancel = CancellationToken::new();
    let mut query = FindQuery::new(
        sb.left.clone(),
        "*.txt,/^report-(2026|2027)\\.csv$/i|draft-*",
    );
    let hits = find_files(&query, None, &cancel).expect("find_files mixed");
    let hit_names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
    assert!(hit_names.contains(&"other.txt"));
    assert!(hit_names.contains(&"REPORT-2026.CSV"));
    assert!(!hit_names.contains(&"draft-notes.txt"));

    query = FindQuery::new(sb.left.clone(), "<src>");
    query.content_needle = Some("find_me_alpha".to_owned());
    let src_hits = find_files(&query, None, &cancel).expect("find_files src");
    assert_eq!(src_hits.len(), 1);
    assert_eq!(src_hits[0].name, "needle.rs");

    let mut rt = sb.runtime();
    let alt = Modifiers {
        option: true,
        ..Modifiers::NONE
    };

    fs::write(
        nested.join("extra_unindexed.txt"),
        "only from direct walk\n",
    )
    .expect("write extra");
    let deleted_ghost = nested.join("deleted_ghost.txt");
    rt.set_spotlight_provider(Some(Arc::new(TestSpotlight(vec![
        deleted_ghost,
        nested.join("other.txt"),
    ]))));

    send_mod_key(&mut rt, KeyCode::Function(7), alt);
    let dlg_snap = screen_text(&rt);
    assert!(dlg_snap.contains("Find File"));
    assert!(dlg_snap.contains("Search in archives"));
    assert!(dlg_snap.contains("Select search area"));

    send_key(&mut rt, KeyCode::Backspace);
    send_text(&mut rt, "/[unclosed/");
    send_key(&mut rt, KeyCode::Enter);
    let err_snap = screen_text(&rt);
    assert!(err_snap.contains("Find File"));
    assert!(err_snap.contains("Error:"));
    assert!(err_snap.contains("/[unclosed/"));

    for _ in 0..12 {
        send_key(&mut rt, KeyCode::Backspace);
    }
    send_text(&mut rt, "no_such_match_xyz.*");
    send_key(&mut rt, KeyCode::Enter);
    let zero_snap = pump_find_until_done(&mut rt);
    assert!(zero_snap.contains("Find: no_such_match_xyz.*"));
    assert!(zero_snap.contains("Completed"));
    assert!(zero_snap.contains("Cancel"));

    send_mod_key(&mut rt, KeyCode::Char('n'), alt);
    assert!(screen_text(&rt).contains("Find File"));
    for _ in 0..25 {
        send_key(&mut rt, KeyCode::Backspace);
    }
    send_text(&mut rt, "*.txt|draft-*");
    send_key(&mut rt, KeyCode::Enter);
    let spot_snap = pump_find_until_done(&mut rt);
    assert!(spot_snap.contains("Completed"));
    assert!(spot_snap.contains("Files: 2, Folders: 0"));
    assert!(spot_snap.contains("other.txt"));
    assert!(spot_snap.contains("extra_unindexed.txt"));
    assert!(!spot_snap.contains("deleted_ghost.txt"));

    send_mod_key(&mut rt, KeyCode::Char('n'), alt);
    send_mod_key(&mut rt, KeyCode::Char('s'), alt);
    send_key(&mut rt, KeyCode::Enter);
    let no_spot_snap = pump_find_until_done(&mut rt);
    assert!(no_spot_snap.contains("Completed"));
    assert!(no_spot_snap.contains("Files: 2, Folders: 0"));
    assert!(no_spot_snap.contains("other.txt"));
    assert!(no_spot_snap.contains("extra_unindexed.txt"));

    send_mod_key(&mut rt, KeyCode::Char('n'), alt);
    assert!(screen_text(&rt).contains("Find File"));
    for _ in 0..25 {
        send_key(&mut rt, KeyCode::Backspace);
    }
    send_text(&mut rt, "*.txt");
    send_mod_key(&mut rt, KeyCode::Char('a'), alt);
    send_key(&mut rt, KeyCode::Enter);
    let arc_snap = pump_find_until_done(&mut rt);
    assert!(arc_snap.contains("Find: *.txt"));
    assert!(arc_snap.contains("inside.txt"));
    assert!(arc_snap.contains("other.txt"));

    send_key(&mut rt, KeyCode::Function(3));
    assert!(!screen_text(&rt).contains("New search"));
    send_key(&mut rt, KeyCode::Escape);
    assert!(screen_text(&rt).contains("Find: *.txt"));

    send_key(&mut rt, KeyCode::Function(4));
    assert!(!screen_text(&rt).contains("New search"));
    send_key(&mut rt, KeyCode::Escape);
    assert!(screen_text(&rt).contains("Find: *.txt"));

    send_mod_key(&mut rt, KeyCode::Char('p'), alt);
    let panel_snap = screen_text(&rt);
    assert!(panel_snap.contains("Find: *.txt"));
    assert!(panel_snap.contains("inside.txt") || panel_snap.contains("other.txt"));
}

#[test]
fn smoke_000d_delete_files() {
    let sb = SmokeSandbox::new("000d");
    let victim = sb.left.join("obsolete.tmp");
    fs::write(&victim, b"delete-me").expect("write");
    let mut rt = sb.runtime();

    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Function(8));
    assert!(screen_text(&rt).contains("Delete"));
    send_key(&mut rt, KeyCode::Enter);

    assert!(!victim.exists(), "F8 confirmation must delete victim file");

    fs::write(&victim, b"delete permanently").unwrap();
    send_mod_key(
        &mut rt,
        KeyCode::Char('r'),
        Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    );
    send_key(&mut rt, KeyCode::End);
    send_mod_key(
        &mut rt,
        KeyCode::Delete,
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Permanently Delete"));
    send_key(&mut rt, KeyCode::Escape);
    assert!(victim.is_file());
    send_mod_key(
        &mut rt,
        KeyCode::Delete,
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    send_key(&mut rt, KeyCode::Enter);
    assert!(!victim.exists());

    // Permanent delete asks before emptying a folder and before removing a read-only file.
    let tree = sb.left.join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("locked"), b"x").unwrap();
    fs::write(tree.join("plain"), b"x").unwrap();
    fs::write(&victim, b"x").unwrap();
    fs::set_permissions(tree.join("locked"), fs::Permissions::from_mode(0o444)).unwrap();
    let refresh = Modifiers {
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
    send_mod_key(&mut rt, KeyCode::Char('r'), refresh);
    send_key(&mut rt, KeyCode::Home);
    send_key(&mut rt, KeyCode::Down); // tree
    send_key(&mut rt, KeyCode::Insert);
    send_key(&mut rt, KeyCode::Insert); // obsolete.tmp
    send_key(&mut rt, KeyCode::Function(8));
    assert!(screen_text(&rt).contains("Move 2 selected items to the Trash?"));
    send_key(&mut rt, KeyCode::Escape);
    let delete = |rt: &mut F9Runtime| {
        send_mod_key(rt, KeyCode::Delete, shift);
        send_key(rt, KeyCode::Enter);
    };
    delete(&mut rt);
    assert!(screen_text(&rt).contains("This folder is not empty"));
    send_key(&mut rt, KeyCode::Escape);
    assert!(tree.join("plain").is_file() && victim.is_file());

    // Cancelled items stay selected, and a skipped file keeps its folder.
    delete(&mut rt);
    send_key(&mut rt, KeyCode::Enter); // delete what is in the folder
    assert!(screen_text(&rt).contains("This file is read-only"));
    send_mod_key(&mut rt, KeyCode::Char('s'), option);
    assert!(tree.join("locked").is_file() && !tree.join("plain").exists());
    assert!(!victim.exists());
    delete(&mut rt);
    send_key(&mut rt, KeyCode::Enter);
    send_key(&mut rt, KeyCode::Enter); // the read-only file
    assert!(!tree.exists());

    // A failure offers Retry and Skip; nothing else is lost.
    let sealed = sb.left.join("sealed");
    fs::create_dir(&sealed).unwrap();
    fs::write(sealed.join("kept"), b"x").unwrap();
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o555)).unwrap();
    send_mod_key(&mut rt, KeyCode::Char('r'), refresh);
    send_key(&mut rt, KeyCode::End);
    delete(&mut rt);
    send_key(&mut rt, KeyCode::Enter); // the folder is read-only
    send_key(&mut rt, KeyCode::Enter); // and not empty
    if unsafe { libc::geteuid() } != 0 {
        assert!(screen_text(&rt).contains("Skip all"));
        send_key(&mut rt, KeyCode::Escape);
        assert!(sealed.join("kept").is_file());
    }
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn smoke_000e_native_enumeration() {
    let sb = SmokeSandbox::new("000e");
    fs::write(sb.left.join(".hidden_dot"), b"h").expect("write hidden");
    fs::write(sb.left.join("café_日本語.txt"), b"unicode").expect("write unicode");
    let mut rt = sb.runtime();

    let visible_with_hidden = screen_text(&rt);
    assert!(visible_with_hidden.contains(".hidden_dot"));
    assert!(visible_with_hidden.contains("caf"));

    // Ctrl+H hides dotfiles
    send_mod_key(
        &mut rt,
        KeyCode::Char('h'),
        Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    );
    let visible_no_hidden = screen_text(&rt);
    assert!(!visible_no_hidden.contains(".hidden_dot"));
}

#[test]
fn smoke_000f_command_text_editing() {
    let sb = SmokeSandbox::new("000f");
    fs::write(sb.left.join("Cargo.toml"), b"[package]\n").expect("write");
    let mut rt = sb.runtime();

    // Type prefix and Tab-complete filename
    send_text(&mut rt, "Car");
    send_key(&mut rt, KeyCode::Tab);
    let snap = screen_text(&rt);
    assert!(snap.contains("Cargo.toml"));

    // Escape clears command line; Ctrl+Enter inserts focused entry name
    send_key(&mut rt, KeyCode::Escape);
    send_key(&mut rt, KeyCode::Down);
    send_mod_key(
        &mut rt,
        KeyCode::Enter,
        Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Cargo.toml"));
}

#[test]
fn smoke_0010_batch_rename() {
    let sb = SmokeSandbox::new("0010");
    fs::write(sb.left.join("a.txt"), b"1").expect("write a");
    fs::write(sb.left.join("b.txt"), b"2").expect("write b");
    let mut rt = sb.runtime();

    send_key(&mut rt, KeyCode::Down); // a.txt
    send_key(&mut rt, KeyCode::Insert);
    send_key(&mut rt, KeyCode::Insert); // b.txt
    send_mod_key(
        &mut rt,
        KeyCode::Function(6),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Rename Selected Items"));
    send_text(&mut rt, "item_{nope}");
    assert!(screen_text(&rt).contains("{nope}"));
    send_key(&mut rt, KeyCode::Enter); // Rename is disabled
    assert!(sb.left.join("a.txt").is_file());
    for _ in 0.."item_{nope}".len() {
        send_key(&mut rt, KeyCode::Backspace);
    }
    send_text(&mut rt, "item_0{c}.txt");
    let preview = screen_text(&rt);
    assert!(preview.contains("item_02.txt"), "{preview}");
    assert!(preview.contains("2 selected · 2 changes"), "{preview}");
    send_key(&mut rt, KeyCode::Enter);
    assert!(sb.left.join("item_01.txt").is_file());
    assert!(sb.left.join("item_02.txt").is_file());

    // The renamed files stay selected; a taken name asks before anything changes.
    fs::write(sb.left.join("1.txt"), b"keep").expect("write 1");
    let shift_f6 = |rt: &mut F9Runtime| {
        send_mod_key(
            rt,
            KeyCode::Function(6),
            Modifiers {
                shift: true,
                ..Modifiers::NONE
            },
        );
    };
    shift_f6(&mut rt);
    send_text(&mut rt, "{c}.txt");
    assert!(
        screen_text(&rt).contains("1 collision"),
        "{}",
        screen_text(&rt)
    );
    send_key(&mut rt, KeyCode::Enter);
    assert!(screen_text(&rt).contains("File Already Exists"));
    send_key(&mut rt, KeyCode::Enter); // Skip
    assert_eq!(fs::read(sb.left.join("1.txt")).expect("read"), b"keep");
    assert!(sb.left.join("item_01.txt").is_file());
    assert_eq!(fs::read(sb.left.join("2.txt")).expect("read"), b"2");
}

#[test]
fn smoke_0011_netfs_operations() {
    let sb = SmokeSandbox::new("0011");
    let remote = sb.base.join("remote_root");
    fs::create_dir_all(&remote).expect("mkdir remote");
    fs::write(remote.join("remote_doc.txt"), b"netfs-smoke-ok").expect("write remote doc");
    fs::write(remote.join("zz_doc.txt"), b"second").expect("write second doc");
    let mut rt = sb.runtime();

    assert!(rt.open_netfs_url_in_panel(PanelSide::Left, &format!("file://{}", remote.display())));
    assert!(screen_text(&rt).contains("remote_doc.txt"));

    // Focus remote_doc.txt and F5 copy to right local panel
    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Function(5));
    send_key(&mut rt, KeyCode::Enter);
    assert_eq!(
        fs::read(sb.right.join("remote_doc.txt")).expect("downloaded via netfs"),
        b"netfs-smoke-ok"
    );

    send_key(&mut rt, KeyCode::Insert);
    send_key(&mut rt, KeyCode::Insert);
    send_mod_key(
        &mut rt,
        KeyCode::Function(6),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    send_text(&mut rt, "{c}.txt");
    send_key(&mut rt, KeyCode::Enter);
    assert_eq!(fs::read(remote.join("2.txt")).expect("renamed"), b"second");
    assert!(remote.join("1.txt").is_file() && !remote.join("remote_doc.txt").exists());
}

#[test]
#[allow(clippy::too_many_lines)]
fn smoke_batch_a_panel_commands_and_hooks() {
    let sb = SmokeSandbox::new("batch_a");
    fs::write(sb.left.join("alpha.rs"), b"fn main() { /* needle */ }").expect("write alpha");
    fs::write(sb.left.join("wipe_me.bin"), b"secret-bytes").expect("write wipe_me");
    let mut rt = sb.runtime();
    rt.set_config_root(sb.base.join("cfg"));

    // 1. F7 Make Directory (nested)
    send_key(&mut rt, KeyCode::Function(7));
    assert!(screen_text(&rt).contains("Make Directory"));
    send_text(&mut rt, "nested/sub");
    send_key(&mut rt, KeyCode::Enter);
    assert!(sb.left.join("nested/sub").is_dir());
    fs::write(sb.left.join("nested/sub/inside-nested.txt"), b"nested").unwrap();

    send_mod_key(
        &mut rt,
        KeyCode::Function(7),
        Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Find File"));
    send_key(&mut rt, KeyCode::Backspace);
    send_text(&mut rt, "*.rs");
    send_key(&mut rt, KeyCode::Enter);
    let find_snap = pump_find_until_done(&mut rt);
    assert!(find_snap.contains("Find: *.rs"));
    assert!(find_snap.contains("alpha.rs"));
    assert!(find_snap.contains("New search"));
    send_key(&mut rt, KeyCode::Enter);

    // 3. Ctrl+A File Attributes dialog
    send_mod_key(
        &mut rt,
        KeyCode::Char('a'),
        Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("File Attributes"));
    send_key(&mut rt, KeyCode::Escape);

    // 4. Alt+F1 Location menu
    send_mod_key(
        &mut rt,
        KeyCode::Function(1),
        Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Other panel"));
    send_key(&mut rt, KeyCode::End);
    assert!(screen_text(&rt).contains("Task Manager (Processes)"));
    send_key(&mut rt, KeyCode::Escape);

    // 5. Ctrl+1 Brief multi-column & Ctrl+F6 Size sort
    send_mod_key(
        &mut rt,
        KeyCode::Char('1'),
        Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    );
    send_mod_key(
        &mut rt,
        KeyCode::Function(6),
        Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("s Name"));

    let control = Modifiers {
        control: true,
        ..Modifiers::NONE
    };
    for (key, header) in [
        ('0', "Date"),
        ('2', "Name"),
        ('3', "Time"),
        ('4', "Size"),
        ('5', "Created"),
        ('6', "Description"),
        ('7', "Description"),
        ('8', "Owner"),
        ('9', "Links"),
    ] {
        send_mod_key(&mut rt, KeyCode::Char(key), control);
        assert!(screen_text(&rt).contains(header), "preset Ctrl+{key}");
    }
    for (key, tag) in [(8, "c"), (9, "a"), (10, "d"), (11, "o")] {
        send_mod_key(&mut rt, KeyCode::Function(key), control);
        assert!(
            screen_text(&rt).contains(&format!("{tag} Name")),
            "sort Ctrl+F{key}"
        );
    }
    send_mod_key(&mut rt, KeyCode::Function(12), control);
    assert!(screen_text(&rt).contains("Sort Modes"));
    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Enter);
    assert!(screen_text(&rt).contains("p Name"));

    send_mod_key(
        &mut rt,
        KeyCode::Char('d'),
        Modifiers {
            control: true,
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert!(rt.status_message().contains("Compare:"));

    send_mod_key(
        &mut rt,
        KeyCode::Function(10),
        Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Find Folder"));
    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Right);
    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Enter);
    assert!(screen_text(&rt).contains("inside-nested.txt"));

    send_key(&mut rt, KeyCode::End);
    send_mod_key(&mut rt, KeyCode::Char('g'), control);
    assert!(screen_text(&rt).contains("Apply Command"));
    send_key(&mut rt, KeyCode::Escape);

    // 6. F10 asks before quitting; Escape keeps F9 open and Enter quits
    let quits = |rt: &mut F9Runtime| {
        std::iter::from_fn(|| rt.take_host_call())
            .any(|call| matches!(call, HostCall::UiAction(UiAction::Quit)))
    };
    let question = "Do you want to quit F9?";
    send_key(&mut rt, KeyCode::Function(10));
    assert!(screen_text(&rt).contains(question));
    send_key(&mut rt, KeyCode::Escape);
    assert!(!screen_text(&rt).contains(question));
    assert!(!quits(&mut rt));
    send_key(&mut rt, KeyCode::Function(10));
    send_key(&mut rt, KeyCode::Enter);
    assert!(quits(&mut rt));
    assert!(rt.request_quit());
}

#[test]
#[allow(clippy::too_many_lines)]
fn smoke_batch_b_doc_hex_history_and_archive_dialog() {
    let sb = SmokeSandbox::new("batch_b");
    let cfg_dir = sb.base.join("cfg");
    let doc_path = sb.left.join("notes.rs");
    fs::write(
        &doc_path,
        "fn alpha_1() {\n    let x = 1;\n}\nfn target_fn() {}\nfn alpha_2() {}\n",
    )
    .expect("write");
    let hex_path = sb.left.join("patch.bin");
    fs::write(&hex_path, b"ABCD1234ABCD").expect("write hex");
    let mut rt = sb.runtime();
    rt.set_config_root(cfg_dir.clone());

    assert!(rt.open_document(&doc_path, f9_tui::DocumentMode::Viewer, None));
    send_key(&mut rt, KeyCode::Function(2));
    send_key(&mut rt, KeyCode::Function(7));
    assert!(screen_text(&rt).contains("Search Document"));
    assert!(screen_text(&rt).contains("Regular expression"));
    send_text(&mut rt, "[bad");
    send_mod_key(
        &mut rt,
        KeyCode::Char('r'),
        Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    );
    send_key(&mut rt, KeyCode::Enter);
    let bad_re_snap = screen_text(&rt);
    assert!(bad_re_snap.contains("Search Document"));
    assert!(bad_re_snap.contains("Error:"));

    for _ in 0..5 {
        send_key(&mut rt, KeyCode::Backspace);
    }
    send_text(&mut rt, r"alpha_\d+");
    send_key(&mut rt, KeyCode::Enter);
    assert_eq!(rt.copy_active_text(), "alpha_1");

    send_mod_key(
        &mut rt,
        KeyCode::Function(7),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert_eq!(rt.copy_active_text(), "alpha_2");

    send_mod_key(
        &mut rt,
        KeyCode::Function(7),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert_eq!(rt.copy_active_text(), "alpha_1");

    send_mod_key(
        &mut rt,
        KeyCode::Function(7),
        Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    );
    assert_eq!(rt.copy_active_text(), "alpha_2");

    send_key(&mut rt, KeyCode::Function(5));
    assert!(screen_text(&rt).contains("Go To"));
    send_text(&mut rt, "2");
    send_key(&mut rt, KeyCode::Enter);
    assert_eq!(rt.copy_active_text(), "    let x = 1;");

    send_mod_key(
        &mut rt,
        KeyCode::Function(8),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Select Encoding"));
    send_key(&mut rt, KeyCode::Down);
    send_key(&mut rt, KeyCode::Enter);
    assert!(screen_text(&rt).contains("UTF-8 BOM"));
    send_key(&mut rt, KeyCode::Escape);

    assert!(rt.open_document(&doc_path, f9_tui::DocumentMode::Editor, None));
    send_key(&mut rt, KeyCode::Function(7));
    assert!(screen_text(&rt).contains("Find / Replace"));
    for _ in 0..16 {
        send_key(&mut rt, KeyCode::Backspace);
    }
    send_text(&mut rt, r"alpha_(\d+)");
    send_key(&mut rt, KeyCode::Tab);
    send_text(&mut rt, "omega_$1");
    send_key(&mut rt, KeyCode::Enter);
    send_key(&mut rt, KeyCode::Function(2));
    send_key(&mut rt, KeyCode::Escape);
    let replaced = fs::read_to_string(&doc_path).expect("read replaced");
    assert!(replaced.contains("omega_1"));

    assert!(rt.open_document(&hex_path, f9_tui::DocumentMode::Hex, None));
    send_key(&mut rt, KeyCode::Function(7));
    for _ in 0..16 {
        send_key(&mut rt, KeyCode::Backspace);
    }
    send_text(&mut rt, "ABCD");
    send_key(&mut rt, KeyCode::Enter);
    assert!(screen_text(&rt).contains("0x00000008"));
    send_mod_key(
        &mut rt,
        KeyCode::Function(7),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("0x00000000"));
    send_mod_key(
        &mut rt,
        KeyCode::Function(7),
        Modifiers {
            option: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("0x00000008"));
    send_key(&mut rt, KeyCode::Home);
    send_key(&mut rt, KeyCode::Function(6));
    send_key(&mut rt, KeyCode::Char('5'));
    send_key(&mut rt, KeyCode::Char('a'));
    send_key(&mut rt, KeyCode::Function(2));
    send_key(&mut rt, KeyCode::Escape);
    assert_eq!(fs::read(&hex_path).expect("read patched"), b"ZBCD1234ABCD");

    // 3. Piped <stdin> Save As prompt
    assert!(rt.open_pipe_document("<stdin>", "piped content", f9_tui::DocumentMode::Editor));
    send_key(&mut rt, KeyCode::Function(2));
    assert!(screen_text(&rt).contains("Save As"));
    send_key(&mut rt, KeyCode::Escape);
    send_key(&mut rt, KeyCode::Escape);

    // 4. History persistence to history/command.toml
    send_text(&mut rt, "cd .");
    send_key(&mut rt, KeyCode::Enter);
    assert!(cfg_dir.join("history/command.toml").is_file());
    // The shell runs it; the panels return when it finishes.
    for _ in 0..200 {
        rt.step_frame();
        if screen_text(&rt).contains("Palette") && screen_text(&rt).contains("Name") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // 5. Shift+F1 Create Archive dialog
    send_key(&mut rt, KeyCode::Down); // notes.rs or patch.bin
    send_mod_key(
        &mut rt,
        KeyCode::Function(1),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Create Archive"));
    send_key(&mut rt, KeyCode::Enter);
    let created_any_zip = fs::read_dir(&sb.right)
        .expect("read right")
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().ends_with(".zip"));
    assert!(
        created_any_zip,
        "expected Shift+F1 Create Archive to write zip"
    );

    let shift = Modifiers {
        shift: true,
        ..Modifiers::NONE
    };
    send_key(&mut rt, KeyCode::Tab);
    send_key(&mut rt, KeyCode::End);
    send_mod_key(&mut rt, KeyCode::Function(3), shift);
    assert!(screen_text(&rt).contains("Archive Commands"));
    send_key(&mut rt, KeyCode::Escape);
    send_mod_key(&mut rt, KeyCode::Function(2), shift);
    assert!(screen_text(&rt).contains("Extract Archive"));
    let extracted = sb.base.join("extracted");
    send_mod_key(
        &mut rt,
        KeyCode::Char('a'),
        Modifiers {
            command: true,
            ..Modifiers::NONE
        },
    );
    send_text(&mut rt, &extracted.to_string_lossy());
    send_key(&mut rt, KeyCode::Enter);
    let deadline = Instant::now() + std::time::Duration::from_secs(3);
    while Instant::now() < deadline {
        rt.step_frame();
        if rt.status_message().contains("Extract Archive: completed") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(fs::read_dir(&extracted).unwrap().next().is_some());
    assert!(rt.status_message().contains("Extract Archive: completed"));

    send_mod_key(&mut rt, KeyCode::Function(4), shift);
    assert!(screen_text(&rt).contains("New File"));
    send_text(&mut rt, "created.txt");
    send_key(&mut rt, KeyCode::Enter);
    assert!(!sb.right.join("created.txt").exists());
    send_text(&mut rt, "new content");
    send_key(&mut rt, KeyCode::Function(2));
    send_key(&mut rt, KeyCode::Escape);
    assert_eq!(
        fs::read_to_string(sb.right.join("created.txt")).unwrap(),
        "new content"
    );
}

#[test]
fn smoke_batch_c_async_transfer_copy_and_theme_assets() {
    let sb = SmokeSandbox::new("batch_c");
    let src = sb.left.join("large_chunk.bin");
    let dst = sb.right.join("large_chunk.bin");
    fs::write(&src, vec![0xAB_u8; 512 * 1024]).expect("write chunk");
    let mut rt = sb.runtime();

    // 1. Active text copy (focused panel path + command line)
    send_key(&mut rt, KeyCode::Down);
    assert!(rt.copy_active_text().ends_with("large_chunk.bin"));
    send_text(&mut rt, "echo hello");
    assert_eq!(rt.copy_active_text(), "echo hello");
    send_key(&mut rt, KeyCode::Escape);

    // 2. Active theme
    assert!(!rt.displayed_theme().spec.manifest.name.is_empty());

    // 3. A transfer completes on the worker.
    send_key(&mut rt, KeyCode::Function(5));
    send_key(&mut rt, KeyCode::Enter);
    step_until(&mut rt, |_| dst.is_file());
    assert_eq!(fs::metadata(&dst).expect("meta").len(), 512 * 1024);

    // 4. Cancelling a folder copy at a conflict leaves the rest uncopied.
    let option = Modifiers {
        option: true,
        ..Modifiers::NONE
    };
    for dir in [&sb.left, &sb.right] {
        fs::create_dir(dir.join("folder")).expect("create folder");
    }
    fs::write(sb.left.join("folder/a.txt"), b"new").expect("write a");
    fs::write(sb.left.join("folder/b.txt"), b"other").expect("write b");
    fs::write(sb.right.join("folder/a.txt"), b"old").expect("write old a");
    send_mod_key(
        &mut rt,
        KeyCode::Char('r'),
        Modifiers {
            control: true,
            ..Modifiers::NONE
        },
    );
    send_key(&mut rt, KeyCode::Home);
    send_key(&mut rt, KeyCode::Down); // folder
    let copy_folder = |rt: &mut F9Runtime| {
        send_key(rt, KeyCode::Function(5));
        send_key(rt, KeyCode::Enter);
        step_until(rt, |rt| screen_text(rt).contains("File Already Exists"));
    };
    copy_folder(&mut rt);
    send_key(&mut rt, KeyCode::Function(3));
    assert!(screen_text(&rt).contains("old"));
    assert!(!screen_text(&rt).contains("File Already Exists"));
    send_key(&mut rt, KeyCode::Escape);
    step_until(&mut rt, |rt| {
        screen_text(rt).contains("File Already Exists")
    });
    send_key(&mut rt, KeyCode::Escape);
    step_until(&mut rt, |rt| rt.status_message().contains("cancelled"));
    assert_eq!(fs::read(sb.right.join("folder/a.txt")).unwrap(), b"old");
    assert!(!sb.right.join("folder/b.txt").exists());

    // 5. Overwriting from the conflict dialog copies the whole folder.
    copy_folder(&mut rt);
    send_mod_key(&mut rt, KeyCode::Char('o'), option);
    step_until(&mut rt, |rt| rt.status_message().contains("completed"));
    assert_eq!(fs::read(sb.right.join("folder/a.txt")).unwrap(), b"new");

    // 6. Shift+F6 on one item renames it in place and keeps the cursor on it.
    send_key(&mut rt, KeyCode::End); // large_chunk.bin
    send_mod_key(
        &mut rt,
        KeyCode::Function(6),
        Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    );
    assert!(screen_text(&rt).contains("Rename large_chunk.bin to:"));
    send_text(&mut rt, "Renamed.bin");
    send_key(&mut rt, KeyCode::Enter);
    assert!(sb.left.join("Renamed.bin").is_file());
    assert!(rt.copy_active_text().ends_with("Renamed.bin"));
}

fn step_until(rt: &mut F9Runtime, done: impl Fn(&F9Runtime) -> bool) {
    for _ in 0..600 {
        if done(rt) {
            return;
        }
        rt.step_frame();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("timed out: {}", screen_text(rt));
}

#[test]
fn smoke_eacces_sudo_elevation_and_session_reuse() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    // Root bypasses POSIX 0555 write checks; skip only if test runner itself is UID 0.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let sb = SmokeSandbox::new("sudo_elevation");
    let cfg_dir = sb.base.join("cfg");
    let ro_dir = sb.left.clone();
    fs::write(sb.right.join("payload.txt"), b"elevated-copy-ok").expect("write payload");

    let mut rt = sb.runtime();
    rt.set_config_root(cfg_dir);

    // Enable Administrator Elevation with confirmation prompt in live settings
    let mut settings = rt.settings().clone();
    settings.system.sudo_enabled = true;
    settings.system.sudo_confirm_modify = true;
    settings.system.sudo_password_expiration_secs = 300;
    rt.commit_settings(settings).expect("commit sudo settings");

    let launch_count = Arc::new(AtomicUsize::new(0));
    let launch_count_cb = Arc::clone(&launch_count);
    let ro_dir_cb = ro_dir.clone();
    let sock_record = Arc::new(std::sync::Mutex::new(None::<std::path::PathBuf>));
    let sock_record_cb = Arc::clone(&sock_record);

    rt.set_sudo_launcher_for_test(Arc::new(move |sock_path, uid, _timeout| {
        launch_count_cb.fetch_add(1, Ordering::SeqCst);
        // Simulate root privileges overcoming 0555 on the target directory in test sandbox
        let _ = fs::set_permissions(&ro_dir_cb, fs::Permissions::from_mode(0o755));
        if let Ok(mut guard) = sock_record_cb.lock() {
            *guard = Some(sock_path.to_path_buf());
        }
        let sock_srv = sock_path.to_path_buf();
        let me = f9_sudo_helper::own_process().expect("own audit token");
        let client = f9_sudo_helper::Client::new(uid, me);
        let _ = std::thread::spawn(move || {
            let _ = f9_sudo_helper::serve_socket_with_timeout(
                &sock_srv,
                client,
                Duration::from_secs(15),
            );
        });
        for _ in 0..100 {
            if sock_path.exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        sock_path.exists()
    }));

    // 1. Make left panel directory read-only (0555) and attempt F7 Make Directory -> EACCES
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).expect("chmod 0555");
    send_key(&mut rt, KeyCode::Function(7));
    assert!(screen_text(&rt).contains("Make Directory"));
    send_text(&mut rt, "root_created/inner");
    send_key(&mut rt, KeyCode::Enter);

    // Expect Administrator Elevation confirmation dialog
    assert!(
        screen_text(&rt).contains("Administrator Elevation"),
        "expected Administrator Elevation prompt on EACCES"
    );
    // Confirm elevation -> spawns helper once, executes MkdirAll over Unix socket
    send_key(&mut rt, KeyCode::Enter);
    assert!(ro_dir.join("root_created/inner").is_dir());
    assert!(rt.sudo_session_active());
    assert_eq!(launch_count.load(Ordering::SeqCst), 1);

    // 2. Re-lock left panel directory (0555) and F5 Copy from right -> left -> EACCES reuses cached session!
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).expect("chmod 0555 again");
    send_key(&mut rt, KeyCode::Tab); // Focus right panel
    send_key(&mut rt, KeyCode::Down); // Focus payload.txt
    send_key(&mut rt, KeyCode::Function(5)); // Copy -> left (read-only)
    send_key(&mut rt, KeyCode::Enter);
    assert!(screen_text(&rt).contains("Administrator Elevation"));
    // Unlock before elevated helper runs (same process uid in non-root test)
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).expect("chmod 0755");
    send_key(&mut rt, KeyCode::Enter);
    assert_eq!(
        fs::read(ro_dir.join("payload.txt")).expect("elevated copy"),
        b"elevated-copy-ok"
    );
    // Cached helper reused without launching a second time!
    assert_eq!(launch_count.load(Ordering::SeqCst), 1);

    // 3. Dropping runtime sends Shutdown and removes socket cleanly
    let sock_path = sock_record.lock().expect("lock").clone().expect("socket");
    drop(rt);
    std::thread::sleep(Duration::from_millis(50));
    assert!(!sock_path.exists());
}
