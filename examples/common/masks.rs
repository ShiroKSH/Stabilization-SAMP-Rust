use super::begin_native;
use std::ptr::{null, null_mut};
use windows::Win32::{Foundation::RECT, Graphics::Direct3D9::*};

pub fn draw(d: &IDirect3DDevice9) {
    let points = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            u32::MAX,
            (x / 128.).to_bits(),
            (y / 64.).to_bits(),
        ]
    });
    begin_native(d);
    // SAFETY: populate the exact number of bytes in each color row. Leave
    // any driver padding alone. The quad only reads initialized texels.
    unsafe {
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for arg in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
            d.SetTextureStageState(0, arg, D3DTA_TEXTURE).unwrap();
        }
        for (format, top, bottom) in [
            (D3DFMT_L8, 0, 20),
            (D3DFMT_A8, 20, 40),
            (D3DFMT_A8L8, 40, 64),
        ] {
            let bpp = if format == D3DFMT_A8L8 { 2 } else { 1 };
            let mut slot = None;
            d.CreateTexture(
                128,
                64,
                1,
                0,
                format,
                D3DPOOL_MANAGED,
                &mut slot,
                null_mut(),
            )
            .unwrap();
            let texture = slot.unwrap();
            let mut lock = D3DLOCKED_RECT::default();
            texture.LockRect(0, &mut lock, null(), 0).unwrap();
            assert!(lock.Pitch as usize >= 128 * bpp && !lock.pBits.is_null());
            for y in 0..64 {
                let row = lock.pBits.cast::<u8>().add(y * lock.Pitch as usize);
                for x in 0..128 {
                    let light = (x * 2 + (y & 1)) as u8;
                    let alpha = (255 - x * 2 - (y & 1)) as u8;
                    row.add(x * bpp)
                        .write(if format == D3DFMT_A8 { alpha } else { light });
                    if bpp == 2 {
                        row.add(x * bpp + 1).write(alpha);
                    }
                }
            }
            texture.UnlockRect(0).unwrap();
            d.SetTexture(0, &texture).unwrap();
            d.SetScissorRect(&RECT {
                left: 0,
                top,
                right: 128,
                bottom,
            })
            .unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                .unwrap();
        }
        d.SetTexture(0, None).unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}
