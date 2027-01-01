//! The theme in use, with where it came from.

use std::path::{Component, Path, PathBuf};

use f9_contracts::{AppSettings, ThemeSlot, ThemeSpec};
use f9_core::ThemeLoader;

#[derive(Debug, Clone)]
pub struct RuntimeTheme {
    pub spec: ThemeSpec,
    pub source_name: String,
    pub asset_dir: Option<PathBuf>,
}

impl RuntimeTheme {
    pub fn from_file(spec: ThemeSpec, path: &Path) -> Self {
        Self {
            source_name: spec.manifest.name.clone(),
            spec,
            asset_dir: path.parent().map(Path::to_path_buf),
        }
    }

    pub fn named(loader: &ThemeLoader, name: &str) -> Result<Self, f9_core::ThemeError> {
        let (spec, path) = loader.load_with_path(name)?;
        Ok(Self::from_file(spec, &path))
    }

    /// The saved theme of `slot`, or the default theme when it cannot be loaded.
    pub fn from_settings(
        settings: &AppSettings,
        slot: ThemeSlot,
        loader: &ThemeLoader,
        profile: &Path,
    ) -> Self {
        if let Some(snapshot) = settings.theme_snapshot(slot)
            && ThemeLoader::validate_theme(&profile.join("settings.toml"), &snapshot.appearance)
                .is_ok()
        {
            let asset_dir = snapshot.asset_dir.as_ref().and_then(|path| {
                let relative = path.strip_prefix("theme-assets").ok()?;
                let mut components = relative.components();
                (matches!(components.next(), Some(Component::Normal(_)))
                    && components.next().is_none())
                .then(|| profile.join(path))
            });
            return Self {
                spec: snapshot.appearance.clone(),
                source_name: snapshot.source_name.clone(),
                asset_dir,
            };
        }
        let name = settings.theme_name(slot);
        if name != f9_contracts::DEFAULT_THEME_NAME
            && let Ok(theme) = Self::named(loader, name)
        {
            return theme;
        }
        for root in loader.search_roots() {
            let path = root.join("F9 Classic.toml");
            if let Ok(spec) = ThemeLoader::load_theme_file(&path)
                && spec.manifest.name == f9_contracts::DEFAULT_THEME_NAME
            {
                return Self::from_file(spec, &path);
            }
        }
        Self {
            spec: ThemeLoader::embedded_default(),
            source_name: f9_contracts::DEFAULT_THEME_NAME.to_owned(),
            asset_dir: None,
        }
    }
}
