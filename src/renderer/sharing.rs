//! A three-texture handoff between a Direct3D 11 producer and a Direct3D 9Ex
//! consumer. No context or D3D9 COM object crosses the thread boundary.
use super::{Renderer, invalid, output};
use std::ptr::{null, null_mut};
use std::sync::{
    Arc,
    atomic::{
        AtomicU64,
        Ordering::{Acquire, Release},
    },
};
use windows::Win32::Foundation::{HANDLE, S_FALSE};
use windows::Win32::Graphics::{
    Direct3D9::*,
    Direct3D11::*,
    Dxgi::{Common::*, DXGI_ERROR_DEVICE_REMOVED},
};
use windows::core::{Error, Interface, Result};

struct WriteSlot {
    texture: ID3D11Texture2D,
    ticket: Arc<AtomicU64>,
}
struct ReadSlot {
    surface: IDirect3DSurface9,
    done: IDirect3DQuery9,
    ticket: Arc<AtomicU64>,
    copying: bool,
}
pub(super) struct Publisher {
    slots: Vec<WriteSlot>,
    context: ID3D11DeviceContext4,
    fence: ID3D11Fence,
    sequence: u64,
}
/// Keep this on the thread that owns the 9Ex device. Release the reader and
/// detach the renderer before resetting the 9Ex device or changing dimensions.
pub struct SharedFrames {
    device: IDirect3DDevice9Ex,
    slots: Vec<ReadSlot>,
    fence: ID3D11Fence,
    size: [u32; 2],
    failed: bool,
}

impl Renderer {
    pub fn share_with(&mut self, device: &IDirect3DDevice9Ex) -> Result<SharedFrames> {
        if self.publisher.is_some() || self.display.is_some() {
            return Err(invalid("output already attached"));
        }
        let gpu: ID3D11Device5 = self.assets.device.cast()?;
        let context = self.context.cast()?;
        // SAFETY: the fence belongs to the publisher. Reading its completed
        // value is thread safe and needs no immediate context on the 9Ex side.
        let fence: ID3D11Fence =
            unsafe { output(|out| gpu.CreateFence(0, D3D11_FENCE_FLAG_NONE, out))? };
        let size = self.size();
        let mut reader = SharedFrames {
            device: device.clone(),
            slots: Vec::new(),
            fence: fence.clone(),
            size,
            failed: false,
        };
        let mut publisher = Publisher {
            slots: Vec::new(),
            context,
            fence,
            sequence: 0,
        };
        for _ in 0..3 {
            let mut handle = HANDLE::default();
            let ticket = Arc::new(AtomicU64::new(0));
            // SAFETY: a single uncompressed BGRA render-target mip is shared
            // in-process. This legacy share token belongs to the texture and is
            // not a kernel handle to close. Both API objects keep the allocation alive.
            unsafe {
                let mut image = None;
                device.CreateTexture(
                    size[0],
                    size[1],
                    1,
                    D3DUSAGE_RENDERTARGET as u32,
                    D3DFMT_A8R8G8B8,
                    D3DPOOL_DEFAULT,
                    &mut image,
                    &mut handle,
                )?;
                let image = image.ok_or_else(|| invalid("missing shared 9Ex texture"))?;
                if handle.is_invalid() {
                    return Err(invalid("missing shared texture handle"));
                }
                let texture: ID3D11Texture2D = output(|out| gpu.OpenSharedResource(handle, out))?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                if [desc.Width, desc.Height] != size
                    || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                    || desc.MipLevels != 1
                    || desc.ArraySize != 1
                    || desc.SampleDesc.Count != 1
                {
                    return Err(invalid("incompatible shared texture"));
                }
                reader.slots.push(ReadSlot {
                    surface: image.GetSurfaceLevel(0)?,
                    done: device.CreateQuery(D3DQUERYTYPE_EVENT)?,
                    ticket: ticket.clone(),
                    copying: false,
                });
                publisher.slots.push(WriteSlot { texture, ticket });
            }
        }
        self.publisher = Some(publisher);
        Ok(reader)
    }

    /// Enqueue one GPU copy. A full ring returns None instead of waiting for a
    /// previous display operation. The render worker calls this automatically.
    pub fn publish(&mut self) -> Result<Option<u64>> {
        let p = self
            .publisher
            .as_mut()
            .ok_or_else(|| invalid("no shared output"))?;
        let Some(slot) = p.slots.iter().find(|s| s.ticket.load(Acquire) == 0) else {
            return Ok(None);
        };
        let serial = p
            .sequence
            .checked_add(1)
            .filter(|&n| n < u64::MAX)
            .ok_or_else(|| invalid("frame counter exhausted"))?;
        // SAFETY: only this thread owns the context. A free ticket means that
        // the 9Ex event has completed or this surface was never read.
        unsafe {
            p.context.CopyResource(&slot.texture, &self.target.color);
            p.context.Signal(&p.fence, serial)?;
            p.context.Flush();
        }
        p.sequence = serial;
        slot.ticket.store(serial, Release);
        Ok(Some(serial))
    }

    pub fn detach_shared(&mut self) {
        self.publisher = None;
    }
}

impl ReadSlot {
    fn recycle(&mut self) -> Result<()> {
        if self.copying {
            // SAFETY: for an event query D3D9 accepts a null, zero-length result.
            // Keep the original HRESULT because S_FALSE means the GPU is busy.
            let hr = unsafe {
                (self.done.vtable().GetData)(self.done.as_raw(), null_mut(), 0, D3DGETDATA_FLUSH)
            };
            if hr == S_FALSE {
                return Ok(());
            }
            hr.ok()?;
            self.copying = false;
            self.ticket.store(0, Release);
        }
        Ok(())
    }
}

impl SharedFrames {
    /// Copy the latest completed frame into a matching 9Ex render target outside
    /// BeginScene and EndScene. No wait if the GPU is still rendering.
    pub fn copy_latest(&mut self, target: &IDirect3DSurface9) -> Result<Option<u64>> {
        if self.failed {
            return Err(invalid("shared output requires recreation"));
        }
        let mut desc = D3DSURFACE_DESC::default();
        // SAFETY: COM retains both objects. Check the destination before consuming
        // a ticket, so a failed size check does not discard a valid frame.
        unsafe {
            target.GetDesc(&mut desc)?;
        }
        if [desc.Width, desc.Height] != self.size
            || !matches!(desc.Format, D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8)
            || desc.MultiSampleType != D3DMULTISAMPLE_NONE
            || desc.Usage & (D3DUSAGE_RENDERTARGET as u32) == 0
        {
            return Err(invalid("incompatible 9Ex destination"));
        }
        // SAFETY: the fence is shared by reference, and all 9Ex calls remain on
        // the reader thread. A removed device signals the reserved maximal value.
        let completed = unsafe { self.fence.GetCompletedValue() };
        if completed == u64::MAX {
            return Err(Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED));
        }
        let mut winner = None;
        for (index, slot) in self.slots.iter_mut().enumerate() {
            slot.recycle()?;
            let serial = slot.ticket.load(Acquire);
            if slot.copying || serial == 0 || serial > completed {
                continue;
            }
            if winner.is_none_or(|(last, _)| serial > last) {
                winner = Some((serial, index));
            }
        }
        let Some((serial, index)) = winner else {
            return Ok(None);
        };
        let selected = &mut self.slots[index];
        // SAFETY: the publisher cannot reuse a non-zero ticket. If issuing the
        // completion marker fails, never allow the producer to recycle this slot.
        unsafe {
            self.device
                .StretchRect(&selected.surface, null(), target, null(), D3DTEXF_NONE)?;
            if let Err(e) = selected.done.Issue(D3DISSUE_END) {
                self.failed = true;
                return Err(e);
            }
        }
        selected.copying = true;
        for slot in &self.slots {
            let ticket = slot.ticket.load(Acquire);
            if !slot.copying && ticket != 0 && ticket < serial {
                slot.ticket.store(0, Release);
            }
        }
        Ok(Some(serial))
    }
}
