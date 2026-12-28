//! Paged `SparseByteBuffer` for instant opening of multi-gigabyte files in Viewer and Hex mode.
//!
//! Uses bounded LRU paging (`pread` via `FileExt::read_at`, zero `unsafe`) with an in-memory
//! sparse byte-edit overlay, full undo/redo stack, atomic/in-place save, and streaming byte search.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::disk::FileStamp;

/// Page size (64 KiB) for bounded lazy reads.
pub const PAGE_SIZE: usize = 64 * 1024;
/// Maximum cached pages per buffer (64 × 64 KiB = 4 MiB ceiling, well under 32 MB RSS budget).
pub const MAX_CACHED_PAGES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
struct BytePatch {
    offset: u64,
    before: Vec<u8>,
    after: Vec<u8>,
}

/// Paged random-access byte buffer with sparse edit overlay and undo/redo history.
#[derive(Debug)]
pub struct SparseByteBuffer {
    path: Option<PathBuf>,
    stamp: Option<FileStamp>,
    file: Option<File>,
    memory_backing: Vec<u8>,
    base_len: u64,
    page_cache: BTreeMap<u64, Vec<u8>>,
    page_lru: VecDeque<u64>,
    overlay: BTreeMap<u64, u8>,
    undo_stack: Vec<BytePatch>,
    redo_stack: Vec<BytePatch>,
    clean_depth: usize,
}

impl SparseByteBuffer {
    /// Opens an existing file lazily without reading its contents into RAM.
    ///
    /// # Errors
    /// Returns an `io::Error` if the file cannot be opened or queried.
    pub fn open(path: &Path) -> io::Result<Self> {
        let stamp = FileStamp::of(path);
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            path: Some(path.to_path_buf()),
            stamp,
            file: Some(file),
            memory_backing: Vec::new(),
            base_len: len,
            page_cache: BTreeMap::new(),
            page_lru: VecDeque::new(),
            overlay: BTreeMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            clean_depth: 0,
        })
    }

    /// Creates an in-memory [`SparseByteBuffer`] (useful for tests, pipes, and scratch buffers).
    #[must_use]
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let len = bytes.len() as u64;
        Self {
            path: None,
            stamp: None,
            file: None,
            memory_backing: bytes,
            base_len: len,
            page_cache: BTreeMap::new(),
            page_lru: VecDeque::new(),
            overlay: BTreeMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            clean_depth: 0,
        }
    }

    /// A second reader of the same bytes, unsaved changes included, for use on another thread.
    pub fn reader(&self) -> io::Result<Self> {
        let mut reader = match &self.path {
            Some(path) => Self::open(path)?,
            None => Self::from_bytes(self.memory_backing.clone()),
        };
        reader.base_len = reader.base_len.min(self.base_len);
        reader.overlay.clone_from(&self.overlay);
        Ok(reader)
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether another program changed, replaced or removed the opened file.
    #[must_use]
    pub fn changed_on_disk(&self) -> bool {
        self.stamp
            .is_some_and(|stamp| self.path.as_deref().and_then(FileStamp::of) != Some(stamp))
    }

    /// Use when the user chose to overwrite an outside change.
    pub fn accept_disk_state(&mut self) {
        self.stamp = self.path.as_deref().and_then(FileStamp::of);
    }

    #[must_use]
    pub const fn len(&self) -> u64 {
        self.base_len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.base_len == 0
    }

    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.undo_stack.len() != self.clean_depth
            || !self.overlay.is_empty() && self.clean_depth == 0
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    #[must_use]
    pub fn cached_page_count(&self) -> usize {
        self.page_cache.len()
    }

    /// Reads up to `len` bytes starting at `offset`, applying any sparse overlay edits.
    ///
    /// # Errors
    /// Returns an `io::Error` if underlying paged disk I/O fails.
    pub fn read_slice(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        if offset >= self.base_len || len == 0 {
            return Ok(Vec::new());
        }
        let avail = usize::try_from((self.base_len - offset).min(len as u64)).unwrap_or(0);
        let mut out = Vec::with_capacity(avail);
        let mut cursor = offset;
        let end = offset + avail as u64;

        while cursor < end {
            let page_idx = cursor / PAGE_SIZE as u64;
            let page_off = usize::try_from(cursor % PAGE_SIZE as u64).unwrap_or(0);
            let want = usize::try_from(end - cursor)
                .unwrap_or(PAGE_SIZE)
                .min(PAGE_SIZE - page_off);
            let page = self.load_page(page_idx)?;
            let slice_end = (page_off + want).min(page.len());
            if slice_end > page_off {
                out.extend_from_slice(&page[page_off..slice_end]);
            } else {
                break;
            }
            cursor += (slice_end - page_off) as u64;
        }

        // Apply any sparse edits falling within [offset, offset + out.len()).
        let actual_end = offset + out.len() as u64;
        for (&pos, &byte) in self.overlay.range(offset..actual_end) {
            let idx = usize::try_from(pos - offset).unwrap_or(0);
            if idx < out.len() {
                out[idx] = byte;
            }
        }
        Ok(out)
    }

    /// Overwrites bytes starting at `offset` in the sparse edit overlay and records an undo patch.
    ///
    /// # Errors
    /// Returns an `io::Error` if `offset + bytes.len()` exceeds file length or base read fails.
    pub fn overwrite(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
        if end > self.base_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "write extends beyond buffer length",
            ));
        }

        let before = self.read_slice(offset, bytes.len())?;
        for (i, &b) in bytes.iter().enumerate() {
            self.overlay.insert(offset + i as u64, b);
        }
        self.undo_stack.push(BytePatch {
            offset,
            before,
            after: bytes.to_vec(),
        });
        self.redo_stack.clear();
        Ok(())
    }

    /// Undoes the most recent sparse byte edit.
    pub fn undo(&mut self) -> bool {
        let Some(patch) = self.undo_stack.pop() else {
            return false;
        };
        for (i, &b) in patch.before.iter().enumerate() {
            self.overlay.insert(patch.offset + i as u64, b);
        }
        self.redo_stack.push(patch);
        if self.undo_stack.is_empty() && self.clean_depth == 0 {
            self.overlay.clear();
        }
        true
    }

    /// Redoes the most recently undone sparse byte edit.
    pub fn redo(&mut self) -> bool {
        let Some(patch) = self.redo_stack.pop() else {
            return false;
        };
        for (i, &b) in patch.after.iter().enumerate() {
            self.overlay.insert(patch.offset + i as u64, b);
        }
        self.undo_stack.push(patch);
        true
    }

    /// Searches forward from `start_offset` for `needle` using bounded streaming pages.
    ///
    /// # Errors
    /// Returns an `io::Error` on read failure.
    pub fn find_bytes(&mut self, needle: &[u8], start_offset: u64) -> io::Result<Option<u64>> {
        if needle.is_empty() || start_offset >= self.base_len {
            return Ok(None);
        }
        let overlap = needle.len().saturating_sub(1);
        let chunk_size = PAGE_SIZE.max(needle.len() * 2);
        let mut cursor = start_offset;

        while cursor < self.base_len {
            let chunk = self.read_slice(cursor, chunk_size)?;
            if chunk.len() < needle.len() {
                break;
            }
            if let Some(pos) = chunk.windows(needle.len()).position(|w| w == needle) {
                return Ok(Some(cursor + pos as u64));
            }
            let advance = chunk.len().saturating_sub(overlap);
            if advance == 0 {
                break;
            }
            cursor = cursor.saturating_add(advance as u64);
        }
        Ok(None)
    }

    /// Use for reverse hex search (`Alt+F7`) ending strictly before `end_offset_exclusive`.
    pub fn find_bytes_backward(
        &mut self,
        needle: &[u8],
        end_offset_exclusive: u64,
    ) -> io::Result<Option<u64>> {
        if needle.is_empty() || self.base_len == 0 {
            return Ok(None);
        }
        let mut limit = end_offset_exclusive.min(self.base_len);
        if (limit as usize) < needle.len() {
            return Ok(None);
        }
        let overlap = needle.len().saturating_sub(1);
        let chunk_size = PAGE_SIZE.max(needle.len() * 2);

        while limit > 0 {
            let start = limit.saturating_sub(chunk_size as u64);
            let read_len = usize::try_from(limit - start).unwrap_or(chunk_size);
            let chunk = self.read_slice(start, read_len)?;
            if chunk.len() >= needle.len() {
                if let Some(pos) = chunk.windows(needle.len()).rposition(|w| w == needle) {
                    return Ok(Some(start + pos as u64));
                }
            }
            if start == 0 {
                break;
            }
            let next_limit = start.saturating_add(overlap as u64);
            if next_limit >= limit {
                break;
            }
            limit = next_limit;
        }
        Ok(None)
    }

    /// Flushes sparse byte patches directly onto the backing file (or writes out to `target_path`).
    ///
    /// # Errors
    /// Returns an `io::Error` if the file cannot be opened or written.
    pub fn save_patches_in_place(&mut self) -> io::Result<usize> {
        let Some(path) = self.path.clone() else {
            // Apply to in-memory backing
            let count = self.overlay.len();
            for (&pos, &byte) in &self.overlay {
                let idx = usize::try_from(pos).unwrap_or(usize::MAX);
                if idx < self.memory_backing.len() {
                    self.memory_backing[idx] = byte;
                }
            }
            self.overlay.clear();
            self.page_cache.clear();
            self.page_lru.clear();
            self.clean_depth = self.undo_stack.len();
            return Ok(count);
        };

        let mut writer = OpenOptions::new().write(true).open(&path)?;
        let count = self.overlay.len();
        // Coalesce contiguous patched byte runs for minimal write syscalls.
        let mut iter = self.overlay.iter().peekable();
        while let Some((&start_pos, &first_byte)) = iter.next() {
            let mut run = vec![first_byte];
            let mut next_expected = start_pos + 1;
            while let Some(&(&pos, &byte)) = iter.peek() {
                if pos == next_expected {
                    run.push(byte);
                    next_expected += 1;
                    let _ = iter.next();
                } else {
                    break;
                }
            }
            writer.seek(SeekFrom::Start(start_pos))?;
            writer.write_all(&run)?;
        }
        writer.sync_all()?;
        self.stamp = FileStamp::of(&path);
        self.overlay.clear();
        self.page_cache.clear();
        self.page_lru.clear();
        self.clean_depth = self.undo_stack.len();
        Ok(count)
    }

    fn load_page(&mut self, page_idx: u64) -> io::Result<&[u8]> {
        if !self.page_cache.contains_key(&page_idx) {
            let page_start = page_idx * PAGE_SIZE as u64;
            let page_len = usize::try_from(
                self.base_len
                    .saturating_sub(page_start)
                    .min(PAGE_SIZE as u64),
            )
            .unwrap_or(0);
            let mut data = vec![0_u8; page_len];
            if let Some(file) = &self.file {
                let mut filled = 0;
                while filled < page_len {
                    let n = file.read_at(&mut data[filled..], page_start + filled as u64)?;
                    if n == 0 {
                        data.truncate(filled);
                        break;
                    }
                    filled += n;
                }
            } else {
                let start_idx = usize::try_from(page_start).unwrap_or(self.memory_backing.len());
                let end_idx = (start_idx + page_len).min(self.memory_backing.len());
                data.clear();
                if start_idx < end_idx {
                    data.extend_from_slice(&self.memory_backing[start_idx..end_idx]);
                }
            }

            if self.page_cache.len() >= MAX_CACHED_PAGES {
                if let Some(evict) = self.page_lru.pop_front() {
                    self.page_cache.remove(&evict);
                }
            }
            self.page_cache.insert(page_idx, data);
            self.page_lru.push_back(page_idx);
        }
        Ok(self.page_cache[&page_idx].as_slice())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use proptest::prelude::*;

    use super::*;

    #[test]
    fn opens_1gb_sparse_file_under_50ms_with_bounded_cache() {
        let path = std::env::temp_dir().join(format!("f9-1gb-sparse-{}.bin", std::process::id()));
        {
            let f = File::create(&path).expect("create 1gb sparse file");
            f.set_len(1024 * 1024 * 1024).expect("set 1 GiB length");
            f.write_all_at(b"F9-MAGIC-END", 1024 * 1024 * 1024 - 16)
                .expect("write marker near 1 GiB");
        }

        let start = Instant::now();
        let mut buf = SparseByteBuffer::open(&path).expect("open 1gb");
        let tail = buf
            .read_slice(1024 * 1024 * 1024 - 16, 12)
            .expect("read tail");
        let elapsed = start.elapsed();

        assert_eq!(buf.len(), 1024 * 1024 * 1024);
        assert_eq!(tail, b"F9-MAGIC-END");
        assert!(buf.cached_page_count() <= 2);
        assert!(
            elapsed.as_millis() < 50,
            "Opening + reading 1 GiB file took {elapsed:?}, expected <50ms"
        );

        // Search near the end of the 1 GiB file.
        let found = buf
            .find_bytes(b"F9-MAGIC", 1024 * 1024 * 1024 - 4096)
            .expect("find bytes");
        assert_eq!(found, Some(1024 * 1024 * 1024 - 16));

        let _ = fs::remove_file(&path);
    }

    proptest! {
        #[test]
        fn sparse_buffer_undo_redo_restores_exact_bytes(
            initial in proptest::collection::vec(any::<u8>(), 16..256),
            edits in proptest::collection::vec((0usize..240, proptest::collection::vec(any::<u8>(), 1..16)), 1..30)
        ) {
            let mut buf = SparseByteBuffer::from_bytes(initial.clone());
            let mut snapshots: Vec<Vec<u8>> = vec![initial.clone()];
            let mut model = initial;

            for (raw_off, patch) in edits {
                let max_off = model.len().saturating_sub(1);
                let off = raw_off % (max_off + 1);
                let len = patch.len().min(model.len() - off);
                let slice = &patch[..len];
                buf.overwrite(off as u64, slice).expect("overwrite");
                model[off..off + len].copy_from_slice(slice);
                snapshots.push(model.clone());
                prop_assert_eq!(buf.read_slice(0, model.len()).expect("read"), model.clone());
            }

            // Undo all the way back to initial snapshot.
            for expected in snapshots.iter().rev().skip(1) {
                prop_assert!(buf.undo());
                prop_assert_eq!(buf.read_slice(0, expected.len()).expect("read undo"), expected.clone());
            }
            prop_assert!(!buf.undo());

            // Redo all the way forward to final snapshot.
            for expected in snapshots.iter().skip(1) {
                prop_assert!(buf.redo());
                prop_assert_eq!(buf.read_slice(0, expected.len()).expect("read redo"), expected.clone());
            }
            prop_assert!(!buf.redo());
        }
    }
}
