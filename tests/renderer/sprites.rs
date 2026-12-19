use super::{common, finish_offscreen, hidden_window, read_back_buffer};
use samp_stabilizer::{executor::Executor, renderer::*};
use std::ptr::null;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_screen_grid_sequence() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::tile_grid(&native, false, 14, false);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let mut hot = Vec::new();
    let mut changed = Vec::new();
    let mut owner = Vec::new();
    for frame in 1..=30 {
        let start = Instant::now();
        common::tile_grid(api.device(), false, ((frame - 1) / 2) as u32, false);
        let before = Instant::now();
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap()
        };
        let duration = before.elapsed();
        let elapsed = start.elapsed();
        let t = api.totals();
        assert_eq!(
            (t.frames, t.accepted_draws, t.rejected_draws),
            (frame, frame * 512, 0),
            "{t:?} {:?}",
            api.last_error()
        );
        if frame > 4 {
            owner.push(elapsed.as_micros());
            if frame % 2 == 0 {
                hot.push(duration.as_micros())
            } else {
                changed.push(duration.as_micros())
            }
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        while api.progress().unwrap().completed != frame {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let stats = api.progress().unwrap().latest.unwrap().unwrap();
        assert_eq!((stats.instances, stats.draws, t.uploads), (512, 1, 1));
        let report = api.last_quad_work();
        assert_eq!(report.items + api.last_reused_quads(), 512);
        assert_eq!(report.items, if frame % 2 == 1 { 512 } else { 0 });
        assert_eq!(report.scheduled, frame % 2 == 1);
        if frame == 29 {
            println!("grid prepared={report:?}");
        }
        if frame == 30 {
            println!(
                "grid frames={frame} uploads={} draws={}",
                t.uploads, stats.draws
            );
        }
    }
    let median = |v: &mut [u128]| {
        v.sort_unstable();
        (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2
    };
    let actual = finish_offscreen(&api).pixels().unwrap();
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "grid changed_us={} reused_us={} owner_us={} pixels={} differences={diff}",
        median(&mut changed),
        median(&mut hot),
        median(&mut owner),
        actual.len()
    );
    assert_eq!(actual.len(), 8192);
    assert_eq!(diff, 0);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_screen_layers_and_replay() {
    use windows::Win32::Graphics::Direct3D9::*;
    for (samples, mode) in [
        (1, D3DMULTISAMPLE_NONE),
        (2, D3DMULTISAMPLE_2_SAMPLES),
        (4, D3DMULTISAMPLE_4_SAMPLES),
    ] {
        let host = hidden_window();
        let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
        common::sprites::draw(&native);
        let expected = read_back_buffer(&native).unwrap();
        let painted = expected.iter().filter(|p| **p != [0, 0, 0, 255]).count();
        assert!(painted > 5600, "{painted}");
        let mut gpu = Renderer::with_samples(Driver::Hardware, 128, 64, samples).unwrap();
        gpu.set_occlusion(Occlusion::On);
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        for replay in [true, false] {
            common::sprites::draw(api.device());
            if replay {
                let pixels = read_back_buffer(api.device()).unwrap();
                assert!(pixels == expected);
                assert_eq!(
                    api.totals().replayed_draws,
                    131,
                    "{:?} {:?}",
                    api.totals(),
                    api.last_error()
                );
            }
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
        }
        let t = api.totals();
        println!(
            "sprites samples={samples} {t:?} {:?} {:?}",
            api.last_error(),
            api.last_quad_work()
        );
        assert_eq!(
            (t.frames, t.native_frames, t.uploads, t.rejected_draws),
            (1, 1, 3, 0)
        );
        assert_eq!(api.last_quad_work().items, 130);
        let deadline = Instant::now() + Duration::from_secs(8);
        while api.progress().unwrap().completed != 1 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let stats = api.progress().unwrap().latest.unwrap().unwrap();
        assert_eq!((stats.instances, stats.culled, stats.draws), (129, 2, 4));
        let actual = finish_offscreen(&api).pixels().unwrap();
        let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
        let peak = actual
            .iter()
            .flatten()
            .zip(expected.iter().flatten())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap();
        println!(
            "sprites samples={samples} pixels={} differences={diff} max={peak}",
            actual.len()
        );
        assert_eq!(actual.len(), 8192);
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_screen_cache_transition() {
    use windows::Win32::Graphics::Direct3D9::*;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let draw = |d: &IDirect3DDevice9, count: usize, changed: bool| {
        common::begin_native(d);
        for id in 0..count {
            let vertices = [[0., 0.], [4., 0.], [4., 64.], [0., 64.]].map(|[dx, dy]: [f32; 2]| {
                [
                    (4. * id as f32 + dx - 0.5).to_bits(),
                    (dy - 0.5).to_bits(),
                    0.25f32.to_bits(),
                    1f32.to_bits(),
                    0xff245300 | id as u32 | if changed && id == 0 { 0x80 } else { 0 },
                    0,
                    0,
                ]
            });
            // SAFETY: the four complete vertices live through the immediate call.
            unsafe {
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, vertices.as_ptr().cast(), 28)
                    .unwrap();
            }
        }
        unsafe {
            d.EndScene().unwrap();
        }
    };
    draw(&native, 32, false);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    for (count, changed, uploads, decoded, reused, draws) in [
        (31, false, 31, 0, 0, 31),
        (32, true, 32, 32, 0, 1),
        // The returning first tile needs the template created in the second frame.
        (31, false, 32, 1, 30, 1),
        // Tile 32 can skip one frame, but two misses expire it.
        (32, false, 32, 0, 32, 1),
        (31, false, 32, 0, 31, 1),
        (31, false, 32, 0, 31, 1),
        (32, false, 32, 1, 31, 1),
    ] {
        draw(api.device(), count, changed);
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let t = api.totals();
        assert_eq!(
            (t.native_frames, t.rejected_draws, t.uploads),
            (0, 0, uploads),
            "{t:?}"
        );
        assert_eq!(
            (api.last_quad_work().items, api.last_reused_quads()),
            (decoded, reused)
        );
        let deadline = Instant::now() + Duration::from_secs(8);
        while api.progress().unwrap().completed != t.frames {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let stats = api.progress().unwrap().latest.unwrap().unwrap();
        assert_eq!((stats.instances, stats.draws), (count, draws));
    }
    assert!(finish_offscreen(&api).pixels().unwrap() == expected);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_screen_render_limit() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::tile_grid(&native, false, 24, false);
    let expected = read_back_buffer(&native).unwrap();
    for fps in [60u32, 144, 240] {
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        assert!(api.set_frame_limit(1).is_err());
        api.set_frame_limit(fps).unwrap();
        let start = Instant::now();
        for n in 0..=24 {
            common::tile_grid(api.device(), false, n, false);
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
            while api.progress().unwrap().completed != u64::from(n + 1) {
                assert!(start.elapsed() < Duration::from_secs(8));
                std::thread::sleep(Duration::from_micros(150));
            }
        }
        let elapsed = start.elapsed();
        let p = api.progress().unwrap();
        assert_eq!(
            (p.passes, p.rendered, p.frame_limit, p.replaced),
            (25, 25, fps, 0)
        );
        assert!(elapsed >= Duration::from_nanos(1_000_000_000u64.div_ceil(u64::from(fps)) * 24));
        let actual = finish_offscreen(&api).pixels().unwrap();
        assert!(actual == expected);
        println!(
            "render limit={fps} passes={} elapsed_us={} pixels={} differences=0",
            p.passes,
            elapsed.as_micros(),
            actual.len()
        );
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_screen_alternating_sets() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut measurements = Vec::new();
    for world in [true, false] {
        common::tile_grid(&native, false, 1, world);
        let expected = read_back_buffer(&native).unwrap();
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let pool = Executor::new(7).unwrap();
        let mut coverage = pool.telemetry();
        let api = device9::Adapter::new(&native, gpu, pool.into()).unwrap();
        let mut times = Vec::new();
        let mut prepared = 0;
        let mut helpers = 0;
        let mut peak = 0;
        for i in 0..24 {
            common::tile_grid(api.device(), false, i % 2, world);
            let start = Instant::now();
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap()
            };
            if i >= 2 {
                times.push(start.elapsed().as_micros());
                let report = api.last_lookup();
                assert_eq!(report.items, 512);
                assert!(report.scheduled);
                helpers += report.offloaded;
                peak = peak.max(report.peak);
            }
            prepared += api.last_quad_work().items;
            let deadline = Instant::now() + Duration::from_secs(8);
            while api.progress().unwrap().completed != u64::from(i + 1) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            if i == 1 {
                coverage.sample();
            }
        }
        let jobs = coverage.sample();
        assert!(jobs.jobs >= 22);
        println!(
            "warm world={world} frames=22 lookups=11264 helper_lookups={helpers} lookup_peak={peak} {jobs}"
        );
        let t = api.totals();
        assert_eq!((t.frames, t.native_frames, t.rejected_draws), (24, 0, 0));
        let actual = finish_offscreen(&api).pixels().unwrap();
        assert_eq!(actual.len(), 8192);
        assert!(actual == expected);
        times.sort_unstable();
        let us = (times[10] + times[11]) / 2;
        println!(
            "alternating world={world} frames=24 uploads={} prepared={prepared} present_us={us} pixels=8192 differences=0",
            t.uploads
        );
        measurements.push((t.uploads, prepared));
    }
    assert_eq!(measurements, [(1024, 0), (1, 1024)]);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_missing_mesh_budget() {
    use windows::Win32::Graphics::Direct3D9::*;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    for (count, shift, decoded) in [(1025, 0, 1025), (511, 2048, 511), (1025, 0, 1)] {
        common::begin_native(d);
        for id in 0..count {
            let vertices = [[0., 0.], [4., 0.], [4., 4.], [0., 4.]].map(|[dx, dy]: [f32; 2]| {
                [
                    (dx - 0.5).to_bits(),
                    (dy - 0.5).to_bits(),
                    0.25f32.to_bits(),
                    1f32.to_bits(),
                    0xff234000 + shift + id,
                    0,
                    0,
                ]
            });
            unsafe {
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, vertices.as_ptr().cast(), 28)
                    .unwrap()
            };
        }
        unsafe {
            d.EndScene().unwrap();
            d.Present(null(), null(), HWND::default(), null()).unwrap();
        }
        assert_eq!(api.totals().native_frames, 0);
        assert_eq!(api.last_lookup().scheduled, count >= 512);
        assert_eq!(api.last_quad_work().items, decoded);
        assert_eq!(api.last_reused_quads(), count as usize - decoded);
    }
    assert_eq!(
        finish_offscreen(&api).pixels().unwrap()[0],
        [0x23, 0x44, 0, 255]
    );
}
