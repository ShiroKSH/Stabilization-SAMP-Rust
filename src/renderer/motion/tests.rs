use super::super::{
    Blend, Draw, Driver, Fog, FogCurve, FogDepth, Frame, IDENTITY, Renderer, Vertex, compose,
};
use super::*;
use crate::executor::Executor;

fn pose(angle: f32, [x, y, z]: [f32; 3]) -> Matrix {
    let (s, c) = angle.sin_cos();
    [
        [c, s, 0., 0.],
        [-s, c, 0., 0.],
        [0., 0., 1., 0.],
        [x, y, z, 1.],
    ]
}

fn check(actual: Matrix, expected: Matrix) {
    for (a, b) in actual
        .into_iter()
        .flatten()
        .zip(expected.into_iter().flatten())
    {
        assert!((a - b).abs() < 0.000002, "{actual:?} != {expected:?}");
    }
}

#[test]
fn relative_transform_preserves_normals_fog_and_endpoints() {
    let a = pose(-0.2, [1., 1., 2.]);
    let b = pose(0.4, [3., 0., 1.]);
    let change = Change::between(&a, &b).unwrap();
    check(compose(&change.local(1.), &b), a);
    check(change.local(0.), IDENTITY);
    let half = change.local(0.5);
    let expected = pose(0.1, [2., 0.5, 1.5]);
    check(compose(&half, &b), expected);
    assert!(rigid(&half));
    for i in 0..3 {
        for normal in [true, false] {
            let col = column(&half, b.map(|r| r[i]), normal);
            for j in 0..4 {
                let v = if normal && j == 3 { 0. } else { expected[j][i] };
                assert!((col[j] - v).abs() < 0.000002);
            }
        }
    }
}

#[test]
fn skips_cuts_non_rigid_and_stationary_models() {
    let mut m = IDENTITY;
    assert!(Change::between(&m, &m).is_none());
    m[3][0] = 4.1;
    assert!(Change::between(&m, &IDENTITY).is_none());
    assert!(Change::between(&pose(0.8, [0.; 3]), &IDENTITY).is_none());
    for (i, j, x) in [
        (0, 0, -1.),
        (1, 1, 1.1),
        (1, 2, 0.01),
        (2, 3, 1.),
        (3, 3, 0.),
        (0, 2, f32::NAN),
        (3, 0, f32::INFINITY),
    ] {
        let mut bad = IDENTITY;
        bad[i][j] = x;
        assert!(Change::between(&bad, &IDENTITY).is_none());
        assert!(Change::between(&IDENTITY, &bad).is_none());
    }
}

fn sequence(driver: Driver) {
    let mut gpu = Renderer::new(driver, 256, 128).unwrap();
    let pool = Executor::new(7).unwrap();
    let vertex = [
        [-0.05, -0.05, 0.],
        [0.05, -0.05, 0.],
        [0.05, 0.05, 0.],
        [-0.05, 0.05, 0.],
    ]
    .map(|position| Vertex {
        position,
        ..Default::default()
    });
    let mesh = gpu.assets().mesh(&vertex, &[0, 1, 2, 2, 3, 0]).unwrap();
    let mut history = History::default();
    let begin = Instant::now();
    let interval = Duration::from_millis(4);
    let tick = Duration::from_millis(20);
    let a = pose(0., [-0.5, 0., 0.2]);
    let b = pose(0., [0.5, 0., 0.6]);
    let mut now = begin;
    for (poses, moving) in [
        ([a, a], false),
        ([b, a], false),
        ([b, b], false),
        ([a, a], true),
        ([a, a], false),
    ] {
        let change = history.capture(now, interval, poses.iter().map(|p| (&mesh, Some(*p))));
        assert_eq!(change.is_some(), moving);
        now += tick;
    }
    for gap in [Duration::from_millis(80), Duration::from_millis(1)] {
        let p = if gap > tick { b } else { a };
        now += gap;
        assert!(
            history
                .capture(now, interval, [(&mesh, Some(p))].into_iter())
                .is_none()
        );
    }
    now += tick;
    const N: usize = 5304;
    let draws = std::iter::repeat_n((&mesh, Some(b)), N).chain([(&mesh, None)]);
    let motion = history.capture(now, interval, draws).unwrap();
    assert!(!motion.compatible_rate(tick));
    assert!(!motion.compatible_rate(Duration::from_millis(32)));
    assert!(motion.compatible_rate(Duration::from_millis(10)));
    let build = |world: Matrix| {
        let mut object = Draw::new(mesh.clone());
        object.world = world;
        object.tint = [248, 50, 53, 255];
        object.fog = Fog::new(
            [0, 0, 180],
            FogCurve::Linear { start: 0., end: 1. },
            FogDepth::Vertex(world.map(|r| r[2])),
        )
        .unwrap();
        let mut hud = Draw::new(mesh.clone());
        hud.tint = [20, 250, 120, 255];
        hud.blend = Blend::Overlay;
        hud.world[3][1] = 0.5;
        let mut frame = Frame {
            draws: vec![object; N],
            ..Default::default()
        };
        frame.draws.push(hud);
        frame
    };
    let frame = build(b);
    let mut mask = 0;
    let mut peak = 0;
    for i in 0..=4 {
        let fraction = i as f32 / 4.;
        let expected = build(pose(0., [fraction - 0.5, 0., 0.2 + 0.4 * fraction]));
        gpu.draw(&expected, &pool).unwrap();
        let reference = gpu.pixels().unwrap();
        let stamp = now + tick * i / 4;
        let step = motion.step(stamp);
        assert_eq!(step.is_some(), i < 4);
        let stats = gpu.draw_corrected(&frame, &pool, None, None, step).unwrap();
        mask |= stats.preparation.cpu_mask;
        peak = peak.max(stats.preparation.peak);
        let actual = gpu.pixels().unwrap();
        let count = actual
            .iter()
            .zip(&reference)
            .filter(|(p, q)| p != q)
            .count();
        assert_eq!(count, 0, "sample {i}");
        assert_eq!(actual[32 * 256 + 128], [20, 250, 120, 255]);
        let x = (128. + 128. * (fraction - 0.5)) as usize;
        assert!(actual[64 * 256 + x][0] > 80);
    }
    println!(
        "rigid {driver:?} draws={N} compared={} mask={mask:08X} peak={peak}",
        5 * 256 * 128
    );
}

#[test]
fn warp_motion() {
    sequence(Driver::Warp);
}

#[test]
#[ignore = "requires hardware D3D11"]
fn hardware_motion() {
    sequence(Driver::Hardware);
}
