//! Panel commands that open a secondary workspace or act on a selection.

#[allow(
    clippy::wildcard_imports,
    reason = "the panel code uses most of the crate root"
)]
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use f9_contracts::{PanelError, TransferObserver};
use f9_mod_arc::{ArchiveFormat, extract_archive};
use f9_tui::{DialogKind, PanelSide, TreeRow, TuiShell, WidgetId};
use tokio_util::sync::CancellationToken;

use crate::jobs::JobOutcome;
use f9_core::SharedJob;

#[derive(Debug)]
pub(crate) struct FolderBrowser {
    root: PathBuf,
    expanded: BTreeSet<PathBuf>,
    paths: Vec<PathBuf>,
    cached_children: BTreeMap<PathBuf, Vec<PathBuf>>,
}

impl FolderBrowser {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            expanded: BTreeSet::from([root.clone()]),
            root,
            paths: Vec::new(),
            cached_children: BTreeMap::new(),
        }
    }

    fn read_children(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut children: Vec<_> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect();
        children.sort();
        children
    }

    fn append_children(&mut self, dir: &Path, ancestors: &[bool], rows: &mut Vec<TreeRow>) {
        if !self.expanded.contains(dir) {
            return;
        }
        let children = self
            .cached_children
            .entry(dir.to_path_buf())
            .or_insert_with(|| Self::read_children(dir))
            .clone();
        let count = children.len();
        for (index, child) in children.into_iter().enumerate() {
            let last = index + 1 == count;
            let name = child.file_name().unwrap_or_default().to_string_lossy();
            rows.push(TreeRow {
                name: name.into_owned(),
                full_path: child.to_string_lossy().into_owned(),
                depth: ancestors.len() + 1,
                is_last: last,
                ancestor_has_more: ancestors.to_vec(),
            });
            let mut next = ancestors.to_vec();
            next.push(!last);
            self.append_children(&child, &next, rows);
        }
    }

    pub(crate) fn tree_rows(&mut self) -> Vec<TreeRow> {
        let mut rows = vec![TreeRow {
            name: self.root.display().to_string(),
            full_path: self.root.to_string_lossy().into_owned(),
            depth: 0,
            is_last: true,
            ancestor_has_more: Vec::new(),
        }];
        self.append_children(&self.root.clone(), &[], &mut rows);
        rows
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn invalidate(&mut self) {
        self.cached_children.clear();
    }

    pub(crate) fn expand_depth(&mut self, depth: usize, cancel: &CancellationToken) {
        let mut pending = vec![(self.root.clone(), 0)];
        while let Some((path, level)) = pending.pop() {
            if cancel.is_cancelled() {
                return;
            }
            if level < depth {
                let children = Self::read_children(&path);
                if level + 1 < depth {
                    pending.extend(children.iter().cloned().map(|child| (child, level + 1)));
                }
                self.expanded.insert(path.clone());
                self.cached_children.insert(path, children);
            }
        }
    }

    pub(crate) fn reveal(&mut self, path: &Path) {
        for dir in path
            .ancestors()
            .take_while(|dir| dir.starts_with(&self.root))
        {
            self.expanded.insert(dir.to_path_buf());
        }
    }

    pub(crate) fn branch(&mut self, path: &Path, expand: bool) -> PathBuf {
        if expand {
            self.expanded.insert(path.to_path_buf());
        } else if !self.expanded.remove(path)
            && let Some(parent) = path
                .parent()
                .filter(|parent| parent.starts_with(&self.root))
        {
            return parent.to_path_buf();
        }
        path.to_path_buf()
    }

    fn rows(&mut self, focused: &Path) -> (Vec<String>, usize) {
        let rows = self.tree_rows();
        self.paths = rows
            .iter()
            .map(|row| PathBuf::from(&row.full_path))
            .collect();
        let labels = rows
            .into_iter()
            .map(|row| {
                let mut label = String::new();
                for more in row.ancestor_has_more {
                    label.push_str(if more { "│   " } else { "    " });
                }
                if row.depth > 0 {
                    label.push_str(if row.is_last {
                        "└── "
                    } else {
                        "├── "
                    });
                }
                label.push_str(&row.name);
                label
            })
            .collect();
        let selected = self
            .paths
            .iter()
            .position(|path| path == focused)
            .unwrap_or(0);
        (labels, selected)
    }
}

pub(crate) fn input_value(values: &[(WidgetId, String)]) -> Option<&str> {
    values
        .iter()
        .find(|(id, _)| *id == WidgetId("path"))
        .map(|(_, text)| text.as_str())
}

fn quote_shell(value: &str) -> String {
    let mut quoted = String::from("$'");
    for ch in value.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '\'' => quoted.push_str("\\'"),
            ch if ch.is_control() => {
                use std::fmt::Write;
                let _ = write!(quoted, "\\u{:04x}", u32::from(ch));
            }
            ch => quoted.push(ch),
        }
    }
    quoted.push('\'');
    quoted
}

pub(crate) fn apply_shell_line(
    directory: &Path,
    command: &str,
    names: &[String],
) -> Option<String> {
    if names.is_empty() || command.trim().is_empty() {
        return None;
    }
    let arguments = names
        .iter()
        .map(|name| quote_shell(name))
        .collect::<Vec<_>>()
        .join(" ");
    let script = quote_shell(&command.replace("!.!", "\"$1\""));
    let cwd = quote_shell(directory.to_str()?);
    Some(format!(
        "(cd -- {cwd} && for f9_item in {arguments}; do /bin/zsh -c {script} f9 \"$f9_item\"; done)"
    ))
}

impl Panels {
    pub(crate) fn show_folder_browser(&mut self, cx: &mut Context, dir: PathBuf) {
        let focused = dir.clone();
        self.render_folder_browser(cx, FolderBrowser::new(dir), &focused);
    }

    pub(crate) fn render_folder_browser(
        &mut self,
        cx: &mut Context,
        mut browser: FolderBrowser,
        focused: &Path,
    ) {
        let (labels, selected) = browser.rows(focused);
        cx.shell
            .dialogs_mut()
            .push(TuiShell::find_folder_dialog(labels, selected));
        self.folder_browser = Some(browser);
    }

    /// Acts on the folder browser's buttons. Returns the folder that was chosen.
    pub(crate) fn accept_folder_browser(
        &mut self,
        cx: &mut Context,
        action: WidgetId,
        values: &[(WidgetId, String)],
    ) -> Option<(FolderBrowser, PathBuf)> {
        let mut browser = self.folder_browser.take()?;
        let index = values
            .iter()
            .find(|(id, _)| *id == WidgetId("folder_index"))
            .and_then(|(_, value)| value.parse::<usize>().ok())
            .unwrap_or_default();
        let selected = browser.paths.get(index).unwrap_or(&browser.root).clone();
        match action.0 {
            "refresh" => {
                browser.invalidate();
                self.render_folder_browser(cx, browser, &selected);
            }
            "expand" => {
                browser.expanded.insert(selected.clone());
                self.render_folder_browser(cx, browser, &selected);
            }
            "parent" => {
                let focused = if browser.expanded.remove(&selected) {
                    selected
                } else if let Some(parent) = selected.parent() {
                    if selected == browser.root {
                        browser.root = parent.to_path_buf();
                        browser.expanded.insert(browser.root.clone());
                    }
                    parent.to_path_buf()
                } else {
                    selected
                };
                self.render_folder_browser(cx, browser, &focused);
            }
            _ => return Some((browser, selected)),
        }
        None
    }

    /// Shows the chosen folder in the active panel; the browser returns if it cannot.
    pub(crate) fn change_to_browsed(
        &mut self,
        cx: &mut Context,
        browser: FolderBrowser,
        selected: PathBuf,
    ) {
        let side = cx.shell.active_panel();
        let folder = selected.to_string_lossy().into_owned();
        self.change_local_folder_then(cx, side, &folder, move |panels, cx, ok| {
            if !ok {
                panels.render_folder_browser(cx, browser, &selected);
            }
        });
    }

    pub(crate) fn open_new_file_dialog(&mut self, cx: &mut Context, side: PanelSide) {
        if self.slot(side).is_virtual() {
            cx.shell
                .report_error("Error", "New File requires a local file panel");
            return;
        }
        cx.shell.dialogs_mut().push(TuiShell::panel_input_dialog(
            DialogKind::NewFile,
            "New File",
            "File name:",
            "",
            "&Edit",
        ));
    }

    pub(crate) fn archive_targets(&self, cx: &Context, side: PanelSide) -> Vec<PathBuf> {
        let Some(dir) = self
            .slot(side)
            .local_dir()
            .filter(|_| !self.slot(side).is_virtual())
        else {
            return Vec::new();
        };
        cx.shell
            .panel(side)
            .target_names()
            .into_iter()
            .map(|name| dir.join(name))
            .filter(|path| path.is_file() && ArchiveFormat::detect_from_path(path).is_some())
            .collect()
    }

    pub(crate) fn extract_archives(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        destination: &str,
    ) -> Option<PendingJob> {
        if destination.is_empty() {
            return None;
        }
        let dest = self.active_dir_path(cx).join(destination);
        let archives = self.archive_targets(cx, side);
        if archives.is_empty() {
            return None;
        }
        let source = archives[0].display().to_string();
        let shared = SharedJob::new("Extract Archive", source, dest.display().to_string());
        let work = Box::new(move |observer: &SharedJob| {
            for path in &archives {
                if observer.is_cancelled() {
                    return JobOutcome::Failed("Cancelled by user".to_owned());
                }
                observer.on_scan(&path.display().to_string());
                match extract_archive(path, &dest, Some(observer)) {
                    Ok(()) => {}
                    Err(PanelError::Cancelled) => {
                        return JobOutcome::Failed("Cancelled by user".to_owned());
                    }
                    Err(error) => {
                        return JobOutcome::Failed(format!("{}: {error}", path.display()));
                    }
                }
            }
            JobOutcome::Done(archives.len())
        });
        Some(PendingJob { shared, work })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::apply_shell_line;

    #[test]
    fn apply_command_passes_each_name_as_a_literal_argument() {
        let names = vec![
            "a name.txt".to_owned(),
            "quote'$(printf unwanted)\nname".to_owned(),
        ];
        let script = apply_shell_line(Path::new("/tmp"), "printf '%s\\0' !.!", &names).unwrap();
        let output = std::process::Command::new("/bin/zsh")
            .args(["-f", "-c", &script])
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let actual: Vec<_> = stdout.split_terminator('\0').collect();
        assert_eq!(actual, names);
    }
}
