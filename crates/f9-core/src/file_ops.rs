//! Unified `FileOperations` coordinator in `f9-core`.
//!
//! Enforces capability gating (`CopyCapabilities::combine`, `LinkCapabilities`), confirmation
//! models, and cross-panel transfer orchestration.

use f9_contracts::{
    CopyCapabilities, LinkCapabilities, LinkType, PanelCapabilities, PanelError, PanelResult,
    PanelSession, count_of,
};

/// Dialog option enablement derived strictly from `CopyCapabilities::combine(src, dst)`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyDialogFieldStates {
    pub overwrite_mode_enabled: bool,
    pub multiple_targets_enabled: bool,
    pub access_mode_enabled: bool,
    pub extended_attributes_enabled: bool,
    pub write_through_enabled: bool,
    pub sparse_files_enabled: bool,
    pub copy_on_write_enabled: bool,
    pub symlink_mode_enabled: bool,
    pub filter_enabled: bool,
    pub target_tree_enabled: bool,
}

impl CopyDialogFieldStates {
    /// Computes which Copy/Move dialog controls are interactive vs grayed out.
    #[must_use]
    pub const fn from_panels(source: PanelCapabilities, destination: PanelCapabilities) -> Self {
        let combined = CopyCapabilities::combine(source.copy, destination.copy);
        Self {
            overwrite_mode_enabled: combined.overwrite_mode,
            multiple_targets_enabled: combined.multiple_targets,
            access_mode_enabled: combined.access_mode,
            extended_attributes_enabled: combined.extended_attributes,
            write_through_enabled: combined.write_through,
            sparse_files_enabled: combined.sparse_files,
            copy_on_write_enabled: combined.copy_on_write,
            symlink_mode_enabled: combined.symlink_mode,
            filter_enabled: combined.filter,
            target_tree_enabled: combined.target_tree,
        }
    }
}

/// Prepared Copy or Move confirmation plan ready to populate a `f9-tui` dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyMovePlan {
    pub is_move: bool,
    pub item_names: Vec<String>,
    pub destination_display: String,
    pub field_states: CopyDialogFieldStates,
}

/// Prepared Create Link (`Alt+F6`) confirmation plan gated by [`LinkCapabilities`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPlan {
    pub target: String,
    pub link_name: String,
    pub link_type: LinkType,
    pub allowed_links: LinkCapabilities,
}

/// Prepared Delete confirmation plan (`F8` / `Alt+Del`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletePlan {
    pub item_names: Vec<String>,
    pub use_trash: bool,
    pub secure_wipe: bool,
    pub warning_style: bool,
    pub prompt: String,
}

/// Stateless facade coordinating panel file operations through `f9-contracts` traits.
#[derive(Debug, Default, Clone, Copy)]
pub struct FileOperations;

impl FileOperations {
    /// Validates capabilities and constructs a Copy (`F5`) or Move (`F6`) dialog plan.
    ///
    /// # Errors
    /// Returns [`PanelError::Unsupported`] if either panel forbids the requested direction.
    pub fn prepare_copy_or_move(
        source: &dyn PanelSession,
        destination: &dyn PanelSession,
        item_names: Vec<String>,
        is_move: bool,
    ) -> PanelResult<CopyMovePlan> {
        let src_caps = source.capabilities();
        let dst_caps = destination.capabilities();

        if is_move && !src_caps.can_move_out {
            return Err(PanelError::Unsupported(
                "source panel does not support move out",
            ));
        }
        if !is_move && !src_caps.can_copy_out {
            return Err(PanelError::Unsupported(
                "source panel does not support copy out",
            ));
        }
        if is_move && !dst_caps.can_move_in {
            return Err(PanelError::Unsupported(
                "destination panel does not support move in",
            ));
        }
        if !is_move && !dst_caps.can_copy_in {
            return Err(PanelError::Unsupported(
                "destination panel does not support copy in",
            ));
        }
        if item_names.is_empty() {
            return Err(PanelError::NotFound("no items selected".to_owned()));
        }

        let field_states = CopyDialogFieldStates::from_panels(src_caps, dst_caps);
        Ok(CopyMovePlan {
            is_move,
            item_names,
            destination_display: destination.info().cur_dir,
            field_states,
        })
    }

    /// Validates link capabilities and builds a Create Link (`Alt+F6`) plan.
    ///
    /// # Errors
    /// Returns [`PanelError::Unsupported`] if the panel does not support `link_type`.
    pub fn prepare_link(
        panel: &dyn PanelSession,
        target: impl Into<String>,
        link_name: impl Into<String>,
        link_type: LinkType,
    ) -> PanelResult<LinkPlan> {
        let allowed_links = panel.capabilities().links;
        if !allowed_links.supports(link_type) {
            return Err(PanelError::Unsupported("link type not supported by panel"));
        }
        Ok(LinkPlan {
            target: target.into(),
            link_name: link_name.into(),
            link_type,
            allowed_links,
        })
    }

    /// Builds a confirmation plan for Delete (`F8`) or Wipe (`Alt+Del`).
    ///
    /// # Errors
    /// Returns [`PanelError::Unsupported`] if the panel forbids delete or if `item_names` is empty.
    pub fn prepare_delete(
        panel: &dyn PanelSession,
        item_names: Vec<String>,
        use_trash: bool,
        secure_wipe: bool,
    ) -> PanelResult<DeletePlan> {
        if !panel.capabilities().can_delete {
            return Err(PanelError::Unsupported("panel does not support delete"));
        }
        if item_names.is_empty() {
            return Err(PanelError::NotFound("no items selected".to_owned()));
        }
        let items = count_of(item_names.len(), "item");
        let effective_trash = use_trash && !secure_wipe;
        let prompt = if secure_wipe {
            format!("Securely wipe {items}? This cannot be undone.")
        } else if effective_trash {
            format!("Move {items} to Trash?")
        } else {
            format!("Permanently delete {items}?")
        };
        Ok(DeletePlan {
            item_names,
            use_trash: effective_trash,
            secure_wipe,
            warning_style: !effective_trash,
            prompt,
        })
    }

    /// Validates F9's same-server `NetFS` link policy for cross-panel `Alt+F6` link creation.
    ///
    /// - Local-to-local panels (`real_names == true`) are allowed when `destination` supports `link_type`.
    /// - Remote `NetFS` panels (`server_key().is_some()`) are allowed **only** when both panels
    ///   share the exact same canonical `server_key()` and `destination` supports `link_type`.
    /// - Any mixed or cross-server link (e.g., local <-> remote, SFTP A <-> SFTP B, or Archive)
    ///   is rejected with [`PanelError::Unsupported`].
    pub fn prepare_cross_panel_link(
        source: &dyn PanelSession,
        destination: &dyn PanelSession,
        target: impl Into<String>,
        link_name: impl Into<String>,
        link_type: LinkType,
    ) -> PanelResult<LinkPlan> {
        let src_info = source.info();
        let dst_info = destination.info();
        let src_server = source.server_key();
        let dst_server = destination.server_key();

        let same_domain = match (src_server, dst_server) {
            (Some(a), Some(b)) => a == b,
            (None, None) => src_info.real_names && dst_info.real_names,
            _ => false,
        };
        if !same_domain {
            return Err(PanelError::Unsupported(
                "cross-panel links require the same local filesystem or same NetFS server",
            ));
        }

        Self::prepare_link(destination, target, link_name, link_type)
    }

    /// Validates and executes a cross-panel link creation obeying F9's same-server `NetFS` policy.
    pub fn execute_cross_panel_link(
        source: &dyn PanelSession,
        destination: &dyn PanelSession,
        target: &str,
        link_name: &str,
        link_type: LinkType,
    ) -> PanelResult<()> {
        let plan =
            Self::prepare_cross_panel_link(source, destination, target, link_name, link_type)?;
        destination.create_link(&plan.target, &plan.link_name, plan.link_type)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use f9_contracts::{PanelEntry, PanelInfo, TransferObserver};

    use super::*;

    struct MockPanel {
        caps: PanelCapabilities,
        dir: String,
        real_names: bool,
        server: Option<String>,
    }

    impl PanelSession for MockPanel {
        fn info(&self) -> PanelInfo {
            PanelInfo {
                module_id: "mock",
                display_name: "Mock".to_owned(),
                host_file: None,
                cur_dir: self.dir.clone(),
                format: "mock".to_owned(),
                panel_title: self.dir.clone(),
                add_dots: false,
                use_filter: false,
                use_sort_groups: false,
                use_highlighting: false,
                real_names: self.real_names,
            }
        }

        fn capabilities(&self) -> PanelCapabilities {
            self.caps
        }

        fn list_directory(&self) -> PanelResult<Vec<PanelEntry>> {
            Ok(Vec::new())
        }

        fn set_directory(&mut self, dir: &str) -> PanelResult<()> {
            self.dir = dir.to_owned();
            Ok(())
        }

        fn download(
            &self,
            _names: &[String],
            _dest_dir: &Path,
            _move_items: bool,
            _observer: Option<&dyn TransferObserver>,
        ) -> PanelResult<()> {
            Ok(())
        }

        fn upload(
            &self,
            _src_dir: &Path,
            _names: &[String],
            _move_items: bool,
            _observer: Option<&dyn TransferObserver>,
        ) -> PanelResult<()> {
            Ok(())
        }

        fn create_link(&self, _target: &str, _link_path: &str, _kind: LinkType) -> PanelResult<()> {
            Ok(())
        }

        fn server_key(&self) -> Option<String> {
            self.server.clone()
        }
    }

    #[test]
    fn cross_panel_copy_grays_out_unsupported_capabilities() {
        let local = MockPanel {
            caps: PanelCapabilities {
                can_copy_out: true,
                can_move_out: true,
                can_copy_in: true,
                can_move_in: true,
                can_rename: true,
                can_delete: true,
                can_make_directory: true,
                custom_delete_confirm: false,
                copy: CopyCapabilities::all(),
                links: LinkCapabilities::all_local(),
            },
            dir: "/tmp/local".to_owned(),
            real_names: true,
            server: None,
        };
        let remote_sftp = MockPanel {
            caps: PanelCapabilities {
                can_copy_out: true,
                can_move_out: true,
                can_copy_in: true,
                can_move_in: true,
                can_rename: true,
                can_delete: true,
                can_make_directory: true,
                custom_delete_confirm: false,
                copy: CopyCapabilities {
                    overwrite_mode: true,
                    access_mode: true,
                    ..CopyCapabilities::none()
                },
                links: LinkCapabilities {
                    symlink_relative: true,
                    symlink_absolute: true,
                    hard_link: false,
                    mac_alias: false,
                },
            },
            dir: "sftp://host/srv".to_owned(),
            real_names: false,
            server: Some("sftp://user@host:22".to_owned()),
        };

        let plan = FileOperations::prepare_copy_or_move(
            &local,
            &remote_sftp,
            vec!["file.txt".to_owned()],
            false,
        )
        .expect("plan local -> sftp");

        assert!(plan.field_states.overwrite_mode_enabled);
        assert!(plan.field_states.access_mode_enabled);
        // APFS CoW, xattrs, sparse, and symlinks must be automatically grayed out!
        assert!(!plan.field_states.copy_on_write_enabled);
        assert!(!plan.field_states.extended_attributes_enabled);
        assert!(!plan.field_states.sparse_files_enabled);
        assert!(!plan.field_states.symlink_mode_enabled);

        // MacAlias is forbidden on remote SFTP panel.
        assert!(matches!(
            FileOperations::prepare_link(&remote_sftp, "a", "b", LinkType::MacAlias),
            Err(PanelError::Unsupported(_))
        ));
    }

    #[test]
    fn same_server_netfs_link_policy_rejects_cross_server_links() {
        let sftp_caps = PanelCapabilities {
            can_copy_out: true,
            can_copy_in: true,
            links: LinkCapabilities {
                symlink_relative: true,
                symlink_absolute: true,
                hard_link: false,
                mac_alias: false,
            },
            ..PanelCapabilities::default()
        };
        let sftp_a1 = MockPanel {
            caps: sftp_caps,
            dir: "/srv/a".to_owned(),
            real_names: false,
            server: Some("sftp://alice@host-a:22".to_owned()),
        };
        let sftp_a2 = MockPanel {
            caps: sftp_caps,
            dir: "/srv/b".to_owned(),
            real_names: false,
            server: Some("sftp://alice@host-a:22".to_owned()),
        };
        let sftp_b = MockPanel {
            caps: sftp_caps,
            dir: "/srv/c".to_owned(),
            real_names: false,
            server: Some("sftp://alice@host-b:22".to_owned()),
        };
        let local = MockPanel {
            caps: PanelCapabilities {
                links: LinkCapabilities::all_local(),
                ..PanelCapabilities::default()
            },
            dir: "/tmp".to_owned(),
            real_names: true,
            server: None,
        };

        // Same SFTP server -> symlink permitted
        assert!(
            FileOperations::execute_cross_panel_link(
                &sftp_a1,
                &sftp_a2,
                "/srv/a/file.txt",
                "file.link",
                LinkType::SymlinkRelative
            )
            .is_ok()
        );
        // Different SFTP servers -> rejected
        assert!(matches!(
            FileOperations::prepare_cross_panel_link(
                &sftp_a1,
                &sftp_b,
                "/srv/a/file.txt",
                "file.link",
                LinkType::SymlinkRelative
            ),
            Err(PanelError::Unsupported(_))
        ));
        // Local <-> SFTP -> rejected
        assert!(matches!(
            FileOperations::prepare_cross_panel_link(
                &local,
                &sftp_a1,
                "/tmp/file.txt",
                "file.link",
                LinkType::SymlinkRelative
            ),
            Err(PanelError::Unsupported(_))
        ));
    }
}
