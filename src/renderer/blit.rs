//! Capture the current colour buffer between groups without a CPU readback.
//! All copies and updates run on the same immediate context as the draws.
use super::{
    Assets, Target, Texture, invalid, output,
    pipeline::{bytes, compile},
    target::spec,
};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::core::{Result, s};

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Region {
    pub origin: [u32; 2],
    pub extent: [u32; 2],
    pub size: [u32; 2],
    pub linear: u32,
    pub opaque: u32,
}
#[repr(C)]
struct Parameters {
    region: Region,
    whole: [u32; 2],
    fraction: [u32; 2],
}
const _: () = assert!(size_of::<Parameters>() == 48);

impl Region {
    fn parameters(self) -> Parameters {
        // Enlargement spans the outer texel centres, reduction the full
        // source interval. Truncating the fixed-point step also resolves
        // nearest-neighbour ties consistently at fractional scale factors.
        let step: [u64; 2] = std::array::from_fn(|i| {
            let adjust = u32::from(self.size[i] > self.extent[i]);
            (u64::from(self.extent[i] - adjust) << 20) / u64::from(self.size[i] - adjust)
        });
        Parameters {
            region: self,
            whole: step.map(|k| (k >> 20) as u32),
            fraction: step.map(|k| (k & 0xfffff) as u32),
        }
    }
}

struct Kernel {
    shader: ID3D11ComputeShader,
    params: ID3D11Buffer,
}
impl Kernel {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let cs = compile(include_str!("blit.hlsl"), s!("transfer"), s!("cs_5_0"))?;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Parameters>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: the blob remains live and the buffer matches the shader layout.
        unsafe {
            Ok(Self {
                shader: output(|p| device.CreateComputeShader(bytes(&cs), None, Some(p)))?,
                params: output(|p| device.CreateBuffer(&desc, None, Some(p)))?,
            })
        }
    }
}

#[derive(Clone)]
pub(super) struct Reader {
    raw: Option<ID3D11Texture2D>,
    sample: Texture,
}

impl Reader {
    fn new(assets: &Assets, target: &Target) -> Result<Self> {
        // MSAA resolve stores encoded colours. Read those exact bytes through
        // UNORM rather than decoding sRGB a second time in a texture load.
        let raw = if target.samples > 1 {
            let desc = spec(target.width, target.height);
            Some(unsafe { output(|p| assets.device.CreateTexture2D(&desc, None, Some(p)))? })
        } else {
            None
        };
        let sample = assets.sampled_image(raw.as_ref().unwrap_or(&target.color))?;
        Ok(Self { raw, sample })
    }
}

enum Destination {
    Direct(ID3D11Texture2D),
    Filter(Arc<Kernel>, ID3D11UnorderedAccessView),
}

struct Slot {
    size: [u32; 2],
    dest: Destination,
    image: Texture,
}

#[derive(Default)]
pub(super) struct Cache {
    kernel: Option<Arc<Kernel>>,
    slots: Vec<Arc<Slot>>,
}

pub(super) struct Transfer {
    pub after: usize,
    region: Region,
    slot: Arc<Slot>,
}

impl Transfer {
    pub fn image(&self) -> Texture {
        self.slot.image.clone()
    }

    pub fn execute(
        &self,
        assets: &Assets,
        ctx: &ID3D11DeviceContext,
        target: &mut Target,
    ) -> Result<()> {
        let r = self.region;
        if r.origin[0].saturating_add(r.extent[0]) > target.width
            || r.origin[1].saturating_add(r.extent[1]) > target.height
        {
            return Err(invalid("colour copy out of bounds"));
        }
        if matches!(self.slot.dest, Destination::Filter(..)) && target.reader.is_none() {
            target.reader = Some(Reader::new(assets, target)?);
        }
        // SAFETY: the source and each version of a destination have distinct
        // storage. Unbind before the copy, and reattach without clearing depth.
        unsafe {
            ctx.OMSetRenderTargets(None, None);
            target.resolve(ctx);
            match &self.slot.dest {
                Destination::Direct(dst) => {
                    let [left, top] = r.origin;
                    let area = D3D11_BOX {
                        left,
                        top,
                        front: 0,
                        right: left + r.extent[0],
                        bottom: top + r.extent[1],
                        back: 1,
                    };
                    ctx.CopySubresourceRegion(dst, 0, 0, 0, 0, &target.color, 0, Some(&area));
                }
                Destination::Filter(kernel, view) => {
                    let input = target.reader.as_ref().unwrap();
                    if let Some(raw) = &input.raw {
                        ctx.CopyResource(raw, &target.color);
                    }
                    ctx.UpdateSubresource(
                        &kernel.params,
                        0,
                        None,
                        std::ptr::from_ref(&r.parameters()).cast(),
                        0,
                        0,
                    );
                    ctx.CSSetConstantBuffers(0, Some(&[Some(kernel.params.clone())]));
                    ctx.CSSetShaderResources(0, Some(&[Some(input.sample.0.view.clone())]));
                    ctx.CSSetUnorderedAccessViews(0, 1, Some([Some(view.clone())].as_ptr()), None);
                    ctx.CSSetShader(&kernel.shader, None);
                    ctx.Dispatch(r.size[0].div_ceil(8), r.size[1].div_ceil(8), 1);
                    ctx.CSSetShader(None, None);
                    ctx.CSSetUnorderedAccessViews(0, 1, Some([None].as_ptr()), None);
                    ctx.CSSetShaderResources(0, Some(&[None]));
                    ctx.CSSetConstantBuffers(0, Some(&[None]));
                }
            }
            ctx.OMSetRenderTargets(Some(&[Some(target.view.clone())]), &target.depth);
        }
        Ok(())
    }
}

impl Cache {
    pub fn truncate(&mut self, n: usize) {
        self.slots.truncate(n);
    }

    pub fn prepare(
        &mut self,
        assets: &Assets,
        slot: usize,
        after: usize,
        region: Region,
    ) -> Result<(Transfer, bool)> {
        let size = region.size;
        let direct = region.extent == size && region.opaque == 0;
        if slot > self.slots.len()
            || size.iter().any(|n| !(1..=4096).contains(n))
            || region.extent.contains(&0)
        {
            return Err(invalid("invalid colour copy"));
        }
        let create = self
            .slots
            .get(slot)
            .is_none_or(|s| s.size != size || matches!(s.dest, Destination::Direct(_)) != direct);
        if create {
            let mut desc = spec(size[0], size[1]);
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            if !direct {
                desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
                desc.BindFlags |= D3D11_BIND_UNORDERED_ACCESS.0 as u32;
            }
            // SAFETY: the one-level single-sample resource belongs to this device.
            let surface =
                unsafe { output(|p| assets.device.CreateTexture2D(&desc, None, Some(p)))? };
            let image = assets.sampled_image(&surface)?;
            let dest = if direct {
                Destination::Direct(surface)
            } else {
                if self.kernel.is_none() {
                    self.kernel = Some(Arc::new(Kernel::new(&assets.device)?));
                }
                let view = unsafe {
                    output(|p| {
                        assets
                            .device
                            .CreateUnorderedAccessView(&surface, None, Some(p))
                    })?
                };
                Destination::Filter(self.kernel.as_ref().unwrap().clone(), view)
            };
            let next = Arc::new(Slot { size, image, dest });
            if slot == self.slots.len() {
                self.slots.push(next);
            } else {
                self.slots[slot] = next;
            }
        }
        Ok((
            Transfer {
                after,
                region,
                slot: self.slots[slot].clone(),
            },
            create,
        ))
    }
}

#[test]
fn copy_splits_identical_draw_states_on_warp() {
    use super::{Blend, Draw, Driver, Frame, Renderer, Vertex};
    use crate::executor::Executor;
    let pool = Executor::new(0).unwrap();
    let mut gpu = Renderer::with_samples(Driver::Warp, 64, 32, 2).unwrap();
    let assets = gpu.assets();
    let v = [
        [-1., 1., 0.5],
        [1., 1., 0.5],
        [1., -1., 0.5],
        [-1., -1., 0.5],
    ]
    .map(|position| Vertex {
        position,
        uv: [0.5, 0.5],
        ..Default::default()
    });
    let mesh = assets.mesh(&v, &[0, 1, 2, 2, 3, 0]).unwrap();
    let mut cache = Cache::default();
    let region = Region {
        origin: [0, 0],
        extent: [64, 32],
        size: [29, 17],
        linear: 1,
        opaque: 1,
    };
    let (copy, allocated) = cache.prepare(&assets, 0, 1, region).unwrap();
    assert!(allocated);
    let solid = |phase, tint| {
        let mut d = Draw::new(mesh.clone());
        d.copy_phase = phase;
        d.tint = tint;
        d.blend = Blend::Copy;
        d
    };
    let mut last = solid(1, [255; 4]);
    last.texture = Some(copy.image());
    let mut invisible = solid(1, [0; 4]);
    invisible.world[3][0] = 5.;
    let frame = Frame {
        draws: vec![
            solid(0, [0, 255, 0, 64]),
            invisible,
            solid(1, [255, 0, 0, 128]),
            last,
        ],
        ..Default::default()
    };
    let stats = gpu
        .draw_composite(&frame, &pool, None, None, None, &[copy])
        .unwrap();
    assert_eq!((stats.culled, stats.draws, stats.colour_copies), (1, 3, 1));
    let pixels = gpu.pixels().unwrap();
    assert!(
        pixels.iter().all(|p| *p == [0, 255, 0, 255]),
        "{:?}",
        pixels[0]
    );
    let (_, allocated) = cache.prepare(&assets, 0, 1, region).unwrap();
    assert!(!allocated);
    let (_, allocated) = cache
        .prepare(
            &assets,
            0,
            1,
            Region {
                extent: [29, 17],
                opaque: 0,
                ..region
            },
        )
        .unwrap();
    assert!(allocated);
    assert!(
        cache
            .prepare(
                &assets,
                0,
                1,
                Region {
                    size: [4097, 5],
                    ..region
                }
            )
            .is_err()
    );
}
