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
#[path = "../examples/common/mod.rs"]
mod common;
use common::{device9ex, hidden_window, read_back_buffer};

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

const SCREEN: u32 = D3DFVF_XYZRHW | D3DFVF_DIFFUSE | D3DFVF_TEX1;
fn screen_vertices() -> Vec<u8> {
    let mut out = Vec::new();
    for (x, y, color) in [
        (12.5f32, 8.5f32, 0xffff0000u32),
        (109.5, 8.5, 0xff00ff00),
        (109.5, 47.5, 0xff0000ff),
        (12.5, 47.5, 0xffe6d5bd),
    ] {
        for value in [
            x.to_bits(),
            y.to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            color,
            0,
            0,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    out
}

fn reference_image(window: HWND, vertices: &[u8]) -> windows::core::Result<Vec<[u8; 4]>> {
    use std::ptr::null;
    assert_eq!(vertices.len(), 4 * 28);
    // SAFETY: the hardware test owns the hidden window, device and complete FVF
    // records. All D3D9 operations run on the window thread.
    unsafe {
        let d3d = Direct3DCreate9(D3D_SDK_VERSION).expect("D3D9 runtime");
        let mut settings = D3DPRESENT_PARAMETERS {
            BackBufferWidth: 128,
            BackBufferHeight: 64,
            BackBufferFormat: D3DFMT_A8R8G8B8,
            BackBufferCount: 1,
            hDeviceWindow: window,
            Windowed: true.into(),
            SwapEffect: D3DSWAPEFFECT_DISCARD,
            PresentationInterval: D3DPRESENT_INTERVAL_IMMEDIATE as u32,
            ..Default::default()
        };
        let mut device = None;
        d3d.CreateDevice(
            0,
            D3DDEVTYPE_HAL,
            window,
            D3DCREATE_HARDWARE_VERTEXPROCESSING as u32,
            &mut settings,
            &mut device,
        )?;
        let device = device.unwrap();
        device.SetFVF(SCREEN)?;
        device.SetRenderState(D3DRS_LIGHTING, 0)?;
        device.SetRenderState(D3DRS_CULLMODE, D3DCULL_NONE.0 as u32)?;
        device.SetRenderState(D3DRS_ZENABLE, 0)?;
        device.SetTextureStageState(0, D3DTSS_COLOROP, D3DTOP_SELECTARG1.0 as u32)?;
        device.SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_DIFFUSE)?;
        device.SetTextureStageState(0, D3DTSS_ALPHAOP, D3DTOP_SELECTARG1.0 as u32)?;
        device.SetTextureStageState(0, D3DTSS_ALPHAARG1, D3DTA_DIFFUSE)?;
        device.Clear(0, null(), D3DCLEAR_TARGET as u32, 0xff000000, 1., 0)?;
        device.BeginScene()?;
        device.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, vertices.as_ptr().cast(), 28)?;
        device.EndScene()?;
        read_back_buffer(&device)
    }
}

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
