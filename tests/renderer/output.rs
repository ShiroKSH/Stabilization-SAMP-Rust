use super::{common, finish_offscreen, hidden_window, read_back_buffer};
use common::stencil::{attach, rect};
use samp_stabilizer::{executor::Executor, renderer::*};
use std::ptr::null;
use windows::Win32::{Foundation::HWND, Graphics::Direct3D9::*};

fn begin(d: &IDirect3DDevice9, initial: u8) {
    attach(d, D3DMULTISAMPLE_NONE);
    common::begin_native(d);
    unsafe {
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        d.Clear(
            0,
            null(),
            (D3DCLEAR_ZBUFFER | D3DCLEAR_STENCIL | D3DCLEAR_TARGET) as u32,
            0xc1234567,
            1.,
            u32::from(initial),
        )
        .unwrap();
        d.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ZFUNC, D3DCMP_LESSEQUAL.0 as u32)
            .unwrap();
        d.SetRenderState(D3DRS_COLORWRITEENABLE, 15).unwrap();
        d.SetRenderState(D3DRS_STENCILENABLE, 0).unwrap();
    }
}

fn compare(draw: impl Fn(&IDirect3DDevice9), expected_draws: u64) -> Vec<[u8; 4]> {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    draw(&native);
    let reference = read_back_buffer(&native).unwrap();
    let mut gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    gpu.set_occlusion(Occlusion::On);
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    draw(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = api.totals();
    assert_eq!(
        (t.frames, t.rejected_draws, t.accepted_draws),
        (1, 0, expected_draws),
        "{:?}",
        api.last_error()
    );
    let pixels = finish_offscreen(&api).pixels().unwrap();
    assert_eq!(pixels.len(), reference.len());
    if let Some((i, (a, b))) = pixels
        .iter()
        .zip(&reference)
        .enumerate()
        .find(|(_, (a, b))| a != b)
    {
        panic!("({},{}) {a:?} != {b:?}", i % 128, i / 128);
    }
    pixels
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_stencil_operations() {
    for (initial, write_mask) in [(0u8, 255u8), (255, 255), (0xa6, 0x33)] {
        let cases = [
            (D3DSTENCILOP_KEEP, initial),
            (D3DSTENCILOP_ZERO, 0),
            (D3DSTENCILOP_REPLACE, 0x4c),
            (D3DSTENCILOP_INCRSAT, initial.saturating_add(1)),
            (D3DSTENCILOP_DECRSAT, initial.saturating_sub(1)),
            (D3DSTENCILOP_INVERT, !initial),
            (D3DSTENCILOP_INCR, initial.wrapping_add(1)),
            (D3DSTENCILOP_DECR, initial.wrapping_sub(1)),
        ];
        for branch in [D3DRS_STENCILPASS, D3DRS_STENCILFAIL, D3DRS_STENCILZFAIL] {
            let pixels = compare(
                |d| {
                    begin(d, initial);
                    let set = |k, v| unsafe { d.SetRenderState(k, v).unwrap() };
                    set(D3DRS_STENCILENABLE, 1);
                    set(D3DRS_STENCILREF, 0x4c);
                    set(D3DRS_STENCILMASK, 255);
                    set(D3DRS_STENCILWRITEMASK, write_mask as u32);
                    set(D3DRS_COLORWRITEENABLE, 0);
                    set(
                        D3DRS_STENCILFUNC,
                        if branch == D3DRS_STENCILFAIL {
                            D3DCMP_NEVER
                        } else {
                            D3DCMP_ALWAYS
                        }
                        .0 as u32,
                    );
                    set(
                        D3DRS_ZFUNC,
                        if branch == D3DRS_STENCILZFAIL {
                            D3DCMP_NEVER
                        } else {
                            D3DCMP_ALWAYS
                        }
                        .0 as u32,
                    );
                    for (i, (op, _)) in cases.iter().enumerate() {
                        let x = i as u32 * 16;
                        set(branch, op.0 as u32);
                        rect(d, x, x + 16, 0.5, 0xffffffff, false);
                    }
                    set(branch, D3DSTENCILOP_KEEP.0 as u32);
                    set(D3DRS_COLORWRITEENABLE, 15);
                    set(D3DRS_ZENABLE, 0);
                    set(D3DRS_STENCILFUNC, D3DCMP_EQUAL.0 as u32);
                    set(D3DRS_STENCILWRITEMASK, 0);
                    for (i, (_, expected)) in cases.into_iter().enumerate() {
                        let x = i as u32 * 16;
                        set(
                            D3DRS_STENCILREF,
                            u32::from((initial & !write_mask) | (expected & write_mask)),
                        );
                        rect(d, x, x + 16, 0., 0xffde4822, false);
                    }
                    unsafe {
                        d.EndScene().unwrap();
                    }
                },
                16,
            );
            assert!(
                pixels.iter().all(|p| *p == [222, 72, 34, 255]),
                "initial={initial} branch={branch:?}"
            );
        }
    }
    println!(
        "stencil operations=8 branches=3 masks=3 pixels={} differences=0",
        9 * 8192
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_stencil_channels_and_depth_functions() {
    let pixels = compare(
        |d| {
            begin(d, 0);
            let set = |k, v| unsafe { d.SetRenderState(k, v).unwrap() };
            rect(d, 0, 128, 0.5, 0xc1234567, false);
            set(D3DRS_ZWRITEENABLE, 0);
            for mask in 0..16 {
                set(D3DRS_COLORWRITEENABLE, mask);
                rect(d, mask * 4, mask * 4 + 4, 0.25, 0x1678abed, false);
            }
            set(D3DRS_COLORWRITEENABLE, 15);
            for (i, func) in [
                D3DCMP_NEVER,
                D3DCMP_LESS,
                D3DCMP_EQUAL,
                D3DCMP_LESSEQUAL,
                D3DCMP_GREATER,
                D3DCMP_NOTEQUAL,
                D3DCMP_GREATEREQUAL,
                D3DCMP_ALWAYS,
            ]
            .into_iter()
            .enumerate()
            {
                set(D3DRS_ZFUNC, func.0 as u32);
                let x = 64 + i as u32 * 8;
                for (j, z) in [0.25, 0.5, 0.75].into_iter().enumerate() {
                    let left = x + j as u32 * 2;
                    rect(d, left, left + 2, z, 0xff89fa56, false);
                }
            }
            unsafe {
                d.EndScene().unwrap();
            }
        },
        41,
    );
    for mask in 0..16 {
        let foreground = [0x78, 0xab, 0xed, 0x16];
        let base = [0x23, 0x45, 0x67, 0xc1];
        assert_eq!(
            pixels[mask * 4],
            std::array::from_fn(|i| if mask & (1 << i) != 0 {
                foreground[i]
            } else {
                base[i]
            })
        );
    }
    println!(
        "color masks=16 depth functions=8 pixels={} differences=0",
        pixels.len()
    );
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_stencil_depth_can_move_backwards() {
    let pixels = compare(
        |d| {
            begin(d, 0);
            rect(d, 0, 128, 0.2, 0xffff0000, false);
            unsafe {
                d.SetRenderState(D3DRS_ZFUNC, D3DCMP_ALWAYS.0 as u32)
                    .unwrap();
            }
            rect(d, 0, 128, 0.8, 0xff00ff00, false);
            unsafe {
                d.SetRenderState(D3DRS_ZFUNC, D3DCMP_LESSEQUAL.0 as u32)
                    .unwrap();
            }
            rect(d, 0, 128, 0.5, 0xff0000ff, false);
            unsafe {
                d.EndScene().unwrap();
            }
        },
        3,
    );
    assert!(pixels.iter().all(|p| *p == [0, 0, 255, 255]));
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_stencil_requires_a_known_initial_value() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    attach(&native, D3DMULTISAMPLE_NONE);
    unsafe {
        native
            .Clear(0, null(), D3DCLEAR_STENCIL as u32, 0, 1., 73)
            .unwrap();
    }
    let paint = |d: &IDirect3DDevice9| {
        common::begin_native(d);
        unsafe {
            d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
            d.SetRenderState(D3DRS_STENCILENABLE, 0).unwrap();
            rect(d, 0, 128, 0., 0xff338817, false);
            d.SetRenderState(D3DRS_STENCILENABLE, 1).unwrap();
            d.SetRenderState(D3DRS_STENCILREF, 73).unwrap();
            d.SetRenderState(D3DRS_STENCILFUNC, D3DCMP_EQUAL.0 as u32)
                .unwrap();
            rect(d, 0, 64, 0., 0xff291518, false);
            d.EndScene().unwrap();
        }
        read_back_buffer(d).unwrap()
    };
    let expected = paint(&native);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let actual = paint(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = api.totals();
    assert_eq!(
        (t.native_frames, t.rejected_draws, t.replayed_draws),
        (1, 1, 1)
    );
    assert_ne!(expected[20], expected[100]);
    assert!(actual == expected);
    api.close().unwrap();
}

fn repeat_passes(d: &IDirect3DDevice9, native_after_clear: bool) {
    begin(d, 21);
    let set = |key, value| unsafe { d.SetRenderState(key, value).unwrap() };
    let clear = |value| unsafe {
        d.Clear(0, null(), D3DCLEAR_STENCIL as u32, 0, 1., value)
            .unwrap();
    };
    set(D3DRS_ZENABLE, 0);
    set(D3DRS_STENCILENABLE, 1);
    set(D3DRS_STENCILMASK, 255);
    set(D3DRS_STENCILWRITEMASK, 255);
    set(D3DRS_STENCILFUNC, D3DCMP_ALWAYS.0 as u32);
    set(D3DRS_STENCILPASS, D3DSTENCILOP_INCR.0 as u32);
    set(D3DRS_COLORWRITEENABLE, 0);
    rect(d, 0, 128, 0., 0xff000000, false);
    clear(21);
    rect(d, 0, 128, 0., 0xff000000, false);
    set(D3DRS_COLORWRITEENABLE, 15);
    set(D3DRS_STENCILFUNC, D3DCMP_EQUAL.0 as u32);
    set(D3DRS_STENCILPASS, D3DSTENCILOP_KEEP.0 as u32);
    set(D3DRS_STENCILREF, 22);
    rect(d, 0, 128, 0., 0xff458603, false);
    clear(63);
    set(D3DRS_STENCILREF, 63);
    rect(d, 64, 128, 0., 0xff751629, false);
    if native_after_clear {
        clear(71);
        let region = windows::Win32::Foundation::RECT {
            left: 96,
            top: 0,
            right: 128,
            bottom: 64,
        };
        unsafe { d.SetScissorRect(&region).unwrap() };
        set(D3DRS_SCISSORTESTENABLE, 1);
        // Force native replay before the last stencil value has a consumer.
        let _target = unsafe { d.GetRenderTarget(0).unwrap() };
        set(D3DRS_STENCILREF, 71);
        rect(d, 0, 128, 0., 0xffed8516, false);
        set(D3DRS_SCISSORTESTENABLE, 0);
    }
    unsafe { d.EndScene().unwrap() };
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_stencil_repeated_clears() {
    let pixels = compare(|d| repeat_passes(d, false), 4);
    assert_eq!(pixels[0], [0x45, 0x86, 3, 255]);
    assert_eq!(pixels[64], [0x75, 0x16, 0x29, 255]);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_stencil_native_rewind() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    repeat_passes(&native, true);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[0], [0x45, 0x86, 3, 255]);
    assert_eq!(expected[95], [0x75, 0x16, 0x29, 255]);
    assert_eq!(expected[96], [0xed, 0x85, 0x16, 255]);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    repeat_passes(api.device(), true);
    let t = api.totals();
    assert_eq!(
        (t.accepted_draws, t.replayed_draws, t.rejected_draws),
        (4, 4, 0)
    );
    let actual = read_back_buffer(api.device()).unwrap();
    assert!(
        actual == expected,
        "replay pixels {:?} {:?} {:?}",
        actual[0],
        actual[95],
        actual[96]
    );
    api.close().unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_stencil_partial_clear_stays_native() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let paint = |d: &IDirect3DDevice9| {
        begin(d, 1);
        let set = |key, value| unsafe { d.SetRenderState(key, value).unwrap() };
        set(D3DRS_ZENABLE, 0);
        set(D3DRS_STENCILENABLE, 1);
        set(D3DRS_STENCILFUNC, D3DCMP_EQUAL.0 as u32);
        set(D3DRS_STENCILREF, 1);
        rect(d, 0, 128, 0., 0xff012345, false);
        let part = D3DRECT {
            x1: 0,
            y1: 0,
            x2: 64,
            y2: 64,
        };
        unsafe {
            d.Clear(1, &part, D3DCLEAR_STENCIL as u32, 0, 1., 2)
                .unwrap()
        };
        set(D3DRS_STENCILREF, 2);
        rect(d, 0, 128, 0., 0xff6789ab, false);
        unsafe { d.EndScene().unwrap() };
        read_back_buffer(d).unwrap()
    };
    let expected = paint(&native);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let actual = paint(api.device());
    let t = api.totals();
    assert_eq!(
        (t.accepted_draws, t.replayed_draws, t.rejected_draws),
        (1, 1, 0)
    );
    assert_ne!(expected[63], expected[64]);
    assert!(actual == expected);
    api.close().unwrap();
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_shader_depth() {
    for pair in [false, true] {
        for (samples, mode) in [
            (1, D3DMULTISAMPLE_NONE),
            (2, D3DMULTISAMPLE_2_SAMPLES),
            (4, D3DMULTISAMPLE_4_SAMPLES),
        ] {
            let host = hidden_window();
            let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
            common::shader_depth::draw(&native, mode, pair);
            let expected = read_back_buffer(&native).unwrap();
            // In clip space the top row can have partial MSAA coverage.
            assert_eq!(expected[32 * 128 + 20], [255, 0, 0, 255]);
            assert_eq!(expected[32 * 128 + 82], [0, 0, 255, 255]);
            assert_eq!(expected[32 * 128 + 112], [0, 255, 0, 255]);
            let mut gpu = Renderer::with_samples(Driver::Hardware, 128, 64, samples).unwrap();
            gpu.set_occlusion(Occlusion::On);
            let api =
                device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
            common::shader_depth::draw(api.device(), mode, pair);
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap()
            };
            let t = api.totals();
            println!(
                "depth pair={pair} samples={samples} {t:?} {:?}",
                api.last_error()
            );
            assert_eq!(
                (
                    t.frames,
                    t.native_frames,
                    t.accepted_draws,
                    t.rejected_draws
                ),
                (1, 0, 4, 0)
            );
            let mut rendered = finish_offscreen(&api);
            let actual = rendered.pixels().unwrap();
            let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
            println!(
                "depth pair={pair} samples={samples} pixels={} differences={diff}",
                actual.len()
            );
            assert_eq!(actual.len(), 8192);
            assert_eq!(diff, 0);
        }
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_mixed_viewports() {
    for (samples, mode) in [
        (1, D3DMULTISAMPLE_NONE),
        (2, D3DMULTISAMPLE_2_SAMPLES),
        (4, D3DMULTISAMPLE_4_SAMPLES),
    ] {
        let host = hidden_window();
        let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
        common::viewports::draw(&native, mode);
        let expected = read_back_buffer(&native).unwrap();
        assert_eq!(expected[16 * 128 + 31], [193, 90, 19, 255]);
        assert_eq!(expected[35 * 128 + 79], [23, 40, 65, 255]);
        assert_eq!(expected[35 * 128 + 95], [193, 90, 19, 255]);
        assert_eq!(expected[16 * 128 + 108], [32, 220, 119, 255]);
        assert_eq!(expected[22 * 128 + 125], [172, 220, 255, 255]);
        let mut gpu = Renderer::with_samples(Driver::Hardware, 128, 64, samples).unwrap();
        gpu.set_occlusion(Occlusion::On);
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        common::viewports::draw(api.device(), mode);
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let t = api.totals();
        println!("viewports samples={samples} {t:?} {:?}", api.last_error());
        assert_eq!(
            (t.frames, t.accepted_draws, t.rejected_draws, t.uploads),
            (1, 8, 0, 5)
        );
        let actual = finish_offscreen(&api).pixels().unwrap();
        assert_eq!(actual.len(), 8192);
        assert_eq!(actual.len(), expected.len());
        let diff = actual.iter().zip(&expected).filter(|(a, b)| a != b).count();
        println!(
            "viewports samples={samples} pixels={} differences={diff}",
            actual.len()
        );
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_viewport_restored_by_state_block() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let paint = |d: &IDirect3DDevice9| {
        common::begin_native(d);
        // Apply the partial viewport between two draws without a device setter.
        unsafe {
            d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
            let full = D3DVIEWPORT9 {
                Width: 128,
                Height: 64,
                MaxZ: 1.,
                ..Default::default()
            };
            d.SetViewport(&D3DVIEWPORT9 {
                X: 64,
                Width: 64,
                ..full
            })
            .unwrap();
            let half = d.CreateStateBlock(D3DSBT_ALL).unwrap();
            d.SetViewport(&full).unwrap();
            rect(d, 0, 128, 0.5, 0xff5588aa, false);
            half.Apply().unwrap();
            rect(d, 0, 128, 0.5, 0xffaabbcc, false);
            d.SetViewport(&full).unwrap();
            d.EndScene().unwrap();
        }
    };
    paint(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[32 * 128 + 1], [0x55, 0x88, 0xaa, 255]);
    assert_eq!(expected[32 * 128 + 98], [0xaa, 0xbb, 0xcc, 255]);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    paint(api.device());
    assert_eq!(api.pending_state_blocks(), 2);
    assert!(read_back_buffer(api.device()).unwrap() == expected);
    let t = api.totals();
    assert_eq!(
        (t.accepted_draws, t.replayed_draws, t.rejected_draws),
        (2, 2, 0)
    );
    paint(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    assert_eq!(api.totals().frames, 1);
    assert!(finish_offscreen(&api).pixels().unwrap() == expected);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_short_and_long_lines() {
    let host = hidden_window();
    let native = common::device9_mode(host.0, [128, 64], D3DMULTISAMPLE_4_SAMPLES).unwrap();
    let paint = |d: &IDirect3DDevice9, n: u32| {
        common::begin_native(d);
        let mut v = Vec::new();
        for row in 0..4 {
            for column in 0..3 {
                let x = column * 42 + 2;
                let y = row * 16 + 1;
                let t = n * 12 + row * 3 + column;
                let (dx, dy) = (4 + (t * 17) % 36, 1 + (t * 11 + t / 36) % 14);
                for (u, w) in [(0, 0), (dx, dy)] {
                    let a = x + if t & 1 != 0 { dx - u } else { u };
                    let b = y + if t & 2 != 0 { dy - w } else { w };
                    v.push([
                        (a as f32).to_bits(),
                        (b as f32).to_bits(),
                        0.5f32.to_bits(),
                        1f32.to_bits(),
                        0xffffffff,
                    ]);
                }
            }
        }
        unsafe {
            d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
            d.DrawPrimitiveUP(D3DPT_LINELIST, 12, v.as_ptr().cast(), 20)
                .unwrap();
            d.EndScene().unwrap();
        }
    };
    let mut over = 0;
    let mut under = 0;
    for n in 0..6 {
        paint(&native, n);
        let expected = read_back_buffer(&native).unwrap();
        let gpu = Renderer::with_samples(Driver::Hardware, 128, 64, 4).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        paint(api.device(), n);
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        assert_eq!(api.totals().accepted_draws, 1);
        let actual = finish_offscreen(&api).pixels().unwrap();
        assert_eq!(actual.len(), 8192);
        for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
            if a != b {
                if over + under < 6 {
                    println!(
                        "lines grid={n} x={} y={} actual {} expected {}",
                        i % 128,
                        i / 128,
                        a[0],
                        b[0]
                    );
                }
                over += usize::from(a[0] > b[0]);
                under += usize::from(a[0] < b[0]);
            }
        }
        assert!(actual == expected, "grid {n}");
    }
    println!("over={over} under={under}");
    assert_eq!(over + under, 0);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_lines_and_points() {
    for (samples, mode) in [
        (1, D3DMULTISAMPLE_NONE),
        (2, D3DMULTISAMPLE_2_SAMPLES),
        (4, D3DMULTISAMPLE_4_SAMPLES),
    ] {
        for last in [true, false] {
            let host = hidden_window();
            let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
            common::lines::draw(&native, last);
            let reference = read_back_buffer(&native).unwrap();
            assert_eq!(reference[127], [32, 48, 64, 255]);
            let gpu = Renderer::with_samples(Driver::Hardware, 128, 64, samples).unwrap();
            let api =
                device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
            common::lines::draw(api.device(), last);
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
            let t = api.totals();
            assert_eq!(
                (t.frames, t.accepted_draws, t.rejected_draws),
                (1, 4, 0),
                "{:?}",
                api.last_error()
            );
            let actual = finish_offscreen(&api).pixels().unwrap();
            let channels = |pixels: &[[u8; 4]]| {
                [0, 1, 2].map(|i| {
                    pixels
                        .iter()
                        .enumerate()
                        .filter(|(k, p)| k % 128 < 126 && p[i] != 0)
                        .count()
                })
            };
            let diff = [0, 1, 2].map(|i| {
                actual
                    .iter()
                    .zip(&reference)
                    .filter(|(p, q)| p[i] != q[i])
                    .count()
            });
            println!(
                "lines samples={samples} last={last} D3D9={:?} D3D11={:?} differences={diff:?}",
                channels(&reference),
                channels(&actual)
            );
            assert!(channels(&reference).iter().all(|&n| n > 0));
            for (i, (a, b)) in actual
                .iter()
                .zip(&reference)
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .take(4)
            {
                println!("line mismatch {} {} {a:?} {b:?}", i % 128, i / 128);
            }
            assert!(actual == reference, "samples={samples} last={last}");
        }
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_line_then_large_point_replays_both() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let paint = |d: &IDirect3DDevice9| {
        common::begin_native(d);
        let points = [16f32, 112., 64.].map(|x| {
            [
                x.to_bits(),
                32f32.to_bits(),
                0.5f32.to_bits(),
                1f32.to_bits(),
                0xffff0080u32,
            ]
        });
        unsafe {
            d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
            d.DrawPrimitiveUP(D3DPT_LINESTRIP, 1, points.as_ptr().cast(), 20)
                .unwrap();
            d.SetRenderState(D3DRS_POINTSIZE, 6f32.to_bits()).unwrap();
            d.DrawPrimitiveUP(D3DPT_POINTLIST, 1, points[2].as_ptr().cast(), 20)
                .unwrap();
            d.EndScene().unwrap();
        }
    };
    paint(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[32 * 128 + 20], [255, 0, 128, 255]);
    assert_eq!(expected[30 * 128 + 64], [255, 0, 128, 255]);
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    paint(api.device());
    let t = api.totals();
    assert_eq!(
        (t.accepted_draws, t.replayed_draws, t.rejected_draws),
        (1, 1, 1)
    );
    assert!(read_back_buffer(api.device()).unwrap() == expected);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_slope_and_constant_depth_bias() {
    for (samples, mode) in [
        (1, D3DMULTISAMPLE_NONE),
        (2, D3DMULTISAMPLE_2_SAMPLES),
        (4, D3DMULTISAMPLE_4_SAMPLES),
    ] {
        let host = hidden_window();
        let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
        common::stencil::decals(&native, mode);
        let reference = read_back_buffer(&native).unwrap();
        let wall = [0x38, 0x14, 0x2c, 255];
        let ink = [0x58, 0x9a, 0xe3, 255];
        assert_eq!(
            [16, 48, 80, 112].map(|x| reference[32 * 128 + x]),
            [wall, ink, wall, ink]
        );
        let mut gpu = Renderer::with_samples(Driver::Hardware, 128, 64, samples).unwrap();
        gpu.set_occlusion(Occlusion::On);
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        common::stencil::decals(api.device(), mode);
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let t = api.totals();
        assert_eq!(
            (t.frames, t.accepted_draws, t.rejected_draws),
            (1, 5, 0),
            "{:?}",
            api.last_error()
        );
        let actual = finish_offscreen(&api).pixels().unwrap();
        let diff = actual
            .iter()
            .zip(&reference)
            .filter(|(p, q)| p != q)
            .count();
        println!(
            "decals samples={samples} pixels={} differences={diff}",
            actual.len()
        );
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_constant_bias_quantization() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let offsets = [
        -2.9f32, -2.1, -2., -1.9, -1.5, -1.1, -1., -0.9, -0.5, -0.1, 0., 0.1, 0.5, 0.9, 1., 1.1,
        1.5, 1.9, 2., 2.1, 2.9,
    ];
    let unit = 1.0f32 / 16_777_216.;
    let paint = |d: &IDirect3DDevice9| {
        begin(d, 0);
        let set = |k, v| unsafe { d.SetRenderState(k, v).unwrap() };
        set(D3DRS_ZFUNC, D3DCMP_LESSEQUAL.0 as u32);
        set(D3DRS_ZWRITEENABLE, 1);
        set(D3DRS_DEPTHBIAS, 0);
        rect(d, 0, 128, 0.5, 0xff000000, false);
        set(D3DRS_ZWRITEENABLE, 0);
        for (i, bias) in offsets.iter().enumerate() {
            set(D3DRS_DEPTHBIAS, (bias * unit).to_bits());
            let left = 6 * i as u32;
            for step in 0..6 {
                let x = left + step;
                rect(
                    d,
                    x,
                    x + 1,
                    0.5 + (step as f32 - 2.) * unit,
                    0xffffffff,
                    false,
                );
            }
        }
        set(D3DRS_DEPTHBIAS, 0);
        unsafe { d.EndScene().unwrap() };
    };
    paint(&native);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    paint(api.device());
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = api.totals();
    assert_eq!(
        (t.frames, t.accepted_draws, t.rejected_draws),
        (1, 1 + offsets.len() as u64 * 6, 0),
        "{:?}",
        api.last_error()
    );
    let actual = finish_offscreen(&api).pixels().unwrap();
    let visible = |pixels: &[[u8; 4]]| {
        pixels[..6 * offsets.len()]
            .chunks_exact(6)
            .map(|band| band.iter().filter(|p| p[0] == 255).count())
            .collect::<Vec<_>>()
    };
    println!(
        "constant bias native={:?} translated={:?}",
        visible(&expected),
        visible(&actual)
    );
    assert_ne!(visible(&expected)[0], visible(&expected)[offsets.len() - 1]);
    assert!(actual == expected);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_same_draw_across_depth_reset() {
    for width in [128, 64] {
        let host = hidden_window();
        let native = common::device9(host.0).unwrap();
        let paint = |d: &IDirect3DDevice9| {
            begin(d, 0);
            let area = D3DRECT {
                x1: 0,
                y1: 0,
                x2: width,
                y2: 64,
            };
            unsafe {
                d.SetRenderState(D3DRS_ZFUNC, D3DCMP_LESS.0 as u32).unwrap();
                d.SetRenderState(D3DRS_ALPHABLENDENABLE, 1).unwrap();
                d.SetRenderState(D3DRS_SRCBLEND, D3DBLEND_ONE.0 as u32)
                    .unwrap();
                d.SetRenderState(D3DRS_DESTBLEND, D3DBLEND_ONE.0 as u32)
                    .unwrap();
                rect(d, 0, 128, 0.5, 0xff2a1832, false);
                d.Clear(1, &area, D3DCLEAR_ZBUFFER as u32, 0, 1., 0)
                    .unwrap();
                rect(d, 0, 128, 0.5, 0xff2a1832, false);
                d.EndScene().unwrap();
            }
        };
        paint(&native);
        let reference = read_back_buffer(&native).unwrap();
        assert_eq!(
            &reference[12][..3],
            &[0x23 + 2 * 0x2a, 0x45 + 2 * 0x18, 0x67 + 2 * 0x32]
        );
        assert_eq!(reference[12] == reference[106], width == 128);
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        paint(api.device());
        let actual = if width == 128 {
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
            let t = api.totals();
            assert_eq!(
                (t.frames, t.accepted_draws, t.replayed_draws, t.uploads),
                (1, 2, 0, 1)
            );
            finish_offscreen(&api).pixels().unwrap()
        } else {
            let t = api.totals();
            assert_eq!((t.frames, t.accepted_draws, t.replayed_draws), (0, 1, 1));
            let pixels = read_back_buffer(api.device()).unwrap();
            api.close().unwrap();
            pixels
        };
        assert!(reference == actual);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_shader_loops_restore_previous_draws() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let mut scene = common::effects::Effect::new(&native, 34);
    scene.max_repeats = Some(255);
    scene.draw(&native, true);
    let expected = read_back_buffer(&native).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    scene.draw(api.device(), true);
    let t = api.totals();
    println!("repeat fallback {t:?} {:?}", api.last_error());
    assert_eq!(
        (t.accepted_draws, t.replayed_draws, t.rejected_draws),
        (7, 7, 1)
    );
    assert!(
        api.last_error()
            .unwrap()
            .message()
            .contains("shader loop budget")
    );
    let actual = read_back_buffer(api.device()).unwrap();
    assert!(actual == expected);
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    scene.max_repeats = Some(7);
    scene.draw(api.device(), true);
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = api.totals();
    assert_eq!((t.native_frames, t.frames, t.rejected_draws), (1, 1, 1));
    // Both counts reach the same early break at 0.5.
    let actual = finish_offscreen(&api).pixels().unwrap();
    assert!(actual == expected);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_shader_palette() {
    for second in [false, true] {
        let host = hidden_window();
        let native = common::device9(host.0).unwrap();
        common::palette::draw(&native, second, false);
        let expected = read_back_buffer(&native).unwrap();
        let start = 32 * 128 + usize::from(second) * 4;
        assert_eq!(expected[start + 3], [255, 0, u8::from(second) * 255, 255]);
        assert_eq!(expected[start + 11], [0, 0, 0, 255]);
        assert_eq!(
            expected[start + 19],
            [255, 255, u8::from(second) * 255, 255]
        );
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        for pose in [!second, second] {
            common::palette::draw(api.device(), pose, false);
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
        }
        let t = api.totals();
        println!("palette second={second} {t:?} {:?}", api.last_error());
        assert_eq!(
            (t.frames, t.accepted_draws, t.rejected_draws, t.uploads),
            (2, 16, 0, 2)
        );
        let actual = finish_offscreen(&api).pixels().unwrap();
        let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
        println!(
            "palette second={second} pixels={} differences={diff}",
            actual.len()
        );
        assert_eq!(actual.len(), 8192);
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_shader_palette_alternates_fixed_and_programmable_skin() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::palette::draw(&native, false, true);
    let expected = read_back_buffer(&native).unwrap();
    for tile in 0..8 {
        let color = if tile % 2 == 1 {
            [255; 4]
        } else {
            [255, 0, 0, 255]
        };
        assert_eq!(expected[32 * 128 + 16 * tile + 3], color);
    }
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    common::palette::draw(api.device(), false, true);
    unsafe {
        api.device()
            .Present(null(), null(), HWND::default(), null())
            .unwrap();
    }
    let t = api.totals();
    println!("palette mixed {t:?} {:?}", api.last_error());
    assert_eq!(
        (t.frames, t.accepted_draws, t.rejected_draws, t.uploads),
        (1, 8, 0, 6)
    );
    let actual = finish_offscreen(&api).pixels().unwrap();
    assert!(actual == expected);
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_pose_four_bones_reuses_mesh_outside_original_bounds() {
    for indexed in [false, true] {
        let host = hidden_window();
        let native = common::device9_processing(
            host.0,
            [128, 64],
            D3DMULTISAMPLE_NONE,
            D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
        )
        .unwrap();
        let ids = if indexed {
            [3u8, 0, 6, 9]
        } else {
            [0, 1, 2, 3]
        };
        let mut data = Vec::new();
        for row in 0..32 {
            for [dx, dy] in [[0, 0], [1, 0], [0, 1], [0, 1], [1, 0], [1, 1]] {
                let x = 3. + dx as f32 * 0.25;
                let y = 1. - (row + dy) as f32 / 16.;
                data.extend([x, y, 0.5, 0.125, 0.25, 0.5].map(f32::to_bits));
                if indexed {
                    data.push(u32::from_le_bytes(ids));
                }
                data.push(0xff459ac3);
            }
        }
        let paint = |d: &IDirect3DDevice9, second: bool| {
            common::begin_native(d);
            let fvf = if indexed {
                D3DFVF_XYZB4 | D3DFVF_LASTBETA_UBYTE4
            } else {
                D3DFVF_XYZB3
            };
            // SAFETY: 64 triangles of packed XYZ, three weights, optional
            // packed indices and one color. Both constant sets cover all bones.
            unsafe {
                d.SetFVF(fvf | D3DFVF_DIFFUSE).unwrap();
                d.SetRenderState(D3DRS_VERTEXBLEND, D3DVBF_3WEIGHTS.0 as u32)
                    .unwrap();
                d.SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, u32::from(indexed))
                    .unwrap();
                let x = if second { -3. } else { -4. };
                for (id, shift) in ids.into_iter().zip([0.25, 0.25, -0.25, 0.25]) {
                    let bone = windows_numerics::Matrix4x4 {
                        M11: 1.,
                        M22: 1.,
                        M33: 1.,
                        M44: 1.,
                        M41: x + shift,
                        ..Default::default()
                    };
                    d.SetTransform(D3DTRANSFORMSTATETYPE(256 + i32::from(id)), &bone)
                        .unwrap();
                }
                d.DrawPrimitiveUP(
                    D3DPT_TRIANGLELIST,
                    64,
                    data.as_ptr().cast(),
                    if indexed { 32 } else { 28 },
                )
                .unwrap();
                d.SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 0).unwrap();
                d.SetRenderState(D3DRS_VERTEXBLEND, 0).unwrap();
                d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
                rect(d, 32, 48, 0.5, 0xff782134, false);
                d.EndScene().unwrap();
            }
        };
        paint(&native, true);
        let expected = read_back_buffer(&native).unwrap();
        assert_eq!(expected[32 * 128 + 72], [0x45, 0x9a, 0xc3, 255]);
        assert_eq!(expected[32 * 128 + 40], [0x78, 0x21, 0x34, 255]);
        assert_eq!(expected[32 * 128 + 8], [0, 0, 0, 255]);
        let mut gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        gpu.set_occlusion(Occlusion::On);
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        for pose in [false, true] {
            paint(api.device(), pose);
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
        }
        let t = api.totals();
        assert_eq!(
            (t.frames, t.accepted_draws, t.uploads),
            (2, 4, 2),
            "{:?}",
            api.last_error()
        );
        let actual = finish_offscreen(&api).pixels().unwrap();
        let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
        println!(
            "four bones indexed={indexed} uploaded={} compared={} differences={diff}",
            t.uploads,
            actual.len()
        );
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_layered_depth_clears_and_native_tail() {
    for (count, mode) in [
        (1, D3DMULTISAMPLE_NONE),
        (2, D3DMULTISAMPLE_2_SAMPLES),
        (4, D3DMULTISAMPLE_4_SAMPLES),
    ] {
        for tail in [false, true] {
            let host = hidden_window();
            let native = common::device9_mode(host.0, [128, 64], mode).unwrap();
            common::stencil::layers(&native, mode, tail);
            let expected = read_back_buffer(&native).unwrap();
            assert_eq!(expected[8], [0, 0, 0, 255]);
            assert_eq!(expected[24], [0, 255, 0, 255]);
            assert_eq!(expected[40], [0, 0, 255, 255]);
            assert_eq!(expected[72], [255, 0, 0, 255]);
            assert!(expected[88][0] > 120 && expected[88][2] > 120);
            assert_eq!(
                expected[104],
                if tail {
                    [0x8a, 0x61, 0x2a, 255]
                } else {
                    [255, 0, 0, 255]
                }
            );
            assert_eq!(expected[120], [0x13, 7, 0x49, 255]);
            let mut gpu = Renderer::with_samples(Driver::Hardware, 128, 64, count).unwrap();
            gpu.set_occlusion(Occlusion::On);
            let api =
                device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
            common::stencil::layers(api.device(), mode, tail);
            let actual = if tail {
                let pixels = read_back_buffer(api.device()).unwrap();
                api.close().unwrap();
                pixels
            } else {
                unsafe {
                    api.device()
                        .Present(null(), null(), HWND::default(), null())
                        .unwrap();
                }
                finish_offscreen(&api).pixels().unwrap()
            };
            let t = api.totals();
            let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
            println!(
                "layers samples={count} tail={tail} pixels={} differences={diff} {t:?} {:?}",
                actual.len(),
                api.last_error()
            );
            assert_eq!(
                (
                    t.frames,
                    t.accepted_draws,
                    t.replayed_draws,
                    t.rejected_draws
                ),
                (u64::from(!tail), 7, 7 * u64::from(tail), 0)
            );
            assert_eq!(actual.len(), 8192);
            assert_eq!(diff, 0);
        }
    }
}
