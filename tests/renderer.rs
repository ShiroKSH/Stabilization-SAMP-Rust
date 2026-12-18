use samp_stabilizer::{executor::Executor, renderer::*};
fn quad(assets: &Assets) -> Mesh {
    let corners = [[-1., -1., 0.], [1., -1., 0.], [1., 1., 0.], [-1., 1., 0.]];
    let vertices = corners.map(|position| Vertex {
        position,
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

#[test]
#[ignore = "requires a desktop session and physical D3D11 hardware"]
fn hardware_swap_chain() {
    use std::{
        ptr::null_mut,
        time::{Duration, Instant},
    };
    use windows::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    // SAFETY: this test owns a hidden static window and dispatches its messages
    // on this thread until after DXGI releases the swap chain.
    let window = unsafe {
        CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            windows_sys::w!("Renderer test"),
            WS_POPUP,
            0,
            0,
            128,
            64,
            null_mut(),
            null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    };
    assert!(!window.is_null());
    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            unsafe {
                DestroyWindow(self.0.0);
            }
        }
    }
    let host = Window(HWND(window));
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
