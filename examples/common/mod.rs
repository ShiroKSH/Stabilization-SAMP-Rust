use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D9::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
pub struct Window(pub HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0.0);
        }
    }
}
pub fn hidden_window() -> Window {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: this test owns a hidden static window and dispatches its messages
    // on this thread until after DXGI releases the swap chain.
    let window = unsafe {
        CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            windows_sys::w!("Renderer test"),
            WS_POPUP,
            0,
            0,
            128,
            64,
            null_mut(),
            null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    };
    assert!(!window.is_null());
    Window(HWND(window))
}
pub fn device9ex(window: HWND) -> IDirect3DDevice9Ex {
    // SAFETY: the caller holds its own hidden test window on this thread.
    unsafe {
        let d3d = Direct3DCreate9Ex(D3D_SDK_VERSION).unwrap();
        let mut settings = D3DPRESENT_PARAMETERS {
            BackBufferWidth: 128,
            BackBufferHeight: 64,
            BackBufferCount: 1,
            BackBufferFormat: D3DFMT_A8R8G8B8,
            hDeviceWindow: window,
            Windowed: true.into(),
            SwapEffect: D3DSWAPEFFECT_DISCARD,
            PresentationInterval: D3DPRESENT_INTERVAL_IMMEDIATE as u32,
            ..Default::default()
        };
        let mut device = None;
        d3d.CreateDeviceEx(
            0,
            D3DDEVTYPE_HAL,
            window,
            D3DCREATE_HARDWARE_VERTEXPROCESSING as u32,
            &mut settings,
            std::ptr::null_mut(),
            &mut device,
        )
        .unwrap();
        device.unwrap()
    }
}
pub fn read_back_buffer(device: &IDirect3DDevice9) -> windows::core::Result<Vec<[u8; 4]>> {
    use std::ptr::{null, null_mut};
    // SAFETY: the capture surface has a fixed format and size, checked by
    // GetRenderTargetData. Its row pitch is checked before dereferencing.
    unsafe {
        let source = device.GetRenderTarget(0)?;
        let mut copy = None;
        device.CreateOffscreenPlainSurface(
            128,
            64,
            D3DFMT_A8R8G8B8,
            D3DPOOL_SYSTEMMEM,
            &mut copy,
            null_mut(),
        )?;
        let copy = copy.unwrap();
        device.GetRenderTargetData(&source, &copy)?;
        let mut pixels = vec![[0u8; 4]; 128 * 64];
        let mut map = D3DLOCKED_RECT::default();
        copy.LockRect(&mut map, null(), D3DLOCK_READONLY as u32)?;
        assert!(map.Pitch >= 512 && !map.pBits.is_null());
        for (y, row) in pixels.chunks_exact_mut(128).enumerate() {
            let line = map.pBits.cast::<u8>().add(y * map.Pitch as usize);
            for (x, dest) in row.iter_mut().enumerate() {
                let [b, g, r, a] = line.cast::<[u8; 4]>().add(x).read_unaligned();
                *dest = [r, g, b, a];
            }
        }
        copy.UnlockRect()?;
        Ok(pixels)
    }
}
