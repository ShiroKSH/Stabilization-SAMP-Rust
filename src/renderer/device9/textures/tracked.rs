//! Track local 2D textures, identify render targets and observe writes to
//! lockable levels. External lockable resources keep the byte comparison path.
#![allow(non_snake_case)]
use super::super::Device;
use super::Level;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Weak};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D9::*;
use windows_core::{GUID, Interface, Result, implement};

#[derive(Default)]
pub struct Registry(RefCell<HashMap<usize, windows_core::Weak<IDirect3DTexture9>>>);

impl Registry {
    pub(in super::super) fn find(&self, key: usize) -> Option<IDirect3DTexture9> {
        self.0.try_borrow().ok()?.get(&key)?.upgrade()
    }

    pub unsafe fn wrap_result(&self, out: *mut *mut c_void) {
        // SAFETY: a successful GetTexture returns one counted base interface
        // or null. Transfer that reference to our live texture, if any.
        unsafe {
            if out.is_null() || (*out).is_null() {
                return;
            }
            if let Some(texture) = self.find((*out).addr()) {
                let original = IDirect3DBaseTexture9::from_raw(*out);
                out.write(texture.into_raw());
                drop(original);
            }
        }
    }
}

#[implement(IDirect3DTexture9, Agile = false)]
pub(super) struct Tracked {
    owner: IDirect3DDevice9,
    native: IDirect3DTexture9,
    dynamic: bool,
    locks: Cell<u32>,
    registered: Cell<bool>,
    escaped: Cell<bool>,
    // Maximum supported extent 4096, including level zero and the 1x1 tail.
    seen: [Cell<Weak<Level>>; 13],
}

impl Tracked {
    pub(super) fn locked(&self) -> bool {
        self.locks.get() != 0
    }

    fn registry(&self) -> &Registry {
        // SAFETY: only create() constructs this type. The retained owner
        // reference keeps the front end and its registry alive.
        unsafe { &(*self.owner.as_raw().cast::<Device>()).textures }
    }

    fn invalidate(&self, index: u32) {
        if let Some(slot) = self.seen.get(index as usize) {
            slot.set(Weak::new());
        }
    }

    fn invalidate_all(&self) {
        for slot in &self.seen {
            slot.set(Weak::new());
        }
    }

    pub(super) fn matches(&self, index: u32, image: &Arc<Level>) -> bool {
        if self.escaped.get() {
            return false;
        }
        let Some(slot) = self.seen.get(index as usize) else {
            return false;
        };
        let weak = slot.take();
        // The weak reference keeps the allocation address reserved, even
        // when the last frame using its data has already been released.
        let same = weak.as_ptr() == Arc::as_ptr(image);
        slot.set(weak);
        same
    }

    pub(super) fn remember(&self, index: u32, image: &Arc<Level>) {
        if !self.escaped.get()
            && let Some(slot) = self.seen.get(index as usize)
        {
            slot.set(Arc::downgrade(image));
        }
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        if self.registered.get()
            && let Ok(mut entries) = self.registry().0.try_borrow_mut()
        {
            entries.remove(&self.native.as_raw().addr());
        }
    }
}

super::super::resource_methods!(Tracked_Impl, owner);

impl IDirect3DBaseTexture9_Impl for Tracked_Impl {
    fn SetLOD(&self, value: u32) -> u32 {
        unsafe { self.native.SetLOD(value) }
    }
    fn GetLOD(&self) -> u32 {
        unsafe { self.native.GetLOD() }
    }
    fn GetLevelCount(&self) -> u32 {
        unsafe { self.native.GetLevelCount() }
    }
    fn SetAutoGenFilterType(&self, mode: D3DTEXTUREFILTERTYPE) -> Result<()> {
        unsafe { self.native.SetAutoGenFilterType(mode) }
    }
    fn GetAutoGenFilterType(&self) -> D3DTEXTUREFILTERTYPE {
        unsafe { self.native.GetAutoGenFilterType() }
    }
    fn GenerateMipSubLevels(&self) {
        self.invalidate_all();
        unsafe { self.native.GenerateMipSubLevels() }
    }
}

impl IDirect3DTexture9_Impl for Tracked_Impl {
    fn GetLevelDesc(&self, index: u32, out: *mut D3DSURFACE_DESC) -> Result<()> {
        unsafe { self.native.GetLevelDesc(index, out) }
    }

    fn GetSurfaceLevel(&self, index: u32) -> Result<IDirect3DSurface9> {
        let surface = unsafe { self.native.GetSurfaceLevel(index)? };
        // A surface can outlive the call and expose its parent via GetContainer.
        // From here on even writes to other levels may bypass this interface.
        self.escaped.set(true);
        self.invalidate_all();
        Ok(surface)
    }

    fn LockRect(
        &self,
        index: u32,
        out: *mut D3DLOCKED_RECT,
        area: *const RECT,
        flags: u32,
    ) -> Result<()> {
        // The application receives the original driver's mapping. No pointer
        // to it is kept here. Dirty-region flags do not prove immutability.
        unsafe { self.native.LockRect(index, out, area, flags)? };
        self.locks.set(self.locks.get().saturating_add(1));
        if flags & D3DLOCK_DISCARD as u32 != 0 {
            self.invalidate_all();
        } else {
            self.invalidate(index);
        }
        Ok(())
    }

    fn UnlockRect(&self, index: u32) -> Result<()> {
        self.invalidate(index);
        unsafe { self.native.UnlockRect(index)? };
        self.locks.set(self.locks.get().saturating_sub(1));
        Ok(())
    }

    fn AddDirtyRect(&self, area: *const RECT) -> Result<()> {
        self.invalidate_all();
        unsafe { self.native.AddDirtyRect(area) }
    }
}

pub unsafe fn create(owner: *mut c_void, out: *mut *mut c_void, dynamic: bool) {
    // SAFETY: both references are initially borrowed. Leave the original
    // output intact unless registration succeeds.
    unsafe {
        if out.is_null() || (*out).is_null() {
            return;
        }
        let Some(native) = IDirect3DTexture9::from_raw_borrowed(&*out) else {
            return;
        };
        let Some(owner) = IDirect3DDevice9::from_raw_borrowed(&owner) else {
            return;
        };
        let key = native.as_raw().addr();
        let texture: IDirect3DTexture9 = Tracked {
            owner: owner.clone(),
            native: native.clone(),
            dynamic,
            locks: Cell::new(0),
            registered: Cell::new(false),
            escaped: Cell::new(false),
            seen: Default::default(),
        }
        .into();
        let Ok(value) = texture.cast_object_ref::<Tracked>() else {
            return;
        };
        let Ok(handle) = texture.downgrade() else {
            return;
        };
        {
            let Ok(mut entries) = value.registry().0.try_borrow_mut() else {
                return;
            };
            entries.insert(key, handle);
            value.registered.set(true);
        }
        let original = IDirect3DTexture9::from_raw(*out);
        out.write(texture.into_raw());
        drop(original);
    }
}

pub unsafe fn native(raw: *mut c_void, writing: bool) -> (*mut c_void, bool) {
    // SAFETY: a D3D9 base texture here is a live application reference or null.
    let Some(texture) = (unsafe { IDirect3DBaseTexture9::from_raw_borrowed(&raw) }) else {
        return (raw, false);
    };
    let Ok(value) = texture.cast_object_ref::<Tracked>() else {
        return (raw, false);
    };
    if writing {
        value.invalidate_all();
    }
    (value.native.as_raw(), value.dynamic)
}
