//! Tells the host's event loop that something changed, so that it runs a frame.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, RwLock};

type Handler = Box<dyn Fn() + Send + Sync>;

static HANDLER: RwLock<Option<Handler>> = RwLock::new(None);
static PENDING: AtomicBool = AtomicBool::new(false);

/// Sets what `wake` calls, from any thread; the handler must only schedule the frame.
pub fn set_wake_handler(handler: Option<Handler>) {
    let mut current = HANDLER.write().unwrap_or_else(PoisonError::into_inner);
    *current = handler;
    PENDING.store(false, Ordering::Release);
}

/// Asks for a frame. Calls made before that frame starts count as one.
pub fn wake() {
    let handler = HANDLER.read().unwrap_or_else(PoisonError::into_inner);
    if let Some(handler) = handler.as_ref()
        && !PENDING.swap(true, Ordering::AcqRel)
    {
        handler();
    }
}

/// Call before a frame looks for changes, so that later ones ask for the next frame.
pub fn frame_started() {
    PENDING.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn wakes_before_a_frame_count_as_one() {
        wake();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        set_wake_handler(Some(Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        })));
        wake();
        wake();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        frame_started();
        wake();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        set_wake_handler(None);
        frame_started();
        wake();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
