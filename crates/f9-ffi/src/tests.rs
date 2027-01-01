use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use f9_app::{F9Runtime, Waits};
use f9_contracts::KeyCode;
use f9_core::ConfigStore;

use super::*;
use crate::bridges::SwiftHost;
use crate::config_bridge::{self, ConfigSnapshotDto};

/// A runtime with the Swift host, in throwaway folders.
fn runtime(name: &str) -> (PathBuf, F9Runtime) {
    let base = std::env::temp_dir().join(format!("f9-ffi-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temp dir");
    let rt = F9Runtime::with_services(
        100,
        30,
        None,
        [base.clone(), base.clone()],
        ConfigStore::from_root(base.join("config")),
        Arc::new(SwiftHost),
        Waits::PATIENT,
    );
    (base, rt)
}

#[test]
fn input_translation_of_key_codes_and_modifiers() {
    assert_eq!(decode_key_code(0, 0xF746), None);
    assert_eq!(decode_key_code(0, 0xF727), None);
    for (kind, codepoint, code) in [
        (0, 'a' as u32, Some(KeyCode::Char('a'))),
        (15, 0, Some(KeyCode::Insert)),
        (1, 13, Some(KeyCode::Function(13))),
        (1, 20, Some(KeyCode::Function(20))),
        (17, 5, Some(KeyCode::KeypadDigit(5))),
        (17, 10, None),
        (18, 0, Some(KeyCode::KeypadPlus)),
        (19, 0, Some(KeyCode::KeypadMinus)),
        (20, 0, Some(KeyCode::KeypadMultiply)),
        (21, 0, Some(KeyCode::KeypadDivide)),
        (22, 0, Some(KeyCode::KeypadDecimal)),
        (23, 0, Some(KeyCode::KeypadEquals)),
        (24, 0, Some(KeyCode::KeypadClear)),
    ] {
        assert_eq!(decode_key_code(kind, codepoint), code, "{kind} {codepoint}");
    }

    let rctrl = decode_modifiers(1 << 4);
    assert!(rctrl.control && rctrl.right_control && rctrl.any_control());
    let ropt = decode_modifiers(1 << 5);
    assert!(!ropt.option && ropt.right_option && ropt.any_option());
    let lopt = decode_modifiers(1 << 2);
    assert!(lopt.option && !lopt.right_option && lopt.any_option());
}

#[test]
fn entry_points_refuse_nested_calls_and_let_the_host_call_back() {
    static LAST_UI_ACTION: AtomicU32 = AtomicU32::new(0);
    thread_local! {
        static HOST_RUNTIME: Cell<*mut F9Runtime> = const { Cell::new(std::ptr::null_mut()) };
        static HOST_COLS: Cell<u16> = const { Cell::new(0) };
    }
    unsafe extern "C" fn capture_ui_action(action_id: u32) {
        LAST_UI_ACTION.store(action_id, Ordering::SeqCst);
        let runtime = HOST_RUNTIME.get();
        if !runtime.is_null() {
            HOST_COLS.set(unsafe { f9_runtime_grid_view(runtime) }.cols);
        }
    }

    let (base, mut rt) = runtime("borrow");
    unsafe { f9_register_ui_action_callback(Some(capture_ui_action)) };
    let host = &raw mut rt;
    let maximize = || unsafe { f9_runtime_send_key(host, 1, 9, 1 << 2) };
    let cols = || unsafe { f9_runtime_grid_view(host) }.cols;

    HOST_RUNTIME.set(host);
    assert!(maximize());
    assert_eq!(HOST_COLS.get(), 100);
    HOST_RUNTIME.set(std::ptr::null_mut());

    LAST_UI_ACTION.store(0, Ordering::SeqCst);
    let writing = runtime_borrow::Borrowed::exclusive(host).expect("free runtime");
    assert!(!maximize());
    assert!(!unsafe { f9_runtime_request_quit(host) });
    assert_eq!(cols(), 0);
    drop(writing);
    let reading = runtime_borrow::Borrowed::shared(host).expect("free runtime");
    assert!(!maximize());
    assert_eq!(cols(), 100);
    assert_eq!(LAST_UI_ACTION.load(Ordering::SeqCst), 0);
    drop(reading);
    assert!(maximize());
    assert_eq!(
        LAST_UI_ACTION.load(Ordering::SeqCst),
        config_bridge::F9_UI_ACTION_TOGGLE_MAXIMIZED
    );

    unsafe { f9_register_ui_action_callback(None) };
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn config_windows_read_and_write_typed_documents() {
    let (base, mut rt) = runtime("config");

    let snap = config_bridge::config_snapshot(&rt, true);
    assert!(snap.themes.len() >= 3);
    assert_eq!(snap.about.modules.len(), 7);
    let json = serde_json::to_string(&snap).expect("serialize snapshot");
    let read: ConfigSnapshotDto = serde_json::from_str(&json).expect("deserialize snapshot");
    assert_eq!(read.active_theme.manifest.name, "F9 Classic");
    assert_eq!(read.theme_slot, f9_contracts::ThemeSlot::Always);
    assert_eq!(config_bridge::theme_slot(3), None);
    let dark = config_bridge::theme_slot(2).expect("dark slot");
    let draft = config_bridge::load_theme(&rt, dark, "F9 Gold").expect("load theme");
    assert_eq!(draft.source_name, "F9 Gold");
    assert!(config_bridge::config_snapshot(&rt, false).themes.is_empty());
    assert!(!config_bridge::theme_assets(&rt).theme_name.is_empty());

    // The Settings window sends only its own sections; the rest is kept.
    let mut settings = rt.settings().clone();
    settings.viewer.scrollbar = false;
    settings.viewer.grep_history = vec!["alpha".to_owned()];
    settings.viewer.grep_exclude_history = vec!["beta".to_owned()];
    rt.commit_settings(settings).expect("commit settings");
    let mut sent = serde_json::to_value(rt.settings()).unwrap();
    sent.as_object_mut().unwrap().remove("viewer");
    sent["panels"]["show_free_space"] = false.into();
    config_bridge::commit_settings_json(&mut rt, sent.to_string().as_bytes())
        .expect("commit partial settings");
    assert!(!rt.settings().viewer.scrollbar);
    assert!(!rt.settings().panels.show_free_space);
    sent["viewer"] = serde_json::json!({ "line_numbers": true, "scrollbar": true });
    config_bridge::commit_settings_json(&mut rt, sent.to_string().as_bytes())
        .expect("commit viewer settings");
    let viewer = &rt.settings().viewer;
    assert!(viewer.line_numbers && viewer.scrollbar && !rt.settings().editor.line_numbers);
    assert_eq!(viewer.grep_history, ["alpha"]);
    assert_eq!(viewer.grep_exclude_history, ["beta"]);

    let _ = fs::remove_dir_all(&base);
}
