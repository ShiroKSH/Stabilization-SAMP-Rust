use super::super::{
    AlphaComparison, Anisotropy, Blend, Cull, Fog, FogCurve, FogDepth, IDENTITY, Matrix, MipFilter,
    RasterState, Sampling, TextureStage, TextureTransform, compose, invalid,
};
use super::Batch;
use super::textures::{Surface, capture};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D9::*;
use windows::Win32::Graphics::Direct3D11::D3D11_VIEWPORT;
use windows::core::{IUnknown, Interface, Result};
use windows_numerics::Matrix4x4;

pub(super) struct Material {
    pub bias: Option<super::super::merger::Bias>,
    pub depth: Option<super::super::merger::Clear<f32>>,
    pub output: Option<super::super::merger::Binding>,
    pub program: Option<super::super::shaders::Binding>,
    pub channels: super::super::d3d9::Channels,
    skin: Option<Skin>,
    pub fvf: u32,
    pub stride: u32,
    eye: Option<Matrix>,
    pub model: Option<Matrix>,
    camera: [Matrix; 2],
    pub blend: Blend,
    pub viewport: Option<D3D11_VIEWPORT>,
    pub raster: RasterState,
    pub fog: Fog,
    pub lighting: Option<super::super::Lighting>,
    pub cutoff: u8,
    pub alpha_comparison: AlphaComparison,
    pub base: Layer,
    pub detail: Option<Layer>,
}

#[derive(Default)]
pub(super) struct Layer {
    pub image: Option<Arc<Surface>>,
    pub sampling: Sampling,
    pub stage: TextureStage,
    pub uv1: bool,
    pub uv_transform: Option<TextureTransform>,
}
impl Layer {
    fn matches(&self, other: &Self) -> bool {
        self.sampling == other.sampling
            && self.stage == other.stage
            && self.uv1 == other.uv1
            && self.uv_transform == other.uv_transform
            && match (&self.image, &other.image) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}
impl Batch {
    pub(super) fn projection(&self, extent: [u32; 2], all_tested: bool) -> Option<Matrix> {
        // A later pass may use a different camera and leave gaps in its depth.
        if self
            .depth
            .is_some_and(|stamp| stamp.after != 0 || stamp.value != 1.)
        {
            return None;
        }
        let mut common = None;
        for packet in &self.packets {
            let m = &packet.material;
            let (test, write) = super::super::occlusion::depth(m.blend);
            if !(write || test && all_tested) {
                continue;
            }
            if m.fvf & D3DFVF_POSITION_MASK == D3DFVF_XYZRHW
                || m.viewport.is_some()
                || m.program
                    .as_ref()
                    .is_some_and(|p| p.program.custom_vertex() || p.program.writes_depth())
                || common.is_some_and(|c| c != &m.camera)
            {
                return None;
            }
            common = Some(&m.camera);
        }
        // Match the half-pixel translation used by the geometry stream.
        let mut p = common?[1];
        for row in &mut p {
            row[0] += row[3] / extent[0] as f32;
            row[1] -= row[3] / extent[1] as f32;
        }
        Some(p)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Skin {
    weights: usize,
    indexed: bool,
}

pub(super) type Bone = [[u32; 4]; 4];

impl Skin {
    fn read(d: &IDirect3DDevice9, slots: u32, indexed: bool) -> Result<Option<Self>> {
        let (mut blend, mut indices) = (0, 0);
        // SAFETY: the owner thread reads the current fixed-function state.
        unsafe {
            d.GetRenderState(D3DRS_VERTEXBLEND, &mut blend)?;
            d.GetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, &mut indices)?;
        }
        if slots == 0 && !indexed && blend == 0 && indices == 0 {
            return Ok(None);
        }
        let Some(weights) = slots.checked_sub(u32::from(indexed)) else {
            return Err(invalid("invalid vertex blend layout"));
        };
        if (indices != 0) != indexed
            || weights > 3
            || (weights == 0 && !indexed)
            || blend
                != if weights == 0 {
                    D3DVBF_0WEIGHTS.0 as u32
                } else {
                    weights
                }
        {
            return Err(invalid("unsupported vertex blend state"));
        }
        Ok(Some(Self {
            weights: weights as usize,
            indexed,
        }))
    }

    fn indices(self, bytes: &[u8], stride: usize) -> Vec<u8> {
        let mut used = [false; 256];
        if self.indexed {
            let start = 12 + self.weights * 4;
            for record in bytes.chunks_exact(stride) {
                for &index in &record[start..=start + self.weights] {
                    used[index as usize] = true;
                }
            }
        } else {
            used[..=self.weights].fill(true);
        }
        used.into_iter()
            .enumerate()
            .filter_map(|(i, v)| v.then_some(i as u8))
            .collect()
    }
}

pub(super) fn palette(d: &IDirect3DDevice9, joints: &[u8]) -> Result<Vec<Bone>> {
    let mut palette = Vec::new();
    for &joint in joints {
        let index = joint as usize;
        let value = transform(d, D3DTRANSFORMSTATETYPE(256 + index as i32))?;
        if value.map(|row| row[3]) != [0., 0., 0., 1.]
            || !value.iter().flatten().all(|v| v.is_finite())
        {
            return Err(invalid("invalid bone transform"));
        }
        palette.resize(index + 1, [[0; 4]; 4]);
        palette[index] = value.map(|row| row.map(f32::to_bits));
    }
    Ok(palette)
}

// PUREDEVICE does not guarantee readable state. Probe without touching the
// game's state, including runtimes that succeed without writing a value.
pub(super) fn check_queries(d: &IDirect3DDevice9) -> Result<()> {
    let mut shade = u32::MAX;
    let mut addr = u32::MAX;
    let mut op = u32::MAX;
    let mut world = Matrix4x4 {
        M11: f32::NAN,
        ..Default::default()
    };
    unsafe {
        d.GetRenderState(D3DRS_SHADEMODE, &mut shade)?;
        d.GetSamplerState(0, D3DSAMP_ADDRESSU, &mut addr)?;
        d.GetTextureStageState(0, D3DTSS_COLOROP, &mut op)?;
        d.GetTransform(D3DTRANSFORMSTATETYPE(256), &mut world)?;
    }
    if !(1..=3).contains(&shade)
        || !(1..=5).contains(&addr)
        || !(1..=26).contains(&op)
        || !world.M11.is_finite()
    {
        return Err(invalid("invalid D3D9 state query result"));
    }
    Ok(())
}

pub(super) fn samples(mode: D3DMULTISAMPLE_TYPE, quality: u32) -> Result<u32> {
    match (mode, quality) {
        (D3DMULTISAMPLE_NONE, 0) => Ok(1),
        (D3DMULTISAMPLE_TYPE(n @ (2 | 4 | 8)), 0) => Ok(n as u32),
        _ => Err(invalid("unsupported D3D9 multisample pattern")),
    }
}
pub(super) fn viewport(d: &IDirect3DDevice9, extent: [u32; 2]) -> Result<Option<D3D11_VIEWPORT>> {
    let mut view = D3DVIEWPORT9::default();
    // SAFETY: the owner thread reads the current viewport, including state block changes.
    unsafe { d.GetViewport(&mut view)? };
    if [view.X, view.Y] == [0, 0]
        && [view.Width, view.Height] == extent
        && view.MinZ == 0.
        && view.MaxZ == 1.
    {
        return Ok(None);
    }
    if view.Width == 0
        || view.Height == 0
        || view.Width > extent[0].saturating_sub(view.X)
        || view.Height > extent[1].saturating_sub(view.Y)
        || !(0.0..=1.0).contains(&view.MinZ)
        || !(view.MinZ..=1.0).contains(&view.MaxZ)
    {
        return Err(invalid("unsupported viewport"));
    }
    Ok(Some(D3D11_VIEWPORT {
        TopLeftX: view.X as f32,
        TopLeftY: view.Y as f32,
        Width: view.Width as f32,
        Height: view.Height as f32,
        MinDepth: view.MinZ,
        MaxDepth: view.MaxZ,
    }))
}

pub(super) fn full_target(
    d: &IDirect3DDevice9,
    extent: [u32; 2],
    count: u32,
) -> Result<Option<IDirect3DSurface9>> {
    let mut desc = D3DSURFACE_DESC::default();
    // SAFETY: compare COM identities rather than inferring a back buffer by size.
    unsafe {
        let current = d.GetRenderTarget(0)?;
        current.GetDesc(&mut desc)?;
        let buffer = d.GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO)?;
        Ok((current.cast::<IUnknown>()? == buffer.cast::<IUnknown>()?
            && [desc.Width, desc.Height] == extent
            && samples(desc.MultiSampleType, desc.MultiSampleQuality)? == count
            && matches!(desc.Format, D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8)
            && viewport(d, extent)?.is_none())
        .then_some(current))
    }
}

fn transform(d: &IDirect3DDevice9, which: D3DTRANSFORMSTATETYPE) -> Result<Matrix> {
    let mut m = Matrix4x4::default();
    // SAFETY: GetTransform writes a full 4x4 row-vector matrix.
    unsafe {
        d.GetTransform(which, &mut m)?;
    }
    Ok([
        [m.M11, m.M12, m.M13, m.M14],
        [m.M21, m.M22, m.M23, m.M24],
        [m.M31, m.M32, m.M33, m.M34],
        [m.M41, m.M42, m.M43, m.M44],
    ])
}

fn texture(d: &IDirect3DDevice9, stage: u32) -> Result<Option<IDirect3DBaseTexture9>> {
    let mut raw: *mut c_void = null_mut();
    // SAFETY: a non-null result owns one reference, consumed exactly once.
    unsafe {
        (d.vtable().GetTexture)(d.as_raw(), stage, &mut raw).ok()?;
        Ok((!raw.is_null()).then(|| IDirect3DBaseTexture9::from_raw(raw)))
    }
}

fn texture_transform(
    d: &IDirect3DDevice9,
    index: u32,
    flags: u32,
    world: bool,
) -> Result<Option<TextureTransform>> {
    if flags == D3DTTFF_DISABLE.0 as u32 {
        return Ok(None);
    }
    let projected = flags & D3DTTFF_PROJECTED.0 as u32 != 0;
    let components = flags & !(D3DTTFF_PROJECTED.0 as u32);
    if !(2..=4).contains(&components) || (projected && (components == 2 || !world)) {
        return Err(invalid("native texture coordinate transform"));
    }
    // Pretransformed XYZRHW vertices bypass the D3D9 transform stage.
    if !world {
        return Ok(None);
    }
    let m = transform(d, D3DTRANSFORMSTATETYPE(D3DTS_TEXTURE0.0 + index as i32))?;
    // The FVF decoder admits two-component UVs. D3D9 supplies (u,v,1,0).
    let matrix = std::array::from_fn(|r| {
        let q = if projected {
            m[r][components as usize - 1]
        } else if r == 2 {
            1.
        } else {
            0.
        };
        [m[r][0], m[r][1], q]
    });
    TextureTransform::new(matrix).map(Some)
}

fn stage_texture(
    device: &super::Device,
    batch: &mut Batch,
    coords: u32,
    world: bool,
    index: u32,
    program: Option<&super::super::shaders::Program>,
) -> Result<Option<Layer>> {
    let d = &device.native;
    let stage = |p| -> Result<u32> {
        let mut v = 0;
        unsafe {
            d.GetTextureStageState(index, p, &mut v)?;
        }
        Ok(v)
    };
    let sampler = |p| -> Result<u32> {
        let mut v = 0;
        unsafe {
            d.GetSamplerState(index, p, &mut v)?;
        }
        Ok(v)
    };
    let (base, operations, uv, uv_transform) = if let Some(shader) =
        program.filter(|p| p.custom_pixel())
    {
        // Pixel programs select samplers independently of the input UVs.
        // The fixed vertex front end supplies only unmodified two-component sets.
        let coordinate = shader.coordinate(index);
        if coordinate
            && (index >= coords
                || stage(D3DTSS_TEXCOORDINDEX)? != index
                || stage(D3DTSS_TEXTURETRANSFORMFLAGS)? != D3DTTFF_DISABLE.0 as u32)
        {
            return Err(invalid("native shader coordinates"));
        }
        let uv = if coordinate { index } else { 0 };
        if !shader.samples(index) {
            return Ok((index == 0 || coordinate).then(|| Layer {
                uv1: uv == 1,
                ..Default::default()
            }));
        }
        let image = texture(d, index)?.ok_or_else(|| invalid("missing shader texture"))?;
        (image, TextureStage::default(), uv, None)
    } else {
        let color = D3DTEXTUREOP(stage(D3DTSS_COLOROP)? as i32);
        if color == D3DTOP_DISABLE {
            return Ok(None);
        }
        if index == 1 {
            let mut next = 0;
            unsafe {
                d.GetTextureStageState(2, D3DTSS_COLOROP, &mut next)?;
            }
            if next != D3DTOP_DISABLE.0 as u32 {
                return Err(invalid("third texture stage"));
            }
        }
        let image = texture(d, index)?;
        let (operations, sampled) =
            super::stage::read(d, stage, image.is_some(), index != 0, color)?;
        let Some(base) = image.filter(|_| sampled) else {
            return Ok(Some(Layer {
                stage: operations,
                ..Default::default()
            }));
        };
        let uv = stage(D3DTSS_TEXCOORDINDEX)?;
        let flags = stage(D3DTSS_TEXTURETRANSFORMFLAGS)?;
        if let Some(vs) = program {
            // These coordinates come from the vertex program, not the mesh.
            if uv != index || flags != D3DTTFF_DISABLE.0 as u32 || !vs.outputs_uv(index as usize) {
                return Err(invalid("native vertex output mapping"));
            }
        } else if uv >= coords {
            return Err(invalid("unsupported texture coordinates"));
        }
        let mapping = texture_transform(d, index, flags, world)?;
        (base, operations, uv, mapping)
    };
    if sampler(D3DSAMP_MAXMIPLEVEL)? != 0
        || sampler(D3DSAMP_MIPMAPLODBIAS)? != 0
        || sampler(D3DSAMP_SRGBTEXTURE)? != 0
    {
        return Err(invalid("unsupported sampler state"));
    }
    let clamp = |state| match D3DTEXTUREADDRESS(sampler(state)? as i32) {
        D3DTADDRESS_WRAP => Ok(false),
        D3DTADDRESS_CLAMP => Ok(true),
        _ => Err(invalid("unsupported texture addressing")),
    };
    let min = D3DTEXTUREFILTERTYPE(sampler(D3DSAMP_MINFILTER)? as i32);
    let mag = D3DTEXTUREFILTERTYPE(sampler(D3DSAMP_MAGFILTER)? as i32);
    let point = |filter| match filter {
        D3DTEXF_LINEAR => Ok(false),
        D3DTEXF_POINT => Ok(true),
        D3DTEXF_ANISOTROPIC if min == D3DTEXF_ANISOTROPIC => Ok(false),
        _ => Err(invalid("unsupported texture filtering")),
    };
    let mut sampling = Sampling {
        anisotropy: if min == D3DTEXF_ANISOTROPIC {
            match sampler(D3DSAMP_MAXANISOTROPY)? {
                1 => Anisotropy::Off,
                2 => Anisotropy::X2,
                4 => Anisotropy::X4,
                8 => Anisotropy::X8,
                16 => Anisotropy::X16,
                _ => return Err(invalid("native anisotropy level")),
            }
        } else {
            Anisotropy::Off
        },
        mip: match D3DTEXTUREFILTERTYPE(sampler(D3DSAMP_MIPFILTER)? as i32) {
            D3DTEXF_NONE => MipFilter::Disabled,
            D3DTEXF_POINT => MipFilter::Point,
            D3DTEXF_LINEAR => MipFilter::Linear,
            _ => return Err(invalid("unsupported mip filter")),
        },
        clamp_u: clamp(D3DSAMP_ADDRESSU)?,
        clamp_v: clamp(D3DSAMP_ADDRESSV)?,
        point_min: point(min)?,
        point_mag: point(mag)?,
    };
    if min == D3DTEXF_ANISOTROPIC && !sampling.supports_anisotropy() {
        return Err(invalid("native anisotropic sampler combination"));
    }
    if world && min == D3DTEXF_LINEAR && mag == D3DTEXF_LINEAR && sampling.mip == MipFilter::Linear
    {
        sampling.anisotropy = batch.filtering;
    }
    Ok(Some(Layer {
        image: Some(capture(
            &base.cast()?,
            sampling.mip,
            batch,
            &device.textures,
        )?),
        sampling,
        stage: operations,
        uv1: uv == 1,
        uv_transform,
    }))
}

pub(super) fn clip(d: &IDirect3DDevice9, extent: [u32; 2]) -> Result<Option<[u32; 4]>> {
    let mut enabled = 0;
    let mut rect = windows::Win32::Foundation::RECT::default();
    unsafe {
        d.GetRenderState(D3DRS_SCISSORTESTENABLE, &mut enabled)?;
        if enabled == 0 {
            return Ok(None);
        }
        d.GetScissorRect(&mut rect)?;
    }
    let [l, t, r, b] = [rect.left, rect.top, rect.right, rect.bottom];
    if l < 0 || t < 0 || r < l || b < t || r as u32 > extent[0] || b as u32 > extent[1] {
        return Err(invalid("invalid scissor extent"));
    }
    Ok(Some([l as u32, t as u32, r as u32, b as u32]))
}

fn fog(
    d: &IDirect3DDevice9,
    get: impl Fn(D3DRENDERSTATETYPE) -> Result<u32>,
    projection: Matrix,
    eye: Option<Matrix>,
    secondary: bool,
) -> Result<Fog> {
    let mut caps = D3DCAPS9::default();
    unsafe {
        d.GetDeviceCaps(&mut caps)?;
    }
    let table = D3DFOGMODE(get(D3DRS_FOGTABLEMODE)? as i32);
    let [b, g, r, _] = get(D3DRS_FOGCOLOR)?.to_le_bytes();
    let mut range = false;
    let (mode, depth) = if table == D3DFOG_NONE {
        let vertex = D3DFOGMODE(get(D3DRS_FOGVERTEXMODE)? as i32);
        if secondary && (eye.is_none() || (vertex == D3DFOG_NONE && get(D3DRS_LIGHTING)? == 0)) {
            return Ok(Fog::vertex_alpha([r, g, b]));
        }
        let Some(view) = eye else {
            return Err(invalid("native transformed vertex fog"));
        };
        range = get(D3DRS_RANGEFOGENABLE)? != 0;
        if (range && caps.RasterCaps & D3DPRASTERCAPS_FOGRANGE as u32 == 0)
            || caps.RasterCaps & D3DPRASTERCAPS_FOGVERTEX as u32 == 0
        {
            return Err(invalid("native vertex fog"));
        }
        (vertex, FogDepth::Vertex(view.map(|row| row[2])))
    } else {
        if caps.RasterCaps & D3DPRASTERCAPS_FOGTABLE as u32 == 0 {
            return Err(invalid("native pixel fog"));
        }
        // The native fixed-function path uses the Z interpolant for an
        // affine projection and for a unit Z scale, including infinite far planes.
        let affine = projection.map(|row| row[3]) == [0., 0., 0., 1.];
        let depth = if !affine
            && projection[2][2] != 1.
            && caps.RasterCaps & D3DPRASTERCAPS_WFOG as u32 != 0
        {
            FogDepth::PixelW
        } else if caps.RasterCaps & D3DPRASTERCAPS_ZFOG as u32 != 0 {
            if eye.is_some() {
                FogDepth::ClipZ
            } else {
                FogDepth::PixelZ
            }
        } else {
            return Err(invalid("native fog depth"));
        };
        (table, depth)
    };
    let curve = match mode {
        D3DFOG_LINEAR => FogCurve::Linear {
            start: f32::from_bits(get(D3DRS_FOGSTART)?),
            end: f32::from_bits(get(D3DRS_FOGEND)?),
        },
        D3DFOG_EXP => FogCurve::Exponential(f32::from_bits(get(D3DRS_FOGDENSITY)?)),
        D3DFOG_EXP2 => FogCurve::ExponentialSquared(f32::from_bits(get(D3DRS_FOGDENSITY)?)),
        _ => return Err(invalid("native fog factor")),
    };
    let value = Fog::new([r, g, b], curve, depth)?;
    Ok(if range { value.with_range() } else { value })
}

impl Material {
    pub(super) fn clip_matrix(&self, extent: [u32; 2]) -> Matrix {
        let [w, h] = self
            .viewport
            .map_or_else(|| extent.map(|v| v as f32), |v| [v.Width, v.Height]);
        if self
            .program
            .as_ref()
            .is_some_and(|p| p.program.custom_vertex())
        {
            // The program outputs clip coordinates. Supply the pixel-centre
            // adjustment after the last operation, before perspective divide.
            let mut m = IDENTITY;
            m[3][0] = 1. / w;
            m[3][1] = -1. / h;
            return m;
        }
        let [view, projection] = &self.camera;
        let eye = match (&self.eye, &self.model) {
            (Some(eye), _) => *eye,
            (_, Some(local)) => compose(local, view),
            _ => return IDENTITY,
        };
        let mut matrix = compose(&eye, projection);
        for row in &mut matrix {
            row[0] += row[3] / w;
            row[1] -= row[3] / h;
        }
        matrix
    }

    // A native state block can be applied without calling any device setter.
    // Check the state actually read for this draw before sharing a snapshot.
    pub fn same_pose_state(&self, previous: &Self) -> bool {
        self.skin == previous.skin
            && self.viewport == previous.viewport
            && self.depth == previous.depth
            && self.output == previous.output
            && match (&self.program, &previous.program) {
                (Some(a), Some(b)) => a.same(b),
                (None, None) => true,
                _ => false,
            }
            && self.channels == previous.channels
            && self.fvf == previous.fvf
            && self.stride == previous.stride
            && self.camera == previous.camera
            && self.blend == previous.blend
            && self.raster == previous.raster
            && self.base.matches(&previous.base)
            && self.fog == previous.fog
            && match (&self.lighting, &previous.lighting) {
                (Some(a), Some(b)) => a.same_sources(b),
                (None, None) => true,
                _ => false,
            }
            && self.cutoff == previous.cutoff
            && self.alpha_comparison == previous.alpha_comparison
            && match (&self.detail, &previous.detail) {
                (Some(a), Some(b)) => a.matches(b),
                (None, None) => true,
                _ => false,
            }
    }

    pub fn textures(&self) -> [Option<&Arc<Surface>>; 2] {
        [
            self.base.image.as_ref(),
            self.detail.as_ref().and_then(|stage| stage.image.as_ref()),
        ]
    }

    pub(super) fn fixed_skin(&self) -> bool {
        self.skin.is_some()
    }

    pub fn joints(&self, data: &[u8]) -> Vec<u8> {
        match self.skin {
            Some(skin) => skin.indices(data, self.stride as usize),
            None => Vec::new(),
        }
    }

    pub fn read(
        device: &super::Device,
        input: super::declaration::Input,
        extent: [u32; 2],
        count: u32,
        batch: &mut Batch,
        lights: &super::lights::Slots,
        program: Option<super::super::shaders::Binding>,
    ) -> Result<Self> {
        let d = &device.native;
        let fvf = input.fvf;
        let position = fvf & D3DFVF_POSITION_MASK;
        let screen = position == D3DFVF_XYZRHW;
        let slots = super::super::d3d9::blend_slots(position)
            .ok_or_else(|| invalid("unsupported position layout"))?;
        let custom_vertex = program.as_ref().is_some_and(|p| p.program.custom_vertex());
        let skin = if custom_vertex {
            None
        } else {
            Skin::read(d, slots, fvf & D3DFVF_LASTBETA_UBYTE4 != 0)?
        };
        let coords = (fvf & D3DFVF_TEXCOUNT_MASK) >> D3DFVF_TEXCOUNT_SHIFT;
        if coords > 2
            || fvf
                & !(D3DFVF_POSITION_MASK
                    | D3DFVF_DIFFUSE
                    | D3DFVF_SPECULAR
                    | D3DFVF_TEXCOUNT_MASK
                    | D3DFVF_NORMAL
                    | D3DFVF_LASTBETA_UBYTE4)
                != 0
            || (screen && fvf & D3DFVF_NORMAL != 0)
        {
            return Err(invalid("unsupported vertex declaration"));
        }
        let get = |p| -> Result<u32> {
            let mut value = 0;
            unsafe {
                d.GetRenderState(p, &mut value)?;
            }
            Ok(value)
        };
        // A batch retains its verified colour attachment until a switch or Present.
        // Check for a target switch every draw without querying the swap chain again.
        let current = unsafe { d.GetRenderTarget(0)? };
        let viewport = viewport(d, extent)?;
        let lit = !custom_vertex && !screen && get(D3DRS_LIGHTING)? != 0;
        if current.as_raw() != batch.target.as_raw()
            || (count > 1
                && (get(D3DRS_MULTISAMPLEANTIALIAS)? == 0
                    || get(D3DRS_MULTISAMPLEMASK)? != u32::MAX))
            || get(D3DRS_SHADEMODE)? != D3DSHADE_GOURAUD.0 as u32
            || get(D3DRS_DITHERENABLE)? != 0
            || get(D3DRS_FILLMODE)? != D3DFILL_SOLID.0 as u32
            || get(D3DRS_SRGBWRITEENABLE)? != 0
            || get(D3DRS_CLIPPLANEENABLE)? != 0
            || get(D3DRS_CLIPPING)? == 0
            || (lit && input.channels.normal.is_none())
        {
            return Err(invalid("native rendering state"));
        }
        let z = get(D3DRS_ZENABLE)?;
        let alpha = get(D3DRS_ALPHABLENDENABLE)? != 0;
        if z != 0 && (batch.depth.is_none() || z != 1) {
            return Err(invalid("unsupported depth state"));
        }
        if alpha
            && (get(D3DRS_BLENDOP)? != D3DBLENDOP_ADD.0 as u32
                || get(D3DRS_SEPARATEALPHABLENDENABLE)? != 0)
        {
            return Err(invalid("unsupported blend state"));
        }
        let factors = if alpha {
            (
                D3DBLEND(get(D3DRS_SRCBLEND)? as i32),
                D3DBLEND(get(D3DRS_DESTBLEND)? as i32),
            )
        } else {
            (D3DBLEND_ONE, D3DBLEND_ZERO)
        };
        let blend = Blend::Fixed(super::super::FixedBlend::new(
            z != 0,
            z != 0 && get(D3DRS_ZWRITEENABLE)? != 0,
            factors,
        )?);
        let (cutoff, alpha_comparison) = if get(D3DRS_ALPHATESTENABLE)? == 0 {
            (0, AlphaComparison::Always)
        } else {
            let value = (get(D3DRS_ALPHAREF)? & 255) as u8;
            let comparison = match D3DCMPFUNC(get(D3DRS_ALPHAFUNC)? as i32) {
                D3DCMP_NEVER => AlphaComparison::Never,
                D3DCMP_LESS => AlphaComparison::Less,
                D3DCMP_EQUAL => AlphaComparison::Equal,
                D3DCMP_LESSEQUAL => AlphaComparison::LessEqual,
                D3DCMP_GREATER => AlphaComparison::Greater,
                D3DCMP_NOTEQUAL => AlphaComparison::NotEqual,
                D3DCMP_GREATEREQUAL => AlphaComparison::GreaterEqual,
                D3DCMP_ALWAYS => AlphaComparison::Always,
                _ => return Err(invalid("unsupported alpha test")),
            };
            (value, comparison)
        };
        let fogged = get(D3DRS_FOGENABLE)? != 0;
        if fogged && program.is_some() {
            return Err(invalid("native programmable fog"));
        }
        let secondary = input.channels.specular.is_some();
        if program.as_ref().is_some_and(|p| !p.program.custom_pixel())
            && get(D3DRS_SPECULARENABLE)? != 0
        {
            return Err(invalid("native vertex program specular"));
        }
        let vertex_specular = program.is_none() && secondary && get(D3DRS_SPECULARENABLE)? != 0;
        let mut lighting = None;
        let mut model = None;
        let mut camera = [IDENTITY; 2];
        let mut eye = None;
        let fog = if screen || custom_vertex {
            if fogged {
                fog(d, get, transform(d, D3DTS_PROJECTION)?, None, secondary)?
            } else {
                Fog::default()
            }
        } else {
            let view = transform(d, D3DTS_VIEW)?;
            let projection = transform(d, D3DTS_PROJECTION)?;
            camera = [view, projection];
            if skin.is_none() {
                model = Some(transform(d, D3DTRANSFORMSTATETYPE(256))?);
            }
            // Validate lighting and fog while native fallback is still possible.
            // Other rigid models only need their local matrix at capture time.
            if lit || fogged || skin.is_some() {
                let position = model.as_ref().map_or(view, |local| compose(local, &view));
                eye = Some(position);
                if lit {
                    lighting = Some(lights.capture(d, &view, &position, input.channels, get)?);
                }
            }
            if fogged {
                fog(d, get, projection, eye, secondary)?
            } else {
                Fog::default()
            }
        };
        if lighting.is_none()
            && fog.needs_eye_position()
            && let Some(position) = eye
        {
            lighting = Some(super::super::Lighting {
                rows: Arc::from([0, 1, 2].map(|c| position.map(|row| row[c]))),
                shaded: false,
                vertex_specular,
            });
        }
        if lighting.is_none() && vertex_specular {
            lighting = Some(super::super::Lighting {
                rows: Arc::from([]),
                shaded: false,
                vertex_specular: true,
            });
        }
        let cull = match D3DCULL(get(D3DRS_CULLMODE)? as i32) {
            D3DCULL_NONE => Cull::None,
            D3DCULL_CW => Cull::Clockwise,
            D3DCULL_CCW => Cull::CounterClockwise,
            _ => return Err(invalid("unsupported cull mode")),
        };
        let mut scissor = clip(d, extent)?;
        if screen && let Some(view) = viewport {
            // XYZRHW already contains absolute screen coordinates and depth.
            // Only clip it to the intersection, including an empty rectangle.
            let [l, t, r, b] = scissor.unwrap_or([0, 0, extent[0], extent[1]]);
            let x = l.max(view.TopLeftX as u32);
            let y = t.max(view.TopLeftY as u32);
            scissor = Some([
                x,
                y,
                r.min((view.TopLeftX + view.Width) as u32).max(x),
                b.min((view.TopLeftY + view.Height) as u32).max(y),
            ]);
        }
        let bias = if z == 1 {
            super::super::merger::Bias::from_d24(
                cull,
                get(D3DRS_DEPTHBIAS)?,
                get(D3DRS_SLOPESCALEDEPTHBIAS)?,
            )?
        } else {
            None
        };
        if bias.is_some()
            && (!super::super::merger::matching_depth(d, extent, count, false)
                || program.as_ref().is_some_and(|p| p.program.writes_depth()))
        {
            return Err(invalid("depth offset requires fixed 24-bit depth"));
        }
        let code = program.as_ref().map(|p| p.program.as_ref());
        let (base, detail) = match stage_texture(device, batch, coords, !screen, 0, code)? {
            Some(layer) => (
                layer,
                stage_texture(device, batch, coords, !screen, 1, code)?,
            ),
            None => (Layer::default(), None),
        };
        let sampling = base.sampling;
        Ok(Self {
            output: None,
            bias,
            program,
            depth: batch.depth,
            skin,
            channels: input.channels,
            fvf,
            stride: input.stride,
            eye,
            model,
            camera,
            blend,
            cutoff,
            alpha_comparison,
            base,
            detail,
            fog,
            lighting,
            viewport,
            raster: RasterState {
                cull,
                scissor,
                sampling,
            },
        })
    }
}
