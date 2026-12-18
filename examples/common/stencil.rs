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

// The depth gradient is exactly 1/256 per horizontal pixel. The four
// strips distinguish slope bias, constant bias and a return to the default.
pub fn decals(d: &IDirect3DDevice9, mode: D3DMULTISAMPLE_TYPE) {
    attach(d, mode);
    begin_native(d);
    let set = |key, value| unsafe { d.SetRenderState(key, value).unwrap() };
    let wall = |left: u32, right: u32, color: u32| {
        let v = [[left, 0], [right, 0], [right, 64], [left, 64]].map(|[x, y]| {
            [
                (x as f32 - 0.5).to_bits(),
                (y as f32 - 0.5).to_bits(),
                (0.25 + x as f32 / 256.).to_bits(),
                1f32.to_bits(),
                color,
            ]
        });
        // SAFETY: four XYZRHW vertices with a packed color.
        unsafe {
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, v.as_ptr().cast(), 20)
                .unwrap();
        }
    };
    unsafe {
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        d.Clear(0, null(), D3DCLEAR_ZBUFFER as u32, 0, 1., 0)
            .unwrap();
    }
    set(D3DRS_ZENABLE, 1);
    set(D3DRS_ZWRITEENABLE, 1);
    set(D3DRS_ZFUNC, D3DCMP_LESSEQUAL.0 as u32);
    set(D3DRS_DEPTHBIAS, 0);
    set(D3DRS_SLOPESCALEDEPTHBIAS, 0);
    wall(0, 128, 0xff38142c);
    set(D3DRS_ZWRITEENABLE, 0);
    for (i, (constant, slope)) in [(0f32, 1f32), (0., -1.), (0.0078125, -1.), (0., 0.)]
        .into_iter()
        .enumerate()
    {
        let left = i as u32 * 32;
        set(D3DRS_DEPTHBIAS, constant.to_bits());
        set(D3DRS_SLOPESCALEDEPTHBIAS, slope.to_bits());
        wall(left, left + 32, 0xff589ae3);
    }
    set(D3DRS_ZWRITEENABLE, 1);
    unsafe {
        d.EndScene().unwrap();
    }
}

// Reset depth between layers without clearing existing color. A native
// consumer after the final clear must see that clear even without a packet.
pub fn layers(d: &IDirect3DDevice9, mode: D3DMULTISAMPLE_TYPE, native_tail: bool) {
    attach(d, mode);
    begin_native(d);
    let set = |key, value| unsafe { d.SetRenderState(key, value).unwrap() };
    let both = (D3DCLEAR_ZBUFFER | D3DCLEAR_STENCIL) as u32;
    let z = D3DCLEAR_ZBUFFER as u32;
    unsafe {
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        d.Clear(0, null(), both, 0, 0.5, 6).unwrap();
    }
    set(D3DRS_ZENABLE, 1);
    set(D3DRS_ZWRITEENABLE, 1);
    set(D3DRS_ZFUNC, D3DCMP_LESSEQUAL.0 as u32);
    set(D3DRS_ALPHABLENDENABLE, 0);
    set(D3DRS_STENCILENABLE, 0);
    rect(d, 0, 128, 0.75, 0xffffff00, false);
    rect(d, 16, 128, 0.125, 0xffff0000, false);
    let area = D3DRECT {
        x1: 0,
        y1: 0,
        x2: 128,
        y2: 64,
    };
    unsafe {
        d.Clear(1, &area, z, 0, 0.875, 0).unwrap();
    }
    set(D3DRS_STENCILENABLE, 1);
    set(D3DRS_STENCILFUNC, D3DCMP_EQUAL.0 as u32);
    set(D3DRS_STENCILREF, 6);
    rect(d, 16, 64, 0.75, 0xff00ff00, false);
    unsafe {
        d.Clear(0, null(), both, 0, 0.875, 1).unwrap();
    }
    set(D3DRS_STENCILREF, 1);
    rect(d, 32, 48, 0.8125, 0xff0000ff, false);
    set(D3DRS_STENCILENABLE, 0);
    unsafe {
        d.Clear(0, null(), z, 0, 0.25, 0).unwrap();
    }
    rect(d, 0, 128, 0.5, 0xffffffff, false);
    unsafe {
        d.Clear(0, null(), z, 0, 1., 0).unwrap();
    }
    set(D3DRS_ALPHABLENDENABLE, 1);
    set(D3DRS_SRCBLEND, D3DBLEND_SRCALPHA.0 as u32);
    set(D3DRS_DESTBLEND, D3DBLEND_INVSRCALPHA.0 as u32);
    rect(d, 80, 96, 0.75, 0x800000ff, false);
    set(D3DRS_ALPHABLENDENABLE, 0);
    rect(d, 112, 128, 0.875, 0xff130749, false);
    if native_tail {
        unsafe {
            d.Clear(0, null(), both, 0, 0.375, 9).unwrap();
            let _target = d.GetRenderTarget(0).unwrap();
        }
        set(D3DRS_STENCILENABLE, 1);
        set(D3DRS_STENCILREF, 9);
        rect(d, 96, 112, 0.25, 0xff8a612a, false);
        rect(d, 112, 128, 0.5, 0xffffffff, false);
        set(D3DRS_STENCILENABLE, 0);
    }
    unsafe {
        d.EndScene().unwrap();
    }
}
