//! Contiguous RenderWare vectors. A direction has no translation component.
use crate::executor::{Executor, Report};
use std::ffi::c_void;
use std::ops::Range;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod packed;

pub type Triple = [f32; 3];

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
unsafe fn tile(ptr: *const c_void, range: Range<usize>) {
    // SAFETY: the submitter provides disjoint or exactly coincident buffers.
    // Read each triple before overwriting it. No slice covers a neighboring tile.
    unsafe {
        let job = &*ptr.cast::<Buffer>();
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let start = if range.len() >= 32 && is_x86_feature_detected!("avx2") {
            packed::eight(job, range.clone())
        } else {
            range.start
        };
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        let start = range.start;
        for i in start..range.end {
            let v = job.input.add(i).read();
            job.output.add(i).write(job.transform.map(v, job.kind));
        }
    }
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
        // SAFETY: the range kernel does not unwind or retain pointers.
        unsafe { self.dispatch(n, threshold, tile, std::ptr::from_ref(&b).cast()) }
    }
}
