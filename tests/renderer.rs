use samp_stabilizer::{executor::Executor, renderer::*};
fn quad(assets: &Assets) -> Mesh {
    let corners = [[-1., -1., 0.], [1., -1., 0.], [1., 1., 0.], [-1., 1., 0.]];
    let vertices = corners.map(|position| Vertex {
        position,
        rhw: 1.,
        rgba: [255; 4],
        uv: [0.5; 2],
    });
    assets.mesh(&vertices, &[0, 1, 2, 2, 3, 0]).unwrap()
}
fn sample(mesh: &Mesh, depth: f32, rgba: [u8; 4], blend: Blend) -> Draw {
    let mut draw = Draw::new(mesh.clone());
    draw.world[3][2] = depth;
    draw.tint = rgba;
    draw.blend = blend;
    draw
}

fn verify(driver: Driver) {
    let mut renderer = Renderer::new(driver, 97, 53).unwrap();
    let resources = renderer.assets();
    let pool = Executor::new(7).unwrap();
    println!(
        "{} D3D {}",
        resources.adapter().unwrap(),
        resources.feature_level()
    );
    let mesh = quad(&resources);
    let mut frame = Frame::default();
    let red = sample(&mesh, 0.3, [255, 0, 0, 255], Blend::Opaque);
    let blue = sample(&mesh, 0.8, [0, 0, 255, 255], Blend::Opaque);
    frame.draws.extend([red.clone(), blue.clone()]);
    let stats = renderer.draw(&frame, &pool).unwrap();
    assert_eq!((stats.draws, stats.instances), (1, 2));
    assert!(
        renderer
            .pixels()
            .unwrap()
            .iter()
            .all(|p| *p == [255, 0, 0, 255])
    );
    let alpha = sample(&mesh, 0.1, [0, 255, 0, 128], Blend::Alpha);
    frame.draws.push(alpha);
    assert_eq!(renderer.draw(&frame, &pool).unwrap().draws, 2);
    assert!(
        renderer
            .pixels()
            .unwrap()
            .iter()
            .all(|p| *p == [127, 128, 0, 255])
    );
    let mut decal = sample(&mesh, 0.95, [255; 4], Blend::Overlay);
    decal.texture = Some(resources.texture(1, 1, &[[8, 33, 145, 255]]).unwrap());
    decal.world[0][0] = 0.5;
    decal.world[3][0] = 0.5;
    frame.draws.push(decal);
    renderer.draw(&frame, &pool).unwrap();
    let output = renderer.pixels().unwrap();
    assert_eq!(output[0], [127, 128, 0, 255]);
    assert_eq!(output[96], [8, 33, 145, 255]);
    let mut mask = sample(&mesh, 0.0, [255, 255, 0, 15], Blend::Opaque);
    mask.alpha_test = 16;
    frame.draws.push(mask);
    renderer.draw(&frame, &pool).unwrap();
    assert_eq!(renderer.pixels().unwrap(), output);
    assert!(renderer.resize(0, 42).is_err());
    assert_eq!(renderer.size(), [97, 53]);
    renderer.resize(31, 19).unwrap();
    frame.draws.clear();
    let mut outside = red.clone();
    outside.world[3][0] = 2.1;
    frame.draws.resize(8192, outside);
    frame.draws[1023] = blue;
    let stats = renderer.draw(&frame, &pool).unwrap();
    println!("{stats:?}");
    assert_eq!((stats.culled, stats.instances, stats.draws), (8191, 1, 1));
    assert!(stats.preparation.scheduled);
    assert_eq!(renderer.pixels().unwrap(), vec![[0, 0, 255, 255]; 31 * 19]);
    frame.draws.clear();
    frame.clear = [1., 1., 0., 1.];
    assert_eq!(renderer.draw(&frame, &pool).unwrap().draws, 0);
    assert_eq!(
        renderer.pixels().unwrap(),
        vec![[255, 255, 0, 255]; 31 * 19]
    );
}
#[test]
fn software_reference() {
    verify(Driver::Warp);
}
#[test]
#[ignore = "requires physical D3D11 hardware"]
fn hardware() {
    verify(Driver::Hardware);
}

#[test]
fn rejects_stale_device_and_malformed_resources() {
    let pool = Executor::new(1).unwrap();
    let mut renderer = Renderer::new(Driver::Warp, 20, 20).unwrap();
    let gpu = renderer.assets();
    let foreign = Renderer::new(Driver::Warp, 30, 30).unwrap().assets();
    let v = Vertex {
        rhw: 1.,
        position: [0.; 3],
        rgba: [255; 4],
        uv: [0.; 2],
    };
    assert!(gpu.mesh(&[v; 2], &[0, 1, 2]).is_err());
    assert!(gpu.mesh(&[v; 3], &[0, 1]).is_err());
    assert!(
        gpu.mesh(
            &[Vertex {
                uv: [f32::NAN, 0.],
                ..v
            }; 3],
            &[0, 1, 2]
        )
        .is_err()
    );
    assert!(gpu.texture(8192, u32::MAX, &[]).is_err());
    assert!(gpu.texture(1, 2, &[[0; 4]]).is_err());
    let mut frame = Frame::default();
    renderer.draw(&frame, &pool).unwrap();
    let before = renderer.pixels().unwrap();
    frame.clear = [1.; 4];
    frame.draws.push(Draw::new(quad(&foreign)));
    assert!(renderer.draw(&frame, &pool).is_err());
    frame.draws[0] = Draw::new(quad(&gpu));
    frame.draws[0].texture = Some(foreign.texture(1, 1, &[[255; 4]]).unwrap());
    assert!(renderer.draw(&frame, &pool).is_err());
    assert_eq!(renderer.pixels().unwrap(), before);
}

#[test]
fn worker_owns_the_newest_frame() {
    let renderer = Renderer::new(Driver::Warp, 23, 29).unwrap();
    let worker = RenderWorker::spawn(renderer, Executor::new(2).unwrap().into()).unwrap();
    let mesh = quad(&worker.assets());
    for r in 0..=254 {
        let color = [r, 17, 42, 255];
        let frame = Frame {
            draws: vec![sample(&mesh, 0.5, color, Blend::Opaque)],
            ..Default::default()
        };
        worker.submit(frame).unwrap();
    }
    let (mut renderer, progress) = worker.join().unwrap();
    progress.latest.unwrap().unwrap();
    assert_eq!(progress.completed, 255);
    assert_eq!(progress.rendered + progress.replaced, 255);
    assert_eq!(
        renderer.pixels().unwrap(),
        vec![[254, 17, 42, 255]; 23 * 29]
    );
}

use windows::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
#[path = "renderer/buffers.rs"]
mod buffer_tests;
#[path = "../examples/common/mod.rs"]
mod common;
#[path = "renderer/copies.rs"]
mod copy_tests;
#[path = "renderer/output.rs"]
mod output_tests;
#[path = "renderer/skeleton.rs"]
mod skeleton_tests;
#[path = "renderer/sprites.rs"]
mod sprite_tests;
#[path = "renderer/targets.rs"]
mod target_tests;
#[path = "renderer/textures.rs"]
mod texture_tests;
use common::{
    SCREEN, begin_native, device9ex, hidden_window, read_back_buffer, reference_image,
    screen_vertices,
};

#[test]
#[ignore = "requires a desktop session and physical D3D11 hardware"]
fn hardware_swap_chain() {
    use std::time::{Duration, Instant};
    let host = hidden_window();
    let window = host.0.0;
    let mut renderer = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let pool = std::sync::Arc::new(Executor::new(7).unwrap());
    assert!(renderer.present().is_err());
    assert!(renderer.attach_window(HWND::default(), false).is_err());
    renderer.attach_window(host.0, false).unwrap();
    assert!(renderer.attach_window(host.0, false).is_err());
    renderer.draw(&Frame::default(), &pool).unwrap();
    renderer.present().unwrap();
    renderer.resize(128, 96).unwrap();
    let worker = RenderWorker::spawn(renderer, pool).unwrap();
    let mesh = quad(&worker.assets());
    let start = Instant::now();
    for r in [1, 17, 57, 141] {
        let frame = Frame {
            draws: vec![sample(&mesh, 0.5, [r, 55, 18, 255], Blend::Opaque)],
            ..Default::default()
        };
        let id = worker.submit(frame).unwrap();
        while worker.progress().completed < id {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, window, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            assert!(start.elapsed() < Duration::from_secs(8));
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    worker.close();
    while !worker.is_finished() {
        unsafe {
            let mut msg = MSG::default();
            PeekMessageW(&mut msg, window, 0, 0, PM_NOREMOVE);
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        std::thread::yield_now();
    }
    let (mut renderer, progress) = worker.join().unwrap();
    println!("{progress:?}");
    assert_eq!(progress.rendered, 4);
    progress.latest.unwrap().unwrap();
    assert_eq!(
        renderer.pixels().unwrap(),
        vec![[141, 55, 18, 255]; 128 * 96]
    );
    renderer.detach_window();
}

use samp_stabilizer::renderer::d3d9::{Indices, Stream};
use windows::Win32::Graphics::Direct3D9::*;

#[test]
#[ignore = "requires physical D3D9 and D3D11 devices"]
fn hardware_d3d9_comparison() {
    let host = hidden_window();
    let data = screen_vertices();
    let expected = reference_image(host.0, &data).unwrap();
    let mut renderer = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let pool = Executor::new(7).unwrap();
    let source = Stream {
        fvf: SCREEN,
        stride: 28,
        vertices: &data,
        primitive: D3DPT_TRIANGLEFAN,
        indices: Indices::Sequential,
        extent: renderer.size(),
        palette: &[],
    };
    let (mesh, _) = source.upload(&renderer.assets(), &pool).unwrap();
    let mut draw = Draw::new(mesh);
    draw.blend = Blend::Overlay;
    let frame = Frame {
        draws: vec![draw],
        ..Default::default()
    };
    renderer.draw(&frame, &pool).unwrap();
    let actual = renderer.pixels().unwrap();
    let colored = expected.iter().filter(|p| p[..3] != [0; 3]).count();
    let differences = actual.iter().zip(&expected).filter(|(a, b)| a != b).count();
    let error = actual
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap();
    println!(
        "compared={} colored={colored} differences={differences} max_error={error}",
        actual.len()
    );
    assert_eq!(colored, 97 * 39);
    assert!(error <= 1);
}

fn check_skin(driver: Driver) {
    let mut renderer = Renderer::new(driver, 256, 128).unwrap();
    let assets = renderer.assets();
    let mut palette = [IDENTITY; 2];
    palette[0][3][0] = -1.;
    palette[1][3][0] = 1.;
    let mut bytes = Vec::new();
    let mut indices = Vec::new();
    for cell in 0..4096u16 {
        indices.extend([0, 1, 2, 2, 3, 0].map(|i| cell * 4 + i));
        for [u, v] in [[0, 0], [1, 0], [1, 1], [0, 1]] {
            let x = f32::from(cell % 64 + u) / 64. - 0.5;
            let y = f32::from(cell / 64 + v) / 32. - 1.;
            let words = [
                x.to_bits(),
                y.to_bits(),
                0.25f32.to_bits(),
                0.25f32.to_bits(),
                0xffff0100,
                0xff8822f1,
            ];
            bytes.extend(words.into_iter().flat_map(u32::to_le_bytes));
        }
    }
    let pool = Executor::new(7).unwrap();
    let source = Stream {
        fvf: D3DFVF_XYZB2 | D3DFVF_LASTBETA_UBYTE4 | D3DFVF_DIFFUSE,
        stride: 24,
        vertices: &bytes,
        primitive: D3DPT_TRIANGLELIST,
        indices: Indices::Short(&indices),
        extent: renderer.size(),
        palette: &palette,
    };
    let (mesh, report) = source.upload(&assets, &pool).unwrap();
    println!("skin {report:?}");
    assert!(report.scheduled);
    let frame = Frame {
        draws: vec![Draw::new(mesh)],
        ..Frame::default()
    };
    renderer.draw(&frame, &pool).unwrap();
    for row in renderer.pixels().unwrap().chunks_exact(256) {
        assert_eq!(&row[..128], &[[0, 0, 0, 255]; 128]);
        assert_eq!(&row[128..], &[[0x88, 0x22, 0xf1, 255]; 128]);
    }
    assert!(
        Stream {
            palette: &palette[..1],
            ..source
        }
        .upload(&assets, &pool)
        .is_err()
    );
    assert!(
        Stream {
            stride: 0,
            ..source
        }
        .upload(&assets, &pool)
        .is_err()
    );
    assert!(
        Stream {
            indices: Indices::Long(&[0, 1, u32::MAX]),
            ..source
        }
        .upload(&assets, &pool)
        .is_err()
    );
    let mut invalid = bytes.clone();
    invalid[12..16].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(
        Stream {
            vertices: &invalid,
            ..source
        }
        .upload(&assets, &pool)
        .is_err()
    );
}

#[test]
fn skin_weights_and_invalid_streams() {
    check_skin(Driver::Warp);
}
#[test]
#[ignore = "requires physical D3D11 hardware"]
fn hardware_skin() {
    check_skin(Driver::Hardware);
}

#[test]
fn legacy_rasters_check_stride_and_decode_colors() {
    let mut renderer = Renderer::new(Driver::Warp, 16, 16).unwrap();
    let assets = renderer.assets();
    let pool = Executor::new(0).unwrap();
    let mut frame = Frame {
        draws: vec![Draw::new(quad(&assets))],
        ..Frame::default()
    };
    assert!(assets.raster([4, 4], D3DFMT_DXT5, 16, &[0; 15]).is_err());
    assert!(assets.raster([4, 4], D3DFMT_DXT1, 7, &[0; 8]).is_err());
    assert!(assets.raster([2, 4], D3DFMT_DXT1, 8, &[0; 8]).is_err());
    assert!(
        assets
            .raster([1, 1], D3DFMT_A8R8G8B8, u32::MAX, &[0; 4])
            .is_err()
    );
    for (format, pitch, bytes, expected) in [
        (
            D3DFMT_A8R8G8B8,
            8,
            &[3, 5, 7, 9, 0, 0, 0, 0][..],
            [7, 5, 3, 9],
        ),
        (D3DFMT_R5G6B5, 2, &[0xe0, 0x07][..], [0, 255, 0, 255]),
        (
            D3DFMT_DXT1,
            8,
            &[0, 0xf8, 0, 0, 0, 0, 0, 0][..],
            [255, 0, 0, 255],
        ),
        (
            D3DFMT_DXT3,
            16,
            &[
                255, 255, 255, 255, 255, 255, 255, 255, 0x1f, 0, 0, 0, 0, 0, 0, 0,
            ][..],
            [0, 0, 255, 255],
        ),
        (
            D3DFMT_DXT5,
            16,
            &[255, 0, 0, 0, 0, 0, 0, 0, 0xe0, 0x07, 0, 0, 0, 0, 0, 0][..],
            [0, 255, 0, 255],
        ),
    ] {
        let size = if matches!(format, D3DFMT_DXT1 | D3DFMT_DXT3 | D3DFMT_DXT5) {
            4
        } else {
            1
        };
        frame.draws[0].texture = Some(assets.raster([size; 2], format, pitch, bytes).unwrap());
        renderer.draw(&frame, &pool).unwrap();
        assert_eq!(renderer.pixels().unwrap()[0], expected);
    }
}

#[test]
#[ignore = "requires a desktop and shared D3D9Ex / D3D11 textures"]
fn hardware_shared_output() {
    use std::time::{Duration, Instant};
    let host = hidden_window();
    let device = device9ex(host.0);
    let dst = unsafe { device.GetRenderTarget(0) }.unwrap();
    let mut renderer = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let pool = std::sync::Arc::new(Executor::new(7).unwrap());
    let mut reader = renderer.share_with(&device).unwrap();
    assert!(renderer.attach_window(host.0, false).is_err());
    assert!(renderer.resize(64, 32).is_err());
    assert!(renderer.share_with(&device).is_err());
    assert_eq!(reader.copy_latest(&dst).unwrap(), None);
    let mesh = quad(&renderer.assets());
    let frame = |r| Frame {
        draws: vec![sample(&mesh, 0.5, [r, 46, 99, 255], Blend::Opaque)],
        ..Default::default()
    };
    for serial in 1..=4 {
        renderer.draw(&frame(serial as u8), &pool).unwrap();
        assert_eq!(renderer.publish().unwrap(), (serial < 4).then_some(serial));
    }
    let start = Instant::now();
    let mut received = 0;
    let mut until = |id| {
        while received < id {
            if let Some(serial) = reader.copy_latest(&dst).unwrap() {
                assert!(serial > received && serial <= id);
                received = serial;
            }
            assert!(start.elapsed() < Duration::from_secs(8));
            std::thread::sleep(Duration::from_millis(1));
        }
        let pixels = read_back_buffer(&device).unwrap();
        assert!(
            pixels.iter().all(|p| *p == [id as u8, 46, 99, 255]),
            "frame {id}, first pixel {:?}",
            pixels[0]
        );
    };
    until(3);
    let worker = RenderWorker::spawn(renderer, pool).unwrap();
    for serial in 4..=18 {
        worker.submit(frame(serial)).unwrap();
        until(serial as u64);
    }
    let (mut renderer, stats) = worker.join().unwrap();
    assert_eq!((stats.rendered, stats.output_busy), (15, 0));
    println!(
        "shared_frames=18 pixels_checked={} full_ring=1",
        16 * 128 * 64
    );
    renderer.detach_shared();
    drop(reader);
    renderer.resize(64, 32).unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_device_routes_draws() {
    check_device_routes(false);
}

#[test]
#[ignore = "requires hardware D3D9 with readable pure state and D3D11"]
fn hardware_ordinary_pure_device_routes_draws() {
    check_device_routes(true);
}

fn check_device_routes(pure: bool) {
    use std::{
        ptr::null,
        time::{Duration, Instant},
    };
    use windows::core::{IUnknown, Interface};
    let host = hidden_window();
    let mut vertices = screen_vertices();
    let reference = reference_image(host.0, &vertices).unwrap();
    let device = if pure {
        common::device9_processing(
            host.0,
            [128, 64],
            D3DMULTISAMPLE_NONE,
            (D3DCREATE_HARDWARE_VERTEXPROCESSING | D3DCREATE_PUREDEVICE) as u32,
        )
        .unwrap()
    } else {
        common::device9(host.0).unwrap()
    };
    let renderer = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&device, renderer, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    let identity = d.cast::<IUnknown>().unwrap();
    assert_eq!(identity.cast::<IDirect3DDevice9>().unwrap(), *d);
    assert_ne!(d.as_raw(), device.as_raw());
    assert!(d.cast::<IDirect3DDevice9Ex>().is_err());
    begin_native(d);
    unsafe {
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, vertices.as_ptr().cast(), 28)
            .unwrap();
        vertices.fill(0);
        d.EndScene().unwrap();
        d.Present(null(), null(), HWND::default(), null()).unwrap();
    }
    println!("adapter {:?} {:?}", api.totals(), api.last_error());
    assert_eq!(api.totals().frames, 1);
    api.close().unwrap();
    let start = Instant::now();
    let (mut output, progress) = loop {
        if let Some(result) = api.finish().unwrap() {
            break result;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(progress.rendered, 1);
    let pixels = output.pixels().unwrap();
    let differences = pixels
        .iter()
        .zip(&reference)
        .filter(|(p, q)| p != q)
        .count();
    println!(
        "standard9 compared={} differences={differences}",
        pixels.len()
    );
    assert_eq!(differences, 0);
}

fn mix_native(device: &IDirect3DDevice9) -> Vec<[u8; 4]> {
    use windows::Win32::Foundation::RECT;
    let mut points = screen_vertices();
    let indices = [0u16, 1, 2, 2, 3, 0];
    begin_native(device);
    // SAFETY: four 28-byte FVF vertices, six checked indices. Change both the
    // input array and the scissor state to make the earlier draw observable.
    unsafe {
        device
            .DrawIndexedPrimitiveUP(
                D3DPT_TRIANGLELIST,
                0,
                4,
                2,
                indices.as_ptr().cast(),
                D3DFMT_INDEX16,
                points.as_ptr().cast(),
                28,
            )
            .unwrap();
        for vertex in points.chunks_exact_mut(28) {
            vertex[16..20].copy_from_slice(&0xff5a3281u32.to_le_bytes());
        }
        let clip = RECT {
            left: 60,
            top: 0,
            right: 128,
            bottom: 64,
        };
        device.SetScissorRect(&clip).unwrap();
        device.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        // Flat shading needs native replay. All four vertices of the second
        // quad have the same colour, so the interior remains a solid fill.
        device.SetRenderState(D3DRS_COLORWRITEENABLE, 7).unwrap();
        device
            .SetRenderState(D3DRS_SHADEMODE, D3DSHADE_FLAT.0 as u32)
            .unwrap();
        device
            .DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
            .unwrap();
        device.SetRenderState(D3DRS_COLORWRITEENABLE, 15).unwrap();
        device
            .SetRenderState(D3DRS_SHADEMODE, D3DSHADE_GOURAUD.0 as u32)
            .unwrap();
        device.EndScene().unwrap();
        let mut enabled = 0;
        device
            .GetRenderState(D3DRS_SCISSORTESTENABLE, &mut enabled)
            .unwrap();
        assert_eq!(enabled, 1);
        let mut seen = RECT::default();
        device.GetScissorRect(&mut seen).unwrap();
        assert_eq!(seen, clip);
    }
    read_back_buffer(device).unwrap()
}
#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_fallback_preserves_state() {
    use std::ptr::null;
    let host = hidden_window();
    let device = common::device9(host.0).unwrap();
    let reference = mix_native(&device);
    unsafe {
        device.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
    }
    let renderer = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&device, renderer, Executor::new(2).unwrap().into()).unwrap();
    let pixels = mix_native(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let stats = api.totals();
    println!("fallback {stats:?} {:?}", api.last_error());
    assert_eq!(
        (
            stats.frames,
            stats.native_frames,
            stats.accepted_draws,
            stats.replayed_draws,
            stats.rejected_draws
        ),
        (0, 1, 1, 1, 1)
    );
    let differences = pixels
        .iter()
        .zip(&reference)
        .filter(|(p, q)| p != q)
        .count();
    println!(
        "fallback compared={} differences={differences}",
        pixels.len()
    );
    assert_eq!(differences, 0);
    assert_eq!(pixels[32 * 128 + 90], [90, 50, 129, 255]);
    assert_ne!(pixels[32 * 128 + 30], [0, 0, 0, 255]);
    api.close().unwrap();
}

fn buffered_scene(d: &IDirect3DDevice9, usage: u32) {
    buffered_with(d, d, usage)
}
fn buffered_with(owner: &IDirect3DDevice9, d: &IDirect3DDevice9, usage: u32) {
    use std::ptr::{null, null_mut};
    let format = D3DFVF_XYZ | D3DFVF_DIFFUSE | D3DFVF_TEX1;
    let mut bytes = vec![0u8; 2 * 24];
    for start in [-0.75f32, 0.125] {
        for [u, v] in [[0f32, 0f32], [1., 0.], [1., 1.], [0., 1.]] {
            let pos = [start + u * 0.625, 0.75 - v * 1.5, 0.25];
            bytes.extend(
                [
                    pos[0].to_bits(),
                    pos[1].to_bits(),
                    pos[2].to_bits(),
                    0xfff0f0f0,
                    (u * 0.5 + 0.25).to_bits(),
                    (v * 0.5 + 0.25).to_bits(),
                ]
                .into_iter()
                .flat_map(u32::to_le_bytes),
            );
        }
    }
    let indices = [0u16, 0, 0, 1, 2, 3, 3, 4, 1];
    let colors = [0xffe42060u32, 0xff1860ea, 0xff44952b, 0xff888888];
    // SAFETY: all CPU writes and both draw ranges fit the allocated buffers.
    // The test uses a real nonzero stream offset, first vertex and start index.
    unsafe {
        let mut vb = None;
        owner
            .CreateVertexBuffer(
                bytes.len() as u32,
                usage,
                format,
                D3DPOOL_MANAGED,
                &mut vb,
                null_mut(),
            )
            .unwrap();
        let vb = vb.unwrap();
        let mut dst = null_mut();
        vb.Lock(0, 0, &mut dst, 0).unwrap();
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast(), bytes.len());
        vb.Unlock().unwrap();
        let mut ib = None;
        owner
            .CreateIndexBuffer(
                size_of_val(&indices) as u32,
                0,
                D3DFMT_INDEX16,
                D3DPOOL_MANAGED,
                &mut ib,
                null_mut(),
            )
            .unwrap();
        let ib = ib.unwrap();
        ib.Lock(0, 0, &mut dst, 0).unwrap();
        std::ptr::copy_nonoverlapping(indices.as_ptr(), dst.cast(), indices.len());
        ib.Unlock().unwrap();
        let mut tex = None;
        d.CreateTexture(
            2,
            2,
            1,
            0,
            D3DFMT_A8R8G8B8,
            D3DPOOL_MANAGED,
            &mut tex,
            null_mut(),
        )
        .unwrap();
        let tex = tex.unwrap();
        let mut locked = D3DLOCKED_RECT::default();
        tex.LockRect(0, &mut locked, null(), 0).unwrap();
        for row in 0..2 {
            std::ptr::copy_nonoverlapping(
                colors.as_ptr().add(2 * row),
                locked
                    .pBits
                    .cast::<u8>()
                    .add(locked.Pitch as usize * row)
                    .cast(),
                2,
            );
        }
        tex.UnlockRect(0).unwrap();
        begin_native(d);
        d.SetFVF(format).unwrap();
        d.SetStreamSource(0, &vb, 24, 24).unwrap();
        d.SetIndices(&ib).unwrap();
        let (mut current, mut offset, mut stride) = (None, 0, 0);
        d.GetStreamSource(0, &mut current, &mut offset, &mut stride)
            .unwrap();
        assert_eq!(current.unwrap(), vb);
        assert_eq!((offset, stride), (24, 24));
        assert_eq!(d.GetIndices().unwrap(), ib);
        if usage & D3DUSAGE_WRITEONLY as u32 != 0 {
            assert_eq!(vb.GetDevice().unwrap(), *owner);
        }
        d.SetTexture(0, &tex).unwrap();
        d.SetSamplerState(0, D3DSAMP_MINFILTER, D3DTEXF_LINEAR.0 as u32)
            .unwrap();
        d.SetSamplerState(0, D3DSAMP_MAGFILTER, D3DTEXF_LINEAR.0 as u32)
            .unwrap();
        for (op, a, b) in [
            (D3DTSS_COLOROP, D3DTSS_COLORARG1, D3DTSS_COLORARG2),
            (D3DTSS_ALPHAOP, D3DTSS_ALPHAARG1, D3DTSS_ALPHAARG2),
        ] {
            d.SetTextureStageState(0, op, D3DTOP_MODULATE.0 as u32)
                .unwrap();
            d.SetTextureStageState(0, a, D3DTA_TEXTURE).unwrap();
            d.SetTextureStageState(0, b, D3DTA_CURRENT).unwrap();
        }
        d.DrawPrimitive(D3DPT_TRIANGLEFAN, 1, 2).unwrap();
        d.DrawIndexedPrimitive(D3DPT_TRIANGLELIST, 4, 1, 4, 3, 2)
            .unwrap();
        d.EndScene().unwrap();
    }
}

fn finish_offscreen(api: &device9::Adapter) -> Renderer {
    use std::time::{Duration, Instant};
    api.close().unwrap();
    let start = Instant::now();
    loop {
        if let Some((gpu, progress)) = api.finish().unwrap() {
            assert!(progress.rendered > 0);
            assert_eq!(progress.submitted, api.totals().frames);
            assert_eq!(progress.completed, progress.submitted);
            assert_eq!(progress.rendered + progress.replaced, progress.submitted);
            return gpu;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_stencil_volume() {
    use std::ptr::null;
    for (samples, mode) in [
        (1, D3DMULTISAMPLE_NONE),
        (2, D3DMULTISAMPLE_2_SAMPLES),
        (4, D3DMULTISAMPLE_4_SAMPLES),
    ] {
        let host = hidden_window();
        let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
        common::stencil::volume(&native, mode);
        let reference = read_back_buffer(&native).unwrap();
        println!(
            "native stencil samples={samples} left={:?} right={:?}",
            reference[16], reference[112]
        );
        assert_eq!(reference[16], [132, 81, 99, 255]);
        assert_eq!(reference[112], [42, 96, 237, 255]);
        let mut gpu = Renderer::with_samples(Driver::Hardware, 128, 64, samples).unwrap();
        gpu.set_occlusion(Occlusion::On);
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        common::stencil::volume(api.device(), mode);
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let t = api.totals();
        println!("volume {t:?} {:?}", api.last_error());
        assert_eq!(
            (
                t.frames,
                t.native_frames,
                t.accepted_draws,
                t.rejected_draws
            ),
            (1, 0, 5, 0)
        );
        let mut output = finish_offscreen(&api);
        let actual = output.pixels().unwrap();
        let diff = actual
            .iter()
            .zip(&reference)
            .filter(|(p, q)| p != q)
            .count();
        println!(
            "stencil samples={samples} pixels={} differences={diff} left={:?} right={:?}",
            actual.len(),
            actual[16],
            actual[112]
        );
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_programs_replay_constants_and_restore_native_shader() {
    use std::ptr::null;
    let window = hidden_window();
    let native = common::device9(window.0).unwrap();
    let effect = common::effects::Effect::new(&native, 3);
    let code = common::effects::compile(
        "sampler2D image:register(s2); float4 main(float2 uv:TEXCOORD0):COLOR0 {return tex2D(image,uv);}",
        windows::core::s!("ps_2_0"),
    );
    let unsupported = unsafe { native.CreatePixelShader(code.as_ptr()).unwrap() };
    let paint = |d: &IDirect3DDevice9| {
        effect.draw(d, true);
        let overlay = screen_vertices();
        unsafe {
            d.BeginScene().unwrap();
            d.SetFVF(SCREEN).unwrap();
            d.SetPixelShader(&unsupported).unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, overlay.as_ptr().cast(), 28)
                .unwrap();
            d.EndScene().unwrap();
            assert_eq!(d.GetPixelShader().unwrap(), unsupported);
            d.SetPixelShader(None).unwrap();
        }
        read_back_buffer(d).unwrap()
    };
    let reference = paint(&native);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let replayed = paint(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = api.totals();
    assert_eq!(
        (t.native_frames, t.rejected_draws, t.replayed_draws),
        (1, 1, 9)
    );
    assert_eq!(
        reference
            .iter()
            .zip(replayed)
            .filter(|(p, q)| **p != *q)
            .count(),
        0
    );
    api.close().unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_programs_recreated_after_reset() {
    use std::{
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use windows::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut params = D3DPRESENT_PARAMETERS::default();
    unsafe {
        native
            .GetSwapChain(0)
            .unwrap()
            .GetPresentParameters(&mut params)
            .unwrap();
    }
    let screen = [[-0.5f32, -0.5], [127.5, -0.5], [127.5, 63.5], [-0.5, 63.5]].map(|[x, y]| {
        [
            x.to_bits(),
            y.to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            u32::MAX,
            0,
            0,
        ]
    });
    let paint = |d: &IDirect3DDevice9| {
        begin_native(d);
        unsafe {
            d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
            for i in 0..32 {
                // ps_2_0: def c0, red, 0.25, 0.5, 1 followed by mov oC0, c0.
                let code = [
                    0xffff0200,
                    0x05000051,
                    0xa00f0000,
                    ((i + 1) as f32 / 32.).to_bits(),
                    0.25f32.to_bits(),
                    0.5f32.to_bits(),
                    1f32.to_bits(),
                    0x02000001,
                    0x800f0800,
                    0xa0e40000,
                    0xffff,
                ];
                let shader = d.CreatePixelShader(code.as_ptr()).unwrap();
                d.SetPixelShader(&shader).unwrap();
                d.SetScissorRect(&RECT {
                    left: i * 4,
                    top: 0,
                    right: (i + 1) * 4,
                    bottom: 64,
                })
                .unwrap();
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, screen.as_ptr().cast(), 28)
                    .unwrap();
            }
            d.SetPixelShader(None).unwrap();
            d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
            d.EndScene().unwrap();
        }
    };
    paint(&native);
    let reference = read_back_buffer(&native).unwrap();
    assert!(
        reference[..128]
            .chunks_exact(4)
            .map(|p| p[0][0])
            .is_sorted_by(|r, s| r < s)
    );
    let api = device9::Adapter::windowed(&native, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    for (frame, uploads) in [(1, 33), (2, 33), (3, 34)] {
        if frame == 3 {
            unsafe { d.Reset(&mut params).unwrap() }
        }
        paint(d);
        let start = Instant::now();
        unsafe { d.Present(null(), null(), host.0, null()).unwrap() }
        let micros = start.elapsed().as_micros();
        let t = api.totals();
        println!(
            "shader bank frame={frame} present_us={micros} uploads={} helpers={} mask={:x} peak={} {:?}",
            t.uploads,
            t.helper_uploads,
            t.upload_mask,
            t.upload_peak,
            api.last_error()
        );
        assert_eq!(
            (t.frames, t.accepted_draws, t.native_frames, t.uploads),
            (frame, frame * 32, 0, uploads)
        );
    }
    api.close().unwrap();
    let start = Instant::now();
    let mut gpu = loop {
        if let Some((gpu, progress)) = api.finish().unwrap() {
            assert_eq!(progress.completed, 3);
            break gpu;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        unsafe {
            PeekMessageW(&mut MSG::default(), null_mut(), 0, 0, PM_NOREMOVE);
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let pixels = gpu.pixels().unwrap();
    assert_eq!(pixels.len(), reference.len());
    assert_eq!(
        pixels
            .iter()
            .zip(reference)
            .filter(|(p, q)| **p != *q)
            .count(),
        0
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_programs_share_stages() {
    use std::{ptr::null, time::Instant};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::effects::combinations(&native, false);
    let first = read_back_buffer(&native).unwrap();
    common::effects::combinations(&native, true);
    let reference = read_back_buffer(&native).unwrap();
    assert_eq!(
        first.iter().collect::<std::collections::HashSet<_>>().len(),
        64
    );
    assert!(first.iter().rev().eq(reference.iter()));
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let adapter = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let device = adapter.device();
    for frame in 1..=2 {
        common::effects::combinations(device, frame == 2);
        let start = Instant::now();
        unsafe {
            device
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let us = start.elapsed().as_micros();
        let t = adapter.totals();
        println!(
            "stage grid frame={frame} present_us={us} {t:?} {:?}",
            adapter.last_error()
        );
        assert_eq!(
            (t.frames, t.accepted_draws, t.native_frames),
            (frame, frame * 64, 0)
        );
        // Eight vertex shaders, eight pixel shaders, one shared quad.
        assert_eq!(t.uploads, 17);
    }
    let mut gpu = finish_offscreen(&adapter);
    let actual = gpu.pixels().unwrap();
    let differences = actual
        .iter()
        .zip(&reference)
        .filter(|(p, q)| p != q)
        .count();
    println!(
        "stage grid pixels={} differences={differences}",
        actual.len()
    );
    assert_eq!((actual.len(), differences), (8192, 0));
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_programs() {
    use std::ptr::null;
    for version in [34, 103, 33, 101, 102, 1, 11, 12, 13, 14, 0, 2, 3] {
        let host = hidden_window();
        let d = common::device9(host.0).unwrap();
        let effect = common::effects::Effect::new(&d, version);
        effect.draw(&d, false);
        let reference = read_back_buffer(&d).unwrap();
        effect.draw(&d, true);
        let reversed = read_back_buffer(&d).unwrap();
        assert_ne!(reference[34 * 128 + 7], reversed[34 * 128 + 7]);
        if version == 34 {
            for tile in 0usize..8 {
                let [_, g, b, _] = reversed[8 + tile * 16];
                assert!(g.abs_diff((165. - (7 - tile) as f32 * 255. / 16.).round() as u8) <= 1);
                assert!(b.abs_diff((tile.min(4) as f32 * 255. / 8.).round() as u8) <= 1);
            }
        }
        if version == 103 {
            // Swapping the UV axes makes the second texture's row change
            // four times as fast across a tile as its column does vertically.
            assert_eq!(reference[12][1], 156);
            assert_eq!(reference[48 * 128][1], 48);
        }
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&d, gpu, Executor::new(7).unwrap().into()).unwrap();
        let dev = api.device();
        let present = || unsafe {
            dev.Present(null(), null(), HWND::default(), null())
                .unwrap()
        };
        effect.draw(dev, false);
        present();
        let first = api.totals();
        println!("program {version} {first:?} {:?}", api.last_error());
        assert_eq!((first.frames, first.accepted_draws), (1, 9));
        effect.draw(dev, true);
        present();
        assert_eq!(
            (api.totals().frames, api.totals().uploads),
            (2, first.uploads)
        );
        let mut renderer = finish_offscreen(&api);
        let pixels = renderer.pixels().unwrap();
        let differences = pixels.iter().zip(&reversed).filter(|(p, q)| p != q).count();
        let max = pixels
            .iter()
            .flatten()
            .zip(reversed.iter().flatten())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap();
        println!(
            "program {version} pixels={} differences={differences} max={max} first={:?} ref={:?}",
            pixels.len(),
            pixels[0],
            reversed[0]
        );
        assert_eq!(pixels[32 * 128 + 64], [18, 188, 250, 255]);
        assert!(max <= 1);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_buffers_and_texture() {
    use std::ptr::null;
    let host = hidden_window();
    let device = common::device9(host.0).unwrap();
    buffered_scene(&device, 0);
    let reference = read_back_buffer(&device).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let proxy = device9::Adapter::new(&device, gpu, Executor::new(7).unwrap().into()).unwrap();
    buffered_scene(proxy.device(), 0);
    unsafe {
        proxy
            .device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let totals = proxy.totals();
    println!("buffers {totals:?} {:?}", proxy.last_error());
    assert_eq!((totals.frames, totals.accepted_draws), (1, 2));
    let actual = finish_offscreen(&proxy).pixels().unwrap();
    let count = reference.iter().filter(|p| p[..3] != [0; 3]).count();
    let max = actual
        .iter()
        .flatten()
        .zip(reference.iter().flatten())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap();
    let diff = actual
        .iter()
        .zip(&reference)
        .filter(|(p, q)| p != q)
        .count();
    println!("buffered colored={count} differences={diff} max={max}");
    assert_eq!(count, 3840);
    assert!(max <= 1);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_write_only_external_stays_native() {
    let host = hidden_window();
    let device = common::device9(host.0).unwrap();
    buffered_scene(&device, D3DUSAGE_WRITEONLY as u32);
    let reference = read_back_buffer(&device).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let proxy = device9::Adapter::new(&device, gpu, Executor::new(2).unwrap().into()).unwrap();
    buffered_with(&device, proxy.device(), D3DUSAGE_WRITEONLY as u32);
    let actual = read_back_buffer(proxy.device()).unwrap();
    assert_eq!(proxy.totals().rejected_draws, 1);
    assert_eq!(proxy.totals().accepted_draws, 0);
    assert_eq!(actual, reference);
    proxy.close().unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_write_only_staged() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    buffered_scene(&native, D3DUSAGE_WRITEONLY as u32);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let adapter = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = adapter.device();
    buffered_scene(d, D3DUSAGE_WRITEONLY as u32);
    unsafe {
        d.Present(
            std::ptr::null(),
            std::ptr::null(),
            HWND::default(),
            std::ptr::null(),
        )
        .unwrap();
    }
    let t = adapter.totals();
    assert_eq!(
        (t.accepted_draws, t.rejected_draws, t.frames),
        (2, 0, 1),
        "{:?}",
        adapter.last_error()
    );
    let actual = finish_offscreen(&adapter).pixels().unwrap();
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "staged commands={} pixels={} diff={diff}",
        t.accepted_draws,
        actual.len()
    );
    assert_eq!(diff, 0);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_alternating_window() {
    use std::{
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
    let host = hidden_window();
    let points = screen_vertices();
    let expected = reference_image(host.0, &points).unwrap();
    let native = common::device9(host.0).unwrap();
    let adapter = device9::Adapter::windowed(&native, Executor::new(7).unwrap().into()).unwrap();
    let d = adapter.device();
    let show = |window| unsafe { d.Present(null(), null(), window, null()).unwrap() };
    for window in [host.0, HWND::default(), host.0] {
        begin_native(d);
        unsafe {
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                .unwrap();
            d.EndScene().unwrap();
        }
        show(window);
        let pixels = mix_native(d);
        assert_eq!(pixels[32 * 128 + 90], [90, 50, 129, 255]);
        show(window);
        let progress = adapter.progress().unwrap();
        assert_eq!(progress.submitted, progress.rendered);
        unsafe { d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap() };
    }
    let stats = adapter.totals();
    println!("alternating {stats:?}");
    assert_eq!(
        (stats.frames, stats.native_frames, stats.replayed_draws),
        (3, 3, 3)
    );
    let alternate = hidden_window();
    begin_native(d);
    unsafe {
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
            .unwrap();
        d.EndScene().unwrap();
    }
    show(alternate.0);
    let routed = adapter.totals();
    assert_eq!(
        (routed.frames, routed.native_frames, routed.replayed_draws),
        (3, 4, 4)
    );
    adapter.close().unwrap();
    let start = Instant::now();
    loop {
        if let Some((mut gpu, progress)) = adapter.finish().unwrap() {
            assert_eq!(progress.rendered, 3);
            assert_eq!(gpu.pixels().unwrap(), expected);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        unsafe {
            PeekMessageW(&mut MSG::default(), null_mut(), 0, 0, PM_NOREMOVE);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_split_clears_require_complete_colour() {
    use std::ptr::{null, null_mut};
    let host = hidden_window();
    let points = screen_vertices();
    let pool = std::sync::Arc::new(Executor::new(2).unwrap());
    for (width, between) in [(128, false), (0, false), (96, false), (128, true)] {
        let native = common::device9(host.0).unwrap();
        let draw = |d: &IDirect3DDevice9| unsafe {
            let mut depth = None;
            d.CreateDepthStencilSurface(
                128,
                64,
                D3DFMT_D24S8,
                D3DMULTISAMPLE_NONE,
                0,
                true,
                &mut depth,
                null_mut(),
            )
            .unwrap();
            begin_native(d);
            // The target change separates the setup clear from the new scene.
            d.SetDepthStencilSurface(depth.as_ref().unwrap()).unwrap();
            d.Clear(0, null(), D3DCLEAR_ZBUFFER as u32, 0xffffffff, 1., 0)
                .unwrap();
            if width > 0 {
                let area = D3DRECT {
                    x1: 0,
                    y1: 0,
                    x2: width,
                    y2: 64,
                };
                d.Clear(1, &area, D3DCLEAR_TARGET as u32, 0xff214378, 0., 0)
                    .unwrap();
            }
            d.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
            d.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
            let fan = || {
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                    .unwrap()
            };
            fan();
            if between {
                d.Clear(0, null(), D3DCLEAR_ZBUFFER as u32, 0, 1., 0)
                    .unwrap();
                fan();
            }
            d.EndScene().unwrap();
        };
        draw(&native);
        let expected = read_back_buffer(&native).unwrap();
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, pool.clone()).unwrap();
        let d = api.device();
        draw(d);
        let translated = width == 128;
        assert_eq!(api.totals().replayed_draws, 0);
        if !translated {
            assert!(read_back_buffer(&native).unwrap() == expected);
        }
        unsafe {
            d.Present(null(), null(), HWND::default(), null()).unwrap();
        }
        let t = api.totals();
        println!(
            "D3D9 depth first width={width} mid_clear={between} frames={} replayed={}",
            t.frames, t.replayed_draws
        );
        assert_eq!(
            (t.frames, t.native_frames),
            (u64::from(translated), u64::from(!translated)),
            "{:?}",
            api.last_error()
        );
        if translated {
            assert_eq!(t.accepted_draws, 1 + u64::from(between));
            assert!(finish_offscreen(&api).pixels().unwrap() == expected);
        } else {
            api.close().unwrap();
        }
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_parallel_upload_and_reuse() {
    use std::ptr::null;
    let host = hidden_window();
    let device = common::device9(host.0).unwrap();
    common::tile_grid(&device, true, 0, true);
    let expected = read_back_buffer(&device).unwrap();
    assert_eq!(expected[36 * 128 + 12], [36, 57, 96, 255]);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let adapter = device9::Adapter::new(&device, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = adapter.device();
    for (change, count) in [(false, 512), (false, 512), (true, 513)] {
        common::tile_grid(d, change, 0, true);
        unsafe {
            d.Present(null(), null(), HWND::default(), null()).unwrap();
        }
        let stats = adapter.totals();
        assert_eq!(stats.uploads, count);
        assert_eq!(stats.native_frames, 0);
    }
    let stats = adapter.totals();
    println!("tile draws {stats:?}");
    assert_eq!(stats.accepted_draws, 1536);
    adapter.close().unwrap();
    let start = std::time::Instant::now();
    loop {
        if let Some((mut gpu, progress)) = adapter.finish().unwrap() {
            assert_eq!(progress.completed, 3);
            assert_eq!(progress.replaced + progress.rendered, 3);
            let actual = gpu.pixels().unwrap();
            assert_eq!(
                actual.iter().zip(&expected).filter(|(p, q)| p != q).count(),
                0
            );
            break;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(8));
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn secondary_coordinates_survive_instance_compaction() {
    let mut gpu = Renderer::new(Driver::Warp, 128, 64).unwrap();
    let pool = Executor::new(3).unwrap();
    let assets = gpu.assets();
    let records = [[-1f32, 1f32], [1., 1.], [1., -1.], [-1., -1.]]
        .map(|[x, y]| [x, y, 0., 0.25, 0.5, 0.75, 0.5]);
    let bytes: Vec<_> = records
        .iter()
        .flatten()
        .flat_map(|x| x.to_le_bytes())
        .collect();
    let mut stream = d3d9::Stream {
        fvf: D3DFVF_XYZ | D3DFVF_TEX2,
        stride: 28,
        vertices: &bytes,
        indices: d3d9::Indices::Sequential,
        primitive: D3DPT_TRIANGLEFAN,
        extent: [128, 64],
        palette: &[],
    };
    let (mesh, _) = stream.upload(&assets, &pool).unwrap();
    stream.stride = 20;
    assert!(stream.upload(&assets, &pool).is_err());
    stream.stride = 28;
    stream.fvf = D3DFVF_XYZ | D3DFVF_TEX3;
    assert!(stream.upload(&assets, &pool).is_err());
    let tex = assets
        .texture(2, 1, &[[175, 0, 0, 255], [0, 183, 0, 255]])
        .unwrap();
    let mut wall = sample(&quad(&assets), 0.25, [0, 0, 255, 255], Blend::Opaque);
    wall.world[0][0] = 0.5;
    wall.world[3][0] = -0.5;
    let mut frame = Frame {
        draws: vec![wall],
        ..Default::default()
    };
    for i in 0..192 {
        let mut d = sample(&mesh, 0.75, [255; 4], Blend::Opaque);
        d.world[0][0] = 0.08;
        d.world[1][1] = 0.15;
        d.world[3][0] = [-0.75, 0.25, 0.75][i % 3];
        d.detail = Some(TextureLayer {
            texture: Some(tex.clone()),
            uv1: i % 3 == 2,
            ..Default::default()
        });
        frame.draws.push(d);
    }
    gpu.set_occlusion(Occlusion::On);
    let stats = gpu.draw(&frame, &pool).unwrap();
    assert_eq!((stats.draws, stats.occlusion_tests), (2, 192));
    assert_eq!(gpu.occlusion_counts().unwrap().unwrap().visible, 128);
    let image = gpu.pixels().unwrap();
    assert_eq!(image[32 * 128 + 16], [0, 0, 255, 255]);
    assert_eq!(image[32 * 128 + 80], [175, 0, 0, 255]);
    assert_eq!(image[32 * 128 + 112], [0, 183, 0, 255]);
    gpu.set_occlusion(Occlusion::Off);
    gpu.draw(&frame, &pool).unwrap();
    assert!(image == gpu.pixels().unwrap());
    assert!(TextureTransform::new([[0.; 3]; 3]).is_err());
    assert!(TextureTransform::new([[f32::NAN; 3]; 3]).is_err());
    let reflect = TextureTransform::new([[-1., 0., 0.], [0., 1., 0.], [1., 0., 1.]]).unwrap();
    let project = TextureTransform::new([[1., 0., 0.], [0., 3., 0.], [0., 0., 3.]]).unwrap();
    for (i, d) in frame.draws[1..].iter_mut().enumerate() {
        d.detail.as_mut().unwrap().uv_transform = [None, Some(reflect), Some(project)][i % 3];
    }
    gpu.set_occlusion(Occlusion::On);
    let stats = gpu.draw(&frame, &pool).unwrap();
    assert_eq!((stats.draws, stats.occlusion_tests), (2, 192));
    assert_eq!(gpu.occlusion_counts().unwrap().unwrap().visible, 128);
    let changed = gpu.pixels().unwrap();
    assert_eq!(changed[32 * 128 + 16], [0, 0, 255, 255]);
    assert_eq!(changed[32 * 128 + 80], [0, 183, 0, 255]);
    assert_eq!(changed[32 * 128 + 112], [175, 0, 0, 255]);
    gpu.set_occlusion(Occlusion::Off);
    gpu.draw(&frame, &pool).unwrap();
    assert!(changed == gpu.pixels().unwrap());
    let other = Renderer::new(Driver::Warp, 16, 16).unwrap();
    frame.draws[1].detail.as_mut().unwrap().texture =
        Some(other.assets().texture(1, 1, &[[255; 4]]).unwrap());
    assert!(gpu.draw(&frame, &pool).is_err());
    frame.draws[1].detail = Some(TextureLayer {
        texture: Some(tex),
        uv1: true,
        ..Default::default()
    });
    frame.draws[1].mesh = quad(&assets);
    assert!(gpu.draw(&frame, &pool).is_err());
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_layered_materials_and_replay() {
    use std::ptr::null;
    let host = hidden_window();
    let pool = std::sync::Arc::new(Executor::new(7).unwrap());
    for replay in [false, true] {
        let native = common::device9(host.0).unwrap();
        common::layered_materials(&native);
        let reference = read_back_buffer(&native).unwrap();
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, pool.clone()).unwrap();
        let d = api.device();
        common::layered_materials(d);
        assert_eq!(api.totals().accepted_draws, 8, "{:?}", api.last_error());
        let actual = if replay {
            let input = unsafe { [d.GetTexture(0).unwrap(), d.GetTexture(1).unwrap()] };
            let pixels = read_back_buffer(d).unwrap();
            assert_eq!(api.totals().replayed_draws, 8);
            assert_eq!(input, unsafe {
                [d.GetTexture(0).unwrap(), d.GetTexture(1).unwrap()]
            });
            api.close().unwrap();
            pixels
        } else {
            unsafe {
                d.Present(null(), null(), HWND::default(), null()).unwrap();
            }
            let count = api.totals();
            assert_eq!(
                (count.frames, count.uploads, count.native_frames),
                (1, 4, 0),
                "{:?}",
                api.last_error()
            );
            finish_offscreen(&api).pixels().unwrap()
        };
        let mut errors = [0; 8];
        for (i, (a, b)) in actual.iter().zip(&reference).enumerate() {
            let strip = (i % 128) / 16;
            let max = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
            errors[strip] = errors[strip].max(max);
            if max > 0 && i % 128 % 16 == 8 && i / 128 == 10 {
                println!("strip={strip} actual={a:?} expected={b:?}");
            }
        }
        println!(
            "dual D3D9 replay={replay} pixels={} errors={errors:?}",
            actual.len()
        );
        assert_eq!(errors, [0; 8]);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_texture_matrices() {
    let host = hidden_window();
    let pool = std::sync::Arc::new(Executor::new(7).unwrap());
    for (screen, replay) in [(false, false), (true, false), (false, true), (true, true)] {
        let native = common::device9(host.0).unwrap();
        common::texture_matrices(&native, screen);
        let reference = read_back_buffer(&native).unwrap();
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, pool.clone()).unwrap();
        let d = api.device();
        common::texture_matrices(d, screen);
        assert_eq!(api.totals().accepted_draws, 8, "{:?}", api.last_error());
        let actual = if replay {
            let pixels = read_back_buffer(d).unwrap();
            assert_eq!(api.totals().replayed_draws, 8);
            api.close().unwrap();
            pixels
        } else {
            unsafe {
                d.Present(
                    std::ptr::null(),
                    std::ptr::null(),
                    HWND::default(),
                    std::ptr::null(),
                )
                .unwrap();
            }
            let t = api.totals();
            assert_eq!(
                (t.frames, t.uploads, t.native_frames),
                (1, 3, 0),
                "{:?}",
                api.last_error()
            );
            finish_offscreen(&api).pixels().unwrap()
        };
        assert_eq!(actual.len(), 8192);
        assert_eq!(reference.len(), 8192);
        let mut errors = [0; 8];
        for (i, (a, b)) in actual.iter().zip(&reference).enumerate() {
            if a != b {
                let strip = (i % 128) / 16;
                if errors[strip] == 0 {
                    println!("strip={strip} i={i} actual={a:?} reference={b:?}");
                }
                errors[strip] += 1;
            }
        }
        println!(
            "D3D9 texture transform screen={screen} replay={replay} pixels={} errors={errors:?}",
            actual.len()
        );
        assert_eq!(errors, [0; 8]);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_alpha_masks() {
    let host = hidden_window();
    let pool = std::sync::Arc::new(Executor::new(7).unwrap());
    for (mixed, replay) in [(false, false), (true, false), (true, true)] {
        let native = common::device9(host.0).unwrap();
        common::alpha_masks(&native, mixed);
        let reference = read_back_buffer(&native).unwrap();
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, pool.clone()).unwrap();
        let d = api.device();
        common::alpha_masks(d, mixed);
        assert_eq!(api.totals().accepted_draws, 32, "{:?}", api.last_error());
        let actual = if replay {
            let pixels = read_back_buffer(d).unwrap();
            assert_eq!(api.totals().replayed_draws, 32);
            api.close().unwrap();
            pixels
        } else {
            unsafe {
                d.Present(
                    std::ptr::null(),
                    std::ptr::null(),
                    HWND::default(),
                    std::ptr::null(),
                )
                .unwrap();
            }
            let t = api.totals();
            assert_eq!(
                (t.frames, t.uploads, t.native_frames),
                (1, 2, 0),
                "{:?}",
                api.last_error()
            );
            finish_offscreen(&api).pixels().unwrap()
        };
        assert_eq!(actual.len(), 8192);
        assert_eq!(reference.len(), 8192);
        let mut errors = [0; 8];
        let mut visible = [0; 8];
        for (i, (a, b)) in actual.iter().zip(&reference).enumerate() {
            let op = i / 1024;
            visible[op] += usize::from(b[0] != 0);
            if a != b {
                if errors[op] == 0 {
                    println!("op={op} x={} actual={a:?} reference={b:?}", i % 128);
                }
                errors[op] += 1;
            }
        }
        println!(
            "D3D9 alpha tests mixed={mixed} replay={replay} pixels={} visible={visible:?} errors={errors:?}",
            actual.len()
        );
        for op in 0..4 {
            assert_eq!(visible[op] + visible[7 - op], 1024);
        }
        assert_eq!(visible[0], 0);
        assert!(visible[2] > 0);
        assert_eq!(errors, [0; 8]);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_alpha_ramp() {
    use std::ptr::{null, null_mut};
    let host = common::hidden_window_size(256, 256);
    let native = common::device9_mode(host.0, [256, 256], D3DMULTISAMPLE_NONE).unwrap();
    let fan = [[0f32, 0f32], [256., 0.], [256., 256.], [0., 256.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            (x / 256.).to_bits(),
            0.5f32.to_bits(),
            (y / 256.).to_bits(),
            0.5f32.to_bits(),
        ]
    });
    // Sample all pairs of eight-bit alpha values. The one matching alpha
    // reference records its value in red and the output alpha in the same pixel.
    let draw = |d: &IDirect3DDevice9| unsafe {
        let mut slot = None;
        d.CreateTexture(
            256,
            1,
            1,
            0,
            D3DFMT_A8R8G8B8,
            D3DPOOL_MANAGED,
            &mut slot,
            null_mut(),
        )
        .unwrap();
        let image = slot.unwrap();
        let mut map = D3DLOCKED_RECT::default();
        image.LockRect(0, &mut map, null(), 0).unwrap();
        assert!(!map.pBits.is_null() && map.Pitch >= 1024);
        for i in 0..256usize {
            map.pBits
                .cast::<u32>()
                .add(i)
                .write_unaligned((i as u32) << 24);
        }
        image.UnlockRect(0).unwrap();
        begin_native(d);
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_TEX2).unwrap();
        d.SetTexture(0, &image).unwrap();
        d.SetTexture(1, &image).unwrap();
        d.SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_TFACTOR)
            .unwrap();
        d.SetTextureStageState(0, D3DTSS_ALPHAARG1, D3DTA_TEXTURE)
            .unwrap();
        for (state, value) in [
            (D3DTSS_COLOROP, D3DTOP_SELECTARG1.0 as u32),
            (D3DTSS_COLORARG1, D3DTA_CURRENT),
            (D3DTSS_ALPHAOP, D3DTOP_MODULATE.0 as u32),
            (D3DTSS_ALPHAARG1, D3DTA_TEXTURE),
            (D3DTSS_ALPHAARG2, D3DTA_CURRENT),
        ] {
            d.SetTextureStageState(1, state, value).unwrap();
        }
        d.SetRenderState(D3DRS_ALPHATESTENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ALPHAFUNC, D3DCMP_EQUAL.0 as u32)
            .unwrap();
        for value in 0..256u32 {
            d.SetRenderState(D3DRS_TEXTUREFACTOR, 0xff00ff33 | value << 16)
                .unwrap();
            d.SetRenderState(D3DRS_ALPHAREF, value).unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, fan.as_ptr().cast(), 32)
                .unwrap();
        }
        d.EndScene().unwrap();
    };
    draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 256, 256).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    draw(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = api.totals();
    assert_eq!(
        (t.frames, t.accepted_draws, t.uploads),
        (1, 256, 2),
        "{:?}",
        api.last_error()
    );
    let output = finish_offscreen(&api).pixels().unwrap();
    assert_eq!(expected.len(), 65536);
    assert_eq!(output.len(), expected.len());
    assert!(expected.iter().all(|pixel| pixel[1] == 255));
    let mismatches = output.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!("alpha matrix pixels={} errors={mismatches}", expected.len());
    assert_eq!(mismatches, 0);
}

#[test]
fn warp_alpha_comparison_preserves_continuous_cutoff() {
    use AlphaComparison::*;
    let mut gpu = Renderer::new(Driver::Warp, 8, 2).unwrap();
    let pool = Executor::new(0).unwrap();
    let assets = gpu.assets();
    let mut draw = Draw::new(quad(&assets));
    draw.texture = Some(assets.texture(1, 1, &[[255, 0, 0, 1]]).unwrap());
    draw.tint[3] = 128;
    draw.alpha_test = 1;
    let mut frame = Frame {
        draws: vec![draw],
        ..Default::default()
    };
    gpu.draw(&frame, &pool).unwrap();
    assert_eq!(gpu.pixels().unwrap()[0][0], 0);
    for (column, mode) in [
        Never,
        Less,
        Equal,
        LessEqual,
        Greater,
        NotEqual,
        GreaterEqual,
        Always,
    ]
    .into_iter()
    .enumerate()
    {
        let mut d = frame.draws[0].clone();
        d.alpha_comparison = Some(mode);
        d.raster.scissor = Some([column as u32, 0, column as u32 + 1, 2]);
        frame.draws.push(d);
    }
    gpu.draw(&frame, &pool).unwrap();
    let output = gpu.pixels().unwrap();
    for (column, red) in [0, 0, 255, 255, 0, 0, 255, 255].into_iter().enumerate() {
        assert_eq!(output[column][0], red);
    }
}

fn check_late_camera(driver: Driver) {
    let mut gpu = Renderer::new(driver, 320, 160).unwrap();
    let pool = Executor::new(7).unwrap();
    let mesh = quad(&gpu.assets());
    let p = [
        [0.5, 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 1.],
        [0., 0., -0.1, 0.],
    ];
    let mut subject = sample(&mesh, 2., [255, 0, 0, 255], Blend::Opaque);
    subject.world[0][0] = 0.25;
    subject.world[1][1] = 0.25;
    let world = subject.world;
    subject.world = compose(&world, &p);
    let mut overlay = sample(&mesh, 0.99, [0, 217, 101, 255], Blend::Overlay);
    overlay.world[0][0] = 0.03;
    overlay.world[1][1] = 0.08;
    overlay.world[3][0] = 0.6;
    let mut frame = Frame {
        draws: vec![subject; 1024],
        ..Default::default()
    };
    frame.draws.push(overlay);
    let mouse = camera::Mouse::new(1000).unwrap();
    gpu.draw(&frame, &pool).unwrap();
    let original = gpu.pixels().unwrap();
    let stamp = mouse.sample().unwrap();
    for _ in 0..10 {
        mouse.relative(2, 1);
    }
    let stats = gpu
        .draw_with_camera(&frame, &pool, Some(&p), Some(&stamp))
        .unwrap();
    assert!(stats.late_camera);
    let actual = gpu.pixels().unwrap();
    let hud = [0, 217, 101, 255];
    let hud_count = original.iter().filter(|v| **v == hud).count();
    let changed = actual.iter().zip(&original).filter(|(a, b)| a != b).count();
    assert!(hud_count > 0 && changed > 0);
    assert!(
        original
            .iter()
            .zip(&actual)
            .all(|(a, b)| (*a == hud) == (*b == hud))
    );
    let (sy, cy) = (-0.020f32).sin_cos();
    let (sp, cp) = (-0.010f32).sin_cos();
    let yaw = [
        [cy, 0., -sy, 0.],
        [0., 1., 0., 0.],
        [sy, 0., cy, 0.],
        [0., 0., 0., 1.],
    ];
    let pitch = [
        [1., 0., 0., 0.],
        [0., cp, sp, 0.],
        [0., -sp, cp, 0.],
        [0., 0., 0., 1.],
    ];
    let adjusted = compose(&compose(&compose(&world, &yaw), &pitch), &p);
    let mut reference = frame.clone();
    for item in &mut reference.draws[..1024] {
        item.world = adjusted;
    }
    gpu.draw(&reference, &pool).unwrap();
    assert!(gpu.pixels().unwrap() == actual);
    mouse.reset();
    let cancelled = gpu
        .draw_with_camera(&frame, &pool, Some(&p), Some(&stamp))
        .unwrap();
    assert!(!cancelled.late_camera);
    assert!(gpu.pixels().unwrap() == original);
    println!(
        "late camera {driver:?} changed={changed} hud={hud_count} pixels={} peak={}",
        actual.len(),
        stats.preparation.peak
    );

    use std::time::{Duration, Instant};
    frame.draws.drain(1..1024);
    let mouse = camera::Mouse::with_refresh(1000, 360).unwrap();
    let worker = RenderWorker::spawn(gpu, pool.into()).unwrap();
    let wait = |draws, updates| {
        let start = Instant::now();
        loop {
            let progress = worker.progress();
            if progress.rendered == draws && progress.camera_redraws == updates {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(2), "{progress:?}");
            std::thread::yield_now();
        }
    };
    worker.submit(frame.clone()).unwrap();
    wait(1, 0);
    worker
        .submit_with_camera(frame, Some(p), mouse.sample())
        .unwrap();
    wait(2, 0);
    mouse.relative(20, 10);
    wait(2, 1);
    mouse.relative(-20, -10);
    wait(2, 2);
    mouse.relative(20, 10);
    wait(2, 3);
    std::thread::sleep(Duration::from_millis(40));
    mouse.relative(20, 10);
    std::thread::sleep(Duration::from_millis(8));
    worker.close();
    let (mut output, progress) = worker.join().unwrap();
    assert_eq!(
        (
            progress.submitted,
            progress.completed,
            progress.rendered,
            progress.replaced
        ),
        (2, 2, 2, 0)
    );
    assert_eq!((progress.camera_redraws, progress.late_frames), (3, 2));
    let pixels = output.pixels().unwrap();
    let diff = pixels.iter().zip(&actual).filter(|(p, q)| p != q).count();
    println!(
        "redraw {driver:?} submissions={} updates={} pixels={} diff={diff}",
        progress.submitted,
        progress.camera_redraws,
        pixels.len()
    );
    assert_eq!(pixels.len(), actual.len());
    assert_eq!(diff, 0);
}

#[test]
fn camera_updates_world_without_moving_overlay() {
    check_late_camera(Driver::Warp);
}

#[test]
#[ignore = "requires hardware D3D11"]
fn hardware_late_camera() {
    check_late_camera(Driver::Hardware);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_camera_redraw_stops_at_native_present() {
    use std::{
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let api = device9::Adapter::windowed(&native, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    let mouse = camera::Mouse::with_refresh(1000, 360).unwrap();
    let pump = || {
        unsafe {
            PeekMessageW(&mut MSG::default(), null_mut(), 0, 0, PM_NOREMOVE);
        }
        std::thread::sleep(Duration::from_micros(100));
    };
    let wait = |frames, updates| {
        let start = Instant::now();
        loop {
            let progress = api.progress().unwrap();
            if progress.rendered == frames && progress.camera_redraws == updates {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(2), "{progress:?}");
            pump();
        }
    };
    let present = || unsafe { d.Present(null(), null(), host.0, null()).unwrap() };
    common::horizon_scene(d, false, false);
    present();
    wait(1, 0);
    api.track_mouse(Some(mouse.clone())).unwrap();
    common::horizon_scene(d, false, false);
    present();
    wait(2, 0);
    mouse.relative(20, 10);
    wait(2, 1);
    present();
    mouse.relative(-20, -10);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(12) {
        pump();
    }
    assert_eq!(api.progress().unwrap().camera_redraws, 1);
    common::horizon_scene(d, true, false);
    present();
    wait(3, 1);
    mouse.relative(-12, 10);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(12) {
        pump();
    }
    assert_eq!(api.progress().unwrap().camera_redraws, 1);
    common::horizon_scene(d, false, false);
    present();
    wait(4, 1);
    mouse.relative(20, 10);
    wait(4, 2);
    assert_eq!((api.totals().frames, api.totals().native_frames), (4, 1));
    api.close().unwrap();
    let start = Instant::now();
    loop {
        if let Some((mut gpu, progress)) = api.finish().unwrap() {
            assert_eq!(progress.camera_redraws, 2);
            assert_eq!(progress.late_frames, 2);
            let pixels = gpu.pixels().unwrap();
            assert_eq!(pixels[10 * 128 + 65], [22, 192, 96, 255]);
            println!(
                "window redraws={} frames={} hud=ok",
                progress.camera_redraws, progress.rendered
            );
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        pump();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_motion_reaches_target_and_stops_on_native_present() {
    use std::{
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use windows_numerics::Matrix4x4;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let scene = |d: &IDirect3DDevice9, x| {
        let world = Matrix4x4 {
            M11: 1.,
            M22: 1.,
            M33: 1.,
            M44: 1.,
            M41: x,
            ..Default::default()
        };
        unsafe { d.SetTransform(D3DTRANSFORMSTATETYPE(256), &world).unwrap() }
        common::horizon_scene(d, false, false);
    };
    scene(&native, 1.);
    let reference = read_back_buffer(&native).unwrap();
    let api = device9::Adapter::windowed(&native, Executor::new(7).unwrap().into()).unwrap();
    assert!(api.set_motion_hz(10).is_err());
    let d = api.device();
    let pump = || {
        unsafe {
            PeekMessageW(&mut MSG::default(), null_mut(), 0, 0, PM_NOREMOVE);
        }
        std::thread::sleep(Duration::from_micros(100));
    };
    let wait = |ms| {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(ms) {
            pump();
        }
    };
    let present = || unsafe { d.Present(null(), null(), host.0, null()).unwrap() };
    let draw = |x| {
        scene(d, x);
        present();
        let start = Instant::now();
        loop {
            let p = api.progress().unwrap();
            if p.rendered == api.totals().frames {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(2), "{p:?}");
            pump();
        }
    };
    draw(-1.);
    api.set_motion_hz(360).unwrap();
    draw(-1.);
    wait(16);
    draw(1.);
    wait(55);
    let updates = api.progress().unwrap().motion_redraws;
    assert!(updates >= 2, "{:?}", api.progress().unwrap());
    wait(12);
    assert_eq!(api.progress().unwrap().motion_redraws, updates);

    draw(1.);
    wait(16);
    draw(-1.);
    present();
    let stopped = api.progress().unwrap().motion_redraws;
    wait(8);
    draw(1.);
    wait(48);
    assert_eq!(api.progress().unwrap().motion_redraws, stopped);
    assert_eq!((api.totals().frames, api.totals().native_frames), (6, 1));
    let mouse = camera::Mouse::with_refresh(500, 240).unwrap();
    api.track_mouse(Some(mouse.clone())).unwrap();
    draw(-1.);
    wait(20);
    draw(1.);
    mouse.relative(20, 0);
    let start = Instant::now();
    while api.progress().unwrap().camera_redraws == 0 {
        assert!(start.elapsed() < Duration::from_secs(2));
        pump();
    }
    mouse.relative(-20, 0);
    wait(55);
    assert!(api.progress().unwrap().motion_redraws > stopped);
    api.close().unwrap();
    let start = Instant::now();
    loop {
        if let Some((mut gpu, progress)) = api.finish().unwrap() {
            assert_eq!(progress.camera_redraws, 2);
            assert_eq!(progress.rendered, 8);
            let pixels = gpu.pixels().unwrap();
            assert_eq!(
                pixels
                    .iter()
                    .zip(&reference)
                    .filter(|(p, q)| p != q)
                    .count(),
                0
            );
            println!(
                "rigid window redraws={updates} native_stop={stopped} pixels={}",
                pixels.len()
            );
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        pump();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_horizon() {
    use std::ptr::null;
    let host = hidden_window();
    let pool = std::sync::Arc::new(Executor::new(7).unwrap());
    for (mixed, screen) in [(false, false), (true, false), (false, true)] {
        let native = common::device9(host.0).unwrap();
        common::horizon_scene(&native, mixed, screen);
        let reference = read_back_buffer(&native).unwrap();
        let mut gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        gpu.set_ambient_occlusion(80).unwrap();
        let api = device9::Adapter::new(&native, gpu, pool.clone()).unwrap();
        common::horizon_scene(api.device(), mixed, screen);
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let totals = api.totals();
        assert_eq!(
            (totals.frames, totals.accepted_draws),
            (1, 3),
            "{:?}",
            api.last_error()
        );
        let mut r = finish_offscreen(&api);
        let actual = r.pixels().unwrap();
        assert_eq!(reference[10 * 128 + 65], [22, 192, 96, 255]);
        let mut changed = 0;
        for (i, (a, b)) in actual.iter().zip(&reference).enumerate() {
            if a != b {
                let (x, y) = (i % 128, i / 128);
                assert!(
                    !mixed && !screen,
                    "mixed={mixed} screen={screen} x={x} y={y} {a:?} {b:?}"
                );
                assert!((64..83).contains(&x) && !(x < 74 && (5..20).contains(&y)));
                assert!(a[0] <= b[0] && a[1] <= b[1] && a[2] <= b[2] && a[3] == b[3]);
                changed += 1;
            }
        }
        assert_eq!(changed > 0, !mixed && !screen);
        println!(
            "D3D9 horizon mixed={mixed} screen_depth={screen} pixels={} shaded={changed}",
            actual.len()
        );
    }
}

fn check_horizon(driver: Driver, samples: u32) -> [u8; 4] {
    let mut r = Renderer::with_samples(driver, 192, 96, samples).unwrap();
    let pool = Executor::new(1).unwrap();
    let assets = r.assets();
    let mesh = quad(&assets);
    let p = [
        [0.5, 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 1.],
        [0., 0., -0.1, 0.],
    ];
    let surface = |left: f32, right: f32, z: f32| {
        let mut d = sample(&mesh, z, [160, 142, 106, 91], Blend::Opaque);
        d.world[0][0] = z * (right - left);
        d.world[1][1] = z;
        d.world[3][0] = z * (left + right);
        d.world = compose(&d.world, &p);
        d
    };
    let mut frame = Frame::default();
    frame.draws.push(surface(-1., 1., 3.));
    let render = |r: &mut Renderer, f: &Frame, m: Option<&Matrix>, applied| {
        let stats = r.draw_with_projection(f, &pool, m).unwrap();
        assert_eq!(stats.ambient_occlusion, applied);
        r.pixels().unwrap()
    };
    let flat = render(&mut r, &frame, Some(&p), false);
    assert_eq!(flat[48 * 192 + 96][3], 91);
    r.set_ambient_occlusion(80).unwrap();
    assert!(r.set_ambient_occlusion(101).is_err());
    assert!(flat == render(&mut r, &frame, Some(&p), true));
    frame.draws.push(surface(-1., 0., 2.5));
    let plain = render(&mut r, &frame, None, false);
    assert!(plain == render(&mut r, &frame, Some(&IDENTITY), false));
    let mut invalid = p;
    invalid[1][1] = f32::NAN;
    assert!(plain == render(&mut r, &frame, Some(&invalid), false));
    let result = render(&mut r, &frame, Some(&p), true);
    let index = 48 * 192 + 97;
    assert!(result[index][0] + 8 < plain[index][0]);
    assert!(result.iter().zip(&plain).enumerate().all(|(i, (a, b))| {
        a[3] == b[3]
            && if (96..125).contains(&(i % 192)) {
                a[0] <= b[0] && a[1] <= b[1] && a[2] <= b[2]
            } else {
                a == b
            }
    }));
    let mut hud = sample(&mesh, 0.99, [18, 211, 76, 201], Blend::Copy);
    hud.world[0][0] = 0.12;
    hud.world[1][1] = 0.25;
    hud.raster.scissor = Some([95, 37, 106, 60]);
    frame.draws.push(hud);
    let with_hud = render(&mut r, &frame, Some(&p), true);
    let expected_hud = render(&mut r, &frame, None, false);
    assert_ne!(expected_hud[index], plain[index]);
    assert_eq!(with_hud[index], expected_hud[index]);
    for y in 0..96 {
        for x in 0..192 {
            let at = y * 192 + x;
            let expected = if (95..106).contains(&x) && (37..60).contains(&y) {
                expected_hud[at]
            } else {
                result[at]
            };
            assert_eq!(with_hud[at], expected, "x={x} y={y}");
        }
    }
    r.set_ambient_occlusion(0).unwrap();
    assert!(render(&mut r, &frame, Some(&p), false) == expected_hud);
    println!(
        "horizon {driver:?} samples={samples} contact={:?} shaded={:?} hud={:?} pixels={}",
        plain[index],
        result[index],
        with_hud[index],
        result.len()
    );
    result[index]
}

#[test]
fn ambient_occlusion_preserves_foreground_alpha_and_hud() {
    check_horizon(Driver::Warp, 1);
}

#[test]
#[ignore = "requires hardware D3D11 and MSAA"]
fn hardware_horizon() {
    let expected = check_horizon(Driver::Hardware, 1);
    for samples in [2, 4] {
        let actual = check_horizon(Driver::Hardware, samples);
        assert!(
            actual
                .into_iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= 1)
        );
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_hierarchical_depth() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::depth_scene(&native);
    let expected = read_back_buffer(&native).unwrap();
    let count = expected.iter().filter(|p| p[0] == 0x36).count();
    assert!((128..512).contains(&count), "{count}");
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    common::depth_scene(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = api.totals();
    assert_eq!(
        (t.frames, t.accepted_draws, t.uploads),
        (1, 1025, 2),
        "{:?}",
        api.last_error()
    );
    let mut rendered = finish_offscreen(&api);
    let c = rendered.occlusion_counts().unwrap().unwrap();
    let actual = rendered.pixels().unwrap();
    let differences = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "D3D9 hierarchy {c:?} pixels={} differences={differences}",
        actual.len()
    );
    assert_eq!(
        c,
        OcclusionCounts {
            tested: 1024,
            visible: 128,
            indirect_draws: 1
        }
    );
    assert_eq!(differences, 0);
}

fn check_hierarchy(driver: Driver, samples: u32) {
    let mut r = Renderer::with_samples(driver, 257, 129, samples).unwrap();
    let pool = Executor::new(7).unwrap();
    let wall = quad(&r.assets());
    let objects = quad(&r.assets());
    let mut frame = Frame::default();
    let mut block = sample(&wall, 0.3, [80, 31, 42, 255], Blend::Opaque);
    block.world[0][0] = 0.5;
    block.world[3][0] = -0.5;
    frame.draws.push(block);
    for i in 0..195 {
        let color = [(i * 53) as u8, (i * 17) as u8, (i * 23) as u8, 93];
        let mut d = sample(
            &objects,
            if i % 3 == 2 { 0.25 } else { 0.75 },
            color,
            Blend::Alpha,
        );
        d.world[0][0] = 0.03;
        d.world[1][1] = 0.08;
        d.world[3][0] = if i % 3 == 1 { 0.75 } else { -0.75 };
        frame.draws.push(d);
    }
    for _ in 0..65 {
        let mut d = sample(&objects, 0.7, [5, 240, 83, 255], Blend::Opaque);
        d.world[0][0] = 0.05;
        d.world[1][1] = 0.06;
        d.world[3][0] = -0.5;
        frame.draws.push(d);
    }
    // A screen overlay must never be rejected against world depth.
    let mut hud = sample(&objects, 0.95, [71, 3, 200, 255], Blend::Copy);
    hud.world[3][0] = -0.82;
    hud.world[3][1] = -0.7;
    hud.world[0][0] = 0.08;
    hud.world[1][1] = 0.1;
    frame.draws.push(hud);
    for (x, z) in [(-0.25, 0.3), (-0.75, 0.), (0., 0.9), (-0.5, 0.98)] {
        let mut d = sample(&objects, z, [34, 101, 63, 255], Blend::Opaque);
        d.world[0][0] = 0.04;
        d.world[1][1] = 0.08;
        d.world[3][0] = x;
        d.world[3][1] = 0.5;
        frame.draws.push(d);
    }
    for (dims, move_wall, hidden) in [
        ([257, 129], false, 131),
        ([257, 129], true, 0),
        ([411, 223], false, 131),
    ] {
        if move_wall {
            frame.draws[0].alpha_test = 255;
            frame.draws[0].tint[3] = 0;
        } else {
            frame.draws[0].alpha_test = 0;
            frame.draws[0].tint[3] = 255;
        }
        r.resize(dims[0], dims[1]).unwrap();
        r.set_occlusion(Occlusion::Off);
        let baseline = r.draw(&frame, &pool).unwrap();
        assert_eq!(baseline.occlusion_tests, 0);
        let reference = r.pixels().unwrap();
        r.set_occlusion(Occlusion::On);
        let stats = r.draw(&frame, &pool).unwrap();
        let counts = r.occlusion_counts().unwrap().unwrap();
        let actual = r.pixels().unwrap();
        let diff = actual
            .iter()
            .zip(&reference)
            .filter(|(p, q)| p != q)
            .count();
        println!(
            "hierarchy {driver:?} samples={samples} size={dims:?} {counts:?} compared={} differences={diff}",
            actual.len()
        );
        assert_eq!(stats.occlusion_tests, 264);
        assert_eq!(
            counts,
            OcclusionCounts {
                tested: 264,
                visible: 264 - hidden,
                indirect_draws: 3
            }
        );
        assert_eq!(diff, 0);
        assert_eq!(stats.draws, baseline.draws);
    }
    r.draw(&Frame::default(), &pool).unwrap();
    assert!(r.occlusion_counts().unwrap().is_none());
}

#[test]
fn hierarchical_depth_preserves_order() {
    check_hierarchy(Driver::Warp, 1);
}

fn check_depth_slit(driver: Driver, samples: u32) {
    let mut r = Renderer::with_samples(driver, 129, 65, samples).unwrap();
    let pool = Executor::new(1).unwrap();
    let wall = quad(&r.assets());
    let behind = quad(&r.assets());
    let mut frame = Frame::default();
    // Sample 0 at the pixel centre misses this narrow vertical gap when
    // sampling once. At 2x and 4x at least one subsample sees the rear face.
    let lo = 64.15 * 2. / 129. - 1.;
    let hi = 64.45 * 2. / 129. - 1.;
    for (a, b) in [(-1., lo), (hi, 1.)] {
        let mut part = sample(&wall, 0.2, [0, 0, 0, 255], Blend::Opaque);
        part.world[0][0] = (b - a) * 0.5;
        part.world[3][0] = (a + b) * 0.5;
        frame.draws.push(part);
    }
    let mut rear = sample(&behind, 0.7, [255, 0, 0, 255], Blend::Opaque);
    rear.world[0][0] = 0.1;
    rear.world[1][1] = 0.1;
    frame.draws.push(rear);
    r.set_occlusion(Occlusion::Off);
    r.draw(&frame, &pool).unwrap();
    let reference = r.pixels().unwrap();
    let red = reference[32 * 129 + 64][0];
    assert_eq!(red > 0, samples > 1, "samples={samples} red={red}");
    r.set_occlusion(Occlusion::On);
    r.draw(&frame, &pool).unwrap();
    let totals = r.occlusion_counts().unwrap().unwrap();
    assert_eq!((totals.tested, totals.visible), (1, u32::from(samples > 1)));
    assert!(r.pixels().unwrap() == reference);
    println!("hierarchy slit {driver:?} samples={samples} red={red} {totals:?}");
}

#[test]
fn subpixel_gaps_preserve_depth_samples() {
    for samples in [1, 4] {
        check_depth_slit(Driver::Warp, samples);
    }
}

#[test]
#[ignore = "requires hardware D3D11 and MSAA"]
fn hardware_hierarchical_depth() {
    for samples in [1, 2, 4] {
        check_hierarchy(Driver::Hardware, samples);
        check_depth_slit(Driver::Hardware, samples);
    }
}

fn fixed_blends(d: &IDirect3DDevice9) {
    use windows::Win32::Foundation::RECT;
    let pairs = [
        (D3DBLEND_SRCALPHA, D3DBLEND_INVSRCALPHA),
        (D3DBLEND_SRCALPHA, D3DBLEND_ONE),
        (D3DBLEND_ONE, D3DBLEND_ONE),
        (D3DBLEND_ONE, D3DBLEND_INVSRCALPHA),
        (D3DBLEND_DESTCOLOR, D3DBLEND_ZERO),
        (D3DBLEND_ZERO, D3DBLEND_SRCCOLOR),
        (D3DBLEND_ZERO, D3DBLEND_INVSRCCOLOR),
        (D3DBLEND_ONE, D3DBLEND_INVSRCCOLOR),
        (D3DBLEND_DESTCOLOR, D3DBLEND_SRCCOLOR),
        (D3DBLEND_INVDESTCOLOR, D3DBLEND_ONE),
        (D3DBLEND_SRCALPHA, D3DBLEND_ZERO),
        (D3DBLEND_ZERO, D3DBLEND_INVSRCALPHA),
        (D3DBLEND_ZERO, D3DBLEND_SRCALPHA),
        (D3DBLEND_INVSRCALPHA, D3DBLEND_SRCALPHA),
        (D3DBLEND_ONE, D3DBLEND_ZERO),
        (D3DBLEND_ONE, D3DBLEND_ZERO),
    ];
    let quad = |depth: f32, color: u32| {
        [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
            [
                (x - 0.5).to_bits(),
                (y - 0.5).to_bits(),
                depth.to_bits(),
                1f32.to_bits(),
                color,
                0,
                0,
            ]
        })
    };
    let front = quad(0.25, 0x76863461);
    let far = quad(0.5, 0xff3d6c26);
    // SAFETY: this test owns a depth surface matching its back buffer. A
    // second opaque draw reveals whether the previous strip wrote depth.
    unsafe {
        let mut depth = None;
        d.CreateDepthStencilSurface(
            128,
            64,
            D3DFMT_D24S8,
            D3DMULTISAMPLE_NONE,
            0,
            true,
            &mut depth,
            std::ptr::null_mut(),
        )
        .unwrap();
        d.SetDepthStencilSurface(depth.as_ref().unwrap()).unwrap();
        begin_native(d);
        d.Clear(
            0,
            std::ptr::null(),
            (D3DCLEAR_TARGET | D3DCLEAR_ZBUFFER) as u32,
            0x98418172,
            1.,
            0,
        )
        .unwrap();
        d.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for (i, (a, b)) in pairs.into_iter().enumerate() {
            let left = i as i32 * 8;
            let mut rect = RECT {
                left,
                top: 0,
                right: left + 8,
                bottom: 64,
            };
            d.SetScissorRect(&rect).unwrap();
            d.SetRenderState(D3DRS_ZWRITEENABLE, u32::from(i % 2 == 0))
                .unwrap();
            d.SetRenderState(D3DRS_ALPHABLENDENABLE, u32::from(i != 15))
                .unwrap();
            d.SetRenderState(D3DRS_SRCBLEND, a.0 as u32).unwrap();
            d.SetRenderState(D3DRS_DESTBLEND, b.0 as u32).unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, front.as_ptr().cast(), 28)
                .unwrap();
            rect.top = 32;
            d.SetScissorRect(&rect).unwrap();
            d.SetRenderState(D3DRS_ALPHABLENDENABLE, 0).unwrap();
            d.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, far.as_ptr().cast(), 28)
                .unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_blend_and_depth() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    fixed_blends(&native);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
    fixed_blends(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let totals = api.totals();
    assert_eq!(
        (totals.frames, totals.uploads, totals.accepted_draws),
        (1, 2, 32),
        "{:?}",
        api.last_error()
    );
    let actual = finish_offscreen(&api).pixels().unwrap();
    let mut errors = [0; 16];
    for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
        let strip = i % 128 / 8;
        for c in 0..4 {
            errors[strip] = errors[strip].max(a[c].abs_diff(b[c]));
        }
    }
    for i in 0..16 {
        let index = 48 * 128 + i * 8 + 4;
        assert_eq!(expected[index] == [61, 108, 38, 255], i % 2 == 1);
    }
    println!(
        "fixed blending and depth compared={} errors={errors:?}",
        actual.len()
    );
    assert!(errors.iter().all(|&e| e <= 1));
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_texture_stages() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::texture_stages(&native);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(3).unwrap().into()).unwrap();
    common::texture_stages(api.device());
    unsafe {
        api.device()
            .Present(
                std::ptr::null(),
                std::ptr::null(),
                HWND::default(),
                std::ptr::null(),
            )
            .unwrap();
    }
    let totals = api.totals();
    assert_eq!(
        (totals.frames, totals.uploads, totals.accepted_draws),
        (1, 2, 16),
        "{:?}",
        api.last_error()
    );
    let actual = finish_offscreen(&api).pixels().unwrap();
    let mut errors = [0; 16];
    for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
        let stripe = i % 128 / 8;
        for c in 0..4 {
            errors[stripe] = errors[stripe].max(a[c].abs_diff(b[c]));
        }
    }
    for (i, &e) in errors.iter().enumerate() {
        let at = 128 * 32 + i * 8 + 4;
        if e != 0 {
            println!(
                "texture stage={i} D3D9={:?} D3D11={:?}",
                expected[at], actual[at]
            );
        }
    }
    println!("texture stages pixels={} errors={errors:?}", actual.len());
    assert!(errors.iter().all(|&x| x <= 1));
}

fn state_block_tiles(d: &IDirect3DDevice9) {
    use windows_numerics::Matrix4x4;
    let data = [[-1., 1.], [1., 1.], [1., -1.], [-1., -1.]]
        .map(|[x, y]: [f32; 2]| [x, y, 0.5, 0., 0., -1.]);
    let glow = |r, g| D3DMATERIAL9 {
        Emissive: D3DCOLORVALUE { r, g, b: 0., a: 1. },
        Diffuse: D3DCOLORVALUE {
            a: 1.,
            ..Default::default()
        },
        ..Default::default()
    };
    begin_native(d);
    // SAFETY: all four quads share the same 24-byte layout. The application
    // switches material through a state block, with no matching SetMaterial call.
    unsafe {
        d.SetFVF(D3DFVF_XYZ | D3DFVF_NORMAL).unwrap();
        d.SetRenderState(D3DRS_LIGHTING, 1).unwrap();
        d.SetMaterial(&glow(0., 1.)).unwrap();
        let green = d.CreateStateBlock(D3DSBT_ALL).unwrap();
        d.SetMaterial(&glow(1., 0.)).unwrap();
        for i in 0..4 {
            if i == 2 {
                green.Apply().unwrap();
            }
            let m = Matrix4x4 {
                M11: 0.25,
                M22: 1.,
                M33: 1.,
                M44: 1.,
                M41: i as f32 * 0.5 - 0.75,
                ..Default::default()
            };
            d.SetTransform(D3DTRANSFORMSTATETYPE(256), &m).unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, data.as_ptr().cast(), 24)
                .unwrap();
        }
        d.EndScene().unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_world_and_screen_replay() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    state_block_tiles(&native);
    let rigid = read_back_buffer(&native).unwrap();
    assert_eq!(rigid[128 * 32 + 16], [255, 0, 0, 255]);
    assert_eq!(rigid[128 * 32 + 80], [0, 255, 0, 255]);
    common::tiles(&native, true);
    let screen = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(1).unwrap().into()).unwrap();
    let d = api.device();
    state_block_tiles(d);
    assert_eq!(api.pending_state_blocks(), 2);
    let check = |expected: &[[u8; 4]]| {
        let pixels = read_back_buffer(d).unwrap();
        assert_eq!(
            pixels.iter().zip(expected).filter(|(p, q)| p != q).count(),
            0
        );
    };
    check(&rigid);
    assert_eq!(api.totals().replayed_draws, 4);
    common::tiles(d, true);
    assert_eq!(api.pending_state_blocks(), 1);
    check(&screen);
    assert_eq!(api.totals().replayed_draws, 516);
    api.close().unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_pose_run_replay() {
    use windows_numerics::Matrix4x4;
    let host = hidden_window();
    let native = common::device9_processing(
        host.0,
        [128, 64],
        D3DMULTISAMPLE_NONE,
        D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
    )
    .unwrap();
    common::skin_groups(&native);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(1).unwrap().into()).unwrap();
    let d = api.device();
    common::skin_groups(d);
    assert_eq!(api.totals().accepted_draws, 192);
    assert_eq!(api.pending_state_blocks(), 1);
    let joint = D3DTRANSFORMSTATETYPE(256 + 7);
    let changed = Matrix4x4 {
        M11: 1.,
        M22: 1.,
        M33: 1.,
        M44: 1.,
        M41: 4.5,
        ..Default::default()
    };
    unsafe {
        d.SetTransform(joint, &changed).unwrap();
    }
    let pixels = read_back_buffer(d).unwrap();
    assert_eq!(api.totals().replayed_draws, 192);
    assert_eq!(api.pending_state_blocks(), 0);
    let mut current = Matrix4x4::default();
    unsafe {
        d.GetTransform(joint, &mut current).unwrap();
    }
    assert_eq!(current, changed);
    let diff = pixels.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "pose run snapshots=1 replayed=192 compared={} differences={diff}",
        pixels.len()
    );
    assert_eq!(diff, 0);
    api.close().unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_lighting_replay() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::lights(&native, 0.63);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(1).unwrap().into()).unwrap();
    let d = api.device();
    common::lights(d, 0.63);
    // SAFETY: force a native readback after changing a sparsely numbered
    // light. Replay must restore the new light after drawing with its old state.
    unsafe {
        let mut spot = D3DLIGHT9::default();
        d.GetLight(301, &mut spot).unwrap();
        spot.Diffuse.b = 0.03;
        d.SetLight(301, &spot).unwrap();
        d.LightEnable(301, true).unwrap();
        let pixels = read_back_buffer(d).unwrap();
        let mut enabled = windows::core::BOOL::default();
        d.GetLightEnable(301, &mut enabled).unwrap();
        d.GetLight(301, &mut spot).unwrap();
        assert!(enabled.as_bool());
        assert_eq!(spot.Diffuse.b, 0.03);
        assert_eq!(
            pixels.iter().zip(&expected).filter(|(p, q)| p != q).count(),
            0
        );
    }
    assert_eq!(api.totals().replayed_draws, 16);
    api.close().unwrap();
}

fn extended_fog(d: &IDirect3DDevice9, range: bool) {
    use windows::Win32::Foundation::RECT;
    let world = [[-1f32, 1f32], [1., 1.], [1., -1.], [-1., -1.]];
    let color = 0xb690602eu32;
    let specular = |y: f32| if y > 0. { 0xee223305u32 } else { 0x1621095a };
    let model = world.map(|[x, y]| {
        [
            x.to_bits(),
            y.to_bits(),
            (0.5 - y * 0.375).to_bits(),
            color,
            specular(y),
        ]
    });
    let screen = world.map(|[x, y]| {
        [
            ((x + 1.) * 64.).to_bits(),
            ((1. - y) * 32.).to_bits(),
            0.5f32.to_bits(),
            1f32.to_bits(),
            color,
            specular(y),
        ]
    });
    begin_native(d);
    // SAFETY: two complete fans use 20-byte object and 24-byte screen vertices.
    unsafe {
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_FOGENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_FOGTABLEMODE, D3DFOG_NONE.0 as u32)
            .unwrap();
        d.SetRenderState(D3DRS_FOGSTART, 1.35f32.to_bits()).unwrap();
        d.SetRenderState(D3DRS_FOGEND, 1.8f32.to_bits()).unwrap();
        d.SetRenderState(D3DRS_FOGDENSITY, 0.58f32.to_bits())
            .unwrap();
        d.SetRenderState(D3DRS_FOGCOLOR, 0x003522d9).unwrap();
        for stripe in 0..8 {
            let mode = if range && stripe < 3 {
                [D3DFOG_LINEAR, D3DFOG_EXP, D3DFOG_EXP2][stripe as usize]
            } else if stripe == 7 {
                D3DFOG_LINEAR
            } else {
                D3DFOG_NONE
            };
            d.SetRenderState(D3DRS_RANGEFOGENABLE, u32::from(range && stripe < 3))
                .unwrap();
            d.SetRenderState(D3DRS_FOGVERTEXMODE, mode.0 as u32)
                .unwrap();
            d.SetRenderState(D3DRS_SPECULARENABLE, u32::from(stripe % 2 == 0))
                .unwrap();
            let left = stripe * 16;
            d.SetScissorRect(&RECT {
                left,
                top: 0,
                right: left + 16,
                bottom: 64,
            })
            .unwrap();
            if stripe < 5 {
                d.SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE | D3DFVF_SPECULAR)
                    .unwrap();
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, model.as_ptr().cast(), 20)
                    .unwrap();
            } else {
                d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE | D3DFVF_SPECULAR)
                    .unwrap();
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, screen.as_ptr().cast(), 24)
                    .unwrap();
            }
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_extended_fog() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut caps = D3DCAPS9::default();
    unsafe {
        native.GetDeviceCaps(&mut caps).unwrap();
    }
    let range = caps.RasterCaps & D3DPRASTERCAPS_FOGRANGE as u32 != 0;
    extended_fog(&native, range);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    extended_fog(api.device(), range);
    unsafe {
        api.device()
            .Present(
                std::ptr::null(),
                std::ptr::null(),
                HWND::default(),
                std::ptr::null(),
            )
            .unwrap();
    }
    let totals = api.totals();
    assert_eq!(
        (totals.frames, totals.uploads, totals.accepted_draws),
        (1, 2, 8),
        "{:?}",
        api.last_error()
    );
    let actual = finish_offscreen(&api).pixels().unwrap();
    let mut errors = [0; 8];
    for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
        let stripe = i % 128 / 16;
        for c in 0..4 {
            errors[stripe] = errors[stripe].max(a[c].abs_diff(b[c]));
        }
    }
    for i in 0..8 {
        let at = 32 * 128 + i * 16 + 8;
        println!(
            "extended fog stripe={i} D3D9={:?} D3D11={:?}",
            expected[at], actual[at]
        );
    }
    println!("range fog={range} errors={errors:?}");
    assert!(errors.iter().all(|&x| x <= 1));
}

fn lit_joints(d: &IDirect3DDevice9, scale: f32, normalize: bool) {
    use windows::Win32::Graphics::Direct3D::D3DVECTOR;
    use windows_numerics::Matrix4x4;
    let data = [
        [-0.5f32, 0.5, 0.75],
        [0.5, 0.5, 0.25],
        [0.5, -0.5, 0.25],
        [-0.5, -0.5, 0.75],
    ]
    .map(|[x, y, w]| {
        [
            x.to_bits(),
            y.to_bits(),
            0.25f32.to_bits(),
            w.to_bits(),
            u32::from_le_bytes([3, 7, 0, 0]),
            0.6f32.to_bits(),
            0,
            (-0.8f32).to_bits(),
        ]
    });
    let diffuse = D3DCOLORVALUE {
        r: 0.87,
        g: 0.69,
        b: 0.45,
        a: 1.,
    };
    let light = D3DLIGHT9 {
        Type: D3DLIGHT_DIRECTIONAL,
        Diffuse: diffuse,
        Direction: D3DVECTOR {
            x: 0.3,
            y: 0.,
            z: 1.,
        },
        ..Default::default()
    };
    begin_native(d);
    // SAFETY: the two matrix indices and single explicit weight match the
    // declaration. The normal immediately follows the packed indices.
    unsafe {
        d.SetFVF(D3DFVF_XYZB2 | D3DFVF_LASTBETA_UBYTE4 | D3DFVF_NORMAL)
            .unwrap();
        d.SetMaterial(&D3DMATERIAL9 {
            Diffuse: diffuse,
            ..Default::default()
        })
        .unwrap();
        d.SetLight(3, &light).unwrap();
        d.LightEnable(3, true).unwrap();
        d.SetRenderState(D3DRS_LIGHTING, 1).unwrap();
        d.SetRenderState(D3DRS_NORMALIZENORMALS, u32::from(normalize))
            .unwrap();
        d.SetRenderState(D3DRS_VERTEXBLEND, D3DVBF_1WEIGHTS.0 as u32)
            .unwrap();
        d.SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 1).unwrap();
        for (index, sx, sz, tx) in [(3, 0.75, 1.25, -0.125), (7, scale, 0.75, 0.125)] {
            let m = Matrix4x4 {
                M11: sx,
                M22: 1.,
                M33: sz,
                M44: 1.,
                M41: tx,
                ..Default::default()
            };
            d.SetTransform(D3DTRANSFORMSTATETYPE(256 + index), &m)
                .unwrap();
        }
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, data.as_ptr().cast(), 32)
            .unwrap();
        d.EndScene().unwrap();
        d.SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 0).unwrap();
        d.SetRenderState(D3DRS_VERTEXBLEND, 0).unwrap();
        d.LightEnable(3, false).unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_lighting_skin() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9_processing(
        host.0,
        [128, 64],
        D3DMULTISAMPLE_NONE,
        D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
    )
    .unwrap();
    for normalize in [true, false] {
        lit_joints(&native, 1.25, normalize);
        let reference = read_back_buffer(&native).unwrap();
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let adapter =
            device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        let d = adapter.device();
        for (scale, uploads) in [(0.5, 1), (1.25, 2), (1.25, 2)] {
            lit_joints(d, scale, normalize);
            unsafe {
                d.Present(null(), null(), HWND::default(), null()).unwrap();
            }
            assert_eq!(
                adapter.totals().uploads,
                uploads,
                "{:?}",
                adapter.last_error()
            );
        }
        let output = finish_offscreen(&adapter).pixels().unwrap();
        let max = output
            .iter()
            .flatten()
            .zip(reference.iter().flatten())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap();
        let coverage = reference.iter().filter(|p| p[0] != 0).count();
        let center = 32 * 128 + 64;
        println!(
            "lit skin normalize={normalize} coverage={coverage} max={max} center D3D9={:?} D3D11={:?}",
            reference[center], output[center]
        );
        assert!(coverage > 1024);
        assert!(max <= 1);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_lighting() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::lights(&native, 0.63);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    for (brightness, repeats) in [(0.18, 1), (0.63, 64)] {
        common::light_groups(d, brightness, repeats);
        unsafe {
            d.Present(null(), null(), HWND::default(), null()).unwrap();
        }
        assert_eq!(api.last_assembly().scheduled, repeats == 64);
    }
    let totals = api.totals();
    assert_eq!(
        (totals.frames, totals.accepted_draws, totals.uploads),
        (2, 1040, 1),
        "{:?}",
        api.last_error()
    );
    let actual = finish_offscreen(&api).pixels().unwrap();
    let mut samples = std::collections::HashSet::new();
    for i in 0..16 {
        let at = 32 * 128 + 8 * i + 4;
        println!(
            "lighting stripe={i} D3D9={:?} D3D11={:?}",
            expected[at], actual[at]
        );
        samples.insert(expected[at]);
    }
    assert_eq!(samples.len(), 16);
    let max = actual
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap();
    let differences = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "lighting pixels={} differences={differences} max={max}",
        actual.len()
    );
    assert!(max <= 1);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_anisotropic_samples() {
    use std::ptr::{null, null_mut};
    use windows::Win32::Foundation::RECT;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut image = None;
    unsafe {
        native
            .CreateTexture(
                256,
                128,
                0,
                0,
                D3DFMT_A8R8G8B8,
                D3DPOOL_MANAGED,
                &mut image,
                null_mut(),
            )
            .unwrap();
    }
    let image = image.unwrap();
    for level in 0..9 {
        let w = 256 >> level;
        let h = (128 >> level).max(1);
        let mut map = D3DLOCKED_RECT::default();
        unsafe {
            image.LockRect(level, &mut map, null(), 0).unwrap();
            assert!(!map.pBits.is_null() && map.Pitch >= w * 4);
            for y in 0..h {
                for x in 0..w {
                    let color = 0xff000007u32
                        | ((((x + 3 * y) * 17) as u32 & 255) << 16)
                        | ((level * 25) << 8);
                    map.pBits
                        .cast::<u8>()
                        .add((y * map.Pitch + 4 * x) as usize)
                        .cast::<u32>()
                        .write_unaligned(color);
                }
            }
            image.UnlockRect(level).unwrap();
        }
    }
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let quality = gpu.assets().recommended_anisotropy();
    println!("adaptive filtering {quality:?}");
    let draw = |d: &IDirect3DDevice9, reference: bool| unsafe {
        begin_native(d);
        d.SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE | D3DFVF_TEX1).unwrap();
        d.SetTexture(0, &image).unwrap();
        for (op, a, b) in [
            (D3DTSS_COLOROP, D3DTSS_COLORARG1, D3DTSS_COLORARG2),
            (D3DTSS_ALPHAOP, D3DTSS_ALPHAARG1, D3DTSS_ALPHAARG2),
        ] {
            d.SetTextureStageState(0, op, D3DTOP_MODULATE.0 as u32)
                .unwrap();
            d.SetTextureStageState(0, a, D3DTA_TEXTURE).unwrap();
            d.SetTextureStageState(0, b, D3DTA_DIFFUSE).unwrap();
        }
        let points = [[-1f32, 1f32], [1., 1.], [1., -1.], [-1., -1.]].map(|[x, y]| {
            [
                x.to_bits(),
                y.to_bits(),
                0.25f32.to_bits(),
                0xffffffff,
                ((x + 1.) * 1.75).to_bits(),
                ((1. - y) * 0.325).to_bits(),
            ]
        });
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        let automatic = if reference {
            1u32 << (quality as u32)
        } else {
            1
        };
        for (i, strength) in [2, 4, 8, 16, 2, 4, 8, automatic].into_iter().enumerate() {
            d.SetSamplerState(0, D3DSAMP_MAXANISOTROPY, strength)
                .unwrap();
            d.SetSamplerState(
                0,
                D3DSAMP_MINFILTER,
                if strength == 1 {
                    D3DTEXF_LINEAR
                } else {
                    D3DTEXF_ANISOTROPIC
                }
                .0 as u32,
            )
            .unwrap();
            d.SetSamplerState(0, D3DSAMP_MAGFILTER, D3DTEXF_LINEAR.0 as u32)
                .unwrap();
            d.SetSamplerState(
                0,
                D3DSAMP_MIPFILTER,
                if i < 4 { D3DTEXF_NONE } else { D3DTEXF_LINEAR }.0 as u32,
            )
            .unwrap();
            let x = i as i32 * 16;
            d.SetScissorRect(&RECT {
                left: x,
                top: 0,
                right: x + 16,
                bottom: 64,
            })
            .unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 24)
                .unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    };
    draw(&native, true);
    let expected = read_back_buffer(&native).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
    assert_eq!(a.adaptive_filtering(true).unwrap(), quality);
    draw(a.device(), false);
    unsafe {
        a.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = a.totals();
    assert_eq!(
        (t.frames, t.accepted_draws, t.uploads),
        (1, 8, 3),
        "{:?}",
        a.last_error()
    );
    let actual = finish_offscreen(&a).pixels().unwrap();
    assert_eq!(actual.len(), expected.len());
    let mut errors = [0u8; 8];
    let mut differences = 0;
    for (i, (p, q)) in actual.iter().zip(&expected).enumerate() {
        let stripe = (i % 128) / 16;
        differences += usize::from(p != q);
        for k in 0..4 {
            errors[stripe] = errors[stripe].max(p[k].abs_diff(q[k]));
        }
    }
    println!(
        "anisotropy compared={} diff={differences} errors={errors:?}",
        actual.len()
    );
    assert!(errors.iter().all(|&e| e <= 1));
}

#[test]
fn fog_keeps_alpha_and_per_instance_hud_color() {
    let mut gpu = Renderer::new(Driver::Warp, 64, 16).unwrap();
    let pool = Executor::new(0).unwrap();
    let mesh = quad(&gpu.assets());
    let mut left = sample(&mesh, 0.75, [201, 41, 71, 128], Blend::Copy);
    left.world[0][0] = 0.5;
    left.world[3][0] = -0.5;
    let mut right = left.clone();
    right.world[3][0] = 0.5;
    left.fog = Fog::new(
        [2, 4, 6],
        FogCurve::Linear {
            start: 0.,
            end: 0.5,
        },
        FogDepth::ClipZ,
    )
    .unwrap();
    let frame = Frame {
        draws: vec![left, right],
        ..Default::default()
    };
    let stats = gpu.draw(&frame, &pool).unwrap();
    assert_eq!(stats.draws, 1);
    let pixels = gpu.pixels().unwrap();
    for row in pixels.chunks_exact(64) {
        assert!(row[..32].iter().all(|&p| p == [2, 4, 6, 128]));
        assert!(row[32..].iter().all(|&p| p == [201, 41, 71, 128]));
    }
    for invalid in [
        FogCurve::Exponential(f32::NAN),
        FogCurve::ExponentialSquared(-1.),
        FogCurve::Linear { start: 1., end: 1. },
    ] {
        assert!(Fog::new([0; 3], invalid, FogDepth::PixelZ).is_err());
    }
    assert!(
        Fog::new(
            [0; 3],
            FogCurve::Exponential(0.5),
            FogDepth::Vertex([f32::INFINITY; 4])
        )
        .is_err()
    );
}

fn fog_scene(d: &IDirect3DDevice9, perspective: bool, scale: f32, offset: f32, screen: bool) {
    use windows::Win32::Foundation::RECT;
    use windows_numerics::Matrix4x4;
    let projection = Matrix4x4 {
        M11: 1.,
        M22: 1.,
        M33: scale,
        M34: if perspective { 1. } else { 0. },
        M43: offset,
        M44: if perspective { 0. } else { 1. },
        ..Default::default()
    };
    let vertices = [[-1f32, 1f32], [1., 1.], [1., -1.], [-1., -1.]].map(|[x, y]| {
        let z = if perspective {
            if y > 0. { 1f32 } else { 4. }
        } else if y > 0. {
            0.1
        } else {
            0.9
        };
        let w = if perspective { z } else { 1. };
        if screen {
            [
                ((x + 1.) * 64.).to_bits(),
                ((1. - y) * 32.).to_bits(),
                ((z * scale + offset) / w).to_bits(),
                w.recip().to_bits(),
                0xffe85032,
            ]
        } else {
            [
                (x * w).to_bits(),
                (y * w).to_bits(),
                z.to_bits(),
                0xffe85032,
                0,
            ]
        }
    });
    unsafe {
        begin_native(d);
        d.SetTransform(D3DTS_PROJECTION, &projection).unwrap();
        d.SetFVF((if screen { D3DFVF_XYZRHW } else { D3DFVF_XYZ }) | D3DFVF_DIFFUSE)
            .unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        d.SetRenderState(
            D3DRS_FOGSTART,
            if perspective { 1f32 } else { 0.2 }.to_bits(),
        )
        .unwrap();
        d.SetRenderState(D3DRS_FOGEND, if perspective { 4f32 } else { 0.8 }.to_bits())
            .unwrap();
        d.SetRenderState(
            D3DRS_FOGDENSITY,
            if perspective { 0.5f32 } else { 2. }.to_bits(),
        )
        .unwrap();
        for i in 0..8 {
            let mode = if screen && i >= 4 {
                D3DFOG_NONE
            } else {
                [D3DFOG_NONE, D3DFOG_LINEAR, D3DFOG_EXP, D3DFOG_EXP2][i % 4]
            };
            d.SetRenderState(D3DRS_FOGENABLE, u32::from(mode != D3DFOG_NONE))
                .unwrap();
            d.SetRenderState(D3DRS_FOGTABLEMODE, if i < 4 { mode.0 as u32 } else { 0 })
                .unwrap();
            d.SetRenderState(D3DRS_FOGVERTEXMODE, if i >= 4 { mode.0 as u32 } else { 0 })
                .unwrap();
            d.SetRenderState(D3DRS_FOGCOLOR, if i < 4 { 0x001039e0 } else { 0x0004ad22 })
                .unwrap();
            let x = i as i32 * 16;
            d.SetScissorRect(&RECT {
                left: x,
                top: 0,
                right: x + 16,
                bottom: 64,
            })
            .unwrap();
            if screen {
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, vertices.as_ptr().cast(), 20)
                    .unwrap();
            } else {
                let model = vertices.map(|v| [v[0], v[1], v[2], v[3]]);
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, model.as_ptr().cast(), 16)
                    .unwrap();
            }
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.SetRenderState(D3DRS_FOGENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_fixed_fog() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut caps = D3DCAPS9::default();
    unsafe {
        native.GetDeviceCaps(&mut caps).unwrap();
    }
    println!(
        "fog supports W={} Z={}",
        caps.RasterCaps & D3DPRASTERCAPS_WFOG as u32 != 0,
        caps.RasterCaps & D3DPRASTERCAPS_ZFOG as u32 != 0
    );
    for (perspective, scale, offset) in [
        (false, 1., 0.),
        (true, 1., -0.5),
        (true, 1.1, -0.95),
        (false, 0.7, 0.12),
        (true, 1.0001, -0.1),
        (true, 0.95, -0.25),
    ] {
        for screen in [false, true] {
            fog_scene(&native, perspective, scale, offset, screen);
            let expected = read_back_buffer(&native).unwrap();
            let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
            let a = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
            fog_scene(a.device(), perspective, scale, offset, screen);
            unsafe {
                a.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
            let t = a.totals();
            assert_eq!(
                (t.frames, t.accepted_draws, t.uploads),
                (1, 8, 1),
                "{:?}",
                a.last_error()
            );
            let actual = finish_offscreen(&a).pixels().unwrap();
            assert_eq!(actual.len(), expected.len());
            let mut errors = [0u8; 8];
            for (i, (p, q)) in actual.iter().zip(&expected).enumerate() {
                let stripe = (i % 128) / 16;
                for k in 0..4 {
                    errors[stripe] = errors[stripe].max(p[k].abs_diff(q[k]));
                }
            }
            let samples =
                |v: &[[u8; 4]]| (0..8).map(|i| v[128 * 30 + 16 * i + 8]).collect::<Vec<_>>();
            println!(
                "fog screen={screen} scale={scale} perspective={perspective} compared={} errors={errors:?}",
                actual.len()
            );
            assert_ne!(expected[128 * 30 + 40], expected[128 * 30 + 8]);
            assert_eq!(expected[128 * 30 + 88] == expected[128 * 30 + 72], screen);
            assert!(
                errors.iter().all(|&e| e <= 1),
                "reference={:?} actual={:?}",
                samples(&expected),
                samples(&actual)
            );
        }
    }
}

#[test]
#[ignore = "requires a desktop and physical D3D9 and D3D11 devices"]
fn hardware_ordinary_pose_cache() {
    let host = hidden_window();
    let native = common::device9_processing(
        host.0,
        [128, 64],
        D3DMULTISAMPLE_NONE,
        D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
    )
    .unwrap();
    common::skin_groups(&native);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let pool = std::sync::Arc::new(Executor::new(7).unwrap());
    let a = device9::Adapter::new(&native, gpu, pool.clone()).unwrap();
    let d = a.device();
    let mut active = Vec::new();
    let mut before = pool.activity();
    let mut mask = 0;
    let mut peak = 0;
    common::pose_sequence(d, |frame| {
        let helpers = pool
            .activity()
            .iter()
            .zip(&before)
            .filter(|(now, then)| now.items > then.items)
            .count();
        before = pool.activity();
        let stats = a.totals();
        assert_eq!(stats.frames, frame + 1, "{:?}", a.last_error());
        assert_eq!(stats.uploads, 1);
        assert_eq!(stats.replayed_draws, 0);
        assert_eq!(a.last_lookup().items, 1);
        let report = a.last_assembly();
        assert_eq!(report.items, 192);
        assert!(report.scheduled);
        if frame >= 4 && frame % 2 == 1 {
            active.push(helpers);
            mask |= report.cpu_mask;
            peak = peak.max(report.peak);
        }
    });
    let actual = finish_offscreen(&a).pixels().unwrap();
    assert_eq!(actual.len(), expected.len());
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "pose_cache max_reuse_helpers={} mask={mask:08X} peak={peak} compared={} diff={diff}",
        active.iter().max().unwrap(),
        actual.len()
    );
    assert_eq!(diff, 0);
}

#[test]
fn legacy_raster_mips_validate_every_level() {
    let renderer = Renderer::new(Driver::Warp, 16, 16).unwrap();
    let assets = renderer.assets();
    let compressed: &[(u32, &[u8])] = &[(8, &[0; 8]), (8, &[1; 8]), (8, &[2; 8])];
    assets
        .raster_levels([4, 4], D3DFMT_DXT1, compressed)
        .unwrap();
    assert!(assets.raster_levels([4, 4], D3DFMT_DXT1, &[]).is_err());
    assert!(
        assets
            .raster_levels([2, 1], D3DFMT_A8R8G8B8, compressed)
            .is_err()
    );
    assert!(
        assets
            .raster_levels([4, 4], D3DFMT_DXT1, &[(8, &[0; 8]), (8, &[0; 7])])
            .is_err()
    );
    assert!(
        assets
            .raster_levels([2, 8], D3DFMT_A8R8G8B8, &[(8, &[0; 64]), (4, &[0; 15])])
            .is_err()
    );
    assert!(
        assets
            .raster_levels([4, 4], D3DFMT_DXT1, &[(8, &[0; 8]), (u32::MAX, &[0; 8])])
            .is_err()
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_mip_levels_and_replay() {
    use std::ptr::{null, null_mut};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut image = None;
    unsafe {
        native
            .CreateTexture(
                128,
                64,
                0,
                0,
                D3DFMT_A8R8G8B8,
                D3DPOOL_MANAGED,
                &mut image,
                null_mut(),
            )
            .unwrap();
    }
    let image = image.unwrap();
    let draw = |d: &IDirect3DDevice9| unsafe {
        begin_native(d);
        for i in 0..8 {
            fill_level(&image, i, 0xff0a0304 + 0x001d0904 * i);
        }
        let cases = [
            (D3DTEXF_NONE, 4.0),
            (D3DTEXF_POINT, 4.0),
            (D3DTEXF_LINEAR, 4.0),
            (D3DTEXF_POINT, 64.0),
            (D3DTEXF_LINEAR, 128.0),
            (D3DTEXF_LINEAR, 1.5),
            (D3DTEXF_POINT, 4.0),
            (D3DTEXF_NONE, 4.0),
        ];
        for (i, (mode, uv)) in cases.into_iter().enumerate() {
            if i == 6 {
                fill_level(&image, 2, 0xff1aab2f);
                image.AddDirtyRect(null()).unwrap();
            }
            d.SetSamplerState(0, D3DSAMP_MIPFILTER, mode.0 as u32)
                .unwrap();
            let x = i as i32 * 16;
            mapped_quad(d, &image, [uv; 2], [x, 0, x + 16, 64]);
        }
        d.EndScene().unwrap();
    };
    draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[8], [10, 3, 4, 255]);
    assert_eq!(expected[24], [68, 21, 12, 255]);
    assert_eq!(expected[40], expected[24]);
    assert_eq!(expected[56], [184, 57, 28, 255]);
    assert_eq!(expected[72], [213, 66, 32, 255]);
    assert!(expected[88][0] > 10 && expected[88][0] < 39);
    assert_eq!(expected[104], [26, 171, 47, 255]);
    assert_eq!(expected[120], expected[8]);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
    draw(a.device());
    fill_level(&image, 0, 0xff12345a);
    let replayed = read_back_buffer(a.device()).unwrap();
    assert_eq!(
        replayed
            .iter()
            .zip(&expected)
            .filter(|(p, q)| p != q)
            .count(),
        0
    );
    assert_eq!(a.totals().replayed_draws, 8);
    draw(a.device());
    unsafe {
        a.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = a.totals();
    assert_eq!(
        (t.frames, t.accepted_draws, t.uploads, t.replayed_draws),
        (1, 16, 7, 8),
        "{:?}",
        a.last_error()
    );
    let actual = finish_offscreen(&a).pixels().unwrap();
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    let max = actual
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .map(|(p, q)| p.abs_diff(*q))
        .max()
        .unwrap();
    println!("mip levels compared={} diff={diff} max={max}", actual.len());
    assert_eq!(actual.len(), expected.len());
    assert!(
        max <= 1,
        "colors {:?}",
        &actual[..128].iter().step_by(16).collect::<Vec<_>>()
    );
}

fn fill_level(image: &IDirect3DTexture9, level: u32, color: u32) {
    use std::ptr::null;
    let mut desc = D3DSURFACE_DESC::default();
    let mut map = D3DLOCKED_RECT::default();
    unsafe {
        image.GetLevelDesc(level, &mut desc).unwrap();
        assert_eq!(desc.Format, D3DFMT_A8R8G8B8);
        image.LockRect(level, &mut map, null(), 0).unwrap();
        let width = desc.Width as usize;
        assert!(!map.pBits.is_null() && map.Pitch >= (4 * width) as i32);
        let row = vec![color; width];
        for i in 0..desc.Height as usize {
            std::ptr::copy_nonoverlapping(
                row.as_ptr().cast::<u8>(),
                map.pBits.cast::<u8>().add(i * map.Pitch as usize),
                width * 4,
            );
        }
        image.UnlockRect(level).unwrap();
    }
}

fn mapped_quad(d: &IDirect3DDevice9, image: &IDirect3DTexture9, uv: [f32; 2], area: [i32; 4]) {
    use windows::Win32::Foundation::RECT;
    let [left, top, right, bottom] = area;
    let points = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            u32::MAX,
            (x * uv[0] / 128.).to_bits(),
            (y * uv[1] / 64.).to_bits(),
        ]
    });
    unsafe {
        d.SetTexture(0, image).unwrap();
        for (op, a, b) in [
            (D3DTSS_COLOROP, D3DTSS_COLORARG1, D3DTSS_COLORARG2),
            (D3DTSS_ALPHAOP, D3DTSS_ALPHAARG1, D3DTSS_ALPHAARG2),
        ] {
            d.SetTextureStageState(0, op, D3DTOP_MODULATE.0 as u32)
                .unwrap();
            d.SetTextureStageState(0, a, D3DTA_TEXTURE).unwrap();
            d.SetTextureStageState(0, b, D3DTA_DIFFUSE).unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        d.SetScissorRect(&RECT {
            left,
            top,
            right,
            bottom,
        })
        .unwrap();
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
            .unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_repeated_texture_versions() {
    use std::ptr::{null, null_mut};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut image = None;
    unsafe {
        native
            .CreateTexture(
                1024,
                1024,
                1,
                0,
                D3DFMT_A8R8G8B8,
                D3DPOOL_MANAGED,
                &mut image,
                null_mut(),
            )
            .unwrap();
    }
    let image = image.unwrap();
    let draw = |d: &IDirect3DDevice9| unsafe {
        begin_native(d);
        for (i, color) in [0xffe11b41, 0xff0a8723].into_iter().enumerate() {
            fill_level(&image, 0, color);
            let x = i as i32 * 64;
            for _ in 0..6 {
                mapped_quad(d, &image, [1.; 2], [x, 0, x + 64, 64]);
            }
        }
        d.EndScene().unwrap();
    };
    draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[20], [225, 27, 65, 255]);
    assert_eq!(expected[90], [10, 135, 35, 255]);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
    draw(a.device());
    unsafe {
        a.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = a.totals();
    assert_eq!(
        (t.frames, t.accepted_draws, t.uploads, t.replayed_draws),
        (1, 12, 3, 0),
        "{:?}",
        a.last_error()
    );
    let actual = finish_offscreen(&a).pixels().unwrap();
    assert_eq!(actual.len(), expected.len());
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "repeated texture versions compared={} diff={diff}",
        actual.len()
    );
    assert_eq!(diff, 0);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_large_texture_blocks() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::last_texel(&native, false);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[20], [225, 27, 65, 255]);
    assert_eq!(expected[90], [10, 135, 35, 255]);
    for (helpers, external) in [(0, false), (7, false), (7, true)] {
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let a =
            device9::Adapter::new(&native, gpu, Executor::new(helpers).unwrap().into()).unwrap();
        common::last_texel_from(
            a.device(),
            if external { &native } else { a.device() },
            true,
        );
        unsafe {
            a.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let t = a.totals();
        assert_eq!(
            (t.frames, t.accepted_draws, t.uploads, t.replayed_draws),
            (1, 32, 3, 0),
            "{:?}",
            a.last_error()
        );
        let work = a.last_texture_work();
        // The application changes the last texel once during 32 draws.
        // Only managed resources from this front end guarantee write tracking.
        assert_eq!(work.items, if external { 32 * 128 } else { 2 * 128 });
        assert_eq!(work.scheduled, helpers > 0);
        assert!(work.offloaded <= work.items && work.peak <= helpers + 1);
        if helpers == 0 {
            assert_eq!(work.offloaded, 0);
        }
        let output = finish_offscreen(&a).pixels().unwrap();
        let errors = output.iter().zip(&expected).filter(|(p, q)| p != q).count();
        println!(
            "D3D9 texture blocks helpers={helpers} external={external} work={work:?} pixels={} errors={errors}",
            output.len()
        );
        assert_eq!(output.len(), expected.len());
        assert_eq!(errors, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_texture_across_frames() {
    use std::ptr::{null, null_mut};
    use std::time::Instant;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut slot = None;
    unsafe {
        native
            .CreateTexture(
                1024,
                1024,
                1,
                0,
                D3DFMT_A8R8G8B8,
                D3DPOOL_MANAGED,
                &mut slot,
                null_mut(),
            )
            .unwrap();
    }
    let image = slot.unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = a.device();
    fill_level(&image, 0, 0xffe11b41);
    let draw = |device: &IDirect3DDevice9| {
        begin_native(device);
        mapped_quad(device, &image, [1.; 2], [0, 0, 128, 64]);
        unsafe { device.EndScene().unwrap() };
    };
    let mut times = [0u128; 18];
    for (i, t) in times.iter_mut().enumerate() {
        if i == 9 {
            // Change only the central half of the image. Both boundary rows
            // still match, so a pointer or a sample cannot prove equality.
            unsafe {
                let mut map = D3DLOCKED_RECT::default();
                image.LockRect(0, &mut map, null(), 0).unwrap();
                assert!(!map.pBits.is_null() && (4096..=65536).contains(&map.Pitch));
                for y in 256..768usize {
                    map.pBits
                        .byte_add(y * map.Pitch as usize)
                        .write_bytes(0x77, 4096);
                }
                image.UnlockRect(0).unwrap();
            }
        }
        let start = Instant::now();
        draw(d);
        *t = start.elapsed().as_nanos();
        unsafe { d.Present(null(), null(), HWND::default(), null()).unwrap() };
        let totals = a.totals();
        assert_eq!(
            (totals.frames, totals.uploads),
            (i as u64 + 1, if i < 9 { 2 } else { 3 }),
            "{:?}",
            a.last_error()
        );
        assert_eq!(a.last_texture_work().items, if i == 9 { 256 } else { 128 });
    }
    let output = finish_offscreen(&a).pixels().unwrap();
    draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_ne!(expected[0], expected[32 * 128]);
    assert_eq!(output, expected);
    times.swap(9, 1);
    times[2..].sort_unstable();
    println!(
        "between frames texture cold_ns={} changed_ns={} reused_ns={} pixels={}",
        times[0],
        times[1],
        (times[9] + times[10]) / 2,
        output.len()
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_winding_and_scissor() {
    use std::ptr::null;
    use windows::Win32::Foundation::RECT;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let draw = |d: &IDirect3DDevice9| unsafe {
        begin_native(d);
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        let points = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
            [
                (x - 0.5).to_bits(),
                (y - 0.5).to_bits(),
                0.25f32.to_bits(),
                1f32.to_bits(),
                0xff923440,
                0,
                0,
            ]
        });
        let order = [[0u16, 1, 2, 2, 3, 0], [0u16, 3, 2, 2, 1, 0]];
        for (i, cull) in [D3DCULL_CW, D3DCULL_CCW, D3DCULL_CCW, D3DCULL_CW]
            .into_iter()
            .enumerate()
        {
            d.SetRenderState(D3DRS_CULLMODE, cull.0 as u32).unwrap();
            let x = (i * 32) as i32;
            d.SetScissorRect(&RECT {
                left: x,
                top: 4,
                right: x + 32,
                bottom: 60,
            })
            .unwrap();
            d.DrawIndexedPrimitiveUP(
                D3DPT_TRIANGLELIST,
                0,
                4,
                2,
                order[i / 2].as_ptr().cast(),
                D3DFMT_INDEX16,
                points.as_ptr().cast(),
                28,
            )
            .unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    };
    draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(
        expected
            .iter()
            .filter(|&&p| p == [146, 52, 64, 255])
            .count(),
        64 * 56
    );
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
    draw(a.device());
    unsafe {
        a.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = a.totals();
    assert_eq!(
        (t.frames, t.accepted_draws, t.uploads),
        (1, 4, 2),
        "{:?}",
        a.last_error()
    );
    let actual = finish_offscreen(&a).pixels().unwrap();
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!("scissor and culling compared={} diff={diff}", actual.len());
    assert_eq!(diff, 0);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_sampler_changes() {
    use std::ptr::{null, null_mut};
    use windows::Win32::Foundation::RECT;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut image = None;
    unsafe {
        native
            .CreateTexture(
                2,
                2,
                1,
                0,
                D3DFMT_A8R8G8B8,
                D3DPOOL_MANAGED,
                &mut image,
                null_mut(),
            )
            .unwrap();
    }
    let image = image.unwrap();
    let mut map = D3DLOCKED_RECT::default();
    unsafe {
        image.LockRect(0, &mut map, null(), 0).unwrap();
        assert!(!map.pBits.is_null() && map.Pitch >= 8);
        for (row, data) in [[0xffaf123eu32, 0xff546790], [0xff12bc4f, 0xff81ba01]]
            .iter()
            .enumerate()
        {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                map.pBits.cast::<u8>().add(row * map.Pitch as usize),
                8,
            );
        }
        image.UnlockRect(0).unwrap();
    }
    let draw = |d: &IDirect3DDevice9| unsafe {
        begin_native(d);
        d.SetTexture(0, &image).unwrap();
        for (op, a, b) in [
            (D3DTSS_COLOROP, D3DTSS_COLORARG1, D3DTSS_COLORARG2),
            (D3DTSS_ALPHAOP, D3DTSS_ALPHAARG1, D3DTSS_ALPHAARG2),
        ] {
            d.SetTextureStageState(0, op, D3DTOP_MODULATE.0 as u32)
                .unwrap();
            d.SetTextureStageState(0, a, D3DTA_TEXTURE).unwrap();
            d.SetTextureStageState(0, b, D3DTA_DIFFUSE).unwrap();
        }
        let points = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
            [
                (x - 0.5).to_bits(),
                (y - 0.5).to_bits(),
                0.25f32.to_bits(),
                1f32.to_bits(),
                u32::MAX,
                (x / 64. - 0.5).to_bits(),
                (y / 32. - 0.5).to_bits(),
            ]
        });
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for i in 0..16 {
            let origin = ((i % 4) * 32, (i / 4) * 16);
            d.SetScissorRect(&RECT {
                left: origin.0,
                top: origin.1,
                right: origin.0 + 32,
                bottom: origin.1 + 16,
            })
            .unwrap();
            for (p, bit) in [(D3DSAMP_ADDRESSU, 4), (D3DSAMP_ADDRESSV, 8)] {
                d.SetSamplerState(
                    0,
                    p,
                    if i & bit == 0 {
                        D3DTADDRESS_WRAP
                    } else {
                        D3DTADDRESS_CLAMP
                    }
                    .0 as u32,
                )
                .unwrap();
            }
            for (p, bit) in [(D3DSAMP_MINFILTER, 1), (D3DSAMP_MAGFILTER, 2)] {
                d.SetSamplerState(
                    0,
                    p,
                    if i & bit == 0 {
                        D3DTEXF_LINEAR
                    } else {
                        D3DTEXF_POINT
                    }
                    .0 as u32,
                )
                .unwrap();
            }
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                .unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    };
    draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
    draw(a.device());
    unsafe {
        a.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = a.totals();
    assert_eq!(
        (t.frames, t.accepted_draws, t.uploads),
        (1, 16, 2),
        "{:?}",
        a.last_error()
    );
    let pixels = finish_offscreen(&a).pixels().unwrap();
    let errors = pixels.iter().zip(&expected).filter(|(p, q)| p != q).count();
    let max = pixels
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap();
    println!("samplers compared={} diff={errors} max={max}", pixels.len());
    assert!(max <= 1);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_unlit_no_color() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let quad = [
        [-0.5f32, 0.5, 0.25],
        [0.5, 0.5, 0.25],
        [0.5, -0.5, 0.25],
        [-0.5, -0.5, 0.25],
    ];
    let render = |d: &IDirect3DDevice9| unsafe {
        begin_native(d);
        d.SetFVF(D3DFVF_XYZ).unwrap();
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, quad.as_ptr().cast(), 12)
            .unwrap();
        d.EndScene().unwrap();
    };
    render(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected.iter().filter(|&&p| p == [255; 4]).count(), 2048);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
    render(a.device());
    unsafe {
        a.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let actual = finish_offscreen(&a).pixels().unwrap();
    assert_eq!(
        actual.iter().zip(&expected).filter(|(p, q)| p != q).count(),
        0
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_declarations() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let field = |offset, ty: D3DDECLTYPE, usage: D3DDECLUSAGE, index| D3DVERTEXELEMENT9 {
        Stream: 0,
        Offset: offset,
        Type: ty.0 as u8,
        Method: 0,
        Usage: usage.0 as u8,
        UsageIndex: index,
    };
    let end = D3DVERTEXELEMENT9 {
        Stream: 255,
        Type: D3DDECLTYPE_UNUSED.0 as u8,
        ..Default::default()
    };
    let layout = [
        field(0, D3DDECLTYPE_FLOAT3, D3DDECLUSAGE_POSITION, 0),
        field(12, D3DDECLTYPE_FLOAT3, D3DDECLUSAGE_NORMAL, 0),
        field(24, D3DDECLTYPE_FLOAT2, D3DDECLUSAGE_TEXCOORD, 0),
        field(32, D3DDECLTYPE_D3DCOLOR, D3DDECLUSAGE_COLOR, 0),
        field(36, D3DDECLTYPE_FLOAT2, D3DDECLUSAGE_TEXCOORD, 1),
        end,
    ];
    let points = [[-0.5f32, 0.5], [0.5, 0.5], [0.5, -0.5], [-0.5, -0.5]];
    let data = points.map(|[x, y]| {
        [
            x.to_bits(),
            y.to_bits(),
            0.25f32.to_bits(),
            0,
            0,
            1f32.to_bits(),
            0.125f32.to_bits(),
            0.25f32.to_bits(),
            0xff4a728fu32,
            0,
            0,
        ]
    });
    // SAFETY: a single interleaved stream, four records with a packed color
    // after TEXCOORD0. The second UV set is unused by the single active stage.
    let draw = |d: &IDirect3DDevice9| unsafe {
        begin_native(d);
        let decl = d.CreateVertexDeclaration(layout.as_ptr()).unwrap();
        d.SetVertexDeclaration(&decl).unwrap();
        let mut fvf = 0;
        d.GetFVF(&mut fvf).unwrap();
        println!("explicit declaration driver fvf={fvf:#X}");
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, data.as_ptr().cast(), 44)
            .unwrap();
        d.EndScene().unwrap();
    };
    draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(
        expected
            .iter()
            .filter(|&&p| p == [74, 114, 143, 255])
            .count(),
        2048
    );
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(3).unwrap().into()).unwrap();
    draw(a.device());
    unsafe {
        a.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    assert_eq!(a.totals().frames, 1, "{:?}", a.last_error());
    let actual = finish_offscreen(&a).pixels().unwrap();
    assert_eq!(
        actual.iter().zip(&expected).filter(|(p, q)| p != q).count(),
        0
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_write_only_dynamic() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::dynamic_geometry(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert!(
        expected
            .chunks_exact(128)
            .all(|row| row[..64].iter().all(|&p| p == [136, 33, 68, 255])
                && row[64..].iter().all(|&p| p == [20, 201, 56, 255]))
    );
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let a = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = a.device();
    common::dynamic_geometry(d);
    let replayed = read_back_buffer(d).unwrap();
    assert_eq!(a.totals().replayed_draws, 2, "{:?}", a.last_error());
    assert_eq!(
        replayed
            .iter()
            .zip(&expected)
            .filter(|(p, q)| p != q)
            .count(),
        0
    );
    common::dynamic_geometry(d);
    unsafe {
        d.Present(null(), null(), HWND::default(), null()).unwrap();
    }
    let actual = finish_offscreen(&a).pixels().unwrap();
    let t = a.totals();
    println!("dynamic geometry {t:?}");
    assert_eq!((t.frames, t.accepted_draws, t.rejected_draws), (1, 4, 0));
    assert_eq!(
        actual.iter().zip(&expected).filter(|(p, q)| p != q).count(),
        0
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_replay_keeps_previous_pose() {
    use windows_numerics::Matrix4x4;
    let host = hidden_window();
    let native = common::device9_processing(
        host.0,
        [128, 64],
        D3DMULTISAMPLE_NONE,
        D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
    )
    .unwrap();
    joint_scene(&native, true, 0.5);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let adapter = device9::Adapter::new(&native, gpu, Executor::new(2).unwrap().into()).unwrap();
    let d = adapter.device();
    joint_scene(d, true, 0.5);
    let changed = Matrix4x4 {
        M11: 1.,
        M22: 1.,
        M33: 1.,
        M44: 1.,
        M41: -1.,
        ..Default::default()
    };
    let joint = D3DTRANSFORMSTATETYPE(256 + 7);
    unsafe {
        d.SetTransform(joint, &changed).unwrap();
    }
    let actual = read_back_buffer(d).unwrap();
    assert_eq!(adapter.totals().replayed_draws, 1);
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!("pose replay compared={} diff={diff}", actual.len());
    assert_eq!(diff, 0);
    let mut current = Matrix4x4::default();
    unsafe {
        d.GetTransform(joint, &mut current).unwrap();
    }
    assert_eq!(current, changed);
    adapter.close().unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_parallel_skin_groups() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9_processing(
        host.0,
        [128, 64],
        D3DMULTISAMPLE_NONE,
        D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
    )
    .unwrap();
    common::skin_groups(&native);
    let reference = read_back_buffer(&native).unwrap();
    assert_eq!(
        reference.iter().filter(|p| p[1] == 127).count(),
        192 * 6 * 4
    );
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let adapter = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = adapter.device();
    common::skin_groups(d);
    unsafe {
        d.Present(null(), null(), HWND::default(), null()).unwrap();
    }
    let t = adapter.totals();
    println!("skin_groups vertices=294912 {t:?}");
    assert_eq!((t.frames, t.accepted_draws, t.uploads), (1, 192, 1));
    assert_eq!(adapter.last_lookup().items, 1);
    assert_eq!(adapter.last_assembly().items, 192);
    assert!(adapter.last_assembly().scheduled);
    let actual = finish_offscreen(&adapter).pixels().unwrap();
    let diff = actual
        .iter()
        .zip(&reference)
        .filter(|(p, q)| p != q)
        .count();
    println!("skin_groups compared={} diff={diff}", actual.len());
    assert_eq!(diff, 0);
}

fn joint_scene(device: &IDirect3DDevice9, indexed: bool, offset: f32) {
    use windows_numerics::Matrix4x4;
    let (a, b) = if indexed { (3u8, 7u8) } else { (0u8, 1u8) };
    let fvf = D3DFVF_DIFFUSE
        | if indexed {
            D3DFVF_XYZB2 | D3DFVF_LASTBETA_UBYTE4
        } else {
            D3DFVF_XYZB1
        };
    let mut data = Vec::new();
    for [x, y, weight] in [
        [-0.5f32, 0.5, 0.75],
        [0.5, 0.5, 0.25],
        [0.5, -0.5, 0.25],
        [-0.5, -0.5, 0.75],
    ] {
        data.extend([x, y, 0.25, weight].into_iter().flat_map(f32::to_le_bytes));
        if indexed {
            data.extend_from_slice(&[a, b, 0, 0]);
        }
        data.extend_from_slice(&0xffa36411u32.to_le_bytes());
    }
    // SAFETY: both layouts describe a complete four-vertex triangle fan with
    // two affine world matrices, one explicit weight and one inferred weight.
    unsafe {
        begin_native(device);
        device.SetFVF(fvf).unwrap();
        device
            .SetRenderState(D3DRS_VERTEXBLEND, D3DVBF_1WEIGHTS.0 as u32)
            .unwrap();
        device
            .SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, u32::from(indexed))
            .unwrap();
        for (index, x) in [(a, -0.25), (b, offset)] {
            let transform = Matrix4x4 {
                M11: 1.,
                M22: 1.,
                M33: 1.,
                M44: 1.,
                M41: x,
                ..Default::default()
            };
            device
                .SetTransform(D3DTRANSFORMSTATETYPE(256 + i32::from(index)), &transform)
                .unwrap();
        }
        device
            .DrawPrimitiveUP(
                D3DPT_TRIANGLEFAN,
                2,
                data.as_ptr().cast(),
                if indexed { 24 } else { 20 },
            )
            .unwrap();
        device.EndScene().unwrap();
        device
            .SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 0)
            .unwrap();
        device.SetRenderState(D3DRS_VERTEXBLEND, 0).unwrap();
    }
}

#[test]
#[ignore = "requires a desktop and physical D3D9 and D3D11 devices"]
fn hardware_ordinary_blended_matrices() {
    use std::ptr::null;
    let host = hidden_window();
    let native = common::device9_processing(
        host.0,
        [128, 64],
        D3DMULTISAMPLE_NONE,
        D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
    )
    .unwrap();
    for indexed in [false, true] {
        joint_scene(&native, indexed, 0.5);
        let reference = read_back_buffer(&native).unwrap();
        let coverage = reference.iter().filter(|p| p[0] == 163).count();
        assert_eq!(coverage, 2816);
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let adapter =
            device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        let d = adapter.device();
        for (offset, uploads) in [(0.25, 1), (0.25, 1), (0.5, 2)] {
            joint_scene(d, indexed, offset);
            unsafe {
                d.Present(null(), null(), HWND::default(), null()).unwrap();
            }
            assert_eq!(
                adapter.totals().uploads,
                uploads,
                "{:?}",
                adapter.last_error()
            );
        }
        adapter.close().unwrap();
        let start = std::time::Instant::now();
        let mut output = loop {
            if let Some((gpu, progress)) = adapter.finish().unwrap() {
                assert_eq!(progress.completed, 3);
                break gpu;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(8));
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        let pixels = output.pixels().unwrap();
        let differences = pixels
            .iter()
            .zip(&reference)
            .filter(|(p, q)| p != q)
            .count();
        println!(
            "skin indexed={indexed} coverage={coverage} compared={} differences={differences}",
            pixels.len()
        );
        assert_eq!(differences, 0);
    }
}

#[test]
fn warp_multisample_resolves_before_readback_and_resize() {
    assert!(Renderer::with_samples(Driver::Warp, 64, 32, 3).is_err());
    let mut gpu = Renderer::with_samples(Driver::Warp, 64, 32, 4).unwrap();
    let pool = Executor::new(0).unwrap();
    let mesh = quad(&gpu.assets());
    for (w, h) in [(64, 32), (97, 53)] {
        gpu.resize(w, h).unwrap();
        assert_eq!(gpu.samples(), 4);
        let color = [42, 113, 193, 240];
        let frame = Frame {
            draws: vec![sample(&mesh, 0.5, color, Blend::Opaque)],
            ..Default::default()
        };
        gpu.draw(&frame, &pool).unwrap();
        let image = gpu.pixels().unwrap();
        assert_eq!(image.len(), (w * h) as usize);
        assert!(
            image
                .iter()
                .all(|p| p.iter().zip(color).all(|(&x, y)| x.abs_diff(y) <= 1)),
            "{:?}",
            image[0]
        );
    }
}

#[test]
#[ignore = "requires hardware MSAA 2x and a Windows desktop"]
fn hardware_ordinary_msaa_ultrawide() {
    use std::{
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
    let host = common::hidden_window_size(3440, 1440);
    let native = common::device9_mode(host.0, [3440, 1440], D3DMULTISAMPLE_2_SAMPLES).unwrap();
    let triangle = [[6.5f32, 5.5], [3422.5, 1398.5], [140.5, 1386.5]].map(|[x, y]| {
        [
            x.to_bits(),
            y.to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            u32::MAX,
            0,
            0,
        ]
    });
    let draw = |d: &IDirect3DDevice9| unsafe {
        begin_native(d);
        d.DrawPrimitiveUP(D3DPT_TRIANGLELIST, 1, triangle.as_ptr().cast(), 28)
            .unwrap();
        d.EndScene().unwrap();
    };
    draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    let mut gpu = Renderer::new(Driver::Hardware, 3440, 1440).unwrap();
    let pool = std::sync::Arc::new(Executor::new(7).unwrap());
    assert!(device9::Adapter::new(&native, gpu, pool.clone()).is_err());
    let api = device9::Adapter::windowed_with_options(
        &native,
        pool,
        device9::WindowOptions {
            ambient: 65,
            ..Default::default()
        },
    )
    .unwrap();
    let mut original = D3DPRESENT_PARAMETERS::default();
    unsafe {
        native
            .GetSwapChain(0)
            .unwrap()
            .GetPresentParameters(&mut original)
            .unwrap();
    }
    // Alternate size and sample count independently, keeping one worker.
    for (width, height, samples) in [
        (3440, 1440, D3DMULTISAMPLE_2_SAMPLES),
        (3440, 1440, D3DMULTISAMPLE_NONE),
        (128, 64, D3DMULTISAMPLE_NONE),
        (128, 64, D3DMULTISAMPLE_2_SAMPLES),
    ] {
        draw(api.device());
        unsafe {
            api.device()
                .Present(null(), null(), host.0, null())
                .unwrap();
            let mut mode = D3DPRESENT_PARAMETERS {
                BackBufferWidth: width,
                BackBufferHeight: height,
                MultiSampleType: samples,
                ..original
            };
            api.device().Reset(&mut mode).unwrap();
        }
    }
    unsafe {
        api.device().Reset(&mut original).unwrap();
    }
    draw(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    assert_eq!(api.totals().frames, 5, "{:?}", api.last_error());
    assert_eq!(api.totals().native_frames, 0);
    api.close().unwrap();
    let start = Instant::now();
    loop {
        if let Some((output, progress)) = api.finish().unwrap() {
            assert_eq!(progress.rendered, 5);
            assert_eq!(output.size(), [3440, 1440]);
            gpu = output;
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        unsafe {
            PeekMessageW(&mut MSG::default(), null_mut(), 0, 0, PM_NOREMOVE);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(gpu.samples(), 2);
    let pixels = gpu.pixels().unwrap();
    let diff = pixels.iter().zip(&expected).filter(|(p, q)| p != q).count();
    let edge = pixels.iter().filter(|p| p[0] != 0 && p[0] != 255).count();
    let max = pixels
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap();
    println!(
        "MSAA2 compared={} edge={edge} diff={diff} max={max}",
        pixels.len()
    );
    if let Some((a, b)) = pixels.iter().zip(&expected).find(|(p, q)| p != q) {
        println!("edge D3D11={a:?} D3D9={b:?}");
    }
    assert!(edge > 1000);
    assert!(max <= 1);
    gpu.detach_window();
    gpu.resize(128, 64).unwrap();
    assert_eq!(gpu.samples(), 2);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_replay_keeps_previous_texture() {
    use windows::core::Interface;
    let host = hidden_window();
    let device = common::device9(host.0).unwrap();
    buffered_scene(&device, 0);
    let expected = read_back_buffer(&device).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let adapter = device9::Adapter::new(&device, gpu, Executor::new(1).unwrap().into()).unwrap();
    let d = adapter.device();
    buffered_scene(d, 0);
    // SAFETY: the test texture is a 2x2 managed BGRA surface. Update it after
    // both draws, then force a native readback before presentation.
    unsafe {
        let tex = d
            .GetTexture(0)
            .unwrap()
            .cast::<IDirect3DTexture9>()
            .unwrap();
        let mut map = D3DLOCKED_RECT::default();
        tex.LockRect(0, &mut map, std::ptr::null(), 0).unwrap();
        assert!(!map.pBits.is_null() && map.Pitch >= 8);
        for y in 0..2 {
            std::ptr::write_bytes(map.pBits.cast::<u8>().add(y * map.Pitch as usize), 0, 8);
        }
        tex.UnlockRect(0).unwrap();
        let output = read_back_buffer(d).unwrap();
        assert_eq!(
            output.iter().zip(&expected).filter(|(p, q)| p != q).count(),
            0
        );
        assert_eq!(
            d.GetTexture(0)
                .unwrap()
                .cast::<IDirect3DTexture9>()
                .unwrap(),
            tex
        );
    }
    assert_eq!(adapter.totals().replayed_draws, 2);
    adapter.close().unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_dense_instances() {
    use std::{ptr::null, time::Instant};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::instanced_scene(&native, 5303);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let mut capture_us = Vec::new();
    let mut submit_us = Vec::new();
    let mut owner_us = Vec::new();
    for frame in 1..=24 {
        let start = Instant::now();
        common::instanced_scene(api.device(), 5303);
        let captured = start.elapsed();
        let pending = api.pending_state_blocks();
        let start = Instant::now();
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let present = start.elapsed();
        let t = api.totals();
        if frame > 3 {
            capture_us.push(captured.as_micros());
            submit_us.push(present.as_micros());
            owner_us.push((captured + present).as_micros());
        }
        assert_eq!(
            (t.frames, t.native_frames, t.accepted_draws, t.uploads),
            (frame, 0, 5304 * frame, 2),
            "{:?}",
            api.last_error()
        );
        assert!(pending <= 2);
        assert_eq!(api.last_lookup().items, 2);
        assert_eq!(api.last_assembly().items, 5304);
        assert!(api.last_assembly().scheduled);
        let deadline = Instant::now() + std::time::Duration::from_secs(8);
        while api.progress().unwrap().completed != frame {
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let progress = api.progress().unwrap();
        let stats = progress.latest.unwrap().unwrap();
        assert_eq!(stats.draws, 2);
        assert_eq!(stats.preparation.items, 5304);
        assert!(stats.preparation.scheduled);
        assert_eq!(progress.preparation.items, frame * 5304);
        if frame == 24 {
            println!("dense assembly {:?}", api.last_assembly());
            println!(
                "dense work {:?} draws={}",
                progress.preparation, stats.draws
            );
        }
    }
    capture_us.sort_unstable();
    submit_us.sort_unstable();
    owner_us.sort_unstable();
    println!(
        "dense capture_us={} submit_us={} owner_us={} p95_us={}",
        capture_us[10], submit_us[10], owner_us[10], owner_us[19]
    );
    let mut gpu = finish_offscreen(&api);
    let actual = gpu.pixels().unwrap();
    assert_eq!(actual.len(), expected.len());
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!("dense pixels={} diff={diff}", actual.len());
    assert_eq!(diff, 0);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_reset_retries_and_resumes() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let expected = common::reference_image(host.0, &screen_vertices()).unwrap();
    let api = device9::Adapter::windowed(&native, Executor::new(1).unwrap().into()).unwrap();
    common::reset_sequence(api.device());
    let t = api.totals();
    println!("reset {t:?} {:?}", api.last_error());
    assert_eq!((t.frames, t.native_frames, t.uploads), (3, 0, 3));
    let mut gpu = finish_offscreen(&api);
    assert_eq!(gpu.size(), [128, 64]);
    assert_eq!(
        gpu.pixels()
            .unwrap()
            .iter()
            .zip(expected)
            .filter(|(p, q)| **p != *q)
            .count(),
        0
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_reset_other_window_reverts_to_native() {
    use std::ptr::null;
    let host = hidden_window();
    let other = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut params = D3DPRESENT_PARAMETERS::default();
    unsafe {
        native
            .GetSwapChain(0)
            .unwrap()
            .GetPresentParameters(&mut params)
            .unwrap();
    }
    let api = device9::Adapter::windowed(&native, Executor::new(1).unwrap().into()).unwrap();
    let d = api.device();
    let draw = || {
        begin_native(d);
        unsafe {
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, screen_vertices().as_ptr().cast(), 28)
                .unwrap();
            d.EndScene().unwrap();
            d.Present(null(), null(), HWND::default(), null()).unwrap();
        }
    };
    draw();
    params.hDeviceWindow = other.0;
    unsafe { d.Reset(&mut params).unwrap() }
    draw();
    assert_eq!((api.totals().frames, api.totals().native_frames), (1, 1));
    api.close().unwrap();
    let start = std::time::Instant::now();
    loop {
        if api.finish().unwrap().is_some() {
            break;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(8));
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}
