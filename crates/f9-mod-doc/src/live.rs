//! Keeps a document's syntax tree and git marks up to date away from the GUI thread.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use f9_contracts::wake::wake;
use f9_contracts::{GutterMark, OutlineItem, SyntaxSpan};
use f9_syntax_grammars::SyntaxTree;

use crate::GitGutter;

/// A parse that takes longer is given up.
const PARSE_LIMIT: Duration = Duration::from_secs(3);

/// What has become known about the last submitted text. A part that is `None` has not changed.
#[derive(Debug, Default)]
pub struct Analysis {
    /// Colors and outline. They stay as they were for an unknown language or a parse that ran
    /// out of time.
    pub syntax: Option<(Vec<SyntaxSpan>, Vec<OutlineItem>)>,
    pub gutter_marks: Option<Vec<GutterMark>>,
}

struct Request {
    number: u64,
    text: Arc<str>,
    gutter: Option<Arc<GitGutter>>,
}

#[derive(Default)]
struct State {
    request: Option<Request>,
    ready: Analysis,
    /// Number of the last request that was worked through.
    done: u64,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Number of the last request; `u64::MAX` once nobody waits any more.
    newest: AtomicU64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_stale(&self, number: u64) -> bool {
        self.newest.load(Ordering::Acquire) != number
    }

    /// Whether the `LiveSyntax` was dropped.
    fn is_closed(&self) -> bool {
        !self.is_stale(u64::MAX)
    }

    /// Stores what `add` puts in, unless a newer text has arrived.
    fn publish(&self, number: u64, add: impl FnOnce(&mut State)) {
        let mut state = self.lock();
        if self.is_stale(number) {
            return;
        }
        add(&mut state);
        drop(state);
        self.changed.notify_all();
        wake();
    }
}

/// The analysis of one document, on its own thread. Dropping it stops the thread.
pub struct LiveSyntax {
    shared: Arc<Shared>,
    language: Option<&'static str>,
    submitted: u64,
}

impl std::fmt::Debug for LiveSyntax {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSyntax")
            .field("language", &self.language)
            .field("submitted", &self.submitted)
            .finish_non_exhaustive()
    }
}

impl LiveSyntax {
    #[must_use]
    pub fn new(language: Option<&'static str>) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        // Without the thread nothing is ever ready, and the text stays uncolored.
        let _ = std::thread::Builder::new()
            .name("f9-syntax".into())
            .spawn(move || run(&worker, language));
        Self {
            shared,
            language,
            submitted: 0,
        }
    }

    #[must_use]
    pub const fn language(&self) -> Option<&'static str> {
        self.language
    }

    /// Analyses `text`, with git marks when there is a `gutter`. Work on an earlier text is
    /// given up.
    pub fn submit(&mut self, text: Arc<str>, gutter: Option<Arc<GitGutter>>) {
        self.submitted += 1;
        let mut state = self.shared.lock();
        self.shared.newest.store(self.submitted, Ordering::Release);
        state.ready = Analysis::default();
        state.request = Some(Request {
            number: self.submitted,
            text,
            gutter,
        });
        drop(state);
        self.shared.changed.notify_all();
    }

    /// What is new about the last submitted text, waiting up to `wait` for all of it.
    #[must_use]
    pub fn take(&self, wait: Duration) -> Option<Analysis> {
        let mut state = self.shared.lock();
        if !wait.is_zero() {
            state = self
                .shared
                .changed
                .wait_timeout_while(state, wait, |state| state.done != self.submitted)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let ready = std::mem::take(&mut state.ready);
        (ready.syntax.is_some() || ready.gutter_marks.is_some()).then_some(ready)
    }
}

impl Drop for LiveSyntax {
    fn drop(&mut self) {
        let state = self.shared.lock();
        self.shared.newest.store(u64::MAX, Ordering::Release);
        drop(state);
        self.shared.changed.notify_all();
    }
}

fn run(shared: &Shared, language: Option<&'static str>) {
    let mut tree = language.and_then(SyntaxTree::new);
    loop {
        let request = {
            let state = shared.lock();
            let mut state = shared
                .changed
                .wait_while(state, |state| {
                    state.request.is_none() && !shared.is_closed()
                })
                .unwrap_or_else(PoisonError::into_inner);
            state.request.take()
        };
        // Only a dropped `LiveSyntax` wakes the thread without a request.
        let Some(Request {
            number,
            text,
            gutter,
        }) = request
        else {
            return;
        };
        if let Some(gutter) = gutter {
            let marks = gutter.compute_marks(&text);
            shared.publish(number, |state| state.ready.gutter_marks = Some(marks));
        }
        let deadline = Instant::now() + PARSE_LIMIT;
        let stop = || shared.is_stale(number) || Instant::now() > deadline;
        let syntax = tree.as_mut().and_then(|tree| {
            if !tree.update(text, &stop) {
                return None;
            }
            Some((tree.spans(&stop)?, tree.outline(&stop)?))
        });
        shared.publish(number, |state| {
            state.ready.syntax = syntax;
            state.done = number;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyses_the_newest_text_and_gives_up_older_ones() {
        let gutter = Arc::new(GitGutter::from_head_text("fn a() {}\n".into()));
        let mut live = LiveSyntax::new(Some("rust"));
        let long = "fn a() {}\n".repeat(5_000);
        live.submit(long.into(), Some(Arc::clone(&gutter)));
        live.submit("fn a() {}\nfn b() {}\n".into(), Some(gutter));
        let analysis = live.take(Duration::from_secs(8)).expect("analysis");
        let (spans, outline) = analysis.syntax.expect("syntax");
        assert!(!spans.is_empty());
        assert_eq!(outline.len(), 2);
        assert_eq!(analysis.gutter_marks.expect("marks").len(), 1);
        assert!(live.take(Duration::ZERO).is_none());
        std::thread::sleep(Duration::from_millis(50));
        live.submit("fn c() {}\n".into(), None);
        let next = live.take(Duration::from_secs(8)).expect("analysis");
        assert_eq!(next.syntax.expect("syntax").1.len(), 1);

        let mut plain = LiveSyntax::new(None);
        plain.submit("text".into(), None);
        assert!(plain.take(Duration::from_secs(8)).is_none());
    }
}
