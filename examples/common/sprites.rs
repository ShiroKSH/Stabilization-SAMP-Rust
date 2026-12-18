//! Overlapping screen triangles with independent UVs, winding and RHW.
use super::begin_native;
use std::ptr::{null, null_mut};
use windows::Win32::{Foundation::RECT, Graphics::Direct3D9::*};

pub fn draw(d: &IDirect3DDevice9) {
    // SAFETY: the managed texture has two packed BGRA pixels per row.
    // The device consumes each local vertex and index array synchronously.
    unsafe {
        let mut slot = None;
        d.CreateTexture(
            2,
            2,
            1,
            0,
            D3DFMT_A8R8G8B8,
            D3DPOOL_MANAGED,
            &mut slot,
            null_mut(),
        )
        .unwrap();
        let texture = slot.unwrap();
        let mut lock = D3DLOCKED_RECT::default();
        texture.LockRect(0, &mut lock, null(), 0).unwrap();
        assert!(lock.Pitch >= 8 && !lock.pBits.is_null());
        for (i, color) in [0xfffca936u32, 0xffc7e9fd, 0xff59c7ac, 0xffaa8797]
            .into_iter()
            .enumerate()
        {
            lock.pBits
                .cast::<u8>()
                .add((i / 2) * lock.Pitch as usize + (i % 2) * 4)
                .cast::<u32>()
                .write_unaligned(color);
        }
        texture.UnlockRect(0).unwrap();
        begin_native(d);
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE | D3DFVF_TEX2)
            .unwrap();
        d.SetTexture(0, &texture).unwrap();
        d.SetTextureStageState(0, D3DTSS_COLOROP, D3DTOP_MODULATE.0 as u32)
            .unwrap();
        d.SetTextureStageState(0, D3DTSS_COLORARG2, D3DTA_TEXTURE)
            .unwrap();
        d.SetTextureStageState(0, D3DTSS_TEXCOORDINDEX, 0).unwrap();
        d.SetRenderState(D3DRS_ALPHABLENDENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_SRCBLEND, D3DBLEND_SRCALPHA.0 as u32)
            .unwrap();
        d.SetRenderState(D3DRS_DESTBLEND, D3DBLEND_INVSRCALPHA.0 as u32)
            .unwrap();
        d.SetRenderState(D3DRS_CULLMODE, D3DCULL_CCW.0 as u32)
            .unwrap();
        for n in 0..130 {
            let x = if n < 128 {
                (n % 16) as f32 * 8. - 1.5
            } else {
                145. + n as f32
            };
            let y = (n / 16) as f32 * 8. - 1.5;
            let v = |u: f32, t: f32, color: u32| {
                [
                    (x + 10. * u).to_bits(),
                    (y + 10. * t).to_bits(),
                    (0.25 + 0.125 * t).to_bits(),
                    (1. - 0.5 * u).to_bits(),
                    color,
                    (u * 0.75 + 0.125).to_bits(),
                    (t * 0.75 + 0.125).to_bits(),
                    (0.875 - t * 0.75).to_bits(),
                    (0.125 + u * 0.75).to_bits(),
                ]
            };
            let points = [
                v(0., 0., 0x80e49c5a),
                v(1., 0., 0xc07cccda),
                v(1., 1., 0xacde8aad),
                v(0., 1., 0xf0ffceba),
            ];
            if n == 32 {
                d.SetScissorRect(&RECT {
                    left: 15,
                    top: 2,
                    right: 105,
                    bottom: 29,
                })
                .unwrap();
                d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
            }
            if n == 64 {
                d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
                d.DrawPrimitiveUP(D3DPT_TRIANGLELIST, 1, points.as_ptr().cast(), 36)
                    .unwrap();
                d.SetTextureStageState(0, D3DTSS_TEXCOORDINDEX, 1).unwrap();
            }
            match n % 5 {
                0 => d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 36),
                1 => {
                    let strip = [0, 1, 3, 2].map(|i| points[i]);
                    d.DrawPrimitiveUP(D3DPT_TRIANGLESTRIP, 2, strip.as_ptr().cast(), 36)
                }
                2 => d.DrawIndexedPrimitiveUP(
                    D3DPT_TRIANGLELIST,
                    0,
                    4,
                    2,
                    [0u16, 1, 2, 0, 2, 3].as_ptr().cast(),
                    D3DFMT_INDEX16,
                    points.as_ptr().cast(),
                    36,
                ),
                3 => d.DrawIndexedPrimitiveUP(
                    D3DPT_TRIANGLELIST,
                    0,
                    4,
                    2,
                    [3u32, 0, 1, 1, 2, 3].as_ptr().cast(),
                    D3DFMT_INDEX32,
                    points.as_ptr().cast(),
                    36,
                ),
                _ => {
                    let mut list = [0, 1, 2, 0, 2, 3].map(|i| points[i]);
                    list[3][4] = 0x602faaff;
                    d.DrawPrimitiveUP(D3DPT_TRIANGLELIST, 2, list.as_ptr().cast(), 36)
                }
            }
            .unwrap();
        }
        d.SetTexture(0, None).unwrap();
        d.SetRenderState(D3DRS_ALPHABLENDENABLE, 0).unwrap();
        d.SetTextureStageState(0, D3DTSS_TEXCOORDINDEX, 0).unwrap();
        d.EndScene().unwrap();
    }
}
