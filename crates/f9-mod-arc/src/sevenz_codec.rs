//! Pure-Rust `.7z` codec backed by `sevenz-rust2` (ADR-0003).

use std::fs::{self, File};
use std::path::Path;

use f9_contracts::{PanelError, PanelResult, TransferObserver};
use sevenz_rust2::{ArchiveEntry, ArchiveReader, ArchiveWriter, Password};

use crate::codec::{
    ArchiveCodec, ArchiveEntryMeta, ArchiveFormat, collect_source_items, copy_stream_guarded,
    entry_matches_selection, sanitize_archive_path, sibling_temp_archive_path, unique_staging_dir,
};

#[derive(Debug, Default, Clone, Copy)]
pub struct SevenZCodec;

impl ArchiveCodec for SevenZCodec {
    fn format(&self) -> ArchiveFormat {
        ArchiveFormat::SevenZ
    }

    fn list(&self, archive_path: &Path) -> PanelResult<Vec<ArchiveEntryMeta>> {
        let reader = ArchiveReader::open(archive_path, Password::empty())
            .map_err(|e| PanelError::Io(e.to_string()))?;
        let mut out = Vec::new();
        for entry in &reader.archive().files {
            let Some(clean) = sanitize_archive_path(&entry.name) else {
                continue;
            };
            out.push(ArchiveEntryMeta {
                path: clean,
                size: entry.size,
                packed_size: entry.size,
                mtime_sec: 0,
                mode: if entry.is_directory { 0o755 } else { 0o644 },
                crc32: u32::try_from(entry.crc).unwrap_or(0),
                is_dir: entry.is_directory,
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
        let mut reader = ArchiveReader::open(archive_path, Password::empty())
            .map_err(|e| PanelError::Io(e.to_string()))?;
        let mut cancelled = false;
        let mut err_out: Option<PanelError> = None;

        let res = reader.for_each_entries(|entry, data_reader| {
            if observer.is_some_and(TransferObserver::is_cancelled) {
                cancelled = true;
                return Ok(false);
            }
            let Some(clean) = sanitize_archive_path(&entry.name) else {
                return Ok(true);
            };
            if !entry_matches_selection(&clean, entry_paths) {
                return Ok(true);
            }
            let out_path = dest_dir.join(&clean);
            if entry.is_directory {
                if let Err(e) = fs::create_dir_all(&out_path) {
                    err_out = Some(PanelError::Io(e.to_string()));
                    return Ok(false);
                }
                return Ok(true);
            }
            if let Some(parent) = out_path.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    err_out = Some(PanelError::Io(e.to_string()));
                    return Ok(false);
                }
            }
            if let Some(obs) = observer {
                obs.on_file_start(&clean, &out_path.display().to_string(), entry.size);
            }
            let mut out_file = match File::create(&out_path) {
                Ok(f) => f,
                Err(e) => {
                    err_out = Some(PanelError::Io(e.to_string()));
                    return Ok(false);
                }
            };
            match copy_stream_guarded(data_reader, &mut out_file, observer) {
                Ok(copied) => {
                    if let Some(obs) = observer {
                        obs.on_file_complete(copied);
                    }
                    Ok(true)
                }
                Err(e) => {
                    err_out = Some(e);
                    Ok(false)
                }
            }
        });

        if cancelled {
            return Err(PanelError::Cancelled);
        }
        if let Some(err) = err_out {
            return Err(err);
        }
        res.map_err(|e| PanelError::Io(e.to_string()))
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
        let res = (|| -> PanelResult<()> {
            let mut writer =
                ArchiveWriter::create(&tmp_path).map_err(|e| PanelError::Io(e.to_string()))?;
            for (rel, disk, is_dir) in items {
                if observer.is_some_and(TransferObserver::is_cancelled) {
                    return Err(PanelError::Cancelled);
                }
                if is_dir {
                    let entry = ArchiveEntry::new_directory(&rel);
                    writer
                        .push_archive_entry::<File>(entry, None)
                        .map_err(|e| PanelError::Io(e.to_string()))?;
                } else {
                    let size = fs::metadata(&disk).map_or(0, |m| m.len());
                    if let Some(obs) = observer {
                        obs.on_file_start(&disk.display().to_string(), &rel, size);
                    }
                    let entry = ArchiveEntry::from_path(&disk, rel);
                    let f = File::open(&disk).map_err(|e| PanelError::Io(e.to_string()))?;
                    writer
                        .push_archive_entry(entry, Some(f))
                        .map_err(|e| PanelError::Io(e.to_string()))?;
                    if let Some(obs) = observer {
                        obs.on_bytes_transferred(size);
                        obs.on_file_complete(size);
                    }
                }
            }
            writer.finish().map_err(|e| PanelError::Io(e.to_string()))?;
            Ok(())
        })();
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
        let staging = unique_staging_dir("7z-add").map_err(|e| PanelError::Io(e.to_string()))?;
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
        let staging = unique_staging_dir("7z-del").map_err(|e| PanelError::Io(e.to_string()))?;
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
