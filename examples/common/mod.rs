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
    hidden_window_size(128, 64)
}
pub fn hidden_window_size(width: i32, height: i32) -> Window {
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
            width,
            height,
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
        let mut source = device.GetRenderTarget(0)?;
        let mut desc = D3DSURFACE_DESC::default();
        source.GetDesc(&mut desc)?;
        let (w, h) = (desc.Width, desc.Height);
        assert_eq!(desc.Format, D3DFMT_A8R8G8B8);
        assert!((1..=8192).contains(&w) && (1..=8192).contains(&h));
        if desc.MultiSampleType != D3DMULTISAMPLE_NONE {
            let mut color = None;
            device.CreateRenderTarget(
                w,
                h,
                desc.Format,
                D3DMULTISAMPLE_NONE,
                0,
                false,
                &mut color,
                null_mut(),
            )?;
            let color = color.unwrap();
            device.StretchRect(&source, null(), &color, null(), D3DTEXF_NONE)?;
            source = color;
        }
        let mut copy = None;
        device.CreateOffscreenPlainSurface(
            w,
            h,
            D3DFMT_A8R8G8B8,
            D3DPOOL_SYSTEMMEM,
            &mut copy,
            null_mut(),
        )?;
        let copy = copy.unwrap();
        device.GetRenderTargetData(&source, &copy)?;
        let mut pixels = vec![[0u8; 4]; (w * h) as usize];
        let mut map = D3DLOCKED_RECT::default();
        copy.LockRect(&mut map, null(), D3DLOCK_READONLY as u32)?;
        assert!(
            map.Pitch >= (w * 4) as i32
                && !map.pBits.is_null()
                && i64::from(map.Pitch) * i64::from(h) <= isize::MAX as i64
        );
        for (y, row) in pixels.chunks_exact_mut(w as usize).enumerate() {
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

pub fn device9(window: HWND) -> windows::core::Result<IDirect3DDevice9> {
    device9_mode(window, [128, 64], D3DMULTISAMPLE_NONE)
}
pub fn device9_mode(
    window: HWND,
    size: [u32; 2],
    mode: D3DMULTISAMPLE_TYPE,
) -> windows::core::Result<IDirect3DDevice9> {
    // SAFETY: the caller holds its own hidden test window on this thread.
    unsafe {
        let d3d = Direct3DCreate9(D3D_SDK_VERSION).expect("D3D9 runtime");
        let mut settings = D3DPRESENT_PARAMETERS {
            BackBufferWidth: size[0],
            BackBufferHeight: size[1],
            MultiSampleType: mode,
            BackBufferFormat: D3DFMT_A8R8G8B8,
            BackBufferCount: 1,
            hDeviceWindow: window,
            Windowed: true.into(),
            SwapEffect: D3DSWAPEFFECT_DISCARD,
            PresentationInterval: D3DPRESENT_INTERVAL_IMMEDIATE as u32,
            ..Default::default()
        };
        let mut device = None;
        d3d.CreateDevice(
            0,
            D3DDEVTYPE_HAL,
            window,
            D3DCREATE_HARDWARE_VERTEXPROCESSING as u32,
            &mut settings,
            &mut device,
        )?;
        Ok(device.unwrap())
    }
}

pub const SCREEN: u32 = D3DFVF_XYZRHW | D3DFVF_DIFFUSE | D3DFVF_TEX1;

pub fn screen_vertices() -> Vec<u8> {
    let mut out = Vec::new();
    for (x, y, color) in [
        (12.5f32, 8.5f32, 0xffff0000u32),
        (109.5, 8.5, 0xff00ff00),
        (109.5, 47.5, 0xff0000ff),
        (12.5, 47.5, 0xffe6d5bd),
    ] {
        for value in [
            x.to_bits(),
            y.to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            color,
            0,
            0,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    out
}

pub fn reference_image(window: HWND, vertices: &[u8]) -> windows::core::Result<Vec<[u8; 4]>> {
    use std::ptr::null;
    assert_eq!(vertices.len(), 4 * 28);
    // SAFETY: the hardware test owns the hidden window, device and complete FVF
    // records. All D3D9 operations run on the window thread.
    unsafe {
        let device = device9(window)?;
        device.SetFVF(SCREEN)?;
        device.SetRenderState(D3DRS_LIGHTING, 0)?;
        device.SetRenderState(D3DRS_CULLMODE, D3DCULL_NONE.0 as u32)?;
        device.SetRenderState(D3DRS_ZENABLE, 0)?;
        device.SetTextureStageState(0, D3DTSS_COLOROP, D3DTOP_SELECTARG1.0 as u32)?;
        device.SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_DIFFUSE)?;
        device.SetTextureStageState(0, D3DTSS_ALPHAOP, D3DTOP_SELECTARG1.0 as u32)?;
        device.SetTextureStageState(0, D3DTSS_ALPHAARG1, D3DTA_DIFFUSE)?;
        device.Clear(0, null(), D3DCLEAR_TARGET as u32, 0xff000000, 1., 0)?;
        device.BeginScene()?;
        device.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, vertices.as_ptr().cast(), 28)?;
        device.EndScene()?;
        read_back_buffer(&device)
    }
}

pub fn begin_native(device: &IDirect3DDevice9) {
    // SAFETY: this test maintains a valid single-threaded scene on its own device.
    unsafe {
        device.SetFVF(SCREEN).unwrap();
        device.SetRenderState(D3DRS_LIGHTING, 0).unwrap();
        device
            .SetRenderState(D3DRS_CULLMODE, D3DCULL_NONE.0 as u32)
            .unwrap();
        device.SetRenderState(D3DRS_ZENABLE, 0).unwrap();
        device
            .SetTextureStageState(0, D3DTSS_COLOROP, D3DTOP_SELECTARG1.0 as u32)
            .unwrap();
        device
            .SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_DIFFUSE)
            .unwrap();
        device
            .SetTextureStageState(0, D3DTSS_ALPHAOP, D3DTOP_SELECTARG1.0 as u32)
            .unwrap();
        device
            .SetTextureStageState(0, D3DTSS_ALPHAARG1, D3DTA_DIFFUSE)
            .unwrap();
        device
            .Clear(
                0,
                std::ptr::null(),
                D3DCLEAR_TARGET as u32,
                0xff000000,
                1.,
                0,
            )
            .unwrap();
        device.BeginScene().unwrap();
    }
}

pub fn tiles(device: &IDirect3DDevice9, change: bool) {
    begin_native(device);
    for row in 0..16u32 {
        for col in 0..32u32 {
            let rgba = if change && col == 3 && row == 9 {
                0xff243960
            } else {
                0xff0000cf | ((col * 8) << 16) | ((row * 16) << 8)
            };
            let quad = [[0, 0], [4, 0], [4, 4], [0, 4]].map(|[dx, dy]| {
                let x = (col * 4 + dx) as f32 - 0.5;
                let y = (row * 4 + dy) as f32 - 0.5;
                [
                    x.to_bits(),
                    y.to_bits(),
                    0.25f32.to_bits(),
                    1f32.to_bits(),
                    rgba,
                    0,
                    0,
                ]
            });
            // SAFETY: the four complete 28-byte vertices are live through DrawPrimitiveUP.
            unsafe {
                device
                    .DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, quad.as_ptr().cast(), 28)
                    .unwrap();
            }
        }
    }
    unsafe {
        device.EndScene().unwrap();
    }
}
