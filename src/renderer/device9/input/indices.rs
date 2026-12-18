//! Validate indices and convert them to the local vertex range while the source
//! buffer is available. Only the device thread acquires and releases D3D9 locks.
use super::{Executor, invalid};
use crate::executor::Report;
use std::ffi::c_void;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::core::Result;

pub(super) trait Word: Copy + Send + Sync {
    fn read(b: &[u8]) -> u32;
    fn truncate(i: u32) -> Self;
}
impl Word for u16 {
    fn read(b: &[u8]) -> u32 {
        u16::from_le_bytes([b[0], b[1]]) as u32
    }
    fn truncate(i: u32) -> Self {
        i as u16
    }
}
impl Word for u32 {
    fn read(b: &[u8]) -> u32 {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }
    fn truncate(i: u32) -> Self {
        i
    }
}

struct Job<'a, T> {
    input: &'a [u8],
    output: *mut T,
    min: u32,
    count: u32,
    bad: AtomicBool,
}

unsafe fn rebase<T: Word>(raw: *const c_void, range: Range<usize>) {
    // SAFETY: the source has one complete little-endian word for every
    // output slot. D3D9 permits unaligned input. Output intervals never overlap.
    let task = unsafe { &*raw.cast::<Job<'_, T>>() };
    let mut bad = false;
    let width = size_of::<T>();
    let bytes = &task.input[range.start * width..range.end * width];
    for (i, p) in range.zip(bytes.chunks_exact(width)) {
        let v = T::read(p);
        let local = v.wrapping_sub(task.min);
        bad |= (v < task.min) | (local >= task.count);
        unsafe { task.output.add(i).write(T::truncate(local)) };
    }
    if bad {
        task.bad.store(true, Relaxed);
    }
}

pub(super) fn decode<T: Word>(
    input: &[u8],
    min: u32,
    count: u32,
    pool: &Executor,
) -> Result<(Vec<T>, Report)> {
    if input.is_empty() || !input.len().is_multiple_of(size_of::<T>()) {
        return Err(invalid("invalid index representation"));
    }
    let n = input.len() / size_of::<T>();
    let mut out = Vec::new();
    out.try_reserve_exact(n)
        .map_err(|_| invalid("index allocation failed"))?;
    let task = Job {
        input,
        output: out.as_mut_ptr(),
        min,
        count,
        bad: AtomicBool::new(false),
    };
    let ptr = std::ptr::from_ref(&task).cast();
    // SAFETY: the only instantiations are u16 and u32. Both paths finish
    // writing every slot before we inspect the error flag or publish the data.
    let report = unsafe {
        if n >= 131072 {
            pool.dispatch_tiled(n, 1, 8192, rebase::<T>, ptr)
        } else {
            rebase::<T>(ptr, 0..n);
            Report {
                items: n,
                peak: 1,
                ..Default::default()
            }
        }
    };
    if task.bad.load(Relaxed) {
        return Err(invalid("out of range index"));
    }
    // SAFETY: a successful synchronous dispatch initialized exactly n words.
    unsafe { out.set_len(n) };
    Ok((out, report))
}

#[test]
fn parallel_indices_reject_invalid_values_in_every_tile() {
    let pool = Executor::new(7).unwrap();
    let n = 393217;
    for width in [2, 4] {
        let min = if width == 2 { 17u32 } else { u32::MAX - 65535 };
        let count = 65499u32;
        let mut bytes = vec![0u8; 1 + n * width];
        let input = &mut bytes[1..];
        for (i, p) in input.chunks_exact_mut(width).enumerate() {
            p.copy_from_slice(&(min + (i as u32 % count)).to_le_bytes()[..width]);
        }
        let report = if width == 2 {
            let (words, report) = decode::<u16>(input, min, count, &pool).unwrap();
            assert!(
                words
                    .iter()
                    .enumerate()
                    .all(|(i, &v)| u32::from(v) == i as u32 % count)
            );
            report
        } else {
            let (words, report) = decode::<u32>(input, min, count, &pool).unwrap();
            assert!(
                words
                    .iter()
                    .enumerate()
                    .all(|(i, &v)| v == i as u32 % count)
            );
            report
        };
        println!("index decode width={width} {report:?}");
        assert!(report.scheduled);
        assert_eq!(report.items, n);
        for i in (0..n).step_by(8192) {
            let pos = (i * width)..((i + 1) * width);
            for wrong in [min - 1, min + count] {
                input[pos.clone()].copy_from_slice(&wrong.to_le_bytes()[..width]);
                if width == 2 {
                    assert!(decode::<u16>(input, min, count, &pool).is_err());
                } else {
                    assert!(decode::<u32>(input, min, count, &pool).is_err());
                }
            }
            input[pos].copy_from_slice(&min.to_le_bytes()[..width]);
        }
    }
}
