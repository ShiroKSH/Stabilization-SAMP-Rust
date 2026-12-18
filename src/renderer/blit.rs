//! Copy the current colour buffer or a previously produced texture on the GPU.
//! All copies and updates run on the same immediate context as the draws.
use super::{Assets, Target, Texture, invalid, output, target::spec};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
};
use windows::core::{Interface, Result};

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Region {
    pub origin: [u32; 2],
    pub extent: [u32; 2],
    pub size: [u32; 2],
    pub linear: u32,
    pub opaque: u32,
    pub offset: [u32; 2],
    pub patch: [u32; 2],
}
#[repr(C)]
struct Parameters {
    region: Region,
    whole: [u32; 2],
    fraction: [u32; 2],
}
const _: () = assert!(size_of::<Parameters>() == 64);

impl Region {
    fn parameters(self) -> Parameters {
        // Enlargement spans the outer texel centres, reduction the full
        // source interval. Truncating the fixed-point step also resolves
        // nearest-neighbour ties consistently at fractional scale factors.
        let step: [u64; 2] = std::array::from_fn(|i| {
            let adjust = u32::from(self.patch[i] > self.extent[i]);
            (u64::from(self.extent[i] - adjust) << 20) / u64::from(self.patch[i] - adjust)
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
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Parameters>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: the embedded code is static and the buffer matches the shader layout.
        unsafe {
            Ok(Self {
                shader: output(|p| device.CreateComputeShader(shader!("transfer"), None, Some(p)))?,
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
    format: DXGI_FORMAT,
    dest: Destination,
    image: Texture,
}

#[derive(Default)]
pub(super) struct Cache {
    kernel: Option<Arc<Kernel>>,
    slots: Vec<Arc<Slot>>,
}

struct Input {
    image: Texture,
    raw: ID3D11Texture2D,
    size: [u32; 2],
    format: DXGI_FORMAT,
}

impl Input {
    fn new(image: Texture) -> Result<Self> {
        // SAFETY: our sampled render targets and snapshots use an entire
        // single-level image. Bound the direct copy against its real size.
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        let raw: ID3D11Texture2D = unsafe {
            let raw = image.0.view.GetResource()?.cast::<ID3D11Texture2D>()?;
            raw.GetDesc(&mut desc);
            raw
        };
        if desc.MipLevels != 1
            || desc.ArraySize != 1
            || desc.SampleDesc.Count != 1
            || !matches!(
                desc.Format,
                DXGI_FORMAT_B8G8R8A8_UNORM
                    | DXGI_FORMAT_B8G8R8X8_UNORM
                    | DXGI_FORMAT_R8G8B8A8_UNORM
            )
        {
            return Err(invalid("invalid colour copy input"));
        }
        Ok(Self {
            image,
            raw,
            size: [desc.Width, desc.Height],
            format: desc.Format,
        })
    }
}

pub(super) struct Transfer {
    pub after: usize,
    region: Region,
    source: Option<Input>,
    previous: Option<Texture>,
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
        let [width, height] = self
            .source
            .as_ref()
            .map_or([target.width, target.height], |s| s.size);
        if r.origin[0].saturating_add(r.extent[0]) > width
            || r.origin[1].saturating_add(r.extent[1]) > height
        {
            return Err(invalid("colour copy out of bounds"));
        }
        if self.source.is_none()
            && matches!(self.slot.dest, Destination::Filter(..))
            && target.reader.is_none()
        {
            target.reader = Some(Reader::new(assets, target)?);
        }
        // SAFETY: the source and each version of a destination have distinct
        // storage. Only reads of the current attachment require a resolve.
        unsafe {
            if self.source.is_none() {
                ctx.OMSetRenderTargets(None, None);
                target.resolve(ctx);
            }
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
                    let src = self.source.as_ref().map_or(&target.color, |s| &s.raw);
                    ctx.CopySubresourceRegion(dst, 0, 0, 0, 0, src, 0, Some(&area));
                }
                Destination::Filter(kernel, view) => {
                    let input = if let Some(src) = &self.source {
                        &src.image
                    } else {
                        let input = target.reader.as_ref().unwrap();
                        if let Some(raw) = &input.raw {
                            ctx.CopyResource(raw, &target.color);
                        }
                        &input.sample
                    };
                    ctx.UpdateSubresource(
                        &kernel.params,
                        0,
                        None,
                        std::ptr::from_ref(&r.parameters()).cast(),
                        0,
                        0,
                    );
                    ctx.CSSetConstantBuffers(0, Some(&[Some(kernel.params.clone())]));
                    let previous = self.previous.as_ref().map(|t| t.0.view.clone());
                    ctx.CSSetShaderResources(0, Some(&[Some(input.0.view.clone()), previous]));
                    ctx.CSSetUnorderedAccessViews(0, 1, Some([Some(view.clone())].as_ptr()), None);
                    ctx.CSSetShader(&kernel.shader, None);
                    ctx.Dispatch(r.size[0].div_ceil(8), r.size[1].div_ceil(8), 1);
                    ctx.CSSetShader(None, None);
                    ctx.CSSetUnorderedAccessViews(0, 1, Some([None].as_ptr()), None);
                    ctx.CSSetShaderResources(0, Some(&[None, None]));
                    ctx.CSSetConstantBuffers(0, Some(&[None]));
                }
            }
            if self.source.is_none() {
                ctx.OMSetRenderTargets(Some(&[Some(target.view.clone())]), &target.depth);
            }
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
        source: Option<Texture>,
        previous: Option<Texture>,
    ) -> Result<(Transfer, bool)> {
        let size = region.size;
        let source = source.map(Input::new).transpose()?;
        let previous = previous.map(Input::new).transpose()?;
        let direct = region.extent == size && region.opaque == 0 && previous.is_none();
        let format = if direct {
            source
                .as_ref()
                .map_or(DXGI_FORMAT_B8G8R8A8_UNORM, |s| s.format)
        } else {
            DXGI_FORMAT_R8G8B8A8_UNORM
        };
        if slot > self.slots.len()
            || size.iter().any(|n| !(1..=4096).contains(n))
            || region.extent.contains(&0)
            || region.patch.contains(&0)
            || (0..2).any(|i| region.offset[i].saturating_add(region.patch[i]) > size[i])
            || (region.patch != size) != previous.is_some()
            || previous.as_ref().is_some_and(|p| p.size != size)
        {
            return Err(invalid("invalid colour copy"));
        }
        let create = self.slots.get(slot).is_none_or(|s| {
            s.size != size
                || s.format != format
                || matches!(s.dest, Destination::Direct(_)) != direct
        });
        if create {
            let mut desc = spec(size[0], size[1]);
            desc.Format = format;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            if !direct {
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
            let next = Arc::new(Slot {
                size,
                format,
                image,
                dest,
            });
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
                source,
                previous: previous.map(|p| p.image),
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
        offset: [0; 2],
        patch: [29, 17],
        linear: 1,
        opaque: 1,
    };
    let (copy, allocated) = cache.prepare(&assets, 0, 1, region, None, None).unwrap();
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
    let (_, allocated) = cache.prepare(&assets, 0, 1, region, None, None).unwrap();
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
            None,
            None,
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
                },
                None,
                None,
            )
            .is_err()
    );
}

#[test]
fn patch_keeps_previous_pixels_on_warp() {
    use super::{Blend, Draw, Driver, Frame, Renderer, Vertex};
    use crate::executor::Executor;
    let pool = Executor::new(0).unwrap();
    let mut gpu = Renderer::new(Driver::Warp, 16, 8).unwrap();
    let assets = gpu.assets();
    let mut cache = Cache::default();
    let source = [3, 94, 152, 125];
    let border = [110, 9, 81, 129];
    let src = assets.texture(1, 1, &[source]).unwrap();
    let previous = assets.texture(16, 8, &[border; 128]).unwrap();
    let region = Region {
        origin: [0; 2],
        extent: [1; 2],
        size: [16, 8],
        linear: 1,
        opaque: 1,
        offset: [2, 1],
        patch: [11, 6],
    };
    for (area, base) in [
        (region, None),
        (region, Some(src.clone())),
        (
            Region {
                offset: [6, 1],
                ..region
            },
            Some(previous.clone()),
        ),
        (
            Region {
                patch: [0, 1],
                ..region
            },
            Some(previous.clone()),
        ),
    ] {
        assert!(
            cache
                .prepare(&assets, 0, 0, area, Some(src.clone()), base)
                .is_err()
        );
    }
    let (patch, _) = cache
        .prepare(&assets, 0, 0, region, Some(src), Some(previous))
        .unwrap();
    let v = [[0f32, 0f32], [1., 0.], [1., 1.], [0., 1.]].map(|[u, v]| Vertex {
        position: [u * 2. - 1., 1. - v * 2., 0.5],
        uv: [u, v],
        ..Default::default()
    });
    let mut d = Draw::new(assets.mesh(&v, &[0, 1, 2, 2, 3, 0]).unwrap());
    d.texture = Some(patch.image());
    d.blend = Blend::Copy;
    d.copy_phase = 1;
    let frame = Frame {
        draws: vec![d],
        ..Default::default()
    };
    let stats = gpu
        .draw_composite(&frame, &pool, None, None, None, &[patch])
        .unwrap();
    assert_eq!(stats.colour_copies, 1);
    for (i, p) in gpu.pixels().unwrap().iter().enumerate() {
        let inside = (2..13).contains(&(i % 16)) && (1..7).contains(&(i / 16));
        assert_eq!(
            *p,
            if inside { [3, 94, 152, 255] } else { border },
            "pixel {i}"
        );
    }
}
