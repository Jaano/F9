//! The Viewer of a file too large to hold: a window of lines that follows the view, line numbers
//! counted in the background, and search and copy that read the file.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use f9_contracts::wake::wake;
use f9_core::{DocumentSearchQuery, search_document_text};
use f9_mod_doc::{LineBlock, LineIndex, SparseByteBuffer, TextEncoding, TextLines};
use f9_tui::{DocumentMode, DocumentViewState, LineWindow, TuiShell};

use super::Documents;
use crate::background::PASSIVE_GRACE;
use crate::context::Context;

/// A window holds this many lines, fewer when they are long, but never fewer than the second.
const WINDOW_LINES: usize = 1200;
const FEWEST_LINES: usize = 200;
const WINDOW_BYTES: u64 = 2 * 1024 * 1024;
/// The window is moved when the view comes this close to one of its ends.
const MARGIN: usize = 300;
/// Lines shown above a line the view jumps to.
const LINES_ABOVE: usize = 4;
const SEARCHED_LINES: usize = 4000;
const SEARCHED_BYTES: u64 = 256 * 1024;
const COPY_LIMIT: u64 = 16 * 1024 * 1024;

/// A place in the file: the byte its line starts at and the characters before it in the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TextPosition {
    line: u64,
    column: usize,
}

/// The line at the top of the view and the place of the cursor.
#[derive(Debug, Clone, Copy)]
struct Place {
    top: u64,
    cursor: TextPosition,
}

#[derive(Debug)]
pub(crate) struct LargeText {
    lines: TextLines,
    index: LineIndex,
    /// A line, counted from one, asked for before the count had reached it.
    wanted_line: Option<u64>,
    search: Option<Search>,
    /// The end of the selection the cursor is not on, and the byte of the view it is shown at.
    anchor: Option<(usize, TextPosition)>,
    /// Where the view was when the grep filter or the hex view took its place.
    left_at: Option<Place>,
    pub(super) showing_hex: bool,
}

impl LargeText {
    fn new(lines: TextLines, buffer: &SparseByteBuffer) -> io::Result<Self> {
        Ok(Self {
            lines,
            index: LineIndex::spawn(lines, buffer.reader()?),
            wanted_line: None,
            search: None,
            anchor: None,
            left_at: None,
            showing_hex: false,
        })
    }

    fn position_of(doc: &DocumentViewState, byte: usize) -> Option<TextPosition> {
        let window = doc.window.as_ref()?;
        let line = doc
            .line_byte_starts
            .partition_point(|&start| start <= byte)
            .checked_sub(1)?;
        let within = byte - doc.line_byte_starts[line];
        Some(TextPosition {
            line: *window.offsets.get(line)?,
            column: doc.lines[line]
                .char_indices()
                .take_while(|&(at, _)| at < within)
                .count(),
        })
    }

    /// The byte of the view showing `position`, or the end of the view it lies beyond.
    fn byte_of(doc: &DocumentViewState, position: TextPosition) -> usize {
        let Some(window) = &doc.window else {
            return 0;
        };
        let after = window
            .offsets
            .partition_point(|&start| start <= position.line);
        let Some(line) = after.checked_sub(1) else {
            return 0;
        };
        let text = &doc.lines[line];
        let column = if window.offsets[line] == position.line {
            position.column
        } else {
            usize::MAX
        };
        let within = text
            .char_indices()
            .nth(column)
            .map_or(text.len(), |(at, _)| at);
        doc.line_byte_starts[line] + within
    }

    fn place(doc: &DocumentViewState) -> Option<Place> {
        let offsets = &doc.window.as_ref()?.offsets;
        Some(Place {
            top: *offsets.get(doc.scroll_top)?,
            cursor: TextPosition {
                line: *offsets.get(doc.cursor_line)?,
                column: doc.cursor_col,
            },
        })
    }

    /// Fills `doc` with the lines around `place`.
    fn load(
        &mut self,
        buffer: &mut SparseByteBuffer,
        doc: &mut DocumentViewState,
        place: Place,
    ) -> io::Result<()> {
        let lines = self.lines;
        let from = lines.line_before(buffer, place.top, MARGIN, WINDOW_BYTES / 2)?;
        let block = lines.lines_from(buffer, from, WINDOW_LINES, FEWEST_LINES, WINDOW_BYTES)?;
        let text = lines.decode(buffer, &block)?.join("\n");
        let window = LineWindow {
            first_line: self.index.number_of(lines, buffer, from),
            at_start: from <= lines.first(buffer)?,
            at_end: block.at_end,
            offsets: block.starts,
        };
        let line_of = |offset: u64| {
            window
                .offsets
                .partition_point(|&start| start <= offset)
                .saturating_sub(1)
        };
        let (top, cursor) = (line_of(place.top), line_of(place.cursor.line));
        if let Some(old) = &doc.window {
            let moved = |offsets: &[u64], start: Option<&u64>| {
                let at = offsets.binary_search(start?).ok()?;
                isize::try_from(at).ok()
            };
            let dropped = moved(&old.offsets, window.offsets.first())
                .or_else(|| moved(&window.offsets, old.offsets.first()).map(|at| -at));
            match dropped {
                Some(dropped) => doc.shift_positions(dropped),
                None => doc.forget_positions(),
            }
        }
        doc.set_text(&text);
        doc.total_bytes = buffer.len();
        doc.window = Some(window);
        doc.scroll_top = top.min(doc.lines.len().saturating_sub(1));
        doc.cursor_line = cursor.min(doc.lines.len().saturating_sub(1));
        doc.cursor_col = place
            .cursor
            .column
            .min(doc.lines[doc.cursor_line].chars().count());
        self.anchor = self.anchor.map(|(_, position)| {
            let byte = Self::byte_of(doc, position);
            (byte, position)
        });
        doc.selection_anchor = self.anchor.map(|(byte, _)| byte);
        Ok(())
    }

    /// Remembers a selection the view has made or dropped.
    fn keep_anchor(&mut self, doc: &DocumentViewState) {
        self.anchor = doc.selection_anchor.and_then(|byte| match self.anchor {
            Some((shown, position)) if shown == byte => Some((shown, position)),
            _ => Self::position_of(doc, byte).map(|position| (byte, position)),
        });
    }

    /// Moves the window when the view has come near one of its ends.
    fn follow(
        &mut self,
        buffer: &mut SparseByteBuffer,
        doc: &mut DocumentViewState,
        rows: usize,
    ) -> io::Result<()> {
        self.keep_anchor(doc);
        let Some(window) = &doc.window else {
            return Ok(());
        };
        let count = doc.lines.len();
        let margin = MARGIN.min(count / 4);
        let low = doc.scroll_top.min(doc.cursor_line);
        let high = (doc.scroll_top + rows).max(doc.cursor_line + 1);
        let near = (!window.at_start && low < margin) || (!window.at_end && high + margin > count);
        match Self::place(doc) {
            Some(place) if near => self.load(buffer, doc, place),
            _ => Ok(()),
        }
    }

    /// Shows `position` a few lines below the top.
    fn jump(
        &mut self,
        buffer: &mut SparseByteBuffer,
        doc: &mut DocumentViewState,
        position: TextPosition,
    ) -> io::Result<()> {
        let top = self
            .lines
            .line_before(buffer, position.line, LINES_ABOVE, WINDOW_BYTES)?;
        self.anchor = None;
        self.load(
            buffer,
            doc,
            Place {
                top,
                cursor: position,
            },
        )?;
        doc.show_cursor(LINES_ABOVE);
        Ok(())
    }

    fn selection(
        &self,
        buffer: &mut SparseByteBuffer,
        doc: &DocumentViewState,
    ) -> Option<Result<String, String>> {
        doc.selection_anchor?;
        let (_, anchor) = self.anchor?;
        let cursor = Self::place(doc)?.cursor;
        let (start, end) = (anchor.min(cursor), anchor.max(cursor));
        if start == end {
            return None;
        }
        if end.line - start.line > COPY_LIMIT {
            return Some(Err("The selection is larger than 16 MiB".to_owned()));
        }
        Some(text_between(self.lines, buffer, start, end).map_err(|error| error.to_string()))
    }
}

fn text_between(
    lines: TextLines,
    buffer: &mut SparseByteBuffer,
    start: TextPosition,
    end: TextPosition,
) -> io::Result<String> {
    let mut starts = vec![start.line];
    let mut after = buffer.len();
    lines.walk(buffer, start.line, |line| {
        if line > end.line {
            after = line;
            return false;
        }
        starts.push(line);
        true
    })?;
    let mut texts = lines.decode(
        buffer,
        &LineBlock {
            starts,
            end: after,
            at_end: false,
        },
    )?;
    let cut = |text: &str, column: usize| {
        text.char_indices()
            .nth(column)
            .map_or(text.len(), |(at, _)| at)
    };
    if let Some(last) = texts.last_mut() {
        last.truncate(cut(last, end.column));
    }
    if let Some(first) = texts.first_mut() {
        first.drain(..cut(first, start.column));
    }
    Ok(texts.join("\n"))
}

#[derive(Debug)]
enum Found {
    Match {
        start: TextPosition,
        end: TextPosition,
        wrapped: bool,
    },
    Nothing,
    Failed(String),
}

/// A search running on its own thread; dropping it stops it.
#[derive(Debug)]
struct Search {
    found: mpsc::Receiver<Found>,
    cancel: Arc<AtomicBool>,
    searched: Arc<AtomicU64>,
    pattern: String,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct Searcher {
    lines: TextLines,
    buffer: SparseByteBuffer,
    query: DocumentSearchQuery,
    cursor: TextPosition,
    forward: bool,
    cancel: Arc<AtomicBool>,
    searched: Arc<AtomicU64>,
}

/// Lines read for one step of a search, as one text.
struct Step {
    block: LineBlock,
    text: String,
    /// The byte of `text` each line starts at.
    starts: Vec<usize>,
}

impl Searcher {
    fn step(&mut self, block: LineBlock) -> io::Result<Step> {
        let decoded = self.lines.decode(&mut self.buffer, &block)?;
        let mut text = String::new();
        let mut starts = Vec::with_capacity(decoded.len());
        for (index, line) in decoded.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            starts.push(text.len());
            text.push_str(line);
        }
        Ok(Step {
            block,
            text,
            starts,
        })
    }

    fn position(step: &Step, byte: usize) -> TextPosition {
        let line = step
            .starts
            .partition_point(|&start| start <= byte)
            .saturating_sub(1);
        TextPosition {
            line: step.block.starts[line],
            column: step.text[step.starts[line]..byte].chars().count(),
        }
    }

    /// The match of `step` next to `from`, not looking around its ends.
    fn find(
        &self,
        step: &Step,
        from: usize,
    ) -> Result<Option<(TextPosition, TextPosition)>, String> {
        let found = search_document_text(&step.text, from, &self.query, self.forward)?;
        Ok(found.filter(|found| !found.wrapped).map(|found| {
            (
                Self::position(step, found.start_byte),
                Self::position(step, found.end_byte),
            )
        }))
    }

    fn cursor_byte(&self, step: &Step) -> usize {
        let line = step
            .block
            .starts
            .partition_point(|&start| start <= self.cursor.line)
            .saturating_sub(1);
        let text = &step.text[step.starts[line]..];
        let text = text.split('\n').next().unwrap_or_default();
        step.starts[line]
            + text
                .char_indices()
                .nth(self.cursor.column)
                .map_or(text.len(), |(at, _)| at)
    }

    fn report(&self, bytes: u64) -> bool {
        self.searched.fetch_add(bytes, Ordering::Relaxed);
        wake();
        !self.cancel.load(Ordering::Relaxed)
    }

    /// Searches from the line `from` down to the end, or to the line past `last`.
    fn down(
        &mut self,
        mut from: u64,
        last: u64,
        mut at_cursor: bool,
    ) -> Result<Option<(TextPosition, TextPosition)>, String> {
        let io = |error: io::Error| error.to_string();
        loop {
            let block = self
                .lines
                .lines_from(&mut self.buffer, from, SEARCHED_LINES, 2, SEARCHED_BYTES)
                .map_err(io)?;
            let mut step = self.step(block).map_err(io)?;
            let found = if at_cursor {
                let byte = self.cursor_byte(&step);
                self.find(&step, byte)?
            } else if from == self.lines.first(&mut self.buffer).map_err(io)? {
                // A search starts behind its position, so the first line gets one before it.
                step.text.insert(0, '\n');
                step.starts.iter_mut().for_each(|start| *start += 1);
                step.starts.insert(0, 0);
                step.block.starts.insert(0, from);
                self.find(&step, 0)?
            } else {
                self.find(&step, 0)?
            };
            at_cursor = false;
            if found.is_some() {
                return Ok(found);
            }
            // The last line is searched again, with the lines after it.
            let next = step.block.starts.last().copied().unwrap_or(from);
            if step.block.at_end || next > last || !self.report(next - from) {
                return Ok(None);
            }
            from = if next > from { next } else { step.block.end };
        }
    }

    /// Searches from the line `upper` up to the start, or to the line before `first_wanted`.
    fn up(
        &mut self,
        mut upper: u64,
        first_wanted: u64,
        mut at_cursor: bool,
    ) -> Result<Option<(TextPosition, TextPosition)>, String> {
        let io = |error: io::Error| error.to_string();
        let first = self.lines.first(&mut self.buffer).map_err(io)?;
        loop {
            let from = self
                .lines
                .line_before(&mut self.buffer, upper, SEARCHED_LINES, SEARCHED_BYTES)
                .map_err(io)?;
            let mut block = LineBlock {
                starts: vec![from],
                end: self.buffer.len(),
                at_end: true,
            };
            self.lines
                .walk(&mut self.buffer, from, |line| {
                    if line > upper {
                        (block.end, block.at_end) = (line, false);
                        return false;
                    }
                    block.starts.push(line);
                    true
                })
                .map_err(io)?;
            let step = self.step(block).map_err(io)?;
            let byte = if at_cursor {
                self.cursor_byte(&step)
            } else {
                step.text.len()
            };
            at_cursor = false;
            let found = self.find(&step, byte)?;
            if found.is_some() {
                return Ok(found);
            }
            if from <= first || from < first_wanted || !self.report(upper - from) {
                return Ok(None);
            }
            upper = from;
        }
    }

    fn run(&mut self) -> Result<Found, String> {
        let io = |error: io::Error| error.to_string();
        let found = |(start, end), wrapped| Found::Match {
            start,
            end,
            wrapped,
        };
        let cursor = self.cursor.line;
        if self.forward {
            if let Some(hit) = self.down(cursor, u64::MAX, true)? {
                return Ok(found(hit, false));
            }
            let first = self.lines.first(&mut self.buffer).map_err(io)?;
            Ok(self
                .down(first, cursor, false)?
                .map_or(Found::Nothing, |hit| found(hit, true)))
        } else {
            if let Some(hit) = self.up(cursor, 0, true)? {
                return Ok(found(hit, false));
            }
            let len = self.buffer.len();
            let last = self.lines.start_of(&mut self.buffer, len).map_err(io)?;
            Ok(self
                .up(last, cursor, false)?
                .map_or(Found::Nothing, |hit| found(hit, true)))
        }
    }
}

fn view_rows(cx: &Context, doc: &DocumentViewState) -> usize {
    let chrome = u16::from(doc.show_title_bar) + u16::from(doc.show_key_bar);
    usize::from(cx.shell.buffer().rows().saturating_sub(chrome)).max(1)
}

fn report(cx: &mut Context, error: impl std::fmt::Display) {
    cx.shell.report_error("Viewer", error.to_string());
}

#[allow(
    clippy::unused_self,
    reason = "components are called through their instance"
)]
impl Documents {
    /// Shows the text of the large file in `doc`, at the place the view had left.
    pub(super) fn show_large_text(
        &mut self,
        doc: &mut DocumentViewState,
        encoding: TextEncoding,
    ) -> io::Result<()> {
        let Some(buffer) = self.doc.sparse.as_mut() else {
            return Ok(());
        };
        let lines = TextLines::new(encoding);
        let kept = self.doc.large.take();
        let place = kept
            .as_ref()
            .and_then(|large| large.left_at)
            .or_else(|| LargeText::place(doc));
        // Edited bytes may have moved the line ends.
        let edited = buffer.can_undo() || buffer.can_redo();
        let mut large = match kept {
            Some(large) if large.lines == lines && !edited => large,
            _ => Box::new(LargeText::new(lines, buffer)?),
        };
        let first = lines.first(buffer)?;
        let mut place = place.unwrap_or(Place {
            top: first,
            cursor: TextPosition {
                line: first,
                column: 0,
            },
        });
        place.top = lines.start_of(buffer, place.top)?;
        place.cursor.line = lines.start_of(buffer, place.cursor.line)?;
        (large.left_at, large.anchor, large.showing_hex) = (None, None, false);
        doc.window = None;
        large.load(buffer, doc, place)?;
        self.doc.large = Some(large);
        Ok(())
    }

    /// Use before the grep filter or the hex view replaces the text of a large file.
    pub(super) fn leave_large_text(&mut self, doc: &mut DocumentViewState, to_hex: bool) {
        let Some(large) = self.doc.large.as_mut() else {
            return;
        };
        if let Some(place) = LargeText::place(doc) {
            large.left_at = Some(place);
        }
        large.showing_hex = to_hex;
        large.wanted_line = None;
        large.search = None;
        doc.searching = false;
        if !to_hex {
            doc.window = None;
        }
    }

    /// Runs `act` on the shown text of a large file.
    fn on_large(
        &mut self,
        cx: &mut Context,
        act: impl FnOnce(
            &mut LargeText,
            &mut SparseByteBuffer,
            &mut DocumentViewState,
        ) -> io::Result<()>,
    ) {
        let (Some(large), Some(buffer), Some(doc)) = (
            self.doc.large.as_mut(),
            self.doc.sparse.as_mut(),
            cx.shell.document_mut(),
        ) else {
            return;
        };
        if doc.window.is_none() || doc.mode != DocumentMode::Viewer {
            return;
        }
        let result = act(large, buffer, doc);
        if let Err(error) = result {
            report(cx, error);
        }
    }

    pub(super) fn follow_large_view(&mut self, cx: &mut Context) {
        let Some(rows) = cx.shell.document().map(|doc| view_rows(cx, doc)) else {
            return;
        };
        self.on_large(cx, |large, buffer, doc| large.follow(buffer, doc, rows));
    }

    /// `Home` and `End` of a large file.
    pub(super) fn show_large_edge(&mut self, cx: &mut Context, end: bool) {
        let Some(rows) = cx.shell.document().map(|doc| view_rows(cx, doc)) else {
            return;
        };
        self.on_large(cx, |large, buffer, doc| {
            let lines = large.lines;
            let place = if end {
                let len = buffer.len();
                let last = lines.start_of(buffer, len)?;
                Place {
                    top: lines.line_before(buffer, last, rows - 1, WINDOW_BYTES)?,
                    cursor: TextPosition {
                        line: last,
                        column: doc.cursor_col,
                    },
                }
            } else {
                let first = lines.first(buffer)?;
                Place {
                    top: first,
                    cursor: TextPosition {
                        line: first,
                        column: 0,
                    },
                }
            };
            large.anchor = None;
            large.load(buffer, doc, place)?;
            if end {
                doc.show_end(rows);
            } else {
                doc.show_start();
            }
            Ok(())
        });
    }

    /// Shows the line holding the byte `offset` of a large file.
    pub(super) fn show_large_byte(&mut self, cx: &mut Context, offset: u64) {
        self.on_large(cx, |large, buffer, doc| {
            let line = large.lines.start_of(buffer, offset)?;
            large.jump(buffer, doc, TextPosition { line, column: 0 })
        });
    }

    /// Goes to line `number` of a large file, now or once the count has reached it.
    pub(super) fn goto_large_line(&mut self, cx: &mut Context, number: u64) {
        let Some(large) = self.doc.large.as_mut() else {
            return;
        };
        large.wanted_line = Some(number.max(1));
        let until = Instant::now() + cx.task_grace.min(PASSIVE_GRACE);
        while self.apply_wanted_line(cx) && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Returns whether a wanted line is still being counted.
    fn apply_wanted_line(&mut self, cx: &mut Context) -> bool {
        let Some(number) = self.doc.large.as_ref().and_then(|large| large.wanted_line) else {
            return false;
        };
        let mut waiting = None;
        self.on_large(cx, |large, buffer, doc| {
            if let Some(line) = large.index.start_of(large.lines, buffer, number - 1) {
                large.wanted_line = None;
                large.jump(buffer, doc, TextPosition { line, column: 0 })
            } else {
                waiting = Some(large.index.reached().saturating_mul(100) / buffer.len().max(1));
                Ok(())
            }
        });
        if let Some(percent) = waiting {
            cx.shell
                .set_status(format!("Looking for line {number}: {percent}%"));
        }
        waiting.is_some()
    }

    pub(super) fn search_large(
        &mut self,
        cx: &mut Context,
        query: DocumentSearchQuery,
        forward: bool,
    ) -> Result<(), String> {
        let (Some(large), Some(buffer), Some(doc)) = (
            self.doc.large.as_mut(),
            self.doc.sparse.as_ref(),
            cx.shell.document_mut(),
        ) else {
            return Ok(());
        };
        let Some(place) = LargeText::place(doc) else {
            return Ok(());
        };
        let (cancel, searched) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
        );
        let (sender, found) = mpsc::channel();
        large.search = Some(Search {
            found,
            cancel: Arc::clone(&cancel),
            searched: Arc::clone(&searched),
            pattern: query.pattern.clone(),
        });
        doc.searching = true;
        let mut job = Searcher {
            lines: large.lines,
            buffer: buffer.reader().map_err(|error| error.to_string())?,
            query,
            cursor: place.cursor,
            forward,
            cancel,
            searched,
        };
        thread::spawn(move || {
            let found = job.run().unwrap_or_else(Found::Failed);
            let _ = sender.send(found);
            wake();
        });
        self.take_search_result(cx, cx.task_grace.min(PASSIVE_GRACE));
        Ok(())
    }

    fn take_search_result(&mut self, cx: &mut Context, wait: Duration) {
        let Some(large) = self.doc.large.as_mut() else {
            return;
        };
        let Some(search) = large.search.as_ref() else {
            return;
        };
        let pattern = search.pattern.clone();
        let found = match search.found.recv_timeout(wait) {
            Ok(found) => found,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let len = self.doc.sparse.as_ref().map_or(1, SparseByteBuffer::len);
                let percent = (search.searched.load(Ordering::Relaxed).saturating_mul(100)
                    / len.max(1))
                .min(99);
                cx.shell
                    .set_status(format!("Searching '{pattern}': {percent}% (Esc stops)"));
                return;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Found::Nothing,
        };
        large.search = None;
        if let Some(doc) = cx.shell.document_mut() {
            doc.searching = false;
        }
        match found {
            Found::Match {
                start,
                end,
                wrapped,
            } => {
                self.on_large(cx, |large, buffer, doc| {
                    large.jump(buffer, doc, start)?;
                    let byte = LargeText::byte_of(doc, end);
                    large.anchor = Some((byte, end));
                    doc.selection_anchor = Some(byte);
                    Ok(())
                });
                cx.shell.set_status(if wrapped {
                    format!("Matched '{pattern}' (wrapped)")
                } else {
                    format!("Matched '{pattern}'")
                });
            }
            Found::Nothing => cx
                .shell
                .report_error("Search", format!("Not found: '{pattern}'")),
            Found::Failed(error) => cx
                .shell
                .report_error("Error", format!("Search error: {error}")),
        }
    }

    pub(super) fn cancel_large_search(&mut self, cx: &mut Context) {
        if let Some(large) = self.doc.large.as_mut() {
            large.search = None;
        }
        if let Some(doc) = cx.shell.document_mut() {
            doc.searching = false;
        }
        cx.shell.set_status("Search stopped");
    }

    /// The selected text of a large file, read from the file.
    pub(super) fn large_selection(&self, cx: &Context) -> Option<Result<String, String>> {
        let doc = cx.shell.document()?;
        doc.window.as_ref()?;
        let (large, buffer) = (self.doc.large.as_ref()?, self.doc.sparse.as_ref()?);
        match buffer.reader() {
            Ok(mut reader) => large.selection(&mut reader, doc),
            Err(error) => Some(Err(error.to_string())),
        }
    }

    /// Takes what the threads of a large file have found since the last frame.
    pub(crate) fn poll_large_text(&mut self, cx: &mut Context) {
        if self.doc.large.is_none() || cx.shell.document().is_none_or(|doc| doc.window.is_none()) {
            return;
        }
        let searching = self
            .doc
            .large
            .as_ref()
            .is_some_and(|large| large.search.is_some());
        if searching {
            self.take_search_result(cx, Duration::ZERO);
            cx.shell.render();
        }
        if self
            .doc
            .large
            .as_ref()
            .is_some_and(|large| large.wanted_line.is_some())
        {
            self.apply_wanted_line(cx);
            cx.shell.render();
        }
        let mut numbered = false;
        self.on_large(cx, |large, buffer, doc| {
            if let Some(window) = doc.window.as_mut()
                && window.first_line.is_none()
                && let Some(&start) = window.offsets.first()
            {
                window.first_line = large.index.number_of(large.lines, buffer, start);
                numbered = window.first_line.is_some();
            }
            Ok(())
        });
        if numbered {
            cx.shell.render();
        }
    }

    /// Says why a large file is not edited as text.
    pub(super) fn offer_large_hex(&mut self, cx: &mut Context) {
        cx.shell.dialogs_mut().push(TuiShell::large_file_dialog());
    }

    /// Opens the large file of the view in the hex editor.
    pub(crate) fn accept_large_file_hex(&mut self, cx: &mut Context) {
        if let Some(doc) = cx.shell.document_mut()
            && doc.mode == DocumentMode::Viewer
        {
            doc.hex_origin = DocumentMode::Editor;
            doc.mode = DocumentMode::Hex;
            self.enter_hex_view(cx);
            cx.shell.render();
        }
    }
}
