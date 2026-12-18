use super::{common, finish_offscreen, hidden_window, read_back_buffer};
use samp_stabilizer::{executor::Executor, renderer::*};
use std::ptr::null;
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::HWND, Graphics::Direct3D9::*};

fn show(d: &IDirect3DDevice9) {
    unsafe {
        d.Present(null(), null(), HWND::default(), null()).unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_render_texture_inputs() {
    for (samples, mode) in [
        (1, D3DMULTISAMPLE_NONE),
        (2, D3DMULTISAMPLE_2_SAMPLES),
        (4, D3DMULTISAMPLE_4_SAMPLES),
    ] {
        let host = hidden_window();
        let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
        common::targets::draw(&native);
        let reference = read_back_buffer(&native).unwrap();
        assert_eq!(reference[0], [7, 0, 7, 155]);
        assert_eq!(reference[64], [7, 0, 47, 255]);
        let gpu = Renderer::with_samples(Driver::Hardware, 128, 64, samples).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        let d = api.device();
        let images = common::targets::Images::new(d);
        for n in 1..=7 {
            images.produce(d, n as u32, n == 1);
            images.present_scene(d);
            show(d);
            let totals = api.totals();
            println!(
                "texture targets samples={samples} {totals:?} {:?}",
                api.last_error()
            );
            assert_eq!(
                (
                    totals.frames,
                    totals.native_frames,
                    totals.accepted_draws,
                    totals.replayed_draws
                ),
                (n, 0, 2 * n, 0)
            );
            let deadline = Instant::now() + Duration::from_secs(8);
            while api.progress().unwrap().completed != n {
                assert!(Instant::now() < deadline, "{:?}", api.progress());
                std::thread::sleep(Duration::from_millis(1));
            }
            let p = api.progress().unwrap();
            assert!(p.latest.as_ref().unwrap().is_ok(), "{p:?}");
            assert_eq!(
                (p.texture_passes, p.texture_draws, p.passes),
                (n * 2, n * 2, n)
            );
            assert_eq!(api.last_quad_work().items, 128);
            assert_eq!(totals.uploads, 6);
        }
        let pixels = finish_offscreen(&api).pixels().unwrap();
        let diff = pixels
            .iter()
            .zip(&reference)
            .filter(|(p, q)| p != q)
            .count();
        println!(
            "render textures samples={samples} pixels={} differences={diff} first={:?} other={:?}",
            pixels.len(),
            pixels[0],
            pixels[64]
        );
        assert_eq!(pixels.len(), 8192);
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_render_texture_chain() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let reference = common::targets::Images::new(&native);
    reference.chain(&native, 65);
    reference.finish_chain(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[8], [172, 81, 65, 255]);
    assert_eq!(expected[72], [50, 65, 127, 255]);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    let images = common::targets::Images::new(d);
    api.set_frame_limit(30).unwrap();
    for phase in 1..=65 {
        images.chain(d, phase);
        images.finish_chain(d);
        show(d);
    }
    let totals = api.totals();
    assert_eq!(
        (totals.frames, totals.native_frames, totals.accepted_draws),
        (65, 0, 65),
        "{totals:?} {:?}",
        api.last_error()
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    while api.progress().unwrap().completed != 65 {
        assert!(Instant::now() < deadline, "{:?}", api.progress());
        std::thread::sleep(Duration::from_millis(1));
    }
    let p = api.progress().unwrap();
    assert!(p.latest.as_ref().unwrap().is_ok(), "{p:?}");
    assert_eq!(p.texture_passes, p.passes * 3);
    assert_eq!(p.texture_draws, p.passes * 4);
    let pixels = finish_offscreen(&api).pixels().unwrap();
    let diff = pixels.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "texture chain submitted=65 rendered={} replaced={} passes={} pixels={} differences={diff}",
        p.rendered,
        p.replaced,
        p.texture_passes,
        pixels.len()
    );
    assert_eq!(pixels.len(), 8192);
    assert_eq!(diff, 0);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_render_texture_mutation_and_native_reads() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let reference = common::targets::Images::new(&native);
    reference.chain(&native, 51);
    reference.finish_chain(&native);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    let images = common::targets::Images::new(d);
    for mode in 0..5 {
        images.chain(d, 51);
        // SAFETY: the source remains valid. Reattach and overwrite an
        // earlier input, or overwrite the final output through its surface.
        unsafe {
            if mode == 1 {
                let back = d.GetRenderTarget(0).unwrap();
                d.SetRenderTarget(0, &images.0[0].GetSurfaceLevel(0).unwrap())
                    .unwrap();
                d.Clear(0, null(), D3DCLEAR_TARGET as u32, 0xffff8080, 1., 0)
                    .unwrap();
                d.SetRenderTarget(0, &back).unwrap();
            }
            if mode == 2 {
                d.ColorFill(&images.0[2].GetSurfaceLevel(0).unwrap(), null(), 0xff00bbee)
                    .unwrap();
            }
        }
        images.finish_chain(d);
        if mode == 3 {
            // A write after recording the main draw must replay that draw
            // against its old texture before the new contents take effect.
            unsafe {
                d.ColorFill(&images.0[2].GetSurfaceLevel(0).unwrap(), null(), 0xff00bbee)
                    .unwrap();
            }
        }
        if mode < 4 {
            let pixels = read_back_buffer(d).unwrap();
            if mode == 2 {
                assert!(pixels.iter().all(|p| *p == [0, 187, 238, 255]));
            } else {
                assert!(pixels == expected);
            }
        }
        show(d);
    }
    let t = api.totals();
    assert_eq!(
        (
            t.frames,
            t.native_frames,
            t.replayed_draws,
            t.rejected_draws
        ),
        (1, 4, 2, 2),
        "{t:?}"
    );
    assert!(finish_offscreen(&api).pixels().unwrap() == expected);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_render_texture_reset() {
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
    common::targets::draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    let api = device9::Adapter::windowed(&native, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    // Only the adapter still holds the default-pool surfaces when Reset starts.
    common::targets::Images::new(d).produce(d, 42, false);
    unsafe { d.Reset(&mut params).unwrap() };
    common::targets::draw(d);
    show(d);
    let t = api.totals();
    assert_eq!(
        (t.frames, t.native_frames),
        (1, 0),
        "{t:?} {:?}",
        api.last_error()
    );
    assert!(finish_offscreen(&api).pixels().unwrap() == expected);
}

fn depth_target(d: &IDirect3DDevice9) {
    let images = common::targets::Images::new(d);
    let mut depth = None;
    // SAFETY: single-sample depth matches the local target. Each draw
    // provides four float3 positions followed by one packed diffuse colour.
    unsafe {
        let back = d.GetRenderTarget(0).unwrap();
        d.CreateDepthStencilSurface(
            16,
            16,
            D3DFMT_D24S8,
            D3DMULTISAMPLE_NONE,
            0,
            true,
            &mut depth,
            std::ptr::null_mut(),
        )
        .unwrap();
        d.SetRenderTarget(0, &images.0[2].GetSurfaceLevel(0).unwrap())
            .unwrap();
        d.SetDepthStencilSurface(depth.as_ref().unwrap()).unwrap();
        common::begin_native(d);
        d.SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE).unwrap();
        d.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
        let clear = || {
            d.Clear(0, null(), D3DCLEAR_ZBUFFER as u32, 0, 1., 0)
                .unwrap()
        };
        let draw = |l: f32, r: f32, z: f32, c: u32| {
            let v = [[l, -1.], [l, 1.], [r, 1.], [r, -1.]]
                .map(|[x, y]| [x.to_bits(), y.to_bits(), z.to_bits(), c]);
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, v.as_ptr().cast(), 16)
                .unwrap();
        };
        clear();
        draw(-1., 1., 0.125, 0xff119933);
        clear();
        draw(-1., 0., 0.25, 0xffbb2244);
        draw(-1., 1., 0.75, 0xff3355aa);
        d.EndScene().unwrap();
        d.SetDepthStencilSurface(None).unwrap();
        d.SetRenderTarget(0, &back).unwrap();
    }
    images.finish_chain(d);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_render_texture_depth() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    depth_target(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[18], [187, 34, 68, 255]);
    assert_eq!(expected[94], [51, 85, 170, 255]);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    depth_target(api.device());
    show(api.device());
    let t = api.totals();
    assert_eq!(
        (t.frames, t.native_frames, t.accepted_draws),
        (1, 0, 1),
        "{t:?} {:?}",
        api.last_error()
    );
    let actual = finish_offscreen(&api).pixels().unwrap();
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!("texture depth pixels={} differences={diff}", actual.len());
    assert_eq!(actual.len(), 8192);
    assert_eq!(diff, 0);
}
