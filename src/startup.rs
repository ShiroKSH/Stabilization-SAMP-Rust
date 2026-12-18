use crate::edition::{self, BASE};
use crate::executor::Executor;
use crate::hardware::{self, Layout};
use crate::renderware::{Engine, LIVE, Native, install};
use crate::settings::Settings;
use std::ffi::{OsString, c_void};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering::Acquire};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{CloseHandle, HMODULE};
use windows_sys::Win32::System::{LibraryLoader::*, Memory::*, Threading::*};

const RW_READY: usize = 0xc920e8;
const RW_GLOBALS: usize = 0xc97b24;
const VECTOR_OFFSET: usize = 0xc97934;
const DEFAULTS: [usize; 2] = [0x7ed670, 0x7ed7d0];
const CONFIG: &str = "Stabilization-SAMP-Rust.ini";
const LOG: &str = "Stabilization-SAMP-Rust.log";

fn module_name(module: HMODULE, buffer: &mut [u16]) -> usize {
    // SAFETY: the module is loaded and the capacity is measured in wide characters.
    let len =
        unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len >= buffer.len() { 0 } else { len }
}
fn game_process() -> bool {
    let mut name = [0u16; 512];
    let len = module_name(ptr::null_mut(), &mut name);
    let Some(leaf) = name[..len].rsplit(|&c| c == 92 || c == 47).next() else {
        return false;
    };
    leaf.len() == 10
        && leaf
            .iter()
            .zip(b"gta_sa.exe")
            .all(|(&c, b)| c < 128 && (c as u8).eq_ignore_ascii_case(b))
}

pub(crate) fn page_contains(address: usize, bytes: usize, permissions: &[u32]) -> bool {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: VirtualQuery checks a virtual address without dereferencing it.
    if unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) } == 0 {
        return false;
    }
    let offset = address.wrapping_sub(info.BaseAddress.addr());
    info.State == MEM_COMMIT
        && permissions.contains(&info.Protect)
        && offset
            .checked_add(bytes)
            .is_some_and(|end| end <= info.RegionSize)
}

fn supported_image() -> bool {
    // SAFETY: the executable image stays mapped for the lifetime of the process.
    let module = unsafe { GetModuleHandleW(ptr::null()) };
    if module.addr() != BASE
        || !page_contains(
            BASE,
            4096,
            &[
                PAGE_READONLY,
                PAGE_READWRITE,
                PAGE_EXECUTE_READ,
                PAGE_EXECUTE_READWRITE,
            ],
        )
    {
        return false;
    }
    edition::supported(unsafe { std::slice::from_raw_parts(module.cast(), 4096) })
}

pub(crate) fn lookup() -> Option<usize> {
    let writable = [PAGE_READWRITE, PAGE_EXECUTE_READWRITE];
    for address in [RW_READY, RW_GLOBALS, VECTOR_OFFSET] {
        if !page_contains(address, 4, &writable) {
            return None;
        }
    }
    // SAFETY: only called in the supported image. These addresses are aligned
    // globals. Wait until initialization has published the vector plug-in offset.
    let (base, offset) = unsafe {
        if (RW_READY as *const u8).read_volatile() != 1 {
            return None;
        }
        (
            AtomicUsize::from_ptr(RW_GLOBALS as *mut usize).load(Acquire),
            AtomicUsize::from_ptr(VECTOR_OFFSET as *mut usize).load(Acquire),
        )
    };
    if base < 65536 || !(0x100..=0x10000).contains(&offset) {
        return None;
    }
    let table = base.checked_add(offset)?;
    if !table.is_multiple_of(4) || !page_contains(table, 24, &writable) {
        return None;
    }
    Some(table)
}

fn write_line(log: &Path, message: std::fmt::Arguments<'_>) {
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) else {
        return;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let _ = writeln!(file, "{now} {message}");
}

fn connect(settings: Settings, log: &Path) -> bool {
    let Some(table) = lookup() else { return false };
    std::thread::sleep(Duration::from_millis(100));
    if lookup() != Some(table) {
        return false;
    }
    // SAFETY: only the two aligned callback slots participate in this exchange.
    // They belong to the initialized engine, never to a renderer-owned mesh.
    let entries =
        unsafe { [12, 20].map(|i| AtomicUsize::from_ptr((table + i) as *mut usize).load(Acquire)) };
    if entries != DEFAULTS
        || !DEFAULTS
            .iter()
            .all(|&p| page_contains(p, 1, &[PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE]))
    {
        write_line(
            log,
            format_args!("status=skipped reason=nonstandard_callbacks"),
        );
        return true;
    }
    let before = hardware::masks().map_or(0, |m| m.0);
    let Ok(topology) = Layout::discover(settings.expand, settings.threads) else {
        write_line(log, format_args!("status=skipped reason=processor_query"));
        return true;
    };
    if topology.helpers() == 0 {
        write_line(
            log,
            format_args!(
                "status=skipped reason=single_cpu affinity={:08X}",
                topology.mask
            ),
        );
        return true;
    }
    let Ok(pool) = Executor::new(topology.helpers()) else {
        write_line(log, format_args!("status=skipped reason=thread_pool"));
        return true;
    };
    // SAFETY: both entries matched the stock RenderWare callbacks in this edition.
    let fallback = DEFAULTS.map(|p| unsafe { std::mem::transmute::<usize, Native>(p) });
    let burst = if pool.lanes() > 1
        && settings.burst_batch < settings.batch
        && is_x86_feature_detected!("avx2")
    {
        settings.burst_batch
    } else {
        0
    };
    let stage = Engine {
        pool: pool.into(),
        cutoff: settings.batch,
        burst,
        fallback,
        stats: Default::default(),
    };
    if lookup() != Some(table) {
        return false;
    }
    // SAFETY: recheck the allocation and live engine after creating the worker pool.
    let slots = unsafe { [12, 20].map(|i| AtomicUsize::from_ptr((table + i) as *mut usize)) };
    if LIVE.set(stage).is_err() || !install(slots, fallback) {
        write_line(log, format_args!("status=skipped reason=callback_changed"));
        return true;
    }
    if settings.windowed_d3d9 {
        crate::game_device::arm(
            table,
            crate::renderer::device9::WindowOptions {
                adaptive_filtering: settings.adaptive_filtering,
                occlusion: settings.occlusion,
                ambient: settings.hbao,
                motion_hz: settings.motion_hz,
            },
            settings.late_mouse,
            settings.camera_hz,
        );
    }
    write_line(
        log,
        format_args!(
            "status=active physical={} threads={} initial_affinity={before:08X} affinity={:08X} min_batch={} burst_batch={burst}",
            topology.physical(),
            topology.helpers() + 1,
            topology.mask,
            settings.batch
        ),
    );
    if settings.log_seconds > 0
        && let Some(runtime) = LIVE.get()
    {
        let period = Duration::from_secs(u64::from(settings.log_seconds));
        let mut clock = crate::counters::ProcessMeter::start();
        let mut threads = crate::counters::threads::Meter::start();
        let worker_ids = runtime.pool.worker_ids();
        let mut activity = runtime.pool.activity();
        loop {
            std::thread::sleep(period);
            let (s, callers) = runtime.stats.sample_by_caller();
            let next = runtime.pool.activity();
            let lanes = crate::counters::WorkerDelta::new(&activity, &next);
            let distribution = threads.read();
            let attribution = distribution.attribution(&callers, &worker_ids);
            let graphics = format!(
                "{} {}",
                crate::renderer::bridge::session_status(),
                crate::game_device::status()
            );
            match clock.read() {
                Some(cores) => write_line(
                    log,
                    format_args!(
                        "{s} process_cores={cores:.2} {distribution} {attribution} {lanes} {graphics}"
                    ),
                ),
                None => write_line(
                    log,
                    format_args!(
                        "{s} process_cores=unavailable {distribution} {attribution} {lanes} {graphics}"
                    ),
                ),
            }
            activity = next;
        }
    }
    true
}

fn start(module: HMODULE) {
    let mut name = [0u16; 1024];
    let n = module_name(module, &mut name);
    if n == 0 {
        return;
    }
    let path = PathBuf::from(OsString::from_wide(&name[..n]));
    let log = path.with_file_name(LOG);
    let Ok(settings) = Settings::load(&path.with_file_name(CONFIG)) else {
        write_line(
            &log,
            format_args!("status=skipped reason=invalid_configuration"),
        );
        return;
    };
    if !settings.enabled {
        write_line(&log, format_args!("status=disabled"));
        return;
    }
    if settings.log_seconds > 0 {
        write_line(&log, format_args!("status=initializing"));
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        if connect(settings, &log) {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    write_line(
        &log,
        format_args!("status=skipped reason=engine_unavailable"),
    );
}
unsafe extern "system" fn bootstrap(module: *mut c_void) -> u32 {
    start(module);
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllMain(module: HMODULE, reason: u32, _: *mut c_void) -> i32 {
    if reason != 1 || !game_process() || !supported_image() {
        return 1;
    }
    // SAFETY: asynchronous callbacks can outlive an ASI loader's reference. Pin
    // only in the supported host. No loading, I/O or joining under the loader lock.
    unsafe {
        let mut pinned = ptr::null_mut();
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            module.cast(),
            &mut pinned,
        ) != 0
        {
            let thread = CreateThread(ptr::null(), 0, Some(bootstrap), pinned, 0, ptr::null_mut());
            if !thread.is_null() {
                CloseHandle(thread);
            }
        }
    }
    1
}
