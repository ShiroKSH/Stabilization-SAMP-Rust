//! The same geometry projected into different parts of a shared depth buffer.
use super::{
    begin_native,
    stencil::{attach, rect},
};
use std::ptr::null;
use windows::Win32::{Foundation::RECT, Graphics::Direct3D9::*};

pub fn draw(d: &IDirect3DDevice9, mode: D3DMULTISAMPLE_TYPE) {
    attach(d, mode);
    begin_native(d);
    let full = D3DVIEWPORT9 {
        Width: 128,
        Height: 64,
        MaxZ: 1.,
        ..Default::default()
    };
    let inset = D3DVIEWPORT9 {
        X: 7,
        Y: 9,
        Width: 48,
        Height: 40,
        MinZ: 0.2,
        MaxZ: 0.8,
    };
    let right = D3DVIEWPORT9 {
        X: 71,
        MinZ: 0.6,
        MaxZ: 0.9,
        ..inset
    };
    let world = |x: f32, y: f32| [x.to_bits(), y.to_bits(), 0.25f32.to_bits(), 0xffc15a13];
    let face = [
        world(-0.75, 0.8),
        world(0.75, 0.8),
        world(0.75, -0.8),
        world(-0.75, -0.8),
    ];
    // SAFETY: all vertices live through the immediate calls on the window thread.
    unsafe {
        d.Clear(0, null(), D3DCLEAR_ZBUFFER as u32, 0, 1., 0)
            .unwrap();
        d.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        rect(d, 0, 128, 0.56, 0xff172841, false);
        d.SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE).unwrap();
        for view in [
            inset,
            right,
            D3DVIEWPORT9 {
                X: 83,
                Width: 24,
                ..inset
            },
        ] {
            d.SetViewport(&view).unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, face.as_ptr().cast(), 16)
                .unwrap();
        }
        let line = [world(-0.75, -0.3), world(0.75, 0.5)].map(|mut p| {
            p[2] = 0.05f32.to_bits();
            p[3] = 0xffecd86b;
            p
        });
        d.SetViewport(&inset).unwrap();
        d.DrawPrimitiveUP(D3DPT_LINELIST, 1, line.as_ptr().cast(), 16)
            .unwrap();
        d.SetViewport(&right).unwrap();
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for bottom in [6, 26] {
            d.SetScissorRect(&RECT {
                left: 4,
                top: 1,
                right: 110,
                bottom,
            })
            .unwrap();
            rect(d, 0, 128, 0.29, 0xff20dc77, false);
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.SetViewport(&full).unwrap();
        rect(d, 123, 128, 0.15, 0xffacdcff, false);
        d.EndScene().unwrap();
    }
}
