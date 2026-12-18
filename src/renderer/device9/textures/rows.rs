use super::{Level, invalid, valid_pitch};
use crate::executor::{Executor, Report};
use std::ffi::c_void;
use std::hash::{DefaultHasher, Hasher};
use std::ops::Range;
use std::ptr;
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D9::D3DLOCKED_RECT;
use windows::core::Result;

const SPLIT: usize = 512 * 1024;
const BLOCK: usize = 32 * 1024;

struct Pixels {
    start: *const u8,
    pitch: usize,
    row: usize,
    count: usize,
}

impl Pixels {
    // Only the payload is initialized. Combine adjacent rows if there is no padding.
    fn runs(&self, rows: Range<usize>) -> impl Iterator<Item = &[u8]> {
        let span = if self.pitch == self.row {
            rows.len()
        } else {
            1
        };
        rows.step_by(span).map(move |i| {
            // SAFETY: all nonempty ranges are within the validated read lock.
            unsafe { std::slice::from_raw_parts(self.start.add(i * self.pitch), span * self.row) }
        })
    }

    fn matches(&self, rows: Range<usize>, previous: &[u8]) -> bool {
        let mut offset = rows.start * self.row;
        self.runs(rows).all(|part| {
            let at = offset;
            offset += part.len();
            part == &previous[at..offset]
        })
    }

    unsafe fn copy(&self, rows: Range<usize>, dest: *mut u8) -> u64 {
        let start = rows.start * self.row;
        let mut offset = start;
        for part in self.runs(rows) {
            // SAFETY: the caller reserves the entire packed level, with each
            // worker writing only its assigned disjoint rows.
            unsafe { ptr::copy_nonoverlapping(part.as_ptr(), dest.add(offset), part.len()) };
            offset += part.len();
        }
        let mut hash = DefaultHasher::new();
        // SAFETY: this block has been completely initialized above.
        hash.write(unsafe { std::slice::from_raw_parts(dest.add(start), offset - start) });
        hash.finish()
    }

    // Pack requires exclusive writable storage for all packed rows until return.
    unsafe fn blocks(&self, action: Action<'_>, pool: &Executor, report: &mut Report) -> Vec<u64> {
        let height = (BLOCK / self.row).max(1);
        let count = self.count.div_ceil(height);
        let mut results = vec![0; count];
        let job = Job {
            pixels: self,
            height,
            action,
            results: results.as_mut_ptr(),
        };
        // SAFETY: owner holds the lock through dispatch. Workers receive only
        // immutable pixel data, their own output rows and one result per block.
        let work = unsafe { pool.dispatch_tiled(count, 1, 1, run, ptr::from_ref(&job).cast()) };
        report.items += work.items;
        report.offloaded += work.offloaded;
        report.cpu_mask |= work.cpu_mask;
        report.peak = report.peak.max(work.peak);
        report.scheduled |= work.scheduled;
        results
    }
}

enum Action<'a> {
    Compare(&'a [u8]),
    Pack(*mut u8),
}
struct Job<'a> {
    pixels: &'a Pixels,
    height: usize,
    action: Action<'a>,
    results: *mut u64,
}

unsafe fn run(arg: *const c_void, blocks: Range<usize>) {
    // SAFETY: synchronous dispatch assigns each complete block exactly once.
    let job = unsafe { &*arg.cast::<Job<'_>>() };
    for block in blocks {
        let start = block * job.height;
        let rows = start..(start + job.height).min(job.pixels.count);
        let value = match job.action {
            Action::Compare(previous) => u64::from(job.pixels.matches(rows, previous)),
            Action::Pack(dest) => unsafe { job.pixels.copy(rows, dest) },
        };
        unsafe { job.results.add(block).write(value) };
    }
}

// The validated dimensions and immutable D3D9 read lock must stay live until return.
pub(super) unsafe fn capture(
    lock: &D3DLOCKED_RECT,
    (row, count): (usize, usize),
    old: Option<&Arc<Level>>,
    remaining: &mut usize,
    pool: &Executor,
    report: &mut Report,
) -> Result<Arc<Level>> {
    if !valid_pitch(lock, row, count) {
        return Err(invalid("invalid managed surface pitch"));
    }
    let pixels = Pixels {
        start: lock.pBits.cast(),
        pitch: lock.Pitch as usize,
        row,
        count,
    };
    let bytes = row * count;
    if let Some(level) = old.filter(|l| l.row == row && l.data.len() == bytes) {
        let data = &level.data;
        let same = if bytes < SPLIT {
            pixels.matches(0..count, data)
        } else {
            pixels.matches(0..1, data)
                && pixels.matches(count - 1..count, data)
                // SAFETY: comparison borrows a complete, immutable level.
                && unsafe { pixels.blocks(Action::Compare(data), pool, report) }
                    .into_iter()
                    .all(|v| v == 1)
        };
        if same {
            return Ok(level.clone());
        }
    }
    let left = remaining
        .checked_sub(bytes)
        .ok_or_else(|| invalid("texture exceeds frame budget"))?;
    let mut data = Vec::new();
    data.try_reserve_exact(bytes)
        .map_err(|_| invalid("out of texture memory"))?;
    let digest = if bytes < SPLIT {
        // SAFETY: the caller owns the complete allocation until copy returns.
        unsafe { pixels.copy(0..count, data.as_mut_ptr()) }
    } else {
        // Block boundaries depend only on image dimensions. Worker count,
        // driver padding and completion order cannot change the cache key.
        let mut hash = DefaultHasher::new();
        // SAFETY: try_reserve_exact allocated all rows. Nothing else accesses
        // data while the workers write the packed image.
        let parts = unsafe { pixels.blocks(Action::Pack(data.as_mut_ptr()), pool, report) };
        for part in parts {
            hash.write_u64(part);
        }
        hash.finish()
    };
    // SAFETY: every row was initialized and all workers have joined.
    unsafe { data.set_len(bytes) };
    *remaining = left;
    Ok(Arc::new(Level { digest, row, data }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_levels_match_tight_rows_and_respect_budget() {
        let single = Executor::new(0).unwrap();
        let multi = Executor::new(7).unwrap();
        for (row, count) in [
            (12usize, 7usize),
            (2048, 255),
            (2048, 256),
            (4012, 1023),
            (16384, 37),
        ] {
            let bytes = row * count;
            let pitch = row + 20;
            let mut tight: Vec<u8> = (0..bytes).map(|i| (i ^ (i >> 11)) as u8).collect();
            let mut padded = vec![0xacu8; pitch * count];
            for (dst, src) in padded.chunks_exact_mut(pitch).zip(tight.chunks_exact(row)) {
                dst[..row].copy_from_slice(src);
            }
            let read = |input: &mut [u8],
                        stride: usize,
                        old: Option<&Arc<Level>>,
                        remaining: &mut usize,
                        pool: &Executor| {
                let lock = D3DLOCKED_RECT {
                    Pitch: stride as i32,
                    pBits: input.as_mut_ptr().cast(),
                };
                assert!(input.len() >= stride * count);
                let mut report = Report::default();
                // SAFETY: count rows in the borrowed slice remain unchanged until the join.
                let level =
                    unsafe { capture(&lock, (row, count), old, remaining, pool, &mut report) }?;
                Ok::<_, windows::core::Error>((level, report))
            };
            let mut budget = 2 * bytes;
            let (baseline, serial) = read(&mut tight, row, None, &mut budget, &single).unwrap();
            let (image, work) = read(&mut padded, pitch, None, &mut budget, &multi).unwrap();
            assert_eq!(budget, 0);
            assert!(baseline == image);
            assert_eq!(image.data, tight);
            assert_eq!(serial.items, work.items);
            assert_eq!(work.scheduled, bytes >= SPLIT);
            padded[row] ^= 0xff;
            let (unchanged, _) =
                read(&mut padded, pitch, Some(&image), &mut budget, &multi).unwrap();
            assert!(Arc::ptr_eq(&unchanged, &image));
            padded[(count / 2) * pitch + row - 1] ^= 1;
            assert!(read(&mut padded, pitch, Some(&image), &mut budget, &multi).is_err());
            budget = bytes;
            assert!(read(&mut padded, row - 1, None, &mut budget, &multi).is_err());
            assert_eq!(budget, bytes);
            let (changed, _) = read(&mut padded, pitch, Some(&image), &mut budget, &multi).unwrap();
            assert_eq!(budget, 0);
            tight[(count / 2) * row + row - 1] ^= 1;
            assert_eq!(changed.data, tight);
            assert!(changed != image);
            assert!(image == baseline);
        }
    }
}
