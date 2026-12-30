//! Work-stealing thread pool with dynamic work queues, `worker_index`,
//! `for_each_dyn`, and `map_dyn`. Zero third-party deps.

use std::cell::{Cell, UnsafeCell};
use std::collections::VecDeque;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

const WORKER_SPIN_ITERS: usize = 0;
const CALLER_SPIN_ITERS: usize = 0;

thread_local! {
    static WORKER_IDX: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Returns the index of the current thread inside its `Pool`, or `None` if called on a non-worker thread.
#[inline]
pub fn worker_index() -> Option<usize> {
    WORKER_IDX.with(|c| c.get())
}

type Task = Box<dyn FnOnce(usize) + Send + 'static>;

struct Shared {
    queues: Vec<Mutex<VecDeque<Task>>>,
    pending: AtomicUsize,
    parked: AtomicUsize,
    wake_lock: Mutex<()>,
    wake_cv: Condvar,
    shutdown: AtomicUsize,
}

impl Shared {
    #[inline]
    fn pop_or_steal(&self, me: usize) -> Option<Task> {
        if self.pending.load(Ordering::Acquire) == 0 {
            return None;
        }
        if let Some(t) = self.queues[me].lock().unwrap().pop_front() {
            self.pending.fetch_sub(1, Ordering::Release);
            return Some(t);
        }
        let n = self.queues.len();
        for off in 1..n {
            let victim = (me + off) % n;
            if let Ok(mut q) = self.queues[victim].try_lock() {
                if let Some(t) = q.pop_back() {
                    self.pending.fetch_sub(1, Ordering::Release);
                    return Some(t);
                }
            }
        }
        None
    }

    #[inline]
    fn notify_workers(&self, all: bool) {
        if self.parked.load(Ordering::Acquire) == 0 {
            return;
        }
        let _g = self.wake_lock.lock().unwrap();
        if all {
            self.wake_cv.notify_all();
        } else {
            self.wake_cv.notify_one();
        }
    }
}

struct SyncSlot<T>(UnsafeCell<MaybeUninit<T>>);
unsafe impl<T: Send> Sync for SyncSlot<T> {}

pub struct Pool {
    shared: Arc<Shared>,
    handles: Vec<JoinHandle<()>>,
    next_rr: AtomicUsize,
}

impl Pool {
    pub fn new(num_threads: usize) -> Self {
        let n = num_threads.max(1);
        let queues = (0..n).map(|_| Mutex::new(VecDeque::new())).collect();
        let shared = Arc::new(Shared {
            queues,
            pending: AtomicUsize::new(0),
            parked: AtomicUsize::new(0),
            wake_lock: Mutex::new(()),
            wake_cv: Condvar::new(),
            shutdown: AtomicUsize::new(0),
        });
        let mut handles = Vec::with_capacity(n);
        for idx in 0..n {
            let s = shared.clone();
            let h = thread::Builder::new()
                .name(format!("krebs-w{idx}"))
                .spawn(move || {
                    WORKER_IDX.with(|c| c.set(Some(idx)));
                    let mut spins = 0usize;
                    loop {
                        if let Some(task) = s.pop_or_steal(idx) {
                            spins = 0;
                            task(idx);
                            continue;
                        }
                        if s.shutdown.load(Ordering::Acquire) != 0
                            && s.pending.load(Ordering::Acquire) == 0
                        {
                            break;
                        }
                        if spins < WORKER_SPIN_ITERS {
                            spins += 1;
                            std::hint::spin_loop();
                            continue;
                        }
                        spins = 0;
                        let mut guard = s.wake_lock.lock().unwrap();
                        if s.pending.load(Ordering::Acquire) == 0
                            && s.shutdown.load(Ordering::Acquire) == 0
                        {
                            s.parked.fetch_add(1, Ordering::Release);
                            guard = s.wake_cv.wait(guard).unwrap();
                            s.parked.fetch_sub(1, Ordering::Release);
                        }
                        drop(guard);
                    }
                })
                .expect("spawn worker thread");
            handles.push(h);
        }
        Self {
            shared,
            handles,
            next_rr: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub fn num_threads(&self) -> usize {
        self.handles.len()
    }

    pub fn spawn_on(&self, worker: usize, f: impl FnOnce(usize) + Send + 'static) {
        let idx = worker % self.handles.len();
        self.shared.queues[idx].lock().unwrap().push_back(Box::new(f));
        self.shared.pending.fetch_add(1, Ordering::Release);
        self.shared.notify_workers(false);
    }

    pub fn spawn(&self, f: impl FnOnce(usize) + Send + 'static) {
        let idx = self.next_rr.fetch_add(1, Ordering::Relaxed) % self.handles.len();
        self.spawn_on(idx, f);
    }

    /// Runs `f(index)` across `0..len` using a dynamic atomic cursor across all workers.
    /// Executes synchronously on a single thread when `len <= 1` or `num_threads() == 1`.
    pub fn for_each_dyn<F>(&self, len: usize, f: F)
    where
        F: Fn(usize) + Sync,
    {
        if len == 0 {
            return;
        }
        if len == 1 || self.num_threads() == 1 {
            for i in 0..len {
                f(i);
            }
            return;
        }
        let cursor = AtomicUsize::new(0);
        let done_count = AtomicUsize::new(0);
        let done_lock = Mutex::new(());
        let done_cv = Condvar::new();
        let workers = self.num_threads().min(len);
        let f_ref = &f as &(dyn Fn(usize) + Sync);
        let f_vtable_pair: [usize; 2] = unsafe { std::mem::transmute(f_ref) };
        let cursor_addr = &cursor as *const AtomicUsize as usize;
        let done_count_addr = &done_count as *const AtomicUsize as usize;
        let done_lock_addr = &done_lock as *const Mutex<()> as usize;
        let cv_addr = &done_cv as *const Condvar as usize;

        for w in 0..workers {
            let task = move |_wid: usize| {
                let f: &(dyn Fn(usize) + Sync) = unsafe { std::mem::transmute(f_vtable_pair) };
                let cursor: &AtomicUsize = unsafe { &*(cursor_addr as *const AtomicUsize) };
                let done_count: &AtomicUsize = unsafe { &*(done_count_addr as *const AtomicUsize) };
                let done_lock: &Mutex<()> = unsafe { &*(done_lock_addr as *const Mutex<()>) };
                let cv: &Condvar = unsafe { &*(cv_addr as *const Condvar) };
                loop {
                    let i = cursor.fetch_add(1, Ordering::Relaxed);
                    if i >= len {
                        break;
                    }
                    f(i);
                }
                if done_count.fetch_add(1, Ordering::AcqRel) + 1 == workers {
                    let _g = done_lock.lock().unwrap();
                    cv.notify_one();
                }
            };
            self.shared.queues[w % self.num_threads()]
                .lock()
                .unwrap()
                .push_back(Box::new(task));
        }
        self.shared.pending.fetch_add(workers, Ordering::Release);
        self.shared.notify_workers(true);

        // Short spin-wait on caller avoids futex sleep latency during rapid tick loops.
        for _ in 0..CALLER_SPIN_ITERS {
            if done_count.load(Ordering::Acquire) >= workers {
                return;
            }
            std::hint::spin_loop();
        }
        let mut g = done_lock.lock().unwrap();
        while done_count.load(Ordering::Acquire) < workers {
            g = done_cv.wait(g).unwrap();
        }
    }

    /// Maps `0..len` in parallel using a dynamic cursor, returning results in index order.
    pub fn map_dyn<T, F>(&self, len: usize, f: F) -> Vec<T>
    where
        T: Send,
        F: Fn(usize) -> T + Sync,
    {
        if len == 0 {
            return Vec::new();
        }
        if len == 1 || self.num_threads() == 1 {
            return (0..len).map(f).collect();
        }
        let slots: Vec<SyncSlot<T>> = (0..len)
            .map(|_| SyncSlot(UnsafeCell::new(MaybeUninit::uninit())))
            .collect();
        self.for_each_dyn(len, |i| {
            let v = f(i);
            // Exclusive write: `cursor.fetch_add(1)` hands each index `i` to exactly one worker.
            unsafe { (*slots[i].0.get()).write(v) };
        });
        slots
            .into_iter()
            .map(|s| unsafe { s.0.into_inner().assume_init() })
            .collect()
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.shutdown.store(1, Ordering::Release);
        {
            let _g = self.shared.wake_lock.lock().unwrap();
            self.shared.wake_cv.notify_all();
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_for_each_and_map_dyn() {
        let pool = Pool::new(4);
        let sum = AtomicUsize::new(0);
        pool.for_each_dyn(100, |i| {
            assert!(worker_index().is_some());
            sum.fetch_add(i, Ordering::Relaxed);
        });
        assert_eq!(sum.load(Ordering::Relaxed), 4950);

        let doubled = pool.map_dyn(50, |i| i * 2);
        let expected: Vec<usize> = (0..50).map(|i| i * 2).collect();
        assert_eq!(doubled, expected);
    }
}
