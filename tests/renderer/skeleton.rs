use super::{common, finish_offscreen, hidden_window, read_back_buffer};
use samp_stabilizer::{executor::Executor, renderer::*};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::HWND, Graphics::Direct3D9::*};
use windows_numerics::Matrix4x4;

fn scene(device: &IDirect3DDevice9, phase: u32) {
    // Each of the 64 meshes addresses 64 joints. A different vertex colour
    // identifies each mesh even if all of its neighbours use the same pose.
    let mut triangles = Vec::with_capacity(64 * 6);
    let mut depth = None;
    // SAFETY: this test owns both attachments and all indexed FVF streams.
    // The D3D9 software vertex processor has enough slots for the full palette.
    unsafe {
        device
            .CreateDepthStencilSurface(
                128,
                64,
                D3DFMT_D24S8,
                D3DMULTISAMPLE_NONE,
                0,
                true,
                &mut depth,
                null_mut(),
            )
            .unwrap();
        device
            .SetDepthStencilSurface(depth.as_ref().unwrap())
            .unwrap();
        common::begin_native(device);
        device
            .Clear(
                0,
                null(),
                (D3DCLEAR_TARGET | D3DCLEAR_ZBUFFER) as u32,
                0xff000000,
                1.,
                0,
            )
            .unwrap();
        device.SetRenderState(D3DRS_ZENABLE, 1).unwrap();
        device.SetRenderState(D3DRS_ZWRITEENABLE, 1).unwrap();
        device
            .SetFVF(D3DFVF_XYZB2 | D3DFVF_LASTBETA_UBYTE4 | D3DFVF_DIFFUSE)
            .unwrap();
        device
            .SetRenderState(D3DRS_VERTEXBLEND, D3DVBF_1WEIGHTS.0 as u32)
            .unwrap();
        device
            .SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 1)
            .unwrap();
        for row in 0..64 {
            triangles.clear();
            for joint in 0u8..64 {
                let x = u32::from(joint) * 2 + ((phase + row + u32::from(joint)) & 1);
                let m = Matrix4x4 {
                    M11: 1.,
                    M22: 1.,
                    M33: 1.,
                    M44: 1.,
                    M41: x as f32 / 64. - 1.,
                    M42: 1. - row as f32 / 32.,
                    ..Default::default()
                };
                device
                    .SetTransform(D3DTRANSFORMSTATETYPE(256 + i32::from(joint)), &m)
                    .unwrap();
                for [a, b] in [
                    [-1f32, 1.],
                    [1., 1.],
                    [1., -1.],
                    [-1., 1.],
                    [1., -1.],
                    [-1., -1.],
                ] {
                    triangles.push([
                        (a / 128.).to_bits(),
                        (b / 64.).to_bits(),
                        0.25f32.to_bits(),
                        1f32.to_bits(),
                        u32::from_le_bytes([joint, joint, 0, 0]),
                        0xff007f80 | (row << 16) | u32::from(joint),
                    ]);
                }
            }
            device
                .DrawPrimitiveUP(D3DPT_TRIANGLELIST, 128, triangles.as_ptr().cast(), 24)
                .unwrap();
        }
        device
            .SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 0)
            .unwrap();
        device.SetRenderState(D3DRS_VERTEXBLEND, 0).unwrap();
        device.EndScene().unwrap();
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_skeletal_motion_updates_all_visible_joints() {
    let host = hidden_window();
    let native = common::device9_processing(
        host.0,
        [128, 64],
        D3DMULTISAMPLE_NONE,
        D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
    )
    .unwrap();
    scene(&native, 0);
    let previous = read_back_buffer(&native).unwrap();
    scene(&native, 1);
    let expected = read_back_buffer(&native).unwrap();
    assert_eq!(expected.iter().filter(|p| p[1] == 127).count(), 4096);
    assert_eq!(
        previous
            .iter()
            .zip(&expected)
            .filter(|(p, q)| p != q)
            .count(),
        8192
    );

    let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
    let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
    let d = api.device();
    api.set_motion_hz(360).unwrap();
    let draw = |phase| {
        scene(d, phase);
        unsafe {
            d.Present(null(), null(), HWND::default(), null()).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        let t = api.totals();
        assert_eq!(t.native_frames, 0, "{t:?} {:?}", api.last_error());
        while api.progress().unwrap().completed != t.frames {
            assert!(Instant::now() < deadline, "{:?}", api.progress());
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    draw(0);
    draw(0);
    let before = api.progress().unwrap();
    assert_eq!(before.joints.items, 0);
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(12));
        draw(1);
        std::thread::sleep(Duration::from_millis(55));
        if api.progress().unwrap().joints.items != 0 {
            break;
        }
        draw(0);
    }
    let p = api.progress().unwrap();
    let t = api.totals();
    println!(
        "D3D9 skeletal meshes=64 joints=4096 frames={} redraws={} uploads={} work={:?}",
        t.frames, p.motion_redraws, t.uploads, p.joints
    );
    assert!(p.motion_redraws > 0 && p.joints.items >= 4096, "{p:?}");
    assert!(p.joints.items.is_multiple_of(4096));
    assert_eq!(t.uploads, 64);
    let actual = finish_offscreen(&api).pixels().unwrap();
    let diff = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!("D3D9 skeletal pixels={} differences={diff}", actual.len());
    assert_eq!(actual.len(), 8192);
    assert_eq!(diff, 0);
}
