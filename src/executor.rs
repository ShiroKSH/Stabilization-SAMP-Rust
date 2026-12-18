//! Dedicated helpers with a revocable ticket per thread. One outstanding range at a time, no per-frame
//! task allocations. The submitting thread consumes unclaimed tiles as well.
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
        self.processors.fetch_or(first | here(), Relaxed);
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

#[repr(align(64))]
#[derive(Default)]
struct Ticket {
    state: AtomicU32,
    items: AtomicU64,
}
struct Team {
    entry: AtomicPtr<Batch>,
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
    fn notify(&self) {
        self.round.fetch_add(1, Release);
        // SAFETY: the shared team owns the counter for every worker's lifetime.
        unsafe {
            WakeByAddressAll(self.round.as_ptr().cast());
        }
    }
    fn serve(&self, index: usize) {
        let ticket = &self.tickets[index];
        let door = &ticket.state;
        loop {
            let generation = self.round.load(Acquire);
            if self.closing.load(Acquire) {
                break;
            }
            if door
                .compare_exchange(OFFERED, TAKEN, Acquire, Relaxed)
                .is_ok()
            {
                let current = self.entry.load(Acquire);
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
    fn reclaim(&self, count: usize) {
        for ticket in &self.tickets[..count] {
            let door = &ticket.state;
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
}
impl Executor {
    pub fn new(helpers: u32) -> io::Result<Self> {
        let helpers = helpers.min(usize::BITS - 1) as usize;
        let team = Arc::new(Team {
            entry: AtomicPtr::new(ptr::null_mut()),
            round: AtomicU32::new(0),
            closing: AtomicBool::new(false),
            tickets: (0..helpers).map(|_| Ticket::default()).collect(),
        });
        let mut pool = Self {
            team,
            threads: Vec::with_capacity(helpers),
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
        if count <= 1
            || n < threshold
            || self
                .team
                .entry
                .compare_exchange(
                    ptr::null_mut(),
                    ptr::from_ref(&batch).cast_mut(),
                    AcqRel,
                    Acquire,
                )
                .is_err()
        {
            // SAFETY: the whole range belongs to this caller, no callback was submitted.
            unsafe { function(argument, 0..n) }
            return Report {
                items: n,
                cpu_mask: here(),
                peak: 1,
                ..Default::default()
            };
        }
        let requested = count - 1;
        for ticket in &self.team.tickets[..requested] {
            ticket.state.store(OFFERED, Release);
        }
        self.team.notify();
        batch.drain(false);
        self.team.reclaim(requested);
        self.team.entry.store(ptr::null_mut(), Release);
        Report {
            items: n,
            offloaded: batch.helpers.load(Acquire),
            cpu_mask: batch.processors.load(Acquire),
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
