//! CPU staging for D3D9 write-only geometry. Only buffers created by this
//! interface are eligible. No driver-owned write-only memory is read back.
#![allow(non_snake_case)]
use super::{Device, invalid};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ops::Range;
use std::ptr::{copy_nonoverlapping, null_mut};
use windows::Win32::Foundation::{E_FAIL, E_POINTER};
use windows::Win32::Graphics::Direct3D9::*;
use windows_core::{Error, GUID, Interface, Result, Weak, implement};

const BUFFER_LIMIT: usize = 16 << 20;
const DEVICE_LIMIT: usize = 64 << 20;

#[derive(Default)]
pub(super) struct Registry {
    entries: RefCell<HashMap<usize, Weak<IDirect3DResource9>>>,
    reserved: Cell<usize>,
}
impl Registry {
    fn get(&self, ptr: *mut c_void) -> Option<IDirect3DResource9> {
        self.entries.try_borrow().ok()?.get(&ptr.addr())?.upgrade()
    }
    pub fn snapshot(&self, native: *mut c_void, offset: u32, bytes: u32) -> Result<Vec<u8>> {
        let resource = self
            .get(native)
            .ok_or_else(|| invalid("external write-only buffer"))?;
        let mapping = if let Ok(vertices) = resource.cast_object_ref::<Vertices>() {
            &vertices.mapping
        } else {
            &resource.cast_object_ref::<Indices>()?.mapping
        };
        let start = offset as usize;
        mapping
            .data
            .try_borrow()
            .map_err(|_| invalid("buffer in use"))?
            .snapshot(start..start + bytes as usize)
    }
    pub unsafe fn wrap_result<T: Interface>(&self, out: *mut *mut c_void) {
        // SAFETY: called after a successful GetStreamSource or GetIndices.
        // Transfer one counted reference to the same front end the host bound.
        unsafe {
            if out.is_null() || (*out).is_null() {
                return;
            }
            if let Some(resource) = self.get(*out)
                && let Ok(proxy) = resource.cast::<T>()
            {
                let original = T::from_raw(*out);
                out.write(proxy.into_raw());
                drop(original);
            }
        }
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct Block {
    _bytes: [u8; 16],
}
struct Write {
    destination: *mut c_void,
    region: Range<usize>,
}
struct Shadow {
    size: usize,
    memory: Vec<Block>,
    valid: Vec<Range<usize>>,
    pending: Vec<Option<Write>>,
    direct: bool,
}
impl Shadow {
    fn new(size: usize) -> Option<Self> {
        let blocks = size.div_ceil(16);
        let mut memory = Vec::new();
        memory.try_reserve_exact(blocks).ok()?;
        memory.resize(blocks, Block::default());
        Some(Self {
            size,
            memory,
            valid: Vec::new(),
            pending: Vec::new(),
            direct: false,
        })
    }
    fn invalidate(&mut self) {
        self.valid.clear();
        self.direct = true;
    }
    fn publish(&mut self, mut region: Range<usize>) {
        let first = self.valid.partition_point(|r| r.end < region.start);
        let mut last = first;
        while last < self.valid.len() && self.valid[last].start <= region.end {
            region.start = region.start.min(self.valid[last].start);
            region.end = region.end.max(self.valid[last].end);
            last += 1;
        }
        if first == last && self.valid.len() >= 1024 {
            self.valid.clear();
            self.valid.push(region);
        } else {
            self.valid.splice(first..last, [region]);
        }
    }
    fn snapshot(&self, region: Range<usize>) -> Result<Vec<u8>> {
        if self.direct
            || !self.pending.is_empty()
            || region.is_empty()
            || region.end > self.size
            || !self
                .valid
                .iter()
                .any(|r| r.start <= region.start && r.end >= region.end)
        {
            return Err(invalid("unavailable write-only range"));
        }
        // SAFETY: Block is exactly 16 initialized bytes without padding.
        // The entire range was published by successful Unlock calls.
        let ptr = self.memory.as_ptr().cast::<u8>();
        Ok(unsafe { std::slice::from_raw_parts(ptr.add(region.start), region.len()) }.to_vec())
    }
    fn begin(
        &mut self,
        offset: u32,
        bytes: u32,
        flags: u32,
        destination: *mut c_void,
    ) -> *mut c_void {
        let start = offset as usize;
        let size = if offset == 0 && bytes == 0 {
            self.size
        } else {
            bytes as usize
        };
        if flags & D3DLOCK_DISCARD as u32 != 0 {
            self.valid.clear();
            self.direct = !self.pending.is_empty();
        }
        if self.memory.is_empty()
            || destination.is_null()
            || size == 0
            || size > self.size.saturating_sub(start)
            || flags & D3DLOCK_READONLY as u32 != 0
        {
            self.invalidate();
        }
        if self.direct {
            self.pending.push(None);
            return destination;
        }
        self.pending.push(Some(Write {
            destination,
            region: start..start + size,
        }));
        // SAFETY: the aligned staging allocation never grows after construction.
        unsafe { self.memory.as_mut_ptr().cast::<u8>().add(start).cast() }
    }
    unsafe fn copy_pending(&mut self) -> Option<Range<usize>> {
        let written = self.pending.pop()??;
        let r = written.region;
        // SAFETY: the corresponding native lock remains valid until Unlock.
        // Its pointer is exclusively a destination, even for DISCARD.
        unsafe {
            copy_nonoverlapping(
                self.memory.as_ptr().cast::<u8>().add(r.start),
                written.destination.cast(),
                r.len(),
            )
        };
        Some(r)
    }
}

struct Mapping {
    owner: IDirect3DDevice9,
    key: usize,
    data: RefCell<Shadow>,
    registered: Cell<bool>,
}
impl Mapping {
    fn device(&self) -> &Device {
        // SAFETY: only the device factory constructs a Mapping and it retains
        // this exact front end until after the final buffer Release.
        unsafe { &*self.owner.as_raw().cast::<Device>() }
    }
    unsafe fn new(owner: *mut c_void, key: usize, length: u32) -> Option<Self> {
        // SAFETY: owner is the live Device handling this creation call.
        let device = unsafe { &*owner.cast::<Device>() };
        let size = length as usize;
        if !(1..=BUFFER_LIMIT).contains(&size)
            || device.buffers.reserved.get() + size > DEVICE_LIMIT
            || device.borrow().ok()?.phase != super::Phase::Ready
        {
            return None;
        }
        let owner = unsafe { IDirect3DDevice9::from_raw_borrowed(&owner) }?.clone();
        Some(Self {
            owner,
            key,
            data: RefCell::new(Shadow::new(size)?),
            registered: Cell::new(false),
        })
    }
    fn register(&self, object: &IDirect3DResource9) -> Option<()> {
        let weak = object.downgrade().ok()?;
        let registry = &self.device().buffers;
        registry
            .entries
            .try_borrow_mut()
            .ok()?
            .insert(self.key, weak);
        registry
            .reserved
            .set(registry.reserved.get() + self.data.borrow().size);
        self.registered.set(true);
        Some(())
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        if self.registered.get() {
            let size = self.data.get_mut().size;
            let bank = &self.device().buffers;
            if let Ok(mut entries) = bank.entries.try_borrow_mut() {
                entries.remove(&self.key);
            }
            bank.reserved.set(bank.reserved.get().saturating_sub(size));
        }
    }
}

#[implement(IDirect3DVertexBuffer9, Agile = false)]
struct Vertices {
    mapping: Mapping,
    native: IDirect3DVertexBuffer9,
}
#[implement(IDirect3DIndexBuffer9, Agile = false)]
struct Indices {
    mapping: Mapping,
    native: IDirect3DIndexBuffer9,
}

macro_rules! buffer {
    ($obj:ident,$impl:ident,$interface:ident,$methods:ident,$desc:ident,$create:ident,$unwrap:ident) => {
        impl IDirect3DResource9_Impl for $impl {
            fn GetDevice(&self) -> Result<IDirect3DDevice9> {
                Ok(self.mapping.owner.clone())
            }
            fn SetPrivateData(
                &self,
                id: *const GUID,
                data: *const c_void,
                len: u32,
                flags: u32,
            ) -> Result<()> {
                unsafe { self.native.SetPrivateData(id, data, len, flags) }
            }
            fn GetPrivateData(
                &self,
                id: *const GUID,
                data: *mut c_void,
                len: *mut u32,
            ) -> Result<()> {
                unsafe { self.native.GetPrivateData(id, data, len) }
            }
            fn FreePrivateData(&self, id: *const GUID) -> Result<()> {
                unsafe { self.native.FreePrivateData(id) }
            }
            fn SetPriority(&self, p: u32) -> u32 {
                unsafe { self.native.SetPriority(p) }
            }
            fn GetPriority(&self) -> u32 {
                unsafe { self.native.GetPriority() }
            }
            fn PreLoad(&self) {
                unsafe { self.native.PreLoad() }
            }
            fn GetType(&self) -> D3DRESOURCETYPE {
                unsafe { self.native.GetType() }
            }
        }
        impl $methods for $impl {
            fn Lock(&self, start: u32, len: u32, out: *mut *mut c_void, flags: u32) -> Result<()> {
                if out.is_null() {
                    return Err(Error::from_hresult(E_POINTER));
                }
                let mut data = self
                    .mapping
                    .data
                    .try_borrow_mut()
                    .map_err(|_| Error::from_hresult(E_FAIL))?;
                let mut target = null_mut();
                if data.pending.is_empty()
                    && self.mapping.device().borrow()?.phase == super::Phase::Closed
                {
                    data.memory = Vec::new();
                    data.invalidate();
                }
                // SAFETY: validate the native request before exposing any writable
                // staging range. Preserve native lock flags, including NOOVERWRITE.
                unsafe {
                    self.native.Lock(start, len, &mut target, flags)?;
                    out.write(data.begin(start, len, flags, target));
                }
                Ok(())
            }
            fn Unlock(&self) -> Result<()> {
                let mut data = self
                    .mapping
                    .data
                    .try_borrow_mut()
                    .map_err(|_| Error::from_hresult(E_FAIL))?;
                // SAFETY: finish copying while the native buffer is still locked.
                let range = unsafe { data.copy_pending() };
                let result = unsafe { self.native.Unlock() };
                if result.is_err() {
                    data.invalidate();
                } else if let Some(r) = range
                    && !data.direct
                {
                    data.publish(r);
                }
                result
            }
            fn GetDesc(&self, out: *mut $desc) -> Result<()> {
                unsafe { self.native.GetDesc(out) }
            }
        }
        pub(super) unsafe fn $create(owner: *mut c_void, length: u32, out: *mut *mut c_void) {
            // SAFETY: upon success the native caller owns a buffer reference.
            // Retain it unchanged on allocation failure or an unavailable registry.
            unsafe {
                if out.is_null() || (*out).is_null() {
                    return;
                }
                let Some(mapping) = Mapping::new(owner, (*out).addr(), length) else {
                    return;
                };
                let Some(native) = $interface::from_raw_borrowed(&*out) else {
                    return;
                };
                let wrapped: $interface = $obj {
                    mapping,
                    native: native.clone(),
                }
                .into();
                let Ok(resource) = wrapped.cast::<IDirect3DResource9>() else {
                    return;
                };
                let Ok(obj) = wrapped.cast_object_ref::<$obj>() else {
                    return;
                };
                if obj.mapping.register(&resource).is_none() {
                    return;
                }
                let original = $interface::from_raw(*out);
                out.write(wrapped.into_raw());
                drop(original);
            }
        }
        pub(super) unsafe fn $unwrap(raw: *mut c_void, writing: bool) -> Result<*mut c_void> {
            // SAFETY: an external producer may pass a native interface or null.
            let Some(view) = (unsafe { $interface::from_raw_borrowed(&raw) }) else {
                return Ok(raw);
            };
            let Ok(wrapper) = view.cast_object_ref::<$obj>() else {
                return Ok(raw);
            };
            if writing {
                wrapper
                    .mapping
                    .data
                    .try_borrow_mut()
                    .map_err(|_| Error::from_hresult(E_FAIL))?
                    .invalidate();
            }
            Ok(wrapper.native.as_raw())
        }
    };
}
buffer!(
    Vertices,
    Vertices_Impl,
    IDirect3DVertexBuffer9,
    IDirect3DVertexBuffer9_Impl,
    D3DVERTEXBUFFER_DESC,
    vertex_buffer,
    vertex_native
);
buffer!(
    Indices,
    Indices_Impl,
    IDirect3DIndexBuffer9,
    IDirect3DIndexBuffer9_Impl,
    D3DINDEXBUFFER_DESC,
    index_buffer,
    index_native
);

#[test]
fn shadow_requires_completed_writes_and_forgets_discarded_regions() {
    let mut store = Shadow::new(48).unwrap();
    let mut native = [17u8; 48];
    let write = |store: &mut Shadow, dst: &mut [u8], start: u32, len: u32, flag: i32, color: u8| {
        // SAFETY: this test owns both buffers and every span fits them.
        unsafe {
            let p = store.begin(
                start,
                len,
                flag as u32,
                dst.as_mut_ptr().add(start as usize).cast(),
            );
            assert!(store.snapshot(0..1).is_err());
            std::ptr::write_bytes(p.cast::<u8>(), color, len as usize);
            let area = store.copy_pending().unwrap();
            store.publish(area);
        }
    };
    write(&mut store, &mut native, 0, 16, D3DLOCK_DISCARD, 1);
    write(&mut store, &mut native, 32, 16, D3DLOCK_NOOVERWRITE, 3);
    assert!(store.snapshot(0..48).is_err());
    write(&mut store, &mut native, 16, 16, D3DLOCK_NOOVERWRITE, 2);
    assert_eq!(store.snapshot(0..48).unwrap(), native);
    assert_eq!(store.valid.len(), 1);
    write(&mut store, &mut native, 8, 7, D3DLOCK_DISCARD, 4);
    assert_eq!(store.snapshot(8..15).unwrap(), vec![4; 7]);
    assert!(store.snapshot(7..15).is_err());
    assert!(store.snapshot(8..16).is_err());
    store.invalidate();
    assert!(store.snapshot(8..15).is_err());
    write(&mut store, &mut native, 0, 48, D3DLOCK_DISCARD, 5);
    assert_eq!(store.snapshot(0..48).unwrap(), [5; 48]);
}
