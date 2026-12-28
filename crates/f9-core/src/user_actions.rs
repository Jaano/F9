//! `UserMenu` (`F2`), `LocationCommandStats`, and `FileAssociations` dispatch in `f9-core`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use f9_contracts::{CONFIG_SCHEMA_VERSION, FileAssociation, UserMenuFile, UserMenuItem};
use serde::{Deserialize, Serialize};

use crate::file_mask::FileMask;

/// Active panel context available when expanding F9 command macros (`!.!`, `!`, `!~`, `!\`, `!/`, `!#`, `!&`).
#[derive(Debug, Clone, Default)]
pub struct MacroContext {
    pub active_dir: PathBuf,
    pub opposite_dir: PathBuf,
    pub focused_name: Option<String>,
    pub selected_names: Vec<String>,
}

/// Expands F9 command macro placeholders inside a User Menu or File Association command string.
#[must_use]
pub fn expand_f9_macros(template: &str, ctx: &MacroContext) -> String {
    let focused = ctx.focused_name.as_deref().unwrap_or("");
    let (stem, ext) = match focused.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, e),
        _ => (focused, ""),
    };
    let active_dir = ctx.active_dir.display().to_string();
    let opposite_dir = ctx.opposite_dir.display().to_string();
    let full_path = if focused.is_empty() {
        active_dir.clone()
    } else {
        ctx.active_dir.join(focused).display().to_string()
    };
    let selected_list = if ctx.selected_names.is_empty() {
        shell_quote_if_needed(focused)
    } else {
        ctx.selected_names
            .iter()
            .map(|n| shell_quote_if_needed(n))
            .collect::<Vec<_>>()
            .join(" ")
    };

    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'!' {
            if template[i..].starts_with("!.!") {
                out.push_str(focused);
                i += 3;
                continue;
            }
            if template[i..].starts_with("!~") {
                out.push_str(ext);
                i += 2;
                continue;
            }
            if template[i..].starts_with("!\\") {
                out.push_str(&active_dir);
                i += 2;
                continue;
            }
            if template[i..].starts_with("!/") {
                out.push_str(&full_path);
                i += 2;
                continue;
            }
            if template[i..].starts_with("!#") {
                out.push_str(&opposite_dir);
                i += 2;
                continue;
            }
            if template[i..].starts_with("!&") {
                out.push_str(&selected_list);
                i += 2;
                continue;
            }
            if template[i..].starts_with("!!") {
                out.push('!');
                i += 2;
                continue;
            }
            // Standalone `!` expands to the file stem (when not followed by identifier/special char)
            let next_is_bang_op = bytes
                .get(i + 1)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'=');
            if !next_is_bang_op {
                out.push_str(stem);
                i += 1;
                continue;
            }
        }
        let ch = template[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn shell_quote_if_needed(s: &str) -> String {
    if s.contains([' ', '\t', '"', '\'']) {
        format!("'{}'", s.replace('\'', "'\\''"))
    } else {
        s.to_owned()
    }
}

/// TOML-persisted per-location command execution frequency stats for `F2` User Menu ranking.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationCommandStats {
    #[serde(default = "default_stats_schema")]
    pub schema: u32,
    #[serde(default)]
    pub locations: BTreeMap<String, BTreeMap<String, u64>>,
}

const fn default_stats_schema() -> u32 {
    CONFIG_SCHEMA_VERSION
}

impl LocationCommandStats {
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema: CONFIG_SCHEMA_VERSION,
            locations: BTreeMap::new(),
        }
    }

    /// Increments the execution counter for `command_key` in `location` and returns the new count.
    pub fn record(&mut self, location: &Path, command_key: &str) -> u64 {
        let loc_key = location.display().to_string();
        let entry = self
            .locations
            .entry(loc_key)
            .or_default()
            .entry(command_key.to_owned())
            .or_insert(0);
        *entry += 1;
        *entry
    }

    #[must_use]
    pub fn count(&self, location: &Path, command_key: &str) -> u64 {
        let loc_key = location.display().to_string();
        self.locations
            .get(&loc_key)
            .and_then(|m| m.get(command_key))
            .copied()
            .unwrap_or(0)
    }

    /// Returns `(command_key, count)` sorted descending by count for `location`.
    #[must_use]
    pub fn ranked_for_location(&self, location: &Path) -> Vec<(String, u64)> {
        let loc_key = location.display().to_string();
        let Some(map) = self.locations.get(&loc_key) else {
            return Vec::new();
        };
        let mut items: Vec<(String, u64)> = map.iter().map(|(k, &v)| (k.clone(), v)).collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items
    }

    /// Loads stats from a TOML file, returning empty stats if missing.
    pub fn load(path: &Path) -> io::Result<Self> {
        if !path.is_file() {
            return Ok(Self::new());
        }
        let raw = fs::read_to_string(path)?;
        toml::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
    }

    /// Atomically writes stats to a TOML file.
    pub fn save_atomic(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, body)?;
        fs::rename(&tmp, path)
    }
}

/// Resolved execution result of activating a `UserMenuItem` (`F2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserMenuAction {
    RunF9Command(String),
    RunShellCommand(String),
    OpenSubmenu(Vec<UserMenuItem>),
}

/// Built-in default `F2` User Menu entries (used when `user_menu.toml` has no entries yet).
#[must_use]
pub fn default_user_menu() -> UserMenuFile {
    UserMenuFile {
        schema: CONFIG_SCHEMA_VERSION,
        items: vec![
            UserMenuItem {
                label: "Git Status".to_owned(),
                hotkey: Some('g'),
                command: Some("git status -sb".to_owned()),
                f9_command: None,
                children: Vec::new(),
            },
            UserMenuItem {
                label: "Compare Folders".to_owned(),
                hotkey: Some('c'),
                command: None,
                f9_command: Some("panel.compare_folders".to_owned()),
                children: Vec::new(),
            },
            UserMenuItem {
                label: "Open With...".to_owned(),
                hotkey: Some('o'),
                command: None,
                f9_command: Some("panel.open_with".to_owned()),
                children: Vec::new(),
            },
            UserMenuItem {
                label: "Reveal in Finder".to_owned(),
                hotkey: Some('r'),
                command: None,
                f9_command: Some("panel.reveal_in_finder".to_owned()),
                children: Vec::new(),
            },
            UserMenuItem {
                label: "Diff Focused Files".to_owned(),
                hotkey: Some('d'),
                command: None,
                f9_command: Some("doc.diff_view".to_owned()),
                children: Vec::new(),
            },
            UserMenuItem {
                label: "Inspect File Info (stat)".to_owned(),
                hotkey: Some('i'),
                command: Some("stat \"!.!\"".to_owned()),
                f9_command: None,
                children: Vec::new(),
            },
        ],
    }
}

/// Resolves a [`UserMenuItem`] into an action, expanding macros and recording per-location stats.
pub fn resolve_user_menu_item(
    item: &UserMenuItem,
    ctx: &MacroContext,
    stats: &mut LocationCommandStats,
) -> Option<UserMenuAction> {
    if !item.children.is_empty() {
        return Some(UserMenuAction::OpenSubmenu(item.children.clone()));
    }
    if let Some(cmd_id) = &item.f9_command {
        let _ = stats.record(&ctx.active_dir, &item.label);
        return Some(UserMenuAction::RunF9Command(cmd_id.clone()));
    }
    if let Some(shell_tpl) = &item.command {
        let _ = stats.record(&ctx.active_dir, &item.label);
        let expanded = expand_f9_macros(shell_tpl, ctx);
        return Some(UserMenuAction::RunShellCommand(expanded));
    }
    None
}

/// Orders menu items by per-location usage frequency (most frequently used first, preserving order on ties).
#[must_use]
pub fn rank_user_menu_items(
    items: &[UserMenuItem],
    location: &Path,
    stats: &LocationCommandStats,
) -> Vec<(UserMenuItem, u64)> {
    let mut ranked: Vec<(usize, UserMenuItem, u64)> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| (idx, item.clone(), stats.count(location, &item.label)))
        .collect();
    ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    ranked
        .into_iter()
        .map(|(_, item, count)| (item, count))
        .collect()
}

/// Association slot triggered by `Enter` (`Execute`), `F3` (`View`), or `F4` (`Edit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssociationActionKind {
    Execute,
    View,
    Edit,
    AlternateView,
    AlternateEdit,
}

/// Finds the first matching [`FileAssociation`] for `filename` and expands its action command.
#[must_use]
pub fn match_file_association(
    rules: &[FileAssociation],
    filename: &str,
    kind: AssociationActionKind,
    ctx: &MacroContext,
) -> Option<String> {
    for rule in rules {
        let Ok(mask) = FileMask::parse(&rule.mask, false) else {
            continue;
        };
        if !mask.is_match(filename) {
            continue;
        }
        let template = match kind {
            AssociationActionKind::Execute => rule.execute.as_deref(),
            AssociationActionKind::View => rule.view.as_deref(),
            AssociationActionKind::Edit => rule.edit.as_deref(),
            AssociationActionKind::AlternateView => rule.alternate_view.as_deref(),
            AssociationActionKind::AlternateEdit => rule.alternate_edit.as_deref(),
        };
        if let Some(tpl) = template.filter(|s| !s.trim().is_empty()) {
            return Some(expand_f9_macros(tpl, ctx));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_menu_macros_location_stats_and_file_associations_work() {
        let ctx = MacroContext {
            active_dir: PathBuf::from("/Users/alice/Projects/f9/F9"),
            opposite_dir: PathBuf::from("/tmp"),
            focused_name: Some("Cargo.toml".to_owned()),
            selected_names: vec!["Cargo.toml".to_owned(), "my notes.md".to_owned()],
        };

        assert_eq!(
            expand_f9_macros("echo !.! (! / !~) in !\\ -> !# [!&]", &ctx),
            "echo Cargo.toml (Cargo / toml) in /Users/alice/Projects/f9/F9 -> /tmp [Cargo.toml 'my notes.md']"
        );

        let mut stats = LocationCommandStats::new();
        let menu = default_user_menu();
        let git_item = &menu.items[0];
        let cmp_item = &menu.items[1];

        assert_eq!(
            resolve_user_menu_item(git_item, &ctx, &mut stats),
            Some(UserMenuAction::RunShellCommand("git status -sb".to_owned()))
        );
        assert_eq!(
            resolve_user_menu_item(cmp_item, &ctx, &mut stats),
            Some(UserMenuAction::RunF9Command(
                "panel.compare_folders".to_owned()
            ))
        );
        assert_eq!(
            resolve_user_menu_item(cmp_item, &ctx, &mut stats),
            Some(UserMenuAction::RunF9Command(
                "panel.compare_folders".to_owned()
            ))
        );

        let ranked = rank_user_menu_items(&menu.items, &ctx.active_dir, &stats);
        assert_eq!(ranked[0].0.label, "Compare Folders");
        assert_eq!(ranked[0].1, 2);
        assert_eq!(ranked[1].0.label, "Git Status");
        assert_eq!(ranked[1].1, 1);

        // Persistence round-trip
        let tmp_stats =
            std::env::temp_dir().join(format!("f9-loc-stats-{}.toml", std::process::id()));
        stats.save_atomic(&tmp_stats).expect("save stats");
        let loaded = LocationCommandStats::load(&tmp_stats).expect("load stats");
        assert_eq!(loaded, stats);
        let _ = fs::remove_file(&tmp_stats);

        // File associations match via FileMask and expand macros
        let rules = vec![FileAssociation {
            description: "TOML".to_owned(),
            mask: "*.toml,*.rs".to_owned(),
            execute: Some("open !/".to_owned()),
            view: Some("bat !.! ".to_owned()),
            edit: None,
            alternate_view: None,
            alternate_edit: None,
        }];
        assert_eq!(
            match_file_association(&rules, "Cargo.toml", AssociationActionKind::Execute, &ctx),
            Some("open /Users/alice/Projects/f9/F9/Cargo.toml".to_owned())
        );
        assert_eq!(
            match_file_association(&rules, "README.md", AssociationActionKind::Execute, &ctx),
            None
        );
    }
}
