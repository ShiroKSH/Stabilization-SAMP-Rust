use samp_stabilizer::counters::ProcessMeter;
use samp_stabilizer::{
    executor::{Executor, Report},
    geometry::{Axes, Kind, Series},
    hardware::Layout,
};
use std::hint::black_box;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Totals {
    items: u64,
    offloaded: u64,
    cpu_mask: usize,
    peak: u32,
}
impl Totals {
    fn add(&mut self, r: Report) {
        self.cpu_mask |= r.cpu_mask;
        self.peak = self.peak.max(r.peak);
        self.offloaded += r.offloaded as u64;
        self.items += r.items as u64;
    }
}

#[test]
fn counts_more_than_four_billion_vectors_on_x86() {
    let mut total = Totals::default();
    for _ in 0..16385 {
        total.add(Report {
            items: 262144,
            offloaded: 229376,
            ..Default::default()
        });
    }
    assert_eq!(total.items, (1u64 << 32) + 262144);
    assert_eq!(total.offloaded * 8, total.items * 7);
}

fn measure(mut run: impl FnMut() -> Report, period: u64) -> (f64, f64, Totals) {
    for _ in 0..10 {
        black_box(run());
    }
    let mut acc = Totals::default();
    let mut iterations = 0;
    let mut meter = ProcessMeter::start();
    let start = Instant::now();
    loop {
        let r = black_box(run());
        iterations += 1;
        acc.add(r);
        if iterations % 8 == 0 && start.elapsed() >= Duration::from_millis(period) {
            break;
        }
    }
    let wall = start.elapsed().as_secs_f64();
    let cores = meter.read().unwrap();
    (wall * 1e6 / f64::from(iterations), cores, acc)
}

fn spaced(pool: &Executor, m: &Axes) {
    println!("  points   serial_us    pool_us    p95_serial   p95_pool    helpers%");
    for n in [4096, 8192, 16384, 32768, 65536, 131072, 262144, 524288] {
        let input: Vec<_> = (0..n).map(|i| [i as f32, -(i as f32), 0.5]).collect();
        let mut a = vec![[0.; 3]; n];
        let mut b = a.clone();
        let mut pairs = [[0u64; 2]; 50];
        let mut offloaded = 0;
        for (i, pair) in pairs.iter_mut().enumerate() {
            for pass in 0..2 {
                let kind = (pass + i) % 2;
                let out = if kind == 0 { &mut a } else { &mut b };
                let threshold = if kind == 0 { usize::MAX } else { 1 };
                std::thread::sleep(Duration::from_millis(4));
                let start = Instant::now();
                let r = pool.transform(black_box(m), Kind::Position, &input, out, threshold);
                pair[kind] = start.elapsed().as_nanos() as u64;
                offloaded += r.offloaded;
            }
            assert_eq!(a, b);
        }
        let mut us = [pairs.map(|p| p[0]), pairs.map(|p| p[1])];
        for times in &mut us {
            times.sort_unstable();
        }
        println!(
            "{n:8} {:11.2} {:10.2} {:13.2} {:10.2} {:11.1}",
            us[0][24] as f64 / 1000.,
            us[1][24] as f64 / 1000.,
            us[0][47] as f64 / 1000.,
            us[1][47] as f64 / 1000.,
            offloaded as f64 * 2. / n as f64
        );
    }
}

fn bursts(pool: &Executor, m: &Axes, cutoff: usize) {
    println!(
        "points calls serial_us adaptive_us p95_serial p95_adaptive parallel_calls helpers% cpus"
    );
    for n in [8192, 12288, 16384, 32768] {
        let input: Vec<_> = (0..n).map(|i| [i as f32, -(i as f32), 0.5]).collect();
        let mut a = vec![[0.; 3]; n];
        let mut b = a.clone();
        let mut series = Series::new();
        for count in [1, 4, 8, 12, 16, 32, 64, 128, 256] {
            let mut pairs = [[0u64; 2]; 40];
            let mut offloaded = 0;
            let mut mask = 0;
            let mut jobs = 0;
            for (i, pair) in pairs.iter_mut().enumerate() {
                for pass in 0..2 {
                    let kind = (pass + i) % 2;
                    let out = if kind == 0 { &mut a } else { &mut b };
                    std::thread::sleep(Duration::from_millis(4));
                    let start = Instant::now();
                    for _ in 0..count {
                        let r =
                            series.run(n, 65536, if kind == 0 { 0 } else { cutoff }, |threshold| {
                                pool.transform(black_box(m), Kind::Position, &input, out, threshold)
                            });
                        if r.scheduled {
                            assert_eq!(kind, 1);
                            assert!(count > 8);
                            offloaded += r.offloaded;
                            mask |= r.cpu_mask;
                            jobs += 1;
                        }
                    }
                    pair[kind] = start.elapsed().as_nanos() as u64;
                }
                assert_eq!(a, b);
            }
            let mut us = [pairs.map(|p| p[0]), pairs.map(|p| p[1])];
            for t in &mut us {
                t.sort_unstable();
            }
            let median = |t: [u64; 40]| (t[19] + t[20]) as f64 / 2000.;
            println!(
                "{n} {count:3} {:9.2} {:11.2} {:10.2} {:12.2} {jobs:10} {:6.2} {:3}",
                median(us[0]),
                median(us[1]),
                us[0][37] as f64 / 1000.,
                us[1][37] as f64 / 1000.,
                100. * offloaded as f64 / (40 * n * count) as f64,
                mask.count_ones()
            );
        }
    }
}

fn main() {
    let system = Layout::discover(false, 0).unwrap();
    let pool = Executor::new(system.helpers()).unwrap();
    println!(
        "physical={} slots={} allowed={:08x}",
        system.physical(),
        pool.lanes(),
        system.mask
    );
    let m = Axes::new([
        [0.7, -0.5, 0.1],
        [0.2, 0.8, -0.6],
        [0.3, -1.7, -0.4],
        [54., 212., 33.],
    ]);
    if std::env::args().nth(1).as_deref() == Some("--spaced") {
        return spaced(&pool, &m);
    }
    if std::env::args().nth(1).as_deref() == Some("--bursts") {
        return bursts(
            &pool,
            &m,
            samp_stabilizer::settings::Settings::default().burst_batch,
        );
    }
    println!("  points   serial_us    pool_us    ratio    CPUs    peak    helpers%  mean_cores");
    for n in [
        1024, 4096, 8192, 16384, 32768, 65536, 131072, 262144, 524288, 1048576,
    ] {
        let input: Vec<_> = (0..n)
            .map(|i| [i as f32 * 0.03, (i % 7) as f32, (i % 29) as f32 * 0.4])
            .collect();
        let mut a = vec![[0.; 3]; n];
        let mut b = a.clone();
        let (serial, _, _) = measure(
            || pool.transform(black_box(&m), Kind::Position, &input, &mut a, usize::MAX),
            130,
        );
        let (parallel, cpu, r) = measure(
            || pool.transform(black_box(&m), Kind::Position, &input, &mut b, 1),
            250,
        );
        assert_eq!(a, b);
        println!(
            "{n:8} {serial:11.2} {parallel:10.2} {:7.2}x {:7} {:7} {:10.1} {cpu:10.2}",
            serial / parallel,
            r.cpu_mask.count_ones(),
            r.peak,
            100. * r.offloaded as f64 / r.items as f64
        );
    }
}
