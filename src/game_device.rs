//! Opt-in windowed presentation for the supported 32-bit RenderWare host.
//! The system or SA-MP D3D9 device is owned by the window thread. Never transfer its
//! interface during a vector calculation or from the bootstrap thread.
use crate::executor::{Executor, WorkTotals};
use crate::renderer::{
    bridge,
    camera::{Mouse, raw},
    device9::{Adapter, FrameWork, Totals, WindowOptions},
};
use crate::startup::{lookup, page_contains};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{
        AtomicBool, AtomicPtr, AtomicU32, AtomicUsize,
        Ordering::{AcqRel, Acquire, Release},
    },
};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D9::{
    D3DDEVICE_CREATION_PARAMETERS, D3DDEVTYPE_HAL, IDirect3DDevice9, IDirect3DDevice9_Vtbl,
    IDirect3DDevice9Ex,
};
use windows::core::Interface;
use windows_sys::Win32::System::{LibraryLoader::*, Memory::*, SystemInformation::*, Threading::*};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, KillTimer, SetTimer, TIMERPROC,
};

// Retail 1.0 US x86 SDK data. RsGlobal.ps starts with the application's HWND.
const PLATFORM: usize = 0xc17040 + 20;
const DEVICE: usize = 0xc97c28;
const WRITABLE: &[u32] = &[PAGE_READWRITE, PAGE_EXECUTE_READWRITE];

const STARTUP: Duration = Duration::from_secs(120);
pub(crate) mod panel;

#[derive(Clone, Copy)]
pub(crate) struct Pending {
    table: usize,
    settings: crate::settings::Settings,
    until: Instant,
}
struct Plan {
    request: Pending,
    window: usize,
    owner: u32,
    controls: OnceLock<Controls>,
}

struct Controls {
    mouse: Option<Mouse>,
    hud: Option<Arc<AtomicBool>>,
    panel: bool,
    first_probe: Instant,
}
static PLAN: OnceLock<Plan> = OnceLock::new();
static OWNER: AtomicU32 = AtomicU32::new(0);
static TIMER: AtomicUsize = AtomicUsize::new(0);
static STATE: Mutex<Status> = Mutex::new(Status::Info("off"));

enum Status {
    Info(&'static str),
    Running(Weak<Metrics>),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    Translated,
    Native(&'static str),
    Waiting,
    Stopped,
}
#[derive(Default)]
struct Sample {
    samp: bool,
    totals: Totals,
    lookups: WorkTotals,
    textures: WorkTotals,
    indices: WorkTotals,
    quads: WorkTotals,
    reused_quads: u64,
    assembly: WorkTotals,
    consecutive_native: u32,
    retries: u64,
    last_native: Option<&'static str>,
    resets: u64,
    reset_errors: u64,
    lost: bool,
    stopped: bool,
}
#[derive(Default)]
pub(crate) struct Metrics(Mutex<Sample>);
impl Metrics {
    pub fn reset(&self, success: bool, stopped: bool) {
        if let Ok(mut snapshot) = self.0.lock() {
            snapshot.resets += u64::from(success);
            snapshot.reset_errors += u64::from(!success);
            snapshot.lost = !success;
            snapshot.stopped |= stopped;
            snapshot.consecutive_native = 0;
        }
    }

    pub fn record(&self, totals: Totals, output: Output, work: FrameWork) -> bool {
        let Ok(mut snapshot) = self.0.lock() else {
            return true;
        };
        if snapshot.consecutive_native >= 120
            && matches!(output, Output::Translated | Output::Native(_))
        {
            snapshot.retries += 1;
        }
        match output {
            Output::Native(reason) => {
                snapshot.last_native = Some(reason);
                snapshot.consecutive_native = snapshot.consecutive_native.saturating_add(1);
            }
            Output::Translated => {
                snapshot.lookups.add(work.lookup);
                snapshot.textures.add(work.textures);
                snapshot.indices.add(work.indices);
                snapshot.quads.add(work.quads);
                snapshot.reused_quads += work.reused_quads as u64;
                snapshot.assembly.add(work.assembly);
                snapshot.consecutive_native = 0;
            }
            Output::Waiting => {}
            Output::Stopped => snapshot.stopped = true,
        }
        snapshot.totals = totals;
        snapshot.stopped || snapshot.consecutive_native >= 120
    }
}
fn set(value: Status) {
    if let Ok(mut guard) = STATE.lock() {
        *guard = value
    }
}
pub(crate) fn status() -> String {
    let Ok(state) = STATE.lock() else {
        return "d3d9=unknown".into();
    };
    match &*state {
        Status::Info(reason) => format!("d3d9={reason}"),
        Status::Running(weak) => {
            let Some(metrics) = weak.upgrade() else {
                return "d3d9=released".into();
            };
            let Ok(s) = metrics.0.lock() else {
                return "d3d9=unknown".into();
            };
            let mode = if s.stopped {
                "native"
            } else if s.lost {
                "waiting_reset"
            } else if s.consecutive_native >= 120 {
                "retry_wait"
            } else {
                "tracking"
            };
            let mouse = if s.stopped
                || PLAN
                    .get()
                    .is_none_or(|p| p.request.settings.late_mouse == 0)
            {
                "off"
            } else if raw::attached() {
                "attached"
            } else {
                "unavailable"
            };
            let hud = match raw::hud_requested() {
                _ if s.stopped => "off",
                Some(true) => "on",
                Some(false) => "hidden",
                None if PLAN.get().is_some_and(|p| p.request.settings.hud) => "unavailable",
                None => "off",
            };
            let t = s.totals;
            let provider = if s.samp { "samp" } else { "system" };
            format!(
                "d3d9={mode} resets_total={} reset_errors_total={} translated_total={} native_total={} rejected_total={} replayed_total={} uploads_total={} helper_uploads_total={} upload_mask={:08X} upload_peak={} lookups_total={} helper_lookups_total={} lookup_mask={:08X} lookup_peak={} texture_blocks_total={} helper_texture_blocks_total={} texture_mask={:08X} texture_peak={} indices_total={} helper_indices_total={} index_mask={:08X} index_peak={} quads_total={} helper_quads_total={} quad_mask={:08X} quad_peak={} reused_quads_total={} assembly_total={} helper_assembly_total={} assembly_mask={:08X} assembly_peak={} late_mouse={mouse} hud={hud} retries_total={} last_native={} provider={provider}",
                s.resets,
                s.reset_errors,
                t.frames,
                t.native_frames,
                t.rejected_draws,
                t.replayed_draws,
                t.uploads,
                t.helper_uploads,
                t.upload_mask,
                t.upload_peak,
                s.lookups.items,
                s.lookups.helpers,
                s.lookups.mask,
                s.lookups.peak,
                s.textures.items,
                s.textures.helpers,
                s.textures.mask,
                s.textures.peak,
                s.indices.items,
                s.indices.helpers,
                s.indices.mask,
                s.indices.peak,
                s.quads.items,
                s.quads.helpers,
                s.quads.mask,
                s.quads.peak,
                s.reused_quads,
                s.assembly.items,
                s.assembly.helpers,
                s.assembly.mask,
                s.assembly.peak,
                s.retries,
                s.last_native.unwrap_or("none")
            )
        }
    }
}

fn word(addr: usize) -> Option<usize> {
    if !addr.is_multiple_of(align_of::<AtomicUsize>()) || !page_contains(addr, 4, WRITABLE) {
        return None;
    }
    // SAFETY: field in the current supported 32-bit host's live platform data.
    Some(unsafe { AtomicUsize::from_ptr(addr as *mut usize).load(Acquire) })
}
fn window() -> Option<(usize, u32)> {
    let hwnd = word(word(PLATFORM)?)?;
    let mut process = 0;
    // SAFETY: Windows validates this handle. Accept our own window only.
    unsafe {
        let thread = GetWindowThreadProcessId(hwnd as _, &mut process);
        (thread != 0 && process == GetCurrentProcessId()).then_some((hwnd, thread))
    }
}
impl Pending {
    pub fn new(table: usize, settings: crate::settings::Settings) -> Option<Self> {
        (settings.windowed_d3d9 || settings.hud).then(|| Self {
            table,
            settings,
            until: Instant::now() + STARTUP,
        })
    }

    // Only the startup thread probes for the window. Never make a device
    // call here, even if the SDK slot already appears to be populated.
    fn probe(
        &self,
        table: Option<usize>,
        host: Option<(usize, u32)>,
        now: Instant,
    ) -> Result<Option<Plan>, &'static str> {
        if table != Some(self.table) {
            return Err("host_changed");
        }
        let Some((window, owner)) = host else {
            return if now < self.until {
                Ok(None)
            } else {
                Err("no_window")
            };
        };
        Ok(Some(Plan {
            request: *self,
            window,
            owner,
            controls: OnceLock::new(),
        }))
    }

    pub fn poll(&self) -> bool {
        let table = lookup();
        let host = if table == Some(self.table) {
            window()
        } else {
            None
        };
        match self.probe(table, host, Instant::now()) {
            Ok(Some(plan)) => {
                let owner = plan.owner;
                if PLAN.set(plan).is_ok() {
                    set(Status::Info("waiting_owner"));
                    OWNER.store(owner, Release);
                }
            }
            Ok(None) => {
                set(Status::Info("waiting_window"));
                return true;
            }
            Err(reason) => set(Status::Info(reason)),
        }
        false
    }
}
#[inline]
pub(crate) fn defer_on_owner() {
    schedule(Some(on_idle));
}

#[inline]
fn schedule(callback: TIMERPROC) {
    let owner = OWNER.load(Acquire);
    if owner == 0
        || owner != unsafe { GetCurrentThreadId() }
        || OWNER.compare_exchange(owner, 0, AcqRel, Acquire).is_err()
    {
        return;
    }
    // A thread timer uses a system-allocated ID. The module is pinned for the
    // process lifetime. Only the normal message pump may run the callback.
    let id = unsafe { SetTimer(null_mut(), 0, 25, callback) };
    TIMER.store(id, Release);
    set(Status::Info(if id == 0 {
        "no_timer"
    } else {
        "waiting_idle"
    }));
}
fn finish_timer(id: usize) -> bool {
    if id == 0 || TIMER.compare_exchange(id, 0, AcqRel, Acquire).is_err() {
        return false;
    }
    // SAFETY: this is the thread timer created by the calling window owner.
    unsafe {
        KillTimer(null_mut(), id);
    }
    true
}

fn shared_renderer() -> bool {
    // These clients can keep separate native device and resource pointers.
    // A replacement in the RenderWare slot cannot own their full command stream.
    [
        windows_sys::w!("arizona.asi"),
        windows_sys::w!("sampfuncs.asi"),
    ]
    .into_iter()
    .any(|name| !unsafe { GetModuleHandleW(name) }.is_null())
}

unsafe extern "system" fn on_idle(_: *mut c_void, _: u32, id: usize, _: u32) {
    if id == 0 || TIMER.load(Acquire) != id {
        return;
    }
    let (Some(plan), Some(runtime)) = (PLAN.get(), crate::renderware::LIVE.get()) else {
        finish_timer(id);
        return;
    };
    let same = || {
        lookup() == Some(plan.request.table)
            && window() == Some((plan.window, plan.owner))
            && unsafe { GetCurrentThreadId() } == plan.owner
    };
    // SAFETY: the supported edition owns one IDirect3DDevice9 reference in
    // this aligned SDK field. Only its window thread can update it.
    let slot = || {
        page_contains(DEVICE, 4, WRITABLE)
            .then(|| unsafe { AtomicPtr::from_ptr(DEVICE as *mut *mut c_void) })
    };
    unsafe { plan.on_device(id, slot, &runtime.pool, same, shared_renderer) };
}

impl Plan {
    // The slot and window are owned by this thread. Keep the existing timer
    // while CreateDevice is pending. Cancel it before any reentrant DXGI call.
    unsafe fn on_device<'a>(
        &self,
        id: usize,
        slot: impl FnOnce() -> Option<&'a AtomicPtr<c_void>>,
        pool: &Arc<Executor>,
        same: impl Fn() -> bool,
        shared: impl Fn() -> bool,
    ) {
        if id == 0 || TIMER.load(Acquire) != id || unsafe { GetCurrentThreadId() } != self.owner {
            return;
        }
        if !same() {
            if finish_timer(id) {
                set(Status::Info("host_changed"));
            }
            return;
        }
        let s = self.request.settings;
        let native = if !s.windowed_d3d9 {
            Some("hud_only")
        } else if shared() {
            Some("shared_device")
        } else {
            None
        };
        let controls = self.controls.get_or_init(|| {
            let mouse = (native.is_none() && s.late_mouse != 0)
                .then(|| Mouse::with_refresh(s.late_mouse, s.camera_hz).ok())
                .flatten();
            let hud = s.hud.then(|| Arc::new(AtomicBool::new(true)));
            let listening = raw::listen(self.window, mouse.as_ref(), hud.as_ref());
            let panel = listening
                && hud.as_ref().is_some_and(|visible| {
                    panel::start(self.window, pool.telemetry(), visible.clone())
                });
            Controls {
                mouse: mouse.filter(|_| listening),
                hud: hud.filter(|_| listening),
                panel,
                first_probe: Instant::now(),
            }
        });
        if let Some(reason) = native {
            if finish_timer(id) {
                set(Status::Info(reason));
            }
            return;
        }
        let Some(slot) = slot() else {
            if finish_timer(id) {
                set(Status::Info("host_changed"));
            }
            return;
        };
        let raw = slot.load(Acquire);
        if raw.is_null() {
            if Instant::now() < self.request.until {
                set(Status::Info("waiting_device"));
            } else if finish_timer(id) {
                set(Status::Info("no_device"));
            }
            return;
        }
        // A non-null device can still be temporary during game startup.
        // Check the whole interface again on the same thread before any COM call.
        let waiting = Instant::now() < self.request.until;
        if waiting && controls.first_probe.elapsed() < Duration::from_millis(350) {
            set(Status::Info("waiting_device"));
            return;
        }
        if let Err(why) = unsafe { check_table(raw) } {
            if waiting || finish_timer(id) {
                set(Status::Info(why));
            }
            return;
        }
        if !finish_timer(id) {
            return;
        }
        let options = WindowOptions {
            immediate_d3d11: s.immediate_d3d11,
            adaptive_filtering: s.adaptive_filtering,
            occlusion: s.occlusion,
            ambient: s.hbao,
            motion_hz: s.motion_hz,
            frame_limit: s.frame_limit,
        };
        let outcome = unsafe {
            connect(
                slot,
                self.window,
                pool.clone(),
                options,
                controls.mouse.as_ref(),
                controls.hud.as_ref().filter(|_| !controls.panel),
                || same() && !shared(),
            )
        };
        set(match outcome {
            Ok(report) => Status::Running(report),
            Err(reason) => Status::Info(reason),
        });
    }
}

fn system_runtime() -> Option<*mut c_void> {
    let mut name = [0u16; 1024];
    // SAFETY: query only the already-loaded runtime and system directory names.
    unsafe {
        let handle = GetModuleHandleW(windows_sys::w!("d3d9.dll"));
        if handle.is_null() {
            return None;
        }
        let n = GetModuleFileNameW(handle, name.as_mut_ptr(), name.len() as u32) as usize;
        if n == 0 || n >= name.len() {
            return None;
        }
        let actual = String::from_utf16(&name[..n]).ok()?;
        for get in [
            GetSystemDirectoryW as unsafe extern "system" fn(*mut u16, u32) -> u32,
            GetSystemWow64DirectoryW,
        ] {
            let n = get(name.as_mut_ptr(), name.len() as u32) as usize;
            if n == 0 || n >= name.len() {
                continue;
            }
            let directory = String::from_utf16(&name[..n]).ok()?;
            if actual.eq_ignore_ascii_case(&format!(r"{directory}\d3d9.dll")) {
                return Some(handle);
            }
        }
        None
    }
}
fn client_path(game: &str, client: &str) -> bool {
    let Some((folder, exe)) = game.rsplit_once('\\') else {
        return false;
    };
    let Some((parent, file)) = client.rsplit_once('\\') else {
        return false;
    };
    !folder.is_empty()
        && folder.eq_ignore_ascii_case(parent)
        && exe.eq_ignore_ascii_case("gta_sa.exe")
        && file.eq_ignore_ascii_case("samp.dll")
}

fn client_runtime() -> Option<*mut c_void> {
    fn path(module: *mut c_void) -> Option<String> {
        let mut name = [0u16; 1024];
        let n =
            unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
        if n == 0 || n >= name.len() {
            return None;
        }
        String::from_utf16(&name[..n]).ok()
    }
    // Only the already loaded client next to the game can own the proxy.
    let client = unsafe { GetModuleHandleW(windows_sys::w!("samp.dll")) };
    if client.is_null() || !client_path(&path(null_mut())?, &path(client)?) {
        return None;
    }
    Some(client)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Provider {
    System,
    Samp,
}

impl Provider {
    fn method(self, module: *mut c_void, info: &MEMORY_BASIC_INFORMATION) -> bool {
        !module.is_null()
            && info.State == MEM_COMMIT
            && info.Type == MEM_IMAGE
            && info.AllocationBase == module
            && (matches!(info.Protect, PAGE_EXECUTE_READ | PAGE_EXECUTE_WRITECOPY)
                || self == Self::Samp && info.Protect == PAGE_EXECUTE_READWRITE)
    }
}

unsafe fn check_table(raw: *mut c_void) -> Result<Provider, &'static str> {
    if raw.is_null() || !raw.cast::<usize>().is_aligned() || !page_contains(raw.addr(), 4, WRITABLE)
    {
        return Err("device_object");
    }
    // SAFETY: inspect the host's public device on its owner thread. A client
    // proxy must have an immutable table and all methods in the same image.
    unsafe {
        let table = raw.cast::<*const *const c_void>().read();
        let bytes = size_of::<IDirect3DDevice9_Vtbl>();
        if table.is_null()
            || !table.is_aligned()
            || !page_contains(
                table.addr(),
                bytes,
                &[PAGE_READONLY, PAGE_READWRITE, PAGE_EXECUTE_READ],
            )
        {
            return Err("device_table");
        }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        if VirtualQuery(table.cast(), &mut info, size_of_val(&info)) == 0 {
            return Err("device_page");
        }
        let (provider, module) = if info.Type == MEM_IMAGE
            && info.Protect == PAGE_READONLY
            && Some(info.AllocationBase) == client_runtime()
        {
            (Provider::Samp, info.AllocationBase)
        } else {
            (Provider::System, system_runtime().ok_or("runtime_path")?)
        };
        for index in 0..bytes / size_of::<*const c_void>() {
            let address = table.add(index).read();
            if VirtualQuery(address, &mut info, size_of_val(&info)) == 0
                || !provider.method(module, &info)
            {
                return Err(match provider {
                    Provider::System => "device_methods",
                    Provider::Samp => "client_methods",
                });
            }
        }
        Ok(provider)
    }
}

// The caller owns a live native COM reference in slot and runs on its window
// thread. The same predicate revalidates the host after DXGI message dispatch.
unsafe fn connect(
    slot: &AtomicPtr<c_void>,
    expected: usize,
    pool: Arc<Executor>,
    options: WindowOptions,
    mouse: Option<&Mouse>,
    hud: Option<&Arc<AtomicBool>>,
    same: impl FnOnce() -> bool,
) -> Result<Weak<Metrics>, &'static str> {
    let raw = slot.load(Acquire);
    let provider = unsafe { check_table(raw) }.map_err(|_| "nonstandard_device")?;
    // SAFETY: borrow the host reference, then retain it across all driver calls.
    let native = unsafe { IDirect3DDevice9::from_raw_borrowed(&raw) }
        .ok_or("missing_device")?
        .clone();
    let mut cfg = D3DDEVICE_CREATION_PARAMETERS::default();
    unsafe { native.GetCreationParameters(&mut cfg) }.map_err(|_| "device_query")?;
    let mut params = windows::Win32::Graphics::Direct3D9::D3DPRESENT_PARAMETERS::default();
    unsafe {
        native
            .GetSwapChain(0)
            .and_then(|chain| chain.GetPresentParameters(&mut params))
    }
    .map_err(|_| "device_query")?;
    if cfg.DeviceType != D3DDEVTYPE_HAL {
        return Err("software_device");
    }
    if cfg.hFocusWindow.0.addr() != expected
        || params.hDeviceWindow.0.addr() != expected
        || unsafe {
            GetWindowThreadProcessId(cfg.hFocusWindow.0, null_mut()) != GetCurrentThreadId()
        }
    {
        return Err("device_window");
    }
    if native.cast::<IDirect3DDevice9Ex>().is_ok() {
        return Err("extended_device");
    }
    if !params.Windowed.as_bool() {
        return Err("fullscreen");
    }
    if cfg.BehaviorFlags & windows::Win32::Graphics::Direct3D9::D3DCREATE_MULTITHREADED as u32 != 0
    {
        return Err("threaded_device");
    }
    let metrics = Arc::new(Metrics(Mutex::new(Sample {
        samp: provider == Provider::Samp,
        ..Default::default()
    })));
    if !bridge::reserve_game(&metrics) {
        return Err("renderer_busy");
    }
    let report = Arc::downgrade(&metrics);
    let adapter = Adapter::windowed_setup(&native, pool, options, |renderer, executor| {
        if let Some(visible) = hud {
            renderer.enable_hud(executor, visible);
        }
    })
    .map_err(|e| match e.message().as_str() {
        "requires one D3D9 swap chain" => "multiple_chains",
        "unsupported D3D9 presentation settings" => "presentation",
        "unsupported D3D9 multisample pattern" => "multisample",
        "requires a single-threaded D3D9 device" => "threaded_device",
        "unreadable pure device state" => "pure_state",
        "unexpected initial back buffer" => "back_buffer",
        _ => "unsupported_display",
    })?;
    if let Some(mouse) = mouse {
        adapter
            .track_mouse(Some(mouse.clone()))
            .map_err(|_| "device_busy")?;
    }
    let interface = adapter.for_game(metrics, hud).map_err(|_| "device_busy")?;
    if !same() {
        return Err("host_changed");
    }
    slot.compare_exchange(raw, interface.as_raw(), AcqRel, Acquire)
        .map_err(|_| "device_changed")?;
    // SAFETY: transfer exactly one owned reference in each direction. The front
    // end holds a separate reference to the original device for native frames.
    let _ = interface.into_raw();
    drop(unsafe { IDirect3DDevice9::from_raw(raw) });
    Ok(report)
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../examples/common/mod.rs"]
pub(crate) mod fixture;

#[cfg(test)]
mod launch;

#[test]
fn client_proxy_must_belong_to_one_sibling_module() {
    let exe = r"C:\Games\Arizona\gta_sa.exe";
    assert!(client_path(exe, r"c:\games\arizona\samp.DLL"));
    assert!(!client_path(exe, r"C:\Games\Arizona\ext\samp.dll"));
    assert!(!client_path(exe, r"C:\Games\Arizona\other.dll"));
    let module = std::ptr::dangling_mut::<c_void>();
    let mut info = MEMORY_BASIC_INFORMATION {
        AllocationBase: module,
        State: MEM_COMMIT,
        Type: MEM_IMAGE,
        Protect: PAGE_EXECUTE_READWRITE,
        ..Default::default()
    };
    assert!(Provider::Samp.method(module, &info));
    assert!(!Provider::System.method(module, &info));
    assert!(!Provider::Samp.method(null_mut(), &info));
    info.Protect = PAGE_EXECUTE_READ;
    assert!(Provider::Samp.method(module, &info));
    info.Protect |= PAGE_GUARD;
    assert!(!Provider::Samp.method(module, &info));
    info.Protect = PAGE_EXECUTE_READWRITE;
    info.Type = MEM_PRIVATE;
    assert!(!Provider::Samp.method(module, &info));
    info.Type = MEM_IMAGE;
    info.AllocationBase = null_mut();
    assert!(!Provider::Samp.method(module, &info));
}

#[test]
fn stops_paying_for_unsupported_scenes() {
    use crate::executor::Report;
    let metrics = Metrics::default();
    let mut t = Totals::default();
    let lookup = Report {
        items: 192,
        offloaded: 168,
        cpu_mask: 255,
        peak: 8,
        scheduled: true,
    };
    let texture = Report {
        items: 128,
        offloaded: 96,
        ..lookup
    };
    let work = FrameWork {
        lookup,
        textures: texture,
        indices: Report {
            items: 393216,
            offloaded: 331776,
            ..lookup
        },
        quads: Report {
            items: 512,
            offloaded: 416,
            ..lookup
        },
        reused_quads: 41,
        assembly: lookup,
    };
    for _ in 0..119 {
        t.native_frames += 1;
        assert!(!metrics.record(t, Output::Native("material"), work));
    }
    t.frames += 1;
    assert!(!metrics.record(t, Output::Translated, work));
    for _ in 0..119 {
        t.native_frames += 1;
        assert!(!metrics.record(t, Output::Native("material"), work));
    }
    t.native_frames += 1;
    assert!(metrics.record(t, Output::Native("material"), work));
    for _ in 0..2000 {
        t.native_frames += 1;
        assert!(metrics.record(t, Output::Waiting, work));
    }
    assert_eq!(metrics.0.lock().unwrap().retries, 0);
    t.native_frames += 1;
    assert!(metrics.record(t, Output::Native("StretchRect"), work));
    t.frames += 1;
    assert!(!metrics.record(t, Output::Translated, FrameWork::default()));
    let counts = metrics.0.lock().unwrap();
    assert_eq!(counts.retries, 2);
    assert_eq!(counts.last_native, Some("StretchRect"));
    assert_eq!(counts.consecutive_native, 0);
    assert_eq!((counts.assembly.items, counts.assembly.helpers), (192, 168));
    assert_eq!((counts.quads.items, counts.quads.helpers), (512, 416));
    assert_eq!(counts.reused_quads, 41);
    assert_eq!(
        (counts.indices.items, counts.indices.helpers),
        (393216, 331776)
    );
    assert_eq!(
        (
            counts.lookups.items,
            counts.lookups.helpers,
            counts.lookups.mask,
            counts.lookups.peak
        ),
        (192, 168, 255, 8)
    );
    assert_eq!(
        (
            counts.textures.items,
            counts.textures.helpers,
            counts.textures.mask,
            counts.textures.peak
        ),
        (128, 96, 255, 8)
    );
}

#[test]
#[ignore = "requires a desktop and a native D3D9 device"]
fn hardware_owner_thread_transfer() {
    use std::{
        ptr::null,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
    };
    launch::delayed_device();
    let host = fixture::hidden_window();
    let native = fixture::device9(host.0).unwrap();
    let ptr = native.as_raw();
    let slot = AtomicPtr::new(native.clone().into_raw());
    let pool = Arc::new(Executor::new(7).unwrap());
    // SAFETY: this test owns the only device slot, window and message pump.
    unsafe {
        assert_eq!(check_table(ptr), Ok(Provider::System));
        let owner = GetCurrentThreadId();
        OWNER.store(owner, Release);
        std::thread::spawn(defer_on_owner).join().unwrap();
        assert_eq!(OWNER.load(Acquire), owner);
        assert_eq!(TIMER.load(Acquire), 0);
        defer_on_owner();
        let id = TIMER.load(Acquire);
        assert_ne!(id, 0);
        defer_on_owner();
        assert_eq!(TIMER.load(Acquire), id);
        let until = Instant::now() + Duration::from_secs(5);
        while TIMER.load(Acquire) != 0 {
            assert!(Instant::now() < until);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            connect(
                &slot,
                0,
                pool.clone(),
                WindowOptions::default(),
                None,
                None,
                || true
            )
            .unwrap_err(),
            "device_window"
        );
        let window = host.0.0.addr();
        assert_eq!(
            connect(
                &slot,
                window,
                pool.clone(),
                WindowOptions::default(),
                None,
                None,
                || false
            )
            .unwrap_err(),
            "host_changed"
        );
        assert_eq!(slot.load(Acquire), ptr);
        let options = WindowOptions {
            immediate_d3d11: true,
            adaptive_filtering: true,
            ambient: 65,
            frame_limit: 240,
            ..Default::default()
        };
        let mouse = Mouse::new(500).unwrap();
        let hud = Arc::new(AtomicBool::new(true));
        let info = connect(
            &slot,
            window,
            pool.clone(),
            options,
            Some(&mouse),
            Some(&hud),
            || true,
        )
        .unwrap();
        assert!(raw::listen(window, Some(&mouse), Some(&hud)));
        assert!(raw::attached());
        set(Status::Running(info.clone()));
        assert!(status().contains("hud=on "));
        hud.store(false, Release);
        assert!(status().contains("hud=hidden "));
        hud.store(true, Release);
        assert_ne!(slot.load(Acquire), ptr);
        assert_eq!(
            connect(
                &slot,
                window,
                pool,
                WindowOptions::default(),
                None,
                None,
                || true
            )
            .unwrap_err(),
            "nonstandard_device"
        );
        let d = IDirect3DDevice9::from_raw(slot.swap(null_mut(), AcqRel));
        fixture::tiles(&d, false);
        d.Present(null(), null(), Default::default(), null())
            .unwrap();
        let metrics = info.upgrade().unwrap();
        let totals = metrics.0.lock().unwrap().totals;
        println!("automatic device {totals:?}");
        assert!(status().contains(
            "d3d9=tracking resets_total=0 reset_errors_total=0 translated_total=1 native_total=0 "
        ));
        assert!(status().contains(" lookups_total=512 "));
        assert!(status().contains(" quads_total=512 "));
        assert_eq!((totals.frames, totals.uploads), (1, 1));
        let deadline = Instant::now() + Duration::from_secs(8);
        while !bridge::session_status().contains("frames_total=1 ") {
            assert!(Instant::now() < deadline);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(bridge::session_status().contains("hbao_frames_total=0"));
        assert!(bridge::session_status().contains("prepared_total=512 "));
        assert!(bridge::session_status().contains("render_passes_total=1 frame_limit=240"));
        fixture::reset_sequence(&d);
        println!("automatic resets {}", status());
        assert!(status().contains(
            "d3d9=tracking resets_total=5 reset_errors_total=1 translated_total=4 native_total=0 "
        ));
        fixture::horizon_scene(&d, false, false);
        mouse.relative(20, 10);
        d.Present(null(), null(), Default::default(), null())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !bridge::session_status().contains("hbao_frames_total=1") {
            assert!(
                Instant::now() < deadline,
                "{} {}",
                status(),
                bridge::session_status()
            );
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        println!("automatic horizon {}", bridge::session_status());
        for _ in 0..120 {
            d.Present(null(), null(), Default::default(), null())
                .unwrap();
        }
        assert!(!metrics.0.lock().unwrap().stopped);
        assert!(status().contains(
            "d3d9=retry_wait resets_total=5 reset_errors_total=1 translated_total=5 native_total=120 "
        ));
        assert!(status().contains("retries_total=0 last_native=no_scene"));
        assert!(status().contains(" lookups_total=518 "));
        let show = || {
            d.Present(null(), null(), Default::default(), null())
                .unwrap()
        };
        fixture::horizon_scene(&d, false, false);
        show();
        assert!(status().contains("translated_total=5 native_total=121 "));
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(2010) {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        show();
        assert!(status().contains("retries_total=0 "));
        fixture::horizon_scene(&d, false, false);
        show();
        println!("automatic retry {}", status());
        assert!(status().contains("d3d9=tracking "));
        assert!(status().contains("translated_total=6 native_total=122 "));
        assert!(status().contains("retries_total=1 last_native=no_scene"));
        fixture::horizon_scene(&d, false, false);
        drop(d.GetRenderTarget(0).unwrap());
        show();
        assert!(status().contains("last_native=GetRenderTarget"));
        assert!(status().contains("translated_total=6 native_total=123 "));
        fixture::targets::draw(&d);
        show();
        let wait_for = |expected: &str| {
            let deadline = Instant::now() + Duration::from_secs(8);
            while !bridge::session_status().contains(expected) {
                assert!(
                    Instant::now() < deadline,
                    "{} {}",
                    status(),
                    bridge::session_status()
                );
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        wait_for("texture_passes_total=2 texture_draws_total=2");
        assert!(status().contains("translated_total=7 native_total=123 "));
        assert!(status().contains(" quads_total=640 "));
        println!("automatic targets {}", bridge::session_status());
        fixture::copies::layers(&d);
        show();
        wait_for("colour_copies_total=2");
        assert!(status().contains("translated_total=8 native_total=123 "));
        println!("automatic copies {}", bridge::session_status());
        drop(metrics);
        drop(d);
        assert!(info.upgrade().is_none());
        assert_eq!(status(), "d3d9=released");
        assert!(native.TestCooperativeLevel().is_ok());
    }
}
