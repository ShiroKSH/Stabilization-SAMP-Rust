//! Explicit pixel depth must override both nearer and farther geometry.
use super::{
    begin_native,
    effects::compile,
    stencil::{attach, rect},
};
use std::ptr::null;
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::{BOOL, s};

const VERTEX: &str = r"
void main(float4 position:POSITION, float4 color:COLOR0,
          out float4 clip:POSITION, out float4 ink:COLOR0) {
    clip=position;
    ink=color;
}";

const SIMPLE: &str = r"
float4 limits:register(c7);
void main(float4 ink:COLOR0, out float4 pixel:COLOR0, out float depth:DEPTH) {
    pixel=ink;
    depth=limits.x;
}";

const WITH_BRANCH: &str = r"
float4 limits:register(c7);
bool nearPlane:register(b3);
void main(float4 ink:COLOR0, out float4 pixel:COLOR0, out float depth:DEPTH) {
    pixel=ink;
    [branch] if(nearPlane) depth=limits.x;
    else depth=limits.y;
}";

pub fn draw(d: &IDirect3DDevice9, mode: D3DMULTISAMPLE_TYPE, pair: bool) {
    let code = if pair {
        compile(WITH_BRANCH, s!("ps_3_0"))
    } else {
        compile(SIMPLE, s!("ps_2_0"))
    };
    let transform = pair.then(|| compile(VERTEX, s!("vs_3_0")));
    attach(d, mode);
    begin_native(d);
    // SAFETY: the programs are END-terminated compiler outputs. One full
    // rectangle and the smaller passes all stay inside the 128x64 target.
    unsafe {
        d.Clear(0, null(), D3DCLEAR_ZBUFFER as u32, 0, 1., 0)
            .unwrap();
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        d.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ZFUNC, D3DCMP_LESSEQUAL.0 as u32)
            .unwrap();
        rect(d, 0, 128, 0.5, 0xff00ff00, false);
        let ps = d.CreatePixelShader(code.as_ptr()).unwrap();
        d.SetPixelShader(&ps).unwrap();
        if let Some(vs) = &transform {
            let shader = d.CreateVertexShader(vs.as_ptr()).unwrap();
            d.SetVertexShader(&shader).unwrap();
            d.SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE).unwrap();
        }
        for left in [0u32, 64] {
            let near = left == 0;
            let z = if near { 0.875f32 } else { 0.125 };
            let limits = [if near || pair { 0.25f32 } else { 0.75 }, 0.75, 0., 0.];
            d.SetPixelShaderConstantF(7, limits.as_ptr(), 1).unwrap();
            if pair {
                d.SetPixelShaderConstantB(3, &BOOL::from(near), 1).unwrap();
                let x = left as f32 / 64. - 1.;
                let v = [[x, 1.], [x + 1., 1.], [x + 1., -1.], [x, -1.]]
                    .map(|[a, b]| [a.to_bits(), b.to_bits(), z.to_bits(), 0xffff0000]);
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, v.as_ptr().cast(), 16)
                    .unwrap();
            } else {
                rect(d, left, left + 64, z, 0xffff0000, false);
            }
        }
        d.SetPixelShader(None).unwrap();
        d.SetVertexShader(None).unwrap();
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        rect(d, 0, 96, 0.375, 0xff0000ff, false);
        d.SetRenderState(D3DRS_ZENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}
