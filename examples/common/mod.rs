use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D9::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
pub mod copies;
pub mod dynamic_map;
pub mod effects;
pub mod lines;
pub mod masks;
pub mod palette;
pub mod shader_depth;
pub mod sprites;
pub mod stencil;
pub mod targets;
pub mod viewports;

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

pub fn reset_sequence(d: &IDirect3DDevice9) {
    let mut original = D3DPRESENT_PARAMETERS::default();
    let points = screen_vertices();
    // SAFETY: this test owns the primary window, device and all back buffer
    // references. Reset mutates its argument even when given a fixed size.
    unsafe {
        d.GetSwapChain(0)
            .unwrap()
            .GetPresentParameters(&mut original)
            .unwrap();
        let draw = || {
            begin_native(d);
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                .unwrap();
            d.EndScene().unwrap();
            d.Present(
                std::ptr::null(),
                std::ptr::null(),
                original.hDeviceWindow,
                std::ptr::null(),
            )
            .unwrap();
        };
        for _ in 0..3 {
            let mut repeat = original;
            d.Reset(&mut repeat).unwrap();
        }
        draw();
        let buffer = d.GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO).unwrap();
        let mut repeat = original;
        assert!(d.Reset(&mut repeat).is_err());
        drop(buffer);
        let mut changed = D3DPRESENT_PARAMETERS {
            BackBufferWidth: 256,
            BackBufferHeight: 128,
            PresentationInterval: D3DPRESENT_INTERVAL_ONE as u32,
            ..original
        };
        d.Reset(&mut changed).unwrap();
        draw();
        let mut final_mode = original;
        d.Reset(&mut final_mode).unwrap();
        draw();
    }
}

pub fn device9_mode(
    window: HWND,
    size: [u32; 2],
    mode: D3DMULTISAMPLE_TYPE,
) -> windows::core::Result<IDirect3DDevice9> {
    device9_processing(
        window,
        size,
        mode,
        D3DCREATE_HARDWARE_VERTEXPROCESSING as u32,
    )
}
pub fn device9_processing(
    window: HWND,
    size: [u32; 2],
    mode: D3DMULTISAMPLE_TYPE,
    processing: u32,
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
            processing,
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
    tile_grid(device, change, 0, false);
}

pub fn tile_grid(device: &IDirect3DDevice9, change: bool, phase: u32, world: bool) {
    begin_native(device);
    if world {
        unsafe {
            device
                .SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE | D3DFVF_TEX1)
                .unwrap()
        }
    }
    for row in 0..16u32 {
        for col in 0..32u32 {
            let rgba = if change && col == 3 && row == 9 {
                0xff243960
            } else {
                0xff0000cf | ((col * 8) << 16) | ((row * 16) << 8)
            };
            let rgba = rgba ^ (phase & 255);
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
                if world {
                    let model = quad.map(|[x, y, z, _, color, u, v]| {
                        [
                            (f32::from_bits(x) / 64. - 1.).to_bits(),
                            (1. - f32::from_bits(y) / 32.).to_bits(),
                            z,
                            color,
                            u,
                            v,
                        ]
                    });
                    device
                        .DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, model.as_ptr().cast(), 24)
                        .unwrap();
                } else {
                    device
                        .DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, quad.as_ptr().cast(), 28)
                        .unwrap();
                }
            }
        }
    }
    unsafe {
        device.EndScene().unwrap();
    }
}

pub fn skin_groups(device: &IDirect3DDevice9) {
    posed_groups(device, 0.);
}

pub fn pose_sequence(device: &IDirect3DDevice9, mut check: impl FnMut(u64)) {
    use std::{ptr::null, time::Instant};
    let mut capture = Vec::new();
    let mut changed = Vec::new();
    let mut retained = Vec::new();
    for frame in 0..28 {
        let start = Instant::now();
        posed_groups(device, if (frame / 2) % 2 == 0 { 1. } else { 0. });
        let elapsed = start.elapsed().as_micros();
        let submit = Instant::now();
        unsafe {
            device
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let presented = submit.elapsed().as_micros();
        check(frame);
        if frame >= 4 {
            capture.push(elapsed);
            if frame % 2 == 0 {
                changed.push(presented);
            } else {
                retained.push(presented);
            }
        }
    }
    let median = |times: &mut [u128]| {
        times.sort_unstable();
        let middle = times.len() / 2;
        (times[middle - 1] + times[middle]) / 2
    };
    println!(
        "pose_sequence capture_us={} changed_us={} reused_us={}",
        median(&mut capture),
        median(&mut changed),
        median(&mut retained)
    );
}

fn posed_groups(device: &IDirect3DDevice9, offset: f32) {
    use windows_numerics::Matrix4x4;
    let mut triangles = Vec::with_capacity(16 * 16 * 6);
    for row in 0..16 {
        for col in 0..16 {
            for [dx, dy] in [[0, 0], [1, 0], [1, 1], [0, 0], [1, 1], [0, 1]] {
                let u = (col + dx) as f32 / 16.;
                let v = (row + dy) as f32 / 16.;
                triangles.push([
                    ((u - 0.5) * 6. / 64.).to_bits(),
                    ((v - 0.5) * 4. / 32.).to_bits(),
                    0.25f32.to_bits(),
                    v.to_bits(),
                    u32::from_le_bytes([3, 7, 0, 0]),
                    0xff007fb2u32,
                ]);
            }
        }
    }
    // SAFETY: all models use the same complete stream and separate poses.
    // The controller can reuse both matrix slots as soon as the draw returns.
    unsafe {
        begin_native(device);
        device
            .SetFVF(D3DFVF_XYZB2 | D3DFVF_LASTBETA_UBYTE4 | D3DFVF_DIFFUSE)
            .unwrap();
        device
            .SetRenderState(D3DRS_VERTEXBLEND, D3DVBF_1WEIGHTS.0 as u32)
            .unwrap();
        device
            .SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 1)
            .unwrap();
        for row in 0..12 {
            for col in 0..16 {
                let x = (col as f32 * 8. + 3.5 + offset) / 64. - 1.;
                let y = 1. - (row as f32 * 5. + 3.5) / 32.;
                for (id, shift) in [(3, -1.), (7, 1.)] {
                    let bone = Matrix4x4 {
                        M11: 1.,
                        M22: 1.,
                        M33: 1.,
                        M44: 1.,
                        M41: x + shift / 64.,
                        M42: y,
                        ..Default::default()
                    };
                    device
                        .SetTransform(D3DTRANSFORMSTATETYPE(256 + id), &bone)
                        .unwrap();
                }
                device
                    .DrawPrimitiveUP(D3DPT_TRIANGLELIST, 512, triangles.as_ptr().cast(), 24)
                    .unwrap();
            }
        }
        device
            .SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 0)
            .unwrap();
        device.SetRenderState(D3DRS_VERTEXBLEND, 0).unwrap();
        device.EndScene().unwrap();
    }
}

/// Two indexed draws reuse the same dynamic default-pool buffers. Split the
/// first upload so it also exercises nonzero lock offsets and NOOVERWRITE.
pub fn dynamic_geometry(device: &IDirect3DDevice9) {
    use std::ptr::null_mut;
    use windows::core::Interface;
    let flags = (D3DUSAGE_WRITEONLY | D3DUSAGE_DYNAMIC) as u32;
    // SAFETY: all byte counts are bounded by the fixed buffer extents and each
    // successful lock is paired with Unlock before binding or drawing.
    unsafe {
        let (mut vertex, mut index) = (None, None);
        device
            .CreateVertexBuffer(112, flags, SCREEN, D3DPOOL_DEFAULT, &mut vertex, null_mut())
            .unwrap();
        device
            .CreateIndexBuffer(
                12,
                flags,
                D3DFMT_INDEX16,
                D3DPOOL_DEFAULT,
                &mut index,
                null_mut(),
            )
            .unwrap();
        let vb = vertex.unwrap();
        let ib = index.unwrap();
        assert_eq!(
            vb.cast::<IDirect3DResource9>()
                .unwrap()
                .cast::<IDirect3DVertexBuffer9>()
                .unwrap(),
            vb
        );
        assert_eq!(vb.GetDevice().unwrap(), *device);
        assert_eq!(ib.GetDevice().unwrap(), *device);
        let mut dest = null_mut();
        let ids = [0u16, 1, 2, 2, 3, 0];
        ib.Lock(0, 0, &mut dest, D3DLOCK_DISCARD as u32).unwrap();
        std::ptr::copy_nonoverlapping(ids.as_ptr().cast::<u8>(), dest.cast(), 12);
        ib.Unlock().unwrap();
        begin_native(device);
        for (x, color) in [(0f32, 0xff882144u32), (64., 0xff14c938)] {
            let square = [[0., 0.], [64., 0.], [64., 64.], [0., 64.]].map(|[dx, dy]: [f32; 2]| {
                [
                    (x + dx - 0.5).to_bits(),
                    (dy - 0.5).to_bits(),
                    0.25f32.to_bits(),
                    1f32.to_bits(),
                    color,
                    0,
                    0,
                ]
            });
            for (offset, how) in [(0, D3DLOCK_DISCARD), (56, D3DLOCK_NOOVERWRITE)] {
                vb.Lock(offset, 56, &mut dest, how as u32).unwrap();
                std::ptr::copy_nonoverlapping(
                    square.as_ptr().cast::<u8>().add(offset as usize),
                    dest.cast(),
                    56,
                );
                vb.Unlock().unwrap();
            }
            device.SetStreamSource(0, &vb, 0, 28).unwrap();
            device.SetIndices(&ib).unwrap();
            assert_eq!(device.GetIndices().unwrap(), ib);
            device
                .DrawIndexedPrimitive(D3DPT_TRIANGLELIST, 0, 0, 4, 0, 2)
                .unwrap();
        }
        device.SetStreamSource(0, None, 0, 0).unwrap();
        device.SetIndices(None).unwrap();
        device.EndScene().unwrap();
    }
}

pub fn lights(d: &IDirect3DDevice9, brightness: f32) {
    light_groups(d, brightness, 1)
}

pub fn light_groups(d: &IDirect3DDevice9, brightness: f32, repeats: u32) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D::D3DVECTOR;
    let color = |r, g, b, a| D3DCOLORVALUE { r, g, b, a };
    let material = D3DMATERIAL9 {
        Diffuse: color(0.82, 0.73, 0.64, 0.75),
        Ambient: color(0.48, 0.41, 0.33, 1.),
        Emissive: color(0.04, 0.02, 0.01, 1.),
        Specular: color(0.15, 0.45, 0.7, 1.),
        Power: 6.,
    };
    let source = D3DLIGHT9 {
        Type: D3DLIGHT_DIRECTIONAL,
        Diffuse: color(brightness, 0.07, 0.02, 1.),
        Specular: color(0.27, 0.31, 0.52, 1.),
        Ambient: color(0.03, 0.05, 0.02, 1.),
        Direction: D3DVECTOR {
            x: 0.2,
            y: 0.,
            z: 1.,
        },
        ..Default::default()
    };
    let point = D3DLIGHT9 {
        Type: D3DLIGHT_POINT,
        Diffuse: color(0.03, 0.67, 0.09, 1.),
        Position: D3DVECTOR {
            x: -0.75,
            y: -0.25,
            z: -1.5,
        },
        Range: 50.,
        Attenuation0: 1.,
        Attenuation1: 0.1,
        Attenuation2: 0.025,
        ..source
    };
    let spot = D3DLIGHT9 {
        Type: D3DLIGHT_SPOT,
        Diffuse: color(0.06, 0.07, 0.94, 1.),
        Theta: 0.2,
        Phi: 1.45,
        Falloff: 1.4,
        ..point
    };
    let data = [[-1., 1.], [1., 1.], [1., -1.], [-1., -1.]].map(|[x, y]: [f32; 2]| {
        [
            x.to_bits(),
            y.to_bits(),
            0.5f32.to_bits(),
            0,
            0,
            (-0.75f32).to_bits(),
            0xbe4090d0,
            0xff502817,
        ]
    });
    begin_native(d);
    // SAFETY: all draws use four identical 32-byte vertices in one
    // scene. Each scissor interval keeps the result of one lighting state.
    unsafe {
        d.SetFVF(D3DFVF_XYZ | D3DFVF_NORMAL | D3DFVF_DIFFUSE | D3DFVF_SPECULAR)
            .unwrap();
        d.SetMaterial(&material).unwrap();
        d.SetRenderState(D3DRS_AMBIENT, 0xff402520).unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for (i, light) in [(0, source), (19, point), (301, spot)] {
            d.SetLight(i, &light).unwrap();
        }
        for (i, mask) in [0, 1, 2, 4, 7, 7, 7, 0, 1, 1, 2, 4, 7, 7, 7, 0]
            .into_iter()
            .enumerate()
        {
            for (slot, bit) in [(0, 1), (19, 2), (301, 4)] {
                d.LightEnable(slot, (mask & bit) != 0).unwrap();
            }
            d.SetRenderState(D3DRS_LIGHTING, u32::from(i % 8 != 7))
                .unwrap();
            d.SetRenderState(D3DRS_COLORVERTEX, u32::from(matches!(i, 5 | 13 | 14)))
                .unwrap();
            d.SetRenderState(D3DRS_SPECULARENABLE, u32::from(i >= 8))
                .unwrap();
            d.SetRenderState(D3DRS_LOCALVIEWER, u32::from(i != 8))
                .unwrap();
            d.SetRenderState(
                D3DRS_AMBIENTMATERIALSOURCE,
                if i == 14 {
                    D3DMCS_COLOR2
                } else {
                    D3DMCS_MATERIAL
                }
                .0 as u32,
            )
            .unwrap();
            d.SetRenderState(
                D3DRS_SPECULARMATERIALSOURCE,
                if i == 14 {
                    D3DMCS_COLOR1
                } else {
                    D3DMCS_COLOR2
                }
                .0 as u32,
            )
            .unwrap();
            d.SetRenderState(D3DRS_NORMALIZENORMALS, u32::from(i != 6))
                .unwrap();
            let left = i as i32 * 8;
            d.SetScissorRect(&RECT {
                left,
                top: 0,
                right: left + 8,
                bottom: 64,
            })
            .unwrap();
            for _ in 0..repeats {
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, data.as_ptr().cast(), 32)
                    .unwrap();
            }
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}

pub fn horizon_scene(d: &IDirect3DDevice9, mixed_camera: bool, screen_depth: bool) {
    use windows_numerics::Matrix4x4;
    let mut lens = Matrix4x4 {
        M11: 0.5,
        M22: 1.,
        M33: 1.,
        M34: 1.,
        M43: -0.1,
        ..Default::default()
    };
    let world = |z: f32, right: f32| {
        [[-1f32, 1f32], [right, 1.], [right, -1.], [-1., -1.]].map(|[x, y]| {
            [
                (x * z * 2.).to_bits(),
                (y * z).to_bits(),
                z.to_bits(),
                0xffac9986,
            ]
        })
    };
    let hud = [[62f32, 5f32], [74., 5.], [74., 20.], [62., 20.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0,
            1f32.to_bits(),
            0xff16c060,
        ]
    });
    // SAFETY: this fixture creates its own depth buffer and passes complete
    // arrays matching each FVF and stride to the immediate device.
    unsafe {
        let mut depth = None;
        d.CreateDepthStencilSurface(
            128,
            64,
            D3DFMT_D24S8,
            D3DMULTISAMPLE_NONE,
            0,
            true,
            &mut depth,
            std::ptr::null_mut(),
        )
        .unwrap();
        d.SetDepthStencilSurface(depth.as_ref().unwrap()).unwrap();
        begin_native(d);
        d.Clear(
            0,
            std::ptr::null(),
            (D3DCLEAR_TARGET | D3DCLEAR_ZBUFFER) as u32,
            0xff000000,
            1.,
            0,
        )
        .unwrap();
        d.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
        d.SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE).unwrap();
        for (z, right) in [(3., 1.), (2.5, 0.)] {
            if mixed_camera && right == 0. {
                lens.M11 = 0.55;
            }
            d.SetTransform(D3DTS_PROJECTION, &lens).unwrap();
            let vertices = world(z, right);
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, vertices.as_ptr().cast(), 16)
                .unwrap();
        }
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        d.SetRenderState(D3DRS_ZENABLE, u32::from(screen_depth))
            .unwrap();
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, hud.as_ptr().cast(), 20)
            .unwrap();
        d.EndScene().unwrap();
    }
}

pub fn depth_scene(d: &IDirect3DDevice9) {
    instanced_scene(d, 1024);
}

pub fn instanced_scene(d: &IDirect3DDevice9, instances: u32) {
    use windows_numerics::Matrix4x4;
    let world = |x, y, z| Matrix4x4 {
        M11: 1.,
        M22: 1.,
        M33: 1.,
        M44: 1.,
        M41: x,
        M42: y,
        M43: z,
        ..Default::default()
    };
    let wall = [[-1f32, 1f32], [1., 1.], [1., -1.], [-1., -1.]]
        .map(|[x, y]| [x.to_bits(), y.to_bits(), 0, 0xff603a17]);
    let mut surface = Vec::new();
    let mut indices = Vec::new();
    for y in 0..=16u16 {
        for x in 0..=16u16 {
            surface.push([
                ((x as f32 - 8.) / 512.).to_bits(),
                ((y as f32 - 8.) / 512.).to_bits(),
                0,
                0xff369482,
            ]);
            if x < 16 && y < 16 {
                let v = y * 17 + x;
                indices.extend([v, v + 1, v + 17, v + 17, v + 1, v + 18]);
            }
        }
    }
    // SAFETY: the target has a matching 128x64 depth surface. All index
    // values refer to this immutable 17x17 vertex grid.
    unsafe {
        let mut depth = None;
        d.CreateDepthStencilSurface(
            128,
            64,
            D3DFMT_D24S8,
            D3DMULTISAMPLE_NONE,
            0,
            true,
            &mut depth,
            std::ptr::null_mut(),
        )
        .unwrap();
        d.SetDepthStencilSurface(depth.as_ref().unwrap()).unwrap();
        begin_native(d);
        d.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
        d.SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE).unwrap();
        let full = D3DRECT {
            x1: 0,
            y1: 0,
            x2: 128,
            y2: 64,
        };
        d.Clear(1, &full, D3DCLEAR_ZBUFFER as u32, 0xfffafafa, 1., 0)
            .unwrap();
        d.SetTransform(D3DTRANSFORMSTATETYPE(256), &world(0., 0., 0.5))
            .unwrap();
        d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, wall.as_ptr().cast(), 16)
            .unwrap();
        for i in 0..instances {
            let row = (i / 64) % 16;
            let col = i % 64;
            let x = (col as f32 * 2. + 0.5) / 64. - 1.;
            let y = 1. - (row as f32 * 4. + 2.) / 32.;
            let z = if row % 8 == 0 { 0.25 } else { 0.8 };
            d.SetTransform(D3DTRANSFORMSTATETYPE(256), &world(x, y, z))
                .unwrap();
            d.DrawIndexedPrimitiveUP(
                D3DPT_TRIANGLELIST,
                0,
                289,
                512,
                indices.as_ptr().cast(),
                D3DFMT_INDEX16,
                surface.as_ptr().cast(),
                16,
            )
            .unwrap();
        }
        d.EndScene().unwrap();
    }
}

pub fn last_texel(d: &IDirect3DDevice9, measure: bool) {
    last_texel_from(d, d, measure);
}

pub fn last_texel_from(d: &IDirect3DDevice9, factory: &IDirect3DDevice9, measure: bool) {
    use std::ptr::{null, null_mut};
    use std::time::Instant;
    use windows::Win32::Foundation::RECT;
    let uv = (1023.5f32 / 1024.).to_bits();
    let points = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            u32::MAX,
            uv,
            uv,
        ]
    });
    let mut times = [0u128; 32];
    // SAFETY: this managed image is initialized by complete rows. Only the
    // last texel is changed, between draws with no outstanding pixel lock.
    unsafe {
        let mut slot = None;
        factory
            .CreateTexture(
                1024,
                1024,
                1,
                0,
                D3DFMT_A8R8G8B8,
                D3DPOOL_MANAGED,
                &mut slot,
                null_mut(),
            )
            .unwrap();
        let image = slot.unwrap();
        let paint = |init: bool, value: u32| {
            let mut map = D3DLOCKED_RECT::default();
            image.LockRect(0, &mut map, null(), 0).unwrap();
            assert!(!map.pBits.is_null() && (4096..=65536).contains(&map.Pitch));
            let row = |i: usize| map.pBits.cast::<u8>().add(i * map.Pitch as usize);
            if init {
                for i in 0..1024 {
                    row(i).write_bytes(i as u8, 4096);
                }
            }
            row(1023).add(4092).cast::<u32>().write_unaligned(value);
            image.UnlockRect(0).unwrap();
        };
        paint(true, 0xffe11b41);
        begin_native(d);
        d.SetTexture(0, &image).unwrap();
        for state in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
            d.SetTextureStageState(0, state, D3DTA_TEXTURE).unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for (i, t) in times.iter_mut().enumerate() {
            if i == 16 {
                paint(false, 0xff0a8723);
            }
            let x = i as i32 * 4;
            d.SetScissorRect(&RECT {
                left: x,
                top: 0,
                right: x + 4,
                bottom: 64,
            })
            .unwrap();
            let start = Instant::now();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                .unwrap();
            *t = start.elapsed().as_nanos();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
        paint(false, 0);
    }
    if measure {
        let (cold, changed) = (times[0], times[16]);
        times.swap(16, 1);
        let repeats = &mut times[2..];
        repeats.sort_unstable();
        println!(
            "large_texture cold_ns={cold} changed_ns={changed} reused_ns={} samples={}",
            (repeats[14] + repeats[15]) / 2,
            repeats.len()
        );
    }
}

pub fn alpha_masks(d: &IDirect3DDevice9, mixed: bool) {
    use std::ptr::{null, null_mut};
    use windows::Win32::Foundation::RECT;
    let points = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            0x80ffffff,
            (x / 32.).to_bits(),
            0.5f32.to_bits(),
        ]
    });
    let tests = [
        D3DCMP_NEVER,
        D3DCMP_LESS,
        D3DCMP_EQUAL,
        D3DCMP_LESSEQUAL,
        D3DCMP_GREATER,
        D3DCMP_NOTEQUAL,
        D3DCMP_GREATEREQUAL,
        D3DCMP_ALWAYS,
    ];
    let alpha = [
        0u32, 1, 2, 3, 7, 8, 15, 16, 31, 32, 63, 64, 65, 123, 124, 125, 126, 127, 128, 129, 130,
        131, 185, 196, 215, 223, 248, 251, 252, 253, 254, 255,
    ];
    // SAFETY: all samples of the 32x1 managed image and all four screen
    // vertices are initialized before submitting the visible strips.
    unsafe {
        let mut slot = None;
        d.CreateTexture(
            32,
            1,
            1,
            0,
            D3DFMT_A8R8G8B8,
            D3DPOOL_MANAGED,
            &mut slot,
            null_mut(),
        )
        .unwrap();
        let texture = slot.unwrap();
        let mut map = D3DLOCKED_RECT::default();
        texture.LockRect(0, &mut map, null(), 0).unwrap();
        assert!(!map.pBits.is_null() && map.Pitch >= 128);
        for (i, a) in alpha.into_iter().enumerate() {
            map.pBits
                .cast::<u32>()
                .add(i)
                .write_unaligned(0x00ee9933 | (a << 24));
        }
        texture.UnlockRect(0).unwrap();
        begin_native(d);
        d.SetTexture(0, &texture).unwrap();
        for state in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
            d.SetTextureStageState(0, state, D3DTA_TEXTURE).unwrap();
        }
        if mixed {
            d.SetTextureStageState(0, D3DTSS_ALPHAOP, D3DTOP_MODULATE.0 as u32)
                .unwrap();
            d.SetTextureStageState(0, D3DTSS_ALPHAARG2, D3DTA_DIFFUSE)
                .unwrap();
        }
        d.SetRenderState(D3DRS_ALPHATESTENABLE, 1).unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for (row, func) in tests.into_iter().enumerate() {
            d.SetRenderState(D3DRS_ALPHAFUNC, func.0 as u32).unwrap();
            let top = row as i32 * 8;
            for (col, reference) in [0, 64, 127, 255].into_iter().enumerate() {
                let left = col as i32 * 32;
                d.SetScissorRect(&RECT {
                    left,
                    top,
                    right: left + 32,
                    bottom: top + 8,
                })
                .unwrap();
                d.SetRenderState(D3DRS_ALPHAREF, reference).unwrap();
                d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                    .unwrap();
            }
        }
        d.SetRenderState(D3DRS_ALPHATESTENABLE, 0).unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}

pub fn texture_matrices(d: &IDirect3DDevice9, screen: bool) {
    use std::ptr::{null, null_mut};
    use windows::Win32::Foundation::RECT;
    use windows_numerics::Matrix4x4;
    let fan = [[-1f32, 1f32], [1., 1.], [1., -1.], [-1., -1.]].map(|[x, y]| {
        let u = x * 0.5 + 0.5;
        let v = 0.5 - y * 0.5;
        let mut vertex = [x, y, 0.5, 1., u, v, 1. - v, u];
        if screen {
            vertex[0] = u * 128. - 0.5;
            vertex[1] = v * 64. - 0.5;
        } else {
            vertex.copy_within(4..8, 3);
        }
        vertex
    });
    // Both layers use distinct channels so a wrong coordinate or divisor in
    // either one can be detected independently in the final pixels.
    unsafe {
        let make = |shift: u32| {
            let mut slot = None;
            d.CreateTexture(
                8,
                8,
                1,
                0,
                D3DFMT_A8R8G8B8,
                D3DPOOL_MANAGED,
                &mut slot,
                null_mut(),
            )
            .unwrap();
            let texture = slot.unwrap();
            let mut map = D3DLOCKED_RECT::default();
            texture.LockRect(0, &mut map, null(), 0).unwrap();
            assert!(!map.pBits.is_null() && (32..=65536).contains(&map.Pitch));
            for i in 0..64usize {
                let color = 0xff000000 | (((1 + i as u32) * 3) << shift);
                map.pBits
                    .byte_add((i / 8) * map.Pitch as usize + 4 * (i % 8))
                    .cast::<u32>()
                    .write_unaligned(color);
            }
            texture.UnlockRect(0).unwrap();
            texture
        };
        let a = make(16);
        let b = make(8);
        begin_native(d);
        let pos = if screen { D3DFVF_XYZRHW } else { D3DFVF_XYZ };
        d.SetFVF(pos | D3DFVF_TEX2).unwrap();
        d.SetTexture(0, &a).unwrap();
        d.SetTexture(1, &b).unwrap();
        for stage in [0, 1] {
            for state in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
                d.SetTextureStageState(stage, state, D3DTA_TEXTURE).unwrap();
            }
        }
        d.SetTextureStageState(1, D3DTSS_COLOROP, D3DTOP_ADD.0 as u32)
            .unwrap();
        d.SetTextureStageState(1, D3DTSS_COLORARG2, D3DTA_CURRENT)
            .unwrap();
        d.SetTextureStageState(1, D3DTSS_ALPHAOP, D3DTOP_SELECTARG1.0 as u32)
            .unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        let packed: Vec<_> = fan.iter().flat_map(|v| &v[..7]).copied().collect();
        let (input, stride) = if screen {
            (fan.as_ptr().cast(), 32)
        } else {
            (packed.as_ptr().cast(), 28)
        };
        for i in 0..8 {
            for stage in [0, 1] {
                let count = match (i, stage) {
                    (0, _) | (1, 1) | (2, 0) => 0,
                    (4, 0) | (6, 1) | (7, 0) if !screen => D3DTTFF_COUNT3.0 | D3DTTFF_PROJECTED.0,
                    (5, 0) | (7, 1) if !screen => D3DTTFF_COUNT4.0 | D3DTTFF_PROJECTED.0,
                    (6, 0) if !screen => D3DTTFF_COUNT3.0,
                    _ => D3DTTFF_COUNT2.0,
                };
                let mut m = Matrix4x4 {
                    M11: 0.75,
                    M12: 0.25,
                    M13: 0.38,
                    M14: 0.33,
                    M21: -0.125,
                    M22: 0.875,
                    M23: 0.27,
                    M24: 0.16,
                    M31: 0.03 + i as f32 * 0.13,
                    M32: 0.21,
                    M33: 0.86,
                    M34: 0.72,
                    M41: 0.35,
                    M42: 0.15,
                    M43: 0.42,
                    M44: 1.,
                };
                if stage == 1 {
                    m.M11 = 0.;
                    m.M12 = 1.;
                    m.M21 = -1.;
                    m.M22 = 0.;
                    m.M32 = 0.33;
                }
                d.SetTransform(
                    if stage == 0 {
                        D3DTS_TEXTURE0
                    } else {
                        D3DTS_TEXTURE1
                    },
                    &m,
                )
                .unwrap();
                d.SetTextureStageState(
                    stage,
                    D3DTSS_TEXCOORDINDEX,
                    if i == 3 { 1 - stage } else { stage },
                )
                .unwrap();
                d.SetTextureStageState(stage, D3DTSS_TEXTURETRANSFORMFLAGS, count as u32)
                    .unwrap();
            }
            d.SetScissorRect(&RECT {
                left: i * 16,
                top: 0,
                right: (i + 1) * 16,
                bottom: 64,
            })
            .unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, input, stride)
                .unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}

pub fn layered_materials(d: &IDirect3DDevice9) {
    use windows::Win32::Foundation::RECT;
    let fan = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0.4f32.to_bits(),
            1f32.to_bits(),
            0xb07c4a26,
            (x / 128.).to_bits(),
            (y / 64.).to_bits(),
            (0.75 - y / 32.).to_bits(),
            (x / 64. - 0.25).to_bits(),
        ]
    });
    let tex = D3DTA_TEXTURE;
    let prev = D3DTA_CURRENT;
    let channels = [
        (D3DTOP_MODULATE, tex, prev, D3DTOP_MODULATE, tex),
        (D3DTOP_BLENDCURRENTALPHA, tex, prev, D3DTOP_SELECTARG1, prev),
        (
            D3DTOP_BLENDDIFFUSEALPHA,
            tex,
            prev,
            D3DTOP_SELECTARG1,
            D3DTA_DIFFUSE,
        ),
        (D3DTOP_ADD, D3DTA_DIFFUSE, prev, D3DTOP_SELECTARG1, tex),
        (D3DTOP_SELECTARG1, tex, prev, D3DTOP_SELECTARG1, prev),
        (
            D3DTOP_MODULATE2X,
            tex,
            prev,
            D3DTOP_SELECTARG1,
            tex | D3DTA_COMPLEMENT,
        ),
        (D3DTOP_DISABLE, tex, prev, D3DTOP_DISABLE, tex),
        (D3DTOP_SUBTRACT, prev, tex, D3DTOP_ADD, tex),
    ];
    // SAFETY: two 2x2 BGRA images with a new second layer halfway through
    // the frame. The fan supplies two different pairs of texture coordinates.
    unsafe {
        let create = || {
            let mut slot = None;
            d.CreateTexture(
                2,
                2,
                1,
                0,
                D3DFMT_A8R8G8B8,
                D3DPOOL_MANAGED,
                &mut slot,
                std::ptr::null_mut(),
            )
            .unwrap();
            slot.unwrap()
        };
        let paint = |texture: &IDirect3DTexture9, colors: [u32; 4]| {
            let mut map = D3DLOCKED_RECT::default();
            texture.LockRect(0, &mut map, std::ptr::null(), 0).unwrap();
            assert!(!map.pBits.is_null() && map.Pitch >= 8);
            for (i, pixel) in colors.into_iter().enumerate() {
                map.pBits
                    .byte_add((i / 2) * map.Pitch as usize + 4 * (i % 2))
                    .cast::<u32>()
                    .write_unaligned(pixel);
            }
            texture.UnlockRect(0).unwrap();
        };
        let base = create();
        let extra = create();
        paint(&base, [0x382957ef, 0xe475df35, 0x93dfee45, 0x4abc5911]);
        paint(&extra, [0x76cd6a03, 0x232e819b, 0x45f33187, 0x8342019f]);
        begin_native(d);
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE | D3DFVF_TEX2)
            .unwrap();
        d.SetTexture(0, &base).unwrap();
        d.SetTexture(1, &extra).unwrap();
        for state in [D3DTSS_COLORARG1, D3DTSS_ALPHAARG1] {
            d.SetTextureStageState(0, state, tex).unwrap();
        }
        d.SetSamplerState(1, D3DSAMP_ADDRESSU, D3DTADDRESS_CLAMP.0 as u32)
            .unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for (i, (rgb, a, b, alpha, c)) in channels.into_iter().enumerate() {
            if i == 4 {
                paint(&extra, [0x92f2cc31, 0xb7ec35aa, 0x8531d4ae, 0x112f4915]);
            }
            d.SetTextureStageState(0, D3DTSS_TEXCOORDINDEX, u32::from(i == 5))
                .unwrap();
            for (state, value) in [
                (D3DTSS_COLOROP, rgb.0 as u32),
                (D3DTSS_COLORARG1, a),
                (D3DTSS_COLORARG2, b),
                (D3DTSS_ALPHAOP, alpha.0 as u32),
                (D3DTSS_ALPHAARG1, c),
                (D3DTSS_ALPHAARG2, prev),
                (D3DTSS_TEXCOORDINDEX, u32::from(i != 5)),
            ] {
                d.SetTextureStageState(1, state, value).unwrap();
            }
            let x = i as i32 * 16;
            d.SetScissorRect(&RECT {
                left: x,
                top: 0,
                right: x + 16,
                bottom: 64,
            })
            .unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, fan.as_ptr().cast(), 36)
                .unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
        paint(&base, [0; 4]);
        paint(&extra, [0; 4]);
    }
}

pub fn texture_stages(d: &IDirect3DDevice9) {
    use windows::Win32::Foundation::RECT;
    let tex = D3DTA_TEXTURE;
    let vertex = D3DTA_DIFFUSE;
    let factor = D3DTA_TFACTOR;
    let modes = [
        (D3DTOP_MODULATE, tex, D3DTA_CURRENT, D3DTOP_SELECTARG1, tex),
        (D3DTOP_SELECTARG1, tex, vertex, D3DTOP_SELECTARG2, tex),
        (D3DTOP_SELECTARG2, vertex, tex, D3DTOP_MODULATE, tex),
        (D3DTOP_MODULATE2X, vertex, tex, D3DTOP_SELECTARG1, factor),
        (D3DTOP_MODULATE4X, tex, factor, D3DTOP_SELECTARG1, vertex),
        (D3DTOP_ADD, tex, vertex, D3DTOP_ADD, tex),
        (D3DTOP_ADDSIGNED, tex, vertex, D3DTOP_MODULATE, tex),
        (D3DTOP_ADDSIGNED2X, tex, vertex, D3DTOP_SELECTARG1, tex),
        (
            D3DTOP_SUBTRACT,
            vertex,
            tex,
            D3DTOP_SELECTARG1,
            tex | D3DTA_COMPLEMENT,
        ),
        (D3DTOP_ADDSMOOTH, vertex, tex, D3DTOP_SELECTARG1, tex),
        (
            D3DTOP_BLENDDIFFUSEALPHA,
            tex,
            vertex,
            D3DTOP_SELECTARG1,
            vertex,
        ),
        (
            D3DTOP_BLENDTEXTUREALPHA,
            tex,
            vertex,
            D3DTOP_SELECTARG1,
            vertex,
        ),
        (D3DTOP_BLENDFACTORALPHA, tex, vertex, D3DTOP_SELECTARG1, tex),
        (
            D3DTOP_BLENDCURRENTALPHA,
            tex | D3DTA_COMPLEMENT,
            vertex,
            D3DTOP_MODULATE,
            tex,
        ),
        (
            D3DTOP_MODULATE,
            tex | D3DTA_ALPHAREPLICATE,
            vertex,
            D3DTOP_SELECTARG1,
            factor,
        ),
        (
            D3DTOP_SELECTARG2,
            tex,
            D3DTA_CONSTANT,
            D3DTOP_SELECTARG1,
            D3DTA_CONSTANT,
        ),
    ];
    let data = [[0f32, 0f32], [128., 0.], [128., 64.], [0., 64.]].map(|[x, y]| {
        [
            (x - 0.5).to_bits(),
            (y - 0.5).to_bits(),
            0.25f32.to_bits(),
            1f32.to_bits(),
            0x9ea64270,
            0.5f32.to_bits(),
            0.5f32.to_bits(),
        ]
    });
    // SAFETY: a single managed BGRA texel is initialized before drawing.
    // The full-screen fan is clipped to one strip for each pair of operations.
    unsafe {
        let mut texture = None;
        d.CreateTexture(
            1,
            1,
            1,
            0,
            D3DFMT_A8R8G8B8,
            D3DPOOL_MANAGED,
            &mut texture,
            std::ptr::null_mut(),
        )
        .unwrap();
        let texture = texture.unwrap();
        let mut mapping = D3DLOCKED_RECT::default();
        texture
            .LockRect(0, &mut mapping, std::ptr::null(), 0)
            .unwrap();
        assert!(!mapping.pBits.is_null() && mapping.Pitch >= 4);
        mapping.pBits.cast::<u32>().write_unaligned(0x643a9de7);
        texture.UnlockRect(0).unwrap();
        begin_native(d);
        d.SetTexture(0, &texture).unwrap();
        d.SetTextureStageState(0, D3DTSS_CONSTANT, 0xa309f3e7)
            .unwrap();
        d.SetRenderState(D3DRS_TEXTUREFACTOR, 0x542a6399).unwrap();
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for (i, (rgb, a, b, alpha, c)) in modes.into_iter().enumerate() {
            for (slot, value) in [
                (D3DTSS_COLOROP, rgb.0 as u32),
                (D3DTSS_COLORARG1, a),
                (D3DTSS_COLORARG2, b),
                (D3DTSS_ALPHAOP, alpha.0 as u32),
                (D3DTSS_ALPHAARG1, c),
                (D3DTSS_ALPHAARG2, vertex),
            ] {
                d.SetTextureStageState(0, slot, value).unwrap();
            }
            let left = i as i32 * 8;
            d.SetScissorRect(&RECT {
                left,
                top: 0,
                right: left + 8,
                bottom: 64,
            })
            .unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, data.as_ptr().cast(), 28)
                .unwrap();
        }
        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        d.EndScene().unwrap();
    }
}
