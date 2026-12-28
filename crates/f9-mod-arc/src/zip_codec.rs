//! Pure-Rust `.zip` codec backed by `zip` (ADR-0003).

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::Path;

use f9_contracts::{PanelError, PanelResult, TransferObserver};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::codec::{
    ArchiveCodec, ArchiveEntryMeta, ArchiveFormat, collect_source_items, copy_stream_guarded,
    entry_matches_selection, sanitize_archive_path, sibling_temp_archive_path,
};

#[derive(Debug, Default, Clone, Copy)]
pub struct ZipCodec;

impl ArchiveCodec for ZipCodec {
    fn format(&self) -> ArchiveFormat {
        ArchiveFormat::Zip
    }

    fn list(&self, archive_path: &Path) -> PanelResult<Vec<ArchiveEntryMeta>> {
        let file = File::open(archive_path).map_err(|e| PanelError::Io(e.to_string()))?;
        let mut archive = ZipArchive::new(file).map_err(|e| PanelError::Io(e.to_string()))?;
        let mut out = Vec::with_capacity(archive.len());
        for i in 0..archive.len() {
            let entry = archive
                .by_index(i)
                .map_err(|e| PanelError::Io(e.to_string()))?;
            let Some(clean) = entry.name().ok().as_deref().and_then(sanitize_archive_path) else {
                continue;
            };
            out.push(ArchiveEntryMeta {
                path: clean,
                size: entry.size(),
                packed_size: entry.compressed_size(),
                mtime_sec: 0,
                mode: entry
                    .unix_mode()
                    .unwrap_or(if entry.is_dir() { 0o755 } else { 0o644 }),
                crc32: entry.crc32(),
                is_dir: entry.is_dir(),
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
        let file = File::open(archive_path).map_err(|e| PanelError::Io(e.to_string()))?;
        let mut archive = ZipArchive::new(file).map_err(|e| PanelError::Io(e.to_string()))?;
        for i in 0..archive.len() {
            if observer.is_some_and(TransferObserver::is_cancelled) {
                return Err(PanelError::Cancelled);
            }
            let mut entry = archive
                .by_index(i)
                .map_err(|e| PanelError::Io(e.to_string()))?;
            let Some(clean) = entry.name().ok().as_deref().and_then(sanitize_archive_path) else {
                continue;
            };
            if !entry_matches_selection(&clean, entry_paths) {
                continue;
            }
            let out_path = dest_dir.join(&clean);
            if entry.is_dir() {
                fs::create_dir_all(&out_path).map_err(|e| PanelError::Io(e.to_string()))?;
                continue;
            }
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| PanelError::Io(e.to_string()))?;
            }
            if let Some(obs) = observer {
                obs.on_file_start(&clean, &out_path.display().to_string(), entry.size());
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
        let write_res = (|| -> PanelResult<()> {
            let file = File::create(&tmp_path).map_err(|e| PanelError::Io(e.to_string()))?;
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (rel, disk, is_dir) in items {
                if observer.is_some_and(TransferObserver::is_cancelled) {
                    return Err(PanelError::Cancelled);
                }
                if is_dir {
                    writer
                        .add_directory(format!("{rel}/"), opts)
                        .map_err(|e| PanelError::Io(e.to_string()))?;
                } else {
                    let size = fs::metadata(&disk).map_or(0, |m| m.len());
                    if let Some(obs) = observer {
                        obs.on_file_start(&disk.display().to_string(), &rel, size);
                    }
                    writer
                        .start_file(&rel, opts)
                        .map_err(|e| PanelError::Io(e.to_string()))?;
                    let mut src = File::open(&disk).map_err(|e| PanelError::Io(e.to_string()))?;
                    let written = copy_stream_guarded(&mut src, &mut writer, observer)?;
                    if let Some(obs) = observer {
                        obs.on_file_complete(written);
                    }
                }
            }
            writer.finish().map_err(|e| PanelError::Io(e.to_string()))?;
            Ok(())
        })();
        if let Err(err) = write_res {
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
        let new_items = collect_source_items(src_dir, item_names, internal_prefix)
            .map_err(|e| PanelError::Io(e.to_string()))?;
        let replaced: BTreeSet<String> = new_items.iter().map(|(rel, _, _)| rel.clone()).collect();
        let tmp_path = sibling_temp_archive_path(archive_path);
        let res = (|| -> PanelResult<()> {
            let out_file = File::create(&tmp_path).map_err(|e| PanelError::Io(e.to_string()))?;
            let mut writer = ZipWriter::new(out_file);
            if archive_path.is_file() {
                let in_file =
                    File::open(archive_path).map_err(|e| PanelError::Io(e.to_string()))?;
                let mut reader =
                    ZipArchive::new(in_file).map_err(|e| PanelError::Io(e.to_string()))?;
                for i in 0..reader.len() {
                    if observer.is_some_and(TransferObserver::is_cancelled) {
                        return Err(PanelError::Cancelled);
                    }
                    let entry = reader
                        .by_index(i)
                        .map_err(|e| PanelError::Io(e.to_string()))?;
                    let Some(clean) =
                        sanitize_archive_path(entry.name().ok().as_deref().unwrap_or(""))
                    else {
                        continue;
                    };
                    if replaced.contains(&clean) {
                        continue;
                    }
                    writer
                        .raw_copy_file(entry)
                        .map_err(|e| PanelError::Io(e.to_string()))?;
                }
            }
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (rel, disk, is_dir) in new_items {
                if observer.is_some_and(TransferObserver::is_cancelled) {
                    return Err(PanelError::Cancelled);
                }
                if is_dir {
                    writer
                        .add_directory(format!("{rel}/"), opts)
                        .map_err(|e| PanelError::Io(e.to_string()))?;
                } else {
                    writer
                        .start_file(&rel, opts)
                        .map_err(|e| PanelError::Io(e.to_string()))?;
                    let mut src = File::open(&disk).map_err(|e| PanelError::Io(e.to_string()))?;
                    let _ = copy_stream_guarded(&mut src, &mut writer, observer)?;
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

    fn delete_entries(
        &self,
        archive_path: &Path,
        entry_paths: &[String],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let tmp_path = sibling_temp_archive_path(archive_path);
        let res = (|| -> PanelResult<()> {
            let in_file = File::open(archive_path).map_err(|e| PanelError::Io(e.to_string()))?;
            let mut reader = ZipArchive::new(in_file).map_err(|e| PanelError::Io(e.to_string()))?;
            let out_file = File::create(&tmp_path).map_err(|e| PanelError::Io(e.to_string()))?;
            let mut writer = ZipWriter::new(out_file);
            for i in 0..reader.len() {
                if observer.is_some_and(TransferObserver::is_cancelled) {
                    return Err(PanelError::Cancelled);
                }
                let entry = reader
                    .by_index(i)
                    .map_err(|e| PanelError::Io(e.to_string()))?;
                let Some(clean) = sanitize_archive_path(entry.name().ok().as_deref().unwrap_or(""))
                else {
                    continue;
                };
                if entry_matches_selection(&clean, entry_paths) {
                    continue;
                }
                writer
                    .raw_copy_file(entry)
                    .map_err(|e| PanelError::Io(e.to_string()))?;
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
}
