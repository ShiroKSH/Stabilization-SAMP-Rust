//! One observation per contributor to a scheduled job. The counters are
//! optional and updated by the publisher after every ticket is reclaimed.
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

pub(crate) struct Coverage {
    allowed: usize,
    singles: usize,
    shared: Vec<usize>,
    widths: Box<[AtomicU32]>,
}

pub(crate) struct Sample {
    pub jobs: u64,
    pub target: usize,
    pub widest: usize,
    pub full: u32,
    pub unknown: u32,
}

impl Coverage {
    pub fn discover() -> Self {
        let mask = crate::hardware::masks().map_or(0, |p| p.0);
        Self::new(mask, &crate::hardware::partitions())
    }

    fn new(allowed: usize, cores: &[usize]) -> Self {
        let mut singles = 0;
        let mut shared = Vec::new();
        let mut available = allowed;
        for &siblings in cores {
            let group = siblings & allowed;
            if group == 0 {
                continue;
            }
            if group & available != group {
                return Self::unavailable();
            }
            available &= !group;
            if group.is_power_of_two() {
                singles |= group;
            } else {
                shared.push(group);
            }
        }
        if available != 0 {
            return Self::unavailable();
        }
        let count = singles.count_ones() as usize + shared.len();
        Self {
            allowed,
            singles,
            shared,
            widths: (0..=count).map(|_| AtomicU32::new(0)).collect(),
        }
    }

    fn unavailable() -> Self {
        Self {
            allowed: 0,
            singles: 0,
            shared: Vec::new(),
            widths: Box::new([AtomicU32::new(0)]),
        }
    }

    pub fn record(&self, mask: usize) {
        // Bucket zero means Windows did not identify every participating
        // processor within the original affinity and physical core mapping.
        let width = if mask & !self.allowed != 0 {
            0
        } else {
            (self.singles & mask).count_ones() as usize
                + self
                    .shared
                    .iter()
                    .filter(|&&group| mask & group != 0)
                    .count()
        };
        self.widths[width].fetch_add(1, Relaxed);
    }

    pub fn sample(&self) -> Sample {
        let unknown = self.widths[0].swap(0, Relaxed);
        let mut result = Sample {
            jobs: u64::from(unknown),
            target: self.widths.len() - 1,
            widest: 0,
            full: 0,
            unknown,
        };
        for (width, bucket) in self.widths.iter().enumerate().skip(1) {
            let jobs = bucket.swap(0, Relaxed);
            if jobs > 0 {
                result.jobs += u64::from(jobs);
                result.widest = width;
                if width == result.target {
                    result.full = jobs;
                }
            }
        }
        result
    }
}

impl fmt::Display for Sample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pool_jobs={} pool_unmapped={}", self.jobs, self.unknown)?;
        if self.target == 0 {
            return write!(
                f,
                " pool_target_cores=na widest_job_cores=na all_core_jobs=na"
            );
        }
        write!(
            f,
            " pool_target_cores={} widest_job_cores={} all_core_jobs={}",
            self.target, self.widest, self.full
        )
    }
}

#[test]
fn jobs_require_distinct_physical_cores_in_the_same_batch() {
    let c = Coverage::new(0b110_1111, &[3, 12, 48, 192]);
    c.record(3);
    c.record(12);
    c.record(96);
    assert_eq!(
        c.sample().to_string(),
        "pool_jobs=3 pool_unmapped=0 pool_target_cores=4 widest_job_cores=2 all_core_jobs=0"
    );
    c.record(0b110_0101);
    c.record(0b010_1111);
    c.record(0b110_1111);
    c.record(16);
    c.record(0);
    assert_eq!(
        c.sample().to_string(),
        "pool_jobs=5 pool_unmapped=2 pool_target_cores=4 widest_job_cores=4 all_core_jobs=2"
    );
    assert_eq!(c.sample().jobs, 0);
}

#[test]
fn incomplete_or_overlapping_topology_cannot_report_success() {
    for groups in [vec![], vec![1, 2], vec![3, 6, 8]] {
        let c = Coverage::new(15, &groups);
        c.record(15);
        assert_eq!(
            c.sample().to_string(),
            "pool_jobs=1 pool_unmapped=1 pool_target_cores=na widest_job_cores=na all_core_jobs=na"
        );
    }
}
