//! Pure localization contract (`UiLocalizer`) decoupling `f9-tui` from `f9-core`'s `fluent-bundle` loader.

/// `count` with the English `noun` in singular or plural, as `1 item` and `3 items`.
#[must_use]
pub fn count_of(count: usize, noun: &str) -> String {
    let ending = match (count, noun.ends_with('s')) {
        (1, _) => "",
        (_, true) => "es",
        (_, false) => "s",
    };
    format!("{count} {noun}{ending}")
}

/// Read-only localization lookup service implemented by `f9-core::FluentLocalizer`
/// and consumed by `f9-tui` menus, keybars, and dialogs.
pub trait UiLocalizer: std::fmt::Debug + Send + Sync {
    /// Active BCP-47 locale identifier (e.g. `"en-US"`).
    fn locale(&self) -> &str;

    /// Looks up a localized message by Fluent message ID without arguments.
    fn message(&self, id: &str) -> Option<String>;

    /// Looks up a parameterized localized message by Fluent message ID and string arguments.
    fn message_with_args(&self, id: &str, args: &[(&str, &str)]) -> Option<String>;

    /// Convenience lookup returning `fallback` if `id` is missing in the active bundle.
    fn text_or(&self, id: &str, fallback: &str) -> String {
        self.message(id).unwrap_or_else(|| fallback.to_owned())
    }
}
