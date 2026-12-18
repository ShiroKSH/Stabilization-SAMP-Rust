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
