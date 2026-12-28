//! Lines of a text that is too large to hold, read through a [`SparseByteBuffer`].
//!
//! A line ends after a line feed. A segment without one ends a line too, so that no line is
//! longer than two segments, and where the lines are does not depend on where reading starts.

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use f9_contracts::wake::wake;

use crate::rope_doc::TextEncoding;
use crate::sparse_buffer::SparseByteBuffer;

/// Bytes between the forced line ends of a text without line feeds.
pub const SEGMENT: u64 = 16 * 1024;
/// The most line starts the index keeps, however long the text is.
const CHECKPOINTS: usize = 4096;
/// Lines the index counts between two wakes of the app.
const REPORTED_LINES: u64 = 100_000;

/// Consecutive lines: line `i` runs from `starts[i]` to the next start, the last one to `end`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineBlock {
    pub starts: Vec<u64>,
    pub end: u64,
    /// The last line of the block is the last line of the text.
    pub at_end: bool,
}

/// Finds and decodes the lines of a text in one encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextLines {
    encoding: TextEncoding,
}

impl TextLines {
    #[must_use]
    pub const fn new(encoding: TextEncoding) -> Self {
        Self { encoding }
    }

    #[must_use]
    pub const fn encoding(self) -> TextEncoding {
        self.encoding
    }

    const fn unit(self) -> u64 {
        match self.encoding {
            TextEncoding::Utf16Le | TextEncoding::Utf16Be => 2,
            _ => 1,
        }
    }

    /// Where the first line starts: behind a byte order mark.
    pub fn first(self, buffer: &mut SparseByteBuffer) -> io::Result<u64> {
        let mark: &[u8] = match self.encoding {
            TextEncoding::Utf8 | TextEncoding::Utf8Bom => &[0xEF, 0xBB, 0xBF],
            TextEncoding::Utf16Le => &[0xFF, 0xFE],
            TextEncoding::Utf16Be => &[0xFE, 0xFF],
            _ => return Ok(0),
        };
        let found = buffer.read_slice(0, mark.len())? == mark;
        Ok(if found { mark.len() as u64 } else { 0 })
    }

    /// Where the lines ending inside `chunk`, which was read at `base`, end.
    fn feed_ends(self, chunk: &[u8], base: u64) -> impl DoubleEndedIterator<Item = u64> + '_ {
        let unit = if self.unit() == 2 { 2 } else { 1 };
        let feed: &[u8] = match self.encoding {
            TextEncoding::Utf16Le => &[0x0A, 0x00],
            TextEncoding::Utf16Be => &[0x00, 0x0A],
            _ => &[0x0A],
        };
        chunk
            .chunks_exact(unit)
            .enumerate()
            .filter(move |(_, found)| *found == feed)
            .map(move |(at, _)| base + ((at + 1) * unit) as u64)
    }

    /// Moves a forced line end forward so that it does not cut a character in two.
    fn on_character(self, buffer: &mut SparseByteBuffer, at: u64) -> io::Result<u64> {
        let next = buffer.read_slice(at, 3)?;
        let skip = match self.encoding {
            TextEncoding::Utf8 | TextEncoding::Utf8Bom => next
                .iter()
                .take_while(|byte| (**byte & 0xC0) == 0x80)
                .count(),
            TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
                let high = if self.encoding == TextEncoding::Utf16Le {
                    next.get(1)
                } else {
                    next.first()
                };
                // The second half of a surrogate pair stays with the first.
                if high.is_some_and(|byte| (0xDC..=0xDF).contains(byte)) {
                    2
                } else {
                    0
                }
            }
            _ => 0,
        };
        Ok(at + skip as u64)
    }

    /// Calls `each` with the start of every line after the one starting at `from`, in order, for
    /// as long as it returns true.
    pub fn walk(
        self,
        buffer: &mut SparseByteBuffer,
        from: u64,
        mut each: impl FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let first = self.first(buffer)?;
        let len = buffer.len();
        let mut at = from.max(first);
        let segment_start = (at / SEGMENT * SEGMENT).max(first);
        let before = buffer.read_slice(segment_start, to_len(at.saturating_sub(segment_start)))?;
        // Whether the segment holding `at` has had no line feed yet.
        let mut unfed = self.feed_ends(&before, segment_start).next().is_none();
        while at < len {
            let boundary = at / SEGMENT * SEGMENT + SEGMENT;
            let chunk = buffer.read_slice(at, to_len(boundary.min(len) - at))?;
            if chunk.is_empty() {
                break;
            }
            for end in self.feed_ends(&chunk, at) {
                unfed = false;
                if !each(end) {
                    return Ok(());
                }
            }
            if unfed && boundary < len {
                let forced = self.on_character(buffer, boundary)?;
                if forced > from && forced < len && !each(forced) {
                    return Ok(());
                }
            }
            unfed = true;
            at = boundary;
        }
        Ok(())
    }

    /// The start of the line holding the byte `offset`.
    pub fn start_of(self, buffer: &mut SparseByteBuffer, offset: u64) -> io::Result<u64> {
        let first = self.first(buffer)?;
        let len = buffer.len();
        let mut offset = offset.min(len).max(first);
        loop {
            offset -= offset % self.unit();
            let boundary = offset / SEGMENT * SEGMENT;
            let low = boundary.saturating_sub(SEGMENT).max(first);
            let chunk = buffer.read_slice(low, to_len(offset.saturating_sub(low)))?;
            if let Some(end) = self.feed_ends(&chunk, low).next_back() {
                return Ok(end);
            }
            if boundary < SEGMENT || boundary <= first {
                return Ok(first);
            }
            let forced = self.on_character(buffer, boundary)?;
            if forced <= offset && forced < len {
                return Ok(forced);
            }
            offset = boundary - 1;
        }
    }

    /// The lines from the line start `from`: at most `max_lines`, and past `min_lines` no more
    /// than `max_bytes` of them.
    pub fn lines_from(
        self,
        buffer: &mut SparseByteBuffer,
        from: u64,
        max_lines: usize,
        min_lines: usize,
        max_bytes: u64,
    ) -> io::Result<LineBlock> {
        let mut block = LineBlock {
            starts: vec![from],
            end: buffer.len(),
            at_end: true,
        };
        self.walk(buffer, from, |start| {
            let count = block.starts.len();
            if count >= max_lines || (count >= min_lines && start - from >= max_bytes) {
                (block.end, block.at_end) = (start, false);
                return false;
            }
            block.starts.push(start);
            true
        })?;
        Ok(block)
    }

    /// The start of the line `count` lines before the line start `start`, or of the first line.
    /// It goes back less far once `max_bytes` are passed.
    pub fn line_before(
        self,
        buffer: &mut SparseByteBuffer,
        start: u64,
        count: usize,
        max_bytes: u64,
    ) -> io::Result<u64> {
        let first = self.first(buffer)?;
        if count == 0 || start <= first {
            return Ok(start.max(first));
        }
        let mut back = (count as u64).saturating_mul(128).min(max_bytes).max(1);
        loop {
            let from = self.start_of(buffer, start.saturating_sub(back).max(first))?;
            let mut starts = VecDeque::from([from]);
            self.walk(buffer, from, |found| {
                if found >= start {
                    return false;
                }
                if starts.len() == count {
                    starts.pop_front();
                }
                starts.push_back(found);
                true
            })?;
            if starts.len() == count || from == first || back >= max_bytes {
                return Ok(starts.front().copied().unwrap_or(first));
            }
            back = back.saturating_mul(4).min(max_bytes);
        }
    }

    /// The text of the line from `start` to `end`, without its line ending.
    pub fn line(self, buffer: &mut SparseByteBuffer, start: u64, end: u64) -> io::Result<String> {
        let raw = buffer.read_slice(start, to_len(end.saturating_sub(start)))?;
        let mut line = self.encoding.decode(&raw);
        if line.ends_with('\n') {
            line.pop();
        }
        if line.ends_with('\r') {
            line.pop();
        }
        Ok(line)
    }

    /// The text of every line of `block`.
    pub fn decode(
        self,
        buffer: &mut SparseByteBuffer,
        block: &LineBlock,
    ) -> io::Result<Vec<String>> {
        let ends = block.starts.iter().skip(1).chain([&block.end]);
        block
            .starts
            .iter()
            .zip(ends)
            .map(|(&start, &end)| self.line(buffer, start, end))
            .collect()
    }
}

fn to_len(bytes: u64) -> usize {
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

#[derive(Debug)]
struct Counted {
    /// The start of every `stride`th line.
    checkpoints: Vec<u64>,
    stride: u64,
    lines: u64,
    /// The start of the last line counted.
    reached: u64,
    done: bool,
}

/// The line numbers of a text, counted on a thread of its own in constant memory.
#[derive(Debug)]
pub struct LineIndex {
    counted: Arc<Mutex<Counted>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for LineIndex {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn lock(counted: &Mutex<Counted>) -> MutexGuard<'_, Counted> {
    counted
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl LineIndex {
    /// Starts counting the lines of `buffer`, which the thread reads by itself.
    #[must_use]
    pub fn spawn(lines: TextLines, mut buffer: SparseByteBuffer) -> Self {
        let first = lines.first(&mut buffer).unwrap_or(0);
        let counted = Arc::new(Mutex::new(Counted {
            checkpoints: vec![first],
            stride: 1,
            lines: 1,
            reached: first,
            done: false,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let (shared, stop) = (Arc::clone(&counted), Arc::clone(&cancel));
        thread::spawn(move || {
            let _ = lines.walk(&mut buffer, first, |start| {
                let mut counted = lock(&shared);
                if counted.lines % counted.stride == 0 {
                    counted.checkpoints.push(start);
                    if counted.checkpoints.len() > CHECKPOINTS {
                        let mut index = 0;
                        counted.checkpoints.retain(|_| {
                            index += 1;
                            index % 2 == 1
                        });
                        counted.stride *= 2;
                    }
                }
                counted.lines += 1;
                counted.reached = start;
                if counted.lines % REPORTED_LINES == 0 {
                    drop(counted);
                    wake();
                }
                !stop.load(Ordering::Relaxed)
            });
            lock(&shared).done = true;
            wake();
        });
        Self { counted, cancel }
    }

    /// The lines counted so far, and whether that is all of them.
    #[must_use]
    pub fn lines(&self) -> (u64, bool) {
        let counted = lock(&self.counted);
        (counted.lines, counted.done)
    }

    /// The start of the last line counted so far.
    #[must_use]
    pub fn reached(&self) -> u64 {
        lock(&self.counted).reached
    }

    /// The number, from zero, of the line starting at `start`, once the count has passed it.
    #[must_use]
    pub fn number_of(
        &self,
        lines: TextLines,
        buffer: &mut SparseByteBuffer,
        start: u64,
    ) -> Option<u64> {
        let (mut number, from) = {
            let counted = lock(&self.counted);
            if !counted.done && counted.reached < start {
                return None;
            }
            let at = counted.checkpoints.partition_point(|&at| at <= start);
            let at = at.checked_sub(1)?;
            (at as u64 * counted.stride, counted.checkpoints[at])
        };
        if from < start {
            lines
                .walk(buffer, from, |found| {
                    number += 1;
                    found < start
                })
                .ok()?;
        }
        Some(number)
    }

    /// The start of line `number`, counted from zero, or of the last line. `None` until the
    /// count has reached it.
    #[must_use]
    pub fn start_of(
        &self,
        lines: TextLines,
        buffer: &mut SparseByteBuffer,
        number: u64,
    ) -> Option<u64> {
        let (mut left, mut start) = {
            let counted = lock(&self.counted);
            if !counted.done && counted.lines <= number {
                return None;
            }
            let number = number.min(counted.lines - 1);
            let at = usize::try_from(number / counted.stride).ok()?;
            let at = at.min(counted.checkpoints.len() - 1);
            (number - at as u64 * counted.stride, counted.checkpoints[at])
        };
        if left > 0 {
            lines
                .walk(buffer, start, |found| {
                    start = found;
                    left -= 1;
                    left > 0
                })
                .ok()?;
        }
        Some(start)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use proptest::prelude::*;

    use super::*;

    fn all_lines(lines: TextLines, buffer: &mut SparseByteBuffer) -> Vec<u64> {
        let first = lines.first(buffer).expect("first");
        lines
            .lines_from(buffer, first, usize::MAX, 0, u64::MAX)
            .expect("lines")
            .starts
    }

    fn check(encoding: TextEncoding, bytes: &[u8]) {
        let lines = TextLines::new(encoding);
        let mut buffer = SparseByteBuffer::from_bytes(bytes.to_vec());
        let starts = all_lines(lines, &mut buffer);
        let step = (bytes.len() / 97).max(1);
        for offset in (0..bytes.len()).step_by(step) {
            let at = starts.partition_point(|&start| start <= offset as u64);
            assert_eq!(
                lines.start_of(&mut buffer, offset as u64).expect("start"),
                starts[at.saturating_sub(1)],
                "offset {offset}"
            );
        }
        for at in (0..starts.len()).step_by((starts.len() / 13).max(1)) {
            let block = lines
                .lines_from(&mut buffer, starts[at], 3, 0, u64::MAX)
                .expect("block");
            assert_eq!(block.starts, starts[at..(at + 3).min(starts.len())]);
            assert_eq!(block.at_end, at + 3 >= starts.len());
            assert_eq!(
                lines
                    .line_before(&mut buffer, starts[at], 5, u64::MAX)
                    .expect("before"),
                starts[at.saturating_sub(5)]
            );
        }
        let longest = starts
            .iter()
            .skip(1)
            .chain([&(bytes.len() as u64)])
            .zip(&starts)
            .map(|(end, start)| end - start)
            .max();
        assert!(longest.is_some_and(|longest| longest <= 2 * SEGMENT + 3));

        let index = LineIndex::spawn(lines, buffer.reader().expect("reader"));
        let waited = Instant::now();
        while !index.lines().1 && waited.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(index.lines(), (starts.len() as u64, true));
        for at in (0..starts.len()).step_by((starts.len() / 11).max(1)) {
            let number = at as u64;
            assert_eq!(
                index.number_of(lines, &mut buffer, starts[at]),
                Some(number)
            );
            assert_eq!(index.start_of(lines, &mut buffer, number), Some(starts[at]));
        }
        assert_eq!(
            index.start_of(lines, &mut buffer, u64::MAX),
            starts.last().copied()
        );
    }

    #[test]
    fn lines_are_the_same_from_wherever_they_are_read() {
        let segment = usize::try_from(SEGMENT).expect("segment");
        let mut text = "short\r\nlines\n".repeat(4000);
        text.push_str(&"é".repeat(3 * segment));
        text.push('\n');
        text.push_str(&"x".repeat(2 * segment));
        check(TextEncoding::Utf8, text.as_bytes());
        let mut wide = vec![0xFF, 0xFE];
        wide.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        check(TextEncoding::Utf16Le, &wide);
        check(TextEncoding::Utf8, b"one\ntwo\n");
        check(TextEncoding::Utf8, &[]);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]
        #[test]
        fn forced_line_ends_agree_in_both_directions(
            runs in proptest::collection::vec((0usize..40_000, any::<bool>()), 1..8)
        ) {
            let mut bytes = Vec::new();
            for (length, fed) in runs {
                bytes.resize(bytes.len() + length, b'a');
                if fed {
                    bytes.push(b'\n');
                }
            }
            check(TextEncoding::CP1252, &bytes);
        }
    }
}
