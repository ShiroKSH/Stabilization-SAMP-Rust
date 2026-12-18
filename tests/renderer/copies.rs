use super::{common, finish_offscreen, hidden_window, read_back_buffer};
use common::copies::*;
use samp_stabilizer::{executor::Executor, renderer::*};
use std::ptr::null;
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Direct3D9::*,
};

fn show(d: &IDirect3DDevice9) {
    unsafe {
        d.Present(null(), null(), HWND::default(), null()).unwrap();
    }
}

fn compare(actual: &[[u8; 4]], expected: &[[u8; 4]]) -> (usize, u8) {
    assert_eq!((actual.len(), expected.len()), (8192, 8192));
    let mut diff = 0;
    let mut max = 0;
    for (p, q) in actual.iter().zip(expected) {
        if p != q {
            diff += 1;
            for k in 0..4 {
                max = max.max(p[k].abs_diff(q[k]));
            }
        }
    }
    (diff, max)
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_copy_reuses_texture() {
    for (samples, mode) in [
        (1, D3DMULTISAMPLE_NONE),
        (2, D3DMULTISAMPLE_2_SAMPLES),
        (4, D3DMULTISAMPLE_4_SAMPLES),
    ] {
        let host = hidden_window();
        let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
        layers(&native);
        let reference = read_back_buffer(&native).unwrap();
        for (x, color) in [
            (0, [255, 0, 0, 170]),
            (32, [0, 0, 255, 187]),
            (64, [255, 0, 0, 170]),
            (80, [0, 0, 255, 187]),
            (96, [0, 255, 0, 204]),
        ] {
            assert_eq!(reference[x], color);
        }
        let gpu = Renderer::with_samples(Driver::Hardware, 128, 64, samples).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        let d = api.device();
        layers(d);
        show(d);
        let t = api.totals();
        println!("copy layers samples={samples} {t:?} {:?}", api.last_error());
        assert_eq!(
            (
                t.frames,
                t.native_frames,
                t.accepted_draws,
                t.replayed_draws
            ),
            (1, 0, 5, 4)
        );
        let actual = finish_offscreen(&api).pixels().unwrap();
        let (diff, max) = compare(&actual, &reference);
        println!("copy versions samples={samples} pixels=8192 differences={diff} max={max}");
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_copy_filter() {
    let rect = Some(RECT {
        left: 7,
        top: 5,
        right: 103,
        bottom: 53,
    });
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    for (size, from, filter, fmt) in [
        ([96, 48], rect, D3DTEXF_NONE, D3DFMT_A8R8G8B8),
        ([48, 24], rect, D3DTEXF_LINEAR, D3DFMT_A8R8G8B8),
        ([64, 32], None, D3DTEXF_POINT, D3DFMT_A8R8G8B8),
        ([48, 24], rect, D3DTEXF_POINT, D3DFMT_A8R8G8B8),
        ([128, 64], None, D3DTEXF_NONE, D3DFMT_X8R8G8B8),
        ([64, 32], None, D3DTEXF_LINEAR, D3DFMT_X8R8G8B8),
        ([73, 37], rect, D3DTEXF_LINEAR, D3DFMT_A8R8G8B8),
        ([160, 80], None, D3DTEXF_LINEAR, D3DFMT_A8R8G8B8),
        ([160, 80], None, D3DTEXF_POINT, D3DFMT_A8R8G8B8),
        ([48, 24], None, D3DTEXF_POINT, D3DFMT_A8R8G8B8),
        ([161, 81], rect, D3DTEXF_LINEAR, D3DFMT_A8R8G8B8),
        ([73, 84], None, D3DTEXF_LINEAR, D3DFMT_A8R8G8B8),
        ([145, 29], None, D3DTEXF_POINT, D3DFMT_A8R8G8B8),
    ] {
        if fmt == D3DFMT_X8R8G8B8 && size == [64, 32] && from.is_none() && filter == D3DTEXF_LINEAR
        {
            half(&native);
        } else {
            scaled(&native, &texture(&native, size, fmt), from, filter, 27);
        }
        let reference = read_back_buffer(&native).unwrap();
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        let d = api.device();
        let image = texture(d, size, fmt);
        scaled(d, &image, from, filter, 27);
        show(d);
        let t = api.totals();
        assert_eq!(
            (
                t.frames,
                t.native_frames,
                t.accepted_draws,
                t.replayed_draws
            ),
            (1, 0, 129, 128),
            "{t:?} {:?}",
            api.last_error()
        );
        let actual = finish_offscreen(&api).pixels().unwrap();
        let (diff, max) = compare(&actual, &reference);
        println!(
            "copy filter size={size:?} mode={} format={} pixels=8192 differences={diff} max={max} first={:?} ref={:?}",
            filter.0, fmt.0, actual[0], reference[0]
        );
        if filter == D3DTEXF_LINEAR {
            assert!(max <= 1, "{size:?} {from:?} {filter:?} {fmt:?}");
        } else {
            assert_eq!(diff, 0);
        }
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_copy_observation_and_budget() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    layers(&native);
    let expected = read_back_buffer(&native).unwrap();
    pattern(&native, 16);
    let source = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    layers(d);
    assert!(read_back_buffer(d).unwrap() == expected);
    show(d);
    assert_eq!(api.totals().replayed_draws, 5);
    let image = texture(d, [128, 64], D3DFMT_A8R8G8B8);
    // SAFETY: all copies are outside BeginScene and go to a local surface.
    // The first case covers only half. The fifth full copy exceeds the budget.
    unsafe {
        let back = d.GetRenderTarget(0).unwrap();
        let dst = image.GetSurfaceLevel(0).unwrap();
        for count in [1, 5, 4] {
            d.ColorFill(&dst, null(), 0xff55aa66).unwrap();
            pattern(d, 16);
            if count == 1 {
                let left = RECT {
                    left: 0,
                    top: 0,
                    right: 64,
                    bottom: 64,
                };
                let right = RECT {
                    left: 64,
                    top: 0,
                    right: 128,
                    bottom: 64,
                };
                d.StretchRect(&back, &left, &dst, &right, D3DTEXF_NONE)
                    .unwrap();
            } else {
                for _ in 0..count {
                    d.StretchRect(&back, null(), &dst, null(), D3DTEXF_NONE)
                        .unwrap();
                }
            }
            d.BeginScene().unwrap();
            panel(d, &image, 0., 128.);
            d.EndScene().unwrap();
            if count != 4 {
                let actual = read_back_buffer(d).unwrap();
                for (i, p) in actual.iter().enumerate() {
                    let expected = if count == 5 {
                        source[i]
                    } else if i % 128 < 64 {
                        [85, 170, 102, 255]
                    } else {
                        source[i - 64]
                    };
                    assert_eq!(*p, expected);
                }
            }
            show(d);
        }
    }
    let t = api.totals();
    println!("copy fallback {t:?}");
    assert_eq!(
        (t.frames, t.native_frames, t.replayed_draws),
        (1, 3, 5 + 3 * 128)
    );
    assert!(finish_offscreen(&api).pixels().unwrap() == source);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_copy_frame_replacement() {
    use std::time::{Duration, Instant};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let make = |d| texture(d, [64, 32], D3DFMT_X8R8G8B8);
    let n = 29;
    scaled(&native, &make(&native), None, D3DTEXF_LINEAR, n);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    api.set_frame_limit(24).unwrap();
    let d = api.device();
    let image = make(d);
    for phase in 1..=n {
        scaled(d, &image, None, D3DTEXF_LINEAR, phase);
        show(d);
    }
    let t = api.totals();
    assert_eq!(t.frames, u64::from(n), "{t:?} {:?}", api.last_error());
    let deadline = Instant::now() + Duration::from_secs(8);
    while api.progress().unwrap().completed != t.frames {
        assert!(Instant::now() < deadline, "{:?}", api.progress());
        std::thread::sleep(Duration::from_millis(1));
    }
    let p = api.progress().unwrap();
    assert!(p.latest.as_ref().unwrap().is_ok(), "{p:?}");
    assert_eq!(p.colour_copies, p.rendered);
    assert_eq!(p.rendered + p.replaced, t.frames);
    assert_eq!(t.replayed_draws, t.frames * 128);
    let actual = finish_offscreen(&api).pixels().unwrap();
    let (diff, max) = compare(&actual, &expected);
    println!(
        "copy replacement submitted={n} rendered={} replaced={} copies={} uploads={} pixels=8192 differences={diff} max={max}",
        p.rendered, p.replaced, p.colour_copies, t.uploads
    );
    assert_eq!(t.uploads, 2);
    assert_eq!(diff, 0);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_copy_texture_chain() {
    use std::time::{Duration, Instant};
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    patch(&native, 47);
    let expected = read_back_buffer(&native).unwrap();
    for (x, y, color) in [
        (1, 1, [101, 52, 172, 127]),
        (65, 1, [240, 49, 47, 170]),
        (112, 1, [17, 50, 205, 187]),
        (112, 32, [240, 49, 47, 170]),
        (122, 32, [17, 50, 205, 187]),
    ] {
        assert_eq!(expected[x + y * 128], color);
    }
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    api.set_frame_limit(30).unwrap();
    for phase in 1..=47 {
        patch(api.device(), phase);
        show(api.device());
    }
    let t = api.totals();
    println!("copy chain {t:?} {:?}", api.last_error());
    assert_eq!(
        (
            t.frames,
            t.accepted_draws,
            t.replayed_draws,
            t.native_frames
        ),
        (47, 94, 0, 0)
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    while api.progress().unwrap().completed != t.frames {
        assert!(Instant::now() < deadline, "{:?}", api.progress());
        std::thread::sleep(Duration::from_millis(1));
    }
    let p = api.progress().unwrap();
    assert!(p.latest.as_ref().unwrap().is_ok(), "{p:?}");
    assert_eq!(p.texture_passes, p.passes);
    assert_eq!(p.texture_draws, 2 * p.passes);
    assert_eq!(p.colour_copies, 3 * p.passes);
    let actual = finish_offscreen(&api).pixels().unwrap();
    let (diff, max) = compare(&actual, &expected);
    println!(
        "copy chain submitted=47 rendered={} replaced={} copies={} replays={} uploads={} pixels=8192 differences={diff} max={max}",
        p.rendered, p.replaced, p.colour_copies, t.replayed_draws, t.uploads
    );
    assert_eq!(diff, 0);
}

fn rewrite(d: &IDirect3DDevice9, read_first: bool) {
    use common::targets::face;
    let a = texture(d, [128, 64], D3DFMT_A8R8G8B8);
    let b = texture(d, [64, 64], D3DFMT_A8R8G8B8);
    // SAFETY: version one must remain available to native readers until
    // all deferred draws using it have completed. Both copies are in bounds.
    unsafe {
        let back = d.GetRenderTarget(0).unwrap();
        let dst = a.GetSurfaceLevel(0).unwrap();
        let temp = b.GetSurfaceLevel(0).unwrap();
        let left = RECT {
            left: 0,
            top: 0,
            right: 64,
            bottom: 64,
        };
        let right = RECT {
            left: 64,
            top: 0,
            right: 128,
            bottom: 64,
        };
        common::begin_native(d);
        face(d, 0., 0., 64., 64., 0x76123456);
        face(d, 64., 0., 64., 64., 0xee3300ca);
        d.EndScene().unwrap();
        d.StretchRect(&back, null(), &dst, null(), D3DTEXF_NONE)
            .unwrap();
        if read_first {
            d.StretchRect(&dst, &left, &temp, null(), D3DTEXF_NONE)
                .unwrap();
            d.BeginScene().unwrap();
            panel(d, &a, 0., 64.);
            d.EndScene().unwrap();
        } else {
            d.BeginScene().unwrap();
            face(d, 0., 0., 128., 64., 0xca892012);
            d.EndScene().unwrap();
            d.StretchRect(&back, &left, &temp, null(), D3DTEXF_NONE)
                .unwrap();
        }
        d.StretchRect(&temp, null(), &dst, &right, D3DTEXF_NONE)
            .unwrap();
        d.BeginScene().unwrap();
        panel(d, &a, 64., 64.);
        d.EndScene().unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_copy_preserves_native_and_gpu_versions() {
    for read_first in [true, false] {
        let host = hidden_window();
        let native = common::device9(host.0).unwrap();
        rewrite(&native, read_first);
        let expected = read_back_buffer(&native).unwrap();
        assert_eq!(
            expected[40],
            if read_first {
                [51, 0, 202, 238]
            } else {
                [137, 32, 18, 202]
            }
        );
        assert_eq!(expected[70], [18, 52, 86, 118]);
        assert_eq!(
            expected[105],
            if read_first {
                [18, 52, 86, 118]
            } else {
                [137, 32, 18, 202]
            }
        );
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        for observe in [true, false] {
            rewrite(api.device(), read_first);
            if observe {
                let read = read_back_buffer(api.device()).unwrap();
                assert_eq!(compare(&read, &expected), (0, 0));
            }
            show(api.device());
        }
        let t = api.totals();
        assert_eq!(
            (
                t.frames,
                t.accepted_draws,
                t.replayed_draws,
                t.native_frames
            ),
            (1, 8, 7, 1),
            "{t:?} {:?}",
            api.last_error()
        );
        let actual = finish_offscreen(&api).pixels().unwrap();
        let (diff, max) = compare(&actual, &expected);
        println!(
            "copy overwrite observed={read_first} replays={} pixels=8192 differences={diff} max={max}",
            t.replayed_draws
        );
        assert_eq!(diff, 0);
    }
}
