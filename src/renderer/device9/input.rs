mod indices;
mod retained;
use super::super::d3d9::{Channels, Indices, Skinning, Stream};
use super::super::{Assets, Draw, Matrix, Mesh, Texture};
use super::state::{Bone, Material, palette};
use super::textures::Surface;
use super::{Device, Executor, invalid};
pub(super) use retained::Snapshots;
use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ptr::null_mut;
use std::sync::{Arc, OnceLock};
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::{Interface, Result};

pub(super) enum RawDraw {
    Immediate {
        kind: D3DPRIMITIVETYPE,
        n: u32,
        vertices: *const c_void,
        stride: u32,
        indexed: Option<(u32, u32, *const c_void, D3DFORMAT)>,
    },
    Bound {
        kind: D3DPRIMITIVETYPE,
        start: u32,
        n: u32,
        indexed: Option<(i32, u32, u32)>,
    },
}

pub(super) struct Packet {
    pub geometry: Arc<Geometry>,
    pub pose: Vec<Bone>,
    pub material: Material,
    state: Option<IDirect3DStateBlock9>,
}

struct Vertices {
    data: Vec<u8>,
    joints: Vec<u8>,
    digest: OnceLock<u64>,
}

impl Hash for Vertices {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // The first worker to encounter a shared stream scans its bytes.
        // CPU-baked poses still hash their own bone matrices and index lists.
        self.digest
            .get_or_init(|| {
                let mut hasher = DefaultHasher::new();
                self.data.hash(&mut hasher);
                hasher.finish()
            })
            .hash(state);
    }
}
impl PartialEq for Vertices {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data && self.joints == other.joints
    }
}
impl Eq for Vertices {}

#[derive(Hash, Eq, PartialEq)]
pub(super) struct Geometry {
    channels: Channels,
    palette: Vec<Bone>,
    kind: i32,
    fvf: u32,
    n: u32,
    stride: u32,
    source: Arc<Vertices>,
    indices: IndexList,
}

#[derive(Clone, Hash, Eq, PartialEq)]
enum IndexList {
    Sequential,
    Short(Arc<Values<u16>>),
    Long(Arc<Values<u32>>),
}
struct Values<T> {
    data: Vec<T>,
    digest: OnceLock<u64>,
}
impl<T> Values<T> {
    fn new(data: Vec<T>) -> Arc<Self> {
        Arc::new(Self {
            data,
            digest: OnceLock::new(),
        })
    }
}
impl<T: Eq> PartialEq for Values<T> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
    }
}
impl<T: Eq> Eq for Values<T> {}
impl<T: Hash> Hash for Values<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.digest
            .get_or_init(|| {
                let mut h = DefaultHasher::new();
                self.data.hash(&mut h);
                h.finish()
            })
            .hash(state);
    }
}

impl IndexList {
    fn view(&self) -> Indices<'_> {
        match self {
            Self::Sequential => Indices::Sequential,
            Self::Short(data) => Indices::Short(&data.data),
            Self::Long(data) => Indices::Long(&data.data),
        }
    }

    fn bytes(&self) -> &[u8] {
        let (ptr, len) = match self {
            Self::Sequential => return &[],
            Self::Short(data) => (data.data.as_ptr().cast(), size_of_val(data.data.as_slice())),
            Self::Long(data) => (data.data.as_ptr().cast(), size_of_val(data.data.as_slice())),
        };
        // SAFETY: u16 and u32 contain no padding. Windows uses little-endian
        // storage and the byte slice borrows the immutable array.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

fn span(kind: D3DPRIMITIVETYPE, n: u32) -> Result<u32> {
    if n == 0 || n > 1_048_576 {
        return Err(invalid("invalid primitive count"));
    }
    Ok(match kind {
        D3DPT_POINTLIST => n,
        D3DPT_LINELIST => 2 * n,
        D3DPT_LINESTRIP => n + 1,
        D3DPT_TRIANGLELIST => n * 3,
        D3DPT_TRIANGLESTRIP | D3DPT_TRIANGLEFAN => n + 2,
        _ => return Err(invalid("native primitive")),
    })
}

fn index_size(format: D3DFORMAT) -> Result<u32> {
    match format {
        D3DFMT_INDEX16 => Ok(2),
        D3DFMT_INDEX32 => Ok(4),
        _ => Err(invalid("invalid index format")),
    }
}
fn checked_range(start: u32, n: u32, stride: u32, offset: u32, limit: u32) -> Result<(u32, u32)> {
    let low = u64::from(start) * u64::from(stride) + u64::from(offset);
    let bytes = u64::from(n) * u64::from(stride);
    if n == 0
        || stride == 0
        || low > u64::from(limit)
        || bytes > u64::from(limit) - low
        || bytes > 16 << 20
    {
        return Err(invalid("draw outside buffer bounds"));
    }
    Ok((low as u32, bytes as u32))
}

struct Decoder<'a> {
    pool: &'a Executor,
    work: &'a mut crate::executor::Report,
}
impl Decoder<'_> {
    fn unpack(
        &mut self,
        input: &[u8],
        width: u32,
        min: u32,
        count: u32,
        previous: Option<&Geometry>,
    ) -> Result<IndexList> {
        // A previous validation still applies only if the range has not shrunk.
        // The buffer address alone is insufficient for dynamic or immediate data.
        if min == 0
            && let Some(old) = previous
            && old.source.data.len() / old.stride as usize <= count as usize
            && matches!(
                (width, &old.indices),
                (2, IndexList::Short(_)) | (4, IndexList::Long(_))
            )
            && old.indices.bytes() == input
        {
            return Ok(old.indices.clone());
        }
        let (list, report) = match width {
            2 => {
                let (v, work) = indices::decode(input, min, count, self.pool)?;
                (IndexList::Short(Values::new(v)), work)
            }
            4 => {
                let (v, work) = indices::decode(input, min, count, self.pool)?;
                (IndexList::Long(Values::new(v)), work)
            }
            _ => return Err(invalid("invalid index representation")),
        };
        self.work.merge(report);
        Ok(list)
    }
}
unsafe fn read_input<T>(
    ptr: *const c_void,
    offset: u32,
    bytes: u32,
    read: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<T> {
    if ptr.is_null()
        || u64::from(offset) + u64::from(bytes) > isize::MAX as u64
        || ptr
            .addr()
            .checked_add(offset as usize + bytes as usize)
            .is_none()
    {
        return Err(invalid("invalid draw pointer"));
    }
    // SAFETY: the D3D9 caller supplies complete, initialized, tightly packed vertex
    // records. The callback cannot retain a borrow after this call returns.
    read(unsafe {
        std::slice::from_raw_parts(ptr.cast::<u8>().add(offset as usize), bytes as usize)
    })
}

fn bound_indices(
    device: &Device,
    decoder: &mut Decoder<'_>,
    start: u32,
    n: u32,
    min: u32,
    count: u32,
    previous: Option<&Geometry>,
) -> Result<IndexList> {
    // SAFETY: verify the exact byte range and usage before a read-only lock.
    // Always unlock, including on invalid input.
    unsafe {
        let ib = device.native.GetIndices()?;
        let mut desc = D3DINDEXBUFFER_DESC::default();
        ib.GetDesc(&mut desc)?;
        let width = index_size(desc.Format)?;
        let (offset, size) = checked_range(start, n, width, 0, desc.Size)?;
        if desc.Usage & D3DUSAGE_WRITEONLY as u32 != 0 {
            return device
                .buffers
                .snapshot(ib.as_raw(), offset, size, |data, saved, range| {
                    saved.indices(range, width, min, count, || {
                        decoder.unpack(data, width, min, count, previous)
                    })
                });
        }
        let mut buffer = null_mut();
        ib.Lock(offset, size, &mut buffer, D3DLOCK_READONLY as u32)?;
        let data = read_input(buffer, 0, size, |data| {
            decoder.unpack(data, width, min, count, previous)
        });
        ib.Unlock()?;
        data
    }
}

fn bound_vertices(
    device: &Device,
    start: u32,
    count: u32,
    material: &Material,
    retain: impl FnOnce(&[u8]) -> Arc<Vertices>,
) -> Result<Arc<Vertices>> {
    // SAFETY: never request data from an instanced, write-only or partial stream.
    unsafe {
        let (mut vertex, mut base, mut stride, mut frequency) = (None, 0, 0, 0);
        device.native.GetStreamSourceFreq(0, &mut frequency)?;
        device
            .native
            .GetStreamSource(0, &mut vertex, &mut base, &mut stride)?;
        if stride != material.stride || frequency != 1 {
            return Err(invalid("nonstandard vertex stream"));
        }
        let vb = vertex.ok_or_else(|| invalid("missing vertex buffer"))?;
        let mut desc = D3DVERTEXBUFFER_DESC::default();
        vb.GetDesc(&mut desc)?;
        let (offset, size) = checked_range(start, count, stride, base, desc.Size)?;
        if desc.Usage & D3DUSAGE_WRITEONLY as u32 != 0 {
            return device
                .buffers
                .snapshot(vb.as_raw(), offset, size, |data, saved, range| {
                    Ok(saved.vertices(range, material, || retain(data)))
                });
        }
        let mut buffer = null_mut();
        vb.Lock(offset, size, &mut buffer, D3DLOCK_READONLY as u32)?;
        let data = read_input(buffer, 0, size, |data| Ok(retain(data)));
        vb.Unlock()?;
        data
    }
}

impl RawDraw {
    fn check_primitive(
        &self,
        d: &IDirect3DDevice9,
        material: &Material,
        samples: u32,
    ) -> Result<()> {
        let (kind, indexed) = match self {
            Self::Immediate { kind, indexed, .. } => (*kind, indexed.is_some()),
            Self::Bound { kind, indexed, .. } => (*kind, indexed.is_some()),
        };
        let get = |key| -> Result<u32> {
            let mut value = 0;
            // SAFETY: the owner thread reads one DWORD from the current device.
            unsafe {
                d.GetRenderState(key, &mut value)?;
            }
            Ok(value)
        };
        match kind {
            D3DPT_POINTLIST => {
                if indexed
                    || material.bias.is_some()
                    || get(D3DRS_POINTSPRITEENABLE)? != 0
                    || get(D3DRS_POINTSCALEENABLE)? != 0
                    || f32::from_bits(get(D3DRS_POINTSIZE)?) != 1.
                    || !(0.0..=1.0).contains(&f32::from_bits(get(D3DRS_POINTSIZE_MIN)?))
                    || !(1.0..=f32::MAX).contains(&f32::from_bits(get(D3DRS_POINTSIZE_MAX)?))
                {
                    return Err(invalid("native point draw"));
                }
            }
            // Multisampled lines use a pixel shader that outputs coverage.
            // Leave application pixel programs and face-dependent stencils intact.
            D3DPT_LINELIST | D3DPT_LINESTRIP
                if material.bias.is_some()
                    || get(D3DRS_ANTIALIASEDLINEENABLE)? != 0
                    || (samples > 1
                        && (material
                            .program
                            .as_ref()
                            .is_some_and(|p| p.program.custom_pixel())
                            || (get(D3DRS_STENCILENABLE)? != 0
                                && get(D3DRS_TWOSIDEDSTENCILMODE)? != 0))) =>
            {
                return Err(invalid("native line style"));
            }
            _ => {}
        }
        Ok(())
    }

    pub fn immediate(&self) -> Option<bool> {
        match self {
            Self::Immediate { indexed, .. } => Some(indexed.is_some()),
            Self::Bound { .. } => None,
        }
    }
    pub unsafe fn capture(
        self,
        device: &Device,
        material: Material,
        samples: u32,
        batch: &mut super::Batch,
        pose_only: bool,
    ) -> Result<Packet> {
        self.check_primitive(&device.native, &material, samples)?;
        let stride = material.stride;
        let previous = batch.packets.last();
        let mut decoder = Decoder {
            pool: &batch.pool,
            work: &mut batch.index_work,
        };
        let prior = previous.map(|p| p.geometry.as_ref());
        // Adjacent draws can share vertex bytes and the list of referenced
        // joints. Always take a fresh pose, even for an identical input stream.
        let retain = |data: &[u8]| {
            if let Some(last) = prior
                && last.stride == stride
                && last.fvf == material.fvf
                && last.source.joints.is_empty() != material.fixed_skin()
                && last.channels == material.channels
                && last.source.data == data
            {
                return last.source.clone();
            }
            Arc::new(Vertices {
                joints: material.joints(data),
                data: data.to_vec(),
                digest: OnceLock::new(),
            })
        };
        let (kind, n, source, indices) = match self {
            Self::Immediate {
                kind,
                n,
                vertices,
                stride: given,
                indexed,
            } => {
                if stride != given {
                    return Err(invalid("unsupported vertex stride"));
                }
                let elements = span(kind, n)?;
                let (min, count, indices) = if let Some((min, count, ptr, format)) = indexed {
                    if min != 0 {
                        return Err(invalid("nonzero first vertex in immediate draw"));
                    }
                    let width = index_size(format)?;
                    let (_, len) = checked_range(0, elements, width, 0, u32::MAX)?;
                    // SAFETY: DrawIndexedPrimitiveUP promises a complete index list.
                    let indices = unsafe {
                        read_input(ptr, 0, len, |data| {
                            decoder.unpack(data, width, min, count, prior)
                        })?
                    };
                    (min, count, indices)
                } else {
                    (0, elements, IndexList::Sequential)
                };
                let (offset, len) = checked_range(min, count, stride, 0, u32::MAX)?;
                let data = unsafe { read_input(vertices, offset, len, |data| Ok(retain(data)))? };
                (kind, n, data, indices)
            }
            Self::Bound {
                kind,
                start,
                n,
                indexed,
            } => {
                let elements = span(kind, n)?;
                let (first, count, indices) = if let Some((base, min, count)) = indexed {
                    let first = u32::try_from(i64::from(base) + i64::from(min))
                        .map_err(|_| invalid("invalid base vertex"))?;
                    (
                        first,
                        count,
                        bound_indices(device, &mut decoder, start, elements, min, count, prior)?,
                    )
                } else {
                    (start, elements, IndexList::Sequential)
                };
                (
                    kind,
                    n,
                    bound_vertices(device, first, count, &material, retain)?,
                    indices,
                )
            }
        };
        // The first pose in a run captures a complete replay state. The
        // following poses already store every matrix used by their vertices.
        let state = if batch.offscreen.is_some()
            || pose_only && previous.is_some_and(|p| material.same_pose_state(&p.material))
        {
            None
        } else {
            Some(unsafe { device.native.CreateStateBlock(D3DSBT_ALL)? })
        };
        let mut matrices = palette(&device.native, &source.joints)?;
        // Large unlit meshes can share one immutable vertex stream across
        // poses. Keep small meshes and inverse-transpose normals on the CPU.
        let pose = if !matrices.is_empty()
            && material.lighting.is_none()
            && material.channels.normal.is_none()
            && source.data.len() >= 4096.max(size_of_val(matrices.as_slice()))
        {
            std::mem::take(&mut matrices)
        } else {
            Vec::new()
        };
        let geometry = Geometry {
            channels: material.channels,
            palette: matrices,
            kind: kind.0,
            fvf: material.fvf,
            n,
            stride,
            source,
            indices,
        };
        let geometry = match previous {
            Some(p) if *p.geometry == geometry => p.geometry.clone(),
            _ => Arc::new(geometry),
        };
        Ok(Packet {
            geometry,
            pose,
            material,
            state,
        })
    }
}
impl Geometry {
    fn snapshot_bytes(&self) -> usize {
        self.source.data.len() + size_of_val(self.palette.as_slice()) + self.indices.bytes().len()
    }

    pub fn retained_bytes(&self, mesh: &Mesh) -> usize {
        self.snapshot_bytes()
            + self.source.joints.len()
            + mesh.quad().map_or(mesh.0.buffer_bytes, size_of_val)
    }

    pub fn can_quad(&self) -> bool {
        self.n == 2
            && self.fvf & D3DFVF_POSITION_MASK == D3DFVF_XYZRHW
            && matches!(
                D3DPRIMITIVETYPE(self.kind),
                D3DPT_TRIANGLELIST | D3DPT_TRIANGLEFAN | D3DPT_TRIANGLESTRIP
            )
            && self.channels.specular.is_none()
            && self.channels.normal.is_none()
            && self.source.data.len() <= self.stride as usize * 6
    }

    fn stream<'a>(&'a self, extent: [u32; 2], palette: &'a [Matrix]) -> Stream<'a> {
        Stream {
            fvf: self.fvf,
            stride: self.stride as usize,
            vertices: &self.source.data,
            primitive: D3DPRIMITIVETYPE(self.kind),
            extent,
            palette,
            indices: self.indices.view(),
        }
    }

    pub fn quad(&self, extent: [u32; 2], template: &Mesh) -> Result<Mesh> {
        self.stream(extent, &[]).quad(self.channels, template)
    }

    pub fn upload(&self, assets: &Assets, extent: [u32; 2], pool: &Executor) -> Result<Mesh> {
        let palette: Vec<_> = self
            .palette
            .iter()
            .map(|matrix| matrix.map(|row| row.map(f32::from_bits)))
            .collect();
        let stream = self.stream(extent, &palette);
        let skinning = if !palette.is_empty() {
            Skinning::Cpu
        } else if !self.source.joints.is_empty() {
            Skinning::FixedGpu
        } else {
            Skinning::Program
        };
        stream
            .upload_fields(assets, pool, Some(self.channels), skinning)
            .map(|(mesh, _)| mesh)
    }
}
impl Packet {
    pub fn has_state(&self) -> bool {
        self.state.is_some()
    }

    pub fn same_geometry(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.geometry, &other.geometry)
    }

    pub fn captured_bytes(&self, previous: Option<&Self>) -> usize {
        let bytes = if previous.is_some_and(|p| self.same_geometry(p)) {
            0
        } else {
            self.geometry_bytes()
        };
        bytes
            + size_of_val(self.pose.as_slice())
            + self
                .material
                .program
                .as_ref()
                .map_or(0, |p| size_of_val(p.values.as_ref()))
            + self
                .material
                .lighting
                .as_ref()
                .map_or(0, |l| size_of_val(l.rows.as_ref()))
    }

    pub fn geometry_bytes(&self) -> usize {
        self.geometry.snapshot_bytes()
    }
}
impl Material {
    pub fn draw(
        &self,
        extent: [u32; 2],
        mesh: Mesh,
        texture: Option<Texture>,
        detail: Option<Texture>,
    ) -> Draw {
        let mut draw = Draw::new(mesh);
        draw.depth_pass = self.depth;
        draw.output = self.output.clone();
        draw.program = self.program.clone();
        draw.world = self.clip_matrix(extent);
        if self.fvf & D3DFVF_POSITION_MASK != D3DFVF_XYZRHW {
            draw.viewport = self.viewport;
        }
        draw.blend = self.blend;
        draw.raster = self.raster;
        draw.fog = self.fog;
        draw.lighting = self.lighting.clone();
        draw.alpha_test = self.cutoff;
        draw.alpha_comparison = Some(self.alpha_comparison);
        draw.texture = texture;
        draw.stage = self.base.stage;
        draw.uv1 = self.base.uv1;
        draw.uv_transform = self.base.uv_transform;
        draw.detail = self
            .detail
            .as_ref()
            .map(|layer| super::super::TextureLayer {
                texture: detail,
                sampling: layer.sampling,
                stage: layer.stage,
                uv1: layer.uv1,
                uv_transform: layer.uv_transform,
            });
        draw
    }
}
impl Packet {
    pub fn replay<'a>(
        &'a self,
        device: &IDirect3DDevice9,
        images: &mut HashMap<&'a Surface, IDirect3DTexture9>,
    ) -> Result<()> {
        // SAFETY: the owned buffers retain every referenced record. Indices
        // have been rebased and checked against the captured vertex count.
        unsafe {
            if let Some(state) = &self.state {
                state.Apply()?;
            } else if let Some(world) = self.material.model {
                let m =
                    std::mem::transmute::<super::super::Matrix, windows_numerics::Matrix4x4>(world);
                device.SetTransform(D3DTRANSFORMSTATETYPE(256), &m)?;
            } else {
                let bones = if self.pose.is_empty() {
                    &self.geometry.palette
                } else {
                    &self.pose
                };
                for &joint in &self.geometry.source.joints {
                    let rows = *bones
                        .get(usize::from(joint))
                        .ok_or_else(|| invalid("missing replay joint"))?;
                    // Matrix4x4 is a repr(C) sequence of sixteen row-major floats.
                    let m = std::mem::transmute::<Bone, windows_numerics::Matrix4x4>(rows);
                    device.SetTransform(D3DTRANSFORMSTATETYPE(256 + i32::from(joint)), &m)?;
                }
            }
            for (stage, image) in self.material.textures().into_iter().enumerate() {
                let Some(texture) = image.map(Arc::as_ref) else {
                    continue;
                };
                // Render targets were drawn natively at capture time. The
                // state block restores that slot. Pending readers run before
                // any write that could change the version they sample.
                if texture.target.is_some() {
                    continue;
                }
                use std::collections::hash_map::Entry;
                let image = match images.entry(texture) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => entry.insert(texture.replay(device)?),
                };
                device.SetTexture(stage as u32, &*image)?;
            }
            let g = &self.geometry;
            if matches!(g.indices, IndexList::Sequential) {
                device.DrawPrimitiveUP(
                    D3DPRIMITIVETYPE(g.kind),
                    g.n,
                    g.source.data.as_ptr().cast(),
                    g.stride,
                )
            } else {
                device.DrawIndexedPrimitiveUP(
                    D3DPRIMITIVETYPE(g.kind),
                    0,
                    g.source.data.len() as u32 / g.stride,
                    g.n,
                    g.indices.bytes().as_ptr().cast(),
                    if matches!(g.indices, IndexList::Short(_)) {
                        D3DFMT_INDEX16
                    } else {
                        D3DFMT_INDEX32
                    },
                    g.source.data.as_ptr().cast(),
                    g.stride,
                )
            }
        }
    }
}

#[test]
fn index_snapshots_validate_format_range_and_mutations() {
    let pool = Executor::new(0).unwrap();
    let mut work = crate::executor::Report::default();
    let mut decoder = Decoder {
        pool: &pool,
        work: &mut work,
    };
    let source = [0u8, 0, 1, 0, 2, 0];
    let geometry = Geometry {
        channels: Channels {
            position: 0,
            normal: None,
            diffuse: None,
            specular: None,
            uv: None,
            uv1: None,
        },
        palette: vec![],
        kind: D3DPT_TRIANGLELIST.0,
        fvf: D3DFVF_XYZ,
        n: 1,
        stride: 12,
        source: Arc::new(Vertices {
            data: vec![0; 36],
            joints: vec![],
            digest: Default::default(),
        }),
        indices: decoder.unpack(&source, 2, 0, 3, None).unwrap(),
    };
    let old = Some(&geometry);
    let same = decoder.unpack(&source, 2, 0, 3, old).unwrap();
    assert_eq!(same.bytes().as_ptr(), geometry.indices.bytes().as_ptr());
    assert!(decoder.unpack(&source, 2, 0, 2, old).is_err());
    assert!(decoder.unpack(&source, 4, 0, 3, old).is_err());
    assert!(decoder.unpack(&source, 2, 1, 3, old).is_err());
    let mut changed = source;
    changed[4] = 0;
    let new = decoder.unpack(&changed, 2, 0, 3, old).unwrap();
    assert_eq!(new.bytes(), changed);
    changed[4] = 3;
    assert!(decoder.unpack(&changed, 2, 0, 3, old).is_err());
    assert_eq!(geometry.indices.bytes(), source);
    let rebased = decoder
        .unpack(&[4, 0, 0, 0, 6, 0, 0, 0, 5, 0, 0, 0], 4, 4, 3, old)
        .unwrap();
    assert!(matches!(rebased.view(), Indices::Long(&[0, 2, 1])));
    assert_eq!(work.items, 9);
}
