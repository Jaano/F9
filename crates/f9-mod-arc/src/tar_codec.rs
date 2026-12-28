//! `.tar`, `.tar.gz`, and `.tar.zst` codec backed by `tar`, `flate2` (`rust_backend`), and `zstd` (ADR-0003).

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use f9_contracts::{PanelError, PanelResult, TransferObserver};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use tar::{Archive, Builder};

use crate::codec::{
    ArchiveCodec, ArchiveEntryMeta, ArchiveFormat, collect_source_items, copy_stream_guarded,
    entry_matches_selection, sanitize_archive_path, sibling_temp_archive_path, unique_staging_dir,
};

#[derive(Debug, Clone, Copy)]
pub struct TarCodec {
    format: ArchiveFormat,
}

impl TarCodec {
    #[must_use]
    pub const fn new(format: ArchiveFormat) -> Self {
        Self { format }
    }

    fn open_reader(self, path: &Path) -> io::Result<Box<dyn Read>> {
        let file = File::open(path)?;
        match self.format {
            ArchiveFormat::Tar => Ok(Box::new(file)),
            ArchiveFormat::TarGz => Ok(Box::new(GzDecoder::new(file))),
            ArchiveFormat::TarZst => Ok(Box::new(zstd::stream::read::Decoder::new(file)?)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported tar format",
            )),
        }
    }

    fn write_archive_from_items(
        self,
        dest_path: &Path,
        items: &[(String, std::path::PathBuf, bool)],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let file = File::create(dest_path).map_err(|e| PanelError::Io(e.to_string()))?;
        match self.format {
            ArchiveFormat::Tar => {
                let mut builder = Builder::new(file);
                append_tar_items(&mut builder, items, observer)?;
                builder.finish().map_err(|e| PanelError::Io(e.to_string()))
            }
            ArchiveFormat::TarGz => {
                let enc = GzEncoder::new(file, Compression::default());
                let mut builder = Builder::new(enc);
                append_tar_items(&mut builder, items, observer)?;
                let enc = builder
                    .into_inner()
                    .map_err(|e| PanelError::Io(e.to_string()))?;
                enc.finish().map_err(|e| PanelError::Io(e.to_string()))?;
                Ok(())
            }
            ArchiveFormat::TarZst => {
                let enc = zstd::stream::write::Encoder::new(file, 3)
                    .map_err(|e| PanelError::Io(e.to_string()))?;
                let mut builder = Builder::new(enc);
                append_tar_items(&mut builder, items, observer)?;
                let enc = builder
                    .into_inner()
                    .map_err(|e| PanelError::Io(e.to_string()))?;
                enc.finish().map_err(|e| PanelError::Io(e.to_string()))?;
                Ok(())
            }
            _ => Err(PanelError::Unsupported("tar format")),
        }
    }
}

fn append_tar_items<W: Write>(
    builder: &mut Builder<W>,
    items: &[(String, std::path::PathBuf, bool)],
    observer: Option<&dyn TransferObserver>,
) -> PanelResult<()> {
    for (rel, disk, is_dir) in items {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        if *is_dir {
            builder
                .append_dir(rel, disk)
                .map_err(|e| PanelError::Io(e.to_string()))?;
        } else {
            let size = fs::metadata(disk).map_or(0, |m| m.len());
            if let Some(obs) = observer {
                obs.on_file_start(&disk.display().to_string(), rel, size);
            }
            let mut f = File::open(disk).map_err(|e| PanelError::Io(e.to_string()))?;
            builder
                .append_file(rel, &mut f)
                .map_err(|e| PanelError::Io(e.to_string()))?;
            if let Some(obs) = observer {
                obs.on_bytes_transferred(size);
                obs.on_file_complete(size);
            }
        }
    }
    Ok(())
}

impl ArchiveCodec for TarCodec {
    fn format(&self) -> ArchiveFormat {
        self.format
    }

    fn list(&self, archive_path: &Path) -> PanelResult<Vec<ArchiveEntryMeta>> {
        let reader = self
            .open_reader(archive_path)
            .map_err(|e| PanelError::Io(e.to_string()))?;
        let mut archive = Archive::new(reader);
        let mut out = Vec::new();
        for entry_res in archive
            .entries()
            .map_err(|e| PanelError::Io(e.to_string()))?
        {
            let entry = entry_res.map_err(|e| PanelError::Io(e.to_string()))?;
            let path = entry
                .path()
                .map_err(|e| PanelError::Io(e.to_string()))?
                .to_string_lossy()
                .into_owned();
            let Some(clean) = sanitize_archive_path(&path) else {
                continue;
            };
            let hdr = entry.header();
            let is_dir = hdr.entry_type().is_dir();
            let size = hdr.size().unwrap_or(0);
            let mtime = i64::try_from(hdr.mtime().unwrap_or(0)).unwrap_or(0);
            let mode = hdr.mode().unwrap_or(if is_dir { 0o755 } else { 0o644 });
            out.push(ArchiveEntryMeta {
                path: clean,
                size,
                packed_size: size,
                mtime_sec: mtime,
                mode,
                crc32: 0,
                is_dir,
            });
        }
        Ok(out)
    }

    fn extract(
        &self,
        archive_path: &Path,
        entry_paths: &[String],
        dest_dir: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        fs::create_dir_all(dest_dir).map_err(|e| PanelError::Io(e.to_string()))?;
        let reader = self
            .open_reader(archive_path)
            .map_err(|e| PanelError::Io(e.to_string()))?;
        let mut archive = Archive::new(reader);
        for entry_res in archive
            .entries()
            .map_err(|e| PanelError::Io(e.to_string()))?
        {
            if observer.is_some_and(TransferObserver::is_cancelled) {
                return Err(PanelError::Cancelled);
            }
            let mut entry = entry_res.map_err(|e| PanelError::Io(e.to_string()))?;
            let raw_path = entry
                .path()
                .map_err(|e| PanelError::Io(e.to_string()))?
                .to_string_lossy()
                .into_owned();
            let Some(clean) = sanitize_archive_path(&raw_path) else {
                continue;
            };
            if !entry_matches_selection(&clean, entry_paths) {
                continue;
            }
            let out_path = dest_dir.join(&clean);
            if entry.header().entry_type().is_dir() {
                fs::create_dir_all(&out_path).map_err(|e| PanelError::Io(e.to_string()))?;
                continue;
            }
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| PanelError::Io(e.to_string()))?;
            }
            let size = entry.header().size().unwrap_or(0);
            if let Some(obs) = observer {
                obs.on_file_start(&clean, &out_path.display().to_string(), size);
            }
            let mut out_file =
                File::create(&out_path).map_err(|e| PanelError::Io(e.to_string()))?;
            let copied = copy_stream_guarded(&mut entry, &mut out_file, observer)?;
            if let Some(obs) = observer {
                obs.on_file_complete(copied);
            }
        }
        Ok(())
    }

    fn create(
        &self,
        archive_path: &Path,
        src_dir: &Path,
        item_names: &[String],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let items = collect_source_items(src_dir, item_names, "")
            .map_err(|e| PanelError::Io(e.to_string()))?;
        let tmp_path = sibling_temp_archive_path(archive_path);
        let res = self.write_archive_from_items(&tmp_path, &items, observer);
        if let Err(err) = res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        fs::rename(&tmp_path, archive_path).map_err(|e| PanelError::Io(e.to_string()))
    }

    fn add_or_replace(
        &self,
        archive_path: &Path,
        internal_prefix: &str,
        src_dir: &Path,
        item_names: &[String],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let staging = unique_staging_dir("tar-add").map_err(|e| PanelError::Io(e.to_string()))?;
        let res = (|| -> PanelResult<()> {
            if archive_path.is_file() {
                self.extract(archive_path, &[], &staging, observer)?;
            }
            let target_base = if internal_prefix.trim_matches('/').is_empty() {
                staging.clone()
            } else {
                let sub = staging.join(internal_prefix.trim_matches('/'));
                fs::create_dir_all(&sub).map_err(|e| PanelError::Io(e.to_string()))?;
                sub
            };
            let new_items = collect_source_items(src_dir, item_names, "")
                .map_err(|e| PanelError::Io(e.to_string()))?;
            for (rel, disk, is_dir) in new_items {
                let dst = target_base.join(&rel);
                if is_dir {
                    fs::create_dir_all(&dst).map_err(|e| PanelError::Io(e.to_string()))?;
                } else {
                    if let Some(parent) = dst.parent() {
                        fs::create_dir_all(parent).map_err(|e| PanelError::Io(e.to_string()))?;
                    }
                    fs::copy(&disk, &dst).map_err(|e| PanelError::Io(e.to_string()))?;
                }
            }
            let top_names: Vec<String> = fs::read_dir(&staging)
                .map_err(|e| PanelError::Io(e.to_string()))?
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            self.create(archive_path, &staging, &top_names, observer)
        })();
        let _ = fs::remove_dir_all(&staging);
        res
    }

    fn delete_entries(
        &self,
        archive_path: &Path,
        entry_paths: &[String],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let staging = unique_staging_dir("tar-del").map_err(|e| PanelError::Io(e.to_string()))?;
        let res = (|| -> PanelResult<()> {
            self.extract(archive_path, &[], &staging, observer)?;
            for rel in entry_paths {
                let Some(safe) = sanitize_archive_path(rel) else {
                    continue;
                };
                let target = staging.join(&safe);
                if target.is_dir() {
                    let _ = fs::remove_dir_all(&target);
                } else if target.exists() {
                    let _ = fs::remove_file(&target);
                }
            }
            let top_names: Vec<String> = fs::read_dir(&staging)
                .map_err(|e| PanelError::Io(e.to_string()))?
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            self.create(archive_path, &staging, &top_names, observer)
        })();
        let _ = fs::remove_dir_all(&staging);
        res
    }
}
