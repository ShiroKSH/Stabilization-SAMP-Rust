use crate::executor::Report;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

#[derive(Default)]
pub struct Counters {
    points: AtomicU32,
    directions: AtomicU32,
    largest: AtomicU32,
    local: AtomicU64,
    parallel: AtomicU32,
    elements: AtomicU64,
    helpers: AtomicU64,
    cpu: AtomicUsize,
    peak: AtomicU32,
}

#[derive(Default, Debug)]
pub struct Sample {
    pub points: u32,
    pub directions: u32,
    pub largest: u32,
    pub local: u64,
    pub parallel: u32,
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
    pub fn record(&self, r: Report) {
        if !r.scheduled {
            self.local.fetch_add(r.items as u64, Relaxed);
            return;
        }
        self.parallel.fetch_add(1, Relaxed);
        self.elements.fetch_add(r.items as u64, Relaxed);
        self.helpers.fetch_add(r.offloaded as u64, Relaxed);
        self.cpu.fetch_or(r.cpu_mask, Relaxed);
        self.peak.fetch_max(r.peak, Relaxed);
    }
    pub fn sample(&self) -> Sample {
        Sample {
            points: self.points.swap(0, Relaxed),
            directions: self.directions.swap(0, Relaxed),
            largest: self.largest.swap(0, Relaxed),
            local: self.local.swap(0, Relaxed),
            parallel: self.parallel.swap(0, Relaxed),
            elements: self.elements.swap(0, Relaxed),
            helpers: self.helpers.swap(0, Relaxed),
            mask: self.cpu.swap(0, Relaxed),
            peak: self.peak.swap(0, Relaxed),
        }
    }
}
impl std::fmt::Display for Sample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "points={} directions={} max_batch={} local_elements={} dispatched={} elements={} helper_elements={} observed_cpus={} mask={:08X} peak_tasks={}",
            self.points,
            self.directions,
            self.largest,
            self.local,
            self.parallel,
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
