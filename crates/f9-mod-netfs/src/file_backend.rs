//! `file://` `NetFS` backend operating over local paths behind the `NetFsBackend` trait.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use std::sync::Arc;

use f9_contracts::{
    CompactString, NetFsProtocol, PanelCapabilities, PanelEntry, PanelError, PanelResult,
    TransferObserver,
};

use crate::backend::{
    NetFsBackend, NetFsConsoleLog, NetFsTarget, ensure_local_parent, file_url_path, map_io_err,
    normalize_remote_path, remote_panel_capabilities,
};

const COPY_CHUNK: usize = 64 * 1024;

#[derive(Debug)]
pub struct FileUrlBackend {
    host: String,
    home_dir: String,
    console: Arc<NetFsConsoleLog>,
}

impl FileUrlBackend {
    pub fn connect(target: &NetFsTarget, console: Arc<NetFsConsoleLog>) -> PanelResult<Self> {
        let dir = normalize_remote_path("/", &target.remote_path);
        let p = file_url_path(&dir);
        if !p.is_dir() {
            return Err(PanelError::NotFound(dir));
        }
        console.push(format!("Connected file://{}{dir}", target.host));
        Ok(Self {
            host: target.host.clone(),
            home_dir: dir,
            console,
        })
    }
}

impl NetFsBackend for FileUrlBackend {
    fn protocol(&self) -> NetFsProtocol {
        NetFsProtocol::File
    }

    fn display_host(&self) -> String {
        self.host.clone()
    }

    fn server_key(&self) -> Option<String> {
        Some(format!("file://{}", self.host))
    }

    fn capabilities(&self) -> PanelCapabilities {
        remote_panel_capabilities(true)
    }

    fn home_dir(&self) -> String {
        self.home_dir.clone()
    }

    fn check_dir(&self, dir: &str) -> PanelResult<()> {
        if !file_url_path(dir).is_dir() {
            return Err(PanelError::NotFound(dir.to_owned()));
        }
        Ok(())
    }

    fn list(&self, dir: &str) -> PanelResult<Vec<PanelEntry>> {
        let path = file_url_path(dir);
        let rd = fs::read_dir(&path).map_err(map_io_err)?;
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let is_symlink = meta.file_type().is_symlink();
            let is_dir = if is_symlink {
                fs::metadata(entry.path()).is_ok_and(|m| m.is_dir())
            } else {
                meta.is_dir()
            };
            out.push(PanelEntry {
                name: name.as_str().into(),
                size: if is_dir { 0 } else { meta.len() },
                packed_size: 0,
                mtime_sec: meta.mtime(),
                mtime_nsec: u32::try_from(meta.mtime_nsec().max(0)).unwrap_or(0),
                mode: meta.mode(),
                bsd_flags: 0,
                crc32: 0,
                is_dir,
                is_symlink,
                is_hidden: name.starts_with('.'),
                owner: meta.uid().to_string().into(),
                group: meta.gid().to_string().into(),
                created_sec: meta
                    .created()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok()),
                accessed_sec: Some(meta.atime()),
                changed_sec: Some(meta.ctime()),
                links: u32::try_from(meta.nlink()).ok(),
                description: CompactString::default(),
                process: None,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn download_file(
        &self,
        remote_path: &str,
        local_dest: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        self.console.push(format!(
            "GET file://{remote_path} -> {}",
            local_dest.display()
        ));
        stream_copy_file(&file_url_path(remote_path), local_dest, observer)
    }

    fn upload_file(
        &self,
        local_src: &Path,
        remote_path: &str,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        self.console.push(format!(
            "PUT {} -> file://{remote_path}",
            local_src.display()
        ));
        stream_copy_file(local_src, &file_url_path(remote_path), observer)
    }

    fn mkdir(&self, remote_path: &str) -> PanelResult<()> {
        fs::create_dir_all(file_url_path(remote_path)).map_err(map_io_err)
    }

    fn rename(&self, old_path: &str, new_path: &str) -> PanelResult<()> {
        fs::rename(file_url_path(old_path), file_url_path(new_path)).map_err(map_io_err)
    }

    fn delete(&self, remote_path: &str, is_dir: bool) -> PanelResult<()> {
        let p = file_url_path(remote_path);
        if is_dir {
            fs::remove_dir_all(&p).map_err(map_io_err)
        } else {
            fs::remove_file(&p).map_err(map_io_err)
        }
    }

    fn create_symlink(&self, target: &str, link_path: &str) -> PanelResult<()> {
        symlink(target, file_url_path(link_path)).map_err(map_io_err)
    }
}

fn stream_copy_file(
    src: &Path,
    dst: &Path,
    observer: Option<&dyn TransferObserver>,
) -> PanelResult<()> {
    ensure_local_parent(dst)?;
    let size = fs::metadata(src).map_or(0, |m| m.len());
    if let Some(obs) = observer {
        obs.on_file_start(&src.display().to_string(), &dst.display().to_string(), size);
    }
    let mut reader = File::open(src).map_err(map_io_err)?;
    let mut writer = File::create(dst).map_err(map_io_err)?;
    let mut buf = vec![0_u8; COPY_CHUNK];
    let mut copied = 0_u64;
    loop {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        let n = reader.read(&mut buf).map_err(map_io_err)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n]).map_err(map_io_err)?;
        copied += n as u64;
        if let Some(obs) = observer {
            obs.on_bytes_transferred(n as u64);
        }
    }
    if let Some(obs) = observer {
        obs.on_file_complete(copied);
    }
    Ok(())
}
