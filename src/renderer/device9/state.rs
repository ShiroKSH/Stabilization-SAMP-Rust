use super::super::{Blend, IDENTITY, Matrix, compose, invalid};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::{IUnknown, Interface, Result};
use windows_numerics::Matrix4x4;

pub(super) struct Material {
    skin: Option<Skin>,
    pub fvf: u32,
    pub stride: u32,
    pub world: Matrix,
    pub blend: Blend,
    pub cutoff: u8,
    pub texture: Option<Arc<Surface>>,
}
#[derive(Clone, Copy)]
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

    fn palette(self, d: &IDirect3DDevice9, bytes: &[u8], stride: usize) -> Result<Vec<Bone>> {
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
        let mut palette = Vec::new();
        for (index, _) in used.iter().enumerate().filter(|(_, read)| **read) {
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
}

#[derive(Hash, PartialEq, Eq)]
pub(super) struct Surface {
    pub size: [u32; 2],
    pub format: u32,
    pub row: u32,
    pub data: Vec<u8>,
}
impl Surface {
    // A state block retains a texture reference, not its old contents. The
    // application may have rewritten it before we reached a native barrier.
    pub fn replay(&self, d: &IDirect3DDevice9) -> Result<()> {
        let mut copy = None;
        // SAFETY: the snapshot contains complete tightly packed rows from a
        // lockable managed texture. Unlock before binding it for the draw.
        unsafe {
            d.CreateTexture(
                self.size[0],
                self.size[1],
                1,
                0,
                D3DFORMAT(self.format),
                D3DPOOL_MANAGED,
                &mut copy,
                null_mut(),
            )?;
            let image = copy.ok_or_else(|| invalid("missing replay texture"))?;
            let mut dest = D3DLOCKED_RECT::default();
            image.LockRect(0, &mut dest, null(), 0)?;
            let width = self.row as usize;
            let rows = self.data.len() / width;
            if dest.pBits.is_null()
                || dest.Pitch < self.row as i32
                || (dest.Pitch as usize) > isize::MAX as usize / rows
            {
                image.UnlockRect(0)?;
                return Err(invalid("invalid replay texture pitch"));
            }
            for (i, row) in self.data.chunks_exact(width).enumerate() {
                std::ptr::copy_nonoverlapping(
                    row.as_ptr(),
                    dest.pBits.cast::<u8>().add(i * dest.Pitch as usize),
                    width,
                );
            }
            image.UnlockRect(0)?;
            d.SetTexture(0, &image)
        }
    }
}

pub(super) fn samples(mode: D3DMULTISAMPLE_TYPE, quality: u32) -> Result<u32> {
    match (mode, quality) {
        (D3DMULTISAMPLE_NONE, 0) => Ok(1),
        (D3DMULTISAMPLE_TYPE(n @ (2 | 4 | 8)), 0) => Ok(n as u32),
        _ => Err(invalid("unsupported D3D9 multisample pattern")),
    }
}
pub(super) fn full_target(d: &IDirect3DDevice9, extent: [u32; 2], count: u32) -> Result<bool> {
    let mut view = D3DVIEWPORT9::default();
    let mut desc = D3DSURFACE_DESC::default();
    // SAFETY: compare COM identities rather than inferring a back buffer by size.
    unsafe {
        d.GetViewport(&mut view)?;
        let current = d.GetRenderTarget(0)?;
        current.GetDesc(&mut desc)?;
        let buffer = d.GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO)?;
        Ok(current.cast::<IUnknown>()? == buffer.cast::<IUnknown>()?
            && [desc.Width, desc.Height] == extent
            && samples(desc.MultiSampleType, desc.MultiSampleQuality)? == count
            && matches!(desc.Format, D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8)
            && [view.X, view.Y] == [0, 0]
            && [view.Width, view.Height] == extent
            && view.MinZ == 0.
            && view.MaxZ == 1.)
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

fn no_shaders(d: &IDirect3DDevice9) -> Result<()> {
    // The safe Windows wrapper represents a successful null result as an error.
    // Use the raw results to distinguish the fixed-function path from failures.
    unsafe {
        for get in [d.vtable().GetVertexShader, d.vtable().GetPixelShader] {
            let mut raw = null_mut();
            get(d.as_raw(), &mut raw).ok()?;
            if !raw.is_null() {
                drop(IUnknown::from_raw(raw));
                return Err(invalid("programmable shader"));
            }
        }
    }
    Ok(())
}

fn texture(d: &IDirect3DDevice9, stage: u32) -> Result<Option<IDirect3DBaseTexture9>> {
    let mut raw: *mut c_void = null_mut();
    // SAFETY: a non-null result owns one reference, consumed exactly once.
    unsafe {
        (d.vtable().GetTexture)(d.as_raw(), stage, &mut raw).ok()?;
        Ok((!raw.is_null()).then(|| IDirect3DBaseTexture9::from_raw(raw)))
    }
}

fn capture(source: &IDirect3DTexture9, available: usize) -> Result<Arc<Surface>> {
    let mut desc = D3DSURFACE_DESC::default();
    // SAFETY: level zero exists for every 2D texture.
    unsafe {
        source.GetLevelDesc(0, &mut desc)?;
    }
    if desc.Pool != D3DPOOL_MANAGED
        || !(1..=4096).contains(&desc.Width)
        || !(1..=4096).contains(&desc.Height)
    {
        return Err(invalid("texture is not a readable managed resource"));
    }
    let (row, rows) = match desc.Format {
        D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8 | D3DFMT_A8B8G8R8 => (desc.Width * 4, desc.Height),
        D3DFMT_R5G6B5 | D3DFMT_A1R5G5B5 | D3DFMT_A4R4G4B4 => (desc.Width * 2, desc.Height),
        D3DFMT_DXT1 => (desc.Width.div_ceil(4) * 8, desc.Height.div_ceil(4)),
        D3DFMT_DXT3 | D3DFMT_DXT5 => (desc.Width.div_ceil(4) * 16, desc.Height.div_ceil(4)),
        _ => return Err(invalid("unsupported texture storage")),
    };
    let bytes = (row * rows) as usize;
    if bytes > available {
        return Err(invalid("texture exceeds frame budget"));
    }
    let mut packed = vec![0u8; bytes];
    let mut lock = D3DLOCKED_RECT::default();
    // SAFETY: retain only initialized pixels from each row, never source padding.
    // The producer unlocks the resource before invoking another graphics API.
    unsafe {
        source.LockRect(0, &mut lock, null(), D3DLOCK_READONLY as u32)?;
        if lock.pBits.is_null()
            || lock.Pitch < row as i32
            || i64::from(lock.Pitch) * i64::from(rows) > isize::MAX as i64
        {
            source.UnlockRect(0)?;
            return Err(invalid("invalid managed surface pitch"));
        }
        for (i, dest) in packed.chunks_exact_mut(row as usize).enumerate() {
            std::ptr::copy_nonoverlapping(
                lock.pBits.cast::<u8>().add(i * lock.Pitch as usize),
                dest.as_mut_ptr(),
                dest.len(),
            );
        }
        source.UnlockRect(0)?;
    }
    Ok(Arc::new(Surface {
        size: [desc.Width, desc.Height],
        format: desc.Format.0,
        row,
        data: packed,
    }))
}

fn stage_texture(
    d: &IDirect3DDevice9,
    available: usize,
    coords: bool,
) -> Result<Option<Arc<Surface>>> {
    let stage = |p| -> Result<u32> {
        let mut v = 0;
        unsafe {
            d.GetTextureStageState(0, p, &mut v)?;
        }
        Ok(v)
    };
    let sampler = |p| -> Result<u32> {
        let mut v = 0;
        unsafe {
            d.GetSamplerState(0, p, &mut v)?;
        }
        Ok(v)
    };
    let mut next = 0;
    unsafe {
        d.GetTextureStageState(1, D3DTSS_COLOROP, &mut next)?;
    }
    if next != D3DTOP_DISABLE.0 as u32 {
        return Err(invalid("additional texture stage"));
    }
    let image = texture(d, 0)?;
    for (op, a, b) in [
        (D3DTSS_COLOROP, D3DTSS_COLORARG1, D3DTSS_COLORARG2),
        (D3DTSS_ALPHAOP, D3DTSS_ALPHAARG1, D3DTSS_ALPHAARG2),
    ] {
        let mode = stage(op)?;
        let primary = stage(a)?;
        let is_color = |v| v == D3DTA_DIFFUSE || v == D3DTA_CURRENT;
        if image.is_none() {
            if (mode == D3DTOP_SELECTARG1.0 as u32 && is_color(primary))
                || (primary == D3DTA_TEXTURE
                    && (mode == D3DTOP_MODULATE.0 as u32 || mode == D3DTOP_SELECTARG1.0 as u32))
            {
                continue;
            }
            return Err(invalid("native color stage"));
        }
        if mode != D3DTOP_MODULATE.0 as u32 || primary != D3DTA_TEXTURE || !is_color(stage(b)?) {
            return Err(invalid("native texture operation"));
        }
    }
    let Some(base) = image else { return Ok(None) };
    if !coords
        || stage(D3DTSS_TEXCOORDINDEX)? != 0
        || stage(D3DTSS_TEXTURETRANSFORMFLAGS)? != 0
        || sampler(D3DSAMP_ADDRESSU)? != D3DTADDRESS_WRAP.0 as u32
        || sampler(D3DSAMP_ADDRESSV)? != D3DTADDRESS_WRAP.0 as u32
        || sampler(D3DSAMP_MINFILTER)? != D3DTEXF_LINEAR.0 as u32
        || sampler(D3DSAMP_MAGFILTER)? != D3DTEXF_LINEAR.0 as u32
        || sampler(D3DSAMP_MIPFILTER)? != D3DTEXF_NONE.0 as u32
        || sampler(D3DSAMP_SRGBTEXTURE)? != 0
    {
        return Err(invalid("unsupported sampler state"));
    }
    Ok(Some(capture(&base.cast()?, available)?))
}

impl Material {
    pub fn palette(&self, d: &IDirect3DDevice9, data: &[u8]) -> Result<Vec<Bone>> {
        match self.skin {
            Some(skin) => skin.palette(d, data, self.stride as usize),
            None => Ok(Vec::new()),
        }
    }

    pub fn read(
        d: &IDirect3DDevice9,
        extent: [u32; 2],
        count: u32,
        available: usize,
        cleared_depth: bool,
    ) -> Result<Self> {
        let mut fvf = 0;
        unsafe {
            d.GetFVF(&mut fvf)?;
        }
        let position = fvf & D3DFVF_POSITION_MASK;
        let screen = position == D3DFVF_XYZRHW;
        let slots = match position {
            D3DFVF_XYZ | D3DFVF_XYZRHW => 0,
            D3DFVF_XYZB1 | D3DFVF_XYZB2 | D3DFVF_XYZB3 | D3DFVF_XYZB4 => {
                (position - D3DFVF_XYZB1) / 2 + 1
            }
            _ => return Err(invalid("unsupported position layout")),
        };
        let skin = Skin::read(d, slots, fvf & D3DFVF_LASTBETA_UBYTE4 != 0)?;
        let coords = fvf & D3DFVF_TEX1 != 0;
        if fvf
            & !(D3DFVF_POSITION_MASK
                | D3DFVF_DIFFUSE
                | D3DFVF_TEX1
                | D3DFVF_NORMAL
                | D3DFVF_LASTBETA_UBYTE4)
            != 0
            || fvf & D3DFVF_DIFFUSE == 0
            || (screen && fvf & D3DFVF_NORMAL != 0)
        {
            return Err(invalid("unsupported vertex declaration"));
        }
        let stride = 16
            + 4 * slots
            + 4 * u32::from(screen)
            + 12 * u32::from(fvf & D3DFVF_NORMAL != 0)
            + 8 * u32::from(coords);
        no_shaders(d)?;
        let get = |p| -> Result<u32> {
            let mut value = 0;
            unsafe {
                d.GetRenderState(p, &mut value)?;
            }
            Ok(value)
        };
        if !full_target(d, extent, count)?
            || (count > 1
                && (get(D3DRS_MULTISAMPLEANTIALIAS)? == 0
                    || get(D3DRS_MULTISAMPLEMASK)? != u32::MAX))
            || get(D3DRS_CULLMODE)? != D3DCULL_NONE.0 as u32
            || get(D3DRS_SHADEMODE)? != D3DSHADE_GOURAUD.0 as u32
            || get(D3DRS_DITHERENABLE)? != 0
            || get(D3DRS_FILLMODE)? != D3DFILL_SOLID.0 as u32
            || get(D3DRS_COLORWRITEENABLE)? != 15
            || get(D3DRS_FOGENABLE)? != 0
            || get(D3DRS_STENCILENABLE)? != 0
            || get(D3DRS_SCISSORTESTENABLE)? != 0
            || get(D3DRS_SRGBWRITEENABLE)? != 0
            || get(D3DRS_SPECULARENABLE)? != 0
            || get(D3DRS_CLIPPLANEENABLE)? != 0
            || get(D3DRS_CLIPPING)? == 0
            || (!screen && get(D3DRS_LIGHTING)? != 0)
        {
            return Err(invalid("native rendering state"));
        }
        let z = get(D3DRS_ZENABLE)?;
        let alpha = get(D3DRS_ALPHABLENDENABLE)? != 0;
        if z != 0
            && (!cleared_depth
                || z != 1
                || get(D3DRS_ZFUNC)? != D3DCMP_LESSEQUAL.0 as u32
                || (get(D3DRS_ZWRITEENABLE)? != 0) == alpha
                || get(D3DRS_DEPTHBIAS)? != 0
                || get(D3DRS_SLOPESCALEDEPTHBIAS)? != 0)
        {
            return Err(invalid("unsupported depth state"));
        }
        if alpha
            && (get(D3DRS_SRCBLEND)? != D3DBLEND_SRCALPHA.0 as u32
                || get(D3DRS_DESTBLEND)? != D3DBLEND_INVSRCALPHA.0 as u32
                || get(D3DRS_BLENDOP)? != D3DBLENDOP_ADD.0 as u32
                || get(D3DRS_SEPARATEALPHABLENDENABLE)? != 0)
        {
            return Err(invalid("unsupported blend state"));
        }
        let blend = match (alpha, z == 0) {
            (true, true) => Blend::LegacyOverlay,
            (true, false) => Blend::LegacyAlpha,
            (false, true) => Blend::Copy,
            (false, false) => Blend::Opaque,
        };
        let cutoff = if get(D3DRS_ALPHATESTENABLE)? == 0 {
            0
        } else {
            let value = (get(D3DRS_ALPHAREF)? & 255) as u8;
            match D3DCMPFUNC(get(D3DRS_ALPHAFUNC)? as i32) {
                D3DCMP_GREATEREQUAL => value,
                D3DCMP_GREATER if value < 255 => value + 1,
                D3DCMP_ALWAYS => 0,
                _ => return Err(invalid("unsupported alpha test")),
            }
        };
        let world = if screen {
            IDENTITY
        } else {
            let view = compose(&transform(d, D3DTS_VIEW)?, &transform(d, D3DTS_PROJECTION)?);
            // Bone transforms already map positions into world space.
            let mut matrix = if skin.is_some() {
                view
            } else {
                compose(&transform(d, D3DTRANSFORMSTATETYPE(256))?, &view)
            };
            for row in &mut matrix {
                row[0] += row[3] / extent[0] as f32;
                row[1] -= row[3] / extent[1] as f32;
            }
            matrix
        };
        Ok(Self {
            skin,
            fvf,
            stride,
            world,
            blend,
            cutoff,
            texture: stage_texture(d, available, coords)?,
        })
    }
}
