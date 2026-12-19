//! A host-owned IDirect3DDevice9 interface for applications submitting ordinary
//! D3D9 calls. Supported frames feed the Rust renderer at Present. A native
//! barrier replays earlier packets on the original device before forwarding.
mod buffers;
mod declaration;
pub mod host;
mod input;
mod interface;
mod lights;
// Resource interfaces expose the owning front end and forward native metadata.
macro_rules! resource_methods {
    ($impl:ident, $($field:ident).+) => {
        impl IDirect3DResource9_Impl for $impl {
            fn GetDevice(&self) -> Result<IDirect3DDevice9> {
                Ok(self.$($field).+.clone())
            }
            fn SetPrivateData(
                &self,
                id: *const GUID,
                data: *const c_void,
                len: u32,
                flags: u32,
            ) -> Result<()> {
                unsafe { self.native.SetPrivateData(id, data, len, flags) }
            }
            fn GetPrivateData(
                &self,
                id: *const GUID,
                data: *mut c_void,
                len: *mut u32,
            ) -> Result<()> {
                unsafe { self.native.GetPrivateData(id, data, len) }
            }
            fn FreePrivateData(&self, id: *const GUID) -> Result<()> {
                unsafe { self.native.FreePrivateData(id) }
            }
            fn SetPriority(&self, p: u32) -> u32 {
                unsafe { self.native.SetPriority(p) }
            }
            fn GetPriority(&self) -> u32 {
                unsafe { self.native.GetPriority() }
            }
            fn PreLoad(&self) {
                unsafe { self.native.PreLoad() }
            }
            fn GetType(&self) -> D3DRESOURCETYPE {
                unsafe { self.native.GetType() }
            }
        }
    };
}
use resource_methods;
mod resources;
mod stage;
mod state;
mod targets;
mod textures;
use super::merger::{self, Clear};
use super::{Anisotropy, Assets, Driver, Frame, Progress, RenderWorker, Renderer, invalid};
use crate::executor::{Executor, Report};
use input::{Packet, RawDraw};
use state::Material;
use std::cell::{RefCell, RefMut};
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::{Error, Interface, Result};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, MSG, PM_QS_SENDMESSAGE, PeekMessageW,
};

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct Totals {
    pub frames: u64,
    pub native_frames: u64,
    pub accepted_draws: u64,
    pub replayed_draws: u64,
    pub rejected_draws: u64,
    pub uploads: u64,
    pub helper_uploads: u64,
    pub upload_mask: u32,
    pub upload_peak: u32,
}

const CAPTURE_BYTES: usize = 32 << 20;
const MAX_PACKETS: usize = 8192;
const MAX_STATE_BLOCKS: usize = 4096;
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowOptions {
    /// Request a zero DXGI sync interval, including after device resets.
    pub immediate_d3d11: bool,
    pub occlusion: super::Occlusion,
    pub ambient: u32,
    pub adaptive_filtering: bool,
    pub motion_hz: u32,
    pub frame_limit: u32,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct FrameWork {
    pub lookup: Report,
    pub textures: Report,
    pub indices: Report,
    pub quads: Report,
    pub reused_quads: usize,
    pub assembly: Report,
}

struct Batch {
    offscreen: Option<targets::Attachment>,
    copies: Vec<targets::Snapshot>,
    replayed: usize,
    awaiting_copy: bool,
    byte_limit: usize,
    packet_limit: usize,
    target: IDirect3DSurface9,
    pool: Arc<Executor>,
    texture_work: Report,
    index_work: Report,
    mouse: Option<super::camera::Sample>,
    clear: Option<[f32; 4]>,
    filtering: Anisotropy,
    depth: Option<Clear<f32>>,
    stencil: Option<Clear>,
    packets: Vec<Packet>,
    state_blocks: usize,
    textures: HashMap<usize, Arc<textures::Surface>>,
    previous_textures: HashMap<usize, std::sync::Weak<textures::Surface>>,
    bytes: usize,
}
#[derive(PartialEq)]
enum Phase {
    Ready,
    Resetting,
    Lost,
    Closed,
}

struct State {
    immediate_d3d11: bool,
    #[cfg(target_arch = "x86")]
    game: Option<Arc<crate::game_device::Metrics>>,
    #[cfg(target_arch = "x86")]
    native_hud: Option<super::hud::NativeHud>,
    cache: resources::Cache,
    targets: targets::Targets,
    extra_outputs: u32,
    layout: declaration::Cache,
    programs: super::shaders::Cache,
    outputs: super::merger::Cache,
    lights: lights::Slots,
    pool: Arc<Executor>,
    assets: Assets,
    filter: Option<(Instant, Anisotropy)>,
    ambient: bool,
    mouse: Option<super::camera::Mouse>,
    motion_interval: Option<Duration>,
    history: super::motion::History,
    worker: Option<RenderWorker>,
    size: [u32; 2],
    samples: u32,
    scene: bool,
    phase: Phase,
    retry_at: Option<Instant>,
    native_reason: Option<&'static str>,
    has_output: bool,
    batch: Option<Batch>,
    totals: Totals,
    reason: Option<Error>,
}

#[repr(C)]
struct Device {
    table: &'static IDirect3DDevice9_Vtbl,
    refs: AtomicU32,
    owner: u32,
    output_window: HWND,
    state: RefCell<State>,
    native: IDirect3DDevice9,
    buffers: buffers::Registry,
    textures: textures::Registry,
    replay_changed: AtomicBool,
}

/// Pass device() to the owner of the drawing commands instead of passing the
/// backing device. Keep COM calls on the creation thread. Use a window-bound
/// renderer for presentation or an offscreen renderer for frame verification.
pub struct Adapter {
    device: IDirect3DDevice9,
}
impl Adapter {
    /// Alternate D3D9 and D3D11 presentation on the window's owning thread.
    /// Use a fresh adapter after a device reset or change of display mode.
    pub fn windowed(native: &IDirect3DDevice9, pool: Arc<Executor>) -> Result<Self> {
        Self::windowed_with_occlusion(native, pool, super::Occlusion::Auto)
    }

    pub fn windowed_with_occlusion(
        native: &IDirect3DDevice9,
        pool: Arc<Executor>,
        mode: super::Occlusion,
    ) -> Result<Self> {
        Self::windowed_with_options(
            native,
            pool,
            WindowOptions {
                occlusion: mode,
                ..Default::default()
            },
        )
    }

    pub fn windowed_with_options(
        native: &IDirect3DDevice9,
        pool: Arc<Executor>,
        options: WindowOptions,
    ) -> Result<Self> {
        Self::windowed_setup(native, pool, options, |_, _| {})
    }

    pub(crate) fn windowed_setup(
        native: &IDirect3DDevice9,
        pool: Arc<Executor>,
        options: WindowOptions,
        configure: impl FnOnce(&mut Renderer, &Executor),
    ) -> Result<Self> {
        let p = Self::presentation(native)?;
        let samples = state::samples(p.MultiSampleType, p.MultiSampleQuality)?;
        let mut gpu = Renderer::create(
            Driver::Hardware,
            p.BackBufferWidth,
            p.BackBufferHeight,
            samples,
            true,
        )?;
        gpu.set_occlusion(options.occlusion);
        gpu.set_ambient_occlusion(options.ambient)?;
        gpu.attach_display(
            p.hDeviceWindow,
            !options.immediate_d3d11
                && p.PresentationInterval != D3DPRESENT_INTERVAL_IMMEDIATE as u32,
            true,
        )?;
        configure(&mut gpu, &pool);
        let adapter = Self::wrap(native, gpu, pool, p.hDeviceWindow)?;
        adapter.inner().borrow()?.immediate_d3d11 = options.immediate_d3d11;
        if options.adaptive_filtering {
            adapter.adaptive_filtering(true)?;
        }
        if options.motion_hz != 0 {
            adapter.set_motion_hz(options.motion_hz)?;
        }
        if options.frame_limit != 0 {
            adapter.set_frame_limit(options.frame_limit)?;
        }
        Ok(adapter)
    }

    fn presentation(native: &IDirect3DDevice9) -> Result<D3DPRESENT_PARAMETERS> {
        let mut p = D3DPRESENT_PARAMETERS::default();
        // SAFETY: query only the application's own device and its primary HWND.
        unsafe {
            if native.GetNumberOfSwapChains() != 1 {
                return Err(invalid("requires one D3D9 swap chain"));
            }
            native.GetSwapChain(0)?.GetPresentParameters(&mut p)?;
            if !p.Windowed.as_bool()
                || p.SwapEffect != D3DSWAPEFFECT_DISCARD
                || p.hDeviceWindow.is_invalid()
                || GetWindowThreadProcessId(p.hDeviceWindow.0, std::ptr::null_mut())
                    != GetCurrentThreadId()
                || ![
                    D3DPRESENT_INTERVAL_IMMEDIATE,
                    D3DPRESENT_INTERVAL_ONE,
                    D3DPRESENT_INTERVAL_DEFAULT,
                ]
                .contains(&(p.PresentationInterval as i32))
            {
                return Err(invalid("unsupported D3D9 presentation settings"));
            }
        }
        Ok(p)
    }

    pub fn new(native: &IDirect3DDevice9, renderer: Renderer, pool: Arc<Executor>) -> Result<Self> {
        Self::wrap(native, renderer, pool, HWND::default())
    }

    fn check_device(native: &IDirect3DDevice9) -> Result<()> {
        let mut creation = D3DDEVICE_CREATION_PARAMETERS::default();
        // SAFETY: query a caller-owned live device on its owner thread.
        unsafe {
            native.GetCreationParameters(&mut creation)?;
        }
        if creation.BehaviorFlags & D3DCREATE_MULTITHREADED as u32 != 0 {
            return Err(invalid("requires a single-threaded D3D9 device"));
        }
        if creation.BehaviorFlags & D3DCREATE_PUREDEVICE as u32 != 0 {
            state::check_queries(native).map_err(|_| invalid("unreadable pure device state"))?;
        }
        Ok(())
    }

    fn wrap(
        native: &IDirect3DDevice9,
        mut renderer: Renderer,
        pool: Arc<Executor>,
        output_window: HWND,
    ) -> Result<Self> {
        Self::check_device(native)?;
        let size = renderer.size();
        let samples = renderer.samples();
        if state::full_target(native, size, samples)?.is_none() {
            return Err(invalid("unexpected initial back buffer"));
        }
        let assets = renderer.assets();
        if !renderer.target.stencil {
            renderer.target =
                super::target::Target::new(&assets.device, size[0], size[1], samples, true)?;
        }
        let ambient = renderer.ambient.is_some();
        let worker =
            RenderWorker::spawn(renderer, pool.clone()).map_err(|_| Error::from_hresult(E_FAIL))?;
        #[cfg(target_arch = "x86")]
        super::bridge::observe(&worker);
        let state = State {
            immediate_d3d11: false,
            #[cfg(target_arch = "x86")]
            game: None,
            #[cfg(target_arch = "x86")]
            native_hud: None,
            cache: Default::default(),
            targets: Default::default(),
            extra_outputs: targets::extra_outputs(native),
            layout: Default::default(),
            programs: Default::default(),
            outputs: Default::default(),
            lights: lights::Slots::initial(native),
            pool,
            assets,
            filter: None,
            ambient,
            mouse: None,
            motion_interval: None,
            history: Default::default(),
            worker: Some(worker),
            size,
            samples,
            scene: false,
            phase: Phase::Ready,
            retry_at: None,
            native_reason: None,
            has_output: false,
            batch: None,
            totals: Totals::default(),
            reason: None,
        };
        let proxy = Box::new(Device {
            table: &interface::METHODS,
            refs: AtomicU32::new(1),
            owner: unsafe { GetCurrentThreadId() },
            output_window,
            state: RefCell::new(state),
            native: native.clone(),
            buffers: Default::default(),
            textures: Default::default(),
            replay_changed: AtomicBool::new(true),
        });
        // SAFETY: Device begins with a static SDK-typed vtable. Its single initial
        // COM reference is transferred into the wrapper and reclaimed by Release.
        Ok(Self {
            device: unsafe { IDirect3DDevice9::from_raw(Box::into_raw(proxy).cast()) },
        })
    }
    fn inner(&self) -> &Device {
        // SAFETY: only new constructs an Adapter, and self owns a COM reference.
        unsafe { &*self.device.as_raw().cast::<Device>() }
    }
    pub fn device(&self) -> &IDirect3DDevice9 {
        &self.device
    }
    /// Upgrade linear mipmapped world textures on the next full frame.
    /// Explicit D3D9 anisotropy settings and HUD draws remain unchanged.
    pub fn adaptive_filtering(&self, enable: bool) -> Result<Anisotropy> {
        let mut state = self.inner().borrow()?;
        state.filter = enable.then(|| (Instant::now(), state.assets.recommended_anisotropy()));
        Ok(state.filter.map_or(Anisotropy::Off, |(_, a)| a))
    }
    #[cfg(target_arch = "x86")]
    pub(crate) fn for_game(
        self,
        metrics: Arc<crate::game_device::Metrics>,
        hud: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<IDirect3DDevice9> {
        let mut state = self.inner().borrow()?;
        state.native_hud =
            hud.map(|visible| super::hud::NativeHud::new(state.pool.telemetry(), visible.clone()));
        state.game = Some(metrics);
        drop(state);
        Ok(self.device)
    }
    pub fn totals(&self) -> Totals {
        self.inner().state.borrow().totals
    }
    /// Full native state blocks retained for replay of the current frame.
    pub fn pending_state_blocks(&self) -> usize {
        self.inner()
            .state
            .borrow()
            .batch
            .as_ref()
            .map_or(0, |batch| batch.state_blocks)
    }
    /// Geometry comparisons for the last submitted D3D11 frame, including hits.
    pub fn last_lookup(&self) -> crate::executor::Report {
        self.inner().state.borrow().cache.work.lookup
    }
    /// Parallel assembly of draw commands in the last submitted D3D9 frame.
    pub fn last_assembly(&self) -> crate::executor::Report {
        self.inner().state.borrow().cache.work.assembly
    }
    /// Blocks compared or copied for large texture levels in the last submitted frame.
    pub fn last_texture_work(&self) -> crate::executor::Report {
        self.inner().state.borrow().cache.work.textures
    }
    /// Indices decoded for the last submitted frame. Reused data is excluded.
    pub fn last_index_work(&self) -> Report {
        self.inner().state.borrow().cache.work.indices
    }
    /// Newly decoded screen primitives in the last submitted D3D9 frame.
    pub fn last_quad_work(&self) -> Report {
        self.inner().state.borrow().cache.work.quads
    }
    /// Distinct screen primitives reused from the preceding submitted frame.
    pub fn last_reused_quads(&self) -> usize {
        self.inner().state.borrow().cache.work.reused_quads
    }
    pub fn last_error(&self) -> Option<Error> {
        self.inner().state.borrow().reason.clone()
    }
    pub fn progress(&self) -> Option<Progress> {
        self.inner()
            .state
            .borrow()
            .worker
            .as_ref()
            .map(RenderWorker::progress)
    }
    /// Begin sampling relative mouse motion at the next full target clear.
    pub fn track_mouse(&self, mouse: Option<super::camera::Mouse>) -> Result<()> {
        let mut state = self.inner().borrow()?;
        if state.phase != Phase::Ready || state.batch.is_some() {
            return Err(invalid("mouse changes require an idle adapter"));
        }
        state.drain()?;
        state.mouse = mouse;
        Ok(())
    }

    /// Pace Direct3D 11 output without delaying native frames or device resets.
    pub fn set_frame_limit(&self, fps: u32) -> Result<()> {
        self.inner()
            .borrow()?
            .worker
            .as_ref()
            .ok_or_else(|| invalid("missing render worker"))?
            .set_frame_limit(fps)
    }

    /// Smooth unambiguous rigid objects between two translated frames.
    /// Zero disables interpolation. This can add up to one tick of visual delay.
    pub fn set_motion_hz(&self, hz: u32) -> Result<()> {
        if hz != 0 && !(32..=1000).contains(&hz) {
            return Err(invalid("invalid motion update frequency"));
        }
        let mut state = self.inner().borrow()?;
        if state.phase != Phase::Ready || state.batch.is_some() {
            return Err(invalid("motion changes require an idle adapter"));
        }
        state.drain()?;
        state.history = Default::default();
        state.motion_interval =
            (hz != 0).then(|| Duration::from_nanos(1_000_000_000u64.div_ceil(u64::from(hz))));
        Ok(())
    }

    pub fn close(&self) -> Result<()> {
        self.inner().fallback("close", interface::Access::Native)?;
        self.inner().borrow()?.stop();
        Ok(())
    }
    /// Pump the application's messages until the worker has finished. Once
    /// closed, outstanding device references continue to use native rendering.
    pub fn finish(&self) -> Result<Option<(Renderer, Progress)>> {
        let mut state = self.inner().borrow()?;
        if state.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(None);
        }
        let worker = state
            .worker
            .take()
            .ok_or_else(|| invalid("renderer already returned"))?;
        drop(state);
        Ok(Some(
            worker.join().map_err(|_| Error::from_hresult(E_FAIL))?,
        ))
    }
}

impl State {
    fn report_frame(&mut self, translated: bool) {
        self.targets.forget();
        #[cfg(target_arch = "x86")]
        if let Some(game) = &self.game {
            use crate::game_device::Output;
            let output = if self.phase == Phase::Closed
                || self.worker.as_ref().is_none_or(RenderWorker::is_finished)
            {
                Output::Stopped
            } else if translated {
                Output::Translated
            } else if self.retry_at.is_some() || self.phase != Phase::Ready {
                Output::Waiting
            } else {
                Output::Native(self.native_reason.unwrap_or("no_scene"))
            };
            let defer = game.record(self.totals, output, self.cache.work);
            if output == Output::Stopped && self.worker.is_some() {
                self.stop();
                self.cache = Default::default();
                // The in-game module stays pinned. Allow the worker to release
                // its GPU objects without blocking the window's message loop.
                self.worker.take();
            } else if defer && self.phase == Phase::Ready && self.retry_at.is_none() {
                // A long menu or loading screen can end at any time. Drop
                // scene resources but keep the same device and idle worker.
                self.retry_at = Some(Instant::now() + Duration::from_secs(2));
                self.cache = Default::default();
                self.layout = Default::default();
                self.targets = Default::default();
            }
        }
        self.native_reason = None;
    }
    fn stop(&mut self) {
        self.targets = Default::default();
        self.outputs = Default::default();
        self.programs = Default::default();
        self.mouse = None;
        self.history = Default::default();
        self.layout = Default::default();
        self.phase = Phase::Closed;
        if let Some(worker) = &self.worker {
            worker.close();
        }
    }

    fn drain(&self) -> Result<()> {
        let Some(worker) = &self.worker else {
            return Ok(());
        };
        worker.pause_camera();
        Self::wait_for(|| Ok(worker.idle() || worker.is_finished()))
    }

    fn wait_for(mut done: impl FnMut() -> Result<bool>) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(2);
        while !done()? {
            if Instant::now() >= until {
                return Err(Error::from_hresult(E_FAIL));
            }
            // DXGI may send synchronous messages while presenting. Dispatch only
            // sent messages, without consuming any posted window/input events.
            unsafe {
                PeekMessageW(
                    &mut MSG::default(),
                    std::ptr::null_mut(),
                    0,
                    0,
                    PM_QS_SENDMESSAGE,
                );
            }
            std::thread::yield_now();
        }
        Ok(())
    }
    fn flush(&mut self, d: &IDirect3DDevice9) -> Result<()> {
        self.sync_native(d).map(drop)
    }

    fn sync_native(&mut self, d: &IDirect3DDevice9) -> Result<Option<Batch>> {
        let Some(mut batch) = self.batch.take() else {
            return Ok(None);
        };
        if batch.offscreen.is_some() {
            return Ok(None);
        }
        if batch.packets.len() == batch.replayed {
            return Ok(Some(batch));
        }
        // An unsupported draw or target dependency must observe the old
        // commands before it runs. Restore the caller's state even on error.
        unsafe {
            let current = d.CreateStateBlock(D3DSBT_ALL)?;
            if !self.scene {
                d.BeginScene()?;
            }
            let answer = (|| -> Result<()> {
                let mut images = HashMap::new();
                // Clear calls already reached D3D9. Restore depth and stencil
                // independently, including a final clear with no consumer.
                let mut active_depth = batch.depth;
                let mut active_stencil = batch.stencil;
                let mut reset = |z: Option<Clear<f32>>, s: Option<Clear>| -> Result<()> {
                    let z = z.filter(|stamp| Some(*stamp) != active_depth);
                    let s = s.filter(|stamp| Some(*stamp) != active_stencil);
                    if z.is_some() || s.is_some() {
                        let flags = (if z.is_some() { D3DCLEAR_ZBUFFER } else { 0 })
                            | (if s.is_some() { D3DCLEAR_STENCIL } else { 0 });
                        d.SetViewport(&D3DVIEWPORT9 {
                            Width: self.size[0],
                            Height: self.size[1],
                            MaxZ: 1.,
                            ..Default::default()
                        })?;
                        d.SetRenderState(D3DRS_SCISSORTESTENABLE, 0)?;
                        d.Clear(
                            0,
                            std::ptr::null(),
                            flags as u32,
                            0,
                            z.map_or(1., |stamp| stamp.value),
                            s.map_or(0, |stamp| u32::from(stamp.value)),
                        )?;
                        active_depth = z.or(active_depth);
                        active_stencil = s.or(active_stencil);
                    }
                    Ok(())
                };
                for packet in &batch.packets[batch.replayed..] {
                    // Pass changes start a state block restoring viewport and scissor.
                    reset(
                        packet.material.depth,
                        packet.material.output.as_ref().and_then(|b| b.initial),
                    )?;
                    packet.replay(d, &mut images)?;
                    self.totals.replayed_draws += 1;
                }
                reset(batch.depth, batch.stencil)
            })();
            let restored = current.Apply();
            let ended = if !self.scene { d.EndScene() } else { Ok(()) };
            answer.and(restored).and(ended)?;
        }
        batch.replayed = batch.packets.len();
        Ok(Some(batch))
    }

    fn send(&mut self) -> Result<()> {
        let now = self.motion_interval.map(|_| Instant::now());
        let worker = self
            .worker
            .as_ref()
            .ok_or_else(|| invalid("missing render worker"))?;
        let batch = self
            .batch
            .as_ref()
            .ok_or_else(|| invalid("no complete scene"))?;
        let prior = self
            .targets
            .prepare(batch, &self.assets, &mut self.totals)?;
        let mut frame = self.cache.prepare(
            batch,
            &self.assets,
            self.size,
            &self.pool,
            &mut self.totals,
            &prior.images,
        )?;
        self.cache.work.include(prior.work);
        if !prior.copies.is_empty() {
            let mut phase = 0;
            for (i, draw) in frame.draws.iter_mut().enumerate() {
                while prior.copies.get(phase).is_some_and(|op| op.after <= i) {
                    phase += 1;
                }
                draw.copy_phase = phase as u8;
            }
        }
        let camera = batch
            .mouse
            .as_ref()
            .and_then(|_| batch.projection(self.size, true));
        let projection = if self.ambient && camera.is_none() {
            batch.projection(self.size, false)
        } else {
            camera
        };
        let motion = now.zip(self.motion_interval).and_then(|(now, interval)| {
            let poses = batch
                .packets
                .iter()
                .zip(&frame.draws)
                .map(|(packet, draw)| {
                    use super::motion::Transform;
                    let model = if super::occlusion::depth(draw.blend).0 {
                        packet
                            .material
                            .model
                            .map(Transform::Rigid)
                            .or_else(|| draw.pose.clone().map(Transform::Skeleton))
                    } else {
                        None
                    };
                    (&draw.mesh, model)
                });
            self.history.capture(now, interval, poses)
        });
        worker.submit_scene(
            frame,
            projection,
            camera.and(batch.mouse.clone()),
            motion,
            prior.passes,
            prior.copies,
        )?;
        Ok(())
    }
}
impl Device {
    fn borrow(&self) -> Result<RefMut<'_, State>> {
        if unsafe { GetCurrentThreadId() } != self.owner {
            return Err(invalid("wrong device thread"));
        }
        self.state
            .try_borrow_mut()
            .map_err(|_| Error::from_hresult(E_FAIL))
    }
    fn scene(&self, live: bool) {
        self.replay_changed.store(true, Relaxed);
        if let Ok(mut state) = self.borrow() {
            state.scene = live;
        }
    }
    fn full_clear(&self, state: &State, area: Option<D3DRECT>) -> Option<IDirect3DSurface9> {
        let [w, h] = state.size;
        if area.is_some_and(|r| [r.x1, r.y1, r.x2, r.y2] != [0, 0, w as i32, h as i32])
            || state::clip(&self.native, state.size)
                .ok()?
                .is_some_and(|r| r != [0, 0, w, h])
        {
            return None;
        }
        state::full_target(&self.native, state.size, state.samples).ok()?
    }

    fn subpass(
        &self,
        area: Option<D3DRECT>,
        flags: u32,
        depth: f32,
        stencil: u32,
        clear: impl FnOnce() -> windows::core::HRESULT,
    ) -> Option<windows::core::HRESULT> {
        let mut state = self.borrow().ok()?;
        let batch = state.batch.as_ref()?;
        let count = batch.packets.len();
        // A depth clear would destroy the depth written by the native
        // prefix. Replay the suffix before clearing if it still needs it.
        if count == 0 || batch.awaiting_copy || (batch.replayed > 0 && count > batch.replayed) {
            return None;
        }
        let (size, samples) = if let Some(output) = &batch.offscreen {
            if !output.covers(self, area, &batch.target) {
                return None;
            }
            (output.size, 1)
        } else {
            self.full_clear(&state, area)?;
            (state.size, state.samples)
        };
        let has_stencil = flags & D3DCLEAR_STENCIL as u32 != 0;
        if !merger::matching_depth(&self.native, size, samples, has_stencil) {
            return None;
        }
        let batch = state.batch.as_mut()?;
        let hr = clear();
        if hr.is_ok() {
            self.replay_changed.store(true, Relaxed);
            if flags & D3DCLEAR_ZBUFFER as u32 != 0 {
                batch.depth = Some(Clear {
                    after: count,
                    value: depth,
                });
            }
            if has_stencil {
                batch.stencil = Some(Clear {
                    after: count,
                    value: stencil as u8,
                });
            }
        }
        Some(hr)
    }

    fn before_clear(&self) -> Result<Option<Batch>> {
        let mut state = self.borrow()?;
        if state.batch.as_ref().is_some_and(|b| !b.packets.is_empty()) {
            state.native_reason = Some("clear");
            state.flush(&self.native)?;
        }
        Ok(state.batch.take().filter(|b| !b.awaiting_copy))
    }
    fn clear(
        &self,
        color: u32,
        flags: u32,
        depth: f32,
        stencil: u32,
        area: Option<D3DRECT>,
        previous: Option<Batch>,
    ) {
        let Ok(mut state) = self.borrow() else { return };
        if state.phase != Phase::Ready
            || state.extra_outputs != 0
            || state
                .retry_at
                .is_some_and(|deadline| Instant::now() < deadline)
            || state.worker.as_ref().is_none_or(RenderWorker::is_finished)
        {
            return;
        }
        let (target, offscreen) = match self.full_clear(&state, area) {
            Some(surface) => (surface, None),
            None => {
                let Some((surface, attachment)) = targets::Attachment::detect(self, area) else {
                    return;
                };
                (surface, Some(attachment))
            }
        };
        let (extent, samples) = offscreen
            .as_ref()
            .map_or((state.size, state.samples), |a| (a.size, 1));
        let [b, g, r, a] = color.to_le_bytes();
        // Only a valid clear can start a retry. Repeated Present calls
        // without geometry must not push the deadline into the future.
        state.retry_at = None;
        if flags & D3DCLEAR_TARGET as u32 != 0 {
            state.native_reason = None;
        }
        if state
            .filter
            .is_some_and(|(t, _)| t.elapsed() >= Duration::from_secs(2))
        {
            state.filter = Some((Instant::now(), state.assets.recommended_anisotropy()));
        }
        let mut batch = previous.unwrap_or_else(|| Batch {
            copies: Vec::new(),
            replayed: 0,
            awaiting_copy: false,
            byte_limit: CAPTURE_BYTES - state.targets.bytes(),
            packet_limit: MAX_PACKETS - state.targets.packets(),
            previous_textures: if offscreen.is_some() {
                HashMap::new()
            } else {
                std::mem::take(&mut state.cache.previous_textures)
            },
            offscreen,
            target,
            pool: state.pool.clone(),
            texture_work: Default::default(),
            index_work: Default::default(),
            mouse: None,
            filtering: Anisotropy::Off,
            clear: None,
            depth: None,
            stencil: None,
            packets: Vec::new(),
            state_blocks: 0,
            textures: HashMap::new(),
            bytes: 0,
        });
        // A depth-only clear cannot start an independent colour frame. Merge
        // full clears only until the first draw or a native target barrier.
        if flags & D3DCLEAR_ZBUFFER as u32 != 0 {
            if depth != 1. && !merger::matching_depth(&self.native, extent, samples, false) {
                return;
            }
            batch.depth = Some(Clear {
                after: 0,
                value: depth,
            });
        }
        if flags & D3DCLEAR_STENCIL as u32 != 0 {
            batch.stencil =
                merger::matching_depth(&self.native, extent, samples, true).then_some(Clear {
                    after: 0,
                    value: stencil as u8,
                });
        }
        if flags & D3DCLEAR_TARGET as u32 != 0 {
            batch.clear = Some([r, g, b, a].map(|x| f32::from(x) / 255.));
            state.targets.expose(&mut batch);
            if batch.offscreen.is_none() {
                batch.mouse = state.mouse.as_ref().and_then(super::camera::Mouse::sample);
                batch.filtering = state.filter.map_or(Anisotropy::Off, |(_, a)| a);
            }
        }
        state.batch = Some(batch);
    }
    fn begin_reset(&self) -> Result<()> {
        let mut state = self.borrow()?;
        if state.phase == Phase::Resetting {
            return Err(invalid("nested device reset"));
        }
        state.drain()?;
        if state.phase == Phase::Closed {
            return Ok(());
        }
        // Release all native state blocks and vertex declarations before Reset.
        // The application owns the managed buffers, which survive a reset.
        state.phase = Phase::Resetting;
        state.programs.reset();
        state.retry_at = None;
        state.native_reason = None;
        state.batch = None;
        state.scene = false;
        state.has_output = false;
        state.history = Default::default();
        state.layout = Default::default();
        state.cache = Default::default();
        state.targets = Default::default();
        state.lights = Default::default();
        self.replay_changed.store(true, Relaxed);
        if let Some(mouse) = &state.mouse {
            mouse.reset();
        }
        Ok(())
    }
    fn end_reset(&self, success: bool) {
        let Ok(mut state) = self.borrow() else { return };
        if state.phase != Phase::Resetting {
            return;
        }
        if !success {
            // A lost device cannot be queried until a later Reset succeeds.
            state.phase = Phase::Lost;
        } else if let Err(error) = self.resume(&mut state) {
            state.reason = Some(error);
            state.stop();
        } else {
            state.reason = None;
            state.phase = Phase::Ready;
        }
        #[cfg(target_arch = "x86")]
        if let Some(game) = &state.game {
            game.reset(success, state.phase == Phase::Closed);
        }
    }
    fn resume(&self, state: &mut State) -> Result<()> {
        use std::sync::mpsc::TryRecvError;
        Adapter::check_device(&self.native)?;
        let p = Adapter::presentation(&self.native)?;
        let size = [p.BackBufferWidth, p.BackBufferHeight];
        let samples = state::samples(p.MultiSampleType, p.MultiSampleQuality)?;
        if p.hDeviceWindow != self.output_window
            || state::full_target(&self.native, size, samples)?.is_none()
        {
            return Err(invalid("changed output window or unsupported back buffer"));
        }
        let worker = state
            .worker
            .as_ref()
            .ok_or_else(|| invalid("missing render worker"))?;
        let vsync = !state.immediate_d3d11
            && p.PresentationInterval != D3DPRESENT_INTERVAL_IMMEDIATE as u32;
        let reply = worker.reset_display(size, samples, vsync)?;
        State::wait_for(|| match reply.try_recv() {
            Ok(result) => result.map(|()| true),
            Err(TryRecvError::Empty) => Ok(false),
            Err(TryRecvError::Disconnected) => Err(Error::from_hresult(E_FAIL)),
        })?;
        state.lights = lights::Slots::initial(&self.native);
        state.extra_outputs = targets::extra_outputs(&self.native);
        state.size = size;
        state.samples = samples;
        Ok(())
    }
    fn fallback(&self, reason: &'static str, access: interface::Access) -> Result<()> {
        use interface::Access;
        let mut state = self.borrow()?;
        if let Some(batch) = &mut state.batch
            && batch.offscreen.is_some()
        {
            match access {
                Access::Read | Access::Source => return Ok(()),
                Access::Depth => {
                    // Recorded draws own their clear stamps. Future draws
                    // need a new clear before relying on a replaced surface.
                    batch.depth = None;
                    batch.stencil = None;
                    return Ok(());
                }
                _ => {}
            }
        }
        if matches!(access, Access::Write) {
            state.targets.forget();
        }
        if state.batch.is_some() {
            state.native_reason = Some(reason);
        }
        if matches!(access, Access::Source) {
            // A request for the back buffer must see current pixels. Keep
            // the prefix solely for a following copy into a local texture.
            if let Some(mut batch) = state.sync_native(&self.native)? {
                batch.awaiting_copy = true;
                state.batch = Some(batch);
            }
            return Ok(());
        }
        state.flush(&self.native)
    }
    fn native_draw(&self, result: windows::core::HRESULT) -> windows::core::HRESULT {
        if result.is_err()
            && let Ok(mut state) = self.borrow()
        {
            state.batch = None;
        }
        result
    }
    unsafe fn record(&self, raw: RawDraw) -> Result<bool> {
        let mut state = self.borrow()?;
        let state = &mut *state;
        let Some(batch) = &mut state.batch else {
            return Ok(false);
        };
        if batch.awaiting_copy {
            state.batch = None;
            return Ok(false);
        }
        if batch.clear.is_none() || !state.scene || batch.packets.len() >= batch.packet_limit {
            state.native_reason = Some(if batch.clear.is_none() {
                "missing_colour"
            } else if !state.scene {
                "outside_scene"
            } else {
                "draw_limit"
            });
            state.flush(&self.native)?;
            return Ok(false);
        }
        let immediate = raw.immediate();
        let (extent, samples) = batch
            .offscreen
            .as_ref()
            .map_or((state.size, state.samples), |a| (a.size, 1));
        let mut stage = "declaration";
        let result = state
            .layout
            .read(&self.native)
            .and_then(|input| {
                stage = "shader";
                let program = state.programs.capture(&self.native, input.fvf)?;
                stage = "material";
                let mut material =
                    Material::read(self, input, extent, samples, batch, &state.lights, program)?;
                stage = "output";
                material.output = state.outputs.capture(
                    &self.native,
                    &state.assets,
                    material.blend,
                    batch.stencil,
                    material.bias,
                )?;
                Ok(material)
            })
            .and_then(|material| unsafe {
                stage = "geometry";
                raw.capture(
                    self,
                    material,
                    samples,
                    batch,
                    !self.replay_changed.swap(false, Relaxed),
                )
            })
            .and_then(|packet| {
                let bytes = packet.captured_bytes(batch.packets.last());
                if bytes > batch.byte_limit - batch.bytes
                    || (packet.has_state() && batch.state_blocks >= MAX_STATE_BLOCKS)
                {
                    stage = "budget";
                    Err(invalid("draw exceeds frame budget"))
                } else {
                    Ok((packet, bytes))
                }
            });
        let (packet, bytes) = match result {
            Ok(packet) => packet,
            Err(error) => {
                state.native_reason = Some(match error.message().as_str() {
                    "external write-only buffer" => "external_buffer",
                    "unavailable write-only range" => "buffer_range",
                    "native rendering state" => "render_state",
                    "unsupported blend state" => "blend",
                    "unsupported depth state" => "depth",
                    "unsupported sampler state" => "sampler",
                    "unsupported shader instructions" => "program",
                    "native programmable fog" => "program_fog",
                    "unsupported texture storage or size" | "unsupported texture storage" => {
                        "texture_storage"
                    }
                    "native texture operation" => "texture_operation",
                    "unsupported vertex declaration element" => "vertex_element",
                    "unsupported vertex stride" => "vertex_stride",
                    "unsupported vertex declaration" => "vertex_layout",
                    "native line style" => "line",
                    "native point draw" => "point",
                    _ => stage,
                });
                state.reason = Some(error);
                state.totals.rejected_draws += 1;
                state.flush(&self.native)?;
                return Ok(false);
            }
        };
        // Both UP variants clear stream zero. Indexed UP also clears the current
        // index buffer. Preserve those observable side effects on the native device.
        if batch.offscreen.is_none()
            && let Some(indexed) = immediate
        {
            unsafe {
                self.native.SetStreamSource(0, None, 0, 0)?;
                if indexed {
                    self.native.SetIndices(None)?;
                }
            }
        }
        batch.bytes += bytes;
        batch.state_blocks += usize::from(packet.has_state());
        batch.packets.push(packet);
        if batch.offscreen.is_some() {
            // The application's native texture remains the authoritative
            // image for any later access outside the translated main scene.
            return Ok(false);
        }
        state.totals.accepted_draws += 1;
        Ok(true)
    }
    fn present(&self, full: bool) -> Result<bool> {
        let mut state = self.borrow()?;
        if full
            && !state.scene
            && state
                .batch
                .as_ref()
                .is_some_and(|b| b.offscreen.is_none() && !b.awaiting_copy && !b.packets.is_empty())
            && unsafe { self.native.TestCooperativeLevel().is_ok() }
        {
            match state.send() {
                Ok(()) => {
                    state.batch = None;
                    state.has_output = true;
                    state.totals.frames += 1;
                    state.report_frame(true);
                    return Ok(true);
                }
                Err(error) => {
                    state.native_reason = Some("submit");
                    state.reason = Some(error);
                }
            }
        } else if !full {
            state.native_reason = Some("partial_present");
        }
        state.flush(&self.native)?;
        state.drain()?;
        state.history = Default::default();
        state.totals.native_frames += 1;
        state.report_frame(false);
        #[cfg(target_arch = "x86")]
        {
            let size = state.size;
            if full
                && !state.scene
                && state.phase == Phase::Ready
                && state.extra_outputs == 0
                && state.native_hud.is_some()
                && matches!(
                    state::full_target(&self.native, size, state.samples),
                    Ok(Some(_))
                )
                && let Some(hud) = &mut state.native_hud
            {
                let _ = hud.draw(&self.native, size);
            }
        }
        Ok(false)
    }
}
