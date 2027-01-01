//! Single-file TOML theme loader (`<Theme Name>.toml`).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use f9_contracts::{
    ActiveThemeSnapshot, ThemeColorsFile, ThemeHighlightFile, ThemeManifest, ThemeSpec,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ThemeFileDoc {
    #[serde(flatten)]
    manifest: ThemeManifest,
    #[serde(default)]
    colors: ThemeColorsFile,
    #[serde(default)]
    highlights: ThemeHighlightFile,
}

impl From<&ThemeSpec> for ThemeFileDoc {
    fn from(spec: &ThemeSpec) -> Self {
        Self {
            manifest: spec.manifest.clone(),
            colors: spec.colors.clone(),
            highlights: spec.highlights.clone(),
        }
    }
}

impl From<ThemeFileDoc> for ThemeSpec {
    fn from(doc: ThemeFileDoc) -> Self {
        Self {
            manifest: doc.manifest,
            colors: doc.colors,
            highlights: doc.highlights,
        }
    }
}

/// Errors returned while discovering, loading, or saving F9 visual themes.
#[derive(Debug, Error)]
pub enum ThemeError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to parse theme TOML {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("failed to serialize theme TOML {path}: {source}")]
    Serialize {
        path: PathBuf,
        #[source]
        source: toml::ser::Error,
    },
    #[error("invalid theme in {path}: {reason}")]
    Validation { path: PathBuf, reason: String },
    #[error("theme not found: {0}")]
    NotFound(String),
}

/// Discovers and loads single-file `<Theme Name>.toml` themes across ordered search roots.
///
/// Earlier roots take precedence over later roots (e.g., user overrides before bundled themes).
#[derive(Debug, Clone)]
pub struct ThemeLoader {
    search_roots: Vec<PathBuf>,
}

impl ThemeLoader {
    #[must_use]
    pub const fn new(search_roots: Vec<PathBuf>) -> Self {
        Self { search_roots }
    }

    #[must_use]
    pub fn search_roots(&self) -> &[PathBuf] {
        &self.search_roots
    }

    /// Enumerates all valid theme manifests across configured search roots, deduplicated by name.
    pub fn list_themes(&self) -> Result<Vec<ThemeManifest>, ThemeError> {
        Ok(self
            .list_themes_with_paths()?
            .into_iter()
            .map(|(manifest, _)| manifest)
            .collect())
    }

    pub fn list_themes_with_paths(&self) -> Result<Vec<(ThemeManifest, PathBuf)>, ThemeError> {
        Ok(self
            .discover_theme_files()?
            .into_values()
            .map(|(doc, path)| (doc.manifest, path))
            .collect())
    }

    /// Loads a full theme by its manifest name (exact match, then case-insensitive fallback).
    pub fn load_by_name(&self, name: &str) -> Result<ThemeSpec, ThemeError> {
        self.load_with_path(name).map(|(spec, _)| spec)
    }

    pub fn load_with_path(&self, name: &str) -> Result<(ThemeSpec, PathBuf), ThemeError> {
        let (doc, path) = self
            .resolve(name)?
            .ok_or_else(|| ThemeError::NotFound(name.to_owned()))?;
        let spec = ThemeSpec::from(doc);
        Self::validate_theme(&path, &spec)?;
        Ok((spec, path))
    }

    /// Loads and validates a single `<Theme Name>.toml` file.
    pub fn load_theme_file(path: &Path) -> Result<ThemeSpec, ThemeError> {
        let doc: ThemeFileDoc = read_toml(path)?;
        let spec = ThemeSpec::from(doc);
        Self::validate_theme(path, &spec)?;
        Ok(spec)
    }

    /// Use when no theme file for [`f9_contracts::DEFAULT_THEME_NAME`] can be loaded from disk.
    ///
    /// # Panics
    ///
    /// Panics if the embedded theme file is not valid, which the tests rule out.
    #[must_use]
    pub fn embedded_default() -> ThemeSpec {
        let doc: ThemeFileDoc = toml::from_str(include_str!("../../../themes/F9 Classic.toml"))
            .expect("the embedded default theme parses");
        ThemeSpec::from(doc)
    }

    pub fn validate_theme(path: &Path, spec: &ThemeSpec) -> Result<(), ThemeError> {
        if spec.manifest.name.trim().is_empty() {
            return Err(ThemeError::Validation {
                path: path.to_path_buf(),
                reason: "theme name must not be empty".to_owned(),
            });
        }
        validate_colors(path, &spec.colors)?;
        validate_highlights(path, &spec.highlights)?;
        for asset in Self::assets(spec) {
            validate_safe_rel_path(path, asset)?;
        }
        Ok(())
    }

    /// Finds the resolved `.toml` file path for a theme by name (exact, then case-insensitive).
    pub fn find_theme_file(&self, name: &str) -> Result<Option<PathBuf>, ThemeError> {
        Ok(self.resolve(name)?.map(|(_, path)| path))
    }

    fn resolve(&self, name: &str) -> Result<Option<(ThemeFileDoc, PathBuf)>, ThemeError> {
        let mut files = self.discover_theme_files()?;
        if let Some(entry) = files.remove(name) {
            return Ok(Some(entry));
        }
        Ok(files
            .into_iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, entry)| entry))
    }

    pub fn assets(spec: &ThemeSpec) -> impl Iterator<Item = &str> {
        spec.manifest
            .font
            .bundled
            .as_deref()
            .into_iter()
            .chain(
                spec.manifest
                    .glyphs
                    .values()
                    .filter_map(|glyph| glyph.file.as_deref()),
            )
            .filter(|file| !file.trim().is_empty())
    }

    /// Validates and stages referenced assets before the caller publishes the settings snapshot.
    pub fn snapshot(
        profile: &Path,
        source_name: String,
        appearance: ThemeSpec,
        source_dir: Option<&Path>,
    ) -> Result<ActiveThemeSnapshot, ThemeError> {
        Self::validate_theme(&profile.join("settings.toml"), &appearance)?;
        let mut snapshot = ActiveThemeSnapshot {
            source_name,
            appearance,
            asset_dir: None,
        };
        if Self::assets(&snapshot.appearance).next().is_none() {
            return Ok(snapshot);
        }
        let input_error = |path: PathBuf| ThemeError::Validation {
            path,
            reason: "missing theme asset".to_owned(),
        };
        let source = source_dir.ok_or_else(|| input_error(profile.to_path_buf()))?;
        let assets = Self::assets(&snapshot.appearance)
            .map(|asset| validate_safe_rel_path(source, asset))
            .collect::<Result<Vec<_>, _>>()?;
        for asset in &assets {
            if !source.join(asset).is_file() {
                return Err(input_error(source.join(asset)));
            }
        }
        let asset_root = profile.join("theme-assets");
        if let Ok(relative) = source.strip_prefix(&asset_root)
            && relative.components().count() == 1
        {
            snapshot.asset_dir = Some(Path::new("theme-assets").join(relative));
            return Ok(snapshot);
        }
        fs::create_dir_all(&asset_root).map_err(|source| ThemeError::Io {
            path: asset_root.clone(),
            source,
        })?;
        let dir = loop {
            let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = asset_root.join(format!("{}-{seq}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => break dir,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(ThemeError::Io { path: dir, source }),
            }
        };
        for asset in &assets {
            let result = copy_referenced_asset(Some(source), &dir, asset).and_then(|()| {
                if dir.join(asset).is_file() {
                    Ok(())
                } else {
                    Err(input_error(source.join(asset)))
                }
            });
            if let Err(err) = result {
                let _ = fs::remove_dir_all(&dir);
                return Err(err);
            }
        }
        snapshot.asset_dir =
            Some(Path::new("theme-assets").join(dir.file_name().unwrap_or_default()));
        Ok(snapshot)
    }

    /// Atomically saves a customized single-file user theme `<Theme Name>.toml` into `user_themes_root`.
    pub fn save_user_theme(
        &self,
        user_themes_root: &Path,
        spec: &ThemeSpec,
        source_theme_name: Option<&str>,
    ) -> Result<PathBuf, ThemeError> {
        let source_dir = if Self::assets(spec).next().is_some() {
            source_theme_name
                .and_then(|name| self.find_theme_file(name).ok().flatten())
                .or_else(|| self.find_theme_file(&spec.manifest.name).ok().flatten())
                .and_then(|path| path.parent().map(Path::to_path_buf))
        } else {
            None
        };
        Self::save_user_theme_from(user_themes_root, spec, source_dir.as_deref())
    }

    pub fn save_user_theme_from(
        user_themes_root: &Path,
        spec: &ThemeSpec,
        source_dir: Option<&Path>,
    ) -> Result<PathBuf, ThemeError> {
        let trimmed_name = spec.manifest.name.trim();
        if trimmed_name.is_empty() {
            return Err(ThemeError::Validation {
                path: user_themes_root.to_path_buf(),
                reason: "theme name must not be empty".to_owned(),
            });
        }

        let mut normalized = spec.clone();
        trimmed_name.clone_into(&mut normalized.manifest.name);
        if normalized.manifest.schema < 3 {
            normalized.manifest.schema = 3;
        }

        let file_stem = sanitize_theme_file_name(trimmed_name);
        let dest_file = user_themes_root.join(format!("{file_stem}.toml"));

        validate_colors(&dest_file, &normalized.colors)?;
        validate_highlights(&dest_file, &normalized.highlights)?;

        fs::create_dir_all(user_themes_root).map_err(|source| ThemeError::Io {
            path: user_themes_root.to_path_buf(),
            source,
        })?;

        if let Some(font_rel) = normalized.manifest.font.bundled.as_deref() {
            if !font_rel.trim().is_empty() {
                let safe_rel = validate_safe_rel_path(user_themes_root, font_rel)?;
                copy_referenced_asset(source_dir, user_themes_root, &safe_rel)?;
            }
        }
        for glyph in normalized.manifest.glyphs.values() {
            if let Some(file_rel) = glyph.file.as_deref() {
                if !file_rel.trim().is_empty() {
                    let safe_rel = validate_safe_rel_path(user_themes_root, file_rel)?;
                    copy_referenced_asset(source_dir, user_themes_root, &safe_rel)?;
                }
            }
        }

        let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stage_file = user_themes_root.join(format!(
            ".tmp-{file_stem}-{}-{seq}.toml",
            std::process::id()
        ));
        let doc = ThemeFileDoc::from(&normalized);
        if let Err(err) = write_toml_file(&stage_file, &doc) {
            let _ = fs::remove_file(&stage_file);
            return Err(err);
        }
        if let Err(source) = fs::rename(&stage_file, &dest_file) {
            let _ = fs::remove_file(&stage_file);
            return Err(ThemeError::Io {
                path: dest_file,
                source,
            });
        }
        Ok(dest_file)
    }

    fn discover_theme_files(
        &self,
    ) -> Result<BTreeMap<String, (ThemeFileDoc, PathBuf)>, ThemeError> {
        let mut discovered = BTreeMap::new();
        for root in &self.search_roots {
            if !root.is_dir() {
                continue;
            }
            let entries = fs::read_dir(root).map_err(|source| ThemeError::Io {
                path: root.clone(),
                source,
            })?;
            for entry in entries {
                let entry = entry.map_err(|source| ThemeError::Io {
                    path: root.clone(),
                    source,
                })?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if fname.starts_with('.') || path.extension().is_none_or(|e| e != "toml") {
                    continue;
                }
                let doc: ThemeFileDoc = read_toml(&path)?;
                let name = doc.manifest.name.trim();
                if name.is_empty() {
                    return Err(ThemeError::Validation {
                        path,
                        reason: "theme name must not be empty".to_owned(),
                    });
                }
                discovered.entry(name.to_owned()).or_insert((doc, path));
            }
        }
        Ok(discovered)
    }
}

fn write_toml_file<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), ThemeError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ThemeError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let encoded = toml::to_string_pretty(value).map_err(|source| ThemeError::Serialize {
        path: path.to_path_buf(),
        source,
    })?;
    fs::write(path, encoded).map_err(|source| ThemeError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn sanitize_theme_file_name(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = slug.trim();
    if trimmed.is_empty() {
        "Custom Theme".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn validate_safe_rel_path(base: &Path, rel: &str) -> Result<PathBuf, ThemeError> {
    let path = Path::new(rel);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ThemeError::Validation {
                    path: base.join(rel),
                    reason: format!("unsafe theme asset path '{rel}'"),
                });
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ThemeError::Validation {
            path: base.join(rel),
            reason: "theme asset path must not be empty".to_owned(),
        });
    }
    Ok(clean)
}

fn copy_referenced_asset(
    source_dir: Option<&Path>,
    dest_root: &Path,
    safe_rel: &Path,
) -> Result<(), ThemeError> {
    let Some(src_root) = source_dir else {
        return Ok(());
    };
    let src_file = src_root.join(safe_rel);
    if !src_file.is_file() {
        return Ok(());
    }
    let dst_file = dest_root.join(safe_rel);
    if src_file == dst_file {
        return Ok(());
    }
    if let Some(parent) = dst_file.parent() {
        fs::create_dir_all(parent).map_err(|source| ThemeError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    fs::copy(&src_file, &dst_file).map_err(|source| ThemeError::Io {
        path: dst_file,
        source,
    })?;
    Ok(())
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, ThemeError> {
    let raw = fs::read_to_string(path).map_err(|source| ThemeError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&raw).map_err(|source| ThemeError::Parse {
        path: path.to_path_buf(),
        source,
    })
}

fn validate_colors(path: &Path, colors: &ThemeColorsFile) -> Result<(), ThemeError> {
    if colors.ui.is_empty() {
        return Err(ThemeError::Validation {
            path: path.to_path_buf(),
            reason: "theme must define at least one [colors.ui] entry".to_owned(),
        });
    }
    for (role, pair) in colors.ui.iter().chain(colors.syntax.iter()) {
        if pair.fg_rgb().is_none() {
            return Err(ThemeError::Validation {
                path: path.to_path_buf(),
                reason: format!("invalid foreground RGB hex '{}' for role '{role}'", pair.fg),
            });
        }
        if pair.bg_rgb().is_none() {
            return Err(ThemeError::Validation {
                path: path.to_path_buf(),
                reason: format!("invalid background RGB hex '{}' for role '{role}'", pair.bg),
            });
        }
    }
    Ok(())
}

fn validate_highlights(path: &Path, highlights: &ThemeHighlightFile) -> Result<(), ThemeError> {
    let default_count = highlights
        .rules
        .iter()
        .filter(|r| r.is_default_rule())
        .count();
    if default_count == 0 {
        return Err(ThemeError::Validation {
            path: path.to_path_buf(),
            reason: "theme highlights must include the base 'Default' rule".to_owned(),
        });
    }
    if default_count > 1 {
        return Err(ThemeError::Validation {
            path: path.to_path_buf(),
            reason: "theme highlights must contain only one 'Default' rule".to_owned(),
        });
    }
    if !highlights.rules[0].is_default_rule() || !highlights.rules[0].enabled {
        return Err(ThemeError::Validation {
            path: path.to_path_buf(),
            reason: "the base 'Default' highlight rule must be first and enabled".to_owned(),
        });
    }
    for rule in &highlights.rules {
        for (field, maybe_hex) in [
            ("normal_fg", &rule.normal_fg),
            ("normal_bg", &rule.normal_bg),
            ("selected_fg", &rule.selected_fg),
            ("selected_bg", &rule.selected_bg),
            ("cursor_fg", &rule.cursor_fg),
            ("cursor_bg", &rule.cursor_bg),
            ("selected_cursor_fg", &rule.selected_cursor_fg),
            ("selected_cursor_bg", &rule.selected_cursor_bg),
            ("mark_normal_fg", &rule.mark_normal_fg),
            ("mark_normal_bg", &rule.mark_normal_bg),
            ("mark_selected_fg", &rule.mark_selected_fg),
            ("mark_selected_bg", &rule.mark_selected_bg),
            ("mark_cursor_fg", &rule.mark_cursor_fg),
            ("mark_cursor_bg", &rule.mark_cursor_bg),
            ("mark_selected_cursor_fg", &rule.mark_selected_cursor_fg),
            ("mark_selected_cursor_bg", &rule.mark_selected_cursor_bg),
        ] {
            if let Some(hex) = maybe_hex {
                if f9_contracts::RgbColor::from_hex(hex).is_none() {
                    return Err(ThemeError::Validation {
                        path: path.to_path_buf(),
                        reason: format!(
                            "invalid {field} hex '{hex}' in highlight rule '{}'",
                            rule.name
                        ),
                    });
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use f9_contracts::{ChromeStyle, DEFAULT_HIGHLIGHT_RULE_NAME, HighlightState, HighlightTarget};

    use super::*;

    #[test]
    fn loads_all_bundled_themes_cleanly() {
        let workspace_themes = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("themes");
        let loader = ThemeLoader::new(vec![workspace_themes]);
        let manifests = loader.list_themes().expect("list bundled themes");
        assert!(
            manifests.len() >= 3,
            "expected at least 3 bundled themes, found {}",
            manifests.len()
        );

        for manifest in &manifests {
            let theme = loader
                .load_by_name(&manifest.name)
                .unwrap_or_else(|e| panic!("failed to load theme '{}': {e}", manifest.name));
            assert_eq!(theme.manifest.name, manifest.name);
            assert!(!theme.colors.ui.is_empty());
            assert!(theme.colors.ui.contains_key("Panel.Box"));
            assert!(!theme.highlights.rules.is_empty());
            assert_eq!(theme.highlights.rules[0].name, DEFAULT_HIGHLIGHT_RULE_NAME);

            let ratio = |fg: &str, bg: &str| {
                let color = |hex| f9_contracts::RgbColor::from_hex(hex).unwrap();
                color(fg).contrast(color(bg))
            };
            let base = &theme.highlights.rules[0];
            for rule in &theme.highlights.rules {
                for state in [HighlightState::Cursor, HighlightState::SelectedCursor] {
                    let fg = rule.fg_hex(HighlightTarget::File, state);
                    let bg = rule.bg_hex(HighlightTarget::File, state);
                    let fg = fg.or_else(|| base.fg_hex(HighlightTarget::File, state));
                    let bg = bg.or_else(|| base.bg_hex(HighlightTarget::File, state));
                    let contrast = ratio(fg.unwrap(), bg.unwrap());
                    assert!(
                        contrast >= 4.5,
                        "{}: '{}' {state:?} {contrast:.2}",
                        manifest.name,
                        rule.name
                    );
                }
            }
            for role in ["Dialog.List.Text.Selected", "WarnDialog.List.Text.Selected"] {
                let pair = &theme.colors.ui[role];
                let contrast = ratio(&pair.fg, &pair.bg);
                assert!(contrast >= 4.5, "{}: {role} {contrast:.2}", manifest.name);
            }
        }

        let nu8 = loader
            .load_by_name("nu8")
            .expect("case-insensitive NU8 lookup");
        assert_eq!(nu8.manifest.chrome.style, ChromeStyle::Nu8);
        assert!(nu8.manifest.chrome.procedural_box_drawing);
        assert!(nu8.manifest.font.allow_user_override);

        let gold = loader.load_by_name("F9 Gold").expect("F9 Gold theme");
        assert_eq!(gold.manifest.chrome.style, ChromeStyle::F9);
        assert!(!gold.manifest.chrome.button_shadows);
        assert!(!gold.manifest.chrome.thin_panel_top);
        assert_eq!(gold.highlights.rules.len(), 26);
        assert!(!gold.colors.syntax.is_empty());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn save_user_theme_atomically_stages_manifest_palette_highlights_and_assets() {
        let base = std::env::temp_dir().join(format!("f9-theme-stage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let bundled_root = base.join("bundled");
        let user_root = base.join("user");
        fs::create_dir_all(bundled_root.join("assets/glyphs")).expect("mkdir assets");

        fs::write(bundled_root.join("assets/custom.ttf"), b"FAKE-TTF-DATA").expect("write font");
        fs::write(bundled_root.join("assets/glyphs/arrow.svg"), b"<svg/>").expect("write glyph");

        let mut glyphs = BTreeMap::new();
        glyphs.insert(
            "U+E030".to_owned(),
            f9_contracts::GlyphSpec {
                mode: f9_contracts::GlyphMode::Mask,
                file: Some("assets/glyphs/arrow.svg".to_owned()),
            },
        );
        let mut ui = BTreeMap::new();
        ui.insert(
            "Panel.Box".to_owned(),
            f9_contracts::ThemeColorPair {
                fg: "#FFFFFF".to_owned(),
                bg: "#102030".to_owned(),
            },
        );
        let mut syntax = BTreeMap::new();
        syntax.insert(
            "keyword".to_owned(),
            f9_contracts::ThemeColorPair {
                fg: "#FFAA00".to_owned(),
                bg: "#102030".to_owned(),
            },
        );
        let base_spec = ThemeSpec {
            manifest: ThemeManifest {
                schema: 3,
                name: "SampleBase".to_owned(),
                author: "F9 Test".to_owned(),
                font: f9_contracts::ThemeFontSpec {
                    family: Some("Menlo".to_owned()),
                    bundled: Some("assets/custom.ttf".to_owned()),
                    size: Some(15),
                    allow_user_override: true,
                },
                chrome: f9_contracts::ThemeChromeSpec {
                    style: ChromeStyle::Nu8,
                    procedural_box_drawing: true,
                    button_shadows: true,
                    ..Default::default()
                },
                glyphs,
            },
            colors: ThemeColorsFile { ui, syntax },
            highlights: ThemeHighlightFile {
                rules: vec![
                    f9_contracts::HighlightRule {
                        name: DEFAULT_HIGHLIGHT_RULE_NAME.to_owned(),
                        mask: "*".to_owned(),
                        ignore_mask: true,
                        continue_processing: true,
                        normal_fg: Some("#FFFFFF".to_owned()),
                        normal_bg: Some("#102030".to_owned()),
                        ..Default::default()
                    },
                    f9_contracts::HighlightRule {
                        name: "Rust".to_owned(),
                        mask: "*.rs".to_owned(),
                        normal_fg: Some("#00FFAA".to_owned()),
                        ..Default::default()
                    },
                ],
            },
        };
        write_toml_file(
            &bundled_root.join("SampleBase.toml"),
            &ThemeFileDoc::from(&base_spec),
        )
        .expect("write base theme");

        let loader = ThemeLoader::new(vec![user_root.clone(), bundled_root]);
        let mut customized = base_spec;
        "My Custom Theme".clone_into(&mut customized.manifest.name);
        customized.colors.ui.insert(
            "Panel.Box".to_owned(),
            f9_contracts::ThemeColorPair {
                fg: "#FFE066".to_owned(),
                bg: "#081224".to_owned(),
            },
        );

        let saved_file = loader
            .save_user_theme(&user_root, &customized, Some("SampleBase"))
            .expect("save user theme");
        assert!(saved_file.is_file());
        assert_eq!(
            saved_file.file_name().and_then(|n| n.to_str()),
            Some("My Custom Theme.toml")
        );
        assert_eq!(
            fs::read(user_root.join("assets/custom.ttf")).expect("read staged font"),
            b"FAKE-TTF-DATA"
        );
        assert_eq!(
            fs::read(user_root.join("assets/glyphs/arrow.svg")).expect("read staged glyph"),
            b"<svg/>"
        );

        let reloaded = loader
            .load_by_name("My Custom Theme")
            .expect("reload saved user theme");
        assert_eq!(reloaded.colors.ui["Panel.Box"].fg, "#FFE066");
        assert_eq!(reloaded.highlights.rules.len(), 2);
        assert_eq!(
            reloaded.manifest.font.bundled.as_deref(),
            Some("assets/custom.ttf")
        );

        let snapshot = ThemeLoader::snapshot(
            &base,
            "My Custom Theme".to_owned(),
            reloaded.clone(),
            Some(&user_root),
        )
        .expect("stage snapshot assets");
        let snapshot_dir = base.join(snapshot.asset_dir.unwrap());
        fs::remove_file(user_root.join("assets/custom.ttf")).expect("remove source font");
        assert_eq!(
            fs::read(snapshot_dir.join("assets/custom.ttf")).unwrap(),
            b"FAKE-TTF-DATA"
        );
        assert_eq!(
            fs::read(snapshot_dir.join("assets/glyphs/arrow.svg")).unwrap(),
            b"<svg/>"
        );

        let mut without_default = reloaded;
        without_default
            .highlights
            .rules
            .retain(|r| !r.is_default_rule());
        assert!(
            loader
                .save_user_theme(&user_root, &without_default, Some("SampleBase"))
                .is_err()
        );

        let leftovers: Vec<_> = fs::read_dir(&user_root)
            .expect("read user_root")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&base);
    }
}
