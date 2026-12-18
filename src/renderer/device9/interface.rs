//! An owned Direct3D 9 front end. All dispatch slots use the SDK types. The
//! host chooses this interface explicitly. The original device is never edited.
#![allow(non_snake_case)]
use super::{Device, RawDraw, buffers, textures};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, HANDLE, HWND, POINT, RECT, S_OK};
use windows::Win32::Graphics::{
    Direct3D9::*,
    Gdi::{PALETTEENTRY, RGNDATA},
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};
use windows_numerics::Matrix4x4;

unsafe extern "system" fn query(
    this: *mut c_void,
    id: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if id.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: COM supplies a live interface and a writable result slot.
    unsafe {
        *out = ptr::null_mut();
        if *id != IUnknown::IID && *id != IDirect3DDevice9::IID {
            return E_NOINTERFACE;
        }
        add_ref(this);
        *out = this;
    }
    S_OK
}
unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: the caller holds at least one valid reference to our device.
    unsafe { (*this.cast::<Device>()).refs.fetch_add(1, Relaxed) + 1 }
}
unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: the last COM release exclusively reclaims the original allocation.
    let left = unsafe { (*this.cast::<Device>()).refs.fetch_sub(1, Release) - 1 };
    if left == 0 {
        std::sync::atomic::fence(Acquire);
        unsafe {
            drop(Box::from_raw(this.cast::<Device>()));
        }
    }
    left
}

pub(super) enum Access {
    Source,
    Read,
    Depth,
    Write,
    Native,
}

macro_rules! device_table {
    (
        plain {$( $plain:ident ($($a:ident:$t:ty),*) -> $value:ty; )*}
        barrier {$( $access:ident $barrier:ident ($($b:ident:$u:ty),*) -> HRESULT; )*}
        special {$( $special:ident; )*}
    )=>{
        pub(super) static METHODS: IDirect3DDevice9_Vtbl=IDirect3DDevice9_Vtbl{
            base__:IUnknown_Vtbl{QueryInterface:query,AddRef:add_ref,Release:release},
            $($plain,)* $($barrier,)* $($special,)*
        };
        $(
            unsafe extern "system" fn $plain(this:*mut c_void,$($a:$t),*)->$value {
                // SAFETY: one-for-one forwarding with the native interface as this.
                unsafe{
                    let proxy=&*this.cast::<Device>();
                    // A forwarded call ends a run of pose-only changes.
                    proxy.replay_changed.store(true, Relaxed);
                    let inner=&proxy.native;
                    (inner.vtable().$plain)(inner.as_raw(),$($a),*)
                }
            }
        )*
        $(
            unsafe extern "system" fn $barrier(this:*mut c_void,$($b:$u),*)->HRESULT {
                // SAFETY: readback, target changes and unhandled rendering commands
                // must first see every deferred draw in the original order.
                unsafe{
                    let proxy=&*this.cast::<Device>();
                    if let Err(e)=proxy.fallback(stringify!($barrier),Access::$access){return e.code();}
                    let inner=&proxy.native;
                    (inner.vtable().$barrier)(inner.as_raw(),$($b),*)
                }
            }
        )*
    }
}

device_table! {
plain {
    TestCooperativeLevel() -> HRESULT;
    GetAvailableTextureMem() -> u32;
    EvictManagedResources() -> HRESULT;
    GetDirect3D(a: *mut *mut c_void) -> HRESULT;
    GetDeviceCaps(a: *mut D3DCAPS9) -> HRESULT;
    GetDisplayMode(a: u32, b: *mut D3DDISPLAYMODE) -> HRESULT;
    GetCreationParameters(a: *mut D3DDEVICE_CREATION_PARAMETERS) -> HRESULT;
    SetCursorProperties(a: u32, b: u32, c: *mut c_void) -> HRESULT;
    SetCursorPosition(a: i32, b: i32, c: u32) -> ();
    ShowCursor(a: BOOL) -> BOOL;
    GetNumberOfSwapChains() -> u32;
    GetRasterStatus(a: u32, b: *mut D3DRASTER_STATUS) -> HRESULT;
    SetDialogBoxMode(a: BOOL) -> HRESULT;
    SetGammaRamp(a: u32, b: u32, c: *const D3DGAMMARAMP) -> ();
    GetGammaRamp(a: u32, b: *mut D3DGAMMARAMP) -> ();
    CreateVolumeTexture(a: u32, b: u32, c: u32, d: u32, e: u32, f: D3DFORMAT, g: D3DPOOL, h: *mut *mut c_void, i: *mut HANDLE) -> HRESULT;
    CreateCubeTexture(a: u32, b: u32, c: u32, d: D3DFORMAT, e: D3DPOOL, f: *mut *mut c_void, g: *mut HANDLE) -> HRESULT;
    CreateRenderTarget(a: u32, b: u32, c: D3DFORMAT, d: D3DMULTISAMPLE_TYPE, e: u32, f: BOOL, g: *mut *mut c_void, h: *mut HANDLE) -> HRESULT;
    CreateDepthStencilSurface(a: u32, b: u32, c: D3DFORMAT, d: D3DMULTISAMPLE_TYPE, e: u32, f: BOOL, g: *mut *mut c_void, h: *mut HANDLE) -> HRESULT;
    CreateOffscreenPlainSurface(a: u32, b: u32, c: D3DFORMAT, d: D3DPOOL, e: *mut *mut c_void, f: *mut HANDLE) -> HRESULT;
    GetTransform(a: D3DTRANSFORMSTATETYPE, b: *mut Matrix4x4) -> HRESULT;
    MultiplyTransform(a: D3DTRANSFORMSTATETYPE, b: *const Matrix4x4) -> HRESULT;
    SetViewport(a: *const D3DVIEWPORT9) -> HRESULT;
    GetViewport(a: *mut D3DVIEWPORT9) -> HRESULT;
    SetMaterial(a: *const D3DMATERIAL9) -> HRESULT;
    GetMaterial(a: *mut D3DMATERIAL9) -> HRESULT;
    SetLight(a: u32, b: *const D3DLIGHT9) -> HRESULT;
    GetLight(a: u32, b: *mut D3DLIGHT9) -> HRESULT;
    GetLightEnable(a: u32, b: *mut BOOL) -> HRESULT;
    SetClipPlane(a: u32, b: *const f32) -> HRESULT;
    GetClipPlane(a: u32, b: *mut f32) -> HRESULT;
    SetRenderState(a: D3DRENDERSTATETYPE, b: u32) -> HRESULT;
    GetRenderState(a: D3DRENDERSTATETYPE, b: *mut u32) -> HRESULT;
    CreateStateBlock(a: D3DSTATEBLOCKTYPE, b: *mut *mut c_void) -> HRESULT;
    EndStateBlock(a: *mut *mut c_void) -> HRESULT;
    SetClipStatus(a: *const D3DCLIPSTATUS9) -> HRESULT;
    GetClipStatus(a: *mut D3DCLIPSTATUS9) -> HRESULT;
    GetTextureStageState(a: u32, b: D3DTEXTURESTAGESTATETYPE, c: *mut u32) -> HRESULT;
    SetTextureStageState(a: u32, b: D3DTEXTURESTAGESTATETYPE, c: u32) -> HRESULT;
    GetSamplerState(a: u32, b: D3DSAMPLERSTATETYPE, c: *mut u32) -> HRESULT;
    SetSamplerState(a: u32, b: D3DSAMPLERSTATETYPE, c: u32) -> HRESULT;
    ValidateDevice(a: *mut u32) -> HRESULT;
    SetPaletteEntries(a: u32, b: *const PALETTEENTRY) -> HRESULT;
    GetPaletteEntries(a: u32, b: *mut PALETTEENTRY) -> HRESULT;
    SetCurrentTexturePalette(a: u32) -> HRESULT;
    GetCurrentTexturePalette(a: *mut u32) -> HRESULT;
    SetScissorRect(a: *const RECT) -> HRESULT;
    GetScissorRect(a: *mut RECT) -> HRESULT;
    GetSoftwareVertexProcessing() -> BOOL;
    SetNPatchMode(a: f32) -> HRESULT;
    GetNPatchMode() -> f32;
    CreateVertexDeclaration(a: *const D3DVERTEXELEMENT9, b: *mut *mut c_void) -> HRESULT;
    SetVertexDeclaration(a: *mut c_void) -> HRESULT;
    GetVertexDeclaration(a: *mut *mut c_void) -> HRESULT;
    SetFVF(a: u32) -> HRESULT;
    GetFVF(a: *mut u32) -> HRESULT;
    CreateVertexShader(a: *const u32, b: *mut *mut c_void) -> HRESULT;
    SetVertexShader(a: *mut c_void) -> HRESULT;
    GetVertexShader(a: *mut *mut c_void) -> HRESULT;
    SetVertexShaderConstantF(a: u32, b: *const f32, c: u32) -> HRESULT;
    GetVertexShaderConstantF(a: u32, b: *mut f32, c: u32) -> HRESULT;
    SetVertexShaderConstantI(a: u32, b: *const i32, c: u32) -> HRESULT;
    GetVertexShaderConstantI(a: u32, b: *mut i32, c: u32) -> HRESULT;
    SetVertexShaderConstantB(a: u32, b: *const BOOL, c: u32) -> HRESULT;
    GetVertexShaderConstantB(a: u32, b: *mut BOOL, c: u32) -> HRESULT;
    SetStreamSourceFreq(a: u32, b: u32) -> HRESULT;
    GetStreamSourceFreq(a: u32, b: *mut u32) -> HRESULT;
    CreatePixelShader(a: *const u32, b: *mut *mut c_void) -> HRESULT;
    SetPixelShader(a: *mut c_void) -> HRESULT;
    GetPixelShader(a: *mut *mut c_void) -> HRESULT;
    SetPixelShaderConstantF(a: u32, b: *const f32, c: u32) -> HRESULT;
    GetPixelShaderConstantF(a: u32, b: *mut f32, c: u32) -> HRESULT;
    SetPixelShaderConstantI(a: u32, b: *const i32, c: u32) -> HRESULT;
    GetPixelShaderConstantI(a: u32, b: *mut i32, c: u32) -> HRESULT;
    SetPixelShaderConstantB(a: u32, b: *const BOOL, c: u32) -> HRESULT;
    GetPixelShaderConstantB(a: u32, b: *mut BOOL, c: u32) -> HRESULT;
    DeletePatch(a: u32) -> HRESULT;
}
barrier {
    Native CreateAdditionalSwapChain(a: *mut D3DPRESENT_PARAMETERS, b: *mut *mut c_void) -> HRESULT;
    Native GetSwapChain(a: u32, b: *mut *mut c_void) -> HRESULT;
    Source GetBackBuffer(a: u32, b: u32, c: D3DBACKBUFFER_TYPE, d: *mut *mut c_void) -> HRESULT;
    Write UpdateSurface(a: *mut c_void, b: *const RECT, c: *mut c_void, d: *const POINT) -> HRESULT;
    Read GetRenderTargetData(a: *mut c_void, b: *mut c_void) -> HRESULT;
    Native GetFrontBufferData(a: u32, b: *mut c_void) -> HRESULT;
    Write ColorFill(a: *mut c_void, b: *const RECT, c: u32) -> HRESULT;
    Source GetRenderTarget(a: u32, b: *mut *mut c_void) -> HRESULT;
    Depth SetDepthStencilSurface(a: *mut c_void) -> HRESULT;
    Read GetDepthStencilSurface(a: *mut *mut c_void) -> HRESULT;
    Native BeginStateBlock() -> HRESULT;
    Native SetSoftwareVertexProcessing(a: BOOL) -> HRESULT;
    Native DrawRectPatch(a: u32, b: *const f32, c: *const D3DRECTPATCH_INFO) -> HRESULT;
    Native DrawTriPatch(a: u32, b: *const f32, c: *const D3DTRIPATCH_INFO) -> HRESULT;
    Native CreateQuery(a: D3DQUERYTYPE, b: *mut *mut c_void) -> HRESULT;
}
special {
    StretchRect;
    SetRenderTarget;
    CreateTexture;
    GetTexture;
    SetTexture;
    UpdateTexture;
    SetTransform;
    LightEnable;
    CreateVertexBuffer;
    CreateIndexBuffer;
    SetStreamSource;
    GetStreamSource;
    SetIndices;
    GetIndices;
    ProcessVertices;
    BeginScene;
    EndScene;
    Clear;
    Present;
    DrawPrimitiveUP;
    DrawIndexedPrimitiveUP;
    DrawPrimitive;
    DrawIndexedPrimitive;
    Reset;
}
}

unsafe extern "system" fn CreateTexture(
    this: *mut c_void,
    w: u32,
    h: u32,
    levels: u32,
    usage: u32,
    fmt: D3DFORMAT,
    pool: D3DPOOL,
    out: *mut *mut c_void,
    shared: *mut HANDLE,
) -> HRESULT {
    // SAFETY: publish a front end only after successful native creation.
    unsafe {
        let device = &*this.cast::<Device>();
        device.replay_changed.store(true, Relaxed);
        let d = &device.native;
        let hr =
            (d.vtable().CreateTexture)(d.as_raw(), w, h, levels, usage, fmt, pool, out, shared);
        let dynamic = pool == D3DPOOL_DEFAULT && usage == D3DUSAGE_DYNAMIC as u32;
        if hr.is_ok()
            && (dynamic
                || (usage == 0 && pool == D3DPOOL_MANAGED)
                || (pool == D3DPOOL_DEFAULT
                    && usage == D3DUSAGE_RENDERTARGET as u32
                    && levels == 1
                    && matches!(fmt, D3DFMT_A8R8G8B8 | D3DFMT_X8R8G8B8)))
            && shared.is_null()
            && w <= 4096
            && h <= 4096
        {
            textures::create(this, out, dynamic);
        }
        hr
    }
}

unsafe extern "system" fn StretchRect(
    this: *mut c_void,
    source: *mut c_void,
    from: *const RECT,
    dest: *mut c_void,
    to: *const RECT,
    filter: D3DTEXTUREFILTERTYPE,
) -> HRESULT {
    // SAFETY: all borrowed interfaces and optional rectangles are supplied
    // by the D3D9 caller for the duration of this synchronous method.
    let proxy = unsafe { &*this.cast::<Device>() };
    let mut state = match proxy.borrow() {
        Ok(s) => s,
        Err(e) => return e.code(),
    };
    proxy.replay_changed.store(true, Relaxed);
    let native = &proxy.native;
    let snapshot = if state.scene {
        None
    } else {
        unsafe { IDirect3DSurface9::from_raw_borrowed(&source) }
            .zip(unsafe { IDirect3DSurface9::from_raw_borrowed(&dest) })
            .and_then(|(src, dst)| {
                state.targets.capture(
                    proxy,
                    state.batch.as_ref(),
                    (
                        src,
                        (!from.is_null()).then(|| unsafe { from.read_unaligned() }),
                    ),
                    (dst, (!to.is_null()).then(|| unsafe { to.read_unaligned() })),
                    filter,
                )
            })
    };
    if let Some(batch) = &state.batch
        && snapshot
            .as_ref()
            .is_none_or(|copy| copy.needs_replay(batch))
    {
        state.batch = match state.sync_native(native) {
            Ok(b) => b,
            Err(e) => return e.code(),
        };
    }
    let hr =
        unsafe { (native.vtable().StretchRect)(native.as_raw(), source, from, dest, to, filter) };
    if hr.is_ok()
        && let Some(copy) = snapshot
    {
        if let Some(batch) = &mut state.batch {
            copy.commit(batch);
        } else {
            state.targets.before_scene(copy);
        }
        state.native_reason = None;
    } else {
        state.targets.forget();
        state.native_reason = Some("StretchRect");
        if let Err(e) = state.flush(native) {
            return e.code();
        }
    }
    hr
}

unsafe extern "system" fn SetRenderTarget(
    this: *mut c_void,
    index: u32,
    surface: *mut c_void,
) -> HRESULT {
    let proxy = unsafe { &*this.cast::<Device>() };
    let mut state = match proxy.borrow() {
        Ok(s) => s,
        Err(e) => return e.code(),
    };
    proxy.replay_changed.store(true, Relaxed);
    let native = &proxy.native;
    let recorded = if index == 0 && state.batch.as_ref().is_some_and(|b| b.offscreen.is_some()) {
        state.batch.take()
    } else {
        if state.batch.is_some() {
            state.native_reason = Some("SetRenderTarget");
        }
        if let Err(e) = state.flush(native) {
            return e.code();
        }
        None
    };
    // SAFETY: the owner supplies the same native reference (or null for
    // secondary outputs). Only publish a pass after a successful switch.
    let hr = unsafe { (native.vtable().SetRenderTarget)(native.as_raw(), index, surface) };
    if hr.is_ok() && (1..4).contains(&index) {
        if surface.is_null() {
            state.extra_outputs &= !(1 << index);
        } else {
            state.extra_outputs |= 1 << index;
        }
    }
    if hr.is_ok()
        && index == 0
        && let Some(next) = unsafe { IDirect3DSurface9::from_raw_borrowed(&surface) }
    {
        state.targets.switched(recorded, next);
    } else {
        state.targets.forget();
    }
    hr
}

unsafe extern "system" fn GetTexture(
    this: *mut c_void,
    stage: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        let device = &*this.cast::<Device>();
        device.replay_changed.store(true, Relaxed);
        let d = &device.native;
        let hr = (d.vtable().GetTexture)(d.as_raw(), stage, out);
        if hr.is_ok() {
            device.textures.wrap_result(out);
        }
        hr
    }
}

unsafe extern "system" fn SetTexture(
    this: *mut c_void,
    stage: u32,
    texture: *mut c_void,
) -> HRESULT {
    unsafe {
        let device = &*this.cast::<Device>();
        device.replay_changed.store(true, Relaxed);
        let d = &device.native;
        (d.vtable().SetTexture)(d.as_raw(), stage, textures::native(texture, false).0)
    }
}

unsafe extern "system" fn UpdateTexture(
    this: *mut c_void,
    source: *mut c_void,
    dest: *mut c_void,
) -> HRESULT {
    unsafe {
        let device = &*this.cast::<Device>();
        // A dynamic destination is never a render target. Earlier draws keep
        // immutable texture versions, so a system-memory upload can run now.
        let (dest, dynamic) = textures::native(dest, true);
        if !dynamic && let Err(e) = device.fallback("UpdateTexture", Access::Write) {
            return e.code();
        }
        let d = &device.native;
        (d.vtable().UpdateTexture)(d.as_raw(), textures::native(source, false).0, dest)
    }
}

unsafe extern "system" fn SetTransform(
    this: *mut c_void,
    slot: D3DTRANSFORMSTATETYPE,
    value: *const Matrix4x4,
) -> HRESULT {
    // SAFETY: forward the same matrix. Only the world palette is saved
    // separately for each pose. View and projection require a fresh block.
    unsafe {
        let proxy = &*this.cast::<Device>();
        if !(256..512).contains(&slot.0) {
            proxy.replay_changed.store(true, Relaxed);
        }
        let native = &proxy.native;
        (native.vtable().SetTransform)(native.as_raw(), slot, value)
    }
}

unsafe extern "system" fn LightEnable(this: *mut c_void, slot: u32, enabled: BOOL) -> HRESULT {
    // A caller may use a sparse light index unrelated to MaxActiveLights.
    let proxy = unsafe { &*this.cast::<Device>() };
    proxy.replay_changed.store(true, Relaxed);
    let native = &proxy.native;
    let mut state = match proxy.borrow() {
        Ok(s) => s,
        Err(e) => return e.code(),
    };
    let hr = unsafe { (native.vtable().LightEnable)(native.as_raw(), slot, enabled) };
    if hr.is_ok() && enabled.as_bool() {
        state.lights.track(slot);
    }
    hr
}

unsafe extern "system" fn BeginScene(this: *mut c_void) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    let native = &device.native;
    let hr = unsafe { (native.vtable().BeginScene)(native.as_raw()) };
    if hr.is_ok() {
        device.scene(true);
    }
    hr
}
unsafe extern "system" fn EndScene(this: *mut c_void) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    let native = &device.native;
    let hr = unsafe { (native.vtable().EndScene)(native.as_raw()) };
    if hr.is_ok() {
        device.scene(false);
    }
    hr
}
unsafe extern "system" fn Reset(this: *mut c_void, params: *mut D3DPRESENT_PARAMETERS) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    if let Err(e) = device.begin_reset() {
        return e.code();
    }
    let native = &device.native;
    // Reset may dispatch messages. No borrow of the adapter crosses this call.
    let hr = unsafe { (native.vtable().Reset)(native.as_raw(), params) };
    device.end_reset(hr.is_ok());
    hr
}
unsafe extern "system" fn Clear(
    this: *mut c_void,
    n: u32,
    rects: *const D3DRECT,
    flags: u32,
    color: u32,
    depth: f32,
    stencil: u32,
) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    let native = &device.native;
    let eligible = ((n == 0 && rects.is_null()) || (n == 1 && !rects.is_null()))
        && flags != 0
        && flags & !((D3DCLEAR_TARGET | D3DCLEAR_ZBUFFER | D3DCLEAR_STENCIL) as u32) == 0
        && (flags & D3DCLEAR_ZBUFFER as u32 == 0 || (0.0..=1.0).contains(&depth));
    // SAFETY: for one rectangle the D3D9 caller supplies a readable D3DRECT
    // through the return of Clear. All other rectangle lists stay native.
    let area = (eligible && n == 1).then(|| unsafe { rects.read_unaligned() });
    let forward = || unsafe {
        (native.vtable().Clear)(native.as_raw(), n, rects, flags, color, depth, stencil)
    };
    if eligible
        && flags & D3DCLEAR_TARGET as u32 == 0
        && let Some(hr) = device.subpass(area, flags, depth, stencil, forward)
    {
        return hr;
    }
    let previous = match device.before_clear() {
        Ok(batch) => batch,
        Err(e) => return e.code(),
    };
    let hr = forward();
    if hr.is_ok() && eligible {
        device.clear(color, flags, depth, stencil, area, previous);
    }
    hr
}
unsafe extern "system" fn Present(
    this: *mut c_void,
    source: *const RECT,
    dest: *const RECT,
    window: HWND,
    region: *const RGNDATA,
) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    let full = source.is_null()
        && dest.is_null()
        && region.is_null()
        && (window.0.is_null() || window == device.output_window);
    match device.present(full) {
        Err(e) => e.code(),
        Ok(true) => S_OK,
        Ok(false) => {
            let native = &device.native;
            unsafe { (native.vtable().Present)(native.as_raw(), source, dest, window, region) }
        }
    }
}

unsafe extern "system" fn DrawPrimitiveUP(
    this: *mut c_void,
    kind: D3DPRIMITIVETYPE,
    n: u32,
    vertices: *const c_void,
    stride: u32,
) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    // SAFETY: the caller supplies the same contiguous records required by D3D9.
    let packet = RawDraw::Immediate {
        kind,
        n,
        vertices,
        stride,
        indexed: None,
    };
    match unsafe { device.record(packet) } {
        Err(e) => e.code(),
        Ok(true) => S_OK,
        Ok(false) => {
            let native = &device.native;
            device.native_draw(unsafe {
                (native.vtable().DrawPrimitiveUP)(native.as_raw(), kind, n, vertices, stride)
            })
        }
    }
}
unsafe extern "system" fn DrawIndexedPrimitiveUP(
    this: *mut c_void,
    kind: D3DPRIMITIVETYPE,
    first: u32,
    count: u32,
    n: u32,
    indices: *const c_void,
    format: D3DFORMAT,
    vertices: *const c_void,
    stride: u32,
) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    let packet = RawDraw::Immediate {
        kind,
        n,
        vertices,
        stride,
        indexed: Some((first, count, indices, format)),
    };
    match unsafe { device.record(packet) } {
        Err(e) => e.code(),
        Ok(true) => S_OK,
        Ok(false) => {
            let native = &device.native;
            device.native_draw(unsafe {
                (native.vtable().DrawIndexedPrimitiveUP)(
                    native.as_raw(),
                    kind,
                    first,
                    count,
                    n,
                    indices,
                    format,
                    vertices,
                    stride,
                )
            })
        }
    }
}

macro_rules! create_buffer {
    ($name:ident,$arg:ty,$wrap:ident) => {
        unsafe extern "system" fn $name(
            this: *mut c_void,
            len: u32,
            usage: u32,
            fmt: $arg,
            pool: D3DPOOL,
            out: *mut *mut c_void,
            shared: *mut HANDLE,
        ) -> HRESULT {
            // SAFETY: the original factory owns parameter validation. Only replace
            // successful local results, leaving shared or external buffers native.
            unsafe {
                let native = &(*this.cast::<Device>()).native;
                let hr =
                    (native.vtable().$name)(native.as_raw(), len, usage, fmt, pool, out, shared);
                if hr.is_ok() && usage & D3DUSAGE_WRITEONLY as u32 != 0 && shared.is_null() {
                    buffers::$wrap(this, len, out);
                }
                hr
            }
        }
    };
}
create_buffer!(CreateVertexBuffer, u32, vertex_buffer);
create_buffer!(CreateIndexBuffer, D3DFORMAT, index_buffer);

unsafe extern "system" fn SetStreamSource(
    this: *mut c_void,
    stream: u32,
    source: *mut c_void,
    offset: u32,
    stride: u32,
) -> HRESULT {
    unsafe {
        let d = &(*this.cast::<Device>()).native;
        let source = match buffers::vertex_native(source, false) {
            Ok(p) => p,
            Err(e) => return e.code(),
        };
        (d.vtable().SetStreamSource)(d.as_raw(), stream, source, offset, stride)
    }
}
unsafe extern "system" fn GetStreamSource(
    this: *mut c_void,
    stream: u32,
    out: *mut *mut c_void,
    offset: *mut u32,
    stride: *mut u32,
) -> HRESULT {
    unsafe {
        let device = &*this.cast::<Device>();
        let d = &device.native;
        let hr = (d.vtable().GetStreamSource)(d.as_raw(), stream, out, offset, stride);
        if hr.is_ok() {
            device.buffers.wrap_result::<IDirect3DVertexBuffer9>(out)
        }
        hr
    }
}
unsafe extern "system" fn SetIndices(this: *mut c_void, source: *mut c_void) -> HRESULT {
    unsafe {
        let d = &(*this.cast::<Device>()).native;
        let source = match buffers::index_native(source, false) {
            Ok(p) => p,
            Err(e) => return e.code(),
        };
        (d.vtable().SetIndices)(d.as_raw(), source)
    }
}
unsafe extern "system" fn GetIndices(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        let device = &*this.cast::<Device>();
        let d = &device.native;
        let hr = (d.vtable().GetIndices)(d.as_raw(), out);
        if hr.is_ok() {
            device.buffers.wrap_result::<IDirect3DIndexBuffer9>(out)
        }
        hr
    }
}

unsafe extern "system" fn ProcessVertices(
    this: *mut c_void,
    source: u32,
    start: u32,
    count: u32,
    buffer: *mut c_void,
    declaration: *mut c_void,
    flags: u32,
) -> HRESULT {
    // SAFETY: the device can overwrite vertices without a CPU Lock, so the
    // old staging bytes must no longer be used to prepare a future frame.
    unsafe {
        let device = &*this.cast::<Device>();
        if let Err(e) = device.fallback("ProcessVertices", Access::Native) {
            return e.code();
        }
        let d = &device.native;
        let dest = match buffers::vertex_native(buffer, true) {
            Ok(p) => p,
            Err(e) => return e.code(),
        };
        (d.vtable().ProcessVertices)(d.as_raw(), source, start, count, dest, declaration, flags)
    }
}
unsafe extern "system" fn DrawPrimitive(
    this: *mut c_void,
    kind: D3DPRIMITIVETYPE,
    start: u32,
    n: u32,
) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    let packet = RawDraw::Bound {
        kind,
        start,
        n,
        indexed: None,
    };
    match unsafe { device.record(packet) } {
        Err(e) => e.code(),
        Ok(true) => S_OK,
        Ok(false) => {
            let native = &device.native;
            device.native_draw(unsafe {
                (native.vtable().DrawPrimitive)(native.as_raw(), kind, start, n)
            })
        }
    }
}
unsafe extern "system" fn DrawIndexedPrimitive(
    this: *mut c_void,
    kind: D3DPRIMITIVETYPE,
    base: i32,
    min: u32,
    count: u32,
    start: u32,
    n: u32,
) -> HRESULT {
    let device = unsafe { &*this.cast::<Device>() };
    let packet = RawDraw::Bound {
        kind,
        start,
        n,
        indexed: Some((base, min, count)),
    };
    match unsafe { device.record(packet) } {
        Err(e) => e.code(),
        Ok(true) => S_OK,
        Ok(false) => {
            let native = &device.native;
            device.native_draw(unsafe {
                (native.vtable().DrawIndexedPrimitive)(
                    native.as_raw(),
                    kind,
                    base,
                    min,
                    count,
                    start,
                    n,
                )
            })
        }
    }
}
