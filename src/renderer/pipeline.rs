use super::scene::{Anisotropy, Blend, Cull, MipFilter, RasterState, Sampling};
use super::{invalid, output};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{Fxc::*, ID3DBlob};
use windows::Win32::Graphics::Direct3D9::{
    D3DBLEND, D3DBLEND_DESTCOLOR as DEST, D3DBLEND_INVDESTCOLOR as INV_DEST,
    D3DBLEND_INVSRCALPHA as INV_ALPHA, D3DBLEND_INVSRCCOLOR as INV_COLOR, D3DBLEND_ONE as ONE,
    D3DBLEND_SRCALPHA as ALPHA, D3DBLEND_SRCCOLOR as COLOR, D3DBLEND_ZERO as ZERO,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Error, PCSTR, Result, s};

pub(super) fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: shader bytecode and diagnostics are valid while the blob is alive.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()) }
}
pub(super) fn compile(source: &str, entry: PCSTR, profile: PCSTR) -> Result<ID3DBlob> {
    let (mut code, mut diagnostics) = (None, None);
    // SAFETY: source comes from embedded files or bounded instruction templates.
    // No include handler or file access. Entry names and profiles are static.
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
fn layout() -> [D3D11_INPUT_ELEMENT_DESC; 20] {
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
        element(s!("THRESHOLD"), 0, DXGI_FORMAT_R32_UINT, 1, 68),
        element(s!("HAZE"), 0, DXGI_FORMAT_R8G8B8A8_UINT, 1, 72),
        element(s!("HAZE"), 1, DXGI_FORMAT_R32_UINT, 1, 76),
        element(s!("HAZE"), 2, DXGI_FORMAT_R32G32_FLOAT, 1, 80),
        element(s!("HAZE"), 3, DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 88),
        element(s!("MATERIAL"), 0, DXGI_FORMAT_R32G32B32_UINT, 1, 104),
        element(s!("NORMAL"), 0, DXGI_FORMAT_R32G32B32A32_UINT, 2, 0),
        element(s!("TEXCOORD"), 1, DXGI_FORMAT_R32G32_FLOAT, 2, 16),
        element(s!("MATERIAL"), 1, DXGI_FORMAT_R32G32B32_UINT, 1, 116),
        element(s!("BLENDWEIGHT"), 0, DXGI_FORMAT_R32G32B32A32_FLOAT, 3, 0),
        element(s!("BLENDINDICES"), 0, DXGI_FORMAT_R8G8B8A8_UINT, 3, 16),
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
const EQUATIONS: &[(D3DBLEND, D3DBLEND)] = &[
    (ALPHA, INV_ALPHA),
    (ALPHA, ONE),
    (ONE, ONE),
    (ONE, INV_ALPHA),
    (DEST, ZERO),
    (ZERO, COLOR),
    (ZERO, INV_COLOR),
    (ONE, INV_COLOR),
    (DEST, COLOR),
    (INV_DEST, ONE),
    (ALPHA, ZERO),
    (ZERO, INV_ALPHA),
    (ZERO, ALPHA),
    (INV_ALPHA, ALPHA),
    (ZERO, ONE),
];

/// Fixed-function blending with independent depth testing and writing.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FixedBlend {
    pub(super) test: bool,
    pub(super) write: bool,
    equation: Option<usize>,
}

impl FixedBlend {
    pub(super) fn masked(self, device: &ID3D11Device, mask: u8) -> Result<ID3D11BlendState> {
        let pair = self.equation.map_or((ONE, ZERO), |i| EQUATIONS[i]);
        blending(device, pair, true, mask)
    }

    pub fn new(test: bool, write: bool, pair: (D3DBLEND, D3DBLEND)) -> Result<Self> {
        let equation = if pair == (ONE, ZERO) {
            None
        } else {
            Some(
                EQUATIONS
                    .iter()
                    .position(|&e| e == pair)
                    .ok_or_else(|| invalid("native blend factors"))?,
            )
        };
        Ok(Self {
            test,
            write: test && write,
            equation,
        })
    }
}

fn factor(mode: D3DBLEND) -> Result<(D3D11_BLEND, D3D11_BLEND)> {
    // D3D11 requires an explicit alpha factor even for the common D3D9
    // equation that uses the same component-wise factors for RGBA.
    Ok(match mode {
        ONE => (D3D11_BLEND_ONE, D3D11_BLEND_ONE),
        ZERO => (D3D11_BLEND_ZERO, D3D11_BLEND_ZERO),
        ALPHA => (D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_SRC_ALPHA),
        INV_ALPHA => (D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_INV_SRC_ALPHA),
        COLOR => (D3D11_BLEND_SRC_COLOR, D3D11_BLEND_SRC_ALPHA),
        INV_COLOR => (D3D11_BLEND_INV_SRC_COLOR, D3D11_BLEND_INV_SRC_ALPHA),
        DEST => (D3D11_BLEND_DEST_COLOR, D3D11_BLEND_DEST_ALPHA),
        INV_DEST => (D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_DEST_ALPHA),
        _ => return Err(invalid("invalid fixed blend factor")),
    })
}

fn blending(
    device: &ID3D11Device,
    pair: (D3DBLEND, D3DBLEND),
    legacy_alpha: bool,
    mask: u8,
) -> Result<ID3D11BlendState> {
    let (src, src_alpha) = factor(pair.0)?;
    let (dst, dst_alpha) = factor(pair.1)?;
    let rt = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: (pair != (ONE, ZERO)).into(),
        SrcBlend: src,
        DestBlend: dst,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: if legacy_alpha {
            src_alpha
        } else {
            D3D11_BLEND_ONE
        },
        DestBlendAlpha: if legacy_alpha {
            dst_alpha
        } else {
            D3D11_BLEND_INV_SRC_ALPHA
        },
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: mask,
    };
    let spec = D3D11_BLEND_DESC {
        RenderTarget: [rt; 8],
        ..Default::default()
    };
    // SAFETY: the descriptor contains complete color and alpha equations.
    unsafe { output(|out| device.CreateBlendState(&spec, Some(out))) }
}
pub(super) fn raster_state(
    device: &ID3D11Device,
    cull: Cull,
    bias: i32,
    slope: f32,
) -> Result<ID3D11RasterizerState> {
    make_raster(device, cull, bias, slope, true)
}

fn make_raster(
    device: &ID3D11Device,
    cull: Cull,
    bias: i32,
    slope: f32,
    multisample: bool,
) -> Result<ID3D11RasterizerState> {
    // Both APIs use clockwise fronts. D3D9 names the winding to discard.
    let desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: match cull {
            Cull::None => D3D11_CULL_NONE,
            Cull::Clockwise => D3D11_CULL_FRONT,
            Cull::CounterClockwise => D3D11_CULL_BACK,
        },
        DepthBias: bias,
        SlopeScaledDepthBias: slope,
        DepthClipEnable: true.into(),
        MultisampleEnable: multisample.into(),
        ScissorEnable: true.into(),
        ..Default::default()
    };
    // SAFETY: the complete descriptor only contains checked device state.
    unsafe { output(|out| device.CreateRasterizerState(&desc, Some(out))) }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum VertexMode {
    #[default]
    Model,
    Animated,
    ScreenQuad,
}

pub(super) struct Pipeline {
    layout: ID3D11InputLayout,
    line_state: ID3D11RasterizerState,
    line_shader: ID3D11GeometryShader,
    line_view: ID3D11Buffer,
    line_pixels: [ID3D11PixelShader; 2],
    vs: ID3D11VertexShader,
    animated: ID3D11VertexShader,
    screen: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    layered: ID3D11PixelShader,
    raster: [ID3D11RasterizerState; 3],
    samplers: Vec<ID3D11SamplerState>,
    opaque: ID3D11DepthStencilState,
    transparent: ID3D11DepthStencilState,
    overlay: ID3D11DepthStencilState,
    alpha: ID3D11BlendState,
    additive: ID3D11BlendState,
    fixed: Vec<ID3D11BlendState>,
}
impl Pipeline {
    pub fn new(assets: &super::Assets) -> Result<Self> {
        let device = &assets.device;
        let source = include_str!("mesh.hlsl");
        let v = compile(source, s!("project"), s!("vs_5_0"))?;
        let line = compile(
            &format!("{source}\n{}", include_str!("line.hlsl")),
            s!("lineStrip"),
            s!("gs_5_0"),
        )?;
        let line_desc = D3D11_BUFFER_DESC {
            ByteWidth: 16,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let animated = compile(source, s!("animate"), s!("vs_5_0"))?;
        let screen = compile(source, s!("screenQuad"), s!("vs_5_0"))?;
        let source = if assets.description().is_ok_and(|d| d.VendorId == 0x10de) {
            std::borrow::Cow::Owned(format!("#define NVIDIA_UNORM 1\n{source}"))
        } else {
            std::borrow::Cow::Borrowed(source)
        };
        let p = compile(&source, s!("surface"), s!("ps_5_0"))?;
        let line_pixel = |header: &str| -> Result<ID3D11PixelShader> {
            let code = compile(
                &format!("{header}{source}\n{}", include_str!("line.hlsl")),
                s!("lineSurface"),
                s!("ps_5_0"),
            )?;
            unsafe { output(|out| device.CreatePixelShader(bytes(&code), None, Some(out))) }
        };
        let layered = compile(
            &format!("#define TWO_STAGES 1\n{source}"),
            s!("surface"),
            s!("ps_5_0"),
        )?;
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
                line_state: make_raster(device, Cull::None, 0, 0., false)?,
                line_shader: output(|out| {
                    device.CreateGeometryShader(bytes(&line), None, Some(out))
                })?,
                line_view: output(|out| device.CreateBuffer(&line_desc, None, Some(out)))?,
                line_pixels: [line_pixel("")?, line_pixel("#define TWO_STAGES 1\n")?],
                vs: output(|out| device.CreateVertexShader(bytes(&v), None, Some(out)))?,
                animated: output(|out| {
                    device.CreateVertexShader(bytes(&animated), None, Some(out))
                })?,
                screen: output(|out| device.CreateVertexShader(bytes(&screen), None, Some(out)))?,
                ps: output(|out| device.CreatePixelShader(bytes(&p), None, Some(out)))?,
                layered: output(|out| device.CreatePixelShader(bytes(&layered), None, Some(out)))?,
                raster: [
                    raster_state(device, Cull::None, 0, 0.)?,
                    raster_state(device, Cull::Clockwise, 0, 0.)?,
                    raster_state(device, Cull::CounterClockwise, 0, 0.)?,
                ],
                samplers,
                opaque: depth(device, true, true)?,
                transparent: depth(device, true, false)?,
                overlay: depth(device, false, false)?,
                alpha: blending(device, (ALPHA, INV_ALPHA), false, 15)?,
                additive: blending(device, (ALPHA, ONE), false, 15)?,
                fixed: EQUATIONS
                    .iter()
                    .map(|&pair| blending(device, pair, true, 15))
                    .collect::<Result<_>>()?,
            })
        }
    }
    pub fn line_raster(&self, expanded: bool) -> &ID3D11RasterizerState {
        if expanded {
            &self.raster[0]
        } else {
            &self.line_state
        }
    }

    pub fn line_viewport(&self, ctx: &ID3D11DeviceContext, view: D3D11_VIEWPORT) {
        // SAFETY: the four constants fill exactly one owned 16-byte buffer.
        unsafe {
            let viewport = [view.Width, view.Height, view.TopLeftX, view.TopLeftY];
            ctx.UpdateSubresource(&self.line_view, 0, None, viewport.as_ptr().cast(), 0, 0);
        }
    }

    pub fn lines(&self, ctx: &ID3D11DeviceContext, enable: bool, layered: bool) {
        // SAFETY: both pixel variants accept the geometry shader's exact output.
        unsafe {
            if enable {
                ctx.GSSetConstantBuffers(0, Some(&[Some(self.line_view.clone())]));
                ctx.GSSetShader(&self.line_shader, None);
                ctx.PSSetShader(&self.line_pixels[usize::from(layered)], None);
            } else {
                ctx.GSSetShader(None, None);
                ctx.PSSetShader(if layered { &self.layered } else { &self.ps }, None);
                ctx.GSSetConstantBuffers(0, Some(&[None]));
            }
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
    pub fn raster(
        &self,
        ctx: &ID3D11DeviceContext,
        mode: RasterState,
        [w, h]: [u32; 2],
        override_state: Option<&ID3D11RasterizerState>,
    ) {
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
        // SAFETY: draw validation bounds the rectangle and the sampler key.
        unsafe {
            ctx.RSSetState(override_state.unwrap_or(&self.raster[index]));
            ctx.RSSetScissorRects(Some(&[clip]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler(mode.sampling).clone())]));
        }
    }

    fn sampler(&self, s: Sampling) -> &ID3D11SamplerState {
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
        &self.samplers[key]
    }

    pub fn detail(
        &self,
        ctx: &ID3D11DeviceContext,
        sample: Option<Sampling>,
        program: Option<&super::shaders::Pair>,
        mode: VertexMode,
    ) {
        // SAFETY: programmable pairs have compatible signatures. All vertex
        // paths use the same decoded mesh and per-instance layout.
        unsafe {
            ctx.VSSetShader(
                program
                    .and_then(|p| p.vertex.as_ref())
                    .unwrap_or(match mode {
                        VertexMode::Model => &self.vs,
                        VertexMode::Animated => &self.animated,
                        VertexMode::ScreenQuad => &self.screen,
                    }),
                None,
            );
            ctx.PSSetShader(
                if let Some(shader) = program.and_then(|p| p.pixel.as_ref()) {
                    shader
                } else if sample.is_some() {
                    &self.layered
                } else {
                    &self.ps
                },
                None,
            );
            ctx.PSSetSamplers(1, Some(&[sample.map(|s| self.sampler(s).clone())]));
        }
    }
    pub fn material(&self, ctx: &ID3D11DeviceContext, mode: Blend) {
        let (depth, blend) = match mode {
            Blend::Opaque => (&self.opaque, None),
            Blend::Alpha => (&self.transparent, Some(&self.alpha)),
            Blend::Additive => (&self.transparent, Some(&self.additive)),
            Blend::Overlay => (&self.overlay, Some(&self.alpha)),
            Blend::Copy => (&self.overlay, None),
            Blend::LegacyAlpha => (&self.transparent, Some(&self.fixed[0])),
            Blend::LegacyOverlay => (&self.overlay, Some(&self.fixed[0])),
            Blend::Fixed(fixed) => {
                let depth = if !fixed.test {
                    &self.overlay
                } else if fixed.write {
                    &self.opaque
                } else {
                    &self.transparent
                };
                (depth, fixed.equation.map(|i| &self.fixed[i]))
            }
        };
        // SAFETY: a null blend state requests the default opaque blend.
        unsafe {
            ctx.OMSetDepthStencilState(depth, 0);
            ctx.OMSetBlendState(blend, None, u32::MAX);
        }
    }
}
