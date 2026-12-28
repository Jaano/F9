//! The callbacks Swift registers, and the runtime's host built on them.

use std::ffi::{CString, c_char};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use f9_app::{Host, UiAction};
use f9_contracts::{PanelError, PanelResult};
use f9_core::SpotlightProvider;
use f9_mod_localfs::{DefaultMacHooks, MacNativeFsHooks};
use f9_mod_netfs::KeychainSecretProvider;
use f9_mod_openwith::{OpenWithProvider, RegisteredApp, app_display_name};

use crate::config_bridge::{
    F9_UI_ACTION_OPEN_SETTINGS, F9_UI_ACTION_QUIT, F9_UI_ACTION_TOGGLE_FULLSCREEN,
    F9_UI_ACTION_TOGGLE_MAXIMIZED,
};

/// The services of the Swift process, as the runtime asks for them.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SwiftHost;

impl Host for SwiftHost {
    fn fs_hooks(&self) -> Arc<dyn MacNativeFsHooks> {
        Arc::new(LiveMacFsHooks)
    }

    fn spotlight(&self) -> Option<Box<dyn SpotlightProvider>> {
        has_spotlight_callback().then(|| Box::new(LiveSpotlightProvider) as _)
    }

    fn launch_elevated_helper(&self, socket: &Path, uid: u32, idle_timeout_secs: u32) -> bool {
        invoke_sudo_launcher(socket, uid, idle_timeout_secs)
    }

    fn ui_action(&self, action: UiAction) {
        emit_ui_action(match action {
            UiAction::OpenSettings => F9_UI_ACTION_OPEN_SETTINGS,
            UiAction::Quit => F9_UI_ACTION_QUIT,
            UiAction::ToggleMaximized => F9_UI_ACTION_TOGGLE_MAXIMIZED,
            UiAction::ToggleFullscreen => F9_UI_ACTION_TOGGLE_FULLSCREEN,
        });
    }

    fn notify(&self, title: &str, body: &str) {
        invoke_notification(title, body);
    }

    fn set_clipboard(&self, text: &str) {
        let _ = invoke_set_clipboard(text);
    }

    fn clipboard(&self, fallback: Option<String>) -> Option<String> {
        invoke_get_clipboard(fallback)
    }

    fn open_default(&self, path: &Path) {
        let _ = invoke_open_default(path);
    }

    fn choose_application(&self, request: u64) -> bool {
        invoke_choose_custom_app(request)
    }
}

pub type F9AppsForFileFn =
    unsafe extern "C" fn(path_utf8: *const c_char, out_buf: *mut u8, out_cap: usize) -> usize;
pub type F9OpenWithAppFn =
    unsafe extern "C" fn(app_path_utf8: *const c_char, file_path_utf8: *const c_char) -> bool;
pub type F9RevealInFinderFn = unsafe extern "C" fn(file_path_utf8: *const c_char) -> bool;

struct SwiftOpenWithBridge {
    apps_for_file: F9AppsForFileFn,
    open_with_app: F9OpenWithAppFn,
    reveal_in_finder: F9RevealInFinderFn,
}

impl OpenWithProvider for SwiftOpenWithBridge {
    fn applications_for_file(&self, path: &Path) -> Vec<RegisteredApp> {
        let Ok(c_path) = CString::new(path.to_string_lossy().as_bytes()) else {
            return Vec::new();
        };
        let mut buf = vec![0_u8; 16 * 1024];
        let written = unsafe { (self.apps_for_file)(c_path.as_ptr(), buf.as_mut_ptr(), buf.len()) };
        let text = String::from_utf8_lossy(&buf[..written.min(buf.len())]);
        text.lines()
            .filter(|line| !line.is_empty())
            .enumerate()
            .map(|(idx, line)| {
                let p = PathBuf::from(line);
                RegisteredApp {
                    display_name: app_display_name(&p),
                    bundle_path: p,
                    is_default: idx == 0,
                }
            })
            .collect()
    }

    fn open_files_with_app(&self, app_bundle: &Path, files: &[PathBuf]) -> io::Result<()> {
        let Ok(c_app) = CString::new(app_bundle.to_string_lossy().as_bytes()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid app path",
            ));
        };
        for file in files {
            if let Ok(c_file) = CString::new(file.to_string_lossy().as_bytes()) {
                let ok = unsafe { (self.open_with_app)(c_app.as_ptr(), c_file.as_ptr()) };
                if !ok {
                    return Err(io::Error::other("Swift LaunchServices open failed"));
                }
            }
        }
        Ok(())
    }

    fn reveal_in_finder(&self, paths: &[PathBuf]) -> io::Result<()> {
        for p in paths {
            if let Ok(c_path) = CString::new(p.to_string_lossy().as_bytes()) {
                let ok = unsafe { (self.reveal_in_finder)(c_path.as_ptr()) };
                if !ok {
                    return Err(io::Error::other("Swift revealInFinder failed"));
                }
            }
        }
        Ok(())
    }
}

pub type F9KeychainReadFn =
    unsafe extern "C" fn(account_utf8: *const c_char, out_buf: *mut u8, out_cap: usize) -> usize;

pub type F9KeychainStoreFn =
    unsafe extern "C" fn(account_utf8: *const c_char, secret_utf8: *const c_char);

struct SwiftKeychainBridge {
    read_secret: F9KeychainReadFn,
    store_secret: F9KeychainStoreFn,
}

impl KeychainSecretProvider for SwiftKeychainBridge {
    fn read_secret(&self, account: &str) -> Option<String> {
        let c_acct = CString::new(account.as_bytes()).ok()?;
        let mut buf = vec![0_u8; 4096];
        let written = unsafe { (self.read_secret)(c_acct.as_ptr(), buf.as_mut_ptr(), buf.len()) };
        if written == 0 {
            return None;
        }
        String::from_utf8(buf[..written.min(buf.len())].to_vec()).ok()
    }

    fn store_secret(&self, account: &str, secret: &str) {
        let (Ok(account), Ok(secret)) = (CString::new(account), CString::new(secret)) else {
            return;
        };
        unsafe { (self.store_secret)(account.as_ptr(), secret.as_ptr()) };
    }
}

/// Registers the native Swift Keychain callbacks for `NetFS` credentials.
///
/// # Safety
/// Both functions must remain valid for the lifetime of the process when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_keychain_callback(
    read_secret: Option<F9KeychainReadFn>,
    store_secret: Option<F9KeychainStoreFn>,
) {
    if let (Some(read_secret), Some(store_secret)) = (read_secret, store_secret) {
        f9_mod_netfs::register_keychain_provider(Arc::new(SwiftKeychainBridge {
            read_secret,
            store_secret,
        }));
    }
}

pub type F9TrashItemFn = unsafe extern "C" fn(path_utf8: *const c_char) -> bool;
pub type F9CreateAliasFn =
    unsafe extern "C" fn(target_utf8: *const c_char, alias_utf8: *const c_char) -> bool;
pub type F9SpotlightSearchFn = unsafe extern "C" fn(
    root_utf8: *const c_char,
    mask_utf8: *const c_char,
    max_results: usize,
    out_buf: *mut u8,
    out_cap: usize,
) -> usize;

#[derive(Clone, Copy, Default)]
struct MacFsCallbacks {
    trash_item: Option<F9TrashItemFn>,
    create_alias: Option<F9CreateAliasFn>,
    spotlight_search: Option<F9SpotlightSearchFn>,
}

static MAC_FS_CALLBACKS: RwLock<MacFsCallbacks> = RwLock::new(MacFsCallbacks {
    trash_item: None,
    create_alias: None,
    spotlight_search: None,
});

fn has_spotlight_callback() -> bool {
    MAC_FS_CALLBACKS
        .read()
        .is_ok_and(|g| g.spotlight_search.is_some())
}

#[derive(Debug, Default, Clone, Copy)]
struct LiveMacFsHooks;

impl MacNativeFsHooks for LiveMacFsHooks {
    fn trash_item(&self, path: &Path) -> PanelResult<()> {
        if let Ok(guard) = MAC_FS_CALLBACKS.read() {
            if let Some(cb) = guard.trash_item {
                let c_path = CString::new(path.to_string_lossy().as_bytes())
                    .map_err(|_| PanelError::Io("invalid NUL in trash path".to_owned()))?;
                let ok = unsafe { cb(c_path.as_ptr()) };
                return if ok {
                    Ok(())
                } else {
                    Err(PanelError::Io(format!(
                        "macOS Trash failed for {}",
                        path.display()
                    )))
                };
            }
        }
        DefaultMacHooks.trash_item(path)
    }

    fn create_mac_alias(&self, target: &Path, alias_path: &Path) -> PanelResult<()> {
        if let Ok(guard) = MAC_FS_CALLBACKS.read() {
            if let Some(cb) = guard.create_alias {
                let c_target = CString::new(target.to_string_lossy().as_bytes())
                    .map_err(|_| PanelError::Io("invalid NUL in alias target".to_owned()))?;
                let c_alias = CString::new(alias_path.to_string_lossy().as_bytes())
                    .map_err(|_| PanelError::Io("invalid NUL in alias path".to_owned()))?;
                let ok = unsafe { cb(c_target.as_ptr(), c_alias.as_ptr()) };
                return if ok {
                    Ok(())
                } else {
                    Err(PanelError::Io(format!(
                        "macOS Finder Alias failed for {}",
                        alias_path.display()
                    )))
                };
            }
        }
        DefaultMacHooks.create_mac_alias(target, alias_path)
    }
}

struct LiveSpotlightProvider;

impl SpotlightProvider for LiveSpotlightProvider {
    fn search(&self, root: &Path, mask_pattern: &str, max_results: usize) -> Option<Vec<PathBuf>> {
        let cb = MAC_FS_CALLBACKS.read().ok()?.spotlight_search?;
        let c_root = CString::new(root.to_string_lossy().as_bytes()).ok()?;
        let c_mask = CString::new(mask_pattern.as_bytes()).ok()?;
        let mut buf = vec![0_u8; 64 * 1024];
        let written = unsafe {
            cb(
                c_root.as_ptr(),
                c_mask.as_ptr(),
                max_results,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        if written == 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&buf[..written.min(buf.len())]);
        let paths: Vec<PathBuf> = text
            .lines()
            .filter(|l| !l.is_empty())
            .map(PathBuf::from)
            .collect();
        (!paths.is_empty()).then_some(paths)
    }
}

/// Registers what is called when the runtime has something new to show. It is called from any
/// thread, at most once before the next `f9_runtime_step_frame`, and must only schedule that
/// frame. Null unregisters it.
///
/// # Safety
/// `on_wake` must remain valid until it is replaced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_wake_callback(on_wake: Option<F9WakeFn>) {
    f9_contracts::wake::set_wake_handler(on_wake.map(|on_wake| {
        // SAFETY: the registration requires the pointer to stay callable.
        Box::new(move || unsafe { on_wake() }) as Box<dyn Fn() + Send + Sync>
    }));
}

/// Registers native Swift `F9MacPlatform` Trash, Finder Alias, and Spotlight callbacks.
///
/// # Safety
/// All non-null function pointers must remain valid for the lifetime of the process.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_mac_fs_callbacks(
    trash_item: Option<F9TrashItemFn>,
    create_alias: Option<F9CreateAliasFn>,
    spotlight_search: Option<F9SpotlightSearchFn>,
) {
    if let Ok(mut guard) = MAC_FS_CALLBACKS.write() {
        *guard = MacFsCallbacks {
            trash_item,
            create_alias,
            spotlight_search,
        };
    }
}

/// Shows the application picker and returns at once. The answer comes back through
/// `f9_runtime_application_chosen` with the same `request`.
pub type F9ChooseCustomAppFn = unsafe extern "C" fn(request: u64);
pub type F9OpenDefaultFn = unsafe extern "C" fn(path_utf8: *const c_char) -> bool;

#[derive(Clone, Copy, Default)]
struct AppChooserCallbacks {
    choose_custom_app: Option<F9ChooseCustomAppFn>,
    open_default: Option<F9OpenDefaultFn>,
}

static APP_CHOOSER_CALLBACKS: RwLock<AppChooserCallbacks> = RwLock::new(AppChooserCallbacks {
    choose_custom_app: None,
    open_default: None,
});

/// Returns `false` when the host registered no application picker.
fn invoke_choose_custom_app(request: u64) -> bool {
    let Some(cb) = APP_CHOOSER_CALLBACKS
        .read()
        .ok()
        .and_then(|guard| guard.choose_custom_app)
    else {
        return false;
    };
    unsafe { cb(request) };
    true
}

fn invoke_open_default(path: &Path) -> bool {
    let Some(cb) = APP_CHOOSER_CALLBACKS
        .read()
        .ok()
        .and_then(|guard| guard.open_default)
    else {
        return false;
    };
    let Ok(c_path) = CString::new(path.to_string_lossy().as_bytes()) else {
        return false;
    };
    unsafe { cb(c_path.as_ptr()) }
}

/// Registers native Swift custom application picker (`NSOpenPanel`) and default open (`NSWorkspace.open`) callbacks.
///
/// # Safety
/// All non-null function pointers must remain valid for the lifetime of the process.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_app_chooser_callbacks(
    choose_custom_app: Option<F9ChooseCustomAppFn>,
    open_default: Option<F9OpenDefaultFn>,
) {
    if let Ok(mut guard) = APP_CHOOSER_CALLBACKS.write() {
        *guard = AppChooserCallbacks {
            choose_custom_app,
            open_default,
        };
    }
}

pub type F9LaunchSudoHelperFn = unsafe extern "C" fn(
    socket_path_utf8: *const c_char,
    allowed_uid: u32,
    idle_timeout_secs: u32,
) -> bool;

static SUDO_LAUNCHER_CALLBACK: RwLock<Option<F9LaunchSudoHelperFn>> = RwLock::new(None);

fn invoke_sudo_launcher(socket_path: &Path, allowed_uid: u32, idle_timeout_secs: u32) -> bool {
    let Some(cb) = SUDO_LAUNCHER_CALLBACK.read().ok().and_then(|guard| *guard) else {
        return false;
    };
    let Ok(c_sock) = CString::new(socket_path.to_string_lossy().as_bytes()) else {
        return false;
    };
    unsafe { cb(c_sock.as_ptr(), allowed_uid, idle_timeout_secs) }
}

/// Registers the native Swift `F9MacPlatform.launchSudoHelper` callback for live `f9_sudoapp` elevation.
///
/// # Safety
/// `launch_sudo_helper` must remain valid for the lifetime of the process when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_sudo_launcher_callback(
    launch_sudo_helper: Option<F9LaunchSudoHelperFn>,
) {
    if let Ok(mut guard) = SUDO_LAUNCHER_CALLBACK.write() {
        *guard = launch_sudo_helper;
    }
}

pub type F9SetClipboardFn = unsafe extern "C" fn(utf8_ptr: *const u8, utf8_len: usize) -> bool;
pub type F9GetClipboardFn = unsafe extern "C" fn(out: *mut u8, capacity: usize) -> usize;

static CLIPBOARD_CALLBACK: RwLock<Option<F9SetClipboardFn>> = RwLock::new(None);
static GET_CLIPBOARD_CALLBACK: RwLock<Option<F9GetClipboardFn>> = RwLock::new(None);

/// The host's clipboard text, or `fallback` when it registered no reader.
fn invoke_get_clipboard(fallback: Option<String>) -> Option<String> {
    let Some(callback) = GET_CLIPBOARD_CALLBACK.read().ok().and_then(|guard| *guard) else {
        return fallback;
    };
    let size = unsafe { callback(std::ptr::null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut bytes = vec![0; size];
    let count = unsafe { callback(bytes.as_mut_ptr(), bytes.len()) };
    (count == size)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
}

/// Registers the clipboard reader for workspace paste commands.
/// # Safety
/// The callback must stay valid for the lifetime of the process when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_get_clipboard_callback(read: Option<F9GetClipboardFn>) {
    if let Ok(mut guard) = GET_CLIPBOARD_CALLBACK.write() {
        *guard = read;
    }
}

fn invoke_set_clipboard(text: &str) -> bool {
    let Some(cb) = CLIPBOARD_CALLBACK.read().ok().and_then(|guard| *guard) else {
        return false;
    };
    let bytes = text.as_bytes();
    unsafe { cb(bytes.as_ptr(), bytes.len()) }
}

/// Registers the native Swift `F9MacPlatform.setClipboardText` callback for panel copy helpers.
///
/// # Safety
/// `set_clipboard` must remain valid for the lifetime of the process when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_clipboard_callback(set_clipboard: Option<F9SetClipboardFn>) {
    if let Ok(mut guard) = CLIPBOARD_CALLBACK.write() {
        *guard = set_clipboard;
    }
}

pub type F9NotifyFn = unsafe extern "C" fn(
    title_ptr: *const u8,
    title_len: usize,
    body_ptr: *const u8,
    body_len: usize,
);

static NOTIFY_CALLBACK: RwLock<Option<F9NotifyFn>> = RwLock::new(None);

fn invoke_notification(title: &str, body: &str) {
    if let Some(cb) = NOTIFY_CALLBACK.read().ok().and_then(|guard| *guard) {
        // SAFETY: the callback was registered by the host and both slices outlive the call.
        unsafe { cb(title.as_ptr(), title.len(), body.as_ptr(), body.len()) };
    }
}

/// Registers the native desktop notification callback used for finished background commands.
///
/// # Safety
/// `notify` must remain valid for the lifetime of the process when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_notification_callback(notify: Option<F9NotifyFn>) {
    if let Ok(mut guard) = NOTIFY_CALLBACK.write() {
        *guard = notify;
    }
}

pub type F9UiActionFn = unsafe extern "C" fn(action_id: u32);
pub type F9WakeFn = unsafe extern "C" fn();

static UI_ACTION_CALLBACK: RwLock<Option<F9UiActionFn>> = RwLock::new(None);

fn emit_ui_action(action_id: u32) {
    if let Some(cb) = UI_ACTION_CALLBACK.read().ok().and_then(|guard| *guard) {
        unsafe { cb(action_id) };
    }
}

/// Registers the native Swift UI action callback invoked when Rust commands open Config UI windows.
///
/// # Safety
/// `on_ui_action` must remain valid for the lifetime of the process when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_ui_action_callback(on_ui_action: Option<F9UiActionFn>) {
    if let Ok(mut slot) = UI_ACTION_CALLBACK.write() {
        *slot = on_ui_action;
    }
}

/// Registers native Swift `F9MacPlatform` (`NSWorkspace` / `LaunchServices`) callbacks.
///
/// # Safety
/// All three function pointers must remain valid for the lifetime of the process.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f9_register_open_with_callbacks(
    apps_for_file: F9AppsForFileFn,
    open_with_app: F9OpenWithAppFn,
    reveal_in_finder: F9RevealInFinderFn,
) {
    f9_mod_openwith::register_provider(Arc::new(SwiftOpenWithBridge {
        apps_for_file,
        open_with_app,
        reveal_in_finder,
    }));
}
