//! The server's state behind its one lock.

use crate::AppState;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LockResult, Mutex, MutexGuard};
use std::time::Duration;

/// A server without a pause between its ticks takes the lock again the moment it lets go, and a
/// request would wait for many ticks. So the ticks let the requests that wait go first.
pub struct Shared {
    state: Mutex<AppState>,
    waiting: AtomicUsize,
}

impl Shared {
    pub fn new(state: AppState) -> Self {
        Self { state: Mutex::new(state), waiting: AtomicUsize::new(0) }
    }

    /// For a request.
    pub fn lock(&self) -> LockResult<MutexGuard<'_, AppState>> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let guard = self.state.lock();
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        guard
    }

    /// For a tick. It waits a little for the requests, but not for ever.
    pub fn lock_for_tick(&self) -> LockResult<MutexGuard<'_, AppState>> {
        for _ in 0..100 {
            if self.waiting.load(Ordering::SeqCst) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        self.state.lock()
    }
}
