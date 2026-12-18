use super::{common, finish_offscreen, hidden_window, read_back_buffer};
use samp_stabilizer::{executor::Executor, renderer::*};
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows::Win32::{Foundation::HWND, Graphics::Direct3D9::*};

fn tile(x: u32, color: u32) -> [[u32; 5]; 4] {
    [[x, 0], [x + 40, 0], [x + 40, 64], [x, 64]].map(|[a, b]| {
        [
            (a as f32 - 0.5).to_bits(),
            (b as f32 - 0.5).to_bits(),
            0.2f32.to_bits(),
            1f32.to_bits(),
            color,
        ]
    })
}

fn indexed(d: &IDirect3DDevice9, wide: bool, repeat: usize) -> (u128, u128) {
    let count = 32768;
    let first = if wide { 4 } else { 0 };
    let triangles = 131072;
    let stride = 20;
    let width = if wide { 4 } else { 2 };
    let data = |offset: u32| {
        [0u32, 1, 2, 2, 3, 0]
            .into_iter()
            .flat_map(|i| {
                (first + offset + i)
                    .to_le_bytes()
                    .into_iter()
                    .take(width as usize)
            })
            .collect::<Vec<_>>()
    };
    let mut vertices = vec![[0u32, 0, 0, 1.0f32.to_bits(), 0]; (first + count) as usize];
    let begin = first as usize;
    vertices[begin..begin + 4].copy_from_slice(&tile(2, 0xffc71535));
    vertices[begin + 4..begin + 8].copy_from_slice(&tile(44, 0xff38aa16));
    let mut indices = vec![0u8; ((6 + triangles * 3) * width) as usize];
    for block in indices.chunks_exact_mut(width as usize) {
        block.copy_from_slice(&first.to_le_bytes()[..width as usize]);
    }
    let start = 6 * width as usize;
    indices[start..start * 2].copy_from_slice(&data(0));
    // SAFETY: the two allocations match the typed arrays. Each lock is
    // consumed before releasing it and the same buffer can change between draws.
    unsafe {
        let flags = (D3DUSAGE_WRITEONLY | D3DUSAGE_DYNAMIC) as u32;
        let fvf = D3DFVF_XYZRHW | D3DFVF_DIFFUSE;
        let (mut vertex, mut index, mut dst) = (None, None, null_mut());
        d.CreateVertexBuffer(
            (count + first) * stride,
            flags,
            fvf,
            D3DPOOL_DEFAULT,
            &mut vertex,
            null_mut(),
        )
        .unwrap();
        d.CreateIndexBuffer(
            indices.len() as u32,
            flags,
            if wide { D3DFMT_INDEX32 } else { D3DFMT_INDEX16 },
            D3DPOOL_DEFAULT,
            &mut index,
            null_mut(),
        )
        .unwrap();
        let vb = vertex.unwrap();
        let ib = index.unwrap();
        vb.Lock(0, 0, &mut dst, D3DLOCK_DISCARD as u32).unwrap();
        std::ptr::copy_nonoverlapping(
            vertices.as_ptr().cast::<u8>(),
            dst.cast(),
            size_of_val(vertices.as_slice()),
        );
        vb.Unlock().unwrap();
        ib.Lock(0, 0, &mut dst, D3DLOCK_DISCARD as u32).unwrap();
        std::ptr::copy_nonoverlapping(indices.as_ptr(), dst.cast(), indices.len());
        ib.Unlock().unwrap();
        common::begin_native(d);
        d.SetFVF(fvf).unwrap();
        d.SetStreamSource(0, &vb, 0, stride).unwrap();
        d.SetIndices(&ib).unwrap();
        let draw = || {
            d.DrawIndexedPrimitive(D3DPT_TRIANGLELIST, 0, first, count, 6, triangles)
                .unwrap()
        };
        let start = Instant::now();
        draw();
        let cold = start.elapsed().as_nanos();
        let mut times = Vec::new();
        for _ in 0..repeat {
            let time = Instant::now();
            draw();
            times.push(time.elapsed().as_nanos());
        }
        let patch = data(4);
        ib.Lock(6 * width, 6 * width, &mut dst, 0).unwrap();
        std::ptr::copy_nonoverlapping(patch.as_ptr(), dst.cast(), patch.len());
        ib.Unlock().unwrap();
        draw();
        let changed = tile(86, 0xff4675ed);
        vb.Lock((first + 4) * stride, 4 * stride, &mut dst, 0)
            .unwrap();
        std::ptr::copy_nonoverlapping(
            changed.as_ptr().cast::<u8>(),
            dst.cast(),
            size_of_val(&changed),
        );
        vb.Unlock().unwrap();
        draw();
        d.EndScene().unwrap();
        times.sort_unstable();
        (cold, times[repeat / 2])
    }
}

#[test]
#[ignore = "requires hardware D3D9 and D3D11"]
fn hardware_ordinary_large_index_buffers() {
    for wide in [false, true] {
        let host = hidden_window();
        let native = common::device9(host.0).unwrap();
        indexed(&native, wide, 1);
        let expected = read_back_buffer(&native).unwrap();
        assert_eq!(expected[20], [199, 21, 53, 255]);
        assert_eq!(expected[60], [56, 170, 22, 255]);
        assert_eq!(expected[100], [70, 117, 237, 255]);
        let gpu = Renderer::new(Driver::Hardware, 128, 64).unwrap();
        let api = device9::Adapter::new(&native, gpu, Executor::new(7).unwrap().into()).unwrap();
        let (cold, reused) = indexed(api.device(), wide, 16);
        let now = Instant::now();
        unsafe {
            api.device()
                .Present(null(), null(), HWND::default(), null())
                .unwrap();
        }
        let time = now.elapsed().as_nanos();
        println!("index_buffer wide={wide} cold_ns={cold} reused_ns={reused} present_ns={time}");
        let work = api.last_index_work();
        println!("index_buffer wide={wide} decoded={work:?}");
        // The first draw and the index patch each require a decode. Sixteen
        // identical draws and the vertex-only patch must all reuse the indices.
        assert_eq!(work.items, 2 * 393216);
        assert!(work.scheduled);
        let t = api.totals();
        assert_eq!(
            (t.frames, t.accepted_draws, t.uploads),
            (1, 19, 3),
            "{t:?} {:?}",
            api.last_error()
        );
        let actual = finish_offscreen(&api).pixels().unwrap();
        assert_eq!(actual.len(), 8192);
        let differences = actual.iter().zip(&expected).filter(|(p, q)| p != q).count();
        println!(
            "index_buffer wide={wide} pixels={} differences={differences}",
            actual.len()
        );
        assert_eq!(differences, 0);
    }
}
