//! Statically compiled macOS `LaunchServices` Open With and Reveal in Finder action module.
//!
//! Uses statically registered native Swift `F9MacPlatform` (`NSWorkspace` / `LaunchServices`)
//! hooks when running inside `f9.app`, with a pure-Rust macOS CLI fallback for headless tests.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, RwLock};

use f9_contracts::{ModuleClass, ModuleDescriptor};

/// Discovered macOS application capable of opening a target file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredApp {
    pub display_name: String,
    pub bundle_path: PathBuf,
    pub is_default: bool,
}

/// Platform provider trait implemented by native Swift `F9MacPlatform` hooks or fallback adapters.
pub trait OpenWithProvider: Send + Sync {
    fn applications_for_file(&self, path: &Path) -> Vec<RegisteredApp>;
    fn open_files_with_app(&self, app_bundle: &Path, files: &[PathBuf]) -> io::Result<()>;
    fn reveal_in_finder(&self, paths: &[PathBuf]) -> io::Result<()>;
}

static REGISTERED_PROVIDER: RwLock<Option<Arc<dyn OpenWithProvider>>> = RwLock::new(None);

/// Registers the host-provided native `LaunchServices` provider (called once by `f9-ffi` / Swift).
pub fn register_provider(provider: Arc<dyn OpenWithProvider>) {
    if let Ok(mut slot) = REGISTERED_PROVIDER.write() {
        *slot = Some(provider);
    }
}

/// Clears any registered host provider (primarily for unit test isolation).
pub fn clear_registered_provider() {
    if let Ok(mut slot) = REGISTERED_PROVIDER.write() {
        *slot = None;
    }
}

/// Discovers macOS applications registered to open `path`.
#[must_use]
pub fn applications_for_file(path: &Path) -> Vec<RegisteredApp> {
    if let Ok(guard) = REGISTERED_PROVIDER.read() {
        if let Some(provider) = guard.as_ref() {
            return provider.applications_for_file(path);
        }
    }
    MacFallbackOpenWithProvider.applications_for_file(path)
}

/// Launches `app_bundle` (e.g., `/System/Applications/TextEdit.app`) to open `files`.
pub fn open_files_with_app(app_bundle: &Path, files: &[PathBuf]) -> io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    if let Ok(guard) = REGISTERED_PROVIDER.read() {
        if let Some(provider) = guard.as_ref() {
            return provider.open_files_with_app(app_bundle, files);
        }
    }
    MacFallbackOpenWithProvider.open_files_with_app(app_bundle, files)
}

/// Opens macOS Finder and highlights `paths`.
pub fn reveal_in_finder(paths: &[PathBuf]) -> io::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    if let Ok(guard) = REGISTERED_PROVIDER.read() {
        if let Some(provider) = guard.as_ref() {
            return provider.reveal_in_finder(paths);
        }
    }
    MacFallbackOpenWithProvider.reveal_in_finder(paths)
}

/// Formats a `.app` bundle path into a clean user-facing display name (`TextEdit.app` -> `TextEdit`).
#[must_use]
pub fn app_display_name(bundle_path: &Path) -> String {
    bundle_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map_or_else(|| bundle_path.display().to_string(), str::to_owned)
}

/// Standalone macOS fallback provider using standard `/Applications` discovery and `/usr/bin/open`.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacFallbackOpenWithProvider;

impl OpenWithProvider for MacFallbackOpenWithProvider {
    fn applications_for_file(&self, _path: &Path) -> Vec<RegisteredApp> {
        let mut seen = BTreeSet::new();
        let mut apps = Vec::new();
        for root in [
            Path::new("/System/Applications"),
            Path::new("/Applications"),
        ] {
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")) {
                    let name = app_display_name(&p);
                    if seen.insert(name.to_ascii_lowercase()) {
                        apps.push(RegisteredApp {
                            display_name: name,
                            bundle_path: p,
                            is_default: false,
                        });
                    }
                }
            }
        }
        apps.sort_by(|a, b| {
            a.display_name
                .to_ascii_lowercase()
                .cmp(&b.display_name.to_ascii_lowercase())
        });
        if let Some(first) = apps.first_mut() {
            first.is_default = true;
        }
        apps
    }

    fn open_files_with_app(&self, app_bundle: &Path, files: &[PathBuf]) -> io::Result<()> {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-a").arg(app_bundle);
        for file in files {
            cmd.arg(file);
        }
        let status = cmd.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "/usr/bin/open -a {} exited with {status}",
                app_bundle.display()
            )))
        }
    }

    fn reveal_in_finder(&self, paths: &[PathBuf]) -> io::Result<()> {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-R");
        for p in paths {
            cmd.arg(p);
        }
        let status = cmd.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "/usr/bin/open -R exited with {status}"
            )))
        }
    }
}

pub const fn descriptor() -> ModuleDescriptor {
    let _ = f9_platform::descriptor();
    ModuleDescriptor {
        id: "open-with",
        class: ModuleClass::Action,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct MockProvider {
        opened: Mutex<Vec<(PathBuf, Vec<PathBuf>)>>,
        revealed: Mutex<Vec<Vec<PathBuf>>>,
    }

    impl OpenWithProvider for MockProvider {
        fn applications_for_file(&self, _path: &Path) -> Vec<RegisteredApp> {
            vec![
                RegisteredApp {
                    display_name: "TextEdit".to_owned(),
                    bundle_path: PathBuf::from("/System/Applications/TextEdit.app"),
                    is_default: true,
                },
                RegisteredApp {
                    display_name: "Xcode".to_owned(),
                    bundle_path: PathBuf::from("/Applications/Xcode.app"),
                    is_default: false,
                },
            ]
        }

        fn open_files_with_app(&self, app_bundle: &Path, files: &[PathBuf]) -> io::Result<()> {
            self.opened
                .lock()
                .expect("lock")
                .push((app_bundle.to_path_buf(), files.to_vec()));
            Ok(())
        }

        fn reveal_in_finder(&self, paths: &[PathBuf]) -> io::Result<()> {
            self.revealed.lock().expect("lock").push(paths.to_vec());
            Ok(())
        }
    }

    #[test]
    fn provider_registration_discovers_launches_and_reveals_files() {
        let mock = Arc::new(MockProvider {
            opened: Mutex::new(Vec::new()),
            revealed: Mutex::new(Vec::new()),
        });
        register_provider(mock.clone());

        let target = PathBuf::from("/tmp/sample.txt");
        let apps = applications_for_file(&target);
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].display_name, "TextEdit");
        assert!(apps[0].is_default);

        open_files_with_app(&apps[1].bundle_path, std::slice::from_ref(&target))
            .expect("open with mock");
        reveal_in_finder(std::slice::from_ref(&target)).expect("reveal with mock");

        assert_eq!(mock.opened.lock().expect("lock").len(), 1);
        assert_eq!(mock.revealed.lock().expect("lock").len(), 1);
        clear_registered_provider();
    }
}
