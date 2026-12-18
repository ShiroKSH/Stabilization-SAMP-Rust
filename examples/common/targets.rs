//! Produce three local render textures and sample two in the main scene.
use super::begin_native;
use std::ptr::null_mut;
use windows::Win32::Graphics::Direct3D9::*;

pub struct Images(pub [IDirect3DTexture9; 3]);

pub(super) fn face(d: &IDirect3DDevice9, x: f32, y: f32, width: f32, height: f32, color: u32) {
    let v = [[0f32, 0f32], [1., 0.], [1., 1.], [0., 1.]].map(|[u, v]| {
        [
            (x + u * width - 0.5).to_bits(),
            (y + v * height - 0.5).to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            color,
            u.to_bits(),
            v.to_bits(),
        ]
    });
    // SAFETY: the four complete vertices live until the immediate call returns.
    unsafe {
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, v.as_ptr().cast(), 28)
            .unwrap();
    }
}
impl Images {
    pub fn new(d: &IDirect3DDevice9) -> Self {
        Self(
            [
                (64, D3DFMT_A8R8G8B8),
                (32, D3DFMT_X8R8G8B8),
                (16, D3DFMT_A8R8G8B8),
            ]
            .map(|(side, format)| {
                let mut slot = None;
                unsafe {
                    d.CreateTexture(
                        side,
                        side,
                        1,
                        D3DUSAGE_RENDERTARGET as u32,
                        format,
                        D3DPOOL_DEFAULT,
                        &mut slot,
                        null_mut(),
                    )
                    .unwrap();
                }
                slot.unwrap()
            }),
        )
    }
    pub fn produce(&self, d: &IDirect3DDevice9, phase: u32, read: bool) {
        // SAFETY: these surfaces belong to the same device. Each is unbound
        // before it is read as a texture. Keep the original buffer until restored.
        unsafe {
            let main = d.GetRenderTarget(0).unwrap();
            for (index, image) in self.0.iter().enumerate() {
                let surface = image.GetSurfaceLevel(0).unwrap();
                d.SetRenderTarget(0, &surface).unwrap();
                begin_native(d);
                let width = (8 >> index) as f32;
                for n in 0..64u32 {
                    let color = 0x9b000000
                        | ((n * 3 + phase % 32) << 16)
                        | ((n * 2) << 8)
                        | (index as u32 * 40 + phase % 32);
                    face(
                        d,
                        (n % 8) as f32 * width,
                        (n / 8) as f32 * width,
                        width,
                        width,
                        color,
                    );
                }
                d.EndScene().unwrap();
                if index == 0 && read {
                    let data = super::read_back_buffer(d).unwrap();
                    assert_eq!(data.len(), 4096);
                    assert_eq!(data[0], [(phase % 32) as u8, 0, (phase % 32) as u8, 155]);
                }
            }
            d.SetRenderTarget(0, &main).unwrap();
        }
    }

    pub fn present_scene(&self, d: &IDirect3DDevice9) {
        begin_native(d);
        unsafe {
            for arg in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
                d.SetTextureStageState(0, arg, D3DTA_TEXTURE).unwrap();
            }
            for i in 0..2 {
                d.SetTexture(0, &self.0[i]).unwrap();
                face(d, i as f32 * 64., 0., 64., 64., u32::MAX);
            }
            d.SetTexture(0, None).unwrap();
            d.EndScene().unwrap();
        }
    }
}

pub fn draw(d: &IDirect3DDevice9) {
    let images = Images::new(d);
    images.produce(d, 7, false);
    images.present_scene(d);
}

impl Images {
    pub fn chain(&self, d: &IDirect3DDevice9, phase: u32) {
        // SAFETY: sample only the preceding attachment, then unbind it
        // before restoring the application's main buffer.
        unsafe {
            let main = d.GetRenderTarget(0).unwrap();
            for index in 0..3 {
                let surface = self.0[index].GetSurfaceLevel(0).unwrap();
                d.SetRenderTarget(0, &surface).unwrap();
                begin_native(d);
                let side = (64 >> index) as f32;
                if index == 0 {
                    face(d, 0., 0., 32., 64., 0xffac5100 | (phase & 255));
                    face(
                        d,
                        32.,
                        0.,
                        32.,
                        64.,
                        0xff320000 | ((phase & 255) << 8) | 0x7f,
                    );
                } else {
                    d.SetTexture(0, &self.0[index - 1]).unwrap();
                    d.SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_TEXTURE)
                        .unwrap();
                    face(d, 0., 0., side, side, u32::MAX);
                    d.SetTexture(0, None).unwrap();
                }
                d.EndScene().unwrap();
            }
            d.SetRenderTarget(0, &main).unwrap();
        }
    }

    pub fn finish_chain(&self, d: &IDirect3DDevice9) {
        begin_native(d);
        unsafe {
            d.SetTexture(0, &self.0[2]).unwrap();
            d.SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_TEXTURE)
                .unwrap();
            face(d, 0., 0., 128., 64., u32::MAX);
            d.SetTexture(0, None).unwrap();
            d.EndScene().unwrap();
        }
    }
}
