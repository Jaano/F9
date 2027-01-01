//! Batch Rename (`Shift+F6` on two or more items): masks, the preview, and the job that renames.

mod date;
mod detect;
mod mask;
mod run;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use f9_contracts::count_of;

pub use mask::{NewMask, SourcePattern};
pub use run::{RenameFailure, RenameReport, RenameStep, run_rename};

/// How a name is compared within a folder.
#[must_use]
pub(crate) fn name_key(name: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        name.to_owned()
    } else {
        name.to_lowercase()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowStatus {
    Ready,
    Unchanged,
    /// The source mask does not match, so the item keeps its name.
    Unmatched,
    Invalid(String),
    /// Another selected item gets the same new name.
    Duplicate,
    /// An item that keeps its name has the new name.
    Exists,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameRow {
    pub original: String,
    pub proposed: String,
    pub status: RowStatus,
}

impl RenameRow {
    #[must_use]
    pub const fn is_collision(&self) -> bool {
        matches!(self.status, RowStatus::Duplicate | RowStatus::Exists)
    }

    /// Whether the item is renamed, or asked about, when the dialog is accepted.
    #[must_use]
    pub const fn is_change(&self) -> bool {
        matches!(self.status, RowStatus::Ready) || self.is_collision()
    }
}

/// What the dialog shows and the job carries out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenamePlan {
    pub rows: Vec<RenameRow>,
    /// Why a mask cannot be read.
    pub error: Option<String>,
}

fn invalid_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("Empty name")
    } else if name == "." || name == ".." {
        Some("Reserved name")
    } else if name.contains(['/', '\0']) {
        Some("Name has a /")
    } else if name.len() > 255 {
        Some("Name too long")
    } else {
        None
    }
}

impl RenamePlan {
    /// The effect of `new_mask` on `names`, in a folder that holds `existing`.
    #[must_use]
    pub fn build(
        names: &[String],
        existing: &[String],
        source: Result<&SourcePattern, &str>,
        new_mask: &str,
        case_sensitive: bool,
    ) -> Self {
        let mask = source
            .map_err(str::to_owned)
            .and_then(|source| Ok((source, NewMask::parse(new_mask, source)?)));
        let error = mask.as_ref().err().cloned();
        let mut rows: Vec<RenameRow> = names
            .iter()
            .enumerate()
            .map(|(row, name)| {
                let expanded = match &mask {
                    Ok((source, mask)) => mask.expand(source, row, name),
                    Err(_) => Some(name.clone()),
                };
                let status = match &expanded {
                    None => RowStatus::Unmatched,
                    Some(new) if new == name => RowStatus::Unchanged,
                    Some(new) => invalid_name(new)
                        .map_or(RowStatus::Ready, |why| RowStatus::Invalid(why.to_owned())),
                };
                RenameRow {
                    original: name.clone(),
                    proposed: expanded.unwrap_or_else(|| name.clone()),
                    status,
                }
            })
            .collect();

        let key = |name: &str| name_key(name, case_sensitive);
        let mut claims: HashMap<String, usize> = HashMap::new();
        for row in rows.iter().filter(|row| row.status == RowStatus::Ready) {
            *claims.entry(key(&row.proposed)).or_default() += 1;
        }
        // Names that are given up leave their place free.
        let leaving: HashSet<&str> = rows
            .iter()
            .filter(|row| {
                row.status == RowStatus::Ready && key(&row.proposed) != key(&row.original)
            })
            .map(|row| row.original.as_str())
            .collect();
        let staying: HashMap<String, &str> = existing
            .iter()
            .filter(|name| !leaving.contains(name.as_str()))
            .map(|name| (key(name), name.as_str()))
            .collect();
        let collisions: Vec<(usize, RowStatus)> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.status == RowStatus::Ready)
            .filter_map(|(at, row)| {
                let new = key(&row.proposed);
                if claims[&new] > 1 {
                    Some((at, RowStatus::Duplicate))
                } else {
                    let holder = staying.get(&new)?;
                    (*holder != row.original).then_some((at, RowStatus::Exists))
                }
            })
            .collect();
        for (at, status) in collisions {
            rows[at].status = status;
        }
        Self { rows, error }
    }

    fn count(&self, wanted: impl Fn(&RenameRow) -> bool) -> usize {
        self.rows.iter().filter(|row| wanted(row)).count()
    }

    #[must_use]
    pub fn can_rename(&self) -> bool {
        self.error.is_none()
            && self.rows.iter().any(RenameRow::is_change)
            && !self
                .rows
                .iter()
                .any(|row| matches!(row.status, RowStatus::Invalid(_)))
    }

    /// The most important thing wrong with the plan.
    #[must_use]
    pub fn problem(&self) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(error.clone());
        }
        let invalid = self.rows.iter().find_map(|row| match &row.status {
            RowStatus::Invalid(why) => Some(why),
            _ => None,
        });
        if let Some(why) = invalid {
            let count = self.count(|row| matches!(row.status, RowStatus::Invalid(_)));
            return Some(format!("{}: {why}", count_of(count, "invalid new name")));
        }
        let unmatched = self.count(|row| row.status == RowStatus::Unmatched);
        if unmatched > 0 && unmatched == self.rows.len() {
            return Some("The source mask matches none of the names".to_owned());
        }
        if let Some(row) = self.rows.iter().find(|row| row.is_collision()) {
            let count = self.count(RenameRow::is_collision);
            return Some(format!(
                "Collision: {}, first {} – Rename will ask what to do",
                count_of(count, "item"),
                row.proposed
            ));
        }
        match unmatched {
            0 => None,
            1 => Some("1 unmatched item keeps its name".to_owned()),
            _ => Some(format!("{unmatched} unmatched items keep their names")),
        }
    }

    #[must_use]
    pub fn summary(&self) -> String {
        let mut out = format!(
            "{} selected · {} changes",
            self.rows.len(),
            self.count(RenameRow::is_change)
        );
        for (count, what) in [
            (
                self.count(|row| matches!(row.status, RowStatus::Invalid(_))),
                "invalid",
            ),
            (self.count(RenameRow::is_collision), "collisions"),
            (
                self.count(|row| row.status == RowStatus::Unmatched),
                "unmatched",
            ),
        ] {
            if count > 0 {
                out = format!("{out} · {count} {what}");
            }
        }
        out
    }
}
