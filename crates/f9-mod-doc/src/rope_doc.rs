//! `RopeDocument` backed by `crop::Rope` (ADR-0002) with encoding detection/transcoding,
//! undo/redo history, O(1) immutable snapshots, and atomic saves.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crop::Rope;
use encoding_rs::{
    Encoding, IBM866, KOI8_R, SHIFT_JIS, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1251, WINDOWS_1252,
};

use crate::disk::{self, FileStamp};

/// Text encoding preserved across open/edit/save cycles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// A codepage that `encoding_rs` covers.
    Legacy(&'static Encoding),
    Cp437,
    Cp850,
}

impl TextEncoding {
    pub const CP1251: Self = Self::Legacy(WINDOWS_1251);
    pub const CP1252: Self = Self::Legacy(WINDOWS_1252);

    /// The encodings offered for selection.
    pub const CHOICES: [Self; 11] = [
        Self::Utf8,
        Self::Utf8Bom,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::CP1252,
        Self::CP1251,
        Self::Legacy(IBM866),
        Self::Legacy(KOI8_R),
        Self::Legacy(SHIFT_JIS),
        Self::Cp437,
        Self::Cp850,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Cp437 => "CP437",
            Self::Cp850 => "CP850",
            Self::Legacy(encoding) if encoding == WINDOWS_1251 => "CP1251",
            Self::Legacy(encoding) if encoding == WINDOWS_1252 => "CP1252",
            Self::Legacy(encoding) if encoding == IBM866 => "CP866",
            Self::Legacy(encoding) => encoding.name(),
        }
    }

    const fn bom(self) -> &'static [u8] {
        match self {
            Self::Utf8Bom => &[0xEF, 0xBB, 0xBF],
            Self::Utf16Le => &[0xFF, 0xFE],
            Self::Utf16Be => &[0xFE, 0xFF],
            _ => &[],
        }
    }

    /// The text of `raw` in this encoding.
    #[must_use]
    pub fn decode(self, raw: &[u8]) -> String {
        decode_as(raw, self)
    }

    /// Guesses the encoding of the start of a file, which may end inside a character.
    #[must_use]
    pub fn detect(raw: &[u8]) -> Self {
        unicode_encoding(raw)
            .or_else(|| {
                let cut = std::str::from_utf8(raw).err()?.error_len().is_none();
                cut.then_some(Self::Utf8)
            })
            .or_else(|| guess_codepage(raw))
            .unwrap_or(Self::CP1252)
    }

    /// The ANSI and OEM codepages of the user's locale.
    #[must_use]
    pub fn system_codepages() -> (Self, Self) {
        codepages_for(&f9_platform::user_locale())
    }
}

fn codepages_for(locale: &str) -> (TextEncoding, TextEncoding) {
    let mut parts = locale.split(['_', '-', '@']);
    let language = parts.next().unwrap_or("");
    let region = parts.next_back().unwrap_or("");
    match language {
        "az" | "be" | "bg" | "kk" | "ky" | "mk" | "mn" | "ru" | "sr" | "tt" | "uk" | "uz" => {
            (TextEncoding::CP1251, TextEncoding::Legacy(IBM866))
        }
        "ja" => (TextEncoding::Legacy(SHIFT_JIS), TextEncoding::Cp437),
        "en" if matches!(region, "US" | "PH" | "ZA" | "ZW") => {
            (TextEncoding::CP1252, TextEncoding::Cp437)
        }
        "" => (TextEncoding::CP1252, TextEncoding::Cp437),
        _ => (TextEncoding::CP1252, TextEncoding::Cp850),
    }
}

fn dos_table(encoding: TextEncoding) -> &'static [char; 256] {
    static CP437: OnceLock<[char; 256]> = OnceLock::new();
    static CP850: OnceLock<[char; 256]> = OnceLock::new();
    let (cell, codepage) = if encoding == TextEncoding::Cp437 {
        (&CP437, 437)
    } else {
        (&CP850, 850)
    };
    cell.get_or_init(|| {
        f9_platform::codepage_table(codepage)
            .unwrap_or_else(|| std::array::from_fn(|byte| char::from(byte as u8)))
    })
}

/// Line ending convention preserved on save.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
}

impl LineEnding {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditOp {
    offset: usize,
    removed: String,
    inserted: String,
    /// Encoding and line ending before and after an edit that changed them.
    format: Option<(Format, Format)>,
}

type Format = (TextEncoding, LineEnding);

/// UTF-8 rope text document backed by `crop::Rope` with encoding preservation and undo/redo.
#[derive(Debug, Clone)]
pub struct RopeDocument {
    path: Option<PathBuf>,
    /// State of the file at `path` when it was last read or written.
    stamp: Option<FileStamp>,
    rope: Rope,
    encoding: TextEncoding,
    line_ending: LineEnding,
    undo_stack: Vec<EditOp>,
    redo_stack: Vec<EditOp>,
    clean_depth: Option<usize>,
    /// Saves that are on disk but not yet where the file belongs.
    holds: usize,
    /// The file's bytes when the unedited text does not encode back into them.
    original: Option<Vec<u8>>,
    lossy: bool,
}

impl Default for RopeDocument {
    fn default() -> Self {
        Self::from_text("")
    }
}

impl RopeDocument {
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let (normalized, line_ending) = normalize_line_endings(text, LineEnding::Lf);
        Self {
            path: None,
            stamp: None,
            rope: Rope::from(normalized.as_str()),
            encoding: TextEncoding::Utf8,
            line_ending,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            clean_depth: Some(0),
            holds: 0,
            original: None,
            lossy: false,
        }
    }

    /// Detects BOM / UTF-8 / legacy encoding and decodes raw bytes into a [`RopeDocument`].
    #[must_use]
    pub fn from_raw_bytes(raw: &[u8]) -> Self {
        let (normalized, (encoding, line_ending)) = decode_lossless(raw, None, LineEnding::Lf);
        Self {
            path: None,
            stamp: None,
            rope: Rope::from(normalized.as_str()),
            encoding,
            line_ending,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            clean_depth: Some(0),
            holds: 0,
            original: None,
            lossy: false,
        }
    }

    /// Opens a text file from disk, auto-detecting encoding and line endings.
    ///
    /// # Errors
    /// Returns an `io::Error` if the file cannot be read.
    pub fn open(path: &Path) -> io::Result<Self> {
        // Taken first, so a change made while reading is noticed.
        let stamp = FileStamp::of(path);
        let raw = fs::read(path)?;
        let mut doc = Self::from_raw_bytes(&raw);
        doc.path = Some(path.to_path_buf());
        doc.stamp = stamp;
        Ok(doc)
    }

    /// Whether another program changed, replaced or removed the loaded file.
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
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub const fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    /// Use to change what [`Self::encode_bytes`] writes; the text stays as it is.
    pub fn set_encoding(&mut self, encoding: TextEncoding) {
        if self.encoding != encoding {
            self.encoding = encoding;
            self.clean_depth = None;
        }
    }

    /// Reads `raw` again as `encoding`, discarding the text and undo history. Returns `false`
    /// when bytes were lost; adding a missing byte-order mark on the next save loses none.
    pub fn reinterpret(&mut self, raw: &[u8], encoding: TextEncoding) -> bool {
        let decoded = decode_as(raw, encoding);
        let (text, line_ending) = normalize_line_endings(&decoded, self.line_ending);
        let encoded = encode_document(&text, (encoding, line_ending));
        let bom = encoding.bom();
        let exact =
            encoded.strip_prefix(bom).unwrap_or(&encoded) == raw.strip_prefix(bom).unwrap_or(raw);
        self.rope = Rope::from(text.as_str());
        (self.encoding, self.line_ending) = (encoding, line_ending);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.clean_depth = Some(0);
        self.original = (encoded != raw).then(|| raw.to_vec());
        self.lossy = !exact;
        exact
    }

    /// Whether reading the file lost bytes, so that it must not be edited.
    #[must_use]
    pub const fn is_lossy(&self) -> bool {
        self.lossy
    }

    #[must_use]
    pub const fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn set_line_ending(&mut self, line_ending: LineEnding) {
        self.line_ending = line_ending;
    }

    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.rope.byte_len()
    }

    #[must_use]
    pub fn line_count(&self) -> usize {
        self.rope.line_len().max(1)
    }

    /// Returns an O(1) immutable `crop::Rope` snapshot for background syntax highlighting or save.
    #[must_use]
    pub fn snapshot(&self) -> Rope {
        self.rope.clone()
    }

    #[must_use]
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// Returns the 0-based line slice (without trailing `\n`) if `line_idx` is in bounds.
    #[must_use]
    pub fn line_text(&self, line_idx: usize) -> Option<String> {
        if line_idx >= self.rope.line_len() {
            if line_idx == 0 && self.rope.byte_len() == 0 {
                return Some(String::new());
            }
            return None;
        }
        let s = self.rope.line(line_idx).to_string();
        Some(s.strip_suffix('\n').unwrap_or(&s).to_owned())
    }

    #[must_use]
    pub fn byte_of_line(&self, line_idx: usize) -> usize {
        if self.rope.line_len() == 0 {
            return 0;
        }
        let clamped = line_idx.min(self.rope.line_len());
        self.rope.byte_of_line(clamped)
    }

    #[must_use]
    pub fn line_of_byte(&self, byte_offset: usize) -> usize {
        let clamped = byte_offset.min(self.rope.byte_len());
        self.rope.line_of_byte(clamped)
    }

    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.holds > 0 || self.clean_depth != Some(self.undo_stack.len())
    }

    /// Use when a saved copy still has to be written back to its source: the text counts as
    /// unsaved until [`Self::release_unsaved`].
    pub fn hold_unsaved(&mut self) {
        self.holds += 1;
    }

    pub fn release_unsaved(&mut self) {
        self.holds = self.holds.saturating_sub(1);
    }

    pub fn mark_unsaved(&mut self) {
        self.clean_depth = None;
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Inserts UTF-8 `text` at `byte_offset` (clamped to nearest valid UTF-8 char boundary).
    pub fn insert(&mut self, byte_offset: usize, text: &str) {
        self.replace(byte_offset, byte_offset, text);
    }

    /// Deletes UTF-8 byte range `start..end` (clamped to char boundaries) and returns deleted text.
    pub fn delete(&mut self, start: usize, end: usize) -> String {
        self.replace(start, end, "")
    }

    /// Replaces a byte range as one undoable edit and returns its previous text.
    pub fn replace(&mut self, start: usize, end: usize, text: &str) -> String {
        let offset = self.clamp_char_boundary(start);
        let end = self.clamp_char_boundary(end).max(offset);
        let removed = self.rope.byte_slice(offset..end).to_string();
        if removed == text {
            return removed;
        }
        self.rope.replace(offset..end, text);
        self.push_edit(EditOp {
            offset,
            removed: removed.clone(),
            inserted: text.to_owned(),
            format: None,
        });
        removed
    }

    /// Use for hex edits: sets one byte of [`Self::encode_bytes`] as one undoable edit, leaving
    /// all other bytes as they are. Returns `true` if state changed.
    pub fn overwrite_byte(&mut self, offset: usize, byte: u8) -> bool {
        let mut bytes = self.encode_bytes();
        match bytes.get_mut(offset) {
            Some(current) if *current != byte => *current = byte,
            _ => return false,
        }
        let before = (self.encoding, self.line_ending);
        let (text, after) = decode_lossless(&bytes, Some(self.encoding), self.line_ending);
        let old = self.rope.to_string();
        let mut prefix = old
            .bytes()
            .zip(text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(prefix) || !text.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let mut suffix = old[prefix..]
            .bytes()
            .rev()
            .zip(text[prefix..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(old.len() - suffix)
            || !text.is_char_boundary(text.len() - suffix)
        {
            suffix -= 1;
        }
        let op = EditOp {
            offset: prefix,
            removed: old[prefix..old.len() - suffix].to_owned(),
            inserted: text[prefix..text.len() - suffix].to_owned(),
            format: Some((before, after)),
        };
        self.rope
            .replace(prefix..prefix + op.removed.len(), &op.inserted);
        (self.encoding, self.line_ending) = after;
        self.push_edit(op);
        true
    }

    /// Undoes the most recent edit, returning `true` if state changed.
    pub fn undo(&mut self) -> bool {
        let Some(op) = self.undo_stack.pop() else {
            return false;
        };
        self.rope
            .replace(op.offset..op.offset + op.inserted.len(), &op.removed);
        if let Some((before, _)) = op.format {
            (self.encoding, self.line_ending) = before;
        }
        self.redo_stack.push(op);
        true
    }

    /// Redoes the most recently undone edit, returning `true` if state changed.
    pub fn redo(&mut self) -> bool {
        let Some(op) = self.redo_stack.pop() else {
            return false;
        };
        self.rope
            .replace(op.offset..op.offset + op.removed.len(), &op.inserted);
        if let Some((_, after)) = op.format {
            (self.encoding, self.line_ending) = after;
        }
        self.undo_stack.push(op);
        true
    }

    /// Encodes the document back to bytes using its active [`TextEncoding`] and [`LineEnding`].
    #[must_use]
    pub fn encode_bytes(&self) -> Vec<u8> {
        if let Some(original) = &self.original {
            return original.clone();
        }
        encode_document(&self.rope.to_string(), (self.encoding, self.line_ending))
    }

    /// Offset in the saved file of the text byte `at`.
    #[must_use]
    pub fn file_offset(&self, at: usize) -> u64 {
        let text = self.rope.to_string();
        let mut at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        encode_document(&text[..at], (self.encoding, self.line_ending)).len() as u64
    }

    /// Text byte that holds the saved file's byte `offset`.
    #[must_use]
    pub fn text_offset(&self, offset: u64) -> usize {
        let bytes = self.encode_bytes();
        let end = usize::try_from(offset).map_or(bytes.len(), |end| end.min(bytes.len()));
        let decoded = decode_as(&bytes[..end], self.encoding);
        // A cut inside a character or a CRLF pair leaves a partial tail.
        let decoded = decoded.trim_end_matches(['\u{FFFD}', '\r']);
        let (text, _) = normalize_line_endings(decoded, self.line_ending);
        text.len().min(self.rope.byte_len())
    }

    /// Atomically saves the document to `target` (temp file + rename) and marks the buffer clean.
    /// A symbolic link is written through, and the replaced file's metadata is kept.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing or renaming fails.
    pub fn save_atomic(&mut self, target: &Path) -> io::Result<()> {
        self.write_atomic(target, false)
    }

    /// Atomically creates a new file without replacing an item created since the editor opened.
    ///
    /// # Errors
    /// Returns an `io::Error` if the destination exists or cannot be written.
    pub fn save_new_atomic(&mut self, target: &Path) -> io::Result<()> {
        self.write_atomic(target, true)
    }

    fn write_atomic(&mut self, target: &Path, new_file: bool) -> io::Result<()> {
        disk::write_replacing(target, &self.encode_bytes(), new_file)?;
        self.path = Some(target.to_path_buf());
        self.stamp = FileStamp::of(target);
        self.clean_depth = Some(self.undo_stack.len());
        Ok(())
    }

    fn push_edit(&mut self, op: EditOp) {
        if self
            .clean_depth
            .is_some_and(|depth| depth > self.undo_stack.len())
        {
            self.clean_depth = None;
        }
        self.undo_stack.push(op);
        self.redo_stack.clear();
        self.original = None;
        self.lossy = false;
    }

    fn clamp_char_boundary(&self, offset: usize) -> usize {
        let mut idx = offset.min(self.rope.byte_len());
        while idx > 0 && !self.rope.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }
}

/// Converts to LF only when every line ends in CRLF; mixed endings stay in the text.
fn normalize_line_endings(input: &str, without_newline: LineEnding) -> (String, LineEnding) {
    let newlines = input.matches('\n').count();
    if newlines == 0 {
        (input.to_owned(), without_newline)
    } else if input.matches("\r\n").count() == newlines {
        (input.replace("\r\n", "\n"), LineEnding::CrLf)
    } else {
        (input.to_owned(), LineEnding::Lf)
    }
}

/// Decodes so that re-encoding yields `raw` again, falling back to CP1252 which maps every byte.
/// The encoding is guessed only when there is no `current` one.
fn decode_lossless(
    raw: &[u8],
    current: Option<TextEncoding>,
    line_ending: LineEnding,
) -> (String, Format) {
    let exact = |encoding| {
        let decoded = decode_as(raw, encoding);
        let (text, ending) = normalize_line_endings(&decoded, line_ending);
        (encode_document(&text, (encoding, ending)) == raw).then_some((text, (encoding, ending)))
    };
    current
        .filter(|encoding| *encoding != TextEncoding::CP1252)
        .and_then(exact)
        .or_else(|| unicode_encoding(raw).and_then(exact))
        .or_else(|| {
            current
                .is_none()
                .then(|| guess_codepage(raw))
                .flatten()
                .and_then(exact)
        })
        .unwrap_or_else(|| {
            let decoded = decode_as(raw, TextEncoding::CP1252);
            let (text, ending) = normalize_line_endings(&decoded, line_ending);
            (text, (TextEncoding::CP1252, ending))
        })
}

fn decode_as(raw: &[u8], encoding: TextEncoding) -> String {
    let decoder = match encoding {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => UTF_8,
        TextEncoding::Utf16Le => UTF_16LE,
        TextEncoding::Utf16Be => UTF_16BE,
        TextEncoding::Legacy(encoding) => encoding,
        TextEncoding::Cp437 | TextEncoding::Cp850 => {
            let table = dos_table(encoding);
            return raw.iter().map(|byte| table[usize::from(*byte)]).collect();
        }
    };
    let body = raw.strip_prefix(encoding.bom()).unwrap_or(raw);
    decoder.decode_without_bom_handling(body).0.into_owned()
}

/// The encoding of a file that has a BOM or is valid UTF-8.
fn unicode_encoding(raw: &[u8]) -> Option<TextEncoding> {
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Some(TextEncoding::Utf8Bom)
    } else if raw.starts_with(&[0xFF, 0xFE]) {
        Some(TextEncoding::Utf16Le)
    } else if raw.starts_with(&[0xFE, 0xFF]) {
        Some(TextEncoding::Utf16Be)
    } else {
        std::str::from_utf8(raw)
            .is_ok()
            .then_some(TextEncoding::Utf8)
    }
}

/// `None` for data with NUL bytes, which is not text in any codepage.
fn guess_codepage(raw: &[u8]) -> Option<TextEncoding> {
    if raw.contains(&0) {
        return None;
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(raw, true);
    Some(TextEncoding::Legacy(detector.guess(None, false)))
}

fn encode_document(text: &str, (encoding, line_ending): Format) -> Vec<u8> {
    match line_ending {
        LineEnding::Lf => encode_with(text, encoding),
        LineEnding::CrLf => encode_with(&text.replace('\n', "\r\n"), encoding),
    }
}

fn encode_with(text: &str, encoding: TextEncoding) -> Vec<u8> {
    match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(3 + text.len());
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Utf16Le => {
            let mut out = vec![0xFF, 0xFE];
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
        TextEncoding::Utf16Be => {
            let mut out = vec![0xFE, 0xFF];
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            out
        }
        TextEncoding::Legacy(encoding) => encoding.encode(text).0.into_owned(),
        TextEncoding::Cp437 | TextEncoding::Cp850 => {
            let table = dos_table(encoding);
            text.chars()
                .map(|c| {
                    if c.is_ascii() {
                        c as u8
                    } else {
                        table
                            .iter()
                            .position(|mapped| *mapped == c)
                            .map_or(b'?', |byte| byte as u8)
                    }
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use proptest::prelude::*;

    use super::*;

    #[test]
    fn encoding_crlf_and_atomic_save_round_trip() {
        let path = std::env::temp_dir().join(format!("f9-rope-save-{}.txt", std::process::id()));
        let mut raw_utf16 = vec![0xFF, 0xFE];
        for u in "Hello\r\nF9 日本語".encode_utf16() {
            raw_utf16.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&path, &raw_utf16).expect("write utf16le");

        let mut new_doc = RopeDocument::from_text("new content");
        assert_eq!(
            new_doc.save_new_atomic(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), raw_utf16);

        let mut doc = RopeDocument::open(&path).expect("open utf16le");
        assert_eq!(doc.encoding(), TextEncoding::Utf16Le);
        assert_eq!(doc.line_ending(), LineEnding::CrLf);
        assert_eq!(doc.text(), "Hello\nF9 日本語");

        doc.insert(5, " Rust");
        assert!(doc.is_modified());
        doc.save_atomic(&path).expect("atomic save");
        assert!(!doc.is_modified());

        let reloaded = RopeDocument::open(&path).expect("reload utf16le");
        assert_eq!(reloaded.encoding(), TextEncoding::Utf16Le);
        assert_eq!(reloaded.line_ending(), LineEnding::CrLf);
        assert_eq!(reloaded.text(), "Hello Rust\nF9 日本語");

        // Byte edits keep every other byte, including mixed endings and non-UTF-8 input.
        for raw in [
            &b"a\r\nb\nc\xff"[..],
            &b"\xef\xbb\xbfx\xfe\r\n"[..],
            &b"one\r\ntwo\r\n"[..],
        ] {
            fs::write(&path, raw).expect("write raw");
            let mut doc = RopeDocument::open(&path).expect("open raw");
            assert_eq!(doc.encode_bytes(), raw);
            let format = (doc.encoding(), doc.line_ending());
            let text = doc.text();
            assert!(doc.overwrite_byte(0, 0xE8));
            let mut expected = raw.to_vec();
            expected[0] = 0xE8;
            doc.save_atomic(&path).expect("save byte edit");
            assert_eq!(fs::read(&path).unwrap(), expected);
            assert!(doc.undo());
            assert_eq!(doc.encode_bytes(), raw);
            assert_eq!((doc.encoding(), doc.line_ending()), format);
            assert_eq!(doc.text(), text);
            assert!(doc.redo());
            assert_eq!(doc.encode_bytes(), expected);
        }

        // Legacy text is detected, and every offered codepage saves back byte for byte.
        let russian = "Съешь же ещё этих мягких французских булок, да выпей чаю.\n".repeat(4);
        for encoding in [TextEncoding::CP1251, TextEncoding::Legacy(IBM866)] {
            let raw = encode_with(&russian, encoding);
            let doc = RopeDocument::from_raw_bytes(&raw);
            assert_eq!((doc.encoding(), doc.text()), (encoding, russian.clone()));
            assert_eq!(doc.encode_bytes(), raw);
        }
        let high: Vec<u8> = (0x20..=0xFF).collect();
        let mut doc = RopeDocument::from_text("x");
        for encoding in TextEncoding::CHOICES {
            let raw = match encoding {
                TextEncoding::Utf8 => "é\n".as_bytes().to_vec(),
                TextEncoding::Utf8Bom | TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
                    encode_with("é\n", encoding)
                }
                TextEncoding::Legacy(codepage) if codepage == SHIFT_JIS => {
                    b"\x82\xa0\x93\xfa\n".to_vec()
                }
                _ => high.clone(),
            };
            assert!(doc.reinterpret(&raw, encoding), "{}", encoding.label());
            assert_eq!(doc.encode_bytes(), raw, "{}", encoding.label());
        }
        assert!(doc.reinterpret(&[0x80, 0x82, 0xC9], TextEncoding::Cp437));
        assert_eq!(doc.text(), "Çé╔");
        assert!(doc.reinterpret(b"ab", TextEncoding::Utf8Bom));
        assert_eq!(doc.encode_bytes(), b"ab");
        doc.insert(2, "c");
        assert_eq!(doc.encode_bytes(), b"\xef\xbb\xbfabc");
        assert!(!doc.reinterpret(b"\xff\xfe\xfd", TextEncoding::Utf8));
        assert!(doc.is_lossy() && !doc.is_modified());
        assert_eq!(doc.encode_bytes(), b"\xff\xfe\xfd");
        assert_eq!(codepages_for("ru_RU").1.label(), "CP866");
        assert_eq!(codepages_for("en_US").1, TextEncoding::Cp437);
        assert_eq!(codepages_for("et_EE").1, TextEncoding::Cp850);

        fs::write(&path, "old\n").expect("write script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).expect("chmod");
        f9_platform::set_xattr(&path, "space.rosin.f9.test", b"kept").expect("set xattr");
        let link = path.with_extension("link");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&path, &link).expect("symlink");
        let mut doc = RopeDocument::open(&link).expect("open link");
        doc.insert(0, "new ");
        assert!(!doc.changed_on_disk());
        doc.save_atomic(&link).expect("save through link");
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&path).unwrap(), "new old\n");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(
            f9_platform::get_xattr(&path, "space.rosin.f9.test").expect("xattr kept"),
            b"kept"
        );
        assert!(!doc.changed_on_disk());
        fs::write(&path, "theirs, longer\n").expect("outside change");
        assert!(doc.changed_on_disk());
        doc.accept_disk_state();
        assert!(!doc.changed_on_disk());

        let flags = f9_platform::get_bsd_flags(&path).expect("flags");
        f9_platform::set_bsd_flags(&path, flags | f9_platform::UF_IMMUTABLE_FLAG).expect("lock");
        let locked = doc.save_atomic(&path).map_err(|error| error.kind());
        f9_platform::set_bsd_flags(&path, flags).expect("unlock");
        assert_eq!(locked, Err(io::ErrorKind::PermissionDenied));
        assert_eq!(fs::read_to_string(&path).unwrap(), "theirs, longer\n");
        fs::remove_file(&path).expect("remove");
        assert!(doc.changed_on_disk());

        let _ = fs::remove_file(&link);
    }

    #[derive(Debug, Clone)]
    enum Op {
        Insert(usize, String),
        Delete(usize, usize),
    }

    fn op_strategy() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0usize..128, "[a-z0-9 \n日本語]{1,8}").prop_map(|(i, s)| Op::Insert(i, s)),
            (0usize..128, 1usize..12).prop_map(|(i, len)| Op::Delete(i, len)),
        ]
    }

    proptest! {
        #[test]
        fn rope_undo_redo_preserves_exact_snapshots(
            initial in "[a-z0-9 \n]{0,40}",
            ops in proptest::collection::vec(op_strategy(), 1..35)
        ) {
            let mut doc = RopeDocument::from_text(&initial);
            let mut snapshots = vec![doc.text()];

            for op in ops {
                let before = doc.text();
                match op {
                    Op::Insert(pos, text) => {
                        doc.insert(pos, &text);
                    }
                    Op::Delete(pos, len) => {
                        let start = pos.min(doc.byte_len());
                        let end = start.saturating_add(len).min(doc.byte_len());
                        let _ = doc.delete(start, end);
                    }
                }
                let after = doc.text();
                if after != before {
                    snapshots.push(after);
                }
            }

            // Undo back to initial text.
            for expected in snapshots.iter().rev().skip(1) {
                prop_assert!(doc.undo());
                prop_assert_eq!(doc.text(), expected.clone());
            }
            prop_assert!(!doc.undo());
            prop_assert!(!doc.is_modified());

            // Redo forward to final text.
            for expected in snapshots.iter().skip(1) {
                prop_assert!(doc.redo());
                prop_assert_eq!(doc.text(), expected.clone());
            }
            prop_assert!(!doc.redo());
        }
    }
}
