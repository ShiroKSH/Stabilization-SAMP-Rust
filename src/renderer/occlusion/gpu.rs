use super::super::{
    Instance, Target, invalid, output,
    pipeline::{bytes, compile},
};
use super::Tile;
use windows::Win32::Graphics::Direct3D::{D3D11_SRV_DIMENSION_BUFFER, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Result, s};

struct Level {
    width: u32,
    height: u32,
    read: ID3D11ShaderResourceView,
    write: ID3D11UnorderedAccessView,
}
pub(super) struct Pyramid {
    pub size: [u32; 2],
    levels: Vec<Level>,
}
impl Pyramid {
    pub fn new(device: &ID3D11Device, size: [u32; 2]) -> Result<Self> {
        let [mut width, mut height] = size;
        let mut levels = Vec::with_capacity(4);
        for _ in 0..4 {
            width = width.div_ceil(4);
            height = height.div_ceil(4);
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_R32_FLOAT,
                MipLevels: 1,
                ArraySize: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_UNORDERED_ACCESS.0) as u32,
                ..Default::default()
            };
            // SAFETY: separate typed images for each reduction level. No
            // subresource is ever a read and write target at the same time.
            unsafe {
                let image = output(|p| device.CreateTexture2D(&desc, None, Some(p)))?;
                let read = output(|p| device.CreateShaderResourceView(&image, None, Some(p)))?;
                let write = output(|p| device.CreateUnorderedAccessView(&image, None, Some(p)))?;
                levels.push(Level {
                    width,
                    height,
                    read,
                    write,
                });
            }
        }
        Ok(Self { size, levels })
    }
}

fn read_view(
    device: &ID3D11Device,
    data: &ID3D11Buffer,
    format: DXGI_FORMAT,
    count: u32,
) -> Result<ID3D11ShaderResourceView> {
    let spec = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_SRV_DIMENSION_BUFFER,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D11_BUFFER_SRV {
                Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 },
                Anonymous2: D3D11_BUFFER_SRV_1 { NumElements: count },
            },
        },
    };
    unsafe { output(|p| device.CreateShaderResourceView(data, Some(&spec), Some(p))) }
}

struct Output {
    data: ID3D11Buffer,
    view: ID3D11UnorderedAccessView,
}
impl Output {
    fn new(device: &ID3D11Device, words: u32, bind: u32, misc: u32) -> Result<Self> {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: words * 4,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32 | bind,
            MiscFlags: misc,
            ..Default::default()
        };
        let spec = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D11_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: words,
                    Flags: 0,
                },
            },
        };
        // SAFETY: bounds are in 32-bit words. GPU writes stay in the
        // allocated ranges of the submitted frame.
        unsafe {
            let data = output(|p| device.CreateBuffer(&desc, None, Some(p)))?;
            let view = output(|p| device.CreateUnorderedAccessView(&data, Some(&spec), Some(p)))?;
            Ok(Self { data, view })
        }
    }
}

const WORDS: u32 = (size_of::<Instance>() / 4) as u32;
pub(super) struct Buffers {
    source: ID3D11Buffer,
    instances: ID3D11ShaderResourceView,
    tile_count: usize,
    tiles: ID3D11Buffer,
    info: ID3D11ShaderResourceView,
    masks: Output,
    compact: Output,
    args: Output,
    capacity: usize,
}
impl Buffers {
    pub fn fits(&self, source: &ID3D11Buffer, count: usize, tiles: usize) -> bool {
        &self.source == source && self.capacity >= count && self.tile_count >= tiles
    }
    pub fn new(
        device: &ID3D11Device,
        source: &ID3D11Buffer,
        count: usize,
        tiles: usize,
    ) -> Result<Self> {
        let capacity = count.next_power_of_two();
        let tile_count = tiles.next_power_of_two();
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: (size_of::<Tile>() * tile_count) as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut source_desc = D3D11_BUFFER_DESC::default();
        unsafe {
            source.GetDesc(&mut source_desc);
        }
        if source_desc.ByteWidth < WORDS * capacity as u32 * 4 {
            return Err(invalid("instance stream too small"));
        }
        let instances = read_view(
            device,
            source,
            DXGI_FORMAT_R32_UINT,
            source_desc.ByteWidth / 4,
        )?;
        let tiles = unsafe { output(|p| device.CreateBuffer(&desc, None, Some(p)))? };
        let info = read_view(
            device,
            &tiles,
            DXGI_FORMAT_R32G32B32A32_UINT,
            tile_count as u32 * 3,
        )?;
        let masks = Output::new(device, tile_count as u32 * 2, 0, 0)?;
        let compact = Output::new(
            device,
            capacity as u32 * WORDS,
            D3D11_BIND_VERTEX_BUFFER.0 as u32,
            0,
        )?;
        let args = Output::new(
            device,
            tile_count as u32 * 5,
            0,
            D3D11_RESOURCE_MISC_DRAWINDIRECT_ARGS.0 as u32,
        )?;
        Ok(Self {
            source: source.clone(),
            instances,
            tiles,
            info,
            masks,
            compact,
            args,
            capacity,
            tile_count,
        })
    }
    pub fn upload(&self, ctx: &ID3D11DeviceContext, tiles: &[Tile]) -> Result<()> {
        if tiles.len() > self.tile_count {
            return Err(invalid("tile budget exceeded"));
        }
        // SAFETY: the owner discards the previous allocation. Tile contains
        // exactly three uint4 records, including the bit patterns of floats.
        unsafe {
            let mut dest = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&self.tiles, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut dest))?;
            std::ptr::copy_nonoverlapping(tiles.as_ptr(), dest.pData.cast(), tiles.len());
            ctx.Unmap(&self.tiles, 0);
        }
        Ok(())
    }
    pub fn vertices(&self) -> &ID3D11Buffer {
        &self.compact.data
    }
    pub fn arguments(&self) -> &ID3D11Buffer {
        &self.args.data
    }
}
#[derive(Default)]
pub(super) struct Readback {
    target: Option<ID3D11Buffer>,
    capacity: u32,
    draws: u32,
}
impl Readback {
    pub fn copy(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        buffers: &Buffers,
        draws: u32,
    ) -> Result<()> {
        if draws == 0 || draws as usize > buffers.tile_count {
            return Err(invalid("invalid indirect command count"));
        }
        let bytes = draws * super::ARG_BYTES;
        if self.capacity < bytes {
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: bytes.next_power_of_two(),
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            self.target = Some(unsafe { output(|p| device.CreateBuffer(&desc, None, Some(p)))? });
            self.capacity = desc.ByteWidth;
        }
        let region = D3D11_BOX {
            left: 0,
            right: bytes,
            top: 0,
            bottom: 1,
            front: 0,
            back: 1,
        };
        // SAFETY: the indirect table spans five words per draw. Copy only
        // the populated prefix, never the unused capacity of either buffer.
        unsafe {
            ctx.CopySubresourceRegion(
                self.target.as_ref().unwrap(),
                0,
                0,
                0,
                0,
                buffers.arguments(),
                0,
                Some(&region),
            );
        }
        self.draws = draws;
        Ok(())
    }

    pub fn read(&mut self, ctx: &ID3D11DeviceContext, wait: bool) -> Result<Option<(u32, u64)>> {
        if self.draws == 0 {
            return Ok(None);
        }
        let read = self
            .target
            .as_ref()
            .ok_or_else(|| invalid("missing indirect copy"))?;
        let flags = if wait {
            0
        } else {
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging copy has exactly self.draws initialized records.
        // On a busy GPU the normal rendering path keeps the request pending.
        unsafe {
            if let Err(e) = ctx.Map(read, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) {
                if !wait && e.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING
                {
                    return Ok(None);
                }
                return Err(e);
            }
            let mut visible = 0u32;
            let mut indices = 0u64;
            for i in 0..self.draws as usize {
                let ptr = mapped.pData.cast::<u32>().add(i * 5);
                let n = ptr.add(1).read_unaligned();
                visible = visible.saturating_add(n);
                indices = indices.saturating_add(u64::from(n) * u64::from(ptr.read_unaligned()));
            }
            ctx.Unmap(read, 0);
            self.draws = 0;
            Ok(Some((visible, indices)))
        }
    }
}

pub(super) struct Kernels {
    reduce: ID3D11ComputeShader,
    multisampled: ID3D11ComputeShader,
    classify: ID3D11ComputeShader,
    compact: ID3D11ComputeShader,
}
impl Kernels {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        let depth = include_str!("../depth_reduce.hlsl");
        let ms = format!("#define MULTISAMPLED 1\n{depth}");
        let cull = format!(
            "#define INSTANCE_WORDS {WORDS}\n{}",
            include_str!("../occlusion.hlsl")
        );
        let shader = |code: ID3DBlob| unsafe {
            output(|p| device.CreateComputeShader(bytes(&code), None, Some(p)))
        };
        Ok(Self {
            reduce: shader(compile(depth, s!("reduce"), s!("cs_5_0"))?)?,
            multisampled: shader(compile(&ms, s!("reduce"), s!("cs_5_0"))?)?,
            classify: shader(compile(&cull, s!("classify"), s!("cs_5_0"))?)?,
            compact: shader(compile(&cull, s!("compact"), s!("cs_5_0"))?)?,
        })
    }

    pub fn run(
        &self,
        ctx: &ID3D11DeviceContext,
        target: &Target,
        pyramid: &Pyramid,
        data: &Buffers,
        count: u32,
    ) {
        // SAFETY: this is the renderer's immediate context. Remove the DSV
        // before reading depth, release UAVs before IA and indirect reads,
        // then continue the same target without clearing the prefix.
        unsafe {
            ctx.OMSetRenderTargets(None, None);
            ctx.IASetVertexBuffers(
                1,
                1,
                Some([None].as_ptr()),
                Some([0].as_ptr()),
                Some([0].as_ptr()),
            );
            let mut input = &target.depth_samples;
            for (i, level) in pyramid.levels.iter().enumerate() {
                let shader = if i == 0 && target.samples > 1 {
                    &self.multisampled
                } else {
                    &self.reduce
                };
                ctx.CSSetShader(shader, None);
                ctx.CSSetShaderResources(0, Some(&[Some(input.clone())]));
                ctx.CSSetUnorderedAccessViews(
                    0,
                    1,
                    Some([Some(level.write.clone())].as_ptr()),
                    None,
                );
                ctx.Dispatch(level.width.div_ceil(8), level.height.div_ceil(8), 1);
                ctx.CSSetUnorderedAccessViews(0, 1, Some([None].as_ptr()), None);
                input = &level.read;
            }
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| Some(pyramid.levels[i].read.clone()));
            ctx.CSSetShaderResources(
                0,
                Some(&[
                    a,
                    b,
                    c,
                    d,
                    Some(data.instances.clone()),
                    Some(data.info.clone()),
                ]),
            );
            let writes = [
                Some(data.masks.view.clone()),
                Some(data.compact.view.clone()),
                Some(data.args.view.clone()),
            ];
            ctx.CSSetUnorderedAccessViews(0, 3, Some(writes.as_ptr()), None);
            ctx.CSSetShader(&self.classify, None);
            ctx.Dispatch(count, 1, 1);
            ctx.CSSetShader(&self.compact, None);
            ctx.Dispatch(count, 1, 1);
            ctx.CSSetShader(None, None);
            ctx.CSSetShaderResources(0, Some(&[None, None, None, None, None, None]));
            ctx.CSSetUnorderedAccessViews(0, 3, Some([None, None, None].as_ptr()), None);
            ctx.OMSetRenderTargets(Some(&[Some(target.view.clone())]), &target.depth);
        }
    }
}
