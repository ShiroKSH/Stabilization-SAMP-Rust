//! A texture drawn by the game can feed a later main scene. The native
//! texture stays current for readback and replay. Only a fully captured,
//! unmodified pass can be reproduced on the render thread without a readback.
use super::super::{Assets, Target, Texture, worker::TexturePass};
use super::{Batch, Device, FrameWork, Totals, invalid, resources::Cache, state, textures};
use std::collections::{HashMap, HashSet};
use std::ptr::null_mut;
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::{IUnknown, Interface, Result};

const MAX_TARGETS: usize = 4;
const MAX_PIXELS: usize = 4 * 1024 * 1024;

pub(super) fn extra_outputs(d: &IDirect3DDevice9) -> u32 {
    // D3D9 has at most four simultaneous colour attachments. This front
    // end translates one at a time, including on an already active device.
    let mut caps = D3DCAPS9::default();
    if unsafe { d.GetDeviceCaps(&mut caps) }.is_err() || !(1..=4).contains(&caps.NumSimultaneousRTs)
    {
        return u32::MAX;
    }
    let mut mask = 0;
    for index in 1..caps.NumSimultaneousRTs {
        if unsafe { d.GetRenderTarget(index) }.is_ok() {
            mask |= 1 << index;
        }
    }
    mask
}

fn inputs(batch: &Batch) -> impl Iterator<Item = usize> + '_ {
    batch
        .packets
        .iter()
        .flat_map(|p| p.material.textures())
        .flatten()
        .filter_map(|s| s.target)
}

pub(super) struct Attachment {
    image: IDirect3DTexture9,
    pub size: [u32; 2],
    format: D3DFORMAT,
}

impl Attachment {
    fn full_region(d: &Device, [w, h]: [u32; 2], area: Option<D3DRECT>) -> bool {
        area.is_none_or(|r| [r.x1, r.y1, r.x2, r.y2] == [0, 0, w as i32, h as i32])
            && state::viewport(&d.native, [w, h]).is_ok_and(|v| v.is_none())
            && state::clip(&d.native, [w, h]).is_ok_and(|v| v.is_none_or(|r| r == [0, 0, w, h]))
    }

    pub fn covers(&self, d: &Device, area: Option<D3DRECT>, target: &IDirect3DSurface9) -> bool {
        Self::full_region(d, self.size, area)
            && unsafe { d.native.GetRenderTarget(0) }.is_ok_and(|s| s.as_raw() == target.as_raw())
    }

    pub fn detect(d: &Device, area: Option<D3DRECT>) -> Option<(IDirect3DSurface9, Self)> {
        let mut desc = D3DSURFACE_DESC::default();
        // SAFETY: all D3D9 calls run synchronously on the device owner. Only
        // level zero of a local texture with one level and one sample qualifies.
        unsafe {
            let surface = d.native.GetRenderTarget(0).ok()?;
            surface.GetDesc(&mut desc).ok()?;
            let [w, h] = [desc.Width, desc.Height];
            if !(1..=2048).contains(&w)
                || !(1..=2048).contains(&h)
                || desc.Pool != D3DPOOL_DEFAULT
                || desc.Usage != D3DUSAGE_RENDERTARGET as u32
                || !matches!(desc.Format, D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8)
                || desc.MultiSampleType != D3DMULTISAMPLE_NONE
                || desc.MultiSampleQuality != 0
                || !Self::full_region(d, [w, h], area)
            {
                return None;
            }
            let mut raw = null_mut();
            surface
                .GetContainer(&IDirect3DTexture9::IID, &mut raw)
                .ok()?;
            if raw.is_null() {
                return None;
            }
            let image = IDirect3DTexture9::from_raw(raw);
            d.textures.find(image.as_raw().addr())?;
            if image.GetLevelCount() != 1
                || image.GetSurfaceLevel(0).ok()?.cast::<IUnknown>().ok()?
                    != surface.cast::<IUnknown>().ok()?
            {
                return None;
            }
            Some((
                surface,
                Self {
                    image,
                    size: [w, h],
                    format: desc.Format,
                },
            ))
        }
    }

    fn key(&self) -> usize {
        self.image.as_raw().addr()
    }
    fn pixels(&self) -> usize {
        (self.size[0] * self.size[1]) as usize
    }
}

struct Slot {
    format: D3DFORMAT,
    target: Target,
    image: Texture,
    cache: Cache,
}

#[derive(Default)]
pub(super) struct Targets {
    saved: Vec<Batch>,
    slots: Vec<Slot>,
}

#[derive(Default)]
pub(super) struct Prepared {
    pub images: HashMap<usize, Texture>,
    pub passes: Vec<TexturePass>,
    pub work: FrameWork,
}

impl FrameWork {
    pub(super) fn include(&mut self, other: Self) {
        self.lookup.merge(other.lookup);
        self.textures.merge(other.textures);
        self.indices.merge(other.indices);
        self.quads.merge(other.quads);
        self.reused_quads += other.reused_quads;
        self.assembly.merge(other.assembly);
    }
}

impl Targets {
    pub fn forget(&mut self) {
        self.saved.clear();
    }

    pub fn switched(&mut self, recorded: Option<Batch>, current: &IDirect3DSurface9) {
        // Rebinding makes the previous version unusable, even if the
        // upcoming write is only a partial clear or unsupported native draw.
        let Ok(current) = current.cast::<IUnknown>() else {
            self.forget();
            return;
        };
        let distinct = |b: &Batch| {
            b.target
                .cast::<IUnknown>()
                .is_ok_and(|surface| surface != current)
        };
        // Dependencies only point to earlier passes. Invalidating an input
        // also invalidates its consumers, even if its address is reused.
        let mut valid = HashSet::new();
        self.saved.retain(|b| {
            if distinct(b)
                && inputs(b).all(|key| valid.contains(&key))
                && let Some(output) = &b.offscreen
            {
                valid.insert(output.key());
                true
            } else {
                false
            }
        });
        if let Some(batch) = recorded
            && batch.clear.is_some()
            && self.saved.len() < MAX_TARGETS
            && distinct(&batch)
            && inputs(&batch).all(|key| valid.contains(&key))
            && let Some(output) = &batch.offscreen
            && self
                .saved
                .iter()
                .filter_map(|b| b.offscreen.as_ref())
                .map(Attachment::pixels)
                .sum::<usize>()
                + output.pixels()
                <= MAX_PIXELS
        {
            self.saved.push(batch);
        }
    }

    pub fn bytes(&self) -> usize {
        self.saved.iter().map(|b| b.bytes).sum()
    }
    pub fn packets(&self) -> usize {
        self.saved.iter().map(|b| b.packets.len()).sum()
    }

    pub fn expose(&self, batch: &mut Batch) {
        for target in self.saved.iter().filter_map(|b| b.offscreen.as_ref()) {
            let key = target.key();
            batch.textures.insert(
                key,
                textures::Surface::rendered(key, target.size, target.format),
            );
        }
    }

    pub fn prepare(
        &mut self,
        scene: &Batch,
        assets: &Assets,
        totals: &mut Totals,
    ) -> Result<Prepared> {
        let mut out = Prepared::default();
        if self.saved.is_empty() {
            self.slots.clear();
            return Ok(out);
        }
        let mut needed: HashSet<_> = inputs(scene).collect();
        for batch in self.saved.iter().rev() {
            if batch
                .offscreen
                .as_ref()
                .is_some_and(|t| needed.contains(&t.key()))
            {
                needed.extend(inputs(batch));
            }
        }
        for batch in &self.saved {
            let output = batch
                .offscreen
                .as_ref()
                .ok_or_else(|| invalid("missing render target"))?;
            let key = output.key();
            if !needed.contains(&key) {
                continue;
            }
            let i = out.passes.len();
            // The producer only clones the handles. All writes, including
            // those from successive frames, are ordered on the same context.
            if self.slots.get(i).is_none_or(|s| {
                s.format != output.format || [s.target.width, s.target.height] != output.size
            }) {
                let target = Target::sampled(
                    &assets.device,
                    output.size,
                    output.format == D3DFMT_X8R8G8B8,
                )?;
                let image = assets.sampled_target(&target)?;
                let slot = Slot {
                    target,
                    format: output.format,
                    image,
                    cache: Cache::default(),
                };
                if i == self.slots.len() {
                    self.slots.push(slot);
                } else {
                    self.slots[i] = slot;
                }
                totals.uploads += 1;
            }
            let slot = &mut self.slots[i];
            let frame =
                slot.cache
                    .prepare(batch, assets, output.size, &batch.pool, totals, &out.images)?;
            out.work.include(slot.cache.work);
            out.images.insert(key, slot.image.clone());
            out.passes.push(TexturePass {
                target: slot.target.clone(),
                frame,
            });
        }
        self.slots.truncate(out.passes.len());
        Ok(out)
    }
}
