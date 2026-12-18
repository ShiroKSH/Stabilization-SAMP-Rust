//! Reference scenes that consume intermediate copies of the back buffer.
use super::{begin_native, targets::face};
use std::ptr::{null, null_mut};
use windows::Win32::{Foundation::RECT, Graphics::Direct3D9::*};

pub fn texture(d: &IDirect3DDevice9, size: [u32; 2], format: D3DFORMAT) -> IDirect3DTexture9 {
    let mut image = None;
    unsafe {
        d.CreateTexture(
            size[0],
            size[1],
            1,
            D3DUSAGE_RENDERTARGET as u32,
            format,
            D3DPOOL_DEFAULT,
            &mut image,
            null_mut(),
        )
        .unwrap();
    }
    image.unwrap()
}

pub fn panel(d: &IDirect3DDevice9, t: &IDirect3DTexture9, x: f32, w: f32) {
    // SAFETY: sample a complete local image, then detach it before any write.
    unsafe {
        d.SetTexture(0, t).unwrap();
        for arg in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
            d.SetTextureStageState(0, arg, D3DTA_TEXTURE).unwrap();
        }
        face(d, x, 0., w, 64., u32::MAX);
        d.SetTexture(0, None).unwrap();
        for arg in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
            d.SetTextureStageState(0, arg, D3DTA_DIFFUSE).unwrap();
        }
    }
}

pub fn half(d: &IDirect3DDevice9) {
    let image = texture(d, [64, 32], D3DFMT_X8R8G8B8);
    scaled(d, &image, None, D3DTEXF_LINEAR, 27);
}

pub fn layers(d: &IDirect3DDevice9) {
    let image = texture(d, [128, 64], D3DFMT_A8R8G8B8);
    // SAFETY: both copies target the same complete texture between scenes.
    unsafe {
        let dst = image.GetSurfaceLevel(0).unwrap();
        begin_native(d);
        face(d, 0., 0., 64., 64., 0xaaff0000);
        face(d, 64., 0., 64., 64., 0xbb0000ff);
        d.EndScene().unwrap();
        let a = d.GetRenderTarget(0).unwrap();
        d.StretchRect(&a, null(), &dst, null(), D3DTEXF_NONE)
            .unwrap();
        d.BeginScene().unwrap();
        panel(d, &image, 0., 64.);
        face(d, 64., 0., 64., 64., 0xcc00ff00);
        d.EndScene().unwrap();
        let b = d.GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO).unwrap();
        d.StretchRect(&b, null(), &dst, null(), D3DTEXF_NONE)
            .unwrap();
        d.BeginScene().unwrap();
        panel(d, &image, 64., 64.);
        d.EndScene().unwrap();
    }
}

pub fn pattern(d: &IDirect3DDevice9, phase: u32) {
    begin_native(d);
    for row in 0..8 {
        for col in 0..16 {
            let code = (phase + 31 * col + 7 * row) & 255;
            face(
                d,
                (col * 8) as f32,
                (row * 8) as f32,
                8.,
                8.,
                (0x80000000 | ((code & 127) << 24)) | (code << 16) | ((row * 35) << 8) | (col * 16),
            );
        }
    }
    unsafe {
        d.EndScene().unwrap();
    }
}

pub fn scaled(
    d: &IDirect3DDevice9,
    image: &IDirect3DTexture9,
    from: Option<RECT>,
    filter: D3DTEXTUREFILTERTYPE,
    phase: u32,
) {
    // SAFETY: the back buffer is acquired before the first clear and kept
    // through the transfer. No operations occur through the original device.
    unsafe {
        let source = d.GetRenderTarget(0).unwrap();
        pattern(d, phase);
        d.StretchRect(
            &source,
            from.as_ref().map_or(null(), std::ptr::from_ref),
            &image.GetSurfaceLevel(0).unwrap(),
            null(),
            filter,
        )
        .unwrap();
        d.BeginScene().unwrap();
        panel(d, image, 0., 128.);
        d.EndScene().unwrap();
    }
}

pub fn patch(d: &IDirect3DDevice9, phase: u32) {
    let source = texture(d, [64, 64], D3DFMT_A8R8G8B8);
    let [base, next, unused] = std::array::from_fn(|_| texture(d, [32, 32], D3DFMT_A8R8G8B8));
    // SAFETY: all four transfers refer to different source and destination
    // surfaces. Only the first draw to the main surface precedes the patch.
    unsafe {
        let back = d.GetRenderTarget(0).unwrap();
        let image = source.GetSurfaceLevel(0).unwrap();
        let a = base.GetSurfaceLevel(0).unwrap();
        let b = next.GetSurfaceLevel(0).unwrap();
        d.SetRenderTarget(0, &image).unwrap();
        begin_native(d);
        face(d, 0., 0., 32., 64., 0xaaf03100 | (phase & 255));
        face(d, 32., 0., 32., 64., 0xbb1132cd);
        d.EndScene().unwrap();
        d.SetRenderTarget(0, &back).unwrap();
        d.StretchRect(
            &image,
            null(),
            &unused.GetSurfaceLevel(0).unwrap(),
            null(),
            D3DTEXF_POINT,
        )
        .unwrap();
        d.StretchRect(&image, null(), &a, null(), D3DTEXF_LINEAR)
            .unwrap();
        d.StretchRect(&a, null(), &b, null(), D3DTEXF_NONE).unwrap();
        begin_native(d);
        face(d, 0., 0., 64., 64., 0x7f6534ac);
        d.EndScene().unwrap();
        let left = RECT {
            left: 0,
            top: 0,
            right: 16,
            bottom: 32,
        };
        let inset = RECT {
            left: 19,
            top: 4,
            right: 29,
            bottom: 28,
        };
        d.StretchRect(&b, &left, &a, &inset, D3DTEXF_POINT).unwrap();
        d.BeginScene().unwrap();
        panel(d, &base, 64., 64.);
        d.EndScene().unwrap();
    }
}
