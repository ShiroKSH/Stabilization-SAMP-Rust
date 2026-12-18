//! A texture drawn by the game can feed a later main scene. The native
//! texture stays current for readback and replay. Only a fully captured,
//! unmodified pass can be reproduced on the render thread without a readback.
use super::super::{Assets, Target, Texture, blit, worker::TexturePass};
use super::{Batch, Device, FrameWork, Totals, invalid, resources::Cache, state, textures};
use std::collections::{HashMap, HashSet};
use std::ptr::null_mut;
use windows::Win32::Foundation::RECT;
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

fn inputs(batch: &Batch) -> impl Iterator<Item = (usize, u8)> + '_ {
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
        let surface = unsafe { d.native.GetRenderTarget(0).ok()? };
        let attachment = Self::from_surface(d, &surface)?;
        if attachment.size.iter().any(|&v| v > 2048) || !Self::full_region(d, attachment.size, area)
        {
            return None;
        }
        Some((surface, attachment))
    }

    fn from_surface(d: &Device, surface: &IDirect3DSurface9) -> Option<Self> {
        let mut desc = D3DSURFACE_DESC::default();
        // SAFETY: all D3D9 calls run synchronously on the device owner. Only
        // level zero of a local texture with one level and one sample qualifies.
        unsafe {
            surface.GetDesc(&mut desc).ok()?;
            let [w, h] = [desc.Width, desc.Height];
            if !(1..=4096).contains(&w)
                || !(1..=4096).contains(&h)
                || desc.Pool != D3DPOOL_DEFAULT
                || desc.Usage != D3DUSAGE_RENDERTARGET as u32
                || !matches!(desc.Format, D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8)
                || desc.MultiSampleType != D3DMULTISAMPLE_NONE
                || desc.MultiSampleQuality != 0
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
            Some(Self {
                image,
                size: [w, h],
                format: desc.Format,
            })
        }
    }

    fn key(&self) -> usize {
        self.image.as_raw().addr()
    }
    fn pixels(&self) -> usize {
        (self.size[0] * self.size[1]) as usize
    }
}

pub(super) struct Snapshot {
    output: Attachment,
    after: usize,
    region: blit::Region,
}

impl Snapshot {
    pub fn capture(
        d: &Device,
        batch: &Batch,
        source: &IDirect3DSurface9,
        from: Option<RECT>,
        dest: &IDirect3DSurface9,
        to: Option<RECT>,
        filter: D3DTEXTUREFILTERTYPE,
    ) -> Option<Self> {
        if batch.copies.len() >= 4
            || batch.packets.is_empty()
            || batch.clear.is_none()
            || !matches!(filter, D3DTEXF_NONE | D3DTEXF_POINT | D3DTEXF_LINEAR)
            || source.cast::<IUnknown>().ok()? != batch.target.cast::<IUnknown>().ok()?
        {
            return None;
        }
        let output = Attachment::from_surface(d, dest)?;
        let [w, h] = output.size;
        // Never overwrite the version of an earlier offscreen pass. The
        // native fallback can still service a dependency on that image.
        if to.is_some_and(|r| [r.left, r.top, r.right, r.bottom] != [0, 0, w as i32, h as i32])
            || batch
                .textures
                .get(&output.key())
                .is_some_and(|s| matches!(s.target, Some((_, 0))))
            || batch
                .copies
                .iter()
                .map(|c| c.output.pixels())
                .sum::<usize>()
                + output.pixels()
                > 16 * 1024 * 1024
        {
            return None;
        }
        let mut desc = D3DSURFACE_DESC::default();
        let mut params = D3DPRESENT_PARAMETERS::default();
        // A caller can edit a lockable back buffer without another device
        // call. Such pixels cannot be reconstructed from the draw list.
        unsafe {
            d.native
                .GetSwapChain(0)
                .ok()?
                .GetPresentParameters(&mut params)
                .ok()?;
            source.GetDesc(&mut desc).ok()?;
        }
        if params.Flags & D3DPRESENTFLAG_LOCKABLE_BACKBUFFER != 0 {
            return None;
        }
        let rect = from.unwrap_or(RECT {
            left: 0,
            top: 0,
            right: desc.Width as i32,
            bottom: desc.Height as i32,
        });
        let [l, t, r, b] = [rect.left, rect.top, rect.right, rect.bottom];
        if l < 0 || t < 0 || r <= l || b <= t || r as u32 > desc.Width || b as u32 > desc.Height {
            return None;
        }
        let region = blit::Region {
            origin: [l as u32, t as u32],
            extent: [(r - l) as u32, (b - t) as u32],
            size: output.size,
            linear: u32::from(filter == D3DTEXF_LINEAR),
            opaque: u32::from(output.format == D3DFMT_X8R8G8B8 || desc.Format == D3DFMT_X8R8G8B8),
        };
        Some(Self {
            output,
            after: batch.packets.len(),
            region,
        })
    }

    pub fn commit(self, batch: &mut Batch) {
        let key = self.output.key();
        let id = (batch.copies.len() + 1) as u8;
        batch.textures.insert(
            key,
            textures::Surface::rendered(key, id, self.output.size, self.output.format),
        );
        batch.copies.push(self);
        batch.awaiting_copy = false;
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
    copies: blit::Cache,
}

#[derive(Default)]
pub(super) struct Prepared {
    pub images: HashMap<(usize, u8), Texture>,
    pub passes: Vec<TexturePass>,
    pub copies: Vec<blit::Transfer>,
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
                valid.insert((output.key(), 0));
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
                textures::Surface::rendered(key, 0, target.size, target.format),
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
        if self.saved.is_empty() && scene.copies.is_empty() {
            self.slots.clear();
            self.copies.truncate(0);
            return Ok(out);
        }
        let mut needed: HashSet<_> = inputs(scene).collect();
        for batch in self.saved.iter().rev() {
            if batch
                .offscreen
                .as_ref()
                .is_some_and(|t| needed.contains(&(t.key(), 0)))
            {
                needed.extend(inputs(batch));
            }
        }
        for batch in &self.saved {
            let output = batch
                .offscreen
                .as_ref()
                .ok_or_else(|| invalid("missing render target"))?;
            let key = (output.key(), 0);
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
        for (index, snapshot) in scene.copies.iter().enumerate() {
            let key = (snapshot.output.key(), (index + 1) as u8);
            if !needed.contains(&key) {
                continue;
            }
            let (action, created) =
                self.copies
                    .prepare(assets, out.copies.len(), snapshot.after, snapshot.region)?;
            totals.uploads += u64::from(created);
            out.images.insert(key, action.image());
            out.copies.push(action);
        }
        self.copies.truncate(out.copies.len());
        Ok(out)
    }
}
