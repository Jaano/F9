//! Delete, permanent delete and secure wipe on the job worker.

use f9_core::{ExistingPolicy, JobReport, Node, TransferOptions, run_delete};
use f9_mod_netfs::NetFsBackend;

use super::jobs::{Elevation, FollowUp, JobOutcome, JobResult};
use super::transfer_route::{End, PanelRoute, local_node, remote_list};
#[allow(
    clippy::wildcard_imports,
    reason = "these handlers use most of the crate root"
)]
use super::*;
use f9_core::SharedJob;

/// Where the items are and how they are removed.
enum DeletePlan {
    Local(PathBuf, DeleteMode),
    Remote(Arc<dyn NetFsBackend>, String),
    Archive(ArchiveSession),
}

impl F9Runtime {
    /// Whether `F8` on this panel moves items to the Trash.
    pub(super) fn deletes_to_trash(&self, side: PanelSide) -> bool {
        !self.panels.slot(side).is_virtual() && self.cx.settings.system.delete_to_trash
    }

    pub(super) fn start_delete(&mut self, kind: DialogKind, targets: Vec<String>, side: PanelSide) {
        let slot = self.panels.slot(side);
        let mode = match kind {
            DialogKind::SecureWipe => DeleteMode::SecureWipe { passes: 3 },
            DialogKind::Delete if self.deletes_to_trash(side) => DeleteMode::Trash,
            _ => DeleteMode::Permanent,
        };
        let title = match kind {
            DialogKind::PermanentlyDelete => "Permanently Delete",
            DialogKind::SecureWipe => "Secure Wipe",
            _ => "Delete",
        };
        let plan = match slot.virtual_panel() {
            None => slot
                .local_dir()
                .map(|dir| DeletePlan::Local(dir.to_path_buf(), mode)),
            Some(VirtualPanel::NetFs(session)) => Some(DeletePlan::Remote(
                session.backend(),
                session.info().cur_dir,
            )),
            Some(VirtualPanel::Archive(session)) => Some(DeletePlan::Archive(session.clone())),
            Some(VirtualPanel::Tasks(_) | VirtualPanel::FindResults(_)) => None,
        };
        let Some(plan) = plan else {
            self.cx
                .shell
                .report_error("Error", "These items cannot be deleted");
            return;
        };
        let elevate = matches!(plan, DeletePlan::Local(..)) && self.cx.settings.system.sudo_enabled;
        let follow_up = FollowUp {
            side,
            targets: targets.clone(),
            elevate: match mode {
                _ if !elevate => Elevation::None,
                DeleteMode::SecureWipe { .. } => Elevation::Wipe,
                _ => Elevation::Delete,
            },
        };
        let mut shared = SharedJob::new(
            title,
            self.cx.shell.panel(side).title.clone(),
            String::new(),
        );
        shared.warning = true;
        let hooks = self.cx.host.fs_hooks();
        self.start_job(shared, move |shared| {
            let mut report = JobReport::default();
            let result = remove_all(&plan, &targets, elevate, hooks, shared, &mut report);
            if result.is_err() {
                report.unfinished.clone_from(&targets);
            }
            report.completed = targets.len().saturating_sub(report.unfinished.len());
            JobOutcome::Report(Box::new(JobResult {
                report,
                error: result.err().map(|error| error.to_string()),
                follow_up,
            }))
        });
    }
}

fn remove_all(
    plan: &DeletePlan,
    names: &[String],
    elevate: bool,
    hooks: Arc<dyn MacNativeFsHooks>,
    shared: &SharedJob,
    report: &mut JobReport,
) -> PanelResult<()> {
    let options = TransferOptions {
        is_move: false,
        existing: ExistingPolicy::Ask,
        confirm_read_only: true,
        filter: None,
        defer_denied: elevate,
    };
    let (mut route, nodes, recurse) = match plan {
        DeletePlan::Local(dir, mode) => {
            let mut route = PanelRoute::new(End::Local, End::Local, CopyOptions::default());
            route.remove = *mode;
            route.hooks = hooks;
            let nodes: Vec<Node> = names
                .iter()
                .map(|name| {
                    local_node(&dir.join(name), false)
                        .ok_or_else(|| PanelError::NotFound(name.clone()))
                })
                .collect::<PanelResult<_>>()?;
            (route, nodes, *mode != DeleteMode::Trash)
        }
        DeletePlan::Remote(backend, dir) => {
            let route = PanelRoute::new(
                End::Remote(Arc::clone(backend)),
                End::Local,
                CopyOptions::default(),
            );
            let listing = remote_list(backend.as_ref(), dir)?;
            let nodes = names
                .iter()
                .map(|name| {
                    listing
                        .iter()
                        .find(|node| node.name == *name)
                        .cloned()
                        .ok_or_else(|| PanelError::NotFound(name.clone()))
                })
                .collect::<PanelResult<_>>()?;
            (route, nodes, true)
        }
        // The archive is rewritten once; cancelling leaves it as it was.
        DeletePlan::Archive(session) => {
            let entries = names
                .iter()
                .map(|name| session.entries_under(name).count().max(1))
                .sum();
            shared.on_total_ready(0, entries);
            shared.on_scan(&session.archive_path().to_string_lossy());
            return match session.delete(names, Some(shared)) {
                Ok(()) => {
                    f9_core::JobMonitor::advance(shared, 0, entries);
                    Ok(())
                }
                Err(PanelError::Cancelled) => {
                    report.cancelled = true;
                    report.unfinished = names.to_vec();
                    Ok(())
                }
                Err(error) => Err(error),
            };
        }
    };
    *report = run_delete(&mut route, &nodes, recurse, options, shared);
    // Finishing the selected folders is only safe when nothing in them was skipped.
    if !report.denied.is_empty() && report.skipped == 0 && !report.cancelled {
        report.denied = nodes
            .into_iter()
            .filter(|node| report.unfinished.contains(&node.name))
            .map(|node| (node, String::new()))
            .collect();
    }
    Ok(())
}
