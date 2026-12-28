//! Project Fluent (`fluent-bundle`) localization loader and lookup service.
//!
//! Embeds the default English (`en-US`) `.ftl` bundle at compile time and supports loading
//! additional or user-overridden `.ftl` bundles cleanly without hardcoding UI strings.

use std::fs;
use std::path::Path;

use f9_contracts::UiLocalizer;
use fluent_bundle::concurrent::FluentBundle;
use fluent_bundle::{FluentArgs, FluentResource, FluentValue};
use unic_langid::LanguageIdentifier;

/// Embedded default English (`en-US`) Fluent resource.
pub const EN_US_FTL: &str = include_str!("../locales/en-US/main.ftl");

/// Thread-safe `fluent-bundle` localizer implementing [`f9_contracts::UiLocalizer`].
pub struct FluentLocalizer {
    locale: String,
    bundle: FluentBundle<FluentResource>,
    fallback: Option<Box<FluentLocalizer>>,
}

impl std::fmt::Debug for FluentLocalizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FluentLocalizer")
            .field("locale", &self.locale)
            .field("has_fallback", &self.fallback.is_some())
            .finish_non_exhaustive()
    }
}

impl FluentLocalizer {
    /// Loads the embedded default `en-US` Fluent bundle.
    #[must_use]
    pub fn en_us() -> Self {
        Self::from_ftl("en-US", EN_US_FTL).unwrap_or_else(|_| {
            let lang: LanguageIdentifier = "en-US".parse().expect("valid en-US langid");
            let mut bundle = FluentBundle::new_concurrent(vec![lang]);
            bundle.set_use_isolating(false);
            Self {
                locale: "en-US".to_owned(),
                bundle,
                fallback: None,
            }
        })
    }

    /// Compiles a Fluent `.ftl` source string for `locale` (disabling `BiDi` isolate marks for cell-grid safety).
    ///
    /// # Errors
    /// Returns an error string if `locale` is not a valid BCP-47 identifier or `ftl_source` cannot be parsed.
    pub fn from_ftl(locale: &str, ftl_source: &str) -> Result<Self, String> {
        let lang: LanguageIdentifier = locale
            .parse()
            .map_err(|e| format!("invalid locale '{locale}': {e}"))?;
        let resource = FluentResource::try_new(ftl_source.to_owned())
            .map_err(|(_, errs)| format!("failed to parse Fluent resource: {errs:?}"))?;
        let mut bundle = FluentBundle::new_concurrent(vec![lang]);
        // Disable Unicode BiDi isolation marks (U+2068/U+2069) so terminal cell-grid width stays exact.
        bundle.set_use_isolating(false);
        bundle
            .add_resource(resource)
            .map_err(|errs| format!("failed to register Fluent resource: {errs:?}"))?;
        Ok(Self {
            locale: locale.to_owned(),
            bundle,
            fallback: None,
        })
    }

    /// Loads `<locales_dir>/<locale>/main.ftl` when present, falling back to embedded `en-US` for missing keys.
    #[must_use]
    pub fn load_from_dir_with_en_fallback(locales_dir: &Path, locale: &str) -> Self {
        let candidate = locales_dir.join(locale).join("main.ftl");
        if let Ok(src) = fs::read_to_string(&candidate) {
            if let Ok(mut primary) = Self::from_ftl(locale, &src) {
                if !locale.eq_ignore_ascii_case("en-US") {
                    primary.fallback = Some(Box::new(Self::en_us()));
                }
                return primary;
            }
        }
        Self::en_us()
    }

    fn format_message(&self, id: &str, args: Option<&FluentArgs<'_>>) -> Option<String> {
        if let Some(msg) = self.bundle.get_message(id) {
            if let Some(pattern) = msg.value() {
                let mut errors = Vec::new();
                let formatted = self.bundle.format_pattern(pattern, args, &mut errors);
                return Some(formatted.into_owned());
            }
        }
        self.fallback
            .as_deref()
            .and_then(|fb| fb.format_message(id, args))
    }
}

impl Default for FluentLocalizer {
    fn default() -> Self {
        Self::en_us()
    }
}

impl UiLocalizer for FluentLocalizer {
    fn locale(&self) -> &str {
        &self.locale
    }

    fn message(&self, id: &str) -> Option<String> {
        self.format_message(id, None)
    }

    fn message_with_args(&self, id: &str, args: &[(&str, &str)]) -> Option<String> {
        let mut fargs = FluentArgs::with_capacity(args.len());
        for &(k, v) in args {
            fargs.set(k, FluentValue::from(v));
        }
        self.format_message(id, Some(&fargs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_embedded_en_us_bundle_and_formats_variables() {
        let loc = FluentLocalizer::en_us();
        assert_eq!(loc.locale(), "en-US");
        assert_eq!(loc.message("menu-files").as_deref(), Some("&Files"));
        assert_eq!(loc.message("keybar-palette").as_deref(), Some("Palette"));
        assert_eq!(
            loc.message_with_args("dlg-change-location-prompt", &[("side", "Left")])
                .as_deref(),
            Some("Select location for Left panel (Alt+E / Del to eject):")
        );
        assert_eq!(loc.message("nonexistent-key"), None);
        assert_eq!(loc.text_or("nonexistent-key", "Fallback"), "Fallback");
    }

    #[test]
    fn custom_locale_overrides_and_falls_back_to_en_us() {
        let base = std::env::temp_dir().join(format!("f9-i18n-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let de_dir = base.join("de-DE");
        fs::create_dir_all(&de_dir).expect("mkdir de-DE");
        fs::write(
            de_dir.join("main.ftl"),
            "menu-files = &Dateien\nkeybar-quit = Beenden\n",
        )
        .expect("write de ftl");

        let loc = FluentLocalizer::load_from_dir_with_en_fallback(&base, "de-DE");
        assert_eq!(loc.locale(), "de-DE");
        assert_eq!(loc.message("menu-files").as_deref(), Some("&Dateien"));
        assert_eq!(loc.message("keybar-quit").as_deref(), Some("Beenden"));
        // Unspecified key falls back cleanly to embedded en-US.
        assert_eq!(loc.message("keybar-copy").as_deref(), Some("Copy"));

        let _ = fs::remove_dir_all(&base);
    }
}
