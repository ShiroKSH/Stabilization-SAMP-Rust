use crate::executor::Report;
mod callers;
#[cfg(any(test, target_arch = "x86"))]
pub(crate) mod cores;
#[cfg(any(test, target_arch = "x86"))]
pub(crate) mod threads;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

const SOURCES: usize = 16;
static NEXT_SOURCE: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static SOURCE: usize = NEXT_SOURCE.fetch_add(1, Relaxed) % SOURCES;
}

// Keep frequent short transforms on separate cache lines. After wraparound
// two threads may share a line, so the counters always remain atomic.
#[repr(align(64))]
#[derive(Default)]
pub(crate) struct Traffic {
    points: AtomicU32,
    directions: AtomicU32,
    largest: AtomicU32,
    short: [[AtomicU32; 32]; 2],
    carried: AtomicU64,
    native: AtomicU32,
    local: AtomicU64,
}

#[derive(Default)]
pub struct Counters {
    traffic: [Traffic; SOURCES],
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
    #[inline]
    fn current(&self) -> &Traffic {
        &self.traffic[SOURCE.with(|s| *s)]
    }

    pub fn call(&self, count: u32, position: bool) {
        self.begin(count, position);
    }

    // One increment accounts for the call, length and transform type.
    // Derive element counts and maxima when sampling, outside the hot path.
    #[cfg(any(test, target_arch = "x86"))]
    #[inline]
    pub(crate) fn tiny(&self, count: usize, position: bool) {
        let line = self.current();
        if line.short[usize::from(!position)][count].fetch_add(1, Relaxed) == u32::MAX {
            // A long sampling interval can contain more than 2^32 calls.
            // Keep the 64-bit element count even when the call count wraps.
            line.carried.fetch_add((count as u64) << 32, Relaxed);
            line.largest.fetch_max(count as u32, Relaxed);
        }
    }

    #[inline]
    pub(crate) fn begin(&self, count: u32, position: bool) -> &Traffic {
        let line = self.current();
        let key = if position {
            &line.points
        } else {
            &line.directions
        };
        key.fetch_add(1, Relaxed);
        if count > line.largest.load(Relaxed) {
            line.largest.fetch_max(count, Relaxed);
        }
        line
    }
    pub(crate) fn burst(&self) {
        self.bursts.fetch_add(1, Relaxed);
    }
    pub fn record(&self, r: Report) {
        if !r.scheduled {
            self.current().local.fetch_add(r.items as u64, Relaxed);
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
        let mut sample = Sample {
            parallel: self.parallel.swap(0, Relaxed),
            bursts: self.bursts.swap(0, Relaxed),
            elements: self.elements.swap(0, Relaxed),
            helpers: by_caller.total(),
            mask: self.cpu.swap(0, Relaxed),
            peak: self.peak.swap(0, Relaxed),
            ..Default::default()
        };
        for line in &self.traffic {
            sample.points = sample.points.wrapping_add(line.points.swap(0, Relaxed));
            sample.directions = sample
                .directions
                .wrapping_add(line.directions.swap(0, Relaxed));
            sample.largest = sample.largest.max(line.largest.swap(0, Relaxed));
            sample.native = sample.native.wrapping_add(line.native.swap(0, Relaxed));
            sample.short += line.carried.swap(0, Relaxed);
            for (bins, calls) in line
                .short
                .iter()
                .zip([&mut sample.points, &mut sample.directions])
            {
                for (n, bin) in bins.iter().enumerate() {
                    let value = bin.swap(0, Relaxed);
                    if value != 0 {
                        *calls = calls.wrapping_add(value);
                        sample.short += u64::from(value) * n as u64;
                        sample.largest = sample.largest.max(n as u32);
                    }
                }
            }
            sample.local += line.local.swap(0, Relaxed);
        }
        sample.local += sample.short;
        (sample, by_caller)
    }
}
#[cfg(any(test, target_arch = "x86"))]
impl Traffic {
    #[inline]
    pub(crate) fn local(&self, n: u32) {
        self.local.fetch_add(u64::from(n), Relaxed);
    }

    pub(crate) fn native(&self) {
        self.native.fetch_add(1, Relaxed);
    }
}

#[test]
fn short_totals_survive_a_full_bin() {
    let stats = Counters::default();
    stats.current().short[0][31].store(u32::MAX, Relaxed);
    stats.tiny(31, true);
    stats.tiny(3, false);
    let sample = stats.sample();
    assert_eq!(
        (sample.points, sample.directions, sample.largest),
        (0, 1, 31)
    );
    assert_eq!(sample.short, (31u64 << 32) + 3);
    assert_eq!(sample.local, sample.short);
    assert_eq!(stats.sample().short, 0);
}

#[test]
fn shared_lines_and_concurrent_sampling_preserve_totals() {
    let counters = Counters::default();
    let mut total = Sample::default();
    let mut drain = || {
        let part = counters.sample();
        total.points += part.points;
        total.directions += part.directions;
        total.native += part.native;
        total.short += part.short;
        total.local += part.local;
        total.largest = total.largest.max(part.largest);
    };
    const WRITERS: usize = SOURCES + 3;
    const RUNS: u32 = 4096;
    let start = std::sync::Barrier::new(WRITERS);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..WRITERS)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    for _ in 0..RUNS {
                        counters.tiny(7, true);
                        counters.begin(129, false).local(129);
                        counters.begin(0, true).native();
                    }
                })
            })
            .collect();
        while workers.iter().any(|w| !w.is_finished()) {
            drain();
            std::thread::yield_now();
        }
    });
    drain();
    let batches = WRITERS as u32 * RUNS;
    assert_eq!(total.points, 2 * batches);
    assert_eq!(total.directions, batches);
    assert_eq!(total.native, batches);
    assert_eq!(total.short, u64::from(batches) * 7);
    assert_eq!(total.local, u64::from(batches) * 136);
    assert_eq!(total.largest, 129);
    assert_eq!(counters.sample().local, 0);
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
    /// CPU seconds spent by helpers per wall second of the same interval.
    pub fn occupancy(&self, elapsed: std::time::Duration) -> Option<f64> {
        if self.prev.len() != self.next.len() || elapsed.is_zero() {
            return None;
        }
        let ticks = self
            .prev
            .iter()
            .zip(self.next)
            .try_fold(0u64, |sum, (a, b)| {
                sum.checked_add(b.cpu_ticks?.checked_sub(a.cpu_ticks?)?)
            })?;
        Some(ticks as f64 * 1e-7 / elapsed.as_secs_f64())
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
    let second = std::time::Duration::from_secs(1);
    assert_eq!(WorkerDelta::new(&previous, &next).occupancy(second), None);
    let a = [stat(1, Some(5)), stat(0, Some(20))];
    let b = [stat(6, Some(10_000_005)), stat(1, Some(5_000_020))];
    assert_eq!(WorkerDelta::new(&a, &b).occupancy(second), Some(1.5));
    assert_eq!(WorkerDelta::new(&b, &a).occupancy(second), None);
    assert_eq!(WorkerDelta::new(&a, &b[..1]).occupancy(second), None);
    assert_eq!(
        WorkerDelta::new(&a, &b).occupancy(std::time::Duration::ZERO),
        None
    );
    assert_eq!(
        WorkerDelta::new(&previous, &next).to_string(),
        "busy_helpers=2 worker_items=0,11,1 worker_ms=0.000,na,15.625"
    );
}
