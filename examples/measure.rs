use samp_stabilizer::counters::ProcessMeter;
use samp_stabilizer::{
    executor::{Executor, Report},
    geometry::{Axes, Kind},
    hardware::Layout,
};
use std::hint::black_box;
use std::time::{Duration, Instant};
fn measure(mut run: impl FnMut() -> Report, period: u64) -> (f64, f64, Report) {
    for _ in 0..10 {
        black_box(run());
    }
    let mut acc = Report::default();
    let mut iterations = 0;
    let mut meter = ProcessMeter::start();
    let start = Instant::now();
    loop {
        let r = black_box(run());
        iterations += 1;
        acc.cpu_mask |= r.cpu_mask;
        acc.peak = acc.peak.max(r.peak);
        acc.offloaded += r.offloaded;
        acc.items += r.items;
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
