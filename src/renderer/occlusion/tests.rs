use super::super::{Assets, Draw, Driver, Frame, Mesh, Occlusion, Renderer, Vertex, output};
use crate::executor::Executor;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{S_FALSE, S_OK};
use windows::Win32::Graphics::Direct3D11::*;
use windows::core::Interface;

fn grid(assets: &Assets, n: u32) -> Mesh {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for y in 0..=n {
        for x in 0..=n {
            vertices.push(Vertex {
                position: [
                    x as f32 * 2. / n as f32 - 1.,
                    y as f32 * 2. / n as f32 - 1.,
                    0.,
                ],
                ..Default::default()
            });
            if y < n && x < n {
                let a = y * (n + 1) + x;
                let b = a + n + 1;
                indices.extend([a, a + 1, b, b, a + 1, b + 1]);
            }
        }
    }
    assets.mesh(&vertices, &indices).unwrap()
}

fn query(device: &ID3D11Device, kind: D3D11_QUERY) -> ID3D11Query {
    let desc = D3D11_QUERY_DESC {
        Query: kind,
        MiscFlags: 0,
    };
    unsafe { output(|p| device.CreateQuery(&desc, Some(p))).unwrap() }
}
unsafe fn read<T: Default>(ctx: &ID3D11DeviceContext, q: &ID3D11Query) -> T {
    let mut value = T::default();
    let start = Instant::now();
    loop {
        // SAFETY: the test pairs every query with its SDK output type and
        // explicitly distinguishes S_FALSE (pending) from S_OK (written).
        let hr = unsafe {
            (ctx.vtable().GetData)(
                ctx.as_raw(),
                q.as_raw(),
                std::ptr::from_mut(&mut value).cast(),
                size_of::<T>() as u32,
                0,
            )
        };
        if hr == S_OK {
            return value;
        }
        assert_eq!(hr, S_FALSE);
        assert!(start.elapsed() < Duration::from_secs(8));
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "requires a desktop D3D11 adapter with timestamp queries"]
fn hardware_hiz_workload() {
    let mut renderer = Renderer::new(Driver::Hardware, 1920, 1080).unwrap();
    let assets = renderer.assets();
    let pool = Executor::new(7).unwrap();
    let mut wall = Draw::new(grid(&assets, 1));
    wall.world[3][2] = 0.3;
    wall.tint = [51, 93, 79, 255];
    let model = grid(&assets, 16);
    let ctx = renderer.context.clone();
    let clock = query(&assets.device, D3D11_QUERY_TIMESTAMP_DISJOINT);
    let begin = query(&assets.device, D3D11_QUERY_TIMESTAMP);
    let end = query(&assets.device, D3D11_QUERY_TIMESTAMP);
    let stats = query(&assets.device, D3D11_QUERY_PIPELINE_STATISTICS);
    for (count, hidden) in [(256, 224), (1024, 896), (4096, 3584), (4096, 0)] {
        let mut frame = Frame::default();
        frame.draws.push(wall.clone());
        for i in 0..count {
            let mut item = Draw::new(model.clone());
            item.world[0][0] = 0.009;
            item.world[1][1] = 0.012;
            item.world[3] = [
                (i % 64) as f32 / 34. - 0.925,
                (i / 64) as f32 / 34. - 0.925,
                if i < hidden { 0.7 } else { 0.2 },
                1.,
            ];
            item.tint = [i as u8, (i / 16) as u8, 93, 255];
            frame.draws.push(item);
        }
        let mut reference = None;
        for mode in [Occlusion::Off, Occlusion::On] {
            renderer.set_occlusion(mode);
            for _ in 0..3 {
                renderer.draw(&frame, &pool).unwrap();
            }
            let mut times = Vec::new();
            let mut vs = 0;
            for _ in 0..11 {
                // SAFETY: the immediate context is on the test owner. Flush
                // only in this benchmark, never in the render loop.
                unsafe {
                    ctx.Begin(&clock);
                    ctx.Begin(&stats);
                    ctx.End(&begin);
                    renderer.draw(&frame, &pool).unwrap();
                    ctx.End(&end);
                    ctx.End(&stats);
                    ctx.End(&clock);
                    let freq = read::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>(&ctx, &clock);
                    let first = read::<u64>(&ctx, &begin);
                    let last = read::<u64>(&ctx, &end);
                    let counts = read::<D3D11_QUERY_DATA_PIPELINE_STATISTICS>(&ctx, &stats);
                    let visible = if mode == Occlusion::On {
                        count - hidden
                    } else {
                        count
                    };
                    assert_eq!(counts.IAVertices, 6 + u64::from(visible) * 1536);
                    vs = counts.VSInvocations;
                    if !freq.Disjoint.as_bool() && freq.Frequency > 0 && last >= first {
                        times.push((last - first) * 1_000_000 / freq.Frequency);
                    }
                }
            }
            times.sort_unstable();
            let pixels = renderer.pixels().unwrap();
            if let Some(expected) = &reference {
                assert!(pixels == *expected);
                let totals = renderer.occlusion_counts().unwrap().unwrap();
                assert_eq!(totals.tested - totals.visible, hidden);
            } else {
                reference = Some(pixels);
            }
            println!(
                "hierarchy mode={mode:?} models={count} hidden={hidden} vertex_shaders={vs} median_us={:?}",
                times.get(times.len() / 2)
            );
        }
    }
}

#[test]
#[ignore = "requires a desktop D3D11 adapter"]
fn hardware_hiz_adapts_without_stale_depth() {
    let mut r = Renderer::new(Driver::Hardware, 320, 192).unwrap();
    let pool = Executor::new(7).unwrap();
    let assets = r.assets();
    let mut wall = Draw::new(grid(&assets, 1));
    wall.world[3][2] = 0.5;
    wall.tint = [15, 20, 25, 0];
    wall.alpha_test = 1;
    let mut item = Draw::new(grid(&assets, 16));
    item.world[3][2] = 0.8;
    item.world[0][0] = 0.02;
    item.world[1][1] = 0.02;
    item.tint = [90, 120, 150, 255];
    let mut frame = Frame::default();
    frame.draws.push(wall);
    frame.draws.extend(vec![item.clone(); 256]);
    assert_eq!(r.draw(&frame, &pool).unwrap().occlusion_tests, 0);
    frame.draws.extend(vec![item; 768]);
    let first = r.draw(&frame, &pool).unwrap();
    assert_eq!(first.occlusion_tests, 1024, "{:?}", r.occlusion_error());
    assert_eq!(r.pixels().unwrap()[96 * 320 + 160], [90, 120, 150, 255]);
    let start = r.draw(&frame, &pool).unwrap();
    let sample = start.occlusion_sample.unwrap();
    assert_eq!((sample.tested, sample.visible), (1024, 1024));
    assert_eq!(start.occlusion_tests, 0);
    frame.draws[0].tint[3] = 255;
    for _ in 1..48 {
        assert_eq!(r.draw(&frame, &pool).unwrap().occlusion_tests, 0);
    }
    assert_eq!(r.draw(&frame, &pool).unwrap().occlusion_tests, 1024);
    assert_eq!(r.pixels().unwrap()[96 * 320 + 160], [15, 20, 25, 255]);
    frame.draws[0].tint[3] = 0;
    let next = r.draw(&frame, &pool).unwrap();
    assert_eq!(next.occlusion_tests, 1024);
    assert_eq!(next.occlusion_sample.unwrap().visible, 0);
    let counts = r.occlusion_counts().unwrap().unwrap();
    assert_eq!(counts.visible, 1024);
    assert_eq!(r.pixels().unwrap()[96 * 320 + 160], [90, 120, 150, 255]);
    println!(
        "hierarchy paused=48 previous_visible=0 current_visible={}",
        counts.visible
    );
}

#[test]
fn automatic_depth_collects_multiple_occluders() {
    let mut r = Renderer::new(Driver::Warp, 129, 65).unwrap();
    let pool = Executor::new(2).unwrap();
    let assets = r.assets();
    let mut frame = Frame::default();
    for x in [-0.5, 0.5] {
        let mut wall = Draw::new(grid(&assets, 1));
        wall.world[0][0] = 0.5;
        wall.world[3] = [x, 0., 0.4, 1.];
        wall.tint = [100, 120, 140, 255];
        frame.draws.push(wall);
    }
    for i in 0..6 {
        let mut obj = Draw::new(grid(&assets, 16));
        obj.world[0][0] = 0.02;
        obj.world[1][1] = 0.04;
        obj.world[3] = [
            if i % 2 == 0 { -0.5 } else { 0.5 },
            0.,
            if i == 5 { 0.2 } else { 0.8 },
            1.,
        ];
        frame.draws.extend(vec![obj; 128]);
    }
    let report = r.draw(&frame, &pool).unwrap();
    assert_eq!(report.occlusion_tests, 768, "{:?}", r.occlusion_error());
    let counts = r.occlusion_counts().unwrap().unwrap();
    assert_eq!((counts.visible, counts.indirect_draws), (128, 6));
    let actual = r.pixels().unwrap();
    r.set_occlusion(Occlusion::Off);
    r.draw(&frame, &pool).unwrap();
    assert!(r.pixels().unwrap() == actual);
}

#[test]
#[ignore = "requires a desktop D3D11 adapter with MSAA and timestamp queries"]
fn hardware_horizon_cost() {
    let lens = [
        [0.5, 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 1.],
        [0., 0., -0.1, 0.],
    ];
    let pool = Executor::new(1).unwrap();
    for (width, height, samples) in [(1920, 1080, 1), (3440, 1440, 2)] {
        let mut r = Renderer::with_samples(Driver::Hardware, width, height, samples).unwrap();
        let assets = r.assets();
        let ctx = r.context.clone();
        let clock = query(&assets.device, D3D11_QUERY_TIMESTAMP_DISJOINT);
        let begin = query(&assets.device, D3D11_QUERY_TIMESTAMP);
        let end = query(&assets.device, D3D11_QUERY_TIMESTAMP);
        let mut near = Draw::new(grid(&assets, 1));
        near.world[0][0] = 0.5;
        near.world[3] = [-0.5, 0., 1. - 0.1 / 2.5, 1.];
        let mut far = Draw::new(grid(&assets, 1));
        far.world[3][2] = 1. - 0.1 / 3.;
        let frame = Frame {
            draws: vec![near, far],
            ..Default::default()
        };
        r.set_occlusion(Occlusion::On);
        r.set_ambient_occlusion(80).unwrap();
        for projection in [None, Some(&lens)] {
            let mut timings = Vec::new();
            for _ in 0..11 {
                // SAFETY: every label is queried on the owning context with
                // the matching result type, exclusively for this benchmark.
                unsafe {
                    ctx.Begin(&clock);
                    ctx.End(&begin);
                    let stats = r.draw_with_projection(&frame, &pool, projection).unwrap();
                    ctx.End(&end);
                    ctx.End(&clock);
                    assert_eq!(stats.ambient_occlusion, projection.is_some());
                    assert_eq!(stats.occlusion_tests, 1);
                    let freq = read::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>(&ctx, &clock);
                    let t0 = read::<u64>(&ctx, &begin);
                    let t1 = read::<u64>(&ctx, &end);
                    if !freq.Disjoint.as_bool() && freq.Frequency > 0 && t1 >= t0 {
                        timings.push((t1 - t0) * 1_000_000 / freq.Frequency);
                    }
                }
            }
            timings.sort_unstable();
            let image = r.pixels().unwrap();
            let contact = image[(width * height / 2 + width / 2 + 1) as usize];
            assert_eq!(contact[0] < 255, projection.is_some());
            println!(
                "horizon size={width}x{height} samples={samples} enabled={} median_us={:?}",
                projection.is_some(),
                timings.get(timings.len() / 2)
            );
        }
    }
}
