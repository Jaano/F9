//! One borrow of a runtime at a time. Every C ABI entry point takes it here, so a nested call is
//! refused instead of aliasing the runtime.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use f9_app::F9Runtime;

/// Borrowed runtimes by address: `-1` when exclusive, otherwise the number of readers.
static BORROWED: Mutex<BTreeMap<usize, isize>> = Mutex::new(BTreeMap::new());

fn borrowed() -> MutexGuard<'static, BTreeMap<usize, isize>> {
    BORROWED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Releases the borrow when dropped.
pub(crate) struct Borrowed(usize);

impl Borrowed {
    pub(crate) fn exclusive(runtime: *const F9Runtime) -> Option<Self> {
        let key = runtime as usize;
        let mut all = borrowed();
        if all.contains_key(&key) {
            return None;
        }
        all.insert(key, -1);
        Some(Self(key))
    }

    pub(crate) fn shared(runtime: *const F9Runtime) -> Option<Self> {
        let key = runtime as usize;
        let mut all = borrowed();
        let readers = all.entry(key).or_insert(0);
        if *readers < 0 {
            return None;
        }
        *readers += 1;
        Some(Self(key))
    }
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        let mut all = borrowed();
        if let Some(readers) = all.get_mut(&self.0) {
            if *readers > 1 {
                *readers -= 1;
            } else {
                all.remove(&self.0);
            }
        }
    }
}

pub(crate) fn refuse(entry: &str) {
    eprintln!("f9: refused a nested call to {entry}: the runtime is already in use");
}

/// Runs `work` with the runtime borrowed exclusively. Returns `None` for a null pointer and for a
/// nested call.
///
/// # Safety
/// `runtime` must be null or a live pointer from `f9_runtime_create`.
pub(crate) unsafe fn borrow_mut<R>(
    runtime: *mut F9Runtime,
    entry: &str,
    work: impl FnOnce(&mut F9Runtime) -> R,
) -> Option<R> {
    if runtime.is_null() {
        return None;
    }
    let Some(_held) = Borrowed::exclusive(runtime) else {
        refuse(entry);
        return None;
    };
    // SAFETY: the pointer is live, and `_held` keeps every other entry point out.
    Some(work(unsafe { &mut *runtime }))
}

/// For entry points that change the runtime: runs `work`, makes the host calls it queued and
/// asks for a frame, which brings the screen and the next timer up to date.
///
/// # Safety
/// As for [`borrow_mut`].
pub(crate) unsafe fn with_runtime<R>(
    runtime: *mut F9Runtime,
    entry: &str,
    work: impl FnOnce(&mut F9Runtime) -> R,
) -> Option<R> {
    // SAFETY: forwarded from the caller.
    let result = unsafe { borrow_mut(runtime, entry, work) }?;
    // SAFETY: forwarded from the caller, and the borrow above has ended.
    unsafe { run_host_calls(runtime) };
    f9_contracts::wake::wake();
    Some(result)
}

/// Runs one frame and the host calls it queued.
///
/// # Safety
/// As for [`borrow_mut`].
pub(crate) unsafe fn run_frame(runtime: *mut F9Runtime) {
    // Cleared even when the frame is refused: the call that holds the runtime wakes again.
    f9_contracts::wake::frame_started();
    // SAFETY: forwarded from the caller.
    if unsafe { borrow_mut(runtime, "f9_runtime_step_frame", F9Runtime::step_frame) }.is_some() {
        // SAFETY: forwarded from the caller, and the borrow above has ended.
        unsafe { run_host_calls(runtime) };
    }
}

/// Makes the queued host calls with the runtime free, so the host may call back in.
///
/// # Safety
/// As for [`borrow_mut`].
pub(crate) unsafe fn run_host_calls(runtime: *mut F9Runtime) {
    // SAFETY: forwarded from the caller.
    while let Some(call) =
        unsafe { borrow_mut(runtime, "a host call", F9Runtime::take_host_call) }.flatten()
    {
        // SAFETY: forwarded from the caller.
        let Some(host) = (unsafe { borrow_mut(runtime, "a host call", |rt| rt.host()) }) else {
            break;
        };
        if let Some(reply) = call.perform(host.as_ref()) {
            // SAFETY: forwarded from the caller.
            let _ =
                unsafe { borrow_mut(runtime, "a host reply", |rt| rt.accept_host_reply(reply)) };
        }
    }
}

/// For entry points that only read the runtime. Returns `None` for a null pointer and while the
/// runtime is being changed.
///
/// # Safety
/// `runtime` must be null or a live pointer from `f9_runtime_create`.
pub(crate) unsafe fn read_runtime<R>(
    runtime: *const F9Runtime,
    entry: &str,
    work: impl FnOnce(&F9Runtime) -> R,
) -> Option<R> {
    if runtime.is_null() {
        return None;
    }
    let Some(_held) = Borrowed::shared(runtime) else {
        refuse(entry);
        return None;
    };
    // SAFETY: the pointer is live, and `_held` keeps out every entry point that would change it.
    Some(work(unsafe { &*runtime }))
}
