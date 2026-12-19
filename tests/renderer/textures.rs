use super::{
    begin_native, common, fill_level, finish_offscreen, hidden_window, mapped_quad,
    read_back_buffer,
};
use samp_stabilizer::{executor::Executor, renderer::*};
use std::ptr::{null, null_mut};
use windows::Win32::{Foundation::HWND, Graphics::Direct3D9::*};
use windows::core::Interface;

fn texture(d: &IDirect3DDevice9, levels: u32) -> IDirect3DTexture9 {
    let mut image = None;
    unsafe {
        d.CreateTexture(
            1024,
            1024,
            levels,
            0,
            D3DFMT_A8R8G8B8,
            D3DPOOL_MANAGED,
            &mut image,
            null_mut(),
        )
        .unwrap();
    }
    image.unwrap()
}

fn present(api: &device9::Adapter) {
    unsafe {
        let d = api.device();
        d.EndScene().unwrap();
        d.Present(null(), null(), HWND::default(), null()).unwrap();
    }
    assert_eq!(api.totals().native_frames, 0, "{:?}", api.last_error());
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn managed_levels_across_frames() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    let image = texture(d, 2);
    fill_level(&image, 0, 0xff882200);
    fill_level(&image, 1, 0xff118844);
    assert_eq!(unsafe { image.GetDevice().unwrap() }, *d);
    for (frame, blocks) in [160, 0, 32, 0].into_iter().enumerate() {
        if frame == 2 {
            let from_device = unsafe {
                d.GetTexture(0)
                    .unwrap()
                    .cast::<IDirect3DTexture9>()
                    .unwrap()
            };
            assert_eq!(from_device, image);
            fill_level(&from_device, 1, 0xff773366);
        }
        begin_native(d);
        unsafe {
            d.SetSamplerState(0, D3DSAMP_MIPFILTER, D3DTEXF_POINT.0 as u32)
                .unwrap();
        }
        mapped_quad(d, &image, [1.; 2], [0, 0, 128, 64]);
        present(&api);
        let work = api.last_texture_work();
        println!(
            "mip frame={frame} blocks={} uploads={}",
            work.items,
            api.totals().uploads
        );
        assert_eq!(work.items, blocks);
        assert_eq!(api.totals().uploads, if frame >= 2 { 3 } else { 2 });
    }
    let pixels = finish_offscreen(&api).pixels().unwrap();
    assert_eq!(pixels.len(), 8192);
    assert!(
        pixels.iter().all(|p| *p == [0x77, 0x33, 0x66, 255]),
        "{:?}",
        pixels[0]
    );
}

fn alias_scene(d: &IDirect3DDevice9) {
    let image = texture(d, 1);
    fill_level(&image, 0, 0xff223344);
    begin_native(d);
    let stripe = |left| mapped_quad(d, &image, [1.; 2], [left, 0, left + 32, 64]);
    stripe(0);
    stripe(32);
    // Keep an alias across draws. The same texture can be changed through
    // either a direct surface lock or the container returned by the surface.
    unsafe {
        let surface = image.GetSurfaceLevel(0).unwrap();
        let mut map = D3DLOCKED_RECT::default();
        surface.LockRect(&mut map, null(), 0).unwrap();
        assert!(map.Pitch >= 4096 && !map.pBits.is_null());
        for row in 0..1024 {
            map.pBits
                .cast::<u8>()
                .add(row * map.Pitch as usize)
                .write_bytes(0x55, 4096);
        }
        surface.UnlockRect().unwrap();
        stripe(64);
        let mut raw = null_mut();
        surface
            .GetContainer(&IDirect3DTexture9::IID, &mut raw)
            .unwrap();
        let alias = IDirect3DTexture9::from_raw(raw);
        fill_level(&alias, 0, 0xffab8c6e);
        stripe(96);
        d.EndScene().unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn managed_surface_aliases_remain_visible() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    alias_scene(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected[20], [0x22, 0x33, 0x44, 255]);
    assert_eq!(expected[70], [0x55; 4]);
    assert_eq!(expected[100], [0xab, 0x8c, 0x6e, 255]);
    for replay in [false, true] {
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        alias_scene(api.device());
        let pixels = if replay {
            read_back_buffer(api.device()).unwrap()
        } else {
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
            finish_offscreen(&api).pixels().unwrap()
        };
        let totals = api.totals();
        assert_eq!((totals.accepted_draws, totals.rejected_draws), (4, 0));
        assert_eq!(totals.replayed_draws, if replay { 4 } else { 0 });
        assert!(pixels == expected, "replay={replay}");
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn dynamic_texture_edits_and_copy() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::dynamic_map::draw(&native);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(
        [16, 48, 80, 112].map(|x| expected[128 * 32 + x]),
        [
            [187, 79, 17, 255],
            [34, 187, 136, 255],
            [36, 140, 179, 255],
            [119, 17, 238, 255]
        ]
    );
    for replay in [false, true] {
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        common::dynamic_map::draw(api.device());
        let t = api.totals();
        assert_eq!(
            (t.accepted_draws, t.rejected_draws, t.replayed_draws),
            (8, 0, 0),
            "{:?}",
            api.last_error()
        );
        let pixels = if replay {
            read_back_buffer(api.device()).unwrap()
        } else {
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
            finish_offscreen(&api).pixels().unwrap()
        };
        let totals = api.totals();
        println!(
            "dynamic map replay={replay} {totals:?} work={:?}",
            api.last_texture_work()
        );
        if replay {
            assert_eq!(totals.replayed_draws, 8);
        } else {
            assert_eq!((totals.frames, totals.uploads), (1, 5));
        }
        assert!(pixels == expected, "replay={replay}");
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn compact_alpha_and_luminance() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    common::masks::draw(&native);
    let reference = read_back_buffer(&native).unwrap();
    assert_eq!(
        [2, 22, 42].map(|y| reference[y * 128 + 36]),
        [[72, 72, 72, 255], [0, 0, 0, 183], [72, 72, 72, 183]]
    );
    for replay in [false, true] {
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        common::masks::draw(api.device());
        let t = api.totals();
        assert_eq!(
            (t.accepted_draws, t.rejected_draws, t.replayed_draws),
            (3, 0, 0),
            "{:?}",
            api.last_error()
        );
        let pixels = if replay {
            read_back_buffer(api.device()).unwrap()
        } else {
            unsafe {
                api.device()
                    .Present(null(), null(), HWND::default(), null())
                    .unwrap();
            }
            finish_offscreen(&api).pixels().unwrap()
        };
        let totals = api.totals();
        assert_eq!(totals.replayed_draws, if replay { 3 } else { 0 });
        let diff = pixels
            .iter()
            .zip(&reference)
            .filter(|(p, q)| p != q)
            .count();
        println!(
            "masks replay={replay} pixels={} differences={diff}",
            pixels.len()
        );
        assert_eq!(pixels.len(), 8192);
        assert_eq!(diff, 0);
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_alternating_textures() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    for local in [true, false] {
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        let d = api.device();
        let owner = if local { d } else { &native };
        let images = [texture(owner, 1), texture(owner, 1)];
        fill_level(&images[0], 0, 0xffaa5511);
        fill_level(&images[1], 0, 0xff123456);
        let mut uploads = Vec::new();
        let mut blocks = Vec::new();
        for (frame, i) in [0, 1, 0, 1, 1, 0, 1, 0].into_iter().enumerate() {
            if frame == 7 {
                fill_level(&images[0], 0, 0xff417bbc);
            }
            begin_native(d);
            mapped_quad(d, &images[i], [1.; 2], [0, 0, 128, 64]);
            present(&api);
            uploads.push(api.totals().uploads);
            blocks.push(api.last_texture_work().items);
        }
        let pixels = finish_offscreen(&api).pixels().unwrap();
        assert_eq!(pixels.len(), 8192);
        assert!(pixels.iter().all(|p| *p == [0x41, 0x7b, 0xbc, 255]));
        println!(
            "alternating textures local={local} uploads={uploads:?} blocks={blocks:?} pixels=8192 differences=0"
        );
        assert_eq!(uploads, [2, 3, 3, 3, 3, 4, 4, 5]);
        if local {
            assert_eq!(blocks, [128, 128, 0, 0, 0, 128, 0, 128]);
        } else {
            assert!(blocks.iter().all(|n| *n >= 128));
        }
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_missing_texture_budget() {
    let host = hidden_window();
    let native = common::device9(host.0).unwrap();
    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    let images = [0xff110000, 0xff220000, 0xff330000, 0xff440000].map(|color| {
        let image = texture(d, 1);
        fill_level(&image, 0, color);
        image
    });
    let mut uploads = Vec::new();
    for middle in [false, true, false] {
        begin_native(d);
        if middle {
            mapped_quad(d, &images[3], [1.; 2], [0, 0, 128, 64]);
        } else {
            for i in 0..3 {
                mapped_quad(
                    d,
                    &images[i as usize],
                    [1.; 2],
                    [i * 128 / 3, 0, (i + 1) * 128 / 3, 64],
                );
            }
        }
        present(&api);
        uploads.push(api.totals().uploads);
    }
    // Three 4 MiB snapshots plus their GPU images exceed the 16 MiB reserve.
    // The precise two that fit can vary with map order.
    assert_eq!(uploads, [4, 5, 6]);
    assert_eq!(api.last_texture_work().items, 128);
    let pixels = finish_offscreen(&api).pixels().unwrap();
    for (x, color) in [(20, 0x11), (60, 0x22), (100, 0x33)] {
        assert_eq!(pixels[x], [color, 0, 0, 255]);
    }
}
