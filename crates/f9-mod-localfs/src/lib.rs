//! Statically compiled local filesystem panel and APFS/POSIX transfer module.

#![forbid(unsafe_code)]

pub mod ops;
pub mod session;
pub mod transfer;
pub mod watcher;

use f9_contracts::{
    CopyCapabilities, LinkCapabilities, ModuleClass, ModuleDescriptor, PanelCapabilities,
};

pub use ops::{
    DefaultMacHooks, DeleteMode, MacNativeFsHooks, atomic_rename, compute_relative_path,
    create_link, delete_entry, make_directory,
};
pub use session::LocalFsSession;
pub use transfer::{
    CopyOptions, CopyStats, MAX_BUFFER_BYTES, MIN_BUFFER_BYTES, OverwritePolicy, SymlinkCopyMode,
    adaptive_buffer_size, append_file, copy_entry, copy_metadata, execute_elevated, move_entry,
};
pub use watcher::DirectoryWatcher;

pub const fn descriptor() -> ModuleDescriptor {
    let _ = f9_platform::descriptor();
    ModuleDescriptor {
        id: "local-filesystem",
        class: ModuleClass::FileOperation,
    }
}

pub const fn capabilities() -> PanelCapabilities {
    PanelCapabilities {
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
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::Duration;

    use f9_contracts::{LinkType, PanelError, PanelSession};
    use f9_platform::{UF_HIDDEN_FLAG, get_bsd_flags, get_xattr, set_bsd_flags, set_xattr};
    use f9_sudo_helper::{Client, SudoClient, SudoRequest, own_process, serve_stream};

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("f9-localfs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir tmp");
        dir
    }

    #[test]
    fn apfs_copy_preserves_xattrs_bsd_flags_and_uses_clonefile() {
        let root = temp_dir("apfs-copy");
        let src = root.join("orig.bin");
        let dst_cow = root.join("cow.bin");
        let dst_buf = root.join("buffered.bin");

        fs::write(&src, b"APFS clonefile payload 1234567890").expect("write src");
        set_xattr(&src, "space.rosin.f9.meta", b"preserved").expect("set xattr");
        let orig_flags = get_bsd_flags(&src).expect("get flags");
        set_bsd_flags(&src, orig_flags | UF_HIDDEN_FLAG).expect("set UF_HIDDEN");

        // 1. APFS clonefile fast path
        let cow_stats = copy_entry(&src, &dst_cow, CopyOptions::default(), None).expect("cow copy");
        assert_eq!(cow_stats.used_clonefile, 1);
        assert_eq!(
            fs::read(&dst_cow).expect("read cow"),
            fs::read(&src).expect("read src")
        );
        assert_eq!(
            get_xattr(&dst_cow, "space.rosin.f9.meta").expect("cow xattr"),
            b"preserved"
        );
        assert_ne!(
            get_bsd_flags(&dst_cow).expect("cow flags") & UF_HIDDEN_FLAG,
            0
        );

        // 2. Buffered sparse copy path (clonefile disabled)
        let buf_opts = CopyOptions {
            use_apfs_clonefile: false,
            ..CopyOptions::default()
        };
        let buf_stats = copy_entry(&src, &dst_buf, buf_opts, None).expect("buffered copy");
        assert_eq!(buf_stats.used_clonefile, 0);
        assert_eq!(
            get_xattr(&dst_buf, "space.rosin.f9.meta").expect("buf xattr"),
            b"preserved"
        );
        assert_ne!(
            get_bsd_flags(&dst_buf).expect("buf flags") & UF_HIDDEN_FLAG,
            0
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sparse_copy_skips_zero_blocks_and_preserves_length() {
        let root = temp_dir("sparse");
        let src = root.join("zeros.bin");
        let dst = root.join("zeros_copy.bin");

        // 192 KiB of zeroes + 4 trailing non-zero bytes
        let mut data = vec![0_u8; 192 * 1024];
        data.extend_from_slice(b"TAIL");
        fs::write(&src, &data).expect("write sparse src");

        let opts = CopyOptions {
            use_apfs_clonefile: false,
            sparse_files: true,
            ..CopyOptions::default()
        };
        let stats = copy_entry(&src, &dst, opts, None).expect("sparse copy");
        assert!(stats.sparse_holes_skipped >= 1);
        assert_eq!(fs::read(&dst).expect("read dst"), data);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_links_wipe_attributes_and_session_enumeration() {
        let root = temp_dir("ops");
        let session = LocalFsSession::open(root.clone()).expect("open session");

        session.make_directory("sub").expect("mkdir");
        let file_a = root.join("a.txt");
        fs::write(&file_a, b"secret-content-to-wipe").expect("write a");

        // Atomic rename (collision fails)
        fs::write(root.join("existing.txt"), b"x").expect("write existing");
        assert!(matches!(
            session.rename("a.txt", "existing.txt"),
            Err(PanelError::AlreadyExists(_))
        ));
        session.rename("a.txt", "b.txt").expect("atomic rename");
        assert!(root.join("b.txt").exists());

        // Relative symlink, absolute symlink, hard link, mac alias hook
        session
            .create_link("b.txt", "sub/rel_link", LinkType::SymlinkRelative)
            .expect("rel symlink");
        assert_eq!(
            fs::read_link(root.join("sub/rel_link")).expect("read rel link"),
            PathBuf::from("../b.txt")
        );
        session
            .create_link("b.txt", "hard_b.txt", LinkType::HardLink)
            .expect("hard link");
        assert_eq!(
            fs::read(root.join("hard_b.txt")).expect("read hard link"),
            b"secret-content-to-wipe"
        );

        // Attributes + BSD flags
        f9_platform::set_mode_and_flags(&root.join("b.txt"), Some(0o640), Some(UF_HIDDEN_FLAG))
            .expect("set attrs");
        let entries = session.list_directory().expect("list dir");
        let b_entry = entries
            .iter()
            .find(|e| e.name == "b.txt")
            .expect("find b.txt");
        assert!(b_entry.is_hidden);
        assert_eq!(b_entry.mode & 0o777, 0o640);

        // Secure wipe
        delete_entry(
            &root.join("b.txt"),
            DeleteMode::SecureWipe { passes: 2 },
            &DefaultMacHooks,
        )
        .expect("wipe b.txt");
        assert!(!root.join("b.txt").exists());

        // Directory watcher detects filesystem change
        let watcher = DirectoryWatcher::watch(&root).expect("watch root");
        fs::write(root.join("trigger.txt"), b"1").expect("trigger");
        let mut saw_event = false;
        for _ in 0..20 {
            if watcher.take_dirty() {
                saw_event = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(saw_event, "FSEvents watcher should observe file creation");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn elevated_mkdir_rename_and_delete_route_through_f9_sudo_helper() {
        let root = temp_dir("sudo-route");
        let dir_a = root.join("root-owned-sim");
        let dir_b = root.join("root-owned-renamed");

        // SAFETY: `geteuid()` is safe and side-effect free.
        let uid = {
            let entries = fs::metadata(&root).expect("stat root");
            let _ = entries;
            // Read current UID via lstat_meta on a temp path we own.
            f9_platform::lstat_meta(&root).expect("lstat root").uid
        };

        let (mut server_stream, client_stream) = UnixStream::pair().expect("unix pair");
        let me = Client::new(uid, own_process().expect("own audit token"));
        let server = thread::spawn(move || serve_stream(&mut server_stream, &me));
        let mut client = SudoClient::from_stream(client_stream);

        execute_elevated(
            &mut client,
            &SudoRequest::Mkdir {
                path: dir_a.clone(),
                mode: 0o755,
            },
        )
        .expect("elevated mkdir");
        assert!(dir_a.is_dir());

        execute_elevated(
            &mut client,
            &SudoRequest::Rename {
                src: dir_a.clone(),
                dst: dir_b.clone(),
            },
        )
        .expect("elevated rename");
        assert!(dir_b.is_dir());

        fs::write(dir_b.join("plain.txt"), b"data").unwrap();
        fs::write(dir_b.join(".hidden"), b"").unwrap();
        fs::create_dir(dir_b.join("sub")).unwrap();
        std::os::unix::fs::symlink("sub", dir_b.join("link")).unwrap();
        let session = LocalFsSession::open(dir_b.clone()).unwrap();
        let mut plain = session.list_directory().unwrap();
        let mut elevated = session.list_directory_elevated(&mut client).unwrap();
        plain.sort_by(|a, b| a.name.cmp(&b.name));
        elevated.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(elevated.len(), 5);
        assert_eq!(elevated, plain);
        assert!(!session.needs_elevation());
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&dir_b, fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(session.needs_elevation(), uid != 0);
            fs::set_permissions(&dir_b, fs::Permissions::from_mode(0o755)).unwrap();
        }

        for name in ["plain.txt", ".hidden", "link"] {
            let path = dir_b.join(name);
            execute_elevated(&mut client, &SudoRequest::RemoveFile { path }).expect("elevated rm");
        }
        assert!(!dir_b.join("plain.txt").exists());

        execute_elevated(&mut client, &SudoRequest::Shutdown).expect("shutdown helper");
        assert!(server.join().expect("server thread").expect("server ok"));
        assert_eq!(adaptive_buffer_size(10_000), MIN_BUFFER_BYTES);
        assert_eq!(adaptive_buffer_size(500 * 1024 * 1024), MAX_BUFFER_BYTES);
        assert_eq!(
            compute_relative_path(Path::new("/a/b/c"), Path::new("/a/d/file.txt")),
            PathBuf::from("../../d/file.txt")
        );

        let _ = fs::remove_dir_all(&root);
    }
}
