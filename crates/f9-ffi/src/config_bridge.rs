//! Typed configuration, theme customizer, and About DTOs exposed across `f9-ffi`
//! to statically linked `SwiftUI` Config UI windows (`Settings`, `Themes`, `Sites`,
//! `User Menu`, and `About F9`).
//!
//! All validation, TOML persistence (`ConfigStore`), and atomic user-theme staging
//! (`ThemeLoader::save_user_theme`) live strictly in Rust; Swift only renders and
//! edits these DTOs.

use f9_app::F9Runtime;
use f9_contracts::{
    AppSettings, AssociationsFile, ChromeStyle, GlyphMode, ModuleClass, ModuleDescriptor,
    SitesFile, ThemeSlot, ThemeSpec, UserMenuFile,
};
use serde::{Deserialize, Serialize};

/// UI action IDs fired from Rust back to Swift host windows (`F9UiActionFn`).
pub const F9_UI_ACTION_OPEN_SETTINGS: u32 = 1;
pub const F9_UI_ACTION_OPEN_THEMES: u32 = 2;
pub const F9_UI_ACTION_OPEN_SITES: u32 = 3;
pub const F9_UI_ACTION_OPEN_USER_MENU: u32 = 4;
pub const F9_UI_ACTION_OPEN_ABOUT: u32 = 5;
pub const F9_UI_ACTION_QUIT: u32 = 6;
pub const F9_UI_ACTION_TOGGLE_MAXIMIZED: u32 = 7;
pub const F9_UI_ACTION_TOGGLE_FULLSCREEN: u32 = 8;

/// Summary row for a discovered bundled or user-customized theme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeSummaryDto {
    pub name: String,
    pub author: String,
    pub style: ChromeStyle,
    pub is_user_theme: bool,
}

/// Summary row for a statically compiled F9 module displayed in **About F9**.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleSummaryDto {
    pub id: String,
    pub class: String,
}

impl ModuleSummaryDto {
    #[must_use]
    pub fn from_descriptor(desc: &ModuleDescriptor) -> Self {
        let class = match desc.class {
            ModuleClass::Panel => "Panel",
            ModuleClass::FullScreen => "FullScreen",
            ModuleClass::WorkspaceHelper => "WorkspaceHelper",
            ModuleClass::Action => "Action",
            ModuleClass::FileOperation => "FileOperation",
            ModuleClass::BackendService => "BackendService",
        };
        Self {
            id: desc.id.to_owned(),
            class: class.to_owned(),
        }
    }
}

/// Typed diagnostics and version metadata rendered in **About F9**.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AboutInfoDto {
    pub version: String,
    pub architecture: String,
    pub profile_config_dir: String,
    pub profile_cache_dir: String,
    pub active_theme: String,
    pub theme_count: usize,
    pub modules: Vec<ModuleSummaryDto>,
}

/// Resolved custom glyph image entry sent to Swift `F9ConsoleRenderer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeGlyphAssetDto {
    pub codepoint: u32,
    pub file: String,
    pub is_mask: bool,
}

/// Active theme renderer asset descriptor (`font.bundled`, `pixel_art_scaling`, custom glyph files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeAssetsDto {
    pub theme_name: String,
    pub theme_dir: Option<String>,
    pub font_family: Option<String>,
    pub font_bundled: Option<String>,
    pub font_size: Option<u16>,
    pub pixel_art_scaling: bool,
    pub glyphs: Vec<ThemeGlyphAssetDto>,
}

/// A theme loaded for editing; `source_name` is the preset it started from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeDraftDto {
    pub theme: ThemeSpec,
    pub source_name: String,
}

#[must_use]
pub fn load_theme(rt: &F9Runtime, slot: ThemeSlot, name: &str) -> Option<ThemeDraftDto> {
    rt.load_theme(slot, name).map(|theme| ThemeDraftDto {
        theme: theme.spec,
        source_name: theme.source_name,
    })
}

/// The slot of an `F9_THEME_SLOT_*` value.
pub(crate) fn theme_slot(code: u32) -> Option<ThemeSlot> {
    ThemeSlot::ALL.get(usize::try_from(code).ok()?).copied()
}

/// Complete typed configuration snapshot passed to `SwiftUI` Config UI windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSnapshotDto {
    pub settings: AppSettings,
    pub sites: SitesFile,
    pub associations: AssociationsFile,
    pub user_menu: UserMenuFile,
    pub themes: Vec<ThemeSummaryDto>,
    pub active_theme: ThemeSpec,
    pub theme_source: String,
    pub theme_slot: ThemeSlot,
    pub about: AboutInfoDto,
}

/// The snapshot the config windows edit; without the catalog it lists no themes.
#[must_use]
pub fn config_snapshot(rt: &F9Runtime, include_catalog: bool) -> ConfigSnapshotDto {
    let themes: Vec<_> = if include_catalog {
        rt.theme_catalog()
            .into_iter()
            .map(|(manifest, is_user_theme)| ThemeSummaryDto {
                name: manifest.name,
                author: manifest.author,
                style: manifest.chrome.style,
                is_user_theme,
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut settings = rt.settings().clone();
    for slot in ThemeSlot::ALL {
        *settings.theme_snapshot_mut(slot) = None;
    }
    ConfigSnapshotDto {
        settings,
        sites: rt.sites().clone(),
        associations: rt.associations().clone(),
        user_menu: rt.user_menu().clone(),
        active_theme: rt.displayed_theme().spec.clone(),
        theme_source: rt.displayed_theme().source_name.clone(),
        theme_slot: rt.theme_slot(),
        about: about_info_with_theme_count(rt, themes.len()),
        themes,
    }
}

#[must_use]
pub fn about_info(rt: &F9Runtime) -> AboutInfoDto {
    about_info_with_theme_count(rt, rt.theme_count())
}

fn about_info_with_theme_count(rt: &F9Runtime, theme_count: usize) -> AboutInfoDto {
    AboutInfoDto {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        architecture: std::env::consts::ARCH.to_owned(),
        profile_config_dir: rt.profile_paths().config_dir.display().to_string(),
        profile_cache_dir: rt.profile_paths().cache_dir.display().to_string(),
        active_theme: rt.committed_theme().spec.manifest.name.clone(),
        theme_count,
        modules: rt
            .module_descriptors()
            .iter()
            .map(ModuleSummaryDto::from_descriptor)
            .collect(),
    }
}

/// The renderer assets of the theme on screen.
#[must_use]
pub fn theme_assets(rt: &F9Runtime) -> ThemeAssetsDto {
    let theme = rt.displayed_theme();
    let manifest = &theme.spec.manifest;
    let glyphs = manifest
        .glyphs
        .iter()
        .filter_map(|(key, spec)| {
            let file = spec.file.as_deref().filter(|file| !file.is_empty())?;
            matches!(spec.mode, GlyphMode::Mask | GlyphMode::Rgba).then_some(ThemeGlyphAssetDto {
                codepoint: parse_glyph_codepoint(key)?,
                file: file.to_owned(),
                is_mask: spec.mode == GlyphMode::Mask,
            })
        })
        .collect();
    let (font_family, font_size) = rt.console_font();
    ThemeAssetsDto {
        theme_name: manifest.name.clone(),
        theme_dir: theme
            .asset_dir
            .as_ref()
            .map(|dir| dir.display().to_string()),
        font_family,
        font_bundled: manifest.font.bundled.clone(),
        font_size,
        pixel_art_scaling: manifest.chrome.pixel_art_scaling,
        glyphs,
    }
}

/// Commits the Settings window's JSON; sections it does not send and the
/// Viewer's grep history keep their values.
pub(crate) fn commit_settings_json(rt: &mut F9Runtime, json: &[u8]) -> Result<(), String> {
    let mut settings: serde_json::Value =
        serde_json::from_slice(json).map_err(|error| error.to_string())?;
    let current = serde_json::to_value(rt.settings()).map_err(|error| error.to_string())?;
    if let (Some(settings), Some(current)) = (settings.as_object_mut(), current.as_object()) {
        for (section, value) in current {
            settings
                .entry(section.clone())
                .or_insert_with(|| value.clone());
        }
    }
    let mut settings: AppSettings =
        serde_json::from_value(settings).map_err(|error| error.to_string())?;
    let viewer = &rt.settings().viewer;
    settings
        .viewer
        .grep_history
        .clone_from(&viewer.grep_history);
    settings
        .viewer
        .grep_exclude_history
        .clone_from(&viewer.grep_exclude_history);
    rt.commit_settings(settings)
}

fn parse_glyph_codepoint(key: &str) -> Option<u32> {
    let trimmed = key.trim();
    if let Some(hex) = trimmed
        .strip_prefix("U+")
        .or_else(|| trimmed.strip_prefix("u+"))
        .or_else(|| trimmed.strip_prefix("0x"))
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u32::from_str_radix(hex, 16).ok();
    }
    if let Ok(num) = trimmed.parse::<u32>() {
        return Some(num);
    }
    match trimmed {
        "OuterTopLeft" => Some(0xE000),
        "OuterTopRight" => Some(0xE001),
        "OuterBottomLeft" => Some(0xE002),
        "OuterBottomRight" => Some(0xE003),
        "OuterTop" => Some(0xE004),
        "OuterBottom" => Some(0xE005),
        "OuterLeft" => Some(0xE006),
        "OuterRight" => Some(0xE007),
        "InnerHoriz" => Some(0xE024),
        "InnerVert" => Some(0xE025),
        "CheckboxUnchecked" => Some(0xE040),
        "CheckboxChecked" => Some(0xE041),
        "RadioUnchecked" => Some(0xE043),
        "RadioChecked" => Some(0xE044),
        _ => None,
    }
}
