//! A depth-failing volume and two masked passes, checked against the native device.
use super::begin_native;
use std::ptr::{null, null_mut};
use windows::Win32::Graphics::Direct3D9::*;

pub fn attach(d: &IDirect3DDevice9, mode: D3DMULTISAMPLE_TYPE) {
    // SAFETY: the test supplies a matching 128 by 64 back buffer.
    unsafe {
        let mut depth = None;
        d.CreateDepthStencilSurface(
            128,
            64,
            D3DFMT_D24S8,
            mode,
            0,
            false,
            &mut depth,
            null_mut(),
        )
        .unwrap();
        d.SetDepthStencilSurface(depth.as_ref().unwrap()).unwrap();
    }
}

pub fn rect(d: &IDirect3DDevice9, left: u32, right: u32, z: f32, rgba: u32, reverse: bool) {
    let mut vertices = [[left, 0], [right, 0], [right, 64], [left, 64]].map(|[x, y]| {
        [
            (x as f32 - 0.5).to_bits(),
            (y as f32 - 0.5).to_bits(),
            z.to_bits(),
            1f32.to_bits(),
            rgba,
        ]
    });
    if reverse {
        vertices.swap(1, 3);
    }
    // SAFETY: four complete XYZRHW and diffuse vertices for two triangles.
    unsafe {
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, vertices.as_ptr().cast(), 20)
            .unwrap();
    }
}

pub fn volume(d: &IDirect3DDevice9, mode: D3DMULTISAMPLE_TYPE) {
    attach(d, mode);
    begin_native(d);
    let set = |key, value| unsafe { d.SetRenderState(key, value).unwrap() };
    unsafe {
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        d.Clear(0, null(), D3DCLEAR_ZBUFFER as u32, 0, 1., 0)
            .unwrap();
    }
    set(D3DRS_COLORWRITEENABLE, 15);
    set(D3DRS_ZENABLE, 1);
    set(D3DRS_ZWRITEENABLE, 1);
    set(D3DRS_ZFUNC, D3DCMP_LESSEQUAL.0 as u32);
    set(D3DRS_STENCILENABLE, 0);
    rect(d, 0, 128, 0.5, 0xff2a5163, false);
    unsafe {
        let full = D3DRECT {
            x1: 0,
            y1: 0,
            x2: 128,
            y2: 64,
        };
        d.Clear(1, &full, D3DCLEAR_STENCIL as u32, 0, 1., 0x5a)
            .unwrap();
    }
    set(D3DRS_ZWRITEENABLE, 0);
    set(D3DRS_STENCILENABLE, 1);
    set(D3DRS_COLORWRITEENABLE, 0);
    set(D3DRS_TWOSIDEDSTENCILMODE, 1);
    set(D3DRS_STENCILMASK, 255);
    set(D3DRS_STENCILWRITEMASK, 15);
    set(D3DRS_STENCILFUNC, D3DCMP_ALWAYS.0 as u32);
    set(D3DRS_CCW_STENCILFUNC, D3DCMP_ALWAYS.0 as u32);
    set(D3DRS_STENCILZFAIL, D3DSTENCILOP_INCRSAT.0 as u32);
    set(D3DRS_CCW_STENCILZFAIL, D3DSTENCILOP_DECRSAT.0 as u32);
    rect(d, 0, 64, 0.75, 0xffffffff, false);
    rect(d, 64, 128, 0.75, 0xffffffff, true);
    set(D3DRS_TWOSIDEDSTENCILMODE, 0);
    set(D3DRS_ZENABLE, 0);
    set(D3DRS_STENCILZFAIL, D3DSTENCILOP_KEEP.0 as u32);
    set(D3DRS_STENCILFUNC, D3DCMP_EQUAL.0 as u32);
    set(D3DRS_STENCILMASK, 15);
    set(D3DRS_STENCILWRITEMASK, 0);
    for (reference, mask) in [(11, 1), (9, 6)] {
        set(D3DRS_STENCILREF, reference);
        set(D3DRS_COLORWRITEENABLE, mask);
        rect(d, 0, 128, 0., 0xff8460ed, false);
    }
    set(D3DRS_STENCILENABLE, 0);
    set(D3DRS_COLORWRITEENABLE, 15);
    unsafe {
        d.EndScene().unwrap();
    }
}
