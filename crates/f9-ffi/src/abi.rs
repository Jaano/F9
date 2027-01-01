//! C ABI entry points.

use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use f9_app::F9Runtime;
use f9_contracts::{
    AssociationsFile, InputEvent, KeyCode, Modifiers, MouseButton, SitesFile, ThemeSpec,
    UserMenuFile,
};
use f9_tui::{DocumentMode, ScreenSelection};

use crate::bridges::SwiftHost;
use crate::config_bridge;
use crate::runtime_borrow::{Borrowed, borrow_mut, read_runtime, refuse, run_frame, with_runtime};
use crate::{F9DirtyRect, F9GridView};

pub(crate) const fn decode_modifiers(bits: u8) -> Modifiers {
    let right_control = (bits & (1 << 4)) != 0;
    let right_option = (bits & (1 << 5)) != 0;
    Modifiers {
        shift: (bits & (1 << 0)) != 0,
        control: (bits & (1 << 1)) != 0 || right_control,
        option: (bits & (1 << 2)) != 0,
        command: (bits & (1 << 3)) != 0,
        right_control,
        right_option,
    }
}

pub(crate) fn decode_key_code(key_kind: u32, codepoint: u32) -> Option<KeyCode> {
    match key_kind {
        0 => char::from_u32(codepoint)
            .filter(|&ch| !matches!(ch as u32, 0xF700..=0xF8FF))
            .map(KeyCode::Char),
        1 => u8::try_from(codepoint).ok().map(KeyCode::Function),
        2 => Some(KeyCode::Enter),
        3 => Some(KeyCode::Escape),
        4 => Some(KeyCode::Backspace),
        5 => Some(KeyCode::Delete),
        6 => Some(KeyCode::Tab),
        7 => Some(KeyCode::Up),
        8 => Some(KeyCode::Down),
        9 => Some(KeyCode::Left),
        10 => Some(KeyCode::Right),
        11 => Some(KeyCode::Home),
        12 => Some(KeyCode::End),
        13 => Some(KeyCode::PageUp),
        14 => Some(KeyCode::PageDown),
        15 => Some(KeyCode::Insert),
        16 => Some(KeyCode::StandaloneOptionTap),
        17 => u8::try_from(codepoint)
            .ok()
            .filter(|&d| d <= 9)
            .map(KeyCode::KeypadDigit),
        18 => Some(KeyCode::KeypadPlus),
        19 => Some(KeyCode::KeypadMinus),
        20 => Some(KeyCode::KeypadMultiply),
        21 => Some(KeyCode::KeypadDivide),
        22 => Some(KeyCode::KeypadDecimal),
        23 => Some(KeyCode::KeypadEquals),
        24 => Some(KeyCode::KeypadClear),
        _ => None,
    }
}

fn new_runtime(cols: u16, rows: u16, themes_dir: Option<PathBuf>) -> *mut F9Runtime {
    let host = Arc::new(SwiftHost);
    Box::into_raw(Box::new(F9Runtime::with_host(cols, rows, themes_dir, host)))
}

#[unsafe(no_mangle)]
pub extern "C" fn f9_runtime_create(cols: u16, rows: u16) -> *mut F9Runtime {
    let _core_version = f9_core::core_banner();
    new_runtime(cols, rows, None)
}

/// Creates an `F9Runtime` with an explicit bundled themes directory path.
///
/// # Safety
/// `themes_dir_utf8` must either be null or point to a valid NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_create_with_themes(
    cols: u16,
    rows: u16,
    themes_dir_utf8: *const c_char,
) -> *mut F9Runtime {
    let _core_version = f9_core::core_banner();
    let themes_dir = if themes_dir_utf8.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees valid NUL-terminated string when non-null.
        unsafe { CStr::from_ptr(themes_dir_utf8) }
            .to_str()
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    new_runtime(cols, rows, themes_dir)
}

/// Destroys an `F9Runtime` created by `f9_runtime_create`.
///
/// # Safety
/// `runtime` must either be null or a valid pointer previously returned by `f9_runtime_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_destroy(runtime: *mut F9Runtime) {
    if runtime.is_null() {
        return;
    }
    // A runtime that an entry point still holds is leaked rather than freed under it.
    let Some(_held) = Borrowed::exclusive(runtime) else {
        refuse("f9_runtime_destroy");
        return;
    };
    // SAFETY: Caller guarantees `runtime` came from `f9_runtime_create` and is uniquely owned.
    unsafe {
        drop(Box::from_raw(runtime));
    }
}

/// Whether the app may terminate. Otherwise a dialog asks what would be lost, and the quit UI
/// action is emitted once that is settled.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_request_quit(runtime: *mut F9Runtime) -> bool {
    unsafe { with_runtime(runtime, "f9_runtime_request_quit", F9Runtime::request_quit) }
        // A refused call must not let the app terminate.
        .unwrap_or(runtime.is_null())
}

/// Takes in what changed, advances the animations and renders. Call it after a wake and after
/// the delay [`f9_runtime_next_frame_delay_ms`] gave.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_step_frame(runtime: *mut F9Runtime) {
    unsafe { run_frame(runtime) };
}

/// Milliseconds until a frame is due without a wake, or `-1` when none is.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_next_frame_delay_ms(runtime: *mut F9Runtime) -> i64 {
    let delay = unsafe {
        borrow_mut(
            runtime,
            "f9_runtime_next_frame_delay_ms",
            F9Runtime::next_frame_in,
        )
    };
    delay.flatten().map_or(-1, |delay| {
        // Rounded up, so that the timer does not fire just before what it waits for.
        i64::try_from(delay.as_micros().div_ceil(1000)).unwrap_or(i64::MAX)
    })
}

/// Resizes the active character grid.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_resize(runtime: *mut F9Runtime, cols: u16, rows: u16) {
    unsafe {
        with_runtime(runtime, "f9_runtime_resize", |rt| rt.resize(cols, rows));
    }
}

/// Returns a zero-copy read-only snapshot view of the active `CellGrid` and its dirty rects.
///
/// # Safety
/// `runtime` must either be null or a valid `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_grid_view(runtime: *const F9Runtime) -> F9GridView {
    unsafe { read_runtime(runtime, "f9_runtime_grid_view", grid_view) }.unwrap_or(F9GridView {
        cells: core::ptr::null(),
        len: 0,
        cols: 0,
        rows: 0,
        generation: 0,
        dirty_rects: core::ptr::null(),
        dirty_rect_count: 0,
    })
}

fn grid_view(rt: &F9Runtime) -> F9GridView {
    let grid = rt.grid();
    let cells = grid.cells();
    let dirty: &[F9DirtyRect] = rt.dirty_rects();
    F9GridView {
        cells: cells.as_ptr(),
        len: cells.len(),
        cols: grid.cols(),
        rows: grid.rows(),
        generation: grid.generation(),
        dirty_rects: dirty.as_ptr(),
        dirty_rect_count: dirty.len(),
    }
}

/// Returns the number of statically compiled-in modules wired into the runtime.
///
/// # Safety
/// `runtime` must either be null or a valid `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_module_count(runtime: *const F9Runtime) -> usize {
    unsafe { read_runtime(runtime, "f9_runtime_module_count", F9Runtime::module_count) }
        .unwrap_or(0)
}

/// Switches the active theme by name (`"NU8"`, `"F9 Classic"`, `"F9 Gold"`, etc.).
///
/// # Safety
/// `runtime` must be valid and `theme_name_utf8` must be a valid NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_set_theme(
    runtime: *mut F9Runtime,
    theme_name_utf8: *const c_char,
) -> bool {
    if theme_name_utf8.is_null() {
        return false;
    }
    let Ok(name) = unsafe { CStr::from_ptr(theme_name_utf8) }.to_str() else {
        return false;
    };
    unsafe { with_runtime(runtime, "f9_runtime_set_theme", |rt| rt.set_theme(name)) }
        .unwrap_or(false)
}

/// Delivers a keyboard event (including standalone Option tap) to the active UI shell.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_send_key(
    runtime: *mut F9Runtime,
    key_kind: u32,
    codepoint: u32,
    modifiers: u8,
) -> bool {
    let Some(code) = decode_key_code(key_kind, codepoint) else {
        return false;
    };
    let event = InputEvent::Key {
        code,
        modifiers: decode_modifiers(modifiers),
    };
    unsafe { with_runtime(runtime, "f9_runtime_send_key", |rt| rt.handle_input(&event)) }
        .unwrap_or(false)
}

/// Delivers committed UTF-8 text (e.g., from macOS `NSTextInputClient::insertText`).
///
/// # Safety
/// `runtime` must be valid and `utf8_ptr` must be valid for `utf8_len` bytes when `utf8_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_send_text(
    runtime: *mut F9Runtime,
    utf8_ptr: *const u8,
    utf8_len: usize,
) -> bool {
    if utf8_ptr.is_null() || utf8_len == 0 {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(utf8_ptr, utf8_len) };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return false;
    };
    let event = InputEvent::Text(text.to_owned());
    unsafe {
        with_runtime(runtime, "f9_runtime_send_text", |rt| {
            rt.handle_input(&event)
        })
    }
    .unwrap_or(false)
}

/// Updates or clears the active IME preedit (marked) text string.
///
/// # Safety
/// `runtime` must be valid and `utf8_ptr` must be valid for `utf8_len` bytes when `utf8_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_set_ime_preedit(
    runtime: *mut F9Runtime,
    utf8_ptr: *const u8,
    utf8_len: usize,
) {
    let preedit = if utf8_ptr.is_null() || utf8_len == 0 {
        None
    } else {
        let bytes = unsafe { core::slice::from_raw_parts(utf8_ptr, utf8_len) };
        let Ok(text) = core::str::from_utf8(bytes) else {
            return;
        };
        Some(text.to_owned())
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_set_ime_preedit", |rt| {
            rt.set_ime_preedit(preedit);
        });
    }
}

/// Delivers a mouse press, release, or scroll wheel event.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_send_mouse(
    runtime: *mut F9Runtime,
    mouse_kind: u8,
    col: u16,
    row: u16,
    button: u8,
    modifiers: u8,
    delta_y: i16,
) -> bool {
    let btn = match button {
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        _ => MouseButton::Left,
    };
    let event = match mouse_kind {
        0 => InputEvent::MouseDown {
            col,
            row,
            button: btn,
            modifiers: decode_modifiers(modifiers),
        },
        1 => InputEvent::MouseUp {
            col,
            row,
            button: btn,
        },
        2 => InputEvent::Scroll { col, row, delta_y },
        3 => InputEvent::MouseDoubleClick { col, row },
        _ => return false,
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_send_mouse", |rt| {
            rt.handle_input(&event)
        })
    }
    .unwrap_or(false)
}

/// Notifies the Rust shell when the main macOS window gains or loses keyboard focus.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_focus_changed(runtime: *mut F9Runtime, focused: bool) -> bool {
    let event = InputEvent::FocusChanged(focused);
    unsafe {
        with_runtime(runtime, "f9_runtime_focus_changed", |rt| {
            rt.handle_input(&event)
        })
    }
    .unwrap_or(false)
}

/// Updates the held modifier keys used by the function keybar.
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_modifiers_changed(
    runtime: *mut F9Runtime,
    modifiers: u8,
) -> bool {
    let event = InputEvent::ModifiersChanged(decode_modifiers(modifiers));
    unsafe {
        with_runtime(runtime, "f9_runtime_modifiers_changed", |rt| {
            rt.handle_input(&event)
        })
    }
    .unwrap_or(false)
}

/// Checks whether a grid cell is part of the active function keybar.
/// # Safety
/// `runtime` must either be null or a valid `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_keybar_contains(
    runtime: *const F9Runtime,
    col: u16,
    row: u16,
) -> bool {
    unsafe {
        read_runtime(runtime, "f9_runtime_keybar_contains", |rt| {
            rt.keybar_contains(col, row)
        })
    }
    .unwrap_or(false)
}

/// Extracts plain Unicode text for a mouse screen selection from `anchor` to `current`,
/// in reading order or as a `block`, translating PUA `U+E000..=U+E0FF` chrome glyphs.
/// Returns the required byte count; writes up to `out_cap` bytes when `out_buf` is non-null.
///
/// # Safety
/// `runtime` must be valid; if `out_buf` is non-null, it must be writable for `out_cap` bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn f9_runtime_screen_selection_copy(
    runtime: *const F9Runtime,
    anchor_col: u16,
    anchor_row: u16,
    current_col: u16,
    current_row: u16,
    block: bool,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let selection = ScreenSelection {
        anchor: (anchor_col, anchor_row),
        current: (current_col, current_row),
        block,
    };
    let Some(text) = (unsafe {
        read_runtime(runtime, "f9_runtime_screen_selection_copy", |rt| {
            rt.screen_selection_copy(&selection)
        })
    }) else {
        return 0;
    };
    unsafe { write_bytes_to_out_buf(text.as_bytes(), out_buf, out_cap) }
}

/// Starts the terminal shell before it is first shown, so the panel command line can show
/// the shell's own prompt.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_start_shell(runtime: *mut F9Runtime) {
    unsafe {
        with_runtime(
            runtime,
            "f9_runtime_start_shell",
            F9Runtime::ensure_terminal_session,
        );
    }
}

/// Whether the mouse is to do anything; without it the host must not start a selection either.
///
/// # Safety
/// `runtime` must either be null or a valid `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_mouse_enabled(runtime: *const F9Runtime) -> bool {
    unsafe {
        read_runtime(
            runtime,
            "f9_runtime_mouse_enabled",
            F9Runtime::mouse_enabled,
        )
    }
    .unwrap_or(false)
}

/// Whether the host should let macOS compose characters from Option now, instead of sending
/// Option with the plain key.
///
/// # Safety
/// `runtime` must either be null or a valid `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_option_types_text(runtime: *const F9Runtime) -> bool {
    unsafe {
        read_runtime(
            runtime,
            "f9_runtime_option_types_text",
            F9Runtime::option_types_text,
        )
    }
    .unwrap_or(false)
}

/// Returns and clears whether the last left press landed where nothing claims the mouse,
/// so the host should start a mouse text selection without Shift.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_take_quick_edit_request(runtime: *mut F9Runtime) -> bool {
    unsafe {
        with_runtime(runtime, "f9_runtime_take_quick_edit_request", |rt| {
            rt.take_quick_edit_request()
        })
    }
    .unwrap_or(false)
}

/// Opens a sample >2s cancellable `StatusDialog` overlay for interactive/visual verification.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_open_sample_status_dialog(runtime: *mut F9Runtime) {
    unsafe {
        with_runtime(
            runtime,
            "f9_runtime_open_sample_status_dialog",
            F9Runtime::open_sample_status_dialog,
        );
    }
}

/// Opens a sample Copy dialog for interactive/visual verification.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_open_sample_copy_dialog(runtime: *mut F9Runtime) {
    unsafe {
        with_runtime(
            runtime,
            "f9_runtime_open_sample_copy_dialog",
            F9Runtime::open_sample_copy_dialog,
        );
    }
}

/// Applies parsed CLI arguments (`-e`, `-v`, `-d`, `-`, `f9edit`) and optional piped stdin UTF-8 bytes.
///
/// # Safety
/// `runtime` must be valid, `argv` must point to `argc` NUL-terminated strings when `argc > 0`,
/// and `piped_utf8` must be valid for `piped_len` bytes when non-null.
#[unsafe(no_mangle)]
#[allow(clippy::similar_names)]
pub unsafe extern "C" fn f9_runtime_apply_cli(
    runtime: *mut F9Runtime,
    argv: *const *const c_char,
    argc: usize,
    piped_utf8: *const u8,
    piped_len: usize,
) -> bool {
    let mut parsed_args = Vec::with_capacity(argc);
    if !argv.is_null() && argc > 0 {
        let ptrs = unsafe { core::slice::from_raw_parts(argv, argc) };
        for &ptr in ptrs {
            if !ptr.is_null() {
                if let Ok(s) = unsafe { CStr::from_ptr(ptr) }.to_str() {
                    parsed_args.push(s.to_owned());
                }
            }
        }
    }
    let piped = if piped_utf8.is_null() {
        None
    } else {
        let bytes = unsafe { core::slice::from_raw_parts(piped_utf8, piped_len) };
        Some(String::from_utf8_lossy(bytes).into_owned())
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_apply_cli", |rt| {
            rt.apply_cli_args(&parsed_args, piped.as_deref())
        })
    }
    .unwrap_or(false)
}

/// Opens a file directly in Viewer (`edit_mode == false`) or Editor (`edit_mode == true`) mode.
///
/// # Safety
/// `runtime` must be valid and `path_utf8` must be a valid NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_open_file(
    runtime: *mut F9Runtime,
    path_utf8: *const c_char,
    edit_mode: bool,
    line: usize,
) -> bool {
    if path_utf8.is_null() {
        return false;
    }
    let Ok(path_str) = unsafe { CStr::from_ptr(path_utf8) }.to_str() else {
        return false;
    };
    let mode = if edit_mode {
        DocumentMode::Editor
    } else {
        DocumentMode::Viewer
    };
    let jump = (line > 0).then_some(line);
    unsafe {
        with_runtime(runtime, "f9_runtime_open_file", |rt| {
            rt.open_file(Path::new(path_str), mode, jump)
        })
    }
    .unwrap_or(false)
}

/// Opens two files side by side in `DiffView`.
///
/// # Safety
/// `runtime` must be valid and both paths must be valid NUL-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_open_diff(
    runtime: *mut F9Runtime,
    left_utf8: *const c_char,
    right_utf8: *const c_char,
) -> bool {
    if left_utf8.is_null() || right_utf8.is_null() {
        return false;
    }
    let (Ok(l), Ok(r)) = (
        unsafe { CStr::from_ptr(left_utf8) }.to_str(),
        unsafe { CStr::from_ptr(right_utf8) }.to_str(),
    ) else {
        return false;
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_open_diff", |rt| {
            rt.open_compare(Path::new(l), Path::new(r))
        })
    }
    .unwrap_or(false)
}

/// Pastes UTF-8 clipboard text into the active terminal (with multiline confirmation guard) or input.
///
/// # Safety
/// `runtime` must be valid and `utf8_ptr` must be valid for `utf8_len` bytes when `utf8_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_paste_text(
    runtime: *mut F9Runtime,
    utf8_ptr: *const u8,
    utf8_len: usize,
) -> bool {
    if utf8_ptr.is_null() || utf8_len == 0 {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(utf8_ptr, utf8_len) };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return false;
    };
    unsafe { with_runtime(runtime, "f9_runtime_paste_text", |rt| rt.paste_text(text)) }
        .unwrap_or(false)
}

/// Copies the active focused text (dialog input, command line, document line, or focused path)
/// into `out_buf` for macOS `Cmd+C` clipboard integration.
///
/// # Safety
/// `runtime` must be valid; if `out_buf` is non-null, it must be writable for `out_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_copy_active_text(
    runtime: *const F9Runtime,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(text) = (unsafe {
        read_runtime(
            runtime,
            "f9_runtime_copy_active_text",
            F9Runtime::copy_active_text,
        )
    }) else {
        return 0;
    };
    unsafe { write_bytes_to_out_buf(text.as_bytes(), out_buf, out_cap) }
}

/// Serializes active theme renderer assets (`font.bundled`, `pixel_art_scaling`, custom glyph files)
/// as UTF-8 JSON for Swift `F9ConsoleRenderer`.
///
/// # Safety
/// `runtime` must be valid; if `out_buf` is non-null, it must be writable for `out_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_active_theme_assets_json(
    runtime: *const F9Runtime,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(dto) = (unsafe {
        read_runtime(
            runtime,
            "f9_runtime_active_theme_assets_json",
            config_bridge::theme_assets,
        )
    }) else {
        return 0;
    };
    let Ok(json) = serde_json::to_vec(&dto) else {
        return 0;
    };
    unsafe { write_bytes_to_out_buf(&json, out_buf, out_cap) }
}

/// The user's answer to the application picker; a null or empty path means nothing was picked.
///
/// # Safety
/// `runtime` must be valid, and `app_path_utf8` null or a valid NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_application_chosen(
    runtime: *mut F9Runtime,
    request: u64,
    app_path_utf8: *const c_char,
) {
    let app = (!app_path_utf8.is_null())
        .then(|| unsafe { CStr::from_ptr(app_path_utf8) }.to_str().ok())
        .flatten()
        .filter(|path| !path.is_empty())
        .map(Path::new);
    unsafe {
        with_runtime(runtime, "f9_runtime_application_chosen", |rt| {
            rt.application_chosen(request, app);
        });
    }
}

unsafe fn write_bytes_to_out_buf(bytes: &[u8], out_buf: *mut u8, out_cap: usize) -> usize {
    if out_buf.is_null() || out_cap == 0 {
        return bytes.len();
    }
    let copy_len = bytes.len().min(out_cap);
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, copy_len);
    }
    copy_len
}

/// Writes the `Host` aliases of the user's SSH configuration as a JSON array of strings.
/// It reads files, so call it off the main thread.
///
/// # Safety
/// `out_buf` must be writable for `out_cap` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_netfs_ssh_aliases_json(out_buf: *mut u8, out_cap: usize) -> usize {
    let aliases = f9_mod_netfs::user_config_file()
        .map_or_else(Vec::new, |file| f9_mod_netfs::host_aliases(&file));
    let Ok(json) = serde_json::to_vec(&aliases) else {
        return 0;
    };
    unsafe { write_bytes_to_out_buf(&json, out_buf, out_cap) }
}

/// Writes what the SSH configuration makes of `host` as JSON; zero if it can't be resolved.
/// An empty `user` and a zero `port` come from the configuration. It runs `ssh -G`, so call it
/// off the main thread.
///
/// # Safety
/// `host_utf8` and `user_utf8` must be valid NUL-terminated UTF-8, and `out_buf` writable for
/// `out_cap` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_netfs_ssh_resolve_json(
    host_utf8: *const c_char,
    user_utf8: *const c_char,
    port: u16,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    if host_utf8.is_null() || user_utf8.is_null() {
        return 0;
    }
    let (Ok(host), Ok(user)) = (
        unsafe { CStr::from_ptr(host_utf8) }.to_str(),
        unsafe { CStr::from_ptr(user_utf8) }.to_str(),
    ) else {
        return 0;
    };
    let Ok(config) = f9_mod_netfs::resolve_ssh_config(
        host,
        Some(user).filter(|user| !user.is_empty()),
        Some(port).filter(|port| *port != 0),
        None,
    ) else {
        return 0;
    };
    let resolved = serde_json::json!({
        "host_name": config.host_name,
        "user": config.user,
        "port": config.port,
        "through_proxy": !config.proxy_jump.is_empty() || config.proxy_command.is_some(),
    });
    let Ok(json) = serde_json::to_vec(&resolved) else {
        return 0;
    };
    unsafe { write_bytes_to_out_buf(&json, out_buf, out_cap) }
}

/// Rebinds persistent TOML configuration storage to `config_root_utf8` and reloads settings.
///
/// # Safety
/// `runtime` must be valid and `config_root_utf8` must be a valid NUL-terminated UTF-8 path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_set_config_root(
    runtime: *mut F9Runtime,
    config_root_utf8: *const c_char,
) -> bool {
    if config_root_utf8.is_null() {
        return false;
    }
    let Ok(root_str) = unsafe { CStr::from_ptr(config_root_utf8) }.to_str() else {
        return false;
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_set_config_root", |rt| {
            rt.set_config_root(PathBuf::from(root_str));
        })
    }
    .is_some()
}

/// Serializes the full [`ConfigSnapshotDto`] as UTF-8 JSON into `out_buf`.
/// Pass `out_buf == NULL` or `out_cap == 0` to query the required byte length.
///
/// # Safety
/// `runtime` must be valid; if `out_buf` is non-null, it must be writable for `out_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_config_snapshot_json(
    runtime: *const F9Runtime,
    include_catalog: bool,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(snapshot) = (unsafe {
        read_runtime(runtime, "f9_runtime_config_snapshot_json", |rt| {
            config_bridge::config_snapshot(rt, include_catalog)
        })
    }) else {
        return 0;
    };
    let Ok(json) = serde_json::to_vec(&snapshot) else {
        return 0;
    };
    if json.len() > out_cap {
        return json.len();
    }
    unsafe { write_bytes_to_out_buf(&json, out_buf, out_cap) }
}

/// Serializes [`AboutInfoDto`] as UTF-8 JSON into `out_buf`.
///
/// # Safety
/// `runtime` must be valid; if `out_buf` is non-null, it must be writable for `out_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_about_json(
    runtime: *const F9Runtime,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(about) =
        (unsafe { read_runtime(runtime, "f9_runtime_about_json", config_bridge::about_info) })
    else {
        return 0;
    };
    let Ok(json) = serde_json::to_vec(&about) else {
        return 0;
    };
    unsafe { write_bytes_to_out_buf(&json, out_buf, out_cap) }
}

/// Tells the runtime whether macOS shows its dark appearance; true when the theme changed and
/// the renderer assets have to be read again.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_set_dark_appearance(
    runtime: *mut F9Runtime,
    dark: bool,
) -> bool {
    unsafe {
        with_runtime(runtime, "f9_runtime_set_dark_appearance", |rt| {
            rt.set_dark_appearance(dark)
        })
    }
    .unwrap_or(false)
}

/// Loads a named theme for a slot as `ThemeDraftDto` JSON into `out_buf`.
///
/// # Safety
/// `runtime` must be valid, `theme_name_utf8` must be NUL-terminated UTF-8, and `out_buf` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_load_theme_json(
    runtime: *const F9Runtime,
    slot: u32,
    theme_name_utf8: *const c_char,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(slot) = config_bridge::theme_slot(slot) else {
        return 0;
    };
    if theme_name_utf8.is_null() {
        return 0;
    }
    let Ok(name) = unsafe { CStr::from_ptr(theme_name_utf8) }.to_str() else {
        return 0;
    };
    let Some(draft) = (unsafe {
        read_runtime(runtime, "f9_runtime_load_theme_json", |rt| {
            config_bridge::load_theme(rt, slot, name)
        })
    })
    .flatten() else {
        return 0;
    };
    let Ok(json) = serde_json::to_vec(&draft) else {
        return 0;
    };
    unsafe { write_bytes_to_out_buf(&json, out_buf, out_cap) }
}

/// Live-previews an unsaved [`ThemeSpec`] JSON payload in `ConsoleView` without writing to disk.
///
/// # Safety
/// `runtime` must be valid and `json_utf8` valid for `json_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_preview_theme_json(
    runtime: *mut F9Runtime,
    slot: u32,
    json_utf8: *const u8,
    json_len: usize,
) -> bool {
    let Some(slot) = config_bridge::theme_slot(slot) else {
        return false;
    };
    if json_utf8.is_null() || json_len == 0 {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(json_utf8, json_len) };
    let Ok(spec) = serde_json::from_slice::<ThemeSpec>(bytes) else {
        return false;
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_preview_theme_json", |rt| {
            rt.preview_theme_spec(slot, spec);
        })
    }
    .is_some()
}

/// Reverts any live theme preview cleanly back to the last committed theme.
///
/// # Safety
/// `runtime` must either be null or a valid, exclusively borrowed `F9Runtime` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_revert_theme_preview(runtime: *mut F9Runtime) -> bool {
    unsafe {
        with_runtime(
            runtime,
            "f9_runtime_revert_theme_preview",
            F9Runtime::revert_theme_preview,
        )
    }
    .is_some()
}

/// Atomically saves a customized [`ThemeSpec`] into the user themes directory and previews it;
/// committing settings that name it activates it.
///
/// # Safety
/// `runtime` must be valid, `json_utf8` valid for `json_len` bytes, and `source_theme_name_utf8`
/// either null or a valid NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_save_theme_json(
    runtime: *mut F9Runtime,
    slot: u32,
    json_utf8: *const u8,
    json_len: usize,
    source_theme_name_utf8: *const c_char,
) -> bool {
    let Some(slot) = config_bridge::theme_slot(slot) else {
        return false;
    };
    if json_utf8.is_null() || json_len == 0 {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(json_utf8, json_len) };
    let Ok(spec) = serde_json::from_slice::<ThemeSpec>(bytes) else {
        return false;
    };
    let source_name = if source_theme_name_utf8.is_null() {
        None
    } else {
        unsafe { CStr::from_ptr(source_theme_name_utf8) }
            .to_str()
            .ok()
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_save_theme_json", |rt| {
            rt.save_user_theme_spec(slot, &spec, source_name).is_ok()
        })
    }
    .unwrap_or(false)
}

/// Persists typed [`AppSettings`] JSON via `ConfigStore` and applies live changes.
///
/// # Safety
/// `runtime` must be valid and `json_utf8` valid for `json_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_commit_settings_json(
    runtime: *mut F9Runtime,
    json_utf8: *const u8,
    json_len: usize,
) -> bool {
    if json_utf8.is_null() || json_len == 0 {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(json_utf8, json_len) };
    unsafe {
        with_runtime(runtime, "f9_runtime_commit_settings_json", |rt| {
            config_bridge::commit_settings_json(rt, bytes).is_ok()
        })
    }
    .unwrap_or(false)
}

/// Persists typed [`SitesFile`] JSON via `ConfigStore`.
///
/// # Safety
/// `runtime` must be valid and `json_utf8` valid for `json_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_commit_sites_json(
    runtime: *mut F9Runtime,
    json_utf8: *const u8,
    json_len: usize,
) -> bool {
    if json_utf8.is_null() || json_len == 0 {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(json_utf8, json_len) };
    let Ok(sites) = serde_json::from_slice::<SitesFile>(bytes) else {
        return false;
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_commit_sites_json", |rt| {
            rt.commit_sites(sites).is_ok()
        })
    }
    .unwrap_or(false)
}

/// Persists typed [`AssociationsFile`] JSON via `ConfigStore`.
///
/// # Safety
/// `runtime` must be valid and `json_utf8` valid for `json_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_commit_associations_json(
    runtime: *mut F9Runtime,
    json_utf8: *const u8,
    json_len: usize,
) -> bool {
    if json_utf8.is_null() || json_len == 0 {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(json_utf8, json_len) };
    let Ok(associations) = serde_json::from_slice::<AssociationsFile>(bytes) else {
        return false;
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_commit_associations_json", |rt| {
            rt.commit_associations(associations).is_ok()
        })
    }
    .unwrap_or(false)
}

/// Persists typed [`UserMenuFile`] JSON via `ConfigStore`.
///
/// # Safety
/// `runtime` must be valid and `json_utf8` valid for `json_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_commit_user_menu_json(
    runtime: *mut F9Runtime,
    json_utf8: *const u8,
    json_len: usize,
) -> bool {
    if json_utf8.is_null() || json_len == 0 {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(json_utf8, json_len) };
    let Ok(menu) = serde_json::from_slice::<UserMenuFile>(bytes) else {
        return false;
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_commit_user_menu_json", |rt| {
            rt.commit_user_menu(menu).is_ok()
        })
    }
    .unwrap_or(false)
}

/// Connects a saved `NetFsSite` by name into the active panel using Keychain-backed credentials.
///
/// # Safety
/// `runtime` must be valid and `site_name_utf8` must be a valid NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_connect_site(
    runtime: *mut F9Runtime,
    site_name_utf8: *const c_char,
) -> bool {
    if site_name_utf8.is_null() {
        return false;
    }
    let Ok(name) = unsafe { CStr::from_ptr(site_name_utf8) }.to_str() else {
        return false;
    };
    unsafe {
        with_runtime(runtime, "f9_runtime_connect_site", |rt| {
            rt.connect_saved_site(name)
        })
    }
    .unwrap_or(false)
}

/// Resolves a Fluent message ID (`key_utf8`) into `out_buf` for `SwiftUI` Config UI localization.
///
/// # Safety
/// `runtime` and `key_utf8` must be valid pointers; `out_buf` must be writable for `out_cap` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_runtime_localize_text(
    runtime: *const F9Runtime,
    key_utf8: *const c_char,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize {
    if key_utf8.is_null() {
        return 0;
    }
    let Ok(key) = unsafe { CStr::from_ptr(key_utf8) }.to_str() else {
        return 0;
    };
    let Some(text) = (unsafe {
        read_runtime(runtime, "f9_runtime_localize_text", |rt| {
            rt.localize_text(key)
        })
    }) else {
        return 0;
    };
    unsafe { write_bytes_to_out_buf(text.as_bytes(), out_buf, out_cap) }
}
