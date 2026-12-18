//! Three independent callers can share the same helpers. Each caller retains
//! its own stack batch and revokes any unclaimed tickets before returning.
use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::ops::Range;
use std::os::windows::io::AsRawHandle;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::thread::{Builder, JoinHandle};
use windows_sys::Win32::System::Threading::*;

#[derive(Clone, Copy, Debug, Default)]
pub struct Report {
    pub items: usize,
    pub offloaded: usize,
    pub cpu_mask: usize,
    pub peak: u32,
    pub scheduled: bool,
}

impl Report {
    pub(crate) fn merge(&mut self, other: Self) {
        self.items = self.items.saturating_add(other.items);
        self.offloaded = self.offloaded.saturating_add(other.offloaded);
        self.cpu_mask |= other.cpu_mask;
        self.peak = self.peak.max(other.peak);
        self.scheduled |= other.scheduled;
    }
}

/// Cumulative work for a single stage across many frames.
#[derive(Clone, Copy, Debug, Default)]
pub struct WorkTotals {
    pub items: u64,
    pub helpers: u64,
    pub mask: usize,
    pub peak: u32,
}
impl WorkTotals {
    pub(crate) fn add(&mut self, work: Report) {
        self.items += work.items as u64;
        self.helpers += work.offloaded as u64;
        self.mask |= work.cpu_mask;
        self.peak = self.peak.max(work.peak);
    }
}

type Run = unsafe fn(*const c_void, Range<usize>);

struct Batch {
    function: Run,
    argument: *const c_void,
    size: usize,
    step: usize,
    next: AtomicUsize,
    helpers: AtomicUsize,
    processors: AtomicUsize,
    running: AtomicU32,
    peak: AtomicU32,
}

fn here() -> usize {
    // SAFETY: GetCurrentProcessorNumber takes no arguments.
    1usize
        .checked_shl(unsafe { GetCurrentProcessorNumber() })
        .unwrap_or(0)
}

impl Batch {
    fn drain(&self, remote: bool) -> usize {
        let mut start = self.next.fetch_add(self.step, Relaxed);
        if start >= self.size {
            return 0;
        }
        let mut rows = 0;
        let current = self.running.fetch_add(1, Relaxed) + 1;
        self.peak.fetch_max(current, Relaxed);
        let first = here();
        loop {
            let end = (start + self.step).min(self.size);
            // SAFETY: fetch_add gives each invocation a disjoint interval. dispatch
            // keeps the context and both buffers alive until all callbacks return.
            unsafe { (self.function)(self.argument, start..end) }
            rows += end - start;
            start = self.next.fetch_add(self.step, Relaxed);
            if start >= self.size {
                break;
            }
        }
        self.running.fetch_sub(1, Relaxed);
        // One observation per participant with work. A thread migrating
        // during a batch must not count twice toward that batch's width.
        self.processors.fetch_or(first, Relaxed);
        if remote {
            self.helpers.fetch_add(rows, Relaxed);
        }
        rows
    }
}

const FREE: u32 = 0;
const OFFERED: u32 = 1;
const TAKEN: u32 = 2;
const WAITED: u32 = 3;
const SLOTS: usize = 3;

thread_local! {
    // A tile can call a second kernel, for example when decoding a mesh.
    // Keep that work local rather than publishing a nested batch.
    static IN_BATCH: Cell<bool> = const { Cell::new(false) };
}

#[repr(align(64))]
#[derive(Default)]
struct Ticket {
    state: [AtomicU32; SLOTS],
    items: AtomicU64,
}
struct Team {
    entries: [AtomicPtr<Batch>; SLOTS],
    round: AtomicU32,
    closing: AtomicBool,
    tickets: Box<[Ticket]>,
}

fn sleep_while(word: &AtomicU32, value: u32) {
    // SAFETY: Windows compares four bytes atomically. Both addresses stay
    // valid until the wait returns, including during executor shutdown.
    unsafe {
        WaitOnAddress(
            word.as_ptr().cast(),
            std::ptr::from_ref(&value).cast(),
            size_of::<u32>(),
            u32::MAX,
        );
    }
}
impl Team {
    fn reserve(&self, batch: &Batch) -> Option<usize> {
        if IN_BATCH.get() {
            return None;
        }
        let ptr = ptr::from_ref(batch).cast_mut();
        self.entries.iter().position(|entry| {
            entry.load(Relaxed).is_null()
                && entry
                    .compare_exchange(ptr::null_mut(), ptr, AcqRel, Relaxed)
                    .is_ok()
        })
    }

    fn notify(&self) {
        self.round.fetch_add(1, Release);
        // SAFETY: the shared team owns the counter for every worker's lifetime.
        unsafe {
            WakeByAddressAll(self.round.as_ptr().cast());
        }
    }
    fn serve(&self, index: usize) {
        let ticket = &self.tickets[index];
        IN_BATCH.set(true);
        let mut next = index % SLOTS;
        loop {
            let generation = self.round.load(Acquire);
            if self.closing.load(Acquire) {
                break;
            }
            // Rotate the first candidate so a stream of short batches cannot
            // keep all helpers on the first publisher indefinitely.
            let slot = (0..SLOTS)
                .map(|offset| (next + offset) % SLOTS)
                .find(|&slot| {
                    let door = &ticket.state[slot];
                    door.load(Relaxed) == OFFERED
                        && door
                            .compare_exchange(OFFERED, TAKEN, Acquire, Relaxed)
                            .is_ok()
                });
            if let Some(slot) = slot {
                next = (slot + 1) % SLOTS;
                let door = &ticket.state[slot];
                let current = self.entries[slot].load(Acquire);
                // SAFETY: a taken ticket forces the submitter to wait for this
                // exact worker. It cannot revoke the batch while a ticket is held.
                let count = unsafe { (*current).drain(true) };
                if count > 0 {
                    ticket.items.fetch_add(count as u64, Relaxed);
                }
                if door.swap(FREE, AcqRel) == WAITED {
                    // SAFETY: the submitter shares this ticket until completion.
                    unsafe {
                        WakeByAddressSingle(door.as_ptr().cast());
                    }
                }
            } else {
                sleep_while(&self.round, generation);
            }
        }
    }
    fn reclaim(&self, slot: usize, count: usize) {
        for ticket in &self.tickets[..count] {
            let door = &ticket.state[slot];
            if door.compare_exchange(OFFERED, FREE, AcqRel, Acquire) != Err(TAKEN) {
                continue;
            }
            for _ in 0..48 {
                if door.load(Acquire) == FREE {
                    break;
                }
                std::hint::spin_loop();
            }
            if door
                .compare_exchange(TAKEN, WAITED, AcqRel, Acquire)
                .is_ok()
            {
                while door.load(Acquire) == WAITED {
                    sleep_while(door, WAITED);
                }
            }
        }
    }
}

pub struct Executor {
    team: Arc<Team>,
    threads: Vec<JoinHandle<()>>,
    #[cfg(any(test, target_arch = "x86"))]
    telemetry: std::sync::OnceLock<crate::counters::cores::Coverage>,
}
impl Executor {
    pub fn new(helpers: u32) -> io::Result<Self> {
        let helpers = helpers.min(usize::BITS - 1) as usize;
        let team = Arc::new(Team {
            entries: Default::default(),
            round: AtomicU32::new(0),
            closing: AtomicBool::new(false),
            tickets: (0..helpers).map(|_| Ticket::default()).collect(),
        });
        let mut pool = Self {
            team,
            threads: Vec::with_capacity(helpers),
            #[cfg(any(test, target_arch = "x86"))]
            telemetry: Default::default(),
        };
        for lane in 0..helpers {
            let worker = Arc::clone(&pool.team);
            let thread = Builder::new()
                .name(format!("samp-geometry-{lane}"))
                .stack_size(256 * 1024)
                .spawn(move || worker.serve(lane))?;
            pool.threads.push(thread);
        }
        Ok(pool)
    }
    pub fn lanes(&self) -> usize {
        1 + self.threads.len()
    }

    #[cfg(any(test, target_arch = "x86"))]
    pub(crate) fn telemetry(&self) -> &crate::counters::cores::Coverage {
        self.telemetry
            .get_or_init(crate::counters::cores::Coverage::discover)
    }

    #[cfg(any(test, target_arch = "x86"))]
    pub(crate) fn worker_ids(&self) -> Vec<u32> {
        // SAFETY: the pool retains all handles throughout the logging session.
        self.threads
            .iter()
            .map(|h| unsafe { GetThreadId(h.as_raw_handle()) })
            .collect()
    }

    /// Cumulative completed items and CPU time per helper in spawn order.
    /// Read only from diagnostics, never inside a tile or on the render path.
    pub fn activity(&self) -> Vec<crate::counters::WorkerActivity> {
        self.threads
            .iter()
            .zip(self.team.tickets.iter())
            .map(|(handle, ticket)| {
                let items = ticket.items.load(Acquire);
                // SAFETY: this join handle keeps the Windows thread handle open.
                let cpu_ticks = unsafe { crate::counters::worker_ticks(handle.as_raw_handle()) };
                crate::counters::WorkerActivity { items, cpu_ticks }
            })
            .collect()
    }

    /// The kernel must accept disjoint concurrent ranges, must never unwind, and
    /// must keep the entire pointed-to object valid through dispatch.
    pub(crate) unsafe fn dispatch(
        &self,
        n: usize,
        threshold: usize,
        function: Run,
        argument: *const c_void,
    ) -> Report {
        // SAFETY: the same lifetime and range contract applies for all grain sizes.
        unsafe { self.dispatch_tiled(n, threshold, 128, function, argument) }
    }

    /// Same contract as dispatch. Independent uploads use a much smaller
    /// minimum tile than the array kernels.
    pub(crate) unsafe fn dispatch_tiled(
        &self,
        n: usize,
        threshold: usize,
        grain: usize,
        function: Run,
        argument: *const c_void,
    ) -> Report {
        if n == 0 {
            return Report::default();
        }
        let batch = Batch {
            function,
            argument,
            size: n,
            step: n.div_ceil(self.lanes() * 4).max(grain),
            next: AtomicUsize::new(0),
            helpers: AtomicUsize::new(0),
            processors: AtomicUsize::new(0),
            running: AtomicU32::new(0),
            peak: AtomicU32::new(0),
        };
        let count = (n.div_ceil(batch.step)).min(self.lanes());
        let slot = if count > 1 && n >= threshold {
            self.team.reserve(&batch)
        } else {
            None
        };
        let Some(slot) = slot else {
            // SAFETY: the whole range belongs to this caller, no callback was submitted.
            unsafe { function(argument, 0..n) }
            return Report {
                items: n,
                cpu_mask: here(),
                peak: 1,
                ..Default::default()
            };
        };
        let requested = count - 1;
        for ticket in &self.team.tickets[..requested] {
            ticket.state[slot].store(OFFERED, Release);
        }
        self.team.notify();
        IN_BATCH.set(true);
        batch.drain(false);
        IN_BATCH.set(false);
        self.team.reclaim(slot, requested);
        self.team.entries[slot].store(ptr::null_mut(), Release);
        let cpu_mask = batch.processors.load(Acquire);
        #[cfg(any(test, target_arch = "x86"))]
        if let Some(coverage) = self.telemetry.get() {
            coverage.record(cpu_mask);
        }
        Report {
            items: n,
            offloaded: batch.helpers.load(Acquire),
            cpu_mask,
            peak: batch.peak.load(Acquire),
            scheduled: true,
        }
    }
}
impl Drop for Executor {
    fn drop(&mut self) {
        self.team.closing.store(true, Release);
        self.team.notify();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[test]
fn three_callers_can_keep_their_own_batches_live() {
    use std::{sync::Barrier, thread};
    struct Gate<'a> {
        peers: &'a Barrier,
        first: AtomicBool,
        visited: [AtomicU32; 32],
    }
    unsafe fn work(raw: *const c_void, range: Range<usize>) {
        // SAFETY: the submitter retains the gate until dispatch returns.
        let gate = unsafe { &*raw.cast::<Gate<'_>>() };
        if !gate.first.swap(true, AcqRel) {
            gate.peers.wait();
        }
        for item in &gate.visited[range] {
            item.fetch_add(1, Relaxed);
        }
    }
    for producers in [3, 4] {
        let pool = Executor::new(7).unwrap();
        let barrier = Barrier::new(producers);
        thread::scope(|s| {
            let handles: Vec<_> = (0..producers)
                .map(|_| {
                    s.spawn(|| {
                        let gate = Gate {
                            peers: &barrier,
                            first: AtomicBool::new(false),
                            visited: Default::default(),
                        };
                        // SAFETY: all fields are synchronized, the callback only visits its range.
                        let r = unsafe {
                            pool.dispatch_tiled(32, 1, 1, work, std::ptr::from_ref(&gate).cast())
                        };
                        assert!(gate.visited.iter().all(|n| n.load(Acquire) == 1));
                        r
                    })
                })
                .collect();
            let reports: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            assert_eq!(
                reports.iter().filter(|r| r.scheduled).count(),
                3,
                "{reports:?}"
            );
            assert!(
                reports
                    .iter()
                    .filter(|r| !r.scheduled)
                    .all(|r| r.offloaded == 0)
            );
            let done: u64 = reports.iter().map(|r| r.offloaded as u64).sum();
            assert_eq!(done, pool.activity().iter().map(|v| v.items).sum::<u64>());
        });
    }
}

#[test]
fn nested_tiles_cannot_reserve_another_slot() {
    struct Context<'a> {
        pool: &'a Executor,
        nested: AtomicBool,
        total: AtomicUsize,
    }
    unsafe fn add(raw: *const c_void, range: Range<usize>) {
        // SAFETY: shared counters live through both synchronous dispatches.
        let data = unsafe { &*raw.cast::<Context<'_>>() };
        data.total.fetch_add(range.len(), Relaxed);
    }
    unsafe fn outer(raw: *const c_void, range: Range<usize>) {
        // SAFETY: each item executes a fresh inner call with the same counters.
        let data = unsafe { &*raw.cast::<Context<'_>>() };
        for _ in range {
            let report = unsafe { data.pool.dispatch_tiled(16, 1, 1, add, raw) };
            if report.scheduled {
                data.nested.store(true, Relaxed);
            }
        }
    }
    let pool = Executor::new(7).unwrap();
    let data = Context {
        pool: &pool,
        nested: AtomicBool::new(false),
        total: AtomicUsize::new(0),
    };
    let ptr = std::ptr::from_ref(&data).cast();
    // SAFETY: both functions use only synchronized fields of the stack context.
    unsafe {
        assert!(pool.dispatch_tiled(128, 1, 1, outer, ptr).scheduled);
        assert!(!data.nested.load(Relaxed));
        assert!(pool.dispatch_tiled(16, 1, 1, add, ptr).scheduled);
    }
    assert_eq!(data.total.load(Relaxed), 129 * 16);
}
