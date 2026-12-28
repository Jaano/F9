//! The theme in use, with where it came from.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use f9_contracts::{
    AppSettings, ChromeStyle, ThemeChromeSpec, ThemeColorPair, ThemeColorsFile, ThemeFontSpec,
    ThemeHighlightFile, ThemeManifest, ThemeSpec,
};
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

    pub fn from_settings(settings: &AppSettings, loader: &ThemeLoader, profile: &Path) -> Self {
        if let Some(snapshot) = &settings.active_theme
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
        if settings.interface.theme != f9_contracts::DEFAULT_THEME_NAME
            && let Ok(theme) = Self::named(loader, &settings.interface.theme)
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
            spec: fallback_default_theme_spec(),
            source_name: f9_contracts::DEFAULT_THEME_NAME.to_owned(),
            asset_dir: None,
        }
    }
}

/// Fallback built-in `F9 Classic` [`ThemeSpec`] used if no theme files are found on disk.
#[allow(clippy::too_many_lines)]
fn fallback_default_theme_spec() -> ThemeSpec {
    let mut ui = BTreeMap::new();
    ui.insert(
        "Panel.Box".to_owned(),
        ThemeColorPair {
            fg: "#55FFFF".to_owned(),
            bg: "#0000AA".to_owned(),
        },
    );
    ui.insert(
        "Panel.Title".to_owned(),
        ThemeColorPair {
            fg: "#55FFFF".to_owned(),
            bg: "#0000AA".to_owned(),
        },
    );
    ui.insert(
        "Panel.Title.Selected".to_owned(),
        ThemeColorPair {
            fg: "#000000".to_owned(),
            bg: "#00AAAA".to_owned(),
        },
    );
    ui.insert(
        "Panel.Scrollbar".to_owned(),
        ThemeColorPair {
            fg: "#55FFFF".to_owned(),
            bg: "#0000AA".to_owned(),
        },
    );
    ui.insert(
        "Dialog.Box".to_owned(),
        ThemeColorPair {
            fg: "#000000".to_owned(),
            bg: "#AAAAAA".to_owned(),
        },
    );
    ui.insert(
        "Dialog.Text".to_owned(),
        ThemeColorPair {
            fg: "#000000".to_owned(),
            bg: "#AAAAAA".to_owned(),
        },
    );
    ui.insert(
        "Dialog.Edit".to_owned(),
        ThemeColorPair {
            fg: "#000000".to_owned(),
            bg: "#00AAAA".to_owned(),
        },
    );
    ui.insert(
        "Dialog.Button".to_owned(),
        ThemeColorPair {
            fg: "#000000".to_owned(),
            bg: "#AAAAAA".to_owned(),
        },
    );
    ui.insert(
        "Dialog.Button.Selected".to_owned(),
        ThemeColorPair {
            fg: "#000000".to_owned(),
            bg: "#00AAAA".to_owned(),
        },
    );
    ui.insert(
        "Menu.Text".to_owned(),
        ThemeColorPair {
            fg: "#FFFFFF".to_owned(),
            bg: "#00AAAA".to_owned(),
        },
    );
    ui.insert(
        "Menu.Text.Selected".to_owned(),
        ThemeColorPair {
            fg: "#FFFFFF".to_owned(),
            bg: "#000000".to_owned(),
        },
    );
    ui.insert(
        "KeyBar.Num".to_owned(),
        ThemeColorPair {
            fg: "#AAAAAA".to_owned(),
            bg: "#000000".to_owned(),
        },
    );
    ui.insert(
        "KeyBar.Text".to_owned(),
        ThemeColorPair {
            fg: "#000000".to_owned(),
            bg: "#00AAAA".to_owned(),
        },
    );
    ThemeSpec {
        manifest: ThemeManifest {
            schema: 3,
            name: f9_contracts::DEFAULT_THEME_NAME.to_owned(),
            author: "F9".to_owned(),
            font: ThemeFontSpec {
                family: None,
                bundled: None,
                size: None,
                allow_user_override: true,
            },
            chrome: ThemeChromeSpec {
                style: ChromeStyle::F9,
                procedural_box_drawing: true,
                button_shadows: false,
                graphical_controls: true,
                graphical_scrollbars: true,
                thin_panel_top: false,
                pixel_art_scaling: false,
            },
            glyphs: BTreeMap::new(),
        },
        colors: ThemeColorsFile {
            ui,
            syntax: BTreeMap::new(),
        },
        highlights: ThemeHighlightFile {
            rules: vec![f9_contracts::HighlightRule {
                name: f9_contracts::DEFAULT_HIGHLIGHT_RULE_NAME.to_owned(),
                mask: "*".to_owned(),
                ignore_mask: true,
                continue_processing: true,
                normal_fg: Some("#AAAAAA".to_owned()),
                normal_bg: Some("#0000AA".to_owned()),
                selected_fg: Some("#FFFF55".to_owned()),
                selected_bg: Some("#0000AA".to_owned()),
                cursor_fg: Some("#000000".to_owned()),
                cursor_bg: Some("#00AAAA".to_owned()),
                selected_cursor_fg: Some("#FFFF55".to_owned()),
                selected_cursor_bg: Some("#00AAAA".to_owned()),
                ..f9_contracts::HighlightRule::default()
            }],
        },
    }
}
