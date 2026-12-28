//! Pure domain contracts, capability types, and zero-copy character-grid primitives for F9.
//!
//! This crate intentionally has zero I/O and zero workspace dependencies so that
//! `f9-core`, `f9-tui`, and every statically compiled module crate build in parallel.

#![forbid(unsafe_code)]

pub mod config;
pub mod grid;
pub mod i18n;
pub mod input;
pub mod panel;
pub mod text_edit;
pub mod theme;
pub mod wake;
pub mod workspace;

pub use config::*;
pub use grid::*;
pub use i18n::*;
pub use input::*;
pub use panel::*;
pub use text_edit::TextEdit;
pub use theme::*;
pub use workspace::*;

/// Logical classification of statically compiled-in F9 modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModuleClass {
    Panel,
    FullScreen,
    WorkspaceHelper,
    Action,
    FileOperation,
    BackendService,
}

/// Static metadata declared by every compiled-in F9 module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub class: ModuleClass,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_cell_is_compact_16_bytes() {
        assert_eq!(core::mem::size_of::<TextCell>(), 16);
    }

    #[test]
    fn custom_glyph_range_and_fallback() {
        assert!(CustomGlyph::is_custom_glyph(
            CustomGlyph::OuterTopLeft as u32
        ));
        assert!(!CustomGlyph::is_custom_glyph('A' as u32));
        assert_eq!(
            CustomGlyph::fallback_char(CustomGlyph::OuterTopLeft as u32),
            '╔'
        );
        assert_eq!(
            CustomGlyph::fallback_char(CustomGlyph::CheckboxChecked as u32),
            'x'
        );
        assert_eq!(
            CustomGlyph::fallback_char(CustomGlyph::DropdownArrow as u32),
            '↓'
        );
    }

    #[test]
    fn combine_copy_capabilities_matrix() {
        let all = CopyCapabilities::all();
        let none = CopyCapabilities::none();
        assert_eq!(CopyCapabilities::combine(all, all), all);
        assert_eq!(CopyCapabilities::combine(all, none), none);
        assert_eq!(
            CopyCapabilities::combine(none, all),
            CopyCapabilities {
                target_tree: true,
                ..none
            }
        );

        let src = CopyCapabilities {
            overwrite_mode: true,
            copy_on_write: true,
            sparse_files: true,
            target_tree: false,
            ..none
        };
        let dst = CopyCapabilities {
            overwrite_mode: true,
            copy_on_write: false,
            sparse_files: true,
            target_tree: true,
            ..none
        };
        let combined = CopyCapabilities::combine(src, dst);
        assert!(combined.overwrite_mode);
        assert!(!combined.copy_on_write);
        assert!(combined.sparse_files);
        assert!(combined.target_tree);
    }

    #[test]
    fn link_capabilities_checks_all_types() {
        let none = LinkCapabilities::none();
        assert!(!none.any());
        assert!(!none.supports(LinkType::MacAlias));

        let local = LinkCapabilities::all_local();
        assert!(local.any());
        assert!(local.supports(LinkType::SymlinkRelative));
        assert!(local.supports(LinkType::SymlinkAbsolute));
        assert!(local.supports(LinkType::HardLink));
        assert!(local.supports(LinkType::MacAlias));

        let remote_sftp = LinkCapabilities {
            symlink_relative: true,
            symlink_absolute: true,
            hard_link: false,
            mac_alias: false,
        };
        assert!(remote_sftp.any());
        assert!(remote_sftp.supports(LinkType::SymlinkRelative));
        assert!(!remote_sftp.supports(LinkType::HardLink));
        assert!(!remote_sftp.supports(LinkType::MacAlias));
    }

    #[test]
    fn rgb_color_hex_round_trip() {
        let color = RgbColor::from_hex("#524FFE").expect("valid hex");
        assert_eq!(color, RgbColor::rgb(0x52, 0x4F, 0xFE));
        assert_eq!(color.to_hex(), "#524FFE");
        assert!(RgbColor::from_hex("invalid").is_none());
    }

    #[test]
    fn cell_grid_tracks_dirty_rows() {
        let mut grid = CellGrid::new(80, 25);
        grid.clear_dirty();
        assert!(!grid.is_row_dirty(3));
        grid.put_str(
            0,
            3,
            "F9",
            RgbColor::rgb(255, 255, 255),
            RgbColor::rgb(0, 0, 128),
        );
        assert!(grid.is_row_dirty(3));
        assert!(!grid.is_row_dirty(4));
    }
}
