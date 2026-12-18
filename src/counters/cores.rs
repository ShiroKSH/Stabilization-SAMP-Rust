//! One observation per contributor to a scheduled job. The counters are
//! optional and updated by the publisher after every ticket is reclaimed.
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
};

pub(crate) struct Coverage {
    allowed: usize,
    groups: Box<[usize]>,
    identity: bool,
    bins: Box<[AtomicU32]>,
}

/// Independent baseline for the pool's physical core counters.
pub struct Reader {
    source: Arc<Coverage>,
    last: Box<[u32]>,
}

/// Completed jobs since the previous read. A core contributes at most once
/// per job, even when both SMT siblings took part in the calculation.
pub struct Sample {
    pub jobs: u64,
    pub target: usize,
    pub widest: usize,
    pub full: u32,
    pub unknown: u32,
    /// Participation counts ordered by the lowest allowed CPU of each core.
    pub hits: Vec<u64>,
}

impl Coverage {
    pub fn discover() -> Self {
        let mask = crate::hardware::masks().map_or(0, |p| p.0);
        Self::new(mask, &crate::hardware::partitions())
    }

    fn new(allowed: usize, cores: &[usize]) -> Self {
        let mut available = allowed;
        let mut groups = Vec::new();
        for &siblings in cores {
            let group = siblings & allowed;
            if group == 0 {
                continue;
            }
            if group & available != group {
                return Self::unavailable();
            }
            available &= !group;
            groups.push(group);
        }
        if available != 0 {
            return Self::unavailable();
        }
        groups.sort_by_key(|mask| mask.trailing_zeros());
        let identity = groups.iter().enumerate().all(|(i, &g)| g == 1usize << i);
        let n = groups.len();
        // One atomic increment per job for up to eight cores, regardless of how
        // many participated. Bound memory on wider machines with separate totals.
        let bins = if n <= 8 { 1 << n } else { 1 + 2 * n };
        Self {
            allowed,
            groups: groups.into_boxed_slice(),
            identity,
            bins: (0..bins).map(|_| AtomicU32::new(0)).collect(),
        }
    }

    fn unavailable() -> Self {
        Self::new(0, &[])
    }

    pub fn record(&self, mask: usize) {
        let bits = if mask & !self.allowed != 0 {
            0
        } else if self.identity {
            mask
        } else {
            self.groups
                .iter()
                .enumerate()
                .fold(0usize, |bits, (i, &group)| {
                    bits | (usize::from(group & mask != 0) << i)
                })
        };
        let n = self.groups.len();
        if n <= 8 {
            self.bins[bits].fetch_add(1, Relaxed);
        } else {
            self.bins[bits.count_ones() as usize].fetch_add(1, Relaxed);
            let mut active = bits;
            while active != 0 {
                self.bins[n + 1 + active.trailing_zeros() as usize].fetch_add(1, Relaxed);
                active &= active - 1;
            }
        }
    }

    pub fn reader(self: &Arc<Self>) -> Reader {
        Reader {
            source: self.clone(),
            last: self.bins.iter().map(|b| b.load(Relaxed)).collect(),
        }
    }
}

impl Reader {
    /// Advances this reader only. On machines with more than eight physical
    /// cores a job crossing the boundary may update its width and its per-core
    /// counts in adjacent intervals. Read regularly before a bin wraps twice.
    pub fn sample(&mut self) -> Sample {
        let n = self.source.groups.len();
        let mut result = Sample {
            target: n,
            jobs: 0,
            widest: 0,
            full: 0,
            unknown: 0,
            hits: vec![0; n],
        };
        for (i, (bin, before)) in self.source.bins.iter().zip(&mut self.last).enumerate() {
            let current = bin.load(Relaxed);
            let count = current.wrapping_sub(*before);
            *before = current;
            if count == 0 {
                continue;
            }
            let width = if n <= 8 {
                for (id, hits) in result.hits.iter_mut().enumerate() {
                    if i & (1 << id) != 0 {
                        *hits += u64::from(count);
                    }
                }
                i.count_ones() as usize
            } else if i > n {
                result.hits[i - n - 1] = u64::from(count);
                continue;
            } else {
                i
            };
            result.jobs += u64::from(count);
            if width == 0 {
                result.unknown = count;
            } else {
                result.widest = result.widest.max(width);
                if width == n {
                    result.full = count;
                }
            }
        }
        result
    }
}

impl Sample {
    pub fn active(&self) -> usize {
        self.hits.iter().filter(|&&hits| hits != 0).count()
    }
}

impl fmt::Display for Sample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pool_jobs={} pool_unmapped={}", self.jobs, self.unknown)?;
        if self.target == 0 {
            return write!(
                f,
                " pool_target_cores=na widest_job_cores=na all_core_jobs=na pool_active_cores=na pool_core_jobs=na"
            );
        }
        write!(
            f,
            " pool_target_cores={} widest_job_cores={} all_core_jobs={} pool_active_cores={} pool_core_jobs=",
            self.target,
            self.widest,
            self.full,
            self.active()
        )?;
        for (i, count) in self.hits.iter().enumerate() {
            if i != 0 {
                f.write_str(",")?;
            }
            write!(f, "{count}")?;
        }
        Ok(())
    }
}

#[test]
fn jobs_require_distinct_physical_cores_in_the_same_batch() {
    let c = Arc::new(Coverage::new(0b110_1111, &[192, 3, 48, 12]));
    let mut log = c.reader();
    c.record(3);
    c.record(12);
    c.record(96);
    assert_eq!(
        log.sample().to_string(),
        "pool_jobs=3 pool_unmapped=0 pool_target_cores=4 widest_job_cores=2 all_core_jobs=0 pool_active_cores=4 pool_core_jobs=1,1,1,1"
    );
    c.record(0b110_0101);
    c.record(0b010_1111);
    c.record(0b110_1111);
    c.record(16);
    c.record(0);
    assert_eq!(
        log.sample().to_string(),
        "pool_jobs=5 pool_unmapped=2 pool_target_cores=4 widest_job_cores=4 all_core_jobs=2 pool_active_cores=4 pool_core_jobs=3,3,3,2"
    );
    assert_eq!(log.sample().jobs, 0);
}

#[test]
fn incomplete_or_overlapping_topology_cannot_report_success() {
    for groups in [vec![], vec![1, 2], vec![3, 6, 8]] {
        let c = Arc::new(Coverage::new(15, &groups));
        let mut log = c.reader();
        c.record(15);
        assert_eq!(
            log.sample().to_string(),
            "pool_jobs=1 pool_unmapped=1 pool_target_cores=na widest_job_cores=na all_core_jobs=na pool_active_cores=na pool_core_jobs=na"
        );
    }
}

#[test]
fn log_and_display_sample_independently_across_wraps() {
    let c = Arc::new(Coverage::new(255, &[1, 2, 4, 8, 16, 32, 64, 128]));
    c.bins[255].store(u32::MAX - 1, Relaxed);
    let mut log = c.reader();
    c.record(1);
    c.record(255);
    let mut hud = c.reader();
    c.record(255);
    c.record(128);
    assert_eq!(hud.sample().hits, [1, 1, 1, 1, 1, 1, 1, 2]);
    assert_eq!(hud.sample().active(), 0);
    c.record(128);
    let report = log.sample();
    assert_eq!((report.jobs, report.full, report.active()), (5, 2, 8));
    assert_eq!(report.hits, [3, 2, 2, 2, 2, 2, 2, 4]);
    assert_eq!(hud.sample().hits, [0, 0, 0, 0, 0, 0, 0, 1]);
}

#[test]
fn wide_topology_has_bounded_storage_and_independent_totals() {
    let groups: Vec<_> = (0..usize::BITS).rev().map(|i| 1usize << i).collect();
    let c = Arc::new(Coverage::new(usize::MAX, &groups));
    assert_eq!(c.bins.len(), 1 + groups.len() * 2);
    let mut log = c.reader();
    c.record(usize::MAX);
    c.record(1);
    c.record(groups[0]);
    c.record(0);
    let report = log.sample();
    assert_eq!((report.jobs, report.full, report.unknown), (4, 1, 1));
    assert_eq!(
        (report.active(), report.widest),
        (groups.len(), groups.len())
    );
    assert_eq!((report.hits[0], report.hits[groups.len() - 1]), (2, 2));
    assert_eq!(report.hits.iter().sum::<u64>(), groups.len() as u64 + 2);
    assert_eq!(log.sample().active(), 0);
}
