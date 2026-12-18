//! The RenderWare bulk vector callback ABI uses consecutive 12-byte vectors
//! and four 16-byte matrix rows. Only the first three floats of a row are data.
use crate::{
    counters::Counters,
    executor::Executor,
    geometry::{Axes, Kind, Series, Triple},
};
use std::cell::Cell;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{
    AtomicUsize,
    Ordering::{AcqRel, Acquire},
};
use std::sync::{Arc, OnceLock};

pub(crate) type Native =
    unsafe extern "C" fn(*mut Triple, *const Triple, i32, *const f32) -> *mut Triple;

pub(crate) struct Engine {
    pub pool: Arc<Executor>,
    pub cutoff: usize,
    pub burst: usize,
    pub fallback: [Native; 2],
    pub stats: Counters,
}
pub(crate) static LIVE: OnceLock<Engine> = OnceLock::new();
thread_local! {
    static SERIES: Cell<Series> = const { Cell::new(Series::new()) };
}

pub(crate) fn compatible(out: usize, input: usize, matrix: usize, count: usize) -> bool {
    if count == 0
        || count > 4_194_304
        || out == 0
        || input == 0
        || matrix == 0
        || (out | input | matrix) & 3 != 0
    {
        return false;
    }
    let bytes = count * size_of::<Triple>();
    let (Some(a), Some(b), Some(c)) = (
        out.checked_add(bytes),
        input.checked_add(bytes),
        matrix.checked_add(64),
    ) else {
        return false;
    };
    (out == input || a <= input || b <= out) && (a <= matrix || c <= out)
}

impl Engine {
    unsafe fn process(
        &self,
        which: Kind,
        dst: *mut Triple,
        src: *const Triple,
        n: i32,
        mat: *const f32,
    ) -> *mut Triple {
        let is_point = which == Kind::Position;
        #[cfg(target_arch = "x86")]
        crate::game_device::defer_on_owner();
        if n <= 0 || !compatible(dst.addr(), src.addr(), mat.addr(), n as usize) {
            self.stats.begin(n.max(0) as u32, is_point).native();
            // SAFETY: delegate unchanged to the original ABI, including unusual aliasing.
            return unsafe { (self.fallback[usize::from(!is_point)])(dst, src, n, mat) };
        }
        // SAFETY: the engine owns these arrays through this synchronous call. The
        // scalar loads skip flag words and the caller retains all engine objects.
        let frame = unsafe {
            Axes::new(std::array::from_fn(|r| {
                if r == 3 && !is_point {
                    [0.; 3]
                } else {
                    std::array::from_fn(|k| mat.add(r * 4 + k).read())
                }
            }))
        };
        let count = n as usize;
        if count < 32 && count < self.cutoff {
            self.stats.tiny(count, is_point);
            // SAFETY: compatibility and matrix bounds were checked above.
            unsafe { crate::geometry::local(frame, which, src, dst, count) };
            return dst;
        }
        let traffic = self.stats.begin(count as u32, is_point);
        let calculate = |threshold| {
            // SAFETY: both paths complete before the engine reuses either buffer.
            if count < threshold {
                unsafe { crate::geometry::local(frame, which, src, dst, count) };
                traffic.local(count as u32);
                false
            } else {
                let report = unsafe {
                    self.pool
                        .raw_transform(frame, which, src, dst, count, threshold)
                };
                self.stats.record(report);
                report.scheduled
            }
        };
        if self.burst != 0 && (self.burst..self.cutoff).contains(&count) {
            SERIES.with(|slot| {
                let mut history = slot.get();
                let scheduled = history.run(count, self.cutoff, self.burst, calculate);
                slot.set(history);
                if scheduled {
                    self.stats.burst();
                }
            });
        } else {
            calculate(self.cutoff);
        }
        dst
    }
}
unsafe extern "C" fn points(
    d: *mut Triple,
    s: *const Triple,
    n: i32,
    m: *const f32,
) -> *mut Triple {
    // SAFETY: these function pointers become visible only after LIVE is set.
    let Some(engine) = LIVE.get() else {
        return ptr::null_mut();
    };
    unsafe { engine.process(Kind::Position, d, s, n, m) }
}
unsafe extern "C" fn directions(
    d: *mut Triple,
    s: *const Triple,
    n: i32,
    m: *const f32,
) -> *mut Triple {
    let Some(engine) = LIVE.get() else {
        return ptr::null_mut();
    };
    unsafe { engine.process(Kind::Direction, d, s, n, m) }
}

/// Publish both callbacks or roll back our own first write. Do not displace
/// handlers that another plug-in registered while this instance was starting.
pub(crate) fn install(slots: [&AtomicUsize; 2], stock: [Native; 2]) -> bool {
    let [p, v] = stock.map(|f| f as usize);
    let [new_p, new_v] = [points as Native, directions as Native].map(|f| f as usize);
    if slots[1].load(Acquire) != v
        || slots[0]
            .compare_exchange(p, new_p, AcqRel, Acquire)
            .is_err()
    {
        return false;
    }
    if slots[1]
        .compare_exchange(v, new_v, AcqRel, Acquire)
        .is_err()
    {
        let _ = slots[0].compare_exchange(new_p, p, AcqRel, Acquire);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static FALLBACK: AtomicU32 = AtomicU32::new(0);
    unsafe extern "C" fn original(
        dst: *mut Triple,
        _: *const Triple,
        _: i32,
        _: *const f32,
    ) -> *mut Triple {
        FALLBACK.fetch_add(1, Relaxed);
        dst
    }
    #[test]
    fn registration_calls_and_foreign_callbacks() {
        let fallback = [original as Native; 2];
        let first = AtomicUsize::new(fallback[0] as usize);
        let second = AtomicUsize::new(3);
        assert!(!install([&first, &second], fallback));
        assert_eq!(first.load(Relaxed), fallback[0] as usize);
        second.store(fallback[1] as usize, Relaxed);
        assert!(
            LIVE.set(Engine {
                pool: Executor::new(7).unwrap().into(),
                cutoff: 2048,
                burst: 0,
                fallback,
                stats: Default::default()
            })
            .is_ok()
        );
        assert!(install([&first, &second], fallback));
        assert!(!install([&first, &second], fallback));
        let p: Native = unsafe { std::mem::transmute(first.load(Acquire)) };
        let d: Native = unsafe { std::mem::transmute(second.load(Acquire)) };
        let a = [
            1.,
            0.,
            0.,
            f32::NAN,
            0.,
            1.,
            0.,
            f32::NAN,
            0.,
            0.,
            1.,
            f32::NAN,
            5.,
            6.,
            7.,
            f32::NAN,
        ];
        let mut data = vec![[1., 2., 3.]; 100003];
        let buf = data.as_mut_ptr();
        unsafe {
            assert_eq!(p(buf, buf, 1, a.as_ptr()), buf);
            assert_eq!(buf.read(), [6., 8., 10.]);
            buf.write([1., 2., 3.]);
            d(buf.add(1), buf, 65536, a.as_ptr());
            d(buf, buf, 193, a.as_ptr());
            assert_eq!(p(buf, buf, 100003, a.as_ptr()), buf);
            assert_eq!(d(buf, buf, 100003, a.as_ptr()), buf);
        }
        assert_eq!(FALLBACK.load(Relaxed), 1);
        assert!(data.iter().all(|v| *v == [6., 8., 10.]));
        let snapshot = LIVE.get().unwrap().stats.sample();
        assert_eq!(
            (snapshot.points, snapshot.directions, snapshot.parallel),
            (2, 3, 2)
        );
        assert_eq!(
            (snapshot.local, snapshot.short, snapshot.native),
            (194, 1, 1)
        );
        assert_eq!(snapshot.elements, 200006);
        assert_eq!(LIVE.get().unwrap().stats.sample().parallel, 0);
    }
    #[test]
    #[ignore = "throughput of short callbacks from one and three simultaneous producers"]
    fn short_renderware_sources() {
        use std::{hint::black_box, sync::Barrier, time::Instant};
        let engine = Engine {
            pool: Executor::new(7).unwrap().into(),
            cutoff: 65536,
            burst: 8192,
            fallback: [original as Native; 2],
            stats: Default::default(),
        };
        let matrix = [
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 1., 2., 3., 0.,
        ];
        for sources in [1, 3] {
            for sizes in [[1, 3, 7, 31], [32, 63, 128, 191]] {
                let calls = 240_000;
                let start = Barrier::new(sources);
                let elapsed = std::thread::scope(|scope| {
                    let workers: Vec<_> = (0..sources)
                        .map(|id| {
                            let (start, engine) = (&start, &engine);
                            scope.spawn(move || {
                                let input = [[4., 7., 8.]; 191];
                                let mut output = [[0.; 3]; 191];
                                let kind = if id == 1 {
                                    Kind::Direction
                                } else {
                                    Kind::Position
                                };
                                start.wait();
                                let now = Instant::now();
                                for i in 0..calls {
                                    let size = sizes[i % 4];
                                    // SAFETY: disjoint arrays are private to each producer.
                                    unsafe {
                                        engine.process(
                                            kind,
                                            black_box(output.as_mut_ptr()),
                                            black_box(input.as_ptr()),
                                            size,
                                            black_box(matrix.as_ptr()),
                                        );
                                    }
                                }
                                let duration = now.elapsed();
                                let expected = if id == 1 { [4., 7., 8.] } else { [5., 9., 11.] };
                                assert!(output[..sizes[3] as usize].iter().all(|v| *v == expected));
                                duration
                            })
                        })
                        .collect();
                    workers
                        .into_iter()
                        .map(|w| w.join().unwrap())
                        .max()
                        .unwrap()
                });
                let stats = engine.stats.sample();
                let total = sources * calls;
                let count = sizes.into_iter().sum::<i32>() as u64 * (total / 4) as u64;
                assert_eq!(stats.points + stats.directions, total as u32);
                assert_eq!(
                    stats.directions,
                    if sources == 1 { 0 } else { calls as u32 }
                );
                assert_eq!(stats.largest, sizes[3] as u32);
                assert_eq!(stats.local, count);
                assert_eq!(stats.short, if sizes[0] < 32 { count } else { 0 });
                assert_eq!((stats.parallel, stats.native), (0, 0));
                println!(
                    "short sources={sources} max={} calls={total} us={}",
                    sizes[3],
                    elapsed.as_micros()
                );
            }
        }
    }

    #[test]
    #[ignore = "throughput and accounting under concurrent in-place and disjoint transforms"]
    fn three_renderware_sources_share_helpers() {
        let engine = Engine {
            pool: Executor::new(7).unwrap().into(),
            cutoff: 65536,
            burst: 8192,
            fallback: [original as Native; 2],
            stats: Default::default(),
        };
        let matrix = [
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 1., 2., 3., 0.,
        ];
        let start = std::sync::Barrier::new(3);
        let sizes = [65_537, 131_075, 262_151];
        let mut coverage = engine.pool.telemetry();
        let calls = 128u32;
        std::thread::scope(|scope| {
            for (id, size) in sizes.into_iter().enumerate() {
                let (engine, start) = (&engine, &start);
                scope.spawn(move || {
                    let input = vec![[id as f32, 4., 7.]; size];
                    let mut data = input.clone();
                    let kind = if id == 1 {
                        Kind::Direction
                    } else {
                        Kind::Position
                    };
                    start.wait();
                    for _ in 0..calls {
                        let dst = data.as_mut_ptr();
                        let src = if id == 0 {
                            input.as_ptr()
                        } else {
                            dst.cast_const()
                        };
                        // SAFETY: each thread owns both buffers, with exact aliasing or no overlap.
                        unsafe { engine.process(kind, dst, src, size as i32, matrix.as_ptr()) };
                    }
                    let n = [1., 0., calls as f32][id];
                    assert!(
                        data.iter()
                            .all(|p| *p == [id as f32 + n, 4. + 2. * n, 7. + 3. * n])
                    );
                });
            }
        });
        let stats = engine.stats.sample();
        let activity = engine.pool.activity();
        let busy = activity.iter().filter(|w| w.items > 0).count();
        let jobs = coverage.sample();
        println!("three RenderWare sources busy_helpers={busy} {stats} {jobs}");
        assert_eq!(jobs.jobs, u64::from(stats.parallel));
        assert!(jobs.widest <= 8 && jobs.widest <= jobs.target);
        assert_eq!(coverage.sample().jobs, 0);
        assert_eq!(
            (stats.points, stats.directions, stats.native),
            (calls * 2, calls, 0)
        );
        assert_eq!(stats.helpers, activity.iter().map(|w| w.items).sum::<u64>());
        assert_eq!(
            stats.elements + stats.local,
            u64::from(calls) * sizes.iter().sum::<usize>() as u64
        );
        assert!(stats.peak <= 8 && stats.helpers <= stats.elements);
    }

    #[test]
    fn repeated_transform_reports_actual_help_and_stops_after_idle() {
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        for (size, calls, warmup) in [(8192, 256, 128), (12288, 128, 42), (16384, 96, 32)] {
            let engine = Engine {
                pool: Executor::new(7).unwrap().into(),
                cutoff: 65536,
                burst: 8192,
                fallback: [original as Native; 2],
                stats: Default::default(),
            };
            let matrix = [
                1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 4., 5., 6., 0.,
            ];
            let input = vec![[1., 2., 3.]; size];
            let mut output = vec![[0.; 3]; input.len()];
            let mut draw = || unsafe {
                engine.process(
                    Kind::Position,
                    output.as_mut_ptr(),
                    input.as_ptr(),
                    input.len() as i32,
                    matrix.as_ptr(),
                )
            };
            SERIES.set(Series::new());
            for _ in 0..calls {
                draw();
            }
            let work = engine.stats.sample();
            println!("repeated RenderWare {work}");
            assert_eq!(work.points, calls);
            assert_eq!(work.parallel, work.bursts);
            assert!(work.parallel <= calls - warmup);
            assert_eq!(work.elements + work.local, u64::from(calls) * size as u64);
            assert!(work.helpers <= work.elements);
            std::thread::sleep(std::time::Duration::from_millis(4));
            draw();
            let cold = engine.stats.sample();
            assert_eq!(
                (cold.bursts, cold.parallel, cold.local),
                (0, 0, size as u64)
            );
            assert!(output.iter().all(|v| *v == [5., 7., 9.]));
        }
    }

    #[test]
    fn packed_vectors_stop_at_the_last_byte_of_the_page() {
        use windows_sys::Win32::System::{Memory::*, SystemInformation::*};
        let engine = Engine {
            pool: Executor::new(1).unwrap().into(),
            cutoff: 65536,
            burst: 16384,
            fallback: [original as Native; 2],
            stats: Default::default(),
        };
        let m = [
            [0.178, -0.5, 0.1],
            [1.01, 2., 4.12],
            [0.2, 0.77, -1.],
            [-3., -15., 1024.],
        ];
        let axes = Axes::new(m);
        let matrix = m.map(|[x, y, z]| [x, y, z, f32::NAN]);
        let mut short = 0;
        // SAFETY: allocate two data pages with inaccessible pages immediately
        // after each one. The largest array fits in one page, with a sentinel.
        unsafe {
            let mut info = SYSTEM_INFO::default();
            GetSystemInfo(&mut info);
            let page = info.dwPageSize as usize;
            assert!(page >= 128 * size_of::<Triple>());
            let mem = VirtualAlloc(
                ptr::null(),
                page * 4,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!mem.is_null());
            for i in [1, 3] {
                let mut old = 0;
                assert_ne!(
                    VirtualProtect(mem.byte_add(i * page), page, PAGE_NOACCESS, &mut old),
                    0
                );
            }
            for n in 1..=127 {
                let src = mem.byte_add(page).cast::<Triple>().sub(n);
                let dst = mem.byte_add(3 * page).cast::<Triple>().sub(n);
                for which in [Kind::Position, Kind::Direction] {
                    for target in [dst, src] {
                        let point = |i: usize| [i as f32 * -1.2, 0.323 - i as f32, 1.99];
                        for i in 0..n {
                            src.add(i).write(point(i));
                        }
                        target.sub(1).write([17.; 3]);
                        let out =
                            engine.process(which, target, src, n as i32, matrix.as_ptr().cast());
                        assert_eq!(out, target);
                        assert_eq!(target.sub(1).read(), [17.; 3]);
                        for i in 0..n {
                            assert_eq!(
                                target.add(i).read().map(f32::to_bits),
                                axes.map(point(i), which).map(f32::to_bits)
                            );
                        }
                        if n < 32 {
                            short += n as u64;
                        }
                    }
                }
            }
            assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
        }
        let stats = engine.stats.sample();
        assert_eq!((stats.native, stats.short, stats.local), (0, short, 32512));
        assert_eq!(stats.parallel, 0);
        println!("bounded RenderWare {stats}");
    }

    #[test]
    fn rejects_partial_aliases_and_overflows() {
        assert!(!compatible(4, 8, 40000, 4096));
        assert!(!compatible(4, 4, 8, 4096));
        assert!(!compatible(usize::MAX - 3, 8, 40, 4096));
        assert!(!compatible(4, 8, 40, usize::MAX));
        assert!(compatible(4, 4, 60000, 4096));
    }
}
