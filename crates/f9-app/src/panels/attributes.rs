//! File attributes and flags of local items.

#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use super::*;
#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use crate::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use f9_platform::apfs::group_name;
use f9_platform::{AttributeEdit, PosixStat, list_groups, list_users, lstat_meta};
use f9_tui::{AttributesForm, FILE_FLAGS, MODE_BITS, format_mode_rwx};
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};

use crate::PendingElevatedOp;
use crate::events::Event;
use f9_core::Task;

const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

#[derive(Debug, Default)]
struct JobProgress {
    updated: usize,
    current: PathBuf,
    denied: Vec<(PathBuf, AttributeEdit)>,
    failures: Vec<String>,
}

#[derive(Debug, Default)]
struct JobShared {
    cancel: CancellationToken,
    progress: Mutex<JobProgress>,
}

impl JobShared {
    fn progress(&self) -> MutexGuard<'_, JobProgress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn apply(&self, path: &Path, edit: &AttributeEdit) {
        let result = lstat_meta(path).and_then(|stat| {
            if !edit.changes(&stat) {
                return Ok(false);
            }
            edit.apply(path).map(|()| true)
        });
        let mut progress = self.progress();
        progress.current = path.to_path_buf();
        match result {
            Ok(true) => progress.updated += 1,
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                progress.denied.push((path.to_path_buf(), *edit));
            }
            Err(error) => progress
                .failures
                .push(format!("{}: {error}", path.display())),
        }
    }

    /// Applies `edit` to `path` and everything under it, without following links. A folder
    /// is changed after its contents, unless it cannot be read before that.
    fn walk(&self, path: &Path, edit: &AttributeEdit) {
        if self.cancel.is_cancelled() {
            return;
        }
        if !lstat_meta(path).is_ok_and(|stat| stat.is_dir) {
            self.apply(path, edit);
            return;
        }
        let mut applied = false;
        let entries = std::fs::read_dir(path).or_else(|_| {
            self.apply(path, edit);
            applied = true;
            std::fs::read_dir(path)
        });
        match entries {
            Ok(entries) => {
                for entry in entries.flatten() {
                    self.walk(&entry.path(), edit);
                }
            }
            Err(error) => self
                .progress()
                .failures
                .push(format!("{}: {error}", path.display())),
        }
        if !applied && !self.cancel.is_cancelled() {
            self.apply(path, edit);
        }
    }
}

/// A change running on its own task; dropping it stops the work.
#[derive(Debug)]
pub(crate) struct AttributeJob {
    id: u64,
    side: PanelSide,
    task: Task<(), JobShared>,
}

fn common<T: PartialEq + Copy>(values: impl IntoIterator<Item = T>) -> Option<T> {
    let mut values = values.into_iter();
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

fn bit_state(stats: &[PosixStat], value: impl Fn(&PosixStat) -> bool) -> CheckState {
    match common(stats.iter().map(value)) {
        Some(true) => CheckState::Checked,
        Some(false) => CheckState::Unchecked,
        None => CheckState::Indeterminate,
    }
}

fn format_time(seconds: i64) -> String {
    Timestamp::from_second(seconds).map_or_else(
        |_| String::new(),
        |time| {
            time.to_zoned_datetime(TimeZone::system())
                .strftime(TIME_FORMAT)
                .to_string()
        },
    )
}

fn parse_time(text: &str) -> Option<i64> {
    let time = DateTime::strptime(TIME_FORMAT, text.trim()).ok()?;
    let zoned = time.to_zoned_datetime(TimeZone::system()).ok()?;
    // A time skipped by a clock change does not exist, and `to_zoned_datetime` moves it.
    (zoned.datetime() == time).then(|| zoned.timestamp().as_second())
}

fn information(paths: &[PathBuf], stats: &[PosixStat]) -> String {
    let ([path], [stat]) = (paths, stats) else {
        return format!("{} items", paths.len());
    };
    let kind = match (stat.is_symlink, stat.is_dir) {
        (true, _) => 'l',
        (_, true) => 'd',
        _ => '-',
    };
    let permissions = format!("{kind}{}", format_mode_rwx(stat.mode));
    if stat.is_symlink {
        let target = std::fs::read_link(path).unwrap_or_default();
        format!("{permissions}   Symlink → {}", target.display())
    } else if stat.is_dir {
        format!("{permissions}   Folder")
    } else {
        format!("{permissions}   Regular file")
    }
}

/// Adds the ids in use that the account database does not list.
fn with_used(
    mut entries: Vec<(u32, String)>,
    used: impl Iterator<Item = u32>,
    name: impl Fn(u32) -> Option<String>,
) -> Vec<(u32, String)> {
    for id in used {
        if !entries.iter().any(|entry| entry.0 == id) {
            entries.push((id, name(id).unwrap_or_else(|| id.to_string())));
        }
    }
    entries
}

impl Panels {
    pub(crate) fn attributes_form(&self, cx: &Context, side: PanelSide) -> Option<AttributesForm> {
        let paths = self.selected_or_focused_paths(cx, side);
        let stats: Vec<_> = paths
            .iter()
            .filter_map(|path| lstat_meta(path).ok())
            .collect();
        if stats.is_empty() || stats.len() != paths.len() {
            return None;
        }
        let name = match &paths[..] {
            [path] => path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            _ => format!("{} selected items", paths.len()),
        };
        let time = |value: fn(&PosixStat) -> i64| {
            common(stats.iter().map(value)).map_or_else(String::new, format_time)
        };
        Some(AttributesForm {
            information: information(&paths, &stats),
            owners: with_used(list_users(), stats.iter().map(|s| s.uid), user_name),
            groups: with_used(list_groups(), stats.iter().map(|s| s.gid), group_name),
            owner: common(stats.iter().map(|s| s.uid)),
            group: common(stats.iter().map(|s| s.gid)),
            mode: MODE_BITS.map(|bit| bit_state(&stats, |s| s.mode & bit != 0)),
            flags: std::array::from_fn(|index| {
                let bit = FILE_FLAGS[index].bit;
                bit_state(&stats, |s| s.bsd_flags & bit != 0)
            }),
            times: [
                time(|s| s.mtime_sec),
                time(|s| s.created_sec),
                time(|s| s.accessed_sec),
                time(|s| s.changed_sec),
            ],
            has_folders: stats.iter().any(|s| s.is_dir),
            name,
            paths,
        })
    }

    /// Opens the attributes dialog, or the full flag list with `flags_only`.
    pub(crate) fn command_panel_attributes(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        flags_only: bool,
    ) {
        if self.slot(side).is_virtual() {
            cx.shell.report_error(
                "Error",
                "Attributes can be changed on local filesystems only",
            );
            return;
        }
        if let Some(form) = self.attributes_form(cx, side) {
            let dialog = if flags_only {
                f9_tui::file_flags_dialog(form)
            } else {
                f9_tui::attributes_dialog(form)
            };
            cx.shell.dialogs_mut().push(dialog);
        }
    }

    pub(crate) fn accept_file_attributes(
        &mut self,
        cx: &mut Context,
        payload: &DialogPayload,
        values: &[(WidgetId, String)],
        side: PanelSide,
    ) {
        let Some(form) = payload.get::<AttributesForm>() else {
            return;
        };
        let (edit, recurse) = match attribute_edit(form, values) {
            Ok(result) => result,
            Err(error) => {
                cx.shell.report_error("Error", error);
                return;
            }
        };
        if edit.is_empty() {
            return;
        }
        let shared = Arc::new(JobShared::default());
        let paths = form.paths.clone();
        let cancel = shared.cancel.clone();
        let task = Task::spawn_shared("f9-attributes", cancel, shared, move |context| {
            for path in &paths {
                if recurse {
                    context.progress.walk(path, &edit);
                } else {
                    context.progress.apply(path, &edit);
                }
            }
        });
        if !recurse {
            task.wait(cx.waits.task);
        }
        self.attribute_job = Some(AttributeJob {
            id: f9_core::next_task_id(),
            side,
            task,
        });
        self.poll_attribute_job(cx);
    }

    pub(crate) fn cancel_attribute_job(&mut self, task_id: u64) {
        if let Some(job) = self.attribute_job.as_ref()
            && job.id == task_id
        {
            job.task.cancel();
        }
    }

    pub(crate) fn poll_attribute_job(&mut self, cx: &mut Context) {
        let Some(job) = self.attribute_job.as_ref() else {
            return;
        };
        let (id, side) = (job.id, job.side);
        let finished = job.task.is_finished();
        let shared = Arc::clone(job.task.progress());
        let mut progress = shared.progress();
        let shown =
            matches!(cx.shell.overlay(), ActiveOverlay::Status(status) if status.task_id == id);
        if !finished {
            if shown || matches!(cx.shell.overlay(), ActiveOverlay::None) {
                let message = progress.current.display().to_string();
                let view = StatusDialogView::new(id, "Attributes", message);
                cx.shell.set_overlay(ActiveOverlay::Status(view));
            }
            return;
        }
        let denied = std::mem::take(&mut progress.denied);
        let failures = std::mem::take(&mut progress.failures);
        let updated = progress.updated;
        drop(progress);
        self.attribute_job = None;
        if shown {
            cx.shell.set_overlay(ActiveOverlay::None);
        }
        if let Some(first) = failures.first() {
            let count = failures.len();
            cx.shell.report_error(
                "Error",
                format!(
                    "Failed to update attributes on {}: {first}",
                    count_of(count, "item")
                ),
            );
        } else if denied.is_empty() && updated > 0 {
            cx.shell.set_status(format!(
                "Updated attributes on {}",
                count_of(updated, "item")
            ));
        }
        if !denied.is_empty() {
            cx.emit(Event::PermissionDenied(Box::new(
                PendingElevatedOp::SetAttributes { changes: denied },
            )));
        }
        self.refresh_panel(cx, side);
    }
}

/// The change the dialog asks for, and whether it applies to subfolders.
fn attribute_edit(
    form: &AttributesForm,
    values: &[(WidgetId, String)],
) -> Result<(AttributeEdit, bool), String> {
    let value = |id| {
        values
            .iter()
            .find(|(widget, _)| *widget == WidgetId(id))
            .map(|(_, v)| v.as_str())
    };
    // Whether a box was moved to a definite state.
    let change = |id, initial: CheckState| match value(id) {
        Some("Checked") if initial != CheckState::Checked => Some(true),
        Some("Unchecked") if initial != CheckState::Unchecked => Some(false),
        _ => None,
    };
    let typed = value("mode").unwrap_or_default().trim();
    if !typed.is_empty() && u32::from_str_radix(typed, 8).map_or(true, |mode| mode > 0o7777) {
        return Err(format!("Invalid octal mode: {typed}"));
    }
    let mut edit = AttributeEdit::default();
    let ids = [
        "ur", "uw", "ux", "gr", "gw", "gx", "or", "ow", "ox", "suid", "sgid", "sticky",
    ];
    for ((id, bit), initial) in ids.into_iter().zip(MODE_BITS).zip(form.mode) {
        match change(id, initial) {
            Some(true) => edit.set_mode |= bit,
            Some(false) => edit.clear_mode |= bit,
            None => {}
        }
    }
    for (flag, initial) in FILE_FLAGS.iter().zip(form.flags) {
        match change(flag.id, initial) {
            Some(true) => edit.set_flags |= flag.bit,
            Some(false) => edit.clear_flags |= flag.bit,
            None => {}
        }
    }
    edit.uid = value("owner")
        .and_then(|label| form.owner_of(label))
        .filter(|uid| Some(*uid) != form.owner);
    edit.gid = value("group")
        .and_then(|label| form.group_of(label))
        .filter(|gid| Some(*gid) != form.group);
    let time = |id, initial: &str| match value(id) {
        Some(text) if text != initial && !text.trim().is_empty() => parse_time(text)
            .map(Some)
            .ok_or_else(|| format!("Invalid time, use YYYY-MM-DD HH:MM:SS: {text}")),
        _ => Ok(None),
    };
    edit.modified = time("modified", &form.times[0])?;
    edit.created = time("created", &form.times[1])?;
    edit.accessed = time("accessed", &form.times[2])?;
    Ok((edit, value("recurse") == Some("Checked")))
}

#[cfg(test)]
mod tests {
    use super::{format_time, parse_time};

    #[test]
    fn typed_times_round_trip_and_invalid_ones_are_refused() {
        for seconds in [0, 1_700_000_000, 4_102_444_800] {
            assert_eq!(
                parse_time(&format!(" {} ", format_time(seconds))),
                Some(seconds)
            );
        }
        for text in [
            "",
            "2026-13-01 00:00:00",
            "2026-02-30 00:00:00",
            "2026-01-01",
        ] {
            assert_eq!(parse_time(text), None, "{text}");
        }
    }
}
