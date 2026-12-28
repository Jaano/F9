//! Statically compiled pure-Rust archive panel module (`f9-mod-arc`).
//!
//! Implements ADR-0003 (`ArchiveCodec` trait) across `.zip`, `.tar`, `.tar.gz`, `.tar.zst`,
//! and `.7z` with zip-slip path sanitization, streaming cancellation, atomic rewrites, and
//! `PanelSession` virtual browsing.

#![forbid(unsafe_code)]

pub mod codec;
pub mod session;
pub mod sevenz_codec;
pub mod tar_codec;
pub mod zip_codec;

use f9_contracts::{ModuleClass, ModuleDescriptor};

pub use codec::{
    ArchiveCodec, ArchiveEntryMeta, ArchiveFormat, MAX_EXTRACTED_ENTRY_BYTES, sanitize_archive_path,
};
pub use session::{ArchiveSession, codec_for_format, create_archive, extract_archive};
pub use sevenz_codec::SevenZCodec;
pub use tar_codec::TarCodec;
pub use zip_codec::ZipCodec;

pub const fn descriptor() -> ModuleDescriptor {
    ModuleDescriptor {
        id: "archive",
        class: ModuleClass::Panel,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use f9_contracts::PanelSession;

    use super::*;

    fn verify_format_round_trip(format: ArchiveFormat, ext: &str) {
        let base = std::env::temp_dir().join(format!("f9-arc-{ext}-{}", std::process::id()));
        let src_dir = base.join("src");
        let add_dir = base.join("add");
        let out_dir = base.join("out");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(src_dir.join("sub")).expect("mkdir src/sub");
        fs::create_dir_all(&add_dir).expect("mkdir add");

        fs::write(src_dir.join("hello.txt"), b"hello archive world").expect("write hello");
        fs::write(
            src_dir.join("sub/nested.rs"),
            b"pub fn answer() -> u32 { 42 }\n",
        )
        .expect("write nested");
        fs::write(add_dir.join("extra.txt"), b"added later").expect("write extra");

        let archive_path = PathBuf::from(&base).join(format!("bundle.{ext}"));
        create_archive(
            &archive_path,
            format,
            &src_dir,
            &["hello.txt".to_owned(), "sub".to_owned()],
            None,
        )
        .expect("create archive");

        // 1. Browse root and nested virtual directory
        let mut session = ArchiveSession::open(&archive_path).expect("open archive");
        let root_entries = session.list_directory().expect("list root");
        assert!(
            root_entries
                .iter()
                .any(|e| e.name == "hello.txt" && !e.is_dir)
        );
        assert!(root_entries.iter().any(|e| e.name == "sub" && e.is_dir));

        session.set_directory("sub").expect("cd sub");
        let sub_entries = session.list_directory().expect("list sub");
        assert!(sub_entries.iter().any(|e| e.name == "nested.rs"));
        session.set_directory("..").expect("cd ..");

        // 2. Upload (add) extra.txt into archive and verify
        session
            .upload(&add_dir, &["extra.txt".to_owned()], false, None)
            .expect("upload extra.txt");
        session.reload().expect("reload after upload");
        assert!(
            session
                .list_directory()
                .expect("list after upload")
                .iter()
                .any(|e| e.name == "extra.txt")
        );

        // 3. Extract (Shift+F3) and verify byte-exact contents
        extract_archive(&archive_path, &out_dir, None).expect("extract_archive");
        assert_eq!(
            fs::read(out_dir.join("hello.txt")).expect("read hello"),
            b"hello archive world"
        );
        assert_eq!(
            fs::read(out_dir.join("sub/nested.rs")).expect("read nested"),
            b"pub fn answer() -> u32 { 42 }\n"
        );
        assert_eq!(
            fs::read(out_dir.join("extra.txt")).expect("read extra"),
            b"added later"
        );

        // 4. Delete hello.txt from archive and verify removal
        session
            .delete(&["hello.txt".to_owned()], None)
            .expect("delete hello.txt");
        session.reload().expect("reload after delete");
        assert!(
            !session
                .list_directory()
                .expect("list after delete")
                .iter()
                .any(|e| e.name == "hello.txt")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn zip_tar_gz_tar_zst_and_7z_all_pass_browse_create_extract_add_delete() {
        verify_format_round_trip(ArchiveFormat::Zip, "zip");
        verify_format_round_trip(ArchiveFormat::TarGz, "tar.gz");
        verify_format_round_trip(ArchiveFormat::TarZst, "tar.zst");
        verify_format_round_trip(ArchiveFormat::SevenZ, "7z");
    }

    #[test]
    fn sanitize_archive_path_blocks_zip_slip_traversal() {
        assert_eq!(sanitize_archive_path("../etc/passwd"), None);
        assert_eq!(sanitize_archive_path("/etc/passwd"), None);
        assert_eq!(sanitize_archive_path("a/../../escape"), None);
        assert_eq!(
            sanitize_archive_path("ok\\sub/file.txt"),
            Some("ok/sub/file.txt".to_owned())
        );
    }
}
