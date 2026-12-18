//! A private Windows thread pool. One outstanding range at a time, no per-frame
//! task allocations. The submitting thread consumes unclaimed tiles as well.
use std::ffi::c_void;
use std::io;
use std::ops::Range;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering::*};
use windows_sys::Win32::System::Threading::*;

#[derive(Clone, Copy, Debug, Default)]
pub struct Report {
    pub items: usize,
    pub offloaded: usize,
    pub cpu_mask: usize,
    pub peak: u32,
    pub scheduled: bool,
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
    fn drain(&self, remote: bool) {
        let mut start = self.next.fetch_add(self.step, Relaxed);
        if start >= self.size {
            return;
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
    }
}

unsafe extern "system" fn service(_: PTP_CALLBACK_INSTANCE, context: *mut c_void, _: PTP_WORK) {
    // SAFETY: the work object owns a stable pointer into the executor's box.
    // The publisher waits for every callback before releasing the batch.
    unsafe {
        let entry = &*context.cast::<AtomicPtr<Batch>>();
        if let Some(batch) = entry.load(Acquire).as_ref() {
            batch.drain(true);
        }
    }
}

pub struct Executor {
    pool: PTP_POOL,
    work: PTP_WORK,
    parallelism: usize,
    entry: Box<AtomicPtr<Batch>>,
}

impl Executor {
    pub fn new(helpers: u32) -> io::Result<Self> {
        let helpers = helpers.min(usize::BITS - 1);
        let mut this = Self {
            pool: 0,
            work: 0,
            parallelism: helpers as usize + 1,
            entry: Box::default(),
        };
        if helpers == 0 {
            return Ok(this);
        }
        // SAFETY: only this object owns the pool and work. No callback can run
        // before publication. Partial construction is cleaned up by Drop.
        unsafe {
            this.pool = CreateThreadpool(ptr::null());
            if this.pool == 0 {
                return Err(io::Error::last_os_error());
            }
            SetThreadpoolThreadMaximum(this.pool, helpers);
            if SetThreadpoolThreadMinimum(this.pool, helpers) == 0 {
                return Err(io::Error::last_os_error());
            }
            let environment = TP_CALLBACK_ENVIRON_V3 {
                Version: 3,
                Pool: this.pool,
                CallbackPriority: TP_CALLBACK_PRIORITY_NORMAL,
                Size: size_of::<TP_CALLBACK_ENVIRON_V3>() as u32,
                ..Default::default()
            };
            let ctx = ptr::from_ref(&*this.entry).cast_mut().cast();
            this.work = CreateThreadpoolWork(Some(service), ctx, &environment);
            if this.work == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(this)
    }

    pub fn lanes(&self) -> usize {
        self.parallelism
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
        if n == 0 {
            return Report::default();
        }
        let batch = Batch {
            function,
            argument,
            size: n,
            step: n.div_ceil(self.parallelism * 4).max(128),
            next: AtomicUsize::new(0),
            helpers: AtomicUsize::new(0),
            processors: AtomicUsize::new(0),
            running: AtomicU32::new(0),
            peak: AtomicU32::new(0),
        };
        let count = (n.div_ceil(batch.step)).min(self.parallelism);
        if count <= 1
            || n < threshold
            || self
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
        // SAFETY: exclusive publication, no fallible operation between submit and wait.
        // Queued callbacks can be cancelled once the caller finds no unclaimed tiles.
        unsafe {
            for _ in 1..count {
                SubmitThreadpoolWork(self.work);
            }
            batch.drain(false);
            WaitForThreadpoolWorkCallbacks(self.work, 1);
        }
        self.entry.store(ptr::null_mut(), Release);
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
        // SAFETY: exclusive ownership precludes a remaining dispatch.
        unsafe {
            if self.work != 0 {
                CloseThreadpoolWork(self.work);
            }
            if self.pool != 0 {
                CloseThreadpool(self.pool);
            }
        }
    }
}
