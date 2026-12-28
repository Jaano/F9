//! Quick View of the entry under the cursor.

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

impl Panels {
    /// Previews the focused file of a remote or archive panel from a temporary copy.
    fn quick_view_fetched(
        &mut self,
        cx: &mut Context,
        side: PanelSide,
        previous: Option<&QuickViewKey>,
    ) {
        let Some(entry) = cx
            .shell
            .panel(side)
            .focused_entry()
            .filter(|entry| !entry.is_dir && entry.name != ".." && entry.size <= 1024 * 1024)
        else {
            return;
        };
        let name = entry.name.to_string();
        let key = QuickViewKey {
            side,
            path: self.join_panel_entry_path(cx, side, &name),
            size: entry.size,
            mtime_sec: entry.mtime_sec,
        };
        self.quick_view_key = Some(key.clone());
        if previous == Some(&key) {
            return;
        }
        let Some(handle) = self.slot(side).fork() else {
            return;
        };
        let wanted = name.clone();
        self.run_task_waiting(
            cx,
            cx.task_grace.min(PASSIVE_GRACE),
            Lane::QuickView,
            None,
            move |context| {
                let staging = Staging::new().ok()?;
                let observer = StopWhenCancelled(context.cancel.clone());
                handle
                    .session()
                    .download(&[wanted], &staging.0, false, Some(&observer))
                    .ok()?;
                Some(staging)
            },
            move |panels, cx, staging| {
                let opposite = side.opposite();
                if panels.quick_view_key.as_ref() != Some(&key)
                    || cx.shell.panel(opposite).view_mode != PanelViewMode::QuickView
                {
                    return;
                }
                let Some(staging) = staging.flatten() else {
                    return;
                };
                let (view, document) = build_quick_view_state(
                    &staging.0.join(&name),
                    &name,
                    cx.shell.syntax_palette(),
                );
                let panel = cx.shell.panel_mut(opposite);
                panel.quick_view = view;
                panel.quick_view_doc = document;
                cx.shell.render();
                cx.sync_dirty_cache();
            },
        );
    }

    pub(crate) fn update_quick_view_for_opposite(&mut self, cx: &mut Context) {
        self.sync_info_panels(cx);
        let previous = self.quick_view_key.take();
        let active = cx.shell.active_panel();
        let opposite = active.opposite();
        if cx.shell.panel(opposite).view_mode != PanelViewMode::QuickView {
            self.quick_view_folder(cx, None);
            return;
        }
        let Some((entry_name, is_dir)) = cx
            .shell
            .active_panel_state()
            .focused_entry()
            .map(|e| (e.name.to_string(), e.is_dir))
        else {
            self.quick_view_folder(cx, None);
            return;
        };
        if is_dir {
            self.quick_view_folder(cx, Some((active, entry_name)));
            return;
        }
        self.quick_view_folder(cx, None);
        if let Some(VirtualPanel::Tasks(session)) = &self.slot(active).virtual_panel
            && let Some(report) = session.report_for_entry(&entry_name)
        {
            let mut doc = DocumentViewState::new(entry_name.clone(), DocumentMode::Viewer);
            doc.syntax_palette = cx.shell.syntax_palette();
            doc.set_text(&report);
            let opp_panel = cx.shell.panel_mut(opposite);
            opp_panel.quick_view = QuickViewContent {
                is_folder: false,
                file_name: entry_name,
                total_bytes: report.len() as u64,
                is_binary: false,
                lines: report.lines().map(str::to_owned).collect(),
            };
            opp_panel.quick_view_doc = Some(doc);
            return;
        }
        if self.slot(active).is_virtual() {
            self.quick_view_fetched(cx, active, previous.as_ref());
            return;
        }
        let Some(local_dir) = self.slot(active).local_dir() else {
            return;
        };
        let full_path = local_dir.join(&entry_name);
        let (qv, qv_doc) =
            build_quick_view_state(&full_path, &entry_name, cx.shell.syntax_palette());
        let opp_panel = cx.shell.panel_mut(opposite);
        opp_panel.quick_view = qv;
        opp_panel.quick_view_doc = qv_doc;
    }
}
