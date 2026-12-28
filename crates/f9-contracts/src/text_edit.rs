//! The one change that turns a text into another.

/// Bytes `start..old_end` of the old text became `start..new_end` of the new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextEdit {
    pub start: usize,
    pub old_end: usize,
    pub new_end: usize,
}

/// Length of the blocks compared at once.
const BLOCK: usize = 128;

impl TextEdit {
    /// The smallest such range that lies on character boundaries; `None` for equal texts.
    #[must_use]
    pub fn between(old: &str, new: &str) -> Option<Self> {
        if old == new {
            return None;
        }
        let (a, b) = (old.as_bytes(), new.as_bytes());
        let shorter = a.len().min(b.len());
        let mut start = a
            .chunks(BLOCK)
            .zip(b.chunks(BLOCK))
            .take_while(|(x, y)| x == y)
            .count()
            * BLOCK;
        start = start.min(shorter);
        while start < shorter && a[start] == b[start] {
            start += 1;
        }
        while !old.is_char_boundary(start) {
            start -= 1;
        }
        let most = shorter - start;
        let mut tail = a
            .rchunks(BLOCK)
            .zip(b.rchunks(BLOCK))
            .take_while(|(x, y)| x == y)
            .count()
            * BLOCK;
        tail = tail.min(most);
        while tail < most && a[a.len() - tail - 1] == b[b.len() - tail - 1] {
            tail += 1;
        }
        while !old.is_char_boundary(a.len() - tail) || !new.is_char_boundary(b.len() - tail) {
            tail -= 1;
        }
        Some(Self {
            start,
            old_end: a.len() - tail,
            new_end: b.len() - tail,
        })
    }

    /// Where the byte at `offset` of the old text is now; a replaced one moves to the end of
    /// what replaced it.
    #[must_use]
    pub const fn map(self, offset: usize) -> usize {
        if offset < self.start {
            offset
        } else if offset >= self.old_end {
            offset - self.old_end + self.new_end
        } else {
            self.new_end
        }
    }

    /// Where a colored range `start..end` of the old text is now, or `None` when nothing of it
    /// is left. A range around the edit grows with it.
    #[must_use]
    pub const fn map_range(self, start: usize, end: usize) -> Option<(usize, usize)> {
        let (start, end) = if end <= self.start {
            (start, end)
        } else if start >= self.old_end {
            (self.map(start), self.map(end))
        } else if start <= self.start && end >= self.old_end {
            (start, end - self.old_end + self.new_end)
        } else if start < self.start {
            (start, self.start)
        } else if end > self.old_end {
            (self.new_end, self.map(end))
        } else {
            return None;
        };
        if start < end {
            Some((start, end))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_changed_range_and_moves_ranges_with_it() {
        let edit = |old: &str, new: &str| {
            TextEdit::between(old, new).map(|e| (e.start, e.old_end, e.new_end))
        };
        assert_eq!(edit("same", "same"), None);
        assert_eq!(edit("abc", "abXc"), Some((2, 2, 3)));
        assert_eq!(edit("abc", "ac"), Some((1, 2, 1)));
        assert_eq!(edit("aaaa", "aaaaa"), Some((4, 4, 5)));
        // The two characters share their first byte.
        assert_eq!(edit("x\u{e9}y", "x\u{ea}y"), Some((1, 3, 3)));
        let long = "line\n".repeat(200);
        let longer = format!("{}+{}", &long[..501], &long[501..]);
        assert_eq!(edit(&long, &longer), Some((501, 501, 502)));

        let insert = TextEdit::between("let ab = 1;", "let aXb = 1;").unwrap();
        assert_eq!(insert.map_range(0, 3), Some((0, 3)));
        assert_eq!(insert.map_range(4, 6), Some((4, 7)));
        assert_eq!(insert.map_range(9, 10), Some((10, 11)));
        let cut = TextEdit::between("one two three", "one ee").unwrap();
        assert_eq!(cut.map_range(0, 3), Some((0, 3)));
        assert_eq!(cut.map_range(4, 7), None);
        assert_eq!(cut.map_range(8, 13), Some((4, 6)));
    }
}
