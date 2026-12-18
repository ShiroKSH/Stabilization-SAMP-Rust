//! Native entry point for an in-process renderer host.
//!
//! The host owns the DLL reference and calls the table from one producer thread.
//! Keep each input array readable and stable until the call returns. Outputs must
//! be writable, aligned and disjoint from all inputs. One session owns the module
//! at a time. Pump window messages between stop and finish. Only unload after a
//! successful finish or a terminal failure that closed the session.
use super::d3d9::{Indices, Stream};
use super::{
    Blend, Draw, Driver, Frame, Matrix, Mesh, RenderWorker, Renderer, SharedFrames, Texture,
    invalid,
};
use crate::{executor::Executor, hardware::Layout};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{E_FAIL, E_POINTER, HWND};
use windows::Win32::Graphics::Direct3D9::{
    D3DFORMAT, D3DPRIMITIVETYPE, IDirect3DDevice9Ex, IDirect3DSurface9,
};
use windows::core::{Error, IUnknown, Interface, Result};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

pub const SOFTWARE: u32 = 1;
pub const VSYNC: u32 = 2;
pub const PENDING: i32 = 1;

#[repr(C)]
#[derive(Default)]
pub struct Options {
    pub window: *mut c_void,
    pub size: [u32; 2],
    pub threads: u32,
    pub flags: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Array<T> {
    pub data: *const T,
    pub len: u32,
}
impl<T> Array<T> {
    pub fn from_slice(items: &[T]) -> Self {
        Self {
            data: items.as_ptr(),
            len: items
                .len()
                .try_into()
                .expect("native slice exceeds 32 bits"),
        }
    }

    unsafe fn view(&self, max: usize) -> Result<&[T]> {
        let n = self.len as usize;
        if n == 0 {
            return Ok(&[]);
        }
        if n > max
            || self.data.is_null()
            || !self.data.is_aligned()
            || n.checked_mul(size_of::<T>()).is_none_or(|bytes| {
                bytes > isize::MAX as usize || self.data.addr().checked_add(bytes).is_none()
            })
        {
            return Err(invalid("invalid native array"));
        }
        // SAFETY: the owner supplies a live initialized span through this call.
        Ok(unsafe { std::slice::from_raw_parts(self.data, n) })
    }
}
#[repr(C)]
pub struct Model {
    pub fvf: u32,
    pub stride: u32,
    pub primitive: i32,
    pub vertices: Array<u8>,
    pub indices16: Array<u16>,
    pub indices32: Array<u32>,
    pub palette: Array<Matrix>,
}
#[repr(C)]
pub struct Raster {
    pub size: [u32; 2],
    pub format: u32,
    pub pitch: u32,
    pub bytes: Array<u8>,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Object {
    pub model: u32,
    pub texture: u32,
    pub world: Matrix,
    pub tint: [u8; 4],
    pub alpha_test: u8,
    /// 0 opaque, 1 alpha, 2 additive, 3 screen overlay.
    pub blend: u8,
    pub reserved: [u8; 2],
}
#[repr(C)]
pub struct Snapshot {
    pub clear: [f32; 4],
    pub view_projection: Matrix,
    pub objects: Array<Object>,
}
#[repr(C)]
#[derive(Default, Debug)]
pub struct Counters {
    pub submitted: u64,
    pub replaced: u64,
    pub rendered: u64,
    pub completed: u64,
    pub draw_calls: u32,
    pub instances: u32,
    pub culled: u32,
    pub helper_items: u32,
    pub cpu_mask: u32,
    pub peak: u32,
    pub finished: u32,
    pub error: i32,
}

/// Every function returns an HRESULT. IDs are nonzero and scoped to their
/// resource type. A zero texture ID selects white. Reuse an ID to replace it.
#[repr(C)]
pub struct Api {
    pub bytes: u32,
    pub open: unsafe extern "C" fn(*const Options) -> i32,
    pub model: unsafe extern "C" fn(u32, *const Model) -> i32,
    pub texture: unsafe extern "C" fn(u32, *const Raster) -> i32,
    pub release: unsafe extern "C" fn(u32, u32) -> i32,
    pub submit: unsafe extern "C" fn(*const Snapshot) -> i32,
    pub poll: unsafe extern "C" fn(*mut Counters) -> i32,
    pub stop: unsafe extern "C" fn() -> i32,
    /// Pass null and zero to skip readback, or a full width * height RGBA array.
    pub finish: unsafe extern "C" fn(*mut [u8; 4], u32) -> i32,
}
pub type Entry = extern "C" fn() -> *const Api;

/// Optional shared output on the producer thread. Pass a borrowed COM interface
/// to open and copy. The host still submits frames and stops through Api.
#[repr(C)]
pub struct Output9 {
    pub bytes: u32,
    pub open: unsafe extern "C" fn(*const Options, *mut c_void) -> i32,
    pub copy: unsafe extern "C" fn(*mut c_void, *mut u64) -> i32,
}
pub type OutputEntry = extern "C" fn() -> *const Output9;

struct Active {
    owner: u32,
    size: [u32; 2],
    pool: Arc<Executor>,
    worker: RenderWorker,
    models: HashMap<u32, Mesh>,
    images: HashMap<u32, Texture>,
}
struct Sessions {
    direct: Option<Active>,
    device9: bool,
    #[cfg(target_arch = "x86")]
    game: std::sync::Weak<crate::game_device::Metrics>,
}
static ACTIVE: Mutex<Sessions> = Mutex::new(Sessions {
    direct: None,
    device9: false,
    #[cfg(target_arch = "x86")]
    game: std::sync::Weak::new(),
});

impl Sessions {
    fn game_active(&self) -> bool {
        #[cfg(target_arch = "x86")]
        {
            self.game.strong_count() != 0
        }
        #[cfg(not(target_arch = "x86"))]
        {
            false
        }
    }
}

#[cfg(target_arch = "x86")]
pub(crate) fn reserve_game(metrics: &Arc<crate::game_device::Metrics>) -> bool {
    let Ok(mut sessions) = ACTIVE.try_lock() else {
        return false;
    };
    if sessions.device9 || sessions.direct.is_some() || sessions.game_active() {
        return false;
    }
    sessions.game = Arc::downgrade(metrics);
    true
}

// Never take ACTIVE from the log thread. Entry points reject a contended
// session lock to prevent reentrant calls during a window message.
#[cfg(target_arch = "x86")]
static MONITOR: Mutex<Option<super::worker::Observer>> = Mutex::new(None);

#[cfg(target_arch = "x86")]
pub(crate) fn session_status() -> String {
    let snapshot = MONITOR
        .lock()
        .ok()
        .and_then(|item| item.as_ref()?.snapshot());
    let Some((stopping, state)) = snapshot else {
        return "renderer=unattached".into();
    };
    let mode = if state.latest.as_ref().is_some_and(Result::is_err) {
        "failed"
    } else if stopping {
        "stopping"
    } else {
        "attached"
    };
    format!(
        "renderer={mode} frames_total={} replaced_total={} output_busy_total={} prepared_total={} helper_prepared_total={} prepare_mask={:08X} prepare_peak={} hiz_frames_total={} hiz_tests_total={} hiz_sampled_total={} hiz_hidden_sampled_total={} hiz_error={:08X} hbao_frames_total={} late_mouse_frames_total={} camera_redraws_total={} motion_redraws_total={} render_passes_total={} frame_limit={} texture_passes_total={} texture_draws_total={} motion_joints_total={} helper_motion_joints_total={} joint_mask={:08X} joint_peak={} colour_copies_total={}",
        state.rendered,
        state.replaced,
        state.output_busy,
        state.preparation.items,
        state.preparation.helpers,
        state.preparation.mask,
        state.preparation.peak,
        state.hierarchical_frames,
        state.depth_candidates,
        state.sampled_candidates,
        state.sampled_hidden,
        state.depth_error.unwrap_or_default(),
        state.ambient_frames,
        state.late_frames,
        state.camera_redraws,
        state.motion_redraws,
        state.passes,
        state.frame_limit,
        state.texture_passes,
        state.texture_draws,
        state.joints.items,
        state.joints.helpers,
        state.joints.mask,
        state.joints.peak,
        state.colour_copies
    )
}

#[cfg(target_arch = "x86")]
pub(super) fn observe(worker: &RenderWorker) {
    if let Ok(mut monitor) = MONITOR.lock() {
        *monitor = Some(worker.observer());
    }
}

pub(super) fn select_pool(threads: u32) -> Result<Arc<Executor>> {
    #[cfg(target_arch = "x86")]
    if let Some(engine) = crate::renderware::LIVE.get()
        && (threads == 0 || threads as usize == engine.pool.lanes())
    {
        return Ok(engine.pool.clone());
    }
    let layout = Layout::discover(false, threads).map_err(|_| Error::from_hresult(E_FAIL))?;
    Ok(Arc::new(
        Executor::new(layout.helpers()).map_err(|_| Error::from_hresult(E_FAIL))?,
    ))
}
thread_local! {
    // The device is single-threaded. Only the producer retains the 9Ex reader.
    static READER:RefCell<Option<SharedFrames>>=const{RefCell::new(None)};
}

fn caller() -> u32 {
    // SAFETY: this API has no preconditions.
    unsafe { GetCurrentThreadId() }
}
fn enter(action: impl FnOnce(&mut Option<Active>) -> Result<i32>) -> i32 {
    let Ok(mut session) = ACTIVE.try_lock() else {
        return E_FAIL.0;
    };
    if session.game_active()
        || session.device9
        || session.direct.as_ref().is_some_and(|s| s.owner != caller())
    {
        return E_FAIL.0;
    }
    action(&mut session.direct).unwrap_or_else(|e| e.code().0)
}
pub(super) fn enter_device(action: impl FnOnce(&mut bool) -> Result<i32>) -> i32 {
    let Ok(mut sessions) = ACTIVE.try_lock() else {
        return E_FAIL.0;
    };
    if sessions.game_active() || sessions.direct.is_some() {
        return E_FAIL.0;
    }
    action(&mut sessions.device9).unwrap_or_else(|e| e.code().0)
}
fn run(action: impl FnOnce(&mut Active) -> Result<()>) -> i32 {
    enter(|slot| {
        action(slot.as_mut().ok_or_else(|| invalid("closed renderer"))?)?;
        Ok(0)
    })
}
unsafe fn read<'a, T>(record: *const T) -> Result<&'a T> {
    if record.is_null() || !record.is_aligned() {
        return Err(Error::from_hresult(E_POINTER));
    }
    // SAFETY: host guarantees a readable record for this call.
    Ok(unsafe { &*record })
}

unsafe extern "C" fn open(input: *const Options) -> i32 {
    unsafe { start(input, None) }
}
unsafe fn start(input: *const Options, legacy: Option<&IDirect3DDevice9Ex>) -> i32 {
    enter(|slot| {
        let cfg = unsafe { read(input)? };
        if slot.is_some() || cfg.threads > 32 || cfg.flags & !(SOFTWARE | VSYNC) != 0 {
            return Err(invalid("active renderer or invalid options"));
        }
        let driver = if cfg.flags & SOFTWARE != 0 {
            Driver::Warp
        } else {
            Driver::Hardware
        };
        let [w, h] = cfg.size;
        let mut renderer = Renderer::new(driver, w, h)?;
        let reader = if let Some(device) = legacy {
            if !cfg.window.is_null() || cfg.flags != 0 {
                return Err(invalid("shared output requires hardware and no window"));
            }
            Some(renderer.share_with(device)?)
        } else if !cfg.window.is_null() {
            renderer.attach_window(HWND(cfg.window), cfg.flags & VSYNC != 0)?;
            None
        } else {
            None
        };
        let pool = select_pool(cfg.threads)?;
        let worker =
            RenderWorker::spawn(renderer, pool.clone()).map_err(|_| Error::from_hresult(E_FAIL))?;
        #[cfg(target_arch = "x86")]
        observe(&worker);
        if reader.is_some() {
            READER.replace(reader);
        }
        *slot = Some(Active {
            owner: caller(),
            size: cfg.size,
            pool,
            worker,
            models: HashMap::new(),
            images: HashMap::new(),
        });
        Ok(0)
    })
}

unsafe extern "C" fn open9(input: *const Options, raw: *mut c_void) -> i32 {
    // SAFETY: the host supplies a borrowed COM interface on its device thread.
    let Some(unknown) = (unsafe { IUnknown::from_raw_borrowed(&raw) }) else {
        return E_POINTER.0;
    };
    match unknown.cast::<IDirect3DDevice9Ex>() {
        Ok(device) => unsafe { start(input, Some(&device)) },
        Err(e) => e.code().0,
    }
}
unsafe extern "C" fn copy9(raw: *mut c_void, serial: *mut u64) -> i32 {
    enter(|slot| {
        if slot.is_none() || serial.is_null() || !serial.is_aligned() {
            return Err(Error::from_hresult(E_POINTER));
        }
        // SAFETY: QueryInterface obtains a temporary reference only for this copy.
        let host = unsafe { IUnknown::from_raw_borrowed(&raw) }
            .ok_or_else(|| Error::from_hresult(E_POINTER))?;
        let surface = host.cast::<IDirect3DSurface9>()?;
        let id = READER.with_borrow_mut(|current| {
            current
                .as_mut()
                .ok_or_else(|| invalid("no shared output"))?
                .copy_latest(&surface)
        })?;
        unsafe {
            serial.write(id.unwrap_or(0));
        }
        Ok(if id.is_some() { 0 } else { PENDING })
    })
}

unsafe extern "C" fn model(id: u32, input: *const Model) -> i32 {
    run(|s| {
        if id == 0 || (s.models.len() >= 65536 && !s.models.contains_key(&id)) {
            return Err(invalid("invalid model id or model limit"));
        }
        let m = unsafe { read(input)? };
        // SAFETY: the host retains the complete stream through upload and the
        // executor joins all work before returning. Only immutable GPU handles survive.
        let source = unsafe {
            Stream {
                fvf: m.fvf,
                stride: m.stride as usize,
                primitive: D3DPRIMITIVETYPE(m.primitive),
                extent: s.size,
                vertices: m.vertices.view(256 << 20)?,
                palette: m.palette.view(256)?,
                indices: match (m.indices16.len, m.indices32.len) {
                    (0, 0) => Indices::Sequential,
                    (_, 0) => Indices::Short(m.indices16.view(16_777_216)?),
                    (0, _) => Indices::Long(m.indices32.view(16_777_216)?),
                    _ => return Err(invalid("conflicting index widths")),
                },
            }
        };
        let (mesh, _) = source.upload(&s.worker.assets(), &s.pool)?;
        s.models.insert(id, mesh);
        Ok(())
    })
}
unsafe extern "C" fn texture(id: u32, input: *const Raster) -> i32 {
    run(|s| {
        if id == 0 || (s.images.len() >= 65536 && !s.images.contains_key(&id)) {
            return Err(invalid("invalid texture id or texture limit"));
        }
        let r = unsafe { read(input)? };
        let image = s
            .worker
            .assets()
            .raster(r.size, D3DFORMAT(r.format), r.pitch, unsafe {
                r.bytes.view(256 << 20)?
            })?;
        s.images.insert(id, image);
        Ok(())
    })
}
unsafe extern "C" fn release(model: u32, texture: u32) -> i32 {
    run(|s| {
        if model != 0 {
            s.models.remove(&model);
        }
        if texture != 0 {
            s.images.remove(&texture);
        }
        Ok(())
    })
}
unsafe extern "C" fn submit(input: *const Snapshot) -> i32 {
    run(|s| {
        let packet = unsafe { read(input)? };
        let objects = unsafe { packet.objects.view(262144)? };
        if !packet
            .clear
            .iter()
            .chain(packet.view_projection.iter().flatten())
            .all(|n| n.is_finite())
        {
            return Err(invalid("invalid camera or clear color"));
        }
        let mut frame = Frame {
            clear: packet.clear,
            view_projection: packet.view_projection,
            draws: Vec::with_capacity(objects.len()),
        };
        for item in objects {
            let mesh = s
                .models
                .get(&item.model)
                .ok_or_else(|| invalid("unknown mesh"))?
                .clone();
            let texture = if item.texture == 0 {
                None
            } else {
                Some(
                    s.images
                        .get(&item.texture)
                        .ok_or_else(|| invalid("unknown texture"))?
                        .clone(),
                )
            };
            let blend = match item.blend {
                0 => Blend::Opaque,
                1 => Blend::Alpha,
                2 => Blend::Additive,
                3 => Blend::Overlay,
                _ => return Err(invalid("invalid blend mode")),
            };
            if item.reserved != [0; 2] || !item.world.iter().flatten().all(|n| n.is_finite()) {
                return Err(invalid("invalid model transform or reserved field"));
            }
            frame.draws.push(Draw {
                copy_phase: 0,
                viewport: None,
                output: None,
                depth_pass: None,
                program: None,
                pose: None,
                mesh,
                texture,
                world: item.world,
                tint: item.tint,
                alpha_test: item.alpha_test,
                alpha_comparison: None,
                blend,
                raster: Default::default(),
                fog: Default::default(),
                lighting: None,
                stage: Default::default(),
                uv1: false,
                uv_transform: None,
                detail: None,
            });
        }
        s.worker.submit(frame)?;
        Ok(())
    })
}
unsafe extern "C" fn poll(result: *mut Counters) -> i32 {
    run(|s| {
        if result.is_null() || !result.is_aligned() {
            return Err(Error::from_hresult(E_POINTER));
        }
        let finished = s.worker.is_finished();
        let progress = s.worker.progress();
        let mut record = Counters {
            submitted: progress.submitted,
            rendered: progress.rendered,
            replaced: progress.replaced,
            completed: progress.completed,
            finished: finished.into(),
            ..Default::default()
        };
        match progress.latest {
            Some(Ok(stats)) => {
                record.instances = stats.instances as u32;
                record.culled = stats.culled as u32;
                record.draw_calls = stats.draws as u32;
                record.helper_items = stats.preparation.offloaded as u32;
                record.peak = stats.preparation.peak;
                record.cpu_mask = stats.preparation.cpu_mask as u32;
            }
            Some(Err(e)) => record.error = e.code().0,
            None => (),
        }
        // SAFETY: one writable counters record supplied by the caller.
        unsafe {
            result.write(record);
        }
        Ok(())
    })
}
unsafe extern "C" fn stop() -> i32 {
    run(|s| {
        s.worker.close();
        Ok(())
    })
}

unsafe extern "C" fn finish(pixels: *mut [u8; 4], count: u32) -> i32 {
    enter(|slot| {
        let active = slot.as_ref().ok_or_else(|| invalid("closed renderer"))?;
        if !active.worker.is_finished() {
            return Ok(PENDING);
        }
        if (pixels.is_null() && count != 0)
            || (!pixels.is_null() && count != active.size[0] * active.size[1])
        {
            return Err(invalid("invalid pixel buffer length"));
        }
        let s = slot.take().ok_or_else(|| invalid("closed renderer"))?;
        drop(READER.take());
        let (mut renderer, progress) = s.worker.join().map_err(|_| Error::from_hresult(E_FAIL))?;
        if let Some(result) = progress.latest {
            result?;
        }
        if !pixels.is_null() {
            if progress.rendered == 0 {
                return Err(invalid("no rendered frame"));
            }
            let output = renderer.pixels()?;
            // SAFETY: host supplied exactly the validated number of RGBA pixels.
            unsafe {
                std::ptr::copy_nonoverlapping(output.as_ptr(), pixels, output.len());
            }
        }
        Ok(0)
    })
}
static API: Api = Api {
    bytes: size_of::<Api>() as u32,
    open,
    model,
    texture,
    release,
    submit,
    poll,
    stop,
    finish,
};

#[unsafe(no_mangle)]
pub extern "C" fn SampRendererV1() -> *const Api {
    &API
}

static OUTPUT: Output9 = Output9 {
    bytes: size_of::<Output9>() as u32,
    open: open9,
    copy: copy9,
};

#[unsafe(no_mangle)]
pub extern "C" fn SampD3D9ExV1() -> *const Output9 {
    &OUTPUT
}

#[cfg(all(test, target_arch = "x86"))]
#[test]
fn logging_never_rejects_submissions_or_owns_a_session() {
    let cfg = Options {
        size: [8, 8],
        flags: SOFTWARE,
        threads: 1,
        ..Default::default()
    };
    let packet = Snapshot {
        clear: [0.; 4],
        view_projection: super::IDENTITY,
        objects: Array::from_slice(&[]),
    };
    // SAFETY: the test owns the only native session and all its input records.
    unsafe {
        assert_eq!(open(&cfg), 0);
        std::thread::scope(|scope| {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let reading = barrier.clone();
            scope.spawn(move || {
                reading.wait();
                for _ in 0..512 {
                    assert!(session_status().starts_with("renderer=attached "));
                }
            });
            barrier.wait();
            for _ in 0..512 {
                assert_eq!(submit(&packet), 0);
            }
        });
        assert_eq!(stop(), 0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            let code = finish(std::ptr::null_mut(), 0);
            if code != PENDING {
                assert_eq!(code, 0);
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(session_status(), "renderer=unattached");
    }
}
