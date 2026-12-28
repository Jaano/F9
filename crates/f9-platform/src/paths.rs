//! Exclusive F9 configuration and cache directory resolution (`~/.config/f9` / `~/.config/f9-debug`).

use std::env;
use std::path::{Path, PathBuf};

/// Resolved configuration and cache directories for an F9 session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct F9ProfilePaths {
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl F9ProfilePaths {
    /// Returns the exclusive F9 profile directory name (`f9-debug` in debug builds, `f9` in release).
    pub const fn default_app_dir_name() -> &'static str {
        if cfg!(debug_assertions) {
            "f9-debug"
        } else {
            "f9"
        }
    }

    /// Resolves F9's config and cache directories, honoring optional `-u <profile|/path>`
    /// and XDG base directories (`XDG_CONFIG_HOME` / `XDG_CACHE_HOME`).
    pub fn resolve(profile_override: Option<&str>) -> Self {
        let home = env::var_os("HOME").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
        let xdg_config = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let xdg_cache = env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".cache"));

        Self::resolve_from(&xdg_config, &xdg_cache, profile_override)
    }

    /// Pure deterministic resolver used by unit tests and `resolve()`.
    pub fn resolve_from(
        xdg_config: &Path,
        xdg_cache: &Path,
        profile_override: Option<&str>,
    ) -> Self {
        if let Some(raw) = profile_override.map(str::trim).filter(|s| !s.is_empty()) {
            let candidate = Path::new(raw);
            if candidate.is_absolute() {
                return Self {
                    config_dir: candidate.join("config"),
                    cache_dir: candidate.join("cache"),
                };
            }
            let base_name = Self::default_app_dir_name();
            return Self {
                config_dir: xdg_config.join(base_name).join("profiles").join(raw),
                cache_dir: xdg_cache.join(base_name).join("profiles").join(raw),
            };
        }

        let base_name = Self::default_app_dir_name();
        Self {
            config_dir: xdg_config.join(base_name),
            cache_dir: xdg_cache.join(base_name),
        }
    }

    pub fn config_file(&self, relative: &str) -> PathBuf {
        self.config_dir.join(relative)
    }

    pub fn cache_file(&self, relative: &str) -> PathBuf {
        self.cache_dir.join(relative)
    }
}
