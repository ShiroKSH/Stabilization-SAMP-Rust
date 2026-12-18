//! Screen-space ambient occlusion from current-frame perspective depth.
use super::pipeline::{Pipeline, bytes, compile};
use super::{Blend, FixedBlend, Matrix, Target, invalid, output};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D9::{D3DBLEND_SRCCOLOR, D3DBLEND_ZERO};
use windows::Win32::Graphics::Direct3D11::*;
use windows::core::{Result, s};

#[repr(C)]
struct Lens {
    scale: [f32; 2],
    origin: [f32; 2],
    depth: [f32; 2],
    size: [f32; 2],
    radius: f32,
    strength: f32,
    focal: f32,
    padding: f32,
}
const _: () = assert!(size_of::<Lens>() == 48);

impl Lens {
    fn new(p: &Matrix, [width, height]: [u32; 2], strength: f32) -> Option<Self> {
        // Accept an isolated Direct3D perspective projection, including
        // off-centre and infinite far planes. Never invert a combined view.
        let [
            [x, 0., 0., 0.],
            [0., y, 0., 0.],
            [u, v, a, sign],
            [0., 0., b, 0.],
        ] = *p
        else {
            return None;
        };
        if !p.iter().flatten().all(|v| v.is_finite())
            || sign.abs() != 1.
            || !(0.001..=1000.).contains(&x.abs())
            || !(0.001..=1000.).contains(&y.abs())
            || u.abs() > 4.
            || v.abs() > 4.
            || !(1.0..=1000.).contains(&(a * sign))
            || !(-10000.0..=-0.00001).contains(&b)
        {
            return None;
        }
        let (w, h) = (width as f32, height as f32);
        Some(Self {
            scale: [2. / (w * x), -2. / (h * y)],
            origin: [(-1. - u * sign) / x, (1. - v * sign) / y],
            depth: [a * sign, b],
            size: [w, h],
            radius: 1.5,
            strength,
            focal: h * y.abs() * 0.5,
            padding: 0.,
        })
    }
}

pub(super) struct Pass {
    strength: f32,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    constants: ID3D11Buffer,
    blend: Blend,
}
impl Pass {
    pub fn new(device: &ID3D11Device, samples: u32, percent: u32) -> Result<Self> {
        if !(1..=100).contains(&percent) {
            return Err(invalid("ambient occlusion strength must be 1..100"));
        }
        let source = include_str!("horizon.hlsl");
        let variant = if samples > 1 {
            format!("#define MULTISAMPLED 1\n{source}")
        } else {
            source.to_owned()
        };
        let vs = compile(source, s!("screen"), s!("vs_5_0"))?;
        let ps = compile(&variant, s!("shade"), s!("ps_5_0"))?;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Lens>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: shader bytecode lives through both creation calls.
        unsafe {
            Ok(Self {
                strength: percent as f32 / 100.,
                vs: output(|p| device.CreateVertexShader(bytes(&vs), None, Some(p)))?,
                ps: output(|p| device.CreatePixelShader(bytes(&ps), None, Some(p)))?,
                constants: output(|p| device.CreateBuffer(&desc, None, Some(p)))?,
                blend: Blend::Fixed(FixedBlend::new(
                    false,
                    false,
                    (D3DBLEND_ZERO, D3DBLEND_SRCCOLOR),
                )?),
            })
        }
    }

    pub fn apply(
        &self,
        ctx: &ID3D11DeviceContext,
        target: &Target,
        pipeline: &Pipeline,
        projection: &Matrix,
    ) -> bool {
        let extent = [target.width, target.height];
        let Some(lens) = Lens::new(projection, extent, self.strength) else {
            return false;
        };
        pipeline.raster(ctx, Default::default(), extent);
        pipeline.material(ctx, self.blend);
        // SAFETY: detach depth before sampling it. The triangle has no vertex
        // inputs. A source alpha of one preserves destination alpha. Unbind
        // the depth SRV before restoring the original depth and mesh shaders.
        unsafe {
            let color = [Some(target.view.clone())];
            ctx.OMSetRenderTargets(Some(&color), None);
            ctx.UpdateSubresource(
                &self.constants,
                0,
                None,
                std::ptr::from_ref(&lens).cast(),
                0,
                0,
            );
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(target.depth_samples.clone())]));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.PSSetConstantBuffers(0, Some(&[None]));
            ctx.OMSetRenderTargets(Some(&color), &target.depth);
        }
        pipeline.bind(ctx);
        true
    }
}
