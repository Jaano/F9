//! Which screen comes back when the one in front of it closes.

/// A screen hidden by the one in front of it. `W` is the work set aside behind the terminal's
/// transcript, `V` a list of search results.
#[derive(Debug)]
pub enum Covered<W, V> {
    /// The terminal, hidden by a document or comparison opened while it was showing.
    Terminal,
    /// The terminal and the work behind it, hidden by its scrollback transcript.
    Transcript(Box<W>),
    /// Search results left to view or edit a found file.
    FindResults(V),
}

/// Whether the terminal has to leave or return to the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalMove {
    Hide,
    Show,
}

/// The hidden screens, the one to come back first last.
#[derive(Debug)]
pub struct ScreenStack<W, V> {
    covered: Vec<Covered<W, V>>,
}

impl<W, V> Default for ScreenStack<W, V> {
    fn default() -> Self {
        Self {
            covered: Vec::new(),
        }
    }
}

impl<W, V> ScreenStack<W, V> {
    /// Use after every input, with whether a document or comparison covered the terminal
    /// before and after it.
    pub fn sync_terminal(
        &mut self,
        visible: bool,
        was_covered: bool,
        is_covered: bool,
    ) -> Option<TerminalMove> {
        if visible {
            self.forget_terminal();
            if !was_covered && is_covered {
                self.covered.push(Covered::Terminal);
                return Some(TerminalMove::Hide);
            }
        } else if !is_covered && self.returns_to_terminal() {
            self.covered.pop();
            return Some(TerminalMove::Show);
        }
        None
    }

    /// Whether the terminal comes back once the screen in front closes.
    pub fn returns_to_terminal(&self) -> bool {
        matches!(self.covered.last(), Some(Covered::Terminal))
    }

    /// Drops a hidden terminal, so that closing the screen in front returns to the panels.
    pub fn forget_terminal(&mut self) {
        if self.returns_to_terminal() {
            self.covered.pop();
        }
    }

    pub fn transcript_open(&self) -> bool {
        matches!(self.covered.last(), Some(Covered::Transcript(_)))
    }

    pub fn cover_with_transcript(&mut self, work: W) {
        self.covered.push(Covered::Transcript(Box::new(work)));
    }

    pub fn cover_find_results(&mut self, results: V) {
        self.covered.push(Covered::FindResults(results));
    }

    pub fn forget_find_results(&mut self) {
        self.covered
            .retain(|screen| !matches!(screen, Covered::FindResults(_)));
    }

    pub fn find_results_mut(&mut self) -> Option<&mut V> {
        self.covered
            .iter_mut()
            .rev()
            .find_map(|screen| match screen {
                Covered::FindResults(results) => Some(results),
                _ => None,
            })
    }

    /// Takes what the closed document covered. A hidden terminal stays until nothing covers it,
    /// which [`Self::sync_terminal`] finds out.
    pub fn reveal(&mut self) -> Option<Covered<W, V>> {
        if self.returns_to_terminal() {
            return None;
        }
        self.covered.pop()
    }

    pub fn hidden_work(&self) -> impl Iterator<Item = &W> {
        self.covered.iter().filter_map(|screen| match screen {
            Covered::Transcript(work) => Some(work.as_ref()),
            _ => None,
        })
    }

    pub fn hidden_work_mut(&mut self) -> impl Iterator<Item = &mut W> {
        self.covered.iter_mut().filter_map(|screen| match screen {
            Covered::Transcript(work) => Some(work.as_mut()),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_screens_come_back_in_order() {
        let mut stack: ScreenStack<u8, &str> = ScreenStack::default();
        assert!(stack.reveal().is_none());

        // A document opened over the terminal, then closed again.
        assert_eq!(
            stack.sync_terminal(true, false, true),
            Some(TerminalMove::Hide)
        );
        assert_eq!(stack.sync_terminal(false, true, true), None);
        assert!(stack.reveal().is_none() && stack.returns_to_terminal());
        assert_eq!(
            stack.sync_terminal(false, true, false),
            Some(TerminalMove::Show)
        );

        // Going to the terminal by hand forgets that it was hidden.
        stack.sync_terminal(true, false, true);
        assert_eq!(stack.sync_terminal(true, true, true), None);
        assert!(!stack.returns_to_terminal());

        stack.cover_find_results("hits");
        stack.cover_with_transcript(1);
        assert!(stack.transcript_open());
        for work in stack.hidden_work_mut() {
            *work += 1;
        }
        assert_eq!(stack.hidden_work().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(stack.find_results_mut().map(|hits| *hits), Some("hits"));
        assert!(matches!(stack.reveal(), Some(Covered::Transcript(work)) if *work == 2));
        stack.forget_find_results();
        assert!(stack.reveal().is_none());
    }
}
