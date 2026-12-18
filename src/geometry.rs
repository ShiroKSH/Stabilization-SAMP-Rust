//! Contiguous RenderWare vectors. A direction has no translation component.
use crate::executor::{Executor, Report};
use std::ffi::c_void;
use std::ops::Range;
use std::time::{Duration, Instant};
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod packed;

pub type Triple = [f32; 3];

/// One tracker per producer. An isolated transform should never have to
/// wake the whole pool just because it happened to follow a busy frame.
#[derive(Default, Clone, Copy)]
pub struct Series {
    end: Option<Instant>,
    consecutive: u8,
    elements: usize,
    previous_elements: usize,
}

impl Series {
    pub const fn new() -> Self {
        Self {
            end: None,
            consecutive: 0,
            elements: 0,
            previous_elements: 0,
        }
    }
    fn advance(&mut self, now: Instant, count: usize) -> bool {
        // Smaller batches need a longer series to offset the first wake-up.
        let minimum = if count < 12288 { 1048576 } else { 524288 };
        if let Some(end) = self.end {
            let gap = now.saturating_duration_since(end);
            if gap > Duration::from_micros(2) {
                self.previous_elements = if gap <= Duration::from_millis(100) {
                    self.elements
                } else {
                    0
                };
                self.consecutive = 0;
                self.elements = 0;
            }
        }
        self.consecutive = self.consecutive.saturating_add(1);
        self.elements = self.elements.saturating_add(count);
        self.consecutive > 8 && (self.previous_elements >= minimum || self.elements > minimum)
    }

    /// Apply the lower threshold only to sustained runs of eligible arrays.
    /// The caller still owns both arrays through the whole synchronous call.
    pub fn run<T>(
        &mut self,
        n: usize,
        normal: usize,
        burst: usize,
        run: impl FnOnce(usize) -> T,
    ) -> T {
        if burst == 0 || n < burst || n >= normal {
            return run(normal);
        }
        let threshold = if self.advance(Instant::now(), n) {
            burst
        } else {
            normal
        };
        let output = run(threshold);
        self.end = Some(Instant::now());
        output
    }
}

#[test]
fn small_series_need_more_work_before_waking_the_pool() {
    let mut series = Series::new();
    let mut now = Instant::now();
    for (n, length, first) in [
        (8192, 64, 129),
        (8192, 129, 129),
        (8192, 64, 9),
        (8192, 64, 129),
        (12288, 16, 9),
        (12288, 48, 43),
        (8192, 64, 129),
    ] {
        for i in 1..=length {
            assert_eq!(series.advance(now, n), i >= first);
            series.end = Some(now);
            now += Duration::from_micros(1);
        }
        now += Duration::from_millis(4);
    }
}

#[test]
fn series_waits_for_repeated_work_and_expires() {
    let mut series = Series::new();
    let mut now = Instant::now();
    for (length, first_parallel) in [(16, 33), (40, 33), (16, 9), (16, 33), (32, 33)] {
        for i in 1..=length {
            assert_eq!(series.advance(now, 16384), i >= first_parallel);
            now += Duration::from_micros(10);
            series.end = Some(now);
            now += Duration::from_micros(1);
        }
        now += Duration::from_millis(4);
    }
    now += Duration::from_secs(1);
    for _ in 0..16 {
        assert!(!series.advance(now, 16384));
        series.end = Some(now);
    }
    assert_eq!(series.run(32768, 65536, 0, |t| t), 65536);
    assert_eq!(series.run(8192, 65536, 16384, |t| t), 65536);
    assert_eq!(series.run(65536, 65536, 16384, |t| t), 65536);
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Kind {
    Position,
    Direction,
}

#[derive(Copy, Clone, Debug)]
pub struct Axes([Triple; 4]);

impl Axes {
    pub fn new(rows: [Triple; 4]) -> Self {
        Self(rows)
    }
    pub fn map(&self, [x, y, z]: Triple, kind: Kind) -> Triple {
        let [a, b, c, origin] = &self.0;
        std::array::from_fn(|i| {
            let d = x * a[i] + y * b[i] + z * c[i];
            if kind == Kind::Direction {
                d
            } else {
                d + origin[i]
            }
        })
    }
}

struct Buffer {
    input: *const Triple,
    output: *mut Triple,
    transform: Axes,
    kind: Kind,
}
#[inline]
unsafe fn tile(ptr: *const c_void, range: Range<usize>) {
    // SAFETY: the submitter provides disjoint or exactly coincident buffers.
    // Read each triple before overwriting it. No slice covers a neighboring tile.
    unsafe {
        let job = &*ptr.cast::<Buffer>();
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let start = if range.len() >= 24 && is_x86_feature_detected!("avx2") {
            packed::eight(job, range.clone())
        } else {
            range.start
        };
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        let start = range.start;
        #[cfg(target_feature = "sse2")]
        if start != range.end {
            packed::rows(job, start..range.end);
        }
        #[cfg(not(target_feature = "sse2"))]
        for i in start..range.end {
            let v = job.input.add(i).read();
            job.output.add(i).write(job.transform.map(v, job.kind));
        }
    }
}
/// RenderWare can transform short arrays without reserving a work ticket.
/// The two buffers must be disjoint or exactly coincident for n triples.
#[cfg(any(test, target_arch = "x86"))]
#[inline]
pub(crate) unsafe fn local(
    transform: Axes,
    kind: Kind,
    input: *const Triple,
    output: *mut Triple,
    n: usize,
) {
    let b = Buffer {
        input,
        output,
        transform,
        kind,
    };
    unsafe { tile(std::ptr::from_ref(&b).cast(), 0..n) }
}
impl Executor {
    pub fn transform(
        &self,
        matrix: &Axes,
        kind: Kind,
        input: &[Triple],
        output: &mut [Triple],
        threshold: usize,
    ) -> Report {
        assert_eq!(input.len(), output.len());
        // SAFETY: the Rust borrows are disjoint, and the lengths match.
        unsafe {
            self.raw_transform(
                *matrix,
                kind,
                input.as_ptr(),
                output.as_mut_ptr(),
                input.len(),
                threshold,
            )
        }
    }
    pub fn apply(
        &self,
        matrix: &Axes,
        kind: Kind,
        values: &mut [Triple],
        threshold: usize,
    ) -> Report {
        let p = values.as_mut_ptr();
        // SAFETY: exact aliasing with an exclusive borrow of all points.
        unsafe { self.raw_transform(*matrix, kind, p, p, values.len(), threshold) }
    }
    /// Both arrays must be valid and aligned for n triples, disjoint or identical.
    /// No other access to output is allowed until this call returns.
    pub(crate) unsafe fn raw_transform(
        &self,
        transform: Axes,
        kind: Kind,
        input: *const Triple,
        output: *mut Triple,
        n: usize,
        threshold: usize,
    ) -> Report {
        let b = Buffer {
            input,
            output,
            transform,
            kind,
        };
        // Avoid spending most of a short AVX2 batch claiming new ranges.
        let grain = if n >= 8192 { 1024 } else { 128 };
        // SAFETY: the range kernel does not unwind or retain pointers.
        unsafe { self.dispatch_tiled(n, threshold, grain, tile, std::ptr::from_ref(&b).cast()) }
    }
}

#[cfg(all(test, target_feature = "sse2"))]
#[test]
#[ignore = "timing comparison for a release build"]
fn short_ranges() {
    use std::hint::black_box;
    let matrix = Axes::new([
        [0.2, 0.3, 0.4],
        [0.1, -0.5, 0.25],
        [1.01, 0.001, -0.6],
        [-13., 15., 11.25],
    ]);
    for n in [1, 2, 3, 4, 8, 12, 16, 24, 31, 32, 63, 512, 16384, 65536] {
        let input: Vec<_> = (0..n).map(|i| [3., i as f32 * -1.02, 10.1]).collect();
        let mut output = vec![[0.; 3]; n];
        let job = Buffer {
            transform: matrix,
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            kind: Kind::Position,
        };
        let cycles = (120000 / n).max(4);
        let measure = |run: &mut dyn FnMut(&Buffer)| {
            let mut samples = [0; 7];
            for time in &mut samples {
                let start = Instant::now();
                for _ in 0..cycles {
                    run(black_box(&job));
                }
                *time = start.elapsed().as_nanos() * 10 / cycles as u128;
            }
            for (p, q) in input.iter().zip(&output) {
                assert_eq!(
                    matrix.map(*p, job.kind).map(f32::to_bits),
                    q.map(f32::to_bits)
                );
            }
            samples.sort_unstable();
            samples[3] as f64 / 10.
        };
        let serial = measure(&mut |j| unsafe {
            for i in 0..n {
                let v = j.input.add(i).read();
                j.output.add(i).write(j.transform.map(v, j.kind));
            }
        });
        let sse = measure(&mut |j| unsafe {
            packed::rows(j, 0..n);
        });
        let avx = if is_x86_feature_detected!("avx2") && n >= 8 {
            measure(&mut |j| unsafe {
                let tail = packed::eight(j, 0..n);
                if tail < n {
                    packed::rows(j, tail..n)
                }
            })
        } else {
            0.
        };
        println!("batch={n} ns scalar={serial} sse={sse} avx={avx}");
    }
}
