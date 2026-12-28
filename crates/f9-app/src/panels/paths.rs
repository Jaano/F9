//! What the panels point at.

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

#[allow(
    clippy::unused_self,
    reason = "components are called through their instance"
)]
impl Panels {
    pub(crate) fn panel_dir_string(&self, cx: &Context, side: PanelSide) -> String {
        let slot = self.slot(side);
        if let Some(session) = slot.as_session() {
            session.info().cur_dir
        } else {
            cx.shell.panel(side).title.clone()
        }
    }

    pub(crate) fn join_panel_entry_path(
        &self,
        cx: &Context,
        side: PanelSide,
        entry_name: &str,
    ) -> String {
        let dir = self.panel_dir_string(cx, side);
        if dir == "/" {
            format!("/{entry_name}")
        } else if dir.ends_with('/') {
            format!("{dir}{entry_name}")
        } else {
            format!("{dir}/{entry_name}")
        }
    }

    pub(crate) fn focused_full_path_string(&self, cx: &Context, side: PanelSide) -> Option<String> {
        let entry = cx.shell.panel(side).focused_entry()?;
        if entry.name == ".." {
            return None;
        }
        Some(self.join_panel_entry_path(cx, side, &entry.name))
    }

    pub(crate) fn selected_or_focused_full_path_strings(
        &self,
        cx: &Context,
        side: PanelSide,
    ) -> Vec<String> {
        cx.shell
            .panel(side)
            .target_names()
            .into_iter()
            .map(|name| self.join_panel_entry_path(cx, side, &name))
            .collect()
    }

    pub(crate) fn resolve_mount_root(&self, side: PanelSide) -> String {
        let Some(local_dir) = self.slot(side).local_dir() else {
            return "/".to_owned();
        };
        let mount = self
            .slot(side)
            .mount_point
            .clone()
            .unwrap_or_else(|| "/".to_owned());
        if mount != "/" && local_dir.starts_with(Path::new(&mount)) {
            return mount;
        }
        let mut comps = local_dir.components();
        if matches!(comps.next(), Some(std::path::Component::RootDir)) {
            if let Some(std::path::Component::Normal(first)) = comps.next() {
                if first == "Volumes" {
                    if let Some(std::path::Component::Normal(vol)) = comps.next() {
                        return format!("/Volumes/{}", vol.to_string_lossy());
                    }
                }
            }
        }
        "/".to_owned()
    }

    pub(crate) fn active_dir_path(&self, cx: &Context) -> PathBuf {
        self.slot(cx.shell.active_panel()).local_dir().map_or_else(
            || PathBuf::from(&cx.shell.active_panel_state().title),
            Path::to_path_buf,
        )
    }

    pub(crate) fn opposite_dir_path(&self, cx: &Context) -> PathBuf {
        let opp = cx.shell.active_panel().opposite();
        self.slot(opp).local_dir().map_or_else(
            || PathBuf::from(&cx.shell.panel(opp).title),
            Path::to_path_buf,
        )
    }

    pub(crate) fn selected_or_focused_paths(&self, cx: &Context, side: PanelSide) -> Vec<PathBuf> {
        let Some(local_dir) = self.slot(side).local_dir() else {
            return Vec::new();
        };
        let names = cx.shell.panel(side).target_names();
        names.into_iter().map(|n| local_dir.join(n)).collect()
    }

    pub(crate) fn focused_file_path(&self, cx: &Context, side: PanelSide) -> Option<PathBuf> {
        if self.slot(side).is_virtual() {
            return None;
        }
        let local_dir = self.slot(side).local_dir()?;
        let entry = cx.shell.panel(side).focused_entry()?;
        if entry.is_dir || entry.name == ".." {
            return None;
        }
        Some(local_dir.join(entry.name.as_str()))
    }

    pub(crate) fn focus_panel_entry(&mut self, cx: &mut Context, side: PanelSide, name: &str) {
        let panel = cx.shell.panel_mut(side);
        if let Some(pos) = panel.visible_entries.iter().position(|e| e.name == name) {
            panel.cursor = pos;
        }
    }
}
