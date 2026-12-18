//! C ABI for a single-threaded D3D9 command producer. The application owns the
//! module and a reference to the returned device. Use only that device to draw.
//! Release every returned reference before finish, and finish before unloading.
use super::super::bridge::{PENDING, enter_device, select_pool};
use super::{Adapter, Totals, invalid};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::Ordering::Acquire;
use windows::Win32::Foundation::{E_FAIL, E_POINTER};
use windows::Win32::Graphics::Direct3D9::IDirect3DDevice9;
use windows::core::{Error, IUnknown, Interface, Result};

#[repr(C)]
pub struct DeviceApi {
    pub bytes: u32,
    /// Borrow an existing IDirect3DDevice9 on its owner thread. Returns one
    /// owned IDirect3DDevice9 reference. Zero threads selects the local pool.
    pub open: unsafe extern "C" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
    pub poll: unsafe extern "C" fn(*mut Totals) -> i32,
    pub stop: unsafe extern "C" fn() -> i32,
    /// Returns PENDING while the renderer or caller still holds work. Pass null
    /// and zero for no readback, or a full width * height RGBA output array.
    pub finish: unsafe extern "C" fn(*mut [u8; 4], u32) -> i32,
}
pub type DeviceEntry = extern "C" fn() -> *const DeviceApi;

thread_local! {
    static SESSION: RefCell<Option<Adapter>>=const{RefCell::new(None)};
}
fn access(action: impl FnOnce(&mut Option<Adapter>) -> Result<i32>) -> i32 {
    enter_device(|claimed| {
        SESSION
            .try_with(|cell| {
                let mut slot = cell
                    .try_borrow_mut()
                    .map_err(|_| Error::from_hresult(E_FAIL))?;
                if *claimed != slot.is_some() {
                    return Err(invalid("wrong device thread"));
                }
                let result = action(&mut slot);
                *claimed = slot.is_some();
                result
            })
            .map_err(|_| Error::from_hresult(E_FAIL))?
    })
}
fn current(slot: &Option<Adapter>) -> Result<&Adapter> {
    slot.as_ref()
        .ok_or_else(|| invalid("closed device session"))
}
unsafe extern "C" fn open(raw: *mut c_void, threads: u32, out: *mut *mut c_void) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return E_POINTER.0;
    }
    // SAFETY: a writable COM output slot and a live borrowed interface are
    // provided by the caller. Only a successful open transfers a reference.
    unsafe { out.write(std::ptr::null_mut()) };
    access(|slot| {
        if slot.is_some() || threads > 32 {
            return Err(invalid("device session or thread count"));
        }
        let unknown = unsafe { IUnknown::from_raw_borrowed(&raw) }
            .ok_or_else(|| Error::from_hresult(E_POINTER))?;
        let native = unknown.cast::<IDirect3DDevice9>()?;
        let adapter = Adapter::windowed(&native, select_pool(threads)?)?;
        unsafe { out.write(adapter.device().clone().into_raw()) }
        *slot = Some(adapter);
        Ok(0)
    })
}
unsafe extern "C" fn poll(result: *mut Totals) -> i32 {
    access(|slot| {
        if result.is_null() || !result.is_aligned() {
            return Err(Error::from_hresult(E_POINTER));
        }
        let totals = current(slot)?.inner().borrow()?.totals;
        // SAFETY: the caller supplies space for one counters record.
        unsafe { result.write(totals) }
        Ok(0)
    })
}
unsafe extern "C" fn stop() -> i32 {
    access(|slot| {
        current(slot)?.close()?;
        Ok(0)
    })
}

unsafe extern "C" fn finish(pixels: *mut [u8; 4], count: u32) -> i32 {
    access(|slot| {
        let adapter = current(slot)?;
        let [w, h] = adapter.inner().borrow()?.size;
        let has_output = adapter.inner().borrow()?.has_output;
        if (pixels.is_null() && count != 0) || (!pixels.is_null() && count != w * h) {
            return Err(invalid("invalid output size"));
        }
        if adapter.inner().refs.load(Acquire) != 1 {
            return Ok(PENDING);
        }
        let Some((mut gpu, progress)) = adapter.finish()? else {
            return Ok(PENDING);
        };
        drop(slot.take());
        if let Some(result) = progress.latest {
            result?;
        }
        if !pixels.is_null() {
            if !has_output || progress.rendered == 0 || gpu.size() != [w, h] {
                return Err(invalid("no rendered frame"));
            }
            let data = gpu.pixels()?;
            if data.len() != count as usize {
                return Err(invalid("output size changed"));
            }
            // SAFETY: GPU dimensions match the validated caller array.
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), pixels, data.len());
            }
        }
        Ok(0)
    })
}
static API: DeviceApi = DeviceApi {
    bytes: size_of::<DeviceApi>() as u32,
    open,
    poll,
    stop,
    finish,
};
#[unsafe(no_mangle)]
pub extern "C" fn SampD3D9V1() -> *const DeviceApi {
    &API
}
