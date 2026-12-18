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

type Version = (usize, u8);

pub(super) struct Snapshot {
    output: Attachment,
    source: Option<Version>,
    previous: Option<Version>,
    after: usize,
    region: blit::Region,
}

fn bounds(area: Option<RECT>, [width, height]: [u32; 2]) -> Option<([u32; 2], [u32; 2])> {
    let Some(RECT {
        left,
        top,
        right,
        bottom,
    }) = area
    else {
        return Some(([0; 2], [width, height]));
    };
    if left < 0
        || top < 0
        || right <= left
        || bottom <= top
        || right as u32 > width
        || bottom as u32 > height
    {
        return None;
    }
    Some((
        [left as u32, top as u32],
        [(right - left) as u32, (bottom - top) as u32],
    ))
}

impl Targets {
    pub fn capture(
        &self,
        d: &Device,
        batch: Option<&Batch>,
        (source, from): (&IDirect3DSurface9, Option<RECT>),
        (dest, to): (&IDirect3DSurface9, Option<RECT>),
        filter: D3DTEXTUREFILTERTYPE,
    ) -> Option<Snapshot> {
        if !matches!(filter, D3DTEXF_NONE | D3DTEXF_POINT | D3DTEXF_LINEAR)
            || batch.is_some_and(|b| b.offscreen.is_some() || b.clear.is_none())
            || (batch.is_none() && self.saved.is_empty())
        {
            return None;
        }
        let copies = batch.map_or(&self.early, |b| &b.copies);
        if copies.len() >= 4 {
            return None;
        }
        let output = Attachment::from_surface(d, dest)?;
        let version = |key| {
            copies
                .iter()
                .rposition(|c| c.output.key() == key)
                .map(|i| (key, (i + 1) as u8))
                .or_else(|| {
                    self.saved
                        .iter()
                        .any(|b| b.offscreen.as_ref().is_some_and(|t| t.key() == key))
                        .then_some((key, 0))
                })
        };
        // A saved render pass can have consumers outside this copy list.
        // Leave overwrites of these textures to the native device.
        let prior = version(output.key());
        if matches!(prior, Some((_, 0)))
            || copies.iter().map(|c| c.output.pixels()).sum::<usize>() + output.pixels()
                > 16 * 1024 * 1024
        {
            return None;
        }
        let (offset, patch) = bounds(to, output.size)?;
        let previous = if patch != output.size {
            Some(prior?)
        } else {
            None
        };
        let primary = if let Some(b) = batch {
            source.cast::<IUnknown>().ok()? == b.target.cast::<IUnknown>().ok()?
        } else {
            // Before the main clear, only accept copies after the game has
            // finished rendering to textures and rebound its back buffer.
            unsafe {
                if d.native.GetRenderTarget(0).ok()?.cast::<IUnknown>().ok()?
                    != d.native
                        .GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO)
                        .ok()?
                        .cast::<IUnknown>()
                        .ok()?
                {
                    return None;
                }
            }
            false
        };
        let (input, size, format) = if primary {
            let b = batch?;
            if b.packets.is_empty() {
                return None;
            }
            let mut desc = D3DSURFACE_DESC::default();
            let mut params = D3DPRESENT_PARAMETERS::default();
            // The caller can edit a lockable back buffer without another
            // device call. These pixels cannot be rebuilt from the draw list.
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
            (None, [desc.Width, desc.Height], desc.Format)
        } else {
            let src = Attachment::from_surface(d, source)?;
            if src.key() == output.key() || batch.is_some_and(|b| b.awaiting_copy) {
                return None;
            }
            (Some(version(src.key())?), src.size, src.format)
        };
        let (origin, extent) = bounds(from, size)?;
        let region = blit::Region {
            origin,
            extent,
            offset,
            patch,
            size: output.size,
            linear: u32::from(filter == D3DTEXF_LINEAR),
            opaque: u32::from(output.format == D3DFMT_X8R8G8B8 || format == D3DFMT_X8R8G8B8),
        };
        Some(Snapshot {
            output,
            source: input,
            previous,
            after: batch.map_or(0, |b| b.packets.len()),
            region,
        })
    }

    pub fn before_scene(&mut self, snapshot: Snapshot) {
        self.early.push(snapshot);
    }
}

impl Snapshot {
    pub fn needs_replay(&self, batch: &Batch) -> bool {
        // A texture-to-texture transfer is independent of queued main draws
        // unless one still needs the old native destination during replay.
        if self.source.is_none() {
            return true;
        }
        let dest = self.output.key();
        batch.textures.contains_key(&dest)
            && batch.packets[batch.replayed..]
                .iter()
                .flat_map(|p| p.material.textures())
                .flatten()
                .any(|s| s.target.is_some_and(|(key, _)| key == dest))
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
    early: Vec<Snapshot>,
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
        self.early.clear();
        self.saved.clear();
    }

    pub fn switched(&mut self, recorded: Option<Batch>, current: &IDirect3DSurface9) {
        self.early.clear();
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

    pub fn expose(&mut self, batch: &mut Batch) {
        for target in self.saved.iter().filter_map(|b| b.offscreen.as_ref()) {
            let key = target.key();
            batch.textures.insert(
                key,
                textures::Surface::rendered(key, 0, target.size, target.format),
            );
        }
        if batch.offscreen.is_none() {
            for snapshot in self.early.drain(..) {
                snapshot.commit(batch);
            }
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
        // A copy may be the sole consumer of an earlier image. Walk the
        // ordered versions backwards before pruning either copies or passes.
        for (i, snapshot) in scene.copies.iter().enumerate().rev() {
            if needed.contains(&(snapshot.output.key(), (i + 1) as u8)) {
                needed.extend(snapshot.source);
                needed.extend(snapshot.previous);
            }
        }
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
            let resolve = |key| {
                out.images
                    .get(&key)
                    .cloned()
                    .ok_or_else(|| invalid("missing colour copy input"))
            };
            let (action, created) = self.copies.prepare(
                assets,
                out.copies.len(),
                snapshot.after,
                snapshot.region,
                snapshot.source.map(resolve).transpose()?,
                snapshot.previous.map(resolve).transpose()?,
            )?;
            totals.uploads += u64::from(created);
            out.images.insert(key, action.image());
            out.copies.push(action);
        }
        self.copies.truncate(out.copies.len());
        Ok(out)
    }
}
