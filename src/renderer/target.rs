use super::scene::Instance;
use super::{invalid, output};
use windows::Win32::Graphics::Direct3D::{
    D3D11_SRV_DIMENSION_TEXTURE2D, D3D11_SRV_DIMENSION_TEXTURE2DMS,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Result;

#[derive(Clone)]
pub(super) struct Target {
    pub width: u32,
    pub height: u32,
    pub color: ID3D11Texture2D,
    pub reader: Option<super::blit::Reader>,
    pub samples: u32,
    pub stencil: bool,
    multisampled: Option<ID3D11Texture2D>,
    pub view: ID3D11RenderTargetView,
    pub depth: ID3D11DepthStencilView,
    pub depth_samples: ID3D11ShaderResourceView,
    readback: Option<ID3D11Texture2D>,
}
pub(super) fn spec(width: u32, height: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    }
}
impl Target {
    pub fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        samples: u32,
        stencil: bool,
    ) -> Result<Self> {
        Self::create(device, width, height, samples, stencil, false)
    }

    pub fn sampled(device: &ID3D11Device, [width, height]: [u32; 2], opaque: bool) -> Result<Self> {
        Self::create(device, width, height, 1, true, opaque)
    }

    fn create(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        samples: u32,
        stencil: bool,
        opaque: bool,
    ) -> Result<Self> {
        if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
            return Err(invalid("invalid render target size"));
        }
        if !matches!(samples, 1 | 2 | 4 | 8) {
            return Err(invalid("invalid multisample count"));
        }
        let rgba = D3D11_TEXTURE2D_DESC {
            Format: if samples > 1 {
                DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
            } else if opaque {
                DXGI_FORMAT_B8G8R8X8_UNORM
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            },
            ..spec(width, height)
        };
        let raster = D3D11_TEXTURE2D_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: samples,
                Quality: 0,
            },
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..rgba
        };
        let (storage, attachment, sampled) = if stencil {
            (
                DXGI_FORMAT_R24G8_TYPELESS,
                DXGI_FORMAT_D24_UNORM_S8_UINT,
                DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
            )
        } else {
            (
                DXGI_FORMAT_R32_TYPELESS,
                DXGI_FORMAT_D32_FLOAT,
                DXGI_FORMAT_R32_FLOAT,
            )
        };
        let z = D3D11_TEXTURE2D_DESC {
            Format: storage,
            BindFlags: (D3D11_BIND_DEPTH_STENCIL.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..raster
        };
        // SAFETY: the two bound attachments share one sample pattern and size.
        // Display, shared output and readback use the single-sample image.
        unsafe {
            if samples > 1
                && (device.CheckMultisampleQualityLevels(DXGI_FORMAT_B8G8R8A8_UNORM, samples)? == 0
                    || device.CheckMultisampleQualityLevels(rgba.Format, samples)? == 0
                    || device.CheckMultisampleQualityLevels(attachment, samples)? == 0)
            {
                return Err(invalid("multisampling unavailable on this device"));
            }
            let color = output(|out| device.CreateTexture2D(&rgba, None, Some(out)))?;
            let multisampled = if samples > 1 {
                Some(output(|out| {
                    device.CreateTexture2D(&raster, None, Some(out))
                })?)
            } else {
                None
            };
            let source = multisampled.as_ref().unwrap_or(&color);
            // Write the original D3D9 channel values. Decode and encode sRGB
            // only while combining samples, preserving fully covered pixels.
            let desc = D3D11_RENDER_TARGET_VIEW_DESC {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DMS,
                ..Default::default()
            };
            let view = output(|out| {
                device.CreateRenderTargetView(source, (samples > 1).then_some(&desc), Some(out))
            })?;
            let buffer = output(|out| device.CreateTexture2D(&z, None, Some(out)))?;
            let write = D3D11_DEPTH_STENCIL_VIEW_DESC {
                Format: attachment,
                ViewDimension: if samples == 1 {
                    D3D11_DSV_DIMENSION_TEXTURE2D
                } else {
                    D3D11_DSV_DIMENSION_TEXTURE2DMS
                },
                ..Default::default()
            };
            let mut read = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: sampled,
                ViewDimension: if samples == 1 {
                    D3D11_SRV_DIMENSION_TEXTURE2D
                } else {
                    D3D11_SRV_DIMENSION_TEXTURE2DMS
                },
                ..Default::default()
            };
            if samples == 1 {
                read.Anonymous.Texture2D = D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                };
            }
            let depth =
                output(|out| device.CreateDepthStencilView(&buffer, Some(&write), Some(out)))?;
            let depth_samples =
                output(|out| device.CreateShaderResourceView(&buffer, Some(&read), Some(out)))?;
            Ok(Self {
                width,
                height,
                color,
                reader: None,
                samples,
                stencil,
                multisampled,
                view,
                depth,
                depth_samples,
                readback: None,
            })
        }
    }

    pub fn resolve(&self, ctx: &ID3D11DeviceContext) {
        if let Some(source) = &self.multisampled {
            // SAFETY: color and source match except for sample count.
            unsafe {
                ctx.ResolveSubresource(&self.color, 0, source, 0, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB);
            }
        }
    }

    pub fn viewport(&self) -> D3D11_VIEWPORT {
        D3D11_VIEWPORT {
            Width: self.width as f32,
            Height: self.height as f32,
            MaxDepth: 1.,
            ..Default::default()
        }
    }

    pub fn bind(&self, ctx: &ID3D11DeviceContext, clear: &[f32; 4]) {
        // SAFETY: both views own their resources until after submission.
        unsafe {
            ctx.OMSetRenderTargets(Some(&[Some(self.view.clone())]), &self.depth);
            ctx.RSSetViewports(Some(&[self.viewport()]));
            ctx.ClearRenderTargetView(&self.view, clear);
        }
        self.clear_depth(ctx, 1.);
    }

    pub fn clear_depth(&self, ctx: &ID3D11DeviceContext, depth: f32) {
        // SAFETY: this view belongs to the active target. Preserve stencil.
        unsafe {
            ctx.ClearDepthStencilView(&self.depth, D3D11_CLEAR_DEPTH.0, depth, 0);
        }
    }

    pub fn clear_stencil(&self, ctx: &ID3D11DeviceContext, value: u8) {
        debug_assert!(self.stencil);
        // SAFETY: only the D24S8 adapter can produce a stencil binding.
        unsafe {
            ctx.ClearDepthStencilView(&self.depth, D3D11_CLEAR_STENCIL.0, 1., value);
        }
    }

    pub fn pixels(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
    ) -> Result<Vec<[u8; 4]>> {
        let staging = match &self.readback {
            Some(t) => t,
            None => {
                let cpu = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..spec(self.width, self.height)
                };
                // SAFETY: CPU access is enabled only on the separate staging resource.
                self.readback
                    .insert(unsafe { output(|p| device.CreateTexture2D(&cpu, None, Some(p)))? })
            }
        };
        let row = (self.width * 4) as usize;
        let mut pixels = vec![[0u8; 4]; (self.width * self.height) as usize];
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: matching formats and sizes. The driver owns any row padding.
        // Allocate before Map so no operation inside the mapped region can unwind.
        unsafe {
            ctx.CopyResource(staging, &self.color);
            ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let stride = mapped.RowPitch as usize;
            if mapped.pData.is_null()
                || stride < row
                || stride
                    .checked_mul(self.height as usize)
                    .is_none_or(|n| n > isize::MAX as usize)
            {
                ctx.Unmap(staging, 0);
                return Err(invalid("invalid readback layout"));
            }
            for y in 0..self.height as usize {
                std::ptr::copy_nonoverlapping(
                    mapped.pData.cast::<u8>().add(y * stride),
                    pixels.as_mut_ptr().cast::<u8>().add(y * row),
                    row,
                );
            }
            ctx.Unmap(staging, 0);
        }
        for pixel in &mut pixels {
            pixel.swap(0, 2);
        }
        Ok(pixels)
    }
}

#[derive(Default)]
pub(super) struct Stream {
    data: Option<ID3D11Buffer>,
    capacity: usize,
}
impl Stream {
    pub fn fill(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        items: &[Instance],
    ) -> Result<&ID3D11Buffer> {
        if self.capacity < items.len() {
            let capacity = items.len().next_power_of_two().max(64);
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: (capacity * size_of::<Instance>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: (D3D11_BIND_VERTEX_BUFFER.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            // SAFETY: the maximum number of instances is limited before preparation.
            self.data = Some(unsafe { output(|out| device.CreateBuffer(&desc, None, Some(out)))? });
            self.capacity = capacity;
        }
        let vb = self
            .data
            .as_ref()
            .ok_or_else(|| invalid("missing instance buffer"))?;
        let mut memory = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: write-discard returns a fresh range large enough for the entire
        // instance array. The buffer is unmapped before binding it for reading.
        unsafe {
            ctx.Map(vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut memory))?;
            std::ptr::copy_nonoverlapping(items.as_ptr(), memory.pData.cast(), items.len());
            ctx.Unmap(vb, 0);
        }
        Ok(vb)
    }
}
