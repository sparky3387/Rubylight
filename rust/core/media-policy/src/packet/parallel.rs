//! Lightweight persistent worker pool for parallel video FEC and AEAD packet sealing.
//!
//! Workers park on a condvar when idle (0% idle CPU) and execute stack-scoped chunks
//! alongside the calling thread with zero per-frame allocations and zero thread spawns.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Condvar, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

struct Job {
    func: *const (dyn Fn(usize) + Sync),
    count: usize,
    next: AtomicUsize,
    panicked: AtomicBool,
}

// SAFETY: `Job` is only shared with pool workers while the submitting thread
// blocks in `for_each_with` until `Pool::remaining == 0`, guaranteeing `func`
// outlives every worker access. `func` itself is `Sync`.
unsafe impl Send for Job {}
// SAFETY: Concurrent worker access to `Job` uses atomics (`next`, `panicked`)
// and immutable reads of `count`/`func`.
unsafe impl Sync for Job {}

struct PoolState {
    generation: u64,
    job: *const Job,
    to_claim: usize,
    #[cfg(test)]
    shutdown: bool,
}

// SAFETY: Access to `PoolState` is serialized by `Pool::lock`, and `job` is
// cleared before the submitting thread returns and drops the stack `Job`.
unsafe impl Send for PoolState {}

struct Pool {
    /// Target number of background worker threads (calling thread participates too).
    target_workers: usize,
    /// Actual count of successfully spawned background worker threads.
    spawned: OnceLock<usize>,
    /// Serializes concurrent callers so only one scoped job runs at a time.
    submit: Mutex<()>,
    lock: Mutex<PoolState>,
    wake: Condvar,
    /// Outstanding worker slots, including unclaimed slots until the caller
    /// closes the job to new claims. Stored on `&'static Pool`
    /// (never on the caller's stack `Job`) so the last worker can safely acquire
    /// `done_lock` and notify `done_cvar` after decrementing `remaining` to 0.
    remaining: AtomicUsize,
    #[cfg(test)]
    worker_claims: AtomicUsize,
    done_lock: Mutex<()>,
    done_cvar: Condvar,
}

impl Pool {
    fn new() -> Self {
        let cores = thread::available_parallelism().map_or(2, usize::from);
        // Total concurrency 2..=4 (1 caller + 1..=3 persistent workers): enough to
        // saturate L2/L3 FEC + AES-GCM/ChaCha20 without competing with game threads.
        let total = (cores / 2).clamp(2, 4);
        Self::with_target(total - 1)
    }

    fn with_target(target_workers: usize) -> Self {
        Self {
            target_workers,
            spawned: OnceLock::new(),
            submit: Mutex::new(()),
            lock: Mutex::new(PoolState {
                generation: 0,
                job: std::ptr::null(),
                to_claim: 0,
                #[cfg(test)]
                shutdown: false,
            }),
            wake: Condvar::new(),
            remaining: AtomicUsize::new(0),
            #[cfg(test)]
            worker_claims: AtomicUsize::new(0),
            done_lock: Mutex::new(()),
            done_cvar: Condvar::new(),
        }
    }

    fn ensure_workers(&'static self) -> usize {
        *self.spawned.get_or_init(|| {
            let mut started = 0usize;
            for i in 0..self.target_workers {
                if thread::Builder::new()
                    .name(format!("packet-worker-{i}"))
                    .spawn(move || self.worker_loop())
                    .is_ok()
                {
                    started += 1;
                }
            }
            started
        })
    }

    fn worker_loop(&'static self) {
        raise_above_normal();
        let mut seen = 0u64;
        loop {
            let job_ptr = {
                let mut state = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    #[cfg(test)]
                    if state.shutdown {
                        return;
                    }
                    if state.generation != seen && !state.job.is_null() && state.to_claim > 0 {
                        break;
                    }
                    state = self
                        .wake
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                seen = state.generation;
                state.to_claim -= 1;
                state.job
            };
            #[cfg(test)]
            self.worker_claims.fetch_add(1, Ordering::Relaxed);
            {
                // SAFETY: The submitting thread keeps `Job` alive on its stack until
                // `self.remaining` reaches 0. Every access to `job` finishes before we
                // decrement `self.remaining`.
                let job = unsafe { &*job_ptr };
                run_job(job);
            }
            // Never dereference `job_ptr` after decrementing `remaining`: the caller
            // may return and destroy `Job` on its stack immediately upon seeing 0.
            if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                let _guard = self
                    .done_lock
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                self.done_cvar.notify_one();
            }
        }
    }

    fn for_each_with<F: Fn(usize) + Sync>(&'static self, workers: usize, count: usize, f: F) {
        if count == 0 {
            return;
        }
        if count == 1 {
            f(0);
            return;
        }
        if workers == 0 {
            for i in 0..count {
                f(i);
            }
            return;
        }
        // Non-blocking try_lock: if another session thread is already using the pool,
        // fall back cleanly to inline execution instead of queueing behind it.
        let Ok(_submit) = self.submit.try_lock() else {
            for i in 0..count {
                f(i);
            }
            return;
        };

        let func_obj: &(dyn Fn(usize) + Sync) = &f;
        // SAFETY: Lifetime erasure is strictly bounded by `self.remaining == 0` wait below.
        let func_ptr: *const (dyn Fn(usize) + Sync) = unsafe {
            std::mem::transmute::<*const (dyn Fn(usize) + Sync), *const (dyn Fn(usize) + Sync)>(
                func_obj,
            )
        };

        let job = Job {
            func: func_ptr,
            count,
            next: AtomicUsize::new(0),
            panicked: AtomicBool::new(false),
        };

        let needed = (count - 1).min(workers);
        self.remaining.store(needed, Ordering::Relaxed);
        {
            let mut state = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.job = &job as *const Job;
            state.generation = state.generation.wrapping_add(1);
            state.to_claim = needed;
            if needed >= workers {
                self.wake.notify_all();
            } else {
                for _ in 0..needed {
                    self.wake.notify_one();
                }
            }
        }

        // Calling thread executes chunks alongside workers.
        run_job(&job);

        // All chunks have been taken. Close the job under the same lock used
        // by workers to claim it. Sleeping workers no longer have to wake just
        // to discover there is nothing left to do. Anyone who already copied
        // the stack pointer still owns a slot and must finish before we return.
        let unclaimed = {
            let mut state = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.job = std::ptr::null();
            std::mem::take(&mut state.to_claim)
        };
        if unclaimed != 0 {
            self.remaining.fetch_sub(unclaimed, Ordering::AcqRel);
        }

        // Brief spin avoids a kernel park when workers finish within a few microseconds.
        let mut spins = 0u32;
        while self.remaining.load(Ordering::Acquire) != 0 {
            if spins < 256 {
                std::hint::spin_loop();
                spins += 1;
            } else {
                let mut guard = self
                    .done_lock
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                while self.remaining.load(Ordering::Acquire) != 0 {
                    guard = self
                        .done_cvar
                        .wait(guard)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                break;
            }
        }

        let panicked = job.panicked.load(Ordering::Acquire);
        // Release `_submit` before potentially panicking so `self.submit` is never poisoned.
        drop(_submit);
        assert!(
            !panicked,
            "packet worker panicked during parallel FEC/AEAD execution"
        );
    }
}

/// Raise this worker above normal priority: the submitting thread is the
/// MMCSS-raised packetizer, which spins briefly then parks on `done_cvar`
/// waiting for these workers, so workers left at normal priority invert the
/// schedule — an MMCSS thread waits on background threads a busy system may
/// not run. Above-normal keeps the half of each FEC/AEAD burst the workers
/// own moving while the submitter waits, without the workers ever outranking
/// the submitter's own class. A plain Win32 call (no `windows` crate dep in
/// this portable crate); best-effort, and a no-op off Windows.
#[cfg(windows)]
fn raise_above_normal() {
    // THREAD_PRIORITY_ABOVE_NORMAL.
    const ABOVE_NORMAL: i32 = 1;
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
    }
    // SAFETY: both calls take only the current-thread pseudo-handle (valid
    // for the call) and a priority value; failure just leaves the default.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), ABOVE_NORMAL);
    }
}

#[cfg(not(windows))]
fn raise_above_normal() {}

#[inline]
fn run_job(job: &Job) {
    // SAFETY: `job.func` is valid for the duration of `for_each_with`.
    let func = unsafe { &*job.func };
    loop {
        let idx = job.next.fetch_add(1, Ordering::Relaxed);
        if idx >= job.count {
            break;
        }
        if catch_unwind(AssertUnwindSafe(|| func(idx))).is_err() {
            job.panicked.store(true, Ordering::Release);
        }
    }
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(Pool::new)
}

/// Total concurrency available to [`for_each`] (calling thread + persistent workers).
/// Always at least 2 so callers clamping chunk counts to `2..=concurrency()` never panic
/// even if background thread creation failed.
pub(crate) fn concurrency() -> usize {
    let p = pool();
    p.spawned
        .get()
        .copied()
        .unwrap_or(p.target_workers)
        .saturating_add(1)
        .max(2)
}

/// Runs `f(0..count)` across the calling thread and persistent packet workers.
///
/// For `count <= 1`, runs inline with zero synchronization overhead.
pub(crate) fn for_each<F: Fn(usize) + Sync>(count: usize, f: F) {
    if count == 0 {
        return;
    }
    if count == 1 {
        f(0);
        return;
    }
    let p = pool();
    let workers = p.ensure_workers();
    p.for_each_with(workers, count, f);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    impl Pool {
        fn shutdown_for_test(&self) {
            let mut state = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.shutdown = true;
            self.wake.notify_all();
        }
    }

    #[test]
    fn for_each_handles_edge_counts_and_visits_every_index_once() {
        for count in [0, 1, 2, 3, 4, 5, 17, 64, 129] {
            let hits: Vec<AtomicUsize> = (0..count).map(|_| AtomicUsize::new(0)).collect();
            for_each(count, |idx| {
                hits[idx].fetch_add(1, Ordering::Relaxed);
            });
            for (idx, hit) in hits.iter().enumerate() {
                assert_eq!(hit.load(Ordering::Relaxed), 1, "count={count} idx={idx}");
            }
        }
    }

    #[test]
    fn for_each_stress_loop_has_no_races_or_hangs() {
        // High-iteration sequential stress loop exercising rapid stack `Job` teardown
        // right as the final worker decrements `remaining` and signals `done_cvar`.
        for round in 0..4_000usize {
            let count = 2 + (round % 31);
            let sum = AtomicUsize::new(0);
            for_each(count, |idx| {
                sum.fetch_add(idx + 1, Ordering::Relaxed);
            });
            assert_eq!(sum.load(Ordering::Relaxed), count * (count + 1) / 2);
        }

        // Concurrent callers exercise both the worker pool and the `try_lock` inline fallback.
        thread::scope(|scope| {
            for tid in 0..4usize {
                scope.spawn(move || {
                    for round in 0..500usize {
                        let count = 2 + ((tid * 7 + round) % 24);
                        let hits: Vec<AtomicUsize> =
                            (0..count).map(|_| AtomicUsize::new(0)).collect();
                        for_each(count, |idx| {
                            hits[idx].fetch_add(1, Ordering::Relaxed);
                        });
                        assert!(hits.iter().all(|h| h.load(Ordering::Relaxed) == 1));
                    }
                });
            }
        });
    }

    #[test]
    fn pool_with_zero_spawned_workers_falls_back_inline_without_deadlock() {
        let test_pool: &'static Pool = Box::leak(Box::new(Pool::with_target(3)));
        let _ = test_pool.spawned.set(0);
        let workers = test_pool.ensure_workers();
        assert_eq!(workers, 0);
        for count in [0, 1, 2, 16, 33] {
            let sum = AtomicUsize::new(0);
            test_pool.for_each_with(workers, count, |idx| {
                sum.fetch_add(idx + 1, Ordering::Relaxed);
            });
            assert_eq!(sum.load(Ordering::Relaxed), count * (count + 1) / 2);
        }
    }

    #[test]
    fn finished_chunks_do_not_wait_for_workers_that_have_not_started() {
        let pool: &'static Pool = Box::leak(Box::new(Pool::with_target(1)));
        let (done, completion) = std::sync::mpsc::channel();
        let caller = thread::spawn(move || {
            let hits = [AtomicUsize::new(0), AtomicUsize::new(0)];
            pool.for_each_with(1, 2, |i| {
                hits[i].fetch_add(1, Ordering::Relaxed);
            });
            done.send(hits.map(AtomicUsize::into_inner)).unwrap();
        });
        // Delay the worker until the caller should be done. Start it even on
        // timeout so a regression fails the test without stranding the caller.
        let result = completion.recv_timeout(Duration::from_secs(2));
        let worker = thread::spawn(move || pool.worker_loop());
        caller.join().unwrap();
        let claims = pool.worker_claims.load(Ordering::Relaxed);
        pool.shutdown_for_test();
        worker.join().unwrap();
        assert_eq!(result.unwrap(), [1, 1]);
        assert_eq!(claims, 0);
    }

    #[test]
    fn pool_with_partial_spawned_workers_completes_without_deadlock() {
        let test_pool: &'static Pool = Box::leak(Box::new(Pool::with_target(3)));
        // Simulate 2 of 3 worker spawns failing: only 1 worker actually starts.
        let handle = thread::Builder::new()
            .name("packet-worker-partial-test".into())
            .spawn(move || test_pool.worker_loop())
            .unwrap();
        let _ = test_pool.spawned.set(1);
        let workers = test_pool.ensure_workers();
        assert_eq!(workers, 1);

        for round in 0..400usize {
            let count = 2 + (round % 19);
            let hits: Vec<AtomicUsize> = (0..count).map(|_| AtomicUsize::new(0)).collect();
            test_pool.for_each_with(workers, count, |idx| {
                // Occasionally force the caller past the 256-iteration spin into `done_cvar.wait`.
                if round.is_multiple_of(50) && idx == count - 1 {
                    thread::sleep(Duration::from_micros(200));
                }
                hits[idx].fetch_add(1, Ordering::Relaxed);
            });
            assert!(hits.iter().all(|h| h.load(Ordering::Relaxed) == 1));
        }

        test_pool.shutdown_for_test();
        handle.join().unwrap();
    }

    #[test]
    fn panic_in_worker_propagates_without_poisoning_pool() {
        let test_pool: &'static Pool = Box::leak(Box::new(Pool::with_target(2)));
        let handles: Vec<_> = (0..2)
            .map(|i| {
                thread::Builder::new()
                    .name(format!("packet-worker-panic-test-{i}"))
                    .spawn(move || test_pool.worker_loop())
                    .unwrap()
            })
            .collect();
        let _ = test_pool.spawned.set(handles.len());

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            test_pool.for_each_with(handles.len(), 8, |idx| {
                if idx == 5 {
                    panic!("injected parallel worker panic");
                }
            });
        }));
        assert!(panicked.is_err());
        assert!(
            test_pool.submit.try_lock().is_ok(),
            "submit mutex must not be poisoned after a worker panic"
        );

        let sum = AtomicUsize::new(0);
        test_pool.for_each_with(handles.len(), 16, |idx| {
            sum.fetch_add(idx + 1, Ordering::Relaxed);
        });
        assert_eq!(sum.load(Ordering::Relaxed), 16 * 17 / 2);

        test_pool.shutdown_for_test();
        for handle in handles {
            handle.join().unwrap();
        }
    }

    #[test]
    fn small_job_claims_only_needed_workers_and_leaves_excess_asleep() {
        let pool: &'static Pool = Box::leak(Box::new(Pool::with_target(3)));
        let workers = pool.ensure_workers();
        assert_eq!(workers, 3);

        let single_before = pool.worker_claims.load(std::sync::atomic::Ordering::SeqCst);
        let single_hits = std::sync::atomic::AtomicUsize::new(0);
        pool.for_each_with(workers, 1, |_| {
            single_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        assert_eq!(single_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            pool.worker_claims.load(std::sync::atomic::Ordering::SeqCst) - single_before,
            0,
            "single-item work must run inline without waking any worker"
        );

        let pair_before = pool.worker_claims.load(std::sync::atomic::Ordering::SeqCst);
        let barrier = std::sync::Barrier::new(2);
        let pair_hits = std::sync::atomic::AtomicUsize::new(0);
        pool.for_each_with(workers, 2, |idx| {
            assert!(idx < 2);
            barrier.wait();
            pair_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        assert_eq!(pair_hits.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            pool.worker_claims.load(std::sync::atomic::Ordering::SeqCst) - pair_before,
            1,
            "two-item job with 3 workers must claim only one worker"
        );
        pool.shutdown_for_test();
    }
}
