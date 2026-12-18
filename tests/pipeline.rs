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
