//! The Viewer's grep filter: matching lines with the lines around them.

use std::collections::VecDeque;

use regex::{Regex, RegexBuilder};

/// What the user asked to see.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineFilter {
    pub pattern: String,
    pub exclude: String,
    /// Lines kept before and after each match.
    pub context: usize,
    pub case_sensitive: bool,
    pub whole_words: bool,
}

impl LineFilter {
    /// Returns whether neither pattern says anything, so there is nothing to filter.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pattern.is_empty() && self.exclude.is_empty()
    }

    fn regex(&self, pattern: &str) -> Result<Option<Regex>, String> {
        if pattern.is_empty() {
            return Ok(None);
        }
        let pattern = if self.whole_words {
            format!(r"(?:^|\W)(?:{pattern})(?:$|\W)")
        } else {
            pattern.to_owned()
        };
        RegexBuilder::new(&pattern)
            .case_insensitive(!self.case_sensitive)
            .build()
            .map(Some)
            .map_err(|error| error.to_string())
    }

    /// Keeps at most `limit` lines; excluded lines are gone before context is counted.
    pub fn apply(
        &self,
        lines: impl IntoIterator<Item = String>,
        limit: usize,
    ) -> Result<Vec<String>, String> {
        let pattern = self.regex(&self.pattern)?;
        let exclude = self.regex(&self.exclude)?;
        let mut kept = Vec::new();
        let mut before = VecDeque::new();
        let mut after = 0;
        for line in lines {
            if kept.len() >= limit {
                break;
            }
            if exclude.as_ref().is_some_and(|regex| regex.is_match(&line)) {
                continue;
            }
            if pattern.as_ref().is_none_or(|regex| regex.is_match(&line)) {
                kept.extend(before.drain(..));
                kept.push(line);
                after = self.context;
            } else if after > 0 {
                kept.push(line);
                after -= 1;
            } else if self.context > 0 {
                if before.len() == self.context {
                    before.pop_front();
                }
                before.push_back(line);
            }
        }
        kept.truncate(limit);
        Ok(kept)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_matches_with_context_and_drops_excluded_lines() {
        let lines = ["a", "b", "Cat", "d", "category", "e", "f", "cat", "g"];
        let run = |filter: LineFilter| {
            filter
                .apply(lines.iter().map(|line| (*line).to_owned()), 100)
                .map(|kept| kept.join(" "))
        };
        let mut filter = LineFilter {
            pattern: "cat".to_owned(),
            ..LineFilter::default()
        };
        assert_eq!(run(filter.clone()).unwrap(), "Cat category cat");
        filter.whole_words = true;
        filter.context = 1;
        assert_eq!(run(filter.clone()).unwrap(), "b Cat d f cat g");
        filter.case_sensitive = true;
        assert_eq!(run(filter.clone()).unwrap(), "f cat g");
        let excluded = LineFilter {
            exclude: "cat".to_owned(),
            ..LineFilter::default()
        };
        assert_eq!(run(excluded).unwrap(), "a b d e f g");
        assert!(
            run(LineFilter {
                pattern: "(".to_owned(),
                ..LineFilter::default()
            })
            .is_err()
        );
    }
}
