//! Batch Rename: the dialog's live preview and the job it starts.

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
use f9_core::{Node, RenamePlan, RenameReport, RowStatus, SourcePattern, run_rename};
use f9_mod_netfs::NetFsBackend;
use f9_tui::{PreviewMark, PreviewRow, RenameDialogSpec, batch_rename_dialog};

use crate::PendingElevatedOp;
use crate::events::Event;
use crate::jobs::JobOutcome;
use crate::transfer_route::{End, PanelRoute, local_node, remote_list};
use f9_core::SharedJob;

const HISTORY_LIMIT: usize = 20;

/// Where Batch Rename reads the names already in the folder.
enum NameSource {
    Local(PathBuf),
    Remote(Arc<dyn NetFsBackend>, String),
}

impl NameSource {
    /// Every name in the folder and whether case tells two names apart. Call on a task thread.
    fn existing_names(&self) -> Option<(Vec<String>, bool)> {
        match self {
            Self::Local(dir) => {
                let existing = std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                Some((existing, f9_platform::case_sensitive(dir)))
            }
            Self::Remote(backend, dir) => remote_list(backend.as_ref(), dir)
                .ok()
                .map(|nodes| (nodes.into_iter().map(|node| node.name).collect(), true)),
        }
    }
}

/// What the open dialog renames.
struct RenameState {
    side: PanelSide,
    names: Vec<String>,
    /// Every name in the folder, hidden ones included.
    existing: Vec<String>,
    case_sensitive: bool,
    detected: Option<SourcePattern>,
}

impl RenameState {
    fn pattern(&self, mask: &str) -> Result<SourcePattern, String> {
        match &self.detected {
            Some(detected) if detected.mask() == mask => Ok(detected.clone()),
            _ => SourcePattern::parse(mask, &self.names),
        }
    }

    fn plan(&self, pattern: &Result<SourcePattern, String>, new_mask: &str) -> RenamePlan {
        RenamePlan::build(
            &self.names,
            &self.existing,
            pattern.as_ref().map_err(String::as_str),
            new_mask,
            self.case_sensitive,
        )
    }
}

fn preview_rows(plan: &RenamePlan) -> Vec<PreviewRow> {
    plan.rows
        .iter()
        .map(|row| PreviewRow {
            current: row.original.clone(),
            new: row.proposed.clone(),
            mark: match row.status {
                RowStatus::Ready => PreviewMark::Changed,
                RowStatus::Unchanged => PreviewMark::Kept("Unchanged"),
                RowStatus::Unmatched => PreviewMark::Kept("Unmatched"),
                RowStatus::Invalid(_) => PreviewMark::Problem("Invalid"),
                RowStatus::Duplicate => PreviewMark::Problem("Collision"),
                RowStatus::Exists => PreviewMark::Problem("Exists"),
            },
        })
        .collect()
}

fn text<'a>(values: &'a [(WidgetId, String)], id: &str) -> &'a str {
    values
        .iter()
        .find(|(key, _)| key.0 == id)
        .map_or("", |(_, value)| value.as_str())
}

fn set_label(dialog: &mut f9_tui::Dialog, id: &'static str, value: String) {
    if let Some(widget) = dialog.widget_mut(WidgetId(id))
        && let f9_tui::WidgetKind::Label(label) = &mut widget.kind
    {
        *label = value;
    }
}

/// What accepting Batch Rename leads to.
pub(crate) enum BatchRename {
    /// The single-item dialog for this name was asked for instead.
    Single(String),
    All(Box<PendingJob>),
}

/// The finished job, with what the panel needs.
#[derive(Debug)]
pub(crate) struct RenameOutcome {
    pub report: RenameReport,
    pub side: PanelSide,
    /// The name under the cursor when the dialog closed.
    pub cursor: Option<String>,
}

#[allow(
    clippy::unused_self,
    reason = "components are called through their instance"
)]
impl Panels {
    /// Opens Batch Rename for two or more selected names.
    pub(crate) fn open_batch_rename(&mut self, cx: &mut Context, names: Vec<String>) {
        let side = cx.shell.active_panel();
        let slot = self.slot(side);
        let source = match slot.virtual_panel.as_ref() {
            None => slot
                .local_dir()
                .map(|dir| NameSource::Local(dir.to_path_buf())),
            Some(VirtualPanel::NetFs(session)) if session.capabilities().can_rename => Some(
                NameSource::Remote(session.backend(), session.info().cur_dir),
            ),
            Some(_) => None,
        };
        let Some(source) = source else {
            self.report_unrenamable(cx);
            return;
        };
        let folder = slot.as_session().map(|session| session.info().cur_dir);
        let message = folder.clone().unwrap_or_default();
        self.run_task(
            cx,
            Lane::Change(f9_core::next_task_id()),
            status("Reading Folder", message),
            move |_| source.existing_names(),
            move |panels, cx, listed| {
                let shown = panels.slot(side).as_session().map(|s| s.info().cur_dir);
                if let Some(listed) = listed
                    && shown == folder
                {
                    panels.show_batch_rename(cx, side, names, listed);
                }
            },
        );
    }

    pub(crate) fn report_unrenamable(&mut self, cx: &mut Context) {
        cx.shell
            .report_error("Error", "These items cannot be renamed");
    }

    pub(crate) fn show_batch_rename(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        names: Vec<String>,
        listed: Option<(Vec<String>, bool)>,
    ) {
        let Some((existing, case_sensitive)) = listed else {
            self.report_unrenamable(cx);
            return;
        };
        let detected = SourcePattern::detect(&names);
        let mask = detected
            .as_ref()
            .map_or("{name}", SourcePattern::mask)
            .to_owned();
        let size = cx.shell.screen_size();
        let dialog = batch_rename_dialog(&RenameDialogSpec {
            source_mask: mask.clone(),
            new_mask: mask,
            history: cx.settings.copy.rename_masks.clone(),
            offer_current: detected.is_none(),
            cols: size.0,
            rows: size.1,
        })
        .with_payload(DialogPayload::new(RenameState {
            side,
            names,
            existing,
            case_sensitive,
            detected,
        }));
        cx.shell.dialogs_mut().push(dialog);
        self.refresh_batch_rename(cx);
        cx.shell.render();
    }

    /// Rebuilds the open dialog's preview when a mask has changed.
    pub(crate) fn refresh_batch_rename(&mut self, cx: &mut Context) {
        let Some(dialog) = cx.shell.dialogs_mut().top_mut() else {
            return;
        };
        if dialog.kind != DialogKind::BatchRename {
            return;
        }
        let masks = (
            dialog
                .text_value(WidgetId("source"))
                .unwrap_or("")
                .to_owned(),
            dialog.text_value(WidgetId("mask")).unwrap_or("").to_owned(),
        );
        let payload = dialog.payload.clone();
        let Some(state) = payload.get::<RenameState>() else {
            return;
        };
        let current = dialog.widget(WidgetId("preview")).is_some_and(|widget| {
            matches!(&widget.kind, f9_tui::WidgetKind::Table(table) if table.source.as_ref() == Some(&masks))
        });
        if current {
            return;
        }
        let pattern = state.pattern(&masks.0);
        let plan = state.plan(&pattern, &masks.1);
        set_label(
            dialog,
            "guide",
            pattern
                .as_ref()
                .map_or_else(|_| String::new(), SourcePattern::guide),
        );
        set_label(dialog, "summary", plan.summary());
        if let Some(widget) = dialog.widget_mut(WidgetId("preview"))
            && let f9_tui::WidgetKind::Table(table) = &mut widget.kind
        {
            table.rows = preview_rows(&plan);
            table.problem = plan.problem();
            table.source = Some(masks);
        }
        if let Some(widget) = dialog.widget_mut(WidgetId("ok"))
            && let f9_tui::WidgetKind::Button(button) = &mut widget.kind
        {
            button.disabled = !plan.can_rename();
        }
        cx.shell.render();
        cx.sync_dirty_cache();
    }

    pub(crate) fn accept_batch_rename(
        &mut self,
        cx: &mut Context,
        accepted: WidgetId,
        values: &[(WidgetId, String)],
        payload: &DialogPayload,
    ) -> Option<BatchRename> {
        let state = payload.get::<RenameState>()?;
        let side = state.side;
        let cursor = cx
            .shell
            .panel(side)
            .focused_entry()
            .map(|entry| entry.name.to_string());
        if accepted.0 == "current" {
            return cursor.filter(|name| name != "..").map(BatchRename::Single);
        }
        let new_mask = text(values, "mask");
        let pattern = state.pattern(text(values, "source"));
        let plan = state.plan(&pattern, new_mask);
        if !plan.can_rename() {
            return None;
        }
        let history = &mut cx.settings.copy.rename_masks;
        history.retain(|mask| mask != new_mask);
        history.insert(0, new_mask.to_owned());
        history.truncate(HISTORY_LIMIT);
        let _ = cx.config_store.save_settings(&cx.settings);
        self.start_rename(cx, state, &plan, cursor)
            .map(|job| BatchRename::All(Box::new(job)))
    }

    fn start_rename(
        &mut self,
        cx: &mut Context,
        state: &RenameState,
        plan: &RenamePlan,
        cursor: Option<String>,
    ) -> Option<PendingJob> {
        let side = state.side;
        let slot = self.slot(side);
        let renames: Vec<(String, String)> = plan
            .rows
            .iter()
            .filter(|row| row.is_change())
            .map(|row| (row.original.clone(), row.proposed.clone()))
            .collect();
        let (backend, folder) =
            if let Some(VirtualPanel::NetFs(session)) = slot.virtual_panel.as_ref() {
                (Some(session.backend()), session.info().cur_dir)
            } else {
                let dir = slot.local_dir()?;
                (None, dir.to_string_lossy().into_owned())
            };
        let elevate = backend.is_none() && cx.settings.system.sudo_enabled;
        let case_sensitive = state.case_sensitive;
        let shared = SharedJob::new("Rename", cx.shell.panel(side).title.clone(), String::new());
        let work = Box::new(move |shared: &SharedJob| {
            let nodes: PanelResult<Vec<(Node, String)>> = match &backend {
                None => renames
                    .into_iter()
                    .map(|(old, new)| {
                        local_node(&Path::new(&folder).join(&old), false)
                            .map(|node| (node, new))
                            .ok_or(PanelError::NotFound(old))
                    })
                    .collect(),
                Some(backend) => remote_list(backend.as_ref(), &folder).and_then(|listing| {
                    renames
                        .into_iter()
                        .map(|(old, new)| {
                            listing
                                .iter()
                                .find(|node| node.name == old)
                                .map(|node| (node.clone(), new))
                                .ok_or(PanelError::NotFound(old))
                        })
                        .collect()
                }),
            };
            let nodes = match nodes {
                Ok(nodes) => nodes,
                Err(error) => return JobOutcome::Failed(error.to_string()),
            };
            let end = backend.map_or(End::Local, End::Remote);
            let mut route = PanelRoute::new(end.clone(), end, CopyOptions::default());
            let report = run_rename(&mut route, &folder, nodes, case_sensitive, elevate, shared);
            JobOutcome::Renamed(Box::new(RenameOutcome {
                report,
                side,
                cursor,
            }))
        });
        Some(PendingJob { shared, work })
    }

    /// Moves the selection and cursor to the new names and reports what went wrong.
    pub(crate) fn finish_rename(&mut self, cx: &mut Context, outcome: RenameOutcome) {
        let RenameOutcome {
            report,
            side,
            cursor,
        } = outcome;
        let new_name = |old: &str| {
            report
                .renamed
                .iter()
                .find(|(from, _)| from == old)
                .map(|(_, to)| to.as_str())
        };
        let selected: Vec<&str> = report
            .renamed
            .iter()
            .map(|(_, to)| to.as_str())
            .chain(report.unfinished.iter().map(String::as_str))
            .collect();
        let panel = cx.shell.panel_mut(side);
        panel.select_where(|_| true, false);
        panel.select_where(|entry| selected.contains(&entry.name.as_str()), true);
        if let Some(name) = cursor.as_deref() {
            self.focus_panel_entry(cx, side, new_name(name).unwrap_or(name));
        }
        if !report.failures.is_empty() {
            let lines: Vec<String> = report
                .failures
                .iter()
                .map(|failure| {
                    format!(
                        "{} → {}: {} (now {})",
                        failure.original, failure.intended, failure.error, failure.current
                    )
                })
                .collect();
            cx.shell.report_error("Rename", lines.join("\n"));
        } else if report.cancelled {
            cx.shell.set_status("Rename: cancelled");
        } else {
            let skipped = match report.skipped {
                0 => String::new(),
                count => format!(", {count} skipped"),
            };
            cx.shell.set_status(format!(
                "Rename: completed ({}{skipped})",
                count_of(report.renamed.len(), "item")
            ));
        }
        if !report.denied.is_empty() {
            cx.emit(Event::PermissionDenied(Box::new(
                PendingElevatedOp::Rename {
                    steps: report
                        .denied
                        .iter()
                        .map(|step| {
                            (
                                PathBuf::from(&step.from),
                                PathBuf::from(&step.to),
                                step.replace,
                            )
                        })
                        .collect(),
                },
            )));
        }
    }
}
