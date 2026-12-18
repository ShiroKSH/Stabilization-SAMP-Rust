use super::scene::{Anisotropy, Blend, Cull, MipFilter, RasterState};
use super::{invalid, output};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{Fxc::*, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Error, PCSTR, Result, s};

fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: shader bytecode and diagnostics are valid while the blob is alive.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()) }
}
pub(super) fn compile(source: &str, entry: PCSTR, profile: PCSTR) -> Result<ID3DBlob> {
    let (mut code, mut diagnostics) = (None, None);
    // SAFETY: the source is embedded at compile time. No includes, macros, or
    // external shader files. All entry names and target profiles are static.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            entry,
            profile,
            D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut diagnostics),
        )
    };
    if let Err(e) = result {
        if let Some(log) = diagnostics {
            return Err(Error::new(
                e.code(),
                String::from_utf8_lossy(bytes(&log)).trim_end_matches('\0'),
            ));
        }
        return Err(e);
    }
    code.ok_or_else(|| invalid("shader compiler produced no code"))
}
fn layout() -> [D3D11_INPUT_ELEMENT_DESC; 16] {
    let element = |semantic, index, format, slot, offset| D3D11_INPUT_ELEMENT_DESC {
        SemanticName: semantic,
        SemanticIndex: index,
        Format: format,
        InputSlot: slot,
        AlignedByteOffset: offset,
        InputSlotClass: if slot != 1 {
            D3D11_INPUT_PER_VERTEX_DATA
        } else {
            D3D11_INPUT_PER_INSTANCE_DATA
        },
        InstanceDataStepRate: u32::from(slot == 1),
    };
    [
        element(s!("POSITION"), 0, DXGI_FORMAT_R32G32B32_FLOAT, 0, 0),
        element(s!("COLOR"), 0, DXGI_FORMAT_R8G8B8A8_UNORM, 0, 12),
        element(s!("TEXCOORD"), 0, DXGI_FORMAT_R32G32_FLOAT, 0, 16),
        element(s!("RHW"), 0, DXGI_FORMAT_R32_FLOAT, 0, 24),
        element(s!("TRANSFORM"), 0, DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 0),
        element(s!("TRANSFORM"), 1, DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 16),
        element(s!("TRANSFORM"), 2, DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 32),
        element(s!("TRANSFORM"), 3, DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 48),
        element(s!("COLOR"), 1, DXGI_FORMAT_R8G8B8A8_UNORM, 1, 64),
        element(s!("THRESHOLD"), 0, DXGI_FORMAT_R32_FLOAT, 1, 68),
        element(s!("HAZE"), 0, DXGI_FORMAT_R8G8B8A8_UINT, 1, 72),
        element(s!("HAZE"), 1, DXGI_FORMAT_R32_UINT, 1, 76),
        element(s!("HAZE"), 2, DXGI_FORMAT_R32G32_FLOAT, 1, 80),
        element(s!("HAZE"), 3, DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 88),
        element(s!("LIGHTBASE"), 0, DXGI_FORMAT_R32_UINT, 1, 104),
        element(s!("NORMAL"), 0, DXGI_FORMAT_R32G32B32A32_UINT, 2, 0),
    ]
}

fn depth(device: &ID3D11Device, test: bool, write: bool) -> Result<ID3D11DepthStencilState> {
    let face = D3D11_DEPTH_STENCILOP_DESC {
        StencilFailOp: D3D11_STENCIL_OP_KEEP,
        StencilDepthFailOp: D3D11_STENCIL_OP_KEEP,
        StencilPassOp: D3D11_STENCIL_OP_KEEP,
        StencilFunc: D3D11_COMPARISON_ALWAYS,
    };
    let desc = D3D11_DEPTH_STENCIL_DESC {
        DepthEnable: test.into(),
        DepthWriteMask: if write {
            D3D11_DEPTH_WRITE_MASK_ALL
        } else {
            D3D11_DEPTH_WRITE_MASK_ZERO
        },
        DepthFunc: D3D11_COMPARISON_LESS_EQUAL,
        FrontFace: face,
        BackFace: face,
        ..Default::default()
    };
    // SAFETY: all descriptors are synchronous, and the output owns the state.
    unsafe { output(|out| device.CreateDepthStencilState(&desc, Some(out))) }
}
fn blending(device: &ID3D11Device, add: bool, legacy_alpha: bool) -> Result<ID3D11BlendState> {
    let rt = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: D3D11_BLEND_SRC_ALPHA,
        DestBlend: if add {
            D3D11_BLEND_ONE
        } else {
            D3D11_BLEND_INV_SRC_ALPHA
        },
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: if legacy_alpha {
            D3D11_BLEND_SRC_ALPHA
        } else {
            D3D11_BLEND_ONE
        },
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let spec = D3D11_BLEND_DESC {
        RenderTarget: [rt; 8],
        ..Default::default()
    };
    // SAFETY: the descriptor contains complete color and alpha equations.
    unsafe { output(|out| device.CreateBlendState(&spec, Some(out))) }
}
pub(super) struct Pipeline {
    layout: ID3D11InputLayout,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    raster: [ID3D11RasterizerState; 3],
    samplers: Vec<ID3D11SamplerState>,
    opaque: ID3D11DepthStencilState,
    transparent: ID3D11DepthStencilState,
    overlay: ID3D11DepthStencilState,
    alpha: ID3D11BlendState,
    additive: ID3D11BlendState,
    legacy_alpha: ID3D11BlendState,
}
impl Pipeline {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        let source = include_str!("mesh.hlsl");
        let v = compile(source, s!("project"), s!("vs_5_0"))?;
        let p = compile(source, s!("surface"), s!("ps_5_0"))?;
        let raster = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: true.into(),
            MultisampleEnable: true.into(),
            ScissorEnable: true.into(),
            ..Default::default()
        };
        let sampler = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_WRAP,
            AddressV: D3D11_TEXTURE_ADDRESS_WRAP,
            AddressW: D3D11_TEXTURE_ADDRESS_WRAP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxAnisotropy: 1,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        // D3D11 defaults to clockwise front faces. The D3D9 state names the
        // winding to discard, so clockwise maps to front-face culling.
        let make_raster = |mode| {
            let spec = D3D11_RASTERIZER_DESC {
                CullMode: mode,
                ..raster
            };
            unsafe { output(|out| device.CreateRasterizerState(&spec, Some(out))) }
        };
        let address = |clamp: bool| {
            if clamp {
                D3D11_TEXTURE_ADDRESS_CLAMP
            } else {
                D3D11_TEXTURE_ADDRESS_WRAP
            }
        };
        let mut samplers = Vec::with_capacity(80);
        for key in 0..48 {
            let desc = D3D11_SAMPLER_DESC {
                Filter: match (key >= 32, key & 3) {
                    (true, 0) => D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    (true, 1) => D3D11_FILTER_MIN_POINT_MAG_MIP_LINEAR,
                    (true, 2) => D3D11_FILTER_MIN_LINEAR_MAG_POINT_MIP_LINEAR,
                    (true, _) => D3D11_FILTER_MIN_MAG_POINT_MIP_LINEAR,
                    (false, 0) => D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                    (false, 1) => D3D11_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT,
                    (false, 2) => D3D11_FILTER_MIN_LINEAR_MAG_MIP_POINT,
                    (false, _) => D3D11_FILTER_MIN_MAG_MIP_POINT,
                },
                MaxLOD: if key < 16 { 0. } else { f32::MAX },
                AddressU: address(key & 4 != 0),
                AddressV: address(key & 8 != 0),
                ..sampler
            };
            samplers.push(unsafe { output(|out| device.CreateSamplerState(&desc, Some(out)))? });
        }
        for quality in [2, 4, 8, 16] {
            for key in 0..8 {
                let desc = D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_ANISOTROPIC,
                    MaxAnisotropy: quality,
                    AddressU: address(key & 1 != 0),
                    AddressV: address(key & 2 != 0),
                    MaxLOD: if key & 4 == 0 { 0. } else { f32::MAX },
                    ..sampler
                };
                samplers
                    .push(unsafe { output(|out| device.CreateSamplerState(&desc, Some(out)))? });
            }
        }
        // SAFETY: the compiled vertex shader defines the exact input signature.
        unsafe {
            Ok(Self {
                layout: output(|out| device.CreateInputLayout(&layout(), bytes(&v), Some(out)))?,
                vs: output(|out| device.CreateVertexShader(bytes(&v), None, Some(out)))?,
                ps: output(|out| device.CreatePixelShader(bytes(&p), None, Some(out)))?,
                raster: [
                    make_raster(D3D11_CULL_NONE)?,
                    make_raster(D3D11_CULL_FRONT)?,
                    make_raster(D3D11_CULL_BACK)?,
                ],
                samplers,
                opaque: depth(device, true, true)?,
                transparent: depth(device, true, false)?,
                overlay: depth(device, false, false)?,
                alpha: blending(device, false, false)?,
                additive: blending(device, true, false)?,
                legacy_alpha: blending(device, false, true)?,
            })
        }
    }
    pub fn bind(&self, ctx: &ID3D11DeviceContext) {
        // SAFETY: all states belong to the immediate context's device.
        unsafe {
            ctx.IASetInputLayout(&self.layout);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
        }
    }
    pub fn raster(&self, ctx: &ID3D11DeviceContext, mode: RasterState, [w, h]: [u32; 2]) {
        let [l, t, r, b] = mode.scissor.unwrap_or([0, 0, w, h]);
        let clip = RECT {
            left: l as i32,
            top: t as i32,
            right: r as i32,
            bottom: b as i32,
        };
        let index = match mode.cull {
            Cull::None => 0,
            Cull::Clockwise => 1,
            Cull::CounterClockwise => 2,
        };
        let s = mode.sampling;
        let key = if s.anisotropy != Anisotropy::Off {
            48 + 8 * (s.anisotropy as usize - 1)
                + usize::from(s.clamp_u)
                + 2 * usize::from(s.clamp_v)
                + 4 * usize::from(s.mip == MipFilter::Linear)
        } else {
            usize::from(s.point_min)
                | (usize::from(s.point_mag) << 1)
                | (usize::from(s.clamp_u) << 2)
                | (usize::from(s.clamp_v) << 3)
                | match s.mip {
                    MipFilter::Disabled => 0,
                    MipFilter::Point => 16,
                    MipFilter::Linear => 32,
                }
        };
        // SAFETY: draw validation bounds the rectangle. Both state arrays
        // were created on this context's device before the worker started.
        unsafe {
            ctx.RSSetState(&self.raster[index]);
            ctx.RSSetScissorRects(Some(&[clip]));
            ctx.PSSetSamplers(0, Some(&[Some(self.samplers[key].clone())]));
        }
    }
    pub fn material(&self, ctx: &ID3D11DeviceContext, mode: Blend) {
        let (depth, blend) = match mode {
            Blend::Opaque => (&self.opaque, None),
            Blend::Alpha => (&self.transparent, Some(&self.alpha)),
            Blend::Additive => (&self.transparent, Some(&self.additive)),
            Blend::Overlay => (&self.overlay, Some(&self.alpha)),
            Blend::Copy => (&self.overlay, None),
            Blend::LegacyAlpha => (&self.transparent, Some(&self.legacy_alpha)),
            Blend::LegacyOverlay => (&self.overlay, Some(&self.legacy_alpha)),
        };
        // SAFETY: a null blend state requests the default opaque blend.
        unsafe {
            ctx.OMSetDepthStencilState(depth, 0);
            ctx.OMSetBlendState(blend, None, u32::MAX);
        }
    }
}
