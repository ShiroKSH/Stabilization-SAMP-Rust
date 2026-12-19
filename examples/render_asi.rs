//! Load an x86 build and exercise the exported renderer without starting a game.
mod common;
use samp_stabilizer::renderer::device9::{
    Totals,
    host::{DeviceApi, DeviceEntry},
};
use samp_stabilizer::renderer::{IDENTITY, bridge::*};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D9::{
    D3DFMT_A8R8G8B8, D3DFVF_DIFFUSE, D3DFVF_TEX1, D3DFVF_XYZ, D3DPT_TRIANGLEFAN,
};
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::*;

const EDGE: u32 = 128;
fn ok(hr: i32) {
    assert_eq!(hr, 0, "renderer HRESULT {hr:#010x}");
}
fn exercise(api: &Api, flags: u32) {
    let config = Options {
        size: [EDGE; 2],
        flags,
        ..Default::default()
    };
    let mut bytes = Vec::new();
    for [x, y] in [[-1f32, -1f32], [1., -1.], [1., 1.], [-1., 1.]] {
        bytes.extend(
            [x.to_bits(), y.to_bits(), 0.5f32.to_bits(), u32::MAX, 0, 0]
                .into_iter()
                .flat_map(u32::to_le_bytes),
        );
    }
    let indices = [0, 1, 2, 3];
    let mut mesh = Model {
        fvf: D3DFVF_XYZ | D3DFVF_DIFFUSE | D3DFVF_TEX1,
        stride: 24,
        primitive: D3DPT_TRIANGLEFAN.0,
        vertices: Array::from_slice(&bytes),
        indices16: Array::from_slice(&indices),
        indices32: Array::from_slice(&[]),
        palette: Array::from_slice(&[]),
    };
    let bgra = [127, 255, 255, 255];
    let texture = Raster {
        size: [1, 1],
        format: D3DFMT_A8R8G8B8.0,
        pitch: 4,
        bytes: Array::from_slice(&bgra),
    };
    let mut tiles = Vec::new();
    let mut expected = Vec::new();
    for y in 0..EDGE {
        for x in 0..EDGE {
            let mut world = IDENTITY;
            world[0][0] = 1. / EDGE as f32;
            world[1][1] = 1. / EDGE as f32;
            world[3][0] = (x * 2 + 1) as f32 / EDGE as f32 - 1.;
            world[3][1] = 1. - (y * 2 + 1) as f32 / EDGE as f32;
            let tint = [(2 * x) as u8, (2 * y) as u8, 255, 255];
            tiles.push(Object {
                model: 17,
                texture: 23,
                world,
                tint,
                alpha_test: 0,
                blend: 0,
                reserved: [0; 2],
            });
            expected.push([tint[0], tint[1], 127, 255]);
        }
    }
    let frame = Snapshot {
        clear: [0.; 4],
        view_projection: IDENTITY,
        objects: Array::from_slice(&tiles),
    };
    let mut pixels = vec![[0u8; 4]; expected.len()];
    let mut stats = Counters::default();
    // SAFETY: this program keeps the DLL and all inputs alive until the call
    // returns. No frame references a caller's arrays after submission.
    unsafe {
        assert!((api.open)(null()) < 0);
        let start = Instant::now();
        ok((api.open)(&config));
        println!(
            "renderer_open flags={flags} us={}",
            start.elapsed().as_micros()
        );
        assert!((api.open)(&config) < 0);
        assert!((api.submit)(&frame) < 0);
        ok((api.model)(17, &mesh));
        mesh.stride = 0;
        assert!((api.model)(17, &mesh) < 0);
        ok((api.texture)(23, &texture));
        bytes.fill(0);
        assert_eq!((api.finish)(null_mut(), 0), PENDING);
        ok((api.submit)(&frame));
        ok((api.release)(17, 23));
        tiles.clear();
        ok((api.stop)());
        let start = Instant::now();
        loop {
            ok((api.poll)(&mut stats));
            if stats.finished != 0 {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "timeout waiting for renderer"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!((api.finish)(pixels.as_mut_ptr(), 1) < 0);
        ok((api.finish)(pixels.as_mut_ptr(), pixels.len() as u32));
        assert!((api.poll)(&mut stats) < 0);
    }
    println!("{stats:?}");
    assert_eq!(
        (
            stats.rendered,
            stats.completed,
            stats.instances,
            stats.draw_calls
        ),
        (1, 1, EDGE * EDGE, 1)
    );
    let mismatches = pixels.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!("compared={} differences={mismatches}", pixels.len());
    assert_eq!(mismatches, 0);
}

fn exercise_output(api: &Api, output: &Output9) {
    use windows::core::Interface;
    let window = common::hidden_window();
    let device = common::device9ex(window.0);
    let options = Options {
        size: [128, 64],
        ..Default::default()
    };
    // SAFETY: this test owns both COM references and runs entirely on their
    // creation thread. Stop the worker and release the reader before reset.
    unsafe {
        let surface = device.GetRenderTarget(0).unwrap();
        assert!((output.open)(&options, surface.as_raw()) < 0);
        ok((output.open)(&options, device.as_raw()));
        let mut serial = 0;
        assert_eq!((output.copy)(surface.as_raw(), &mut serial), PENDING);
        let deadline = Instant::now() + Duration::from_secs(8);
        for expected in 1..=12 {
            let color = [expected as u8, 97, 223, 255];
            let scene = Snapshot {
                clear: color.map(|c| f32::from(c) / 255.),
                view_projection: IDENTITY,
                objects: Array::from_slice(&[]),
            };
            ok((api.submit)(&scene));
            loop {
                let hr = (output.copy)(surface.as_raw(), &mut serial);
                if hr != PENDING {
                    ok(hr);
                    break;
                }
                assert!(Instant::now() < deadline, "shared frame timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(serial, expected);
            assert!(
                common::read_back_buffer(&device)
                    .unwrap()
                    .iter()
                    .all(|&p| p == color)
            );
        }
        ok((api.stop)());
        loop {
            let hr = (api.finish)(null_mut(), 0);
            if hr != PENDING {
                ok(hr);
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        println!(
            "D3D9Ex frames={serial} compared={} differences=0",
            serial * 128 * 64
        );
    }
}

enum Scene {
    Gradient,
    Reset,
    Tiles,
    Alternating,
    Sprites,
    Targets,
    TargetChain,
    Copies,
    Filter,
    TexturePatch,
    Skin,
    Dynamic,
    Lights,
    TextureStages,
    Layers,
    AlphaMasks,
    Matrices,
    LargeTexture,
    DynamicMap,
    CompactMasks,
    Viewports,
    Depth,
    Dense,
    Perspective,
    Stencil,
    DepthLayers,
    Decals,
    Lines { msaa: bool },
    ShaderDepth,
    Stages,
    Palette,
    Effect(u32),
}
fn exercise_device(api: &Api, device_api: &DeviceApi, scene: Scene) {
    use windows::Win32::Graphics::Direct3D9::IDirect3DDevice9;
    use windows::core::Interface;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
    let host = common::hidden_window();
    let mut points = common::screen_vertices();
    let native = if matches!(scene, Scene::Skin) {
        use windows::Win32::Graphics::Direct3D9::{
            D3DCREATE_SOFTWARE_VERTEXPROCESSING, D3DMULTISAMPLE_NONE,
        };
        common::device9_processing(
            host.0,
            [128, 64],
            D3DMULTISAMPLE_NONE,
            D3DCREATE_SOFTWARE_VERTEXPROCESSING as u32,
        )
        .unwrap()
    } else if matches!(scene, Scene::Lines { msaa: true }) {
        common::device9_mode(
            host.0,
            [128, 64],
            windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_4_SAMPLES,
        )
        .unwrap()
    } else {
        common::device9(host.0).unwrap()
    };
    let expected = match scene {
        Scene::Stages => {
            common::effects::combinations(&native, false);
            let pixels = common::read_back_buffer(&native).unwrap();
            assert_eq!(
                pixels
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len(),
                64
            );
            pixels
        }
        Scene::Copies => {
            common::copies::layers(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Filter => {
            common::copies::half(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::TexturePatch => {
            common::copies::patch(&native, 47);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Targets => {
            common::targets::draw(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::TargetChain => {
            let textures = common::targets::Images::new(&native);
            textures.chain(&native, 65);
            textures.finish_chain(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Sprites => {
            common::sprites::draw(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Viewports => {
            common::viewports::draw(
                &native,
                windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
            );
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Lines { .. } => {
            common::lines::draw(&native, true);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Decals => {
            common::stencil::decals(
                &native,
                windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
            );
            common::read_back_buffer(&native).unwrap()
        }
        Scene::DepthLayers => {
            common::stencil::layers(
                &native,
                windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
                false,
            );
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Palette => {
            common::palette::draw(&native, true, false);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::ShaderDepth => {
            common::shader_depth::draw(
                &native,
                windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
                true,
            );
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Stencil => {
            common::stencil::volume(
                &native,
                windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
            );
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Effect(profile) => {
            common::effects::Effect::new(&native, profile).draw(&native, true);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::AlphaMasks => {
            common::alpha_masks(&native, true);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Matrices => {
            common::texture_matrices(&native, false);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::CompactMasks => {
            common::masks::draw(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::DynamicMap => {
            common::dynamic_map::draw(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::LargeTexture => {
            common::last_texel(&native, false);
            let pixels = common::read_back_buffer(&native).unwrap();
            assert_eq!(pixels[20], [225, 27, 65, 255]);
            assert_eq!(pixels[90], [10, 135, 35, 255]);
            pixels
        }
        Scene::Layers => {
            common::layered_materials(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Perspective => {
            common::horizon_scene(&native, false, false);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Depth => {
            common::depth_scene(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Dense => {
            common::instanced_scene(&native, 5303);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::TextureStages => {
            common::texture_stages(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Lights => {
            common::lights(&native, 0.63);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Dynamic => {
            common::dynamic_geometry(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Skin => {
            common::skin_groups(&native);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Tiles => {
            common::tiles(&native, true);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Alternating => {
            common::tile_grid(&native, false, 1, true);
            common::read_back_buffer(&native).unwrap()
        }
        Scene::Gradient | Scene::Reset => common::reference_image(host.0, &points).unwrap(),
    };
    let mut record = Totals::default();
    let mut output = vec![[0u8; 4]; expected.len()];
    let mut ptr = null_mut();
    // SAFETY: all interfaces belong to this window thread. Drop the returned
    // device and finish its render worker before unloading the ASI.
    unsafe {
        assert!((device_api.open)(null_mut(), 0, &mut ptr) < 0);
        assert!((device_api.open)(native.as_raw(), 33, &mut ptr) < 0);
        ok((device_api.open)(native.as_raw(), 0, &mut ptr));
        let d = IDirect3DDevice9::from_raw(ptr);
        assert!(
            (api.open)(&Options {
                size: [128, 64],
                ..Default::default()
            }) < 0
        );
        assert!((device_api.open)(native.as_raw(), 0, &mut ptr) < 0 && ptr.is_null());
        std::thread::scope(|s| {
            s.spawn(|| assert!((device_api.stop)() < 0)).join().unwrap();
        });
        if matches!(scene, Scene::Stages) {
            common::effects::combinations(&d, false);
            let start = Instant::now();
            d.Present(null(), null(), Default::default(), null())
                .unwrap();
            let micros = start.elapsed().as_micros();
            ok((device_api.poll)(&mut record));
            println!("D3D9 combinations present_us={micros} {record:?}");
            assert_eq!(
                (record.frames, record.accepted_draws, record.native_frames),
                (1, 64, 0)
            );
        } else if matches!(
            scene,
            Scene::Lights
                | Scene::Stencil
                | Scene::DepthLayers
                | Scene::Decals
                | Scene::Lines { .. }
                | Scene::ShaderDepth
                | Scene::Palette
                | Scene::Effect(_)
                | Scene::TextureStages
                | Scene::Depth
                | Scene::Dense
                | Scene::Perspective
                | Scene::Layers
                | Scene::AlphaMasks
                | Scene::Matrices
                | Scene::LargeTexture
                | Scene::DynamicMap
                | Scene::CompactMasks
                | Scene::Viewports
                | Scene::Sprites
                | Scene::Targets
                | Scene::TargetChain
                | Scene::Copies
                | Scene::Filter
                | Scene::TexturePatch
        ) {
            let (name, uploads, draws) = if let Scene::Effect(profile) = scene {
                common::effects::Effect::new(&d, profile).draw(&d, true);
                match profile {
                    0 => ("pixel2", 12, 9),
                    1 => ("pair1", 5, 9),
                    14 => ("pixel14", 11, 9),
                    2 => ("pair2", 6, 9),
                    33 => ("branches", 5, 9),
                    34 => ("repeats", 4, 9),
                    101 => ("vertex1", 4, 9),
                    102 => ("vertex2", 4, 9),
                    103 => ("vertex2_generated_uv", 5, 9),
                    _ => ("pair3", 6, 9),
                }
            } else if matches!(scene, Scene::Palette) {
                common::palette::draw(&d, true, false);
                ("palette", 2, 8)
            } else if matches!(scene, Scene::ShaderDepth) {
                common::shader_depth::draw(
                    &d,
                    windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
                    true,
                );
                ("shader_depth", 6, 4)
            } else if let Scene::Lines { msaa } = scene {
                common::lines::draw(&d, true);
                (if msaa { "lines_msaa4" } else { "lines" }, 4, 4)
            } else if matches!(scene, Scene::Decals) {
                common::stencil::decals(
                    &d,
                    windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
                );
                ("decals", 5, 5)
            } else if matches!(scene, Scene::DepthLayers) {
                common::stencil::layers(
                    &d,
                    windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
                    false,
                );
                ("depth_layers", 7, 7)
            } else if matches!(scene, Scene::Stencil) {
                common::stencil::volume(
                    &d,
                    windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
                );
                ("stencil", 4, 5)
            } else if matches!(scene, Scene::Lights) {
                common::lights(&d, 0.63);
                ("lights", 1, 16)
            } else if matches!(scene, Scene::Layers) {
                common::layered_materials(&d);
                ("layers", 4, 8)
            } else if matches!(scene, Scene::Matrices) {
                common::texture_matrices(&d, false);
                ("texture_matrices", 3, 8)
            } else if matches!(scene, Scene::AlphaMasks) {
                common::alpha_masks(&d, true);
                ("alpha_masks", 2, 32)
            } else if matches!(scene, Scene::Sprites) {
                common::sprites::draw(&d);
                ("sprites", 3, 131)
            } else if matches!(scene, Scene::Copies) {
                common::copies::layers(&d);
                ("copies", 7, 5)
            } else if matches!(scene, Scene::Filter) {
                common::copies::half(&d);
                ("filter", 2, 129)
            } else if matches!(scene, Scene::TexturePatch) {
                common::copies::patch(&d, 47);
                ("texture_patch", 8, 2)
            } else if matches!(scene, Scene::Targets) {
                common::targets::draw(&d);
                ("targets", 6, 2)
            } else if matches!(scene, Scene::TargetChain) {
                let textures = common::targets::Images::new(&d);
                textures.chain(&d, 65);
                textures.finish_chain(&d);
                ("target_chain", 8, 1)
            } else if matches!(scene, Scene::Viewports) {
                common::viewports::draw(
                    &d,
                    windows::Win32::Graphics::Direct3D9::D3DMULTISAMPLE_NONE,
                );
                ("viewports", 5, 8)
            } else if matches!(scene, Scene::CompactMasks) {
                common::masks::draw(&d);
                ("compact_masks", 4, 3)
            } else if matches!(scene, Scene::DynamicMap) {
                common::dynamic_map::draw(&d);
                ("dynamic_map", 5, 8)
            } else if matches!(scene, Scene::LargeTexture) {
                common::last_texel(&d, true);
                ("large_texture", 3, 32)
            } else if matches!(scene, Scene::Perspective) {
                common::horizon_scene(&d, false, false);
                ("perspective", 3, 3)
            } else if matches!(scene, Scene::Depth) {
                common::depth_scene(&d);
                ("depth", 2, 1025)
            } else if matches!(scene, Scene::Dense) {
                common::instanced_scene(&d, 5303);
                ("dense", 2, 5304)
            } else {
                common::texture_stages(&d);
                ("texture_stages", 2, 16)
            };
            let window = if matches!(scene, Scene::Depth) {
                host.0
            } else {
                Default::default()
            };
            d.Present(null(), null(), window, null()).unwrap();
            ok((device_api.poll)(&mut record));
            println!("D3D9 {name} {record:?}");
            assert_eq!(
                (record.frames, record.uploads, record.accepted_draws),
                (1, uploads, draws)
            );
        } else if matches!(scene, Scene::Reset) {
            common::reset_sequence(&d);
            ok((device_api.poll)(&mut record));
            println!("D3D9 resets {record:?}");
            assert_eq!(
                (record.frames, record.native_frames, record.uploads),
                (3, 0, 3)
            );
        } else if matches!(scene, Scene::Dynamic) {
            common::dynamic_geometry(&d);
            d.Present(null(), null(), Default::default(), null())
                .unwrap();
            ok((device_api.poll)(&mut record));
            println!("D3D9 dynamic {record:?}");
            assert_eq!(
                (record.frames, record.uploads, record.accepted_draws),
                (1, 2, 2)
            );
        } else if matches!(scene, Scene::Skin) {
            common::pose_sequence(&d, |frame| {
                ok((device_api.poll)(&mut record));
                assert_eq!(record.frames, frame + 1);
                assert_eq!(record.uploads, 1);
                assert_eq!(record.replayed_draws, 0);
            });
            println!("D3D9 skin vertices=294912 {record:?}");
            assert_eq!(
                (record.frames, record.uploads, record.accepted_draws),
                (28, 1, 28 * 192)
            );
        } else if matches!(scene, Scene::Alternating) {
            for frame in 0..24 {
                common::tile_grid(&d, false, frame % 2, true);
                d.Present(null(), null(), Default::default(), null())
                    .unwrap();
                ok((device_api.poll)(&mut record));
                assert_eq!(record.uploads, if frame == 0 { 512 } else { 1024 });
            }
            assert_eq!(
                (record.frames, record.native_frames, record.rejected_draws),
                (24, 0, 0)
            );
            assert_eq!(
                (record.accepted_draws, record.replayed_draws),
                (24 * 512, 0)
            );
            println!("D3D9 alternating {record:?}");
        } else if matches!(scene, Scene::Tiles) {
            for change in [false, false, true] {
                common::tiles(&d, change);
                d.Present(null(), null(), Default::default(), null())
                    .unwrap();
                ok((device_api.poll)(&mut record));
                assert_eq!(record.uploads, 1);
            }
            assert_eq!(record.accepted_draws, 1536);
            assert_eq!(record.frames, 3);
            println!("D3D9 tiles {record:?}");
        } else {
            common::begin_native(&d);
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, points.as_ptr().cast(), 28)
                .unwrap();
            points.fill(0);
            d.EndScene().unwrap();
            d.Present(null(), null(), Default::default(), null())
                .unwrap();
            ok((device_api.poll)(&mut record));
            assert_eq!(
                (record.frames, record.native_frames, record.accepted_draws),
                (1, 0, 1)
            );
        }
        ok((device_api.stop)());
        assert_eq!((device_api.finish)(null_mut(), 0), PENDING);
        drop(d);
        assert!((device_api.finish)(output.as_mut_ptr(), 1) < 0);
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let hr = (device_api.finish)(output.as_mut_ptr(), output.len() as u32);
            if hr != PENDING {
                ok(hr);
                break;
            }
            PeekMessageW(&mut MSG::default(), null_mut(), 0, 0, PM_NOREMOVE);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!((device_api.poll)(&mut record) < 0);
    }
    let differences = output.iter().zip(&expected).filter(|(p, q)| p != q).count();
    println!(
        "D3D9 window frames={} compared={} differences={differences}",
        record.frames,
        expected.len()
    );
    assert_eq!(differences, 0);
}

fn main() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = std::fs::canonicalize(
        args.next()
            .ok_or_else(|| std::io::Error::other("pass an ASI file to load"))?,
    )?;
    let mut flags = SOFTWARE;
    let mut startup = false;
    let mut stages = false;
    for arg in args {
        match arg.to_str() {
            Some("--hardware") => flags = 0,
            Some("--warp") => flags = SOFTWARE,
            Some("--startup") => startup = true,
            Some("--stages") => stages = true,
            _ => {
                return Err(std::io::Error::other(
                    "expected --hardware, --warp, --startup or --stages",
                ));
            }
        }
    }
    if stages && (startup || flags != 0) {
        return Err(std::io::Error::other(
            "use --hardware --stages for the material test",
        ));
    }
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: use only a trusted build. The named export is resolved on this
    // exact module. Stop all renderer threads before dropping the DLL reference.
    unsafe {
        let dll = LoadLibraryExW(
            wide.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
        );
        if dll.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let address = GetProcAddress(dll, c"SampRendererV1".as_ptr().cast())
            .expect("missing renderer export");
        let entry: Entry = std::mem::transmute(address);
        let api = &*entry();
        assert_eq!(api.bytes as usize, size_of::<Api>());
        if !stages {
            for _ in 0..2 {
                exercise(api, flags);
            }
        }
        if flags == 0 && !startup {
            let raw =
                GetProcAddress(dll, c"SampD3D9ExV1".as_ptr().cast()).expect("missing 9Ex export");
            let entry: OutputEntry = std::mem::transmute(raw);
            let output = &*entry();
            assert_eq!(output.bytes as usize, size_of::<Output9>());
            if !stages {
                exercise_output(api, output);
            }
            let raw =
                GetProcAddress(dll, c"SampD3D9V1".as_ptr().cast()).expect("missing D3D9 export");
            let entry: DeviceEntry = std::mem::transmute(raw);
            let device_api = &*entry();
            assert_eq!(device_api.bytes as usize, size_of::<DeviceApi>());
            for scene in [
                Scene::Stages,
                Scene::Gradient,
                Scene::Reset,
                Scene::Tiles,
                Scene::Alternating,
                Scene::Sprites,
                Scene::Targets,
                Scene::TargetChain,
                Scene::Copies,
                Scene::Filter,
                Scene::TexturePatch,
                Scene::Skin,
                Scene::Dynamic,
                Scene::Lights,
                Scene::TextureStages,
                Scene::Layers,
                Scene::AlphaMasks,
                Scene::Matrices,
                Scene::LargeTexture,
                Scene::DynamicMap,
                Scene::CompactMasks,
                Scene::Viewports,
                Scene::Depth,
                Scene::Dense,
                Scene::Perspective,
                Scene::Stencil,
                Scene::DepthLayers,
                Scene::Decals,
                Scene::Lines { msaa: false },
                Scene::Lines { msaa: true },
                Scene::ShaderDepth,
                Scene::Palette,
                Scene::Effect(0),
                Scene::Effect(1),
                Scene::Effect(14),
                Scene::Effect(2),
                Scene::Effect(3),
                Scene::Effect(33),
                Scene::Effect(34),
                Scene::Effect(101),
                Scene::Effect(102),
                Scene::Effect(103),
            ] {
                if !stages || matches!(scene, Scene::Stages) {
                    exercise_device(api, device_api, scene);
                }
            }
        }
        if FreeLibrary(dll) == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}
