//! Conversion of geometry submitted by a Direct3D 9
//! producer. Ownership of the original stream ends at the synchronous upload.
mod luminance;
mod sprites;
use super::lighting::LightVertex;
use super::{Assets, Matrix, Mesh, Texture, Vertex, invalid};
use crate::executor::{Executor, Report};
pub(super) use sprites::Quad;
use std::ffi::c_void;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Graphics::{Direct3D::*, Direct3D9::*, Dxgi::Common::*};
use windows::core::Result;

#[derive(Clone, Copy)]
pub enum Indices<'a> {
    Sequential,
    Short(&'a [u16]),
    Long(&'a [u32]),
}
impl Indices<'_> {
    fn expand(
        &self,
        n: usize,
        kind: D3DPRIMITIVETYPE,
    ) -> Result<(Vec<u32>, D3D_PRIMITIVE_TOPOLOGY)> {
        let count = match self {
            Self::Sequential => n,
            Self::Short(s) => s.len(),
            Self::Long(s) => s.len(),
        };
        let topology = match kind {
            D3DPT_POINTLIST => D3D_PRIMITIVE_TOPOLOGY_POINTLIST,
            D3DPT_LINELIST => D3D_PRIMITIVE_TOPOLOGY_LINELIST,
            D3DPT_LINESTRIP => D3D_PRIMITIVE_TOPOLOGY_LINESTRIP,
            D3DPT_TRIANGLELIST | D3DPT_TRIANGLEFAN => D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            D3DPT_TRIANGLESTRIP => D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            _ => return Err(invalid("unknown D3D9 primitive")),
        };
        let fan = kind == D3DPT_TRIANGLEFAN;
        if count > 16_777_216 || (fan && !(3..=5_592_407).contains(&count)) {
            return Err(invalid("invalid index count"));
        }
        let at = |i: usize| match self {
            Self::Sequential => i as u32,
            Self::Short(s) => u32::from(s[i]),
            Self::Long(s) => s[i],
        };
        let list = if fan {
            (2..count).flat_map(|i| [at(0), at(i - 1), at(i)]).collect()
        } else {
            (0..count).map(at).collect()
        };
        Ok((list, topology))
    }
}

pub struct Stream<'a> {
    pub fvf: u32,
    pub stride: usize,
    pub vertices: &'a [u8],
    pub indices: Indices<'a>,
    pub primitive: D3DPRIMITIVETYPE,
    /// Full render-target extent. Screen vertices follow the D3D9 pixel centre convention.
    pub extent: [u32; 2],
    /// For XYZBn formats, affine matrices indexed by the vertex's packed UBYTE4.
    pub palette: &'a [Matrix],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct BlendVertex {
    pub weights: [f32; 4],
    pub joints: [u8; 4],
}
const _: () = assert!(size_of::<BlendVertex>() == 20);

pub(super) fn blend_slots(pos: u32) -> Option<u32> {
    match pos {
        D3DFVF_XYZ | D3DFVF_XYZRHW => Some(0),
        D3DFVF_XYZB1 | D3DFVF_XYZB2 | D3DFVF_XYZB3 | D3DFVF_XYZB4 | D3DFVF_XYZB5 => {
            Some((pos - D3DFVF_XYZB1) / 2 + 1)
        }
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub(super) enum Skinning {
    Cpu,
    FixedGpu,
    Program,
}

#[derive(Clone, Copy)]
enum Position {
    Object,
    Screen([f32; 2]),
    Skin {
        weights: usize,
        indexed: bool,
    },
    Shader {
        weights: usize,
        indexed: bool,
        implicit: bool,
    },
}
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
pub(super) struct Channels {
    pub position: usize,
    pub normal: Option<usize>,
    pub diffuse: Option<usize>,
    pub specular: Option<usize>,
    pub uv: Option<usize>,
    pub uv1: Option<usize>,
}
struct Layout {
    position: Position,
    fields: Channels,
}
impl Layout {
    fn parse(source: &Stream<'_>, skinning: Skinning) -> Result<Self> {
        let flags = source.fvf;
        let pos = flags & D3DFVF_POSITION_MASK;
        let indexed = flags & D3DFVF_LASTBETA_UBYTE4 != 0;
        let pairs = flags & D3DFVF_TEXCOUNT_MASK;
        if pairs > D3DFVF_TEX2
            || flags
                & !(D3DFVF_POSITION_MASK
                    | D3DFVF_DIFFUSE
                    | D3DFVF_SPECULAR
                    | D3DFVF_NORMAL
                    | D3DFVF_TEXCOUNT_MASK
                    | D3DFVF_LASTBETA_UBYTE4)
                != 0
        {
            return Err(invalid("unsupported vertex attributes"));
        }
        let (position, mut offset) = match pos {
            D3DFVF_XYZ if !indexed => (Position::Object, 12),
            D3DFVF_XYZRHW if !indexed && flags & D3DFVF_NORMAL == 0 => {
                let [width, height] = source.extent;
                if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
                    return Err(invalid("invalid screen extent"));
                }
                (
                    Position::Screen([2. / width as f32, -2. / height as f32]),
                    16,
                )
            }
            _ => {
                let slots = blend_slots(pos)
                    .filter(|&n| n != 0)
                    .ok_or_else(|| invalid("unsupported vertex position"))?
                    as usize;
                let weights = slots - usize::from(indexed);
                let layout = if matches!(skinning, Skinning::Program) && weights <= 4 {
                    Position::Shader {
                        weights,
                        indexed,
                        implicit: false,
                    }
                } else if matches!(skinning, Skinning::FixedGpu) && weights <= 3 {
                    Position::Shader {
                        weights,
                        indexed,
                        implicit: true,
                    }
                } else if weights > 3
                    || source.palette.is_empty()
                    || source.palette.len() > 256
                    || !source
                        .palette
                        .iter()
                        .flatten()
                        .flatten()
                        .all(|v| v.is_finite())
                {
                    return Err(invalid("invalid matrix palette"));
                } else {
                    Position::Skin { weights, indexed }
                };
                (layout, 12 + slots * 4)
            }
        };
        let normal = (flags & D3DFVF_NORMAL != 0).then_some(offset);
        if normal.is_some() {
            offset += 12;
        }
        let diffuse = (flags & D3DFVF_DIFFUSE != 0).then_some(offset);
        if diffuse.is_some() {
            offset += 4;
        }
        let specular = (flags & D3DFVF_SPECULAR != 0).then_some(offset);
        if specular.is_some() {
            offset += 4;
        }
        let uv = (pairs >= D3DFVF_TEX1).then_some(offset);
        if uv.is_some() {
            offset += 8;
        }
        let uv1 = (pairs == D3DFVF_TEX2).then_some(offset);
        if uv1.is_some() {
            offset += 8;
        }
        if source.stride < offset
            || source.stride > 2048
            || !source.vertices.len().is_multiple_of(source.stride)
        {
            return Err(invalid("invalid vertex stride"));
        }
        Ok(Self {
            position,
            fields: Channels {
                position: 0,
                normal,
                diffuse,
                specular,
                uv,
                uv1,
            },
        })
    }

    fn unpack(
        &self,
        data: &[u8],
        palette: &[Matrix],
        normal_palette: &[Option<super::lighting::Normal>],
    ) -> Option<(Vertex, LightVertex, BlendVertex)> {
        let word = |i: usize| [data[i], data[i + 1], data[i + 2], data[i + 3]];
        let scalar = |i| f32::from_le_bytes(word(i));
        let at = self.fields.position;
        let p = [scalar(at), scalar(at + 4), scalar(at + 8)];
        let source = self
            .fields
            .normal
            .map(|i| [scalar(i), scalar(i + 4), scalar(i + 8)]);
        let mut normal = source.unwrap_or_default();
        let mut v = Vertex {
            position: p,
            ..Vertex::default()
        };
        let mut blend = BlendVertex::default();
        match self.position {
            Position::Object => (),
            Position::Screen([x, y]) => {
                v.position = [(p[0] + 0.5) * x - 1., (p[1] + 0.5) * y + 1., p[2]];
                v.rhw = scalar(at + 12);
            }
            Position::Shader {
                weights,
                indexed,
                implicit,
            } => {
                // D3DDECLTYPE_FLOAT1..3 extend to float4 with zeroes and w=1.
                blend.weights[3] = 1.;
                for (lane, weight) in blend.weights[..weights].iter_mut().enumerate() {
                    *weight = scalar(12 + 4 * lane);
                }
                if indexed {
                    blend.joints = word(12 + 4 * weights);
                }
                if implicit {
                    // Fixed-function blending supplies the last weight. Clear
                    // unused indices before the GPU reads all four components.
                    blend.weights[weights] = 1. - blend.weights[..weights].iter().sum::<f32>();
                    if !blend.weights[..=weights]
                        .iter()
                        .all(|w| (-1e-5..=1.00001).contains(w))
                    {
                        return None;
                    }
                    if !indexed {
                        blend.joints = [0, 1, 2, 3];
                    }
                    blend.weights[weights + 1..].fill(0.);
                    blend.joints[weights + 1..].fill(0);
                }
            }
            Position::Skin { weights, indexed } => {
                let bones = if indexed {
                    word(12 + 4 * weights)
                } else {
                    [0, 1, 2, 3]
                };
                let mut sum = 0.;
                v.position = [0.; 3];
                normal = [0.; 3];
                for (lane, &bone) in bones.iter().take(weights + 1).enumerate() {
                    let weight = if lane == weights {
                        1. - sum
                    } else {
                        scalar(12 + 4 * lane)
                    };
                    if !(-1e-5..=1.00001).contains(&weight) {
                        return None;
                    }
                    if weight == 0. {
                        continue;
                    }
                    sum += weight;
                    let transform = palette.get(bone as usize)?;
                    if let Some(n) = source {
                        let matrix = normal_palette.get(bone as usize)?.as_ref()?;
                        for (axis, value) in normal.iter_mut().enumerate() {
                            *value += weight
                                * (n[0] * matrix[0][axis]
                                    + n[1] * matrix[1][axis]
                                    + n[2] * matrix[2][axis]);
                        }
                    }
                    for (axis, component) in v.position.iter_mut().enumerate() {
                        *component += weight
                            * (p[0] * transform[0][axis]
                                + p[1] * transform[1][axis]
                                + p[2] * transform[2][axis]
                                + transform[3][axis]);
                    }
                }
            }
        }
        if let Some(i) = self.fields.diffuse {
            let [b, g, r, a] = word(i);
            v.rgba = [r, g, b, a];
        }
        if let Some(i) = self.fields.uv {
            v.uv = [scalar(i), scalar(i + 4)];
        }
        let specular = self.fields.specular.map_or([0; 4], |i| {
            let [b, g, r, a] = word(i);
            [r, g, b, a]
        });
        let uv1 = self
            .fields
            .uv1
            .map_or([0.; 2], |i| [scalar(i), scalar(i + 4)]);
        Some((
            v,
            LightVertex {
                normal,
                specular,
                uv1,
            },
            blend,
        ))
    }
}
struct Decode<'a> {
    layout: Layout,
    stream: &'a Stream<'a>,
    output: *mut Vertex,
    lights: Option<*mut LightVertex>,
    blends: Option<*mut BlendVertex>,
    normal_palette: Vec<Option<super::lighting::Normal>>,
    failed: AtomicBool,
}

unsafe fn decode(context: *const c_void, range: Range<usize>) {
    // SAFETY: Layout::parse bounds every field in a record. The executor
    // partitions complete records and joins before any buffer can expire.
    let task = unsafe { &*context.cast::<Decode<'_>>() };
    let stride = task.stream.stride;
    for i in range {
        let data = &task.stream.vertices[i * stride..(i + 1) * stride];
        let Some((v, light, blend)) =
            task.layout
                .unpack(data, task.stream.palette, &task.normal_palette)
        else {
            task.failed.store(true, Relaxed);
            return;
        };
        unsafe {
            task.output.add(i).write(v);
            if let Some(out) = task.lights {
                out.add(i).write(light);
            }
            if let Some(out) = task.blends {
                out.add(i).write(blend);
            }
        }
    }
}

impl Stream<'_> {
    pub fn upload(&self, assets: &Assets, pool: &Executor) -> Result<(Mesh, Report)> {
        self.upload_fields(assets, pool, None, Skinning::Cpu)
    }

    fn layout(&self, channels: Option<Channels>, skinning: Skinning) -> Result<Layout> {
        let mut layout = Layout::parse(self, skinning)?;
        let weighted = matches!(
            layout.position,
            Position::Skin { .. } | Position::Shader { .. }
        );
        if let Some(fields) = channels {
            let size = if matches!(layout.position, Position::Screen(_)) {
                16
            } else {
                12
            };
            if (weighted && fields.position != 0)
                || fields.position > self.stride - size
                || fields.normal.is_some_and(|i| i > self.stride - 12)
                || fields.diffuse.is_some_and(|i| i > self.stride - 4)
                || fields.specular.is_some_and(|i| i > self.stride - 4)
                || fields.uv.is_some_and(|i| i > self.stride - 8)
                || fields.uv1.is_some_and(|i| i > self.stride - 8)
            {
                return Err(invalid("invalid vertex channel offset"));
            }
            layout.fields = fields;
        }
        Ok(layout)
    }

    pub(super) fn upload_fields(
        &self,
        assets: &Assets,
        pool: &Executor,
        channels: Option<Channels>,
        skinning: Skinning,
    ) -> Result<(Mesh, Report)> {
        let layout = self.layout(channels, skinning)?;
        let weighted = matches!(
            layout.position,
            Position::Skin { .. } | Position::Shader { .. }
        );
        let n = self.vertices.len() / self.stride;
        if !(1..=4_194_304).contains(&n) {
            return Err(invalid("invalid vertex count"));
        }
        let (indices, topology) = self.indices.expand(n, self.primitive)?;
        let mut vertices = vec![Vertex::default(); n];
        let mut blends = matches!(layout.position, Position::Shader { .. })
            .then(|| vec![BlendVertex::default(); n]);
        let mut lights = layout
            .fields
            .normal
            .or(layout.fields.specular)
            .or(layout.fields.uv1)
            .map(|_| vec![LightVertex::default(); n]);
        let normal_palette =
            if layout.fields.normal.is_some() && matches!(layout.position, Position::Skin { .. }) {
                self.palette
                    .iter()
                    .map(super::lighting::normal_transform)
                    .collect()
            } else {
                Vec::new()
            };
        let cutoff = if weighted { 2048 } else { 8192 };
        let task = Decode {
            layout,
            stream: self,
            output: vertices.as_mut_ptr(),
            lights: lights.as_mut().map(Vec::as_mut_ptr),
            blends: blends.as_mut().map(Vec::as_mut_ptr),
            normal_palette,
            failed: AtomicBool::new(false),
        };
        // SAFETY: immutable source slices and n exclusive destination slots.
        let report = unsafe { pool.dispatch(n, cutoff, decode, std::ptr::from_ref(&task).cast()) };
        if task.failed.load(Relaxed) {
            return Err(invalid("invalid matrix index or vertex weight"));
        }
        Ok((
            assets.primitive(
                &vertices,
                &indices,
                topology,
                lights.as_deref(),
                blends.as_deref(),
                task.layout.fields.uv1.is_some(),
            )?,
            report,
        ))
    }
}

impl Assets {
    /// Upload one D3D9 mip level. Block-compressed textures stay compressed.
    pub fn raster(
        &self,
        extent: [u32; 2],
        format: D3DFORMAT,
        pitch: u32,
        data: &[u8],
    ) -> Result<Texture> {
        self.raster_levels(extent, format, &[(pitch, data)])
    }

    /// Upload levels from largest to smallest. Each pair is a row pitch in
    /// bytes and the complete rows (or compressed block rows) for one level.
    pub fn raster_levels(
        &self,
        extent: [u32; 2],
        format: D3DFORMAT,
        levels: &[(u32, &[u8])],
    ) -> Result<Texture> {
        self.upload_levels(extent, format, levels, None)
    }

    pub(super) fn upload_levels(
        &self,
        extent: [u32; 2],
        format: D3DFORMAT,
        levels: &[(u32, &[u8])],
        pool: Option<&Executor>,
    ) -> Result<Texture> {
        let target = match format {
            D3DFMT_L8 | D3DFMT_A8L8 => {
                return luminance::upload(self, extent, format == D3DFMT_A8L8, levels, pool);
            }
            D3DFMT_A8 => DXGI_FORMAT_A8_UNORM,
            D3DFMT_A8R8G8B8 => DXGI_FORMAT_B8G8R8A8_UNORM,
            D3DFMT_X8R8G8B8 => DXGI_FORMAT_B8G8R8X8_UNORM,
            D3DFMT_A8B8G8R8 => DXGI_FORMAT_R8G8B8A8_UNORM,
            D3DFMT_R5G6B5 => DXGI_FORMAT_B5G6R5_UNORM,
            D3DFMT_A1R5G5B5 => DXGI_FORMAT_B5G5R5A1_UNORM,
            D3DFMT_A4R4G4B4 => DXGI_FORMAT_B4G4R4A4_UNORM,
            D3DFMT_DXT1 => DXGI_FORMAT_BC1_UNORM,
            D3DFMT_DXT3 => DXGI_FORMAT_BC2_UNORM,
            D3DFMT_DXT5 => DXGI_FORMAT_BC3_UNORM,
            _ => return Err(invalid("unsupported D3D9 texture format")),
        };
        self.texture_data(extent[0], extent[1], target, levels)
    }
}

#[test]
fn gpu_blend_checks_implicit_weights_and_closes_unused_lanes() {
    let decode = |explicit: &[f32], skinning| {
        let mut bytes = vec![0u8; 12];
        for &value in explicit {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&[4, 3, 254, 255]);
        let stream = Stream {
            fvf: (D3DFVF_XYZB1 + 2 * explicit.len() as u32) | D3DFVF_LASTBETA_UBYTE4,
            stride: bytes.len(),
            vertices: &bytes,
            indices: Indices::Sequential,
            primitive: D3DPT_TRIANGLELIST,
            extent: [128, 64],
            palette: &[],
        };
        let layout = Layout::parse(&stream, skinning).ok()?;
        let (_, _, fields) = layout.unpack(&bytes, &[], &[])?;
        Some((fields.weights, fields.joints))
    };
    assert_eq!(
        decode(&[], Skinning::FixedGpu),
        Some(([1., 0., 0., 0.], [4, 0, 0, 0]))
    );
    assert_eq!(
        decode(&[0.25], Skinning::FixedGpu),
        Some(([0.25, 0.75, 0., 0.], [4, 3, 0, 0]))
    );
    assert_eq!(
        decode(&[0.25], Skinning::Program),
        Some(([0.25, 0., 0., 1.], [4, 3, 254, 255]))
    );
    assert_eq!(
        decode(&[0.25; 4], Skinning::Program),
        Some(([0.25; 4], [4, 3, 254, 255]))
    );
    assert!(decode(&[0.25; 4], Skinning::FixedGpu).is_none());
    assert!(decode(&[0.5, 0.75], Skinning::FixedGpu).is_none());
    assert!(decode(&[f32::NAN], Skinning::FixedGpu).is_none());
    assert!(decode(&[0.25], Skinning::Cpu).is_none());
}
