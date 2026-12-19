use super::super::{Assets, MipFilter, Texture, invalid};
use super::Batch;
use std::hash::{Hash, Hasher};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::{Interface, Result};

mod rows;
mod tracked;
pub(super) use tracked::{Registry, create, native};

#[derive(PartialEq, Eq)]
struct Level {
    digest: u64,
    row: usize,
    data: Vec<u8>,
}
impl Hash for Level {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Hash large pixel buffers once. Equality still compares every byte.
        self.digest.hash(state);
    }
}

#[derive(Hash, PartialEq, Eq)]
pub(super) struct Surface {
    // Version zero denotes an offscreen render. Later versions identify
    // individual copies, even when the game writes the same surface twice.
    pub target: Option<(usize, u8)>,
    size: [u32; 2],
    format: u32,
    levels: Vec<Arc<Level>>,
}

impl Surface {
    pub fn retained_bytes(&self) -> usize {
        // Allow for expanded RGBA and the minimum block of compressed mips.
        self.levels
            .iter()
            .enumerate()
            .map(|(i, level)| {
                let [w, h] = self.size.map(|v| (v >> i).max(1) as usize);
                let bytes = level.data.len();
                bytes + bytes.max(w * h * 4)
            })
            .sum()
    }

    // The marker is resolved to the D3D11 view of this particular frame.
    // Workers never receive a pointer to a Direct3D 9 COM object.
    pub fn rendered(key: usize, version: u8, size: [u32; 2], format: D3DFORMAT) -> Arc<Self> {
        Arc::new(Self {
            target: Some((key, version)),
            size,
            format: format.0,
            levels: Vec::new(),
        })
    }

    pub fn upload(&self, assets: &Assets, pool: &crate::executor::Executor) -> Result<Texture> {
        let levels: Vec<_> = self
            .levels
            .iter()
            .map(|l| (l.row as u32, l.data.as_slice()))
            .collect();
        assets.upload_levels(self.size, D3DFORMAT(self.format), &levels, Some(pool))
    }

    // State blocks retain references, but a later draw may have overwritten
    // the pixels. Recreate each distinct version once during native replay.
    pub fn replay(&self, d: &IDirect3DDevice9) -> Result<IDirect3DTexture9> {
        let mut copy = None;
        // SAFETY: all levels have validated sizes and complete packed rows.
        unsafe {
            d.CreateTexture(
                self.size[0],
                self.size[1],
                self.levels.len() as u32,
                0,
                D3DFORMAT(self.format),
                D3DPOOL_MANAGED,
                &mut copy,
                null_mut(),
            )?;
            let image = copy.ok_or_else(|| invalid("missing replay texture"))?;
            for (index, level) in self.levels.iter().enumerate() {
                let mut dest = D3DLOCKED_RECT::default();
                image.LockRect(index as u32, &mut dest, null(), 0)?;
                let rows = level.data.len() / level.row;
                let valid = valid_pitch(&dest, level.row, rows);
                if valid {
                    for (i, row) in level.data.chunks_exact(level.row).enumerate() {
                        std::ptr::copy_nonoverlapping(
                            row.as_ptr(),
                            dest.pBits.cast::<u8>().add(i * dest.Pitch as usize),
                            level.row,
                        );
                    }
                }
                image.UnlockRect(index as u32)?;
                if !valid {
                    return Err(invalid("invalid replay texture pitch"));
                }
            }
            Ok(image)
        }
    }
}

fn valid_pitch(lock: &D3DLOCKED_RECT, row: usize, rows: usize) -> bool {
    row != 0
        && rows != 0
        && !lock.pBits.is_null()
        && lock.Pitch > 0
        && lock.Pitch as usize >= row
        && (lock.Pitch as usize) <= isize::MAX as usize / rows
        && lock
            .pBits
            .addr()
            .checked_add(lock.Pitch as usize * rows)
            .is_some()
}

fn dimensions(desc: &D3DSURFACE_DESC, level: u32) -> Result<(usize, usize)> {
    let w = (desc.Width >> level).max(1) as usize;
    let h = (desc.Height >> level).max(1) as usize;
    Ok(match desc.Format {
        D3DFMT_A8 | D3DFMT_L8 => (w, h),
        D3DFMT_A8L8 => (w * 2, h),
        D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8 | D3DFMT_A8B8G8R8 => (w * 4, h),
        D3DFMT_R5G6B5 | D3DFMT_A1R5G5B5 | D3DFMT_A4R4G4B4 => (w * 2, h),
        D3DFMT_DXT1 => (w.div_ceil(4) * 8, h.div_ceil(4)),
        D3DFMT_DXT3 | D3DFMT_DXT5 => (w.div_ceil(4) * 16, h.div_ceil(4)),
        _ => return Err(invalid("unsupported texture storage")),
    })
}

fn snapshot(
    source: &IDirect3DTexture9,
    index: u32,
    (row, rows): (usize, usize),
    previous: Option<&Arc<Level>>,
    remaining: &mut usize,
    pool: &crate::executor::Executor,
    report: &mut crate::executor::Report,
) -> Result<Arc<Level>> {
    let bytes = row * rows;
    if previous.is_none() && bytes > *remaining {
        return Err(invalid("texture exceeds frame budget"));
    }
    let mut lock = D3DLOCKED_RECT::default();
    // SAFETY: read only the payload in each validated row. Complete all
    // comparisons and copies before releasing the read lock on this level.
    unsafe {
        source.LockRect(index, &mut lock, null(), D3DLOCK_READONLY as u32)?;
    }
    let result = unsafe { rows::capture(&lock, (row, rows), previous, remaining, pool, report) };
    unsafe {
        source.UnlockRect(index)?;
    }
    result
}

pub(super) fn capture(
    source: &IDirect3DTexture9,
    mip: MipFilter,
    batch: &mut Batch,
    registry: &Registry,
) -> Result<Arc<Surface>> {
    let mut desc = D3DSURFACE_DESC::default();
    // SAFETY: query the live 2D resource on its owner thread.
    let count = unsafe {
        source.GetLevelDesc(0, &mut desc)?;
        if source.GetLOD() != 0 || desc.Usage & D3DUSAGE_AUTOGENMIPMAP as u32 != 0 {
            return Err(invalid("native texture LOD"));
        }
        if mip == MipFilter::Disabled {
            1
        } else {
            source.GetLevelCount()
        }
    };
    let key = source.as_raw().addr();
    if desc.Pool == D3DPOOL_DEFAULT && desc.Usage == D3DUSAGE_RENDERTARGET as u32 && count == 1 {
        return batch
            .textures
            .get(&key)
            .filter(|s| {
                s.target.is_some_and(|(address, _)| address == key)
                    && s.size == [desc.Width, desc.Height]
                    && s.format == desc.Format.0
            })
            .cloned()
            .ok_or_else(|| invalid("missing render texture pass"));
    }
    let dynamic = desc.Pool == D3DPOOL_DEFAULT && desc.Usage == D3DUSAGE_DYNAMIC as u32;
    if (desc.Pool != D3DPOOL_MANAGED && !dynamic)
        || !(1..=4096).contains(&desc.Width)
        || !(1..=4096).contains(&desc.Height)
        || count == 0
        || count > 1 + desc.Width.max(desc.Height).ilog2()
    {
        return Err(invalid("unsupported texture storage or size"));
    }
    let size = [desc.Width, desc.Height];
    let format = desc.Format.0;
    // Addresses are hints. Only our live owner can confirm that a particular
    // level still matches the immutable bytes from an earlier lock.
    let owner = registry.find(key);
    let tracked = owner
        .as_ref()
        .and_then(|image| image.cast_object_ref::<tracked::Tracked>().ok());
    if tracked.is_some_and(|texture| texture.locked()) {
        return Err(invalid("texture is still mapped"));
    }
    let current = batch.textures.get(&key);
    let hint = if current.is_none() {
        batch
            .previous_textures
            .remove(&key)
            .and_then(|weak| weak.upgrade())
            .filter(|s| s.levels.len() == count as usize)
    } else {
        None
    };
    let previous = current
        .or(hint.as_ref())
        .filter(|s| s.size == size && s.format == format);
    let mut remaining = batch.byte_limit - batch.bytes;
    let mut levels = Vec::with_capacity(count as usize);
    for i in 0..count {
        let old = previous.and_then(|s| s.levels.get(i as usize));
        let captured = if let (Some(owner), Some(image)) = (tracked, old)
            && owner.matches(i, image)
        {
            image.clone()
        } else {
            let image = snapshot(
                source,
                i,
                dimensions(&desc, i)?,
                old,
                &mut remaining,
                &batch.pool,
                &mut batch.texture_work,
            )?;
            if let Some(owner) = tracked {
                owner.remember(i, &image);
            }
            image
        };
        // The frame budget counts each version once, even when it shares
        // immutable storage with a snapshot from the previous frame.
        if current.is_none() && old.is_some_and(|item| Arc::ptr_eq(item, &captured)) {
            remaining = remaining
                .checked_sub(captured.data.len())
                .ok_or_else(|| invalid("texture exceeds frame budget"))?;
        }
        levels.push(captured);
    }
    // Disabling mip filtering selects level zero. Reuse an existing full
    // chain without discarding the lower levels needed by later draws.
    let image = if let Some(old) = previous
        && old.levels.len() >= levels.len()
        && old
            .levels
            .iter()
            .zip(&levels)
            .all(|(a, b)| Arc::ptr_eq(a, b))
    {
        if current.is_some() {
            return Ok(old.clone());
        }
        old.clone()
    } else {
        Arc::new(Surface {
            target: None,
            size,
            format,
            levels,
        })
    };
    batch.bytes = batch.byte_limit - remaining;
    batch.textures.insert(key, image.clone());
    Ok(image)
}
