use samp_stabilizer::{
    executor::Executor,
    geometry::{Axes, Kind},
    hardware::Layout,
};

#[test]
fn smt_masks_and_single_cpu_start() {
    let both: Vec<usize> = (0..16).map(|i| 3usize << (2 * i)).collect();
    let plan = Layout::new(0xffff_0000, &both, 0);
    assert_eq!(plan.physical(), 8);
    assert_eq!(plan.helpers(), 7);
    assert_eq!(Layout::new(0xaaaa_aaaa, &both, 8).helpers(), 7);
    assert_eq!(Layout::new(3, &both, 0).helpers(), 0);
    assert_eq!(Layout::new(0xff, &[], 0).helpers(), 7);
    assert_eq!(Layout::request_mask(8, 0xff, true), Some(0xff));
    assert_eq!(Layout::request_mask(8, 0xff, false), None);
    assert_eq!(Layout::request_mask(0x0f, 0xff, true), None);
    assert_eq!(Layout::request_mask(8, 8, true), None);
}

#[test]
fn in_place_and_two_buffer_transforms() {
    let pool = Executor::new(7).unwrap();
    let matrix = Axes::new([[0., 2., 3.], [-1., 4., 0.], [8., 1., -2.], [100., -3., 5.]]);
    for n in [0, 1, 7, 253, 4095, 16384, 65539, 350003] {
        let v: Vec<_> = (0..n).map(|i| [i as f32, -(i as f32), 0.5]).collect();
        for kind in [Kind::Position, Kind::Direction] {
            let mut out = vec![[f32::NAN; 3]; n + 1];
            let mut same = v.clone();
            pool.transform(&matrix, kind, &v, &mut out[..n], 1024);
            pool.apply(&matrix, kind, &mut same, 1024);
            assert!(out[n][1].is_nan());
            for (i, p) in same.iter().enumerate() {
                let t = if kind == Kind::Position { 1. } else { 0. };
                let x = i as f32;
                assert_eq!(
                    *p,
                    [
                        x + 4. + 100. * t,
                        -2. * x + 0.5 - 3. * t,
                        3. * x - 1. + 5. * t
                    ]
                );
                assert_eq!(out[i], *p);
            }
        }
    }
}

#[test]
fn irregular_tiles_match_scalar_bit_for_bit() {
    let pool = Executor::new(7).unwrap();
    let mut bits = 0xde2f67u32;
    let mut number = || {
        bits = bits.wrapping_mul(22695477).wrapping_add(1);
        (bits as i32 as f32) * 0.00000007
    };
    for count in (1..=35).chain([127, 129, 2023, 32769, 209719]) {
        let matrix = Axes::new(std::array::from_fn(|_| std::array::from_fn(|_| number())));
        let rows: Vec<_> = (0..count + 2)
            .map(|_| std::array::from_fn(|_| number()))
            .collect();
        for kind in [Kind::Position, Kind::Direction] {
            let input = &rows[1..=count];
            let mut work = rows.clone();
            pool.apply(&matrix, kind, &mut work[1..=count], 256);
            for (v, result) in input.iter().zip(&work[1..=count]) {
                assert_eq!(
                    matrix.map(*v, kind).map(f32::to_bits),
                    result.map(f32::to_bits)
                );
            }
            assert_eq!(work[0], rows[0]);
            assert_eq!(work[count + 1], rows[count + 1]);
        }
    }
}

#[test]
fn concurrent_publishers_finish_their_own_buffers() {
    let pool = Executor::new(5).unwrap();
    let m = Axes::new([[0., 0., 1.], [1., 0., 0.], [0., 1., 0.], [3., 1., 2.]]);
    std::thread::scope(|scope| {
        for id in 0..4 {
            let runner = &pool;
            scope.spawn(move || {
                let base = id as f32;
                let mut dataset = vec![[base, 0., 0.]; 33001 + id];
                for _ in 0..24 {
                    runner.apply(&m, Kind::Position, &mut dataset, 512);
                }
                assert!(dataset.iter().all(|v| *v == [48. + base, 48., 48.]));
            });
        }
    });
}

#[test]
fn helper_totals_account_for_completed_ranges() {
    let pool = Executor::new(7).unwrap();
    let mut positions = vec![[1., 2., 3.]; 65537];
    let transform = Axes::new([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [1., 2., 3.]]);
    let first = pool.activity();
    let mut total = 0;
    for _ in 0..50 {
        total += pool
            .apply(&transform, Kind::Position, &mut positions, 8192)
            .offloaded as u64;
    }
    let last = pool.activity();
    assert_eq!(last.len(), 7);
    let mut reported = 0;
    for (a, b) in first.iter().zip(&last) {
        reported += b.items - a.items;
        assert!(b.cpu_ticks.unwrap() >= a.cpu_ticks.unwrap());
    }
    assert_eq!(reported, total);
    assert!(positions.iter().all(|v| *v == [51., 102., 153.]));
    assert_eq!(Executor::new(0).unwrap().activity().len(), 0);
}

#[test]
#[ignore = "timing measurement for one and three simultaneous geometry producers"]
fn producer_load() {
    use std::{
        sync::Barrier,
        time::{Duration, Instant},
    };
    let layout = Layout::discover(false, 8).unwrap();
    let pool = Executor::new(layout.helpers()).unwrap();
    let matrix = Axes::new([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [1., 2., 3.]]);
    for n in [65_536, 262_144, 1_048_576] {
        let repeats = 4_194_304 / n;
        for producers in [1, 3] {
            let start = Barrier::new(producers);
            let stop = Barrier::new(producers);
            let samples = std::thread::scope(|scope| {
                let jobs: Vec<_> = (0..producers)
                    .map(|id| {
                        let (start, stop, pool) = (&start, &stop, &pool);
                        scope.spawn(move || {
                            let mut data = vec![[id as f32, 0., 0.]; n];
                            let mut times = Vec::with_capacity(25);
                            let mut scheduled = 0;
                            let mut helped = 0;
                            let mut mask = 0;
                            for trial in 0..28 {
                                if id == 0 {
                                    std::thread::sleep(Duration::from_millis(2));
                                }
                                start.wait();
                                let begin = Instant::now();
                                for _ in 0..repeats {
                                    let report =
                                        pool.apply(&matrix, Kind::Position, &mut data, 65536);
                                    scheduled += usize::from(report.scheduled);
                                    helped += report.offloaded;
                                    mask |= report.cpu_mask;
                                }
                                let micros = begin.elapsed().as_micros();
                                stop.wait();
                                if trial >= 3 {
                                    times.push(micros);
                                }
                            }
                            let k = (28 * repeats) as f32;
                            assert!(data.iter().all(|&p| p == [id as f32 + k, 2. * k, 3. * k]));
                            (times, scheduled, helped, mask)
                        })
                    })
                    .collect();
                jobs.into_iter()
                    .map(|j| j.join().unwrap())
                    .collect::<Vec<_>>()
            });
            let mut wall: Vec<_> = (0..25)
                .map(|i| samples.iter().map(|s| s.0[i]).max().unwrap())
                .collect();
            wall.sort_unstable();
            let scheduled = samples.iter().map(|s| s.1).sum::<usize>();
            let helpers: Vec<_> = samples
                .iter()
                .map(|s| s.2 as u64 * 100 / (n * repeats * 28) as u64)
                .collect();
            let mask = samples.iter().fold(0, |a, s| a | s.3);
            println!(
                "producers={producers} vectors={n} median_us={} p95_us={} scheduled={scheduled}/{} percent_offloaded={helpers:?} mask={mask:08X}",
                wall[12],
                wall[23],
                producers * 28 * repeats
            );
        }
    }
}

#[test]
#[ignore = "isolated process CPU time and throughput for three concurrent producers"]
fn sustained_producer_load() {
    use samp_stabilizer::counters::{ProcessMeter, WorkerDelta};
    use std::{
        sync::Barrier,
        time::{Duration, Instant},
    };
    const N: usize = 262144;
    let layout = Layout::discover(false, 8).unwrap();
    let pool = Executor::new(layout.helpers()).unwrap();
    let mut coverage = pool.telemetry();
    let matrix = Axes::new([
        [0.5, 0.25, 1.],
        [-1., 0.5, 0.],
        [1., 1., 0.25],
        [12., -7., 3.],
    ]);
    for parallel in [false, true] {
        let start = Barrier::new(4);
        let cutoff = if parallel { 65536 } else { usize::MAX };
        let (results, elapsed, cores, activity, after) = std::thread::scope(|scope| {
            let producers = [Kind::Position, Kind::Direction, Kind::Position]
                .into_iter()
                .enumerate()
                .map(|(id, kind)| {
                    let (pool, start) = (&pool, &start);
                    scope.spawn(move || {
                        let input: Vec<_> = (0..N)
                            .map(|i| [id as f32, (i % 1024) as f32, (i / 1024) as f32])
                            .collect();
                        let mut out = vec![[0.; 3]; N];
                        let run = |output: &mut [_]| {
                            pool.transform(&matrix, kind, &input, output, cutoff)
                        };
                        run(&mut out);
                        start.wait();
                        start.wait();
                        let begin = Instant::now();
                        let mut calls = 0u64;
                        let mut helped = 0u64;
                        let mut mask = 0;
                        while begin.elapsed() < Duration::from_millis(500) {
                            let report = run(&mut out);
                            helped += report.offloaded as u64;
                            mask |= report.cpu_mask;
                            calls += 1;
                        }
                        (kind, input, out, calls, helped, mask)
                    })
                })
                .collect::<Vec<_>>();
            // Warm-up and output comparisons are outside the measured interval.
            start.wait();
            coverage.sample();
            let activity = pool.activity();
            let mut clock = ProcessMeter::start();
            let begin = Instant::now();
            start.wait();
            let results = producers
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>();
            (
                results,
                begin.elapsed(),
                clock.read().unwrap(),
                activity,
                pool.activity(),
            )
        });
        let helpers = WorkerDelta::new(&activity, &after);
        let occupied = helpers.occupancy(elapsed).unwrap();
        let mut count = 0;
        let mut mask = 0;
        let mut share = Vec::new();
        let mut contributed = 0;
        for (kind, input, out, calls, helped, cpus) in results {
            assert!(
                input
                    .iter()
                    .zip(out)
                    .all(|(p, got)| matrix.map(*p, kind) == got)
            );
            let work = calls * N as u64;
            assert!(calls > 0 && helped <= work);
            count += work;
            contributed += helped;
            mask |= cpus;
            share.push(helped * 100 / work);
        }
        let accounted: u64 = after
            .iter()
            .zip(&activity)
            .map(|(end, begin)| end.items - begin.items)
            .sum();
        assert_eq!(contributed, accounted);
        let jobs = coverage.sample();
        if parallel && pool.lanes() > 1 {
            assert_eq!(jobs.jobs, count / N as u64);
            assert!(
                jobs.hits
                    .iter()
                    .all(|&n| n <= jobs.jobs && n >= u64::from(jobs.full))
            );
        } else {
            assert_eq!((jobs.jobs, jobs.active()), (0, 0));
        }
        if !parallel {
            assert_eq!(contributed, 0);
        }
        let rate = count as f64 / elapsed.as_secs_f64() * 1e-6;
        println!(
            "sustained sources=3 parallel={parallel} n={N} elapsed_ms={} mvec_s={rate:.1} process_cores={cores:.2} helper_cores={occupied:.2} mask={mask:08X} offloaded_pct={share:?} {jobs} {helpers}",
            elapsed.as_millis()
        );
    }
}
