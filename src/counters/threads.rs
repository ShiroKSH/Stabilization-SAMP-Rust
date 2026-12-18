//! CPU distribution among threads observed at both ends of a log interval.
use super::callers::{Breakdown, Identity};
use std::collections::HashMap;
use std::fmt;
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, FILETIME};
use windows_sys::Win32::System::Diagnostics::ProcessSnapshotting::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};

type Times = HashMap<Identity, u64>;

struct Snapshot(HPSS);
impl Drop for Snapshot {
    fn drop(&mut self) {
        unsafe {
            PssFreeSnapshot(GetCurrentProcess(), self.0);
        }
    }
}
struct Cursor(HPSSWALK);
impl Drop for Cursor {
    fn drop(&mut self) {
        unsafe {
            PssWalkMarkerFree(self.0);
        }
    }
}

fn ticks(t: FILETIME) -> u64 {
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}

fn capture() -> Option<Times> {
    let mut snapshot = std::ptr::null_mut();
    let mut cursor = std::ptr::null_mut();
    // SAFETY: the target is always this process. Only thread metadata is
    // requested, without contexts, memory or handles. Keep just CPU times
    // and the identity needed to distinguish recycled thread numbers.
    unsafe {
        if PssCaptureSnapshot(GetCurrentProcess(), PSS_CAPTURE_THREADS, 0, &mut snapshot)
            != ERROR_SUCCESS
        {
            return None;
        }
        let snapshot = Snapshot(snapshot);
        if PssWalkMarkerCreate(std::ptr::null(), &mut cursor) != ERROR_SUCCESS {
            return None;
        }
        let cursor = Cursor(cursor);
        let mut times = Times::new();
        let process = GetCurrentProcessId();
        loop {
            let mut item = PSS_THREAD_ENTRY::default();
            let result = PssWalkSnapshot(
                snapshot.0,
                PSS_WALK_THREADS,
                cursor.0,
                std::ptr::from_mut(&mut item).cast(),
                size_of::<PSS_THREAD_ENTRY>() as u32,
            );
            match result {
                ERROR_NO_MORE_ITEMS => break,
                ERROR_SUCCESS if item.ProcessId == process => {
                    let total = ticks(item.KernelTime).checked_add(ticks(item.UserTime))?;
                    times.insert((item.ThreadId, ticks(item.CreateTime)), total);
                }
                _ => return None,
            }
        }
        (!times.is_empty()).then_some(times)
    }
}

#[derive(Default, Debug)]
pub(crate) struct Distribution {
    matched: usize,
    active: usize,
    busiest: [u64; 3],
    ranked: [Identity; 3],
    total: u64,
}
impl Distribution {
    fn between(old: &Times, new: &Times) -> Self {
        let mut result = Self::default();
        for (thread, now) in new {
            let Some(mut delta) = old.get(thread).and_then(|then| now.checked_sub(*then)) else {
                continue;
            };
            result.matched += 1;
            if delta == 0 {
                continue;
            }
            result.total += delta;
            result.active += 1;
            let mut source = *thread;
            for (top, owner) in result.busiest.iter_mut().zip(&mut result.ranked) {
                if delta > *top || (delta == *top && source < *owner) {
                    std::mem::swap(&mut delta, top);
                    std::mem::swap(&mut source, owner);
                }
            }
        }
        result
    }

    pub(crate) fn attribution(&self, callers: &Breakdown, workers: &[u32]) -> String {
        let mut other = callers.total();
        let work = self.ranked.map(|key| {
            if key.0 != 0
                && let Some(n) = callers.work(key)
            {
                other -= n;
                n.to_string()
            } else {
                "na".into()
            }
        });
        let roles = self.ranked.map(|(id, _)| {
            if id == 0 {
                "na"
            } else if workers.contains(&id) {
                "worker"
            } else if workers.contains(&0) {
                "na"
            } else {
                "other"
            }
        });
        format!(
            "top3_helper_elements={} top3_roles={} unranked_helper_elements={} unknown_source={}",
            work.join(","),
            roles.join(","),
            other - callers.unknown,
            callers.unknown
        )
    }
}
impl fmt::Display for Distribution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "matched_threads={} active_threads={} matched_ms={:.3} top3_ms=",
            self.matched,
            self.active,
            self.total as f64 / 10000.
        )?;
        for (i, time) in self.busiest.iter().enumerate() {
            if i != 0 {
                write!(f, ",")?;
            }
            write!(f, "{:.3}", *time as f64 / 10000.)?;
        }
        if self.total == 0 {
            write!(f, " top3_pct=na")
        } else {
            let fraction = self.busiest.iter().sum::<u64>() as f64 / self.total as f64;
            write!(f, " top3_pct={:.1}", 100. * fraction)
        }
    }
}
pub(crate) struct Meter(Option<Times>);
impl Meter {
    pub fn start() -> Self {
        Self(capture())
    }
    pub fn read(&mut self) -> Distribution {
        let previous = std::mem::replace(self, Self::start());
        match (previous.0, &self.0) {
            (Some(old), Some(new)) => Distribution::between(&old, new),
            _ => Distribution::default(),
        }
    }
}

#[test]
fn recycled_threads_and_missing_samples_do_not_inflate_cpu_time() {
    let old = Times::from([
        ((5, 1), 0),
        ((6, 2), 5),
        ((2, 1), 0),
        ((3, 1), 0),
        ((4, 1), 0),
        ((7, 1), 0),
        ((8, 1), 10),
        ((9, 5), 1),
    ]);
    let new = Times::from([
        ((5, 1), 10000),
        ((6, 2), 5),
        ((2, 1), 20000),
        ((3, 1), 40000),
        ((4, 1), 30000),
        ((7, 4), 990000),
        ((8, 1), 9),
        ((10, 7), 970000),
    ]);
    assert_eq!(
        Distribution::between(&old, &new).to_string(),
        "matched_threads=5 active_threads=4 matched_ms=10.000 top3_ms=4.000,3.000,2.000 top3_pct=90.0"
    );
    assert!(
        Distribution::between(&old, &old)
            .to_string()
            .ends_with(" top3_pct=na")
    );
}

#[test]
fn attributes_only_matched_sources_in_cpu_order() {
    let before = Times::from([
        ((3, 1), 0),
        ((4, 2), 0),
        ((8, 3), 0),
        ((9, 4), 0),
        ((7, 5), 0),
    ]);
    let after = Times::from([
        ((3, 1), 900),
        ((4, 2), 1000),
        ((8, 3), 900),
        ((9, 4), 60),
        ((7, 6), 2000),
    ]);
    let counts = super::callers::Callers::default();
    counts.add(Some((4, 2)), 35);
    counts.add(Some((3, 1)), 4);
    counts.add(Some((3, 9)), 6);
    counts.add(Some((9, 4)), 10);
    counts.add(Some((7, 6)), 9);
    let stats = Distribution::between(&before, &after);
    assert_eq!(
        stats.attribution(&counts.drain(), &[8]),
        "top3_helper_elements=35,4,0 top3_roles=other,other,worker unranked_helper_elements=25 unknown_source=0"
    );
    counts.add(None, 8);
    assert_eq!(
        Distribution::default().attribution(&counts.drain(), &[]),
        "top3_helper_elements=na,na,na top3_roles=na,na,na unranked_helper_elements=0 unknown_source=8"
    );
}

#[test]
fn measures_current_process_thread_time() {
    use std::time::{Duration, Instant};
    let mut meter = Meter::start();
    assert!(meter.0.is_some());
    let counts = super::callers::Callers::default();
    counts.record(123);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(100) {
        std::hint::spin_loop();
    }
    let report = meter.read();
    let here = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let samples = counts.drain();
    let key = meter
        .0
        .as_ref()
        .unwrap()
        .keys()
        .find(|k| k.0 == here)
        .unwrap();
    assert_eq!(samples.work(*key), Some(123));
    println!("thread sample {report}");
    assert!(report.active > 0 && report.total > 0);
}

#[test]
#[ignore = "CPU distribution of single-threaded and parallel transforms"]
fn transforms_and_sampling_cost() {
    use crate::{
        executor::Executor,
        geometry::{Axes, Kind},
    };
    use std::time::{Duration, Instant};
    let pool = Executor::new(7).unwrap();
    let workers = pool.worker_ids();
    let mut coverage = pool.telemetry();
    let counters = super::Counters::default();
    let matrix = Axes::new([
        [0.5, 0.1, 0.6],
        [0.8, 1., -0.5],
        [1., -1., 0.4],
        [500., 700., 96.],
    ]);
    let input: Vec<_> = (0..262144).map(|i| [0.3, i as f32 * -0.2, 1.3]).collect();
    let mut output = vec![[0.; 3]; input.len()];
    let run = |out: &mut [crate::geometry::Triple], cutoff| {
        pool.transform(&matrix, Kind::Position, &input, out, cutoff)
    };
    for cutoff in [usize::MAX, 65536] {
        let warm = run(&mut output, cutoff);
        coverage.sample();
        let previous = pool.activity();
        let mut threads = Meter::start();
        let mut clock = super::ProcessMeter::start();
        let start = Instant::now();
        let mut mask = 0;
        let mut batches = 0;
        while start.elapsed() < Duration::from_millis(350) {
            let r = run(&mut output, cutoff);
            counters.record(r);
            mask |= r.cpu_mask;
            batches += 1;
        }
        let cores = clock.read().unwrap();
        let next = pool.activity();
        let helper_cores = super::WorkerDelta::new(&previous, &next)
            .occupancy(start.elapsed())
            .unwrap();
        let jobs = coverage.sample();
        let (counts, callers) = counters.sample_by_caller();
        assert_eq!(jobs.jobs, u64::from(counts.parallel));
        if cutoff == usize::MAX {
            assert_eq!(jobs.widest, 0);
            assert_eq!(counts.helpers, 0);
        }
        let stats = threads.read();
        assert!(stats.active != 0 && stats.total > 0);
        assert!(
            input
                .iter()
                .zip(&output)
                .all(|(p, q)| matrix.map(*p, Kind::Position) == *q)
        );
        println!(
            "transforms scheduled={} batches={batches} mask={mask:08X} cores={cores:.2} helper_cores={helper_cores:.3} {jobs} {stats} helper_elements={} {}",
            warm.scheduled,
            counts.helpers,
            stats.attribution(&callers, &workers)
        );
    }
    let mut times = [0; 31];
    let mut meter = Meter::start();
    let mut matched = 0;
    for elapsed in &mut times {
        let start = Instant::now();
        matched = meter.read().matched;
        *elapsed = start.elapsed().as_micros();
    }
    times.sort_unstable();
    println!(
        "sample threads={matched} median_us={} p95_us={}",
        times[15], times[29]
    );
}
