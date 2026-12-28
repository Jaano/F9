//! `ArchiveSession` implementing `f9_contracts::PanelSession` for virtual archive browsing,
//! extracting, adding, deleting, and `Shift+F3` quick extraction.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use f9_contracts::{
    CopyCapabilities, LinkCapabilities, PanelCapabilities, PanelEntry, PanelError, PanelInfo,
    PanelResult, PanelSession, TransferObserver,
};

use crate::codec::{ArchiveCodec, ArchiveEntryMeta, ArchiveFormat, sanitize_archive_path};
use crate::sevenz_codec::SevenZCodec;
use crate::tar_codec::TarCodec;
use crate::zip_codec::ZipCodec;

/// Resolves the concrete pure-Rust [`ArchiveCodec`] for a detected [`ArchiveFormat`].
#[must_use]
pub fn codec_for_format(format: ArchiveFormat) -> Box<dyn ArchiveCodec> {
    match format {
        ArchiveFormat::Zip => Box::new(ZipCodec),
        ArchiveFormat::Tar | ArchiveFormat::TarGz | ArchiveFormat::TarZst => {
            Box::new(TarCodec::new(format))
        }
        ArchiveFormat::SevenZ => Box::new(SevenZCodec),
    }
}

/// Creates a new archive of `format` at `archive_path` from `item_names` inside `src_dir`.
pub fn create_archive(
    archive_path: &Path,
    format: ArchiveFormat,
    src_dir: &Path,
    item_names: &[String],
    observer: Option<&dyn TransferObserver>,
) -> PanelResult<()> {
    codec_for_format(format).create(archive_path, src_dir, item_names, observer)
}

/// Quick-extracts an entire archive into `dest_dir` (`Shift+F3` action).
pub fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    observer: Option<&dyn TransferObserver>,
) -> PanelResult<()> {
    let format = ArchiveFormat::detect_from_path(archive_path)
        .ok_or(PanelError::Unsupported("unrecognized archive format"))?;
    codec_for_format(format).extract(archive_path, &[], dest_dir, observer)
}

/// Virtual panel session browsing and mutating a single archive file.
#[derive(Debug, Clone)]
pub struct ArchiveSession {
    archive_path: PathBuf,
    format: ArchiveFormat,
    cur_dir: String,
    /// Shared, so that a copy of the session can browse on its own.
    entries: Arc<Vec<ArchiveEntryMeta>>,
}

impl ArchiveSession {
    /// Opens an existing archive for virtual panel browsing.
    pub fn open(archive_path: impl Into<PathBuf>) -> PanelResult<Self> {
        let archive_path = archive_path.into();
        let format = ArchiveFormat::detect_from_path(&archive_path)
            .ok_or(PanelError::Unsupported("unrecognized archive format"))?;
        let entries = Arc::new(codec_for_format(format).list(&archive_path)?);
        Ok(Self {
            archive_path,
            format,
            cur_dir: String::new(),
            entries,
        })
    }

    /// Every indexed item below the folder `name` of the current folder, or below the current
    /// folder for `..`, with its path relative to that folder.
    pub fn entries_under(&self, name: &str) -> impl Iterator<Item = (&str, &ArchiveEntryMeta)> {
        let folder = if name == ".." {
            self.cur_dir.clone()
        } else {
            self.qualify(name)
        };
        let prefix = if folder.is_empty() {
            folder
        } else {
            format!("{folder}/")
        };
        self.entries.iter().filter_map(move |entry| {
            let rest = entry.path.strip_prefix(&prefix)?.trim_end_matches('/');
            (!rest.is_empty()).then_some((rest, entry))
        })
    }

    /// The entry at `path`, relative to the shown folder, as `(is_dir, size, mtime)`.
    #[must_use]
    pub fn entry(&self, path: &str) -> Option<(bool, u64, i64)> {
        let wanted = self.qualify(path);
        let prefix = format!("{wanted}/");
        let mut folder = None;
        for entry in self.entries.iter() {
            if entry.path.trim_end_matches('/') == wanted {
                return Some((entry.is_dir, entry.size, entry.mtime_sec));
            }
            if entry.path.starts_with(&prefix) {
                folder = Some((true, 0, entry.mtime_sec));
            }
        }
        folder
    }

    #[must_use]
    pub fn archive_path(&self) -> &Path {
        &self.archive_path
    }

    #[must_use]
    pub const fn format(&self) -> ArchiveFormat {
        self.format
    }

    #[must_use]
    pub fn current_internal_dir(&self) -> &str {
        &self.cur_dir
    }

    /// Re-reads the archive table of contents from disk.
    pub fn reload(&mut self) -> PanelResult<()> {
        self.entries = Arc::new(codec_for_format(self.format).list(&self.archive_path)?);
        Ok(())
    }

    fn qualify(&self, name: &str) -> String {
        let trimmed = name.trim_matches('/');
        if self.cur_dir.is_empty() {
            trimmed.to_owned()
        } else {
            format!("{}/{trimmed}", self.cur_dir)
        }
    }
}

impl PanelSession for ArchiveSession {
    fn info(&self) -> PanelInfo {
        let file_name = self
            .archive_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("archive");
        let panel_title = if self.cur_dir.is_empty() {
            format!("{}:{file_name}", self.format.label())
        } else {
            format!("{}:{file_name}/{}", self.format.label(), self.cur_dir)
        };
        PanelInfo {
            module_id: "archive",
            display_name: self.format.label().to_owned(),
            host_file: Some(self.archive_path.clone()),
            cur_dir: self.cur_dir.clone(),
            format: self.format.label().to_owned(),
            panel_title,
            add_dots: true,
            use_filter: true,
            use_sort_groups: true,
            use_highlighting: true,
            real_names: false,
        }
    }

    fn capabilities(&self) -> PanelCapabilities {
        PanelCapabilities {
            can_copy_out: true,
            can_move_out: true,
            can_copy_in: true,
            can_move_in: true,
            can_rename: false,
            can_delete: true,
            can_make_directory: false,
            custom_delete_confirm: false,
            copy: CopyCapabilities {
                overwrite_mode: true,
                multiple_targets: true,
                filter: true,
                target_tree: true,
                ..CopyCapabilities::none()
            },
            links: LinkCapabilities::none(),
        }
    }

    fn list_directory(&self) -> PanelResult<Vec<PanelEntry>> {
        let mut by_name: BTreeMap<String, PanelEntry> = BTreeMap::new();
        let prefix = if self.cur_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", self.cur_dir)
        };

        for meta in self.entries.iter() {
            let Some(rest) = meta.path.strip_prefix(&prefix) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            if let Some((dir_name, _tail)) = rest.split_once('/') {
                by_name
                    .entry(dir_name.to_owned())
                    .or_insert_with(|| PanelEntry {
                        name: dir_name.into(),
                        mode: 0o755,
                        is_dir: true,
                        ..PanelEntry::default()
                    });
            } else {
                by_name.insert(
                    rest.to_owned(),
                    PanelEntry {
                        name: rest.into(),
                        size: meta.size,
                        packed_size: meta.packed_size,
                        mtime_sec: meta.mtime_sec,
                        mode: meta.mode,
                        crc32: meta.crc32,
                        is_dir: meta.is_dir,
                        is_hidden: rest.starts_with('.'),
                        ..PanelEntry::default()
                    },
                );
            }
        }

        let mut rows = Vec::with_capacity(by_name.len() + 1);
        rows.push(PanelEntry {
            name: "..".into(),
            is_dir: true,
            ..PanelEntry::default()
        });
        rows.extend(by_name.into_values());
        Ok(rows)
    }

    fn set_directory(&mut self, dir: &str) -> PanelResult<()> {
        if dir == ".." {
            if let Some((parent, _)) = self.cur_dir.rsplit_once('/') {
                self.cur_dir = parent.to_owned();
            } else {
                self.cur_dir.clear();
            }
            return Ok(());
        }
        if dir == "/" || dir.is_empty() {
            self.cur_dir.clear();
            return Ok(());
        }
        let target = match dir.strip_prefix('/') {
            Some(absolute) => sanitize_archive_path(absolute),
            None => sanitize_archive_path(&self.qualify(dir)),
        }
        .ok_or_else(|| PanelError::NotFound(dir.to_owned()))?;
        let prefix = format!("{target}/");
        let exists = self
            .entries
            .iter()
            .any(|e| (e.is_dir && e.path == target) || e.path.starts_with(&prefix));
        if !exists {
            return Err(PanelError::NotFound(target));
        }
        self.cur_dir = target;
        Ok(())
    }

    fn download(
        &self,
        names: &[String],
        dest_dir: &Path,
        move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let qualified: Vec<String> = names.iter().map(|n| self.qualify(n)).collect();
        let codec = codec_for_format(self.format);
        if self.cur_dir.is_empty() {
            codec.extract(&self.archive_path, &qualified, dest_dir, observer)?;
        } else {
            // Extract into staging and lift out from cur_dir so callers receive clean relative names.
            let staging = crate::codec::unique_staging_dir("extract-sub")
                .map_err(|e| PanelError::Io(e.to_string()))?;
            let res = (|| -> PanelResult<()> {
                codec.extract(&self.archive_path, &qualified, &staging, observer)?;
                let sub_root = staging.join(&self.cur_dir);
                fs::create_dir_all(dest_dir).map_err(|e| PanelError::Io(e.to_string()))?;
                for name in names {
                    let src = sub_root.join(name);
                    let dst = dest_dir.join(name);
                    if src.exists() {
                        move_or_copy_tree(&src, &dst)?;
                    }
                }
                Ok(())
            })();
            let _ = fs::remove_dir_all(&staging);
            res?;
        }
        if move_items {
            codec.delete_entries(&self.archive_path, &qualified, observer)?;
        }
        Ok(())
    }

    fn upload(
        &self,
        src_dir: &Path,
        names: &[String],
        move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let codec = codec_for_format(self.format);
        codec.add_or_replace(&self.archive_path, &self.cur_dir, src_dir, names, observer)?;
        if move_items {
            for name in names {
                let p = src_dir.join(name);
                if p.is_dir() {
                    let _ = fs::remove_dir_all(&p);
                } else if p.exists() {
                    let _ = fs::remove_file(&p);
                }
            }
        }
        Ok(())
    }

    fn delete(&self, names: &[String], observer: Option<&dyn TransferObserver>) -> PanelResult<()> {
        let qualified: Vec<String> = names.iter().map(|n| self.qualify(n)).collect();
        codec_for_format(self.format).delete_entries(&self.archive_path, &qualified, observer)
    }

    fn location_key(&self) -> String {
        format!("arc://{}/{}", self.archive_path.display(), self.cur_dir)
    }
}

fn move_or_copy_tree(src: &Path, dst: &Path) -> PanelResult<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    if src.is_dir() {
        fs::create_dir_all(dst).map_err(|e| PanelError::Io(e.to_string()))?;
        for entry in fs::read_dir(src)
            .map_err(|e| PanelError::Io(e.to_string()))?
            .flatten()
        {
            move_or_copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| PanelError::Io(e.to_string()))?;
        }
        fs::copy(src, dst).map_err(|e| PanelError::Io(e.to_string()))?;
        Ok(())
    }
}
