//! macOS POSIX/APFS primitives, `libproc` inspection, and exclusive F9 profile paths.

pub mod apfs;
pub mod attributes;
pub mod codepage;
pub mod paths;
pub mod peer;
pub mod proc;
pub mod system;

use f9_contracts::{ModuleClass, ModuleDescriptor};

pub use apfs::{
    PosixStat, UF_HIDDEN_FLAG, UF_IMMUTABLE_FLAG, VolumeInfo, case_sensitive, clonefile_path,
    copy_metadata, get_bsd_flags, get_xattr, list_mounted_volumes, list_xattrs, lstat_meta,
    remove_xattr, rename_exclusive, same_filesystem, set_bsd_flags, set_mode_and_flags, set_xattr,
    stat_volume,
};
pub use attributes::{AttributeEdit, list_groups, list_users};
pub use codepage::{codepage_table, user_locale};
pub use paths::F9ProfilePaths;
pub use peer::{Peer, ProcessId, own_process, signing_team};
pub use proc::{
    Descriptors, ProcessInfo, ProcessSchedule, TaskInfo, arguments_and_environment,
    inspect_process, list_pids, open_descriptors, process_exists, process_schedule,
    terminate_process, user_name, working_directory,
};
pub use system::{MemoryStatus, host_name, memory_status};

pub const fn descriptor() -> ModuleDescriptor {
    ModuleDescriptor {
        id: "platform",
        class: ModuleClass::BackendService,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("f9-platform-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn profile_paths_use_exclusive_f9_dirs() {
        let paths = F9ProfilePaths::resolve_from(
            Path::new("/Users/test/.config"),
            Path::new("/Users/test/.cache"),
            None,
        );
        let expected = if cfg!(debug_assertions) {
            "f9-debug"
        } else {
            "f9"
        };
        assert_eq!(
            paths.config_dir,
            PathBuf::from("/Users/test/.config").join(expected)
        );
        assert_eq!(
            paths.cache_dir,
            PathBuf::from("/Users/test/.cache").join(expected)
        );

        let custom = F9ProfilePaths::resolve_from(
            Path::new("/Users/test/.config"),
            Path::new("/Users/test/.cache"),
            Some("/tmp/custom-f9"),
        );
        assert_eq!(custom.config_dir, PathBuf::from("/tmp/custom-f9/config"));
    }

    #[test]
    fn apfs_clonefile_xattr_bsd_flags_and_exclusive_rename() {
        let dir = unique_tmp_dir("apfs");
        let src = dir.join("source.txt");
        let cloned = dir.join("cloned.txt");
        let renamed = dir.join("renamed.txt");

        fs::write(&src, b"Hello APFS CoW from F9 Rust").expect("write src");

        // Extended attribute round-trip
        set_xattr(&src, "space.rosin.f9.test", b"xattr-ok").expect("set_xattr");
        let names = list_xattrs(&src).expect("list_xattrs");
        assert!(names.iter().any(|n| n == "space.rosin.f9.test"));
        let val = get_xattr(&src, "space.rosin.f9.test").expect("get_xattr");
        assert_eq!(val, b"xattr-ok");

        // BSD UF_HIDDEN flag round-trip
        let orig_flags = get_bsd_flags(&src).expect("get_bsd_flags");
        set_bsd_flags(&src, orig_flags | libc::UF_HIDDEN).expect("set UF_HIDDEN");
        assert_ne!(
            get_bsd_flags(&src).expect("read UF_HIDDEN") & libc::UF_HIDDEN,
            0
        );
        set_bsd_flags(&src, orig_flags).expect("restore flags");

        // APFS clonefile (CoW copy preserving content & xattrs)
        clonefile_path(&src, &cloned).expect("clonefile_path on APFS");
        assert_eq!(
            fs::read(&cloned).expect("read cloned"),
            b"Hello APFS CoW from F9 Rust"
        );
        assert_eq!(
            get_xattr(&cloned, "space.rosin.f9.test").expect("cloned xattr"),
            b"xattr-ok"
        );

        // Remove xattr
        remove_xattr(&src, "space.rosin.f9.test").expect("remove_xattr");
        assert!(get_xattr(&src, "space.rosin.f9.test").is_err());

        // Atomic no-overwrite rename_exclusive
        let collision = rename_exclusive(&src, &cloned);
        assert!(collision.is_err());
        rename_exclusive(&src, &renamed).expect("rename_exclusive");
        assert!(!src.exists());
        assert!(renamed.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn libproc_lists_and_inspects_current_process() {
        let my_pid = i32::try_from(std::process::id()).expect("pid fits i32");
        let mut everyone = vec![0_i32; 65_536];
        // SAFETY: `everyone` has room for 65536 PIDs.
        let count = unsafe { libc::proc_listallpids(everyone.as_mut_ptr().cast(), 65_536 * 4) };
        everyone.truncate(usize::try_from(count).expect("count"));
        let pids = list_pids().expect("list_pids");
        assert!(pids.contains(&my_pid));
        // A process seen both before and after `list_pids` was running while it listed.
        let after = list_pids().expect("list_pids");
        let missed: Vec<_> = everyone
            .iter()
            .filter(|&&pid| pid > 0 && after.contains(&pid) && !pids.contains(&pid))
            .collect();
        assert!(missed.is_empty(), "missed {missed:?}");

        let info = inspect_process(my_pid).expect("inspect_process");
        assert_eq!(info.pid, my_pid);
        assert!(info.task.expect("own task info").rss_bytes > 0);
        assert!(info.executable_path.is_some());
        assert_eq!(own_process().expect("own audit token").pid, my_pid);
        assert!(working_directory(my_pid).is_some());
        assert!(process_schedule(my_pid).expect("schedule").start_sec > 0);
        let (arguments, environment) = arguments_and_environment(my_pid).expect("own command line");
        assert!(!arguments.is_empty() && !environment.is_empty());

        // launchd belongs to root and still has a name.
        assert_eq!(inspect_process(1).expect("launchd").name, "launchd");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
        let address = listener.local_addr().expect("address");
        let open = std::env::temp_dir().join(format!("f9-fd-test-{}", std::process::id()));
        let file = fs::File::create(&open).expect("create");
        let descriptors = open_descriptors(my_pid).expect("descriptors");
        let listening = format!("TCP4  {address} -> 0.0.0.0:0  [LISTEN]");
        assert!(
            descriptors
                .sockets
                .iter()
                .any(|line| line.ends_with(&listening)),
            "{:?}",
            descriptors.sockets
        );
        let name = open
            .file_name()
            .and_then(|name| name.to_str())
            .expect("name");
        assert!(descriptors.files.iter().any(|line| line.ends_with(name)));
        drop(file);
        let _ = fs::remove_file(&open);
    }

    use std::path::Path;
}
