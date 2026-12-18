use super::begin_native;
use std::ptr::{null, null_mut};
use windows::Win32::{Foundation::RECT, Graphics::Direct3D9::*};

fn paint(image: &IDirect3DTexture9, color: u32, area: Option<RECT>, flags: u32) {
    let (width, height) = area.map_or((512, 512), |a| {
        ((a.right - a.left) as usize, (a.bottom - a.top) as usize)
    });
    let mut lock = D3DLOCKED_RECT::default();
    let data = vec![color; width];
    // SAFETY: all requested rectangles are within the 512x512 surface.
    // Copy only the requested pixels, including on a partial lock.
    unsafe {
        image
            .LockRect(
                0,
                &mut lock,
                area.as_ref().map_or(null(), std::ptr::from_ref),
                flags,
            )
            .unwrap();
        assert!(!lock.pBits.is_null() && lock.Pitch >= (width * 4) as i32);
        for row in 0..height {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                lock.pBits.cast::<u8>().add(row * lock.Pitch as usize),
                width * 4,
            );
        }
        image.UnlockRect(0).unwrap();
    }
}

pub fn draw(d: &IDirect3DDevice9) {
    let make = |usage, pool| {
        let mut slot = None;
        unsafe {
            d.CreateTexture(
                512,
                512,
                1,
                usage,
                D3DFMT_A8R8G8B8,
                pool,
                &mut slot,
                null_mut(),
            )
            .unwrap();
        }
        slot.unwrap()
    };
    let texture = make(D3DUSAGE_DYNAMIC as u32, D3DPOOL_DEFAULT);
    let source = make(0, D3DPOOL_SYSTEMMEM);
    let uv = 0.5f32.to_bits();
    let points = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            u32::MAX,
            uv,
            uv,
        ]
    });
    paint(&source, 0xff248cb3, None, 0);
    paint(&texture, 0xffbb4f11, None, D3DLOCK_DISCARD as u32);
    begin_native(d);
    // SAFETY: one texture is modified between draws, each lock is released
    // before sampling. The quad always has four complete 28-byte vertices.
    unsafe {
        d.SetTexture(0, &texture).unwrap();
        for arg in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
            d.SetTextureStageState(0, arg, D3DTA_TEXTURE).unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for i in 0..8 {
            match i {
                2 => paint(
                    &texture,
                    0xff22bb88,
                    Some(RECT {
                        left: 248,
                        top: 248,
                        right: 264,
                        bottom: 264,
                    }),
                    D3DLOCK_NO_DIRTY_UPDATE as u32,
                ),
                4 => d.UpdateTexture(&source, &texture).unwrap(),
                6 => paint(&texture, 0xff7711ee, None, D3DLOCK_DISCARD as u32),
                _ => {}
            }
            d.SetScissorRect(&RECT {
                left: i * 16,
                top: 0,
                right: (i + 1) * 16,
                bottom: 64,
            })
            .unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                .unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
        paint(&texture, 0xff121212, None, D3DLOCK_DISCARD as u32);
        d.SetTexture(0, None).unwrap();
    }
}
