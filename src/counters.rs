use crate::executor::Report;
mod callers;
#[cfg(any(test, target_arch = "x86"))]
pub(crate) mod threads;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

#[derive(Default)]
pub struct Counters {
    points: AtomicU32,
    directions: AtomicU32,
    largest: AtomicU32,
    short: AtomicU64,
    native: AtomicU32,
    local: AtomicU64,
    parallel: AtomicU32,
    bursts: AtomicU32,
    elements: AtomicU64,
    helpers: callers::Callers,
    cpu: AtomicUsize,
    peak: AtomicU32,
}

#[derive(Default, Debug)]
pub struct Sample {
    pub points: u32,
    pub directions: u32,
    pub largest: u32,
    pub short: u64,
    pub native: u32,
    pub local: u64,
    pub parallel: u32,
    pub bursts: u32,
    pub elements: u64,
    pub helpers: u64,
    pub mask: usize,
    pub peak: u32,
}
impl Counters {
    pub fn call(&self, count: u32, position: bool) {
        let key = if position {
            &self.points
        } else {
            &self.directions
        };
        key.fetch_add(1, Relaxed);
        if count > self.largest.load(Relaxed) {
            self.largest.fetch_max(count, Relaxed);
        }
    }
    pub(crate) fn burst(&self) {
        self.bursts.fetch_add(1, Relaxed);
    }
    #[cfg(any(test, target_arch = "x86"))]
    pub(crate) fn local(&self, n: u32) {
        if n < 32 {
            self.short.fetch_add(u64::from(n), Relaxed);
        } else {
            self.local.fetch_add(u64::from(n), Relaxed);
        }
    }
    #[cfg(any(test, target_arch = "x86"))]
    pub(crate) fn native(&self) {
        self.native.fetch_add(1, Relaxed);
    }
    pub fn record(&self, r: Report) {
        if !r.scheduled {
            self.local.fetch_add(r.items as u64, Relaxed);
            return;
        }
        self.parallel.fetch_add(1, Relaxed);
        self.elements.fetch_add(r.items as u64, Relaxed);
        self.helpers.record(r.offloaded as u64);
        self.cpu.fetch_or(r.cpu_mask, Relaxed);
        self.peak.fetch_max(r.peak, Relaxed);
    }
    pub fn sample(&self) -> Sample {
        self.sample_by_caller().0
    }
    pub(crate) fn sample_by_caller(&self) -> (Sample, callers::Breakdown) {
        let by_caller = self.helpers.drain();
        let short = self.short.swap(0, Relaxed);
        let sample = Sample {
            points: self.points.swap(0, Relaxed),
            directions: self.directions.swap(0, Relaxed),
            largest: self.largest.swap(0, Relaxed),
            short,
            native: self.native.swap(0, Relaxed),
            local: self.local.swap(0, Relaxed) + short,
            parallel: self.parallel.swap(0, Relaxed),
            bursts: self.bursts.swap(0, Relaxed),
            elements: self.elements.swap(0, Relaxed),
            helpers: by_caller.total(),
            mask: self.cpu.swap(0, Relaxed),
            peak: self.peak.swap(0, Relaxed),
        };
        (sample, by_caller)
    }
}
impl std::fmt::Display for Sample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "points={} directions={} max_batch={} local_elements={} short_elements={} native_calls={} dispatched={} burst_dispatches={} elements={} helper_elements={} observed_cpus={} mask={:08X} peak_tasks={}",
            self.points,
            self.directions,
            self.largest,
            self.local,
            self.short,
            self.native,
            self.parallel,
            self.bursts,
            self.elements,
            self.helpers,
            self.mask.count_ones(),
            self.mask,
            self.peak
        )
    }
}

use std::time::Instant;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

fn process_ticks() -> Option<u64> {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: all four FILETIME values have separate, writable storage.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return None;
    }
    let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    ticks(kernel).checked_add(ticks(user))
}
pub struct ProcessMeter {
    wall: Instant,
    ticks: Option<u64>,
}
impl ProcessMeter {
    pub fn start() -> Self {
        Self {
            wall: Instant::now(),
            ticks: process_ticks(),
        }
    }
    /// Includes every active thread in the process. It is not a per-module counter.
    pub fn read(&mut self) -> Option<f64> {
        let then = std::mem::replace(self, Self::start());
        let delta = self.ticks?.checked_sub(then.ticks?)?;
        let seconds = self.wall.duration_since(then.wall).as_secs_f64();
        (seconds > 0.).then(|| delta as f64 * 1e-7 / seconds)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerActivity {
    pub items: u64,
    /// Kernel plus user time in Windows FILETIME units of 100 ns.
    pub cpu_ticks: Option<u64>,
}

pub(crate) unsafe fn worker_ticks(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
    use windows_sys::Win32::System::Threading::GetThreadTimes;
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the owner holds the thread handle for this synchronous query.
    if unsafe { GetThreadTimes(handle, &mut start, &mut end, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let time = |v: FILETIME| u64::from(v.dwHighDateTime) << 32 | u64::from(v.dwLowDateTime);
    time(kernel).checked_add(time(user))
}

pub struct WorkerDelta<'a> {
    prev: &'a [WorkerActivity],
    next: &'a [WorkerActivity],
}
impl<'a> WorkerDelta<'a> {
    pub fn new(prev: &'a [WorkerActivity], next: &'a [WorkerActivity]) -> Self {
        Self { prev, next }
    }
}
impl std::fmt::Display for WorkerDelta<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pairs = || self.prev.iter().zip(self.next);
        let busy = pairs().filter(|(p, n)| p.items != n.items).count();
        write!(f, "busy_helpers={busy} worker_items=")?;
        for (i, (a, b)) in pairs().enumerate() {
            if i > 0 {
                write!(f, ",")?;
            }
            write!(f, "{}", b.items.wrapping_sub(a.items))?;
        }
        write!(f, " worker_ms=")?;
        for (i, (a, b)) in pairs().enumerate() {
            if i > 0 {
                write!(f, ",")?;
            }
            match b
                .cpu_ticks
                .and_then(|total| total.checked_sub(a.cpu_ticks?))
            {
                Some(delta) => write!(f, "{:.3}", delta as f64 / 10000.)?,
                None => write!(f, "na")?,
            }
        }
        Ok(())
    }
}

#[test]
fn distinguishes_work_done_from_coarse_cpu_samples() {
    let stat = |items, cpu_ticks| WorkerActivity { items, cpu_ticks };
    let previous = [stat(1, Some(3)), stat(9, None), stat(4, Some(10000))];
    let next = [stat(1, Some(3)), stat(20, Some(3)), stat(5, Some(166250))];
    assert_eq!(
        WorkerDelta::new(&previous, &next).to_string(),
        "busy_helpers=2 worker_items=0,11,1 worker_ms=0.000,na,15.625"
    );
}
