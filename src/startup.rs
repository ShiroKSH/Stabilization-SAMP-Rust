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
// The optimized game table interleaves single and bulk vector functions.
// Check the complete family, but only exchange the two bulk slots.
const OPTIMIZED: [usize; 4] = [0x80d570, 0x80d440, 0x80d600, 0x80d4e0];
const CONFIG: &str = "Stabilization-SAMP-Rust.ini";
const LOG: &str = "Stabilization-SAMP-Rust.log";
// Windows can map an untouched image header and stock code as executable
// copy-on-write. We only read the header and call the original functions.
const HEADER_PAGES: &[u32] = &[
    PAGE_READONLY,
    PAGE_READWRITE,
    PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY,
];
const CALLBACK_PAGES: &[u32] = &[
    PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY,
];
const TABLE_PAGES: &[u32] = &[PAGE_READWRITE, PAGE_EXECUTE_READWRITE];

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
    contains(&info, address, bytes, permissions)
}

fn contains(
    info: &MEMORY_BASIC_INFORMATION,
    address: usize,
    bytes: usize,
    permissions: &[u32],
) -> bool {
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
    if module.addr() != BASE || !page_contains(BASE, 4096, HEADER_PAGES) {
        return false;
    }
    edition::supported(unsafe { std::slice::from_raw_parts(module.cast(), 4096) })
}

pub(crate) fn lookup() -> Option<usize> {
    for address in [RW_READY, RW_GLOBALS, VECTOR_OFFSET] {
        if !page_contains(address, 4, TABLE_PAGES) {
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
    if !table.is_multiple_of(4) || !page_contains(table, 24, TABLE_PAGES) {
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

fn intervals(mode: Result<&Engine, &'static str>) -> impl FnMut() -> String {
    let mut clock = crate::counters::ProcessMeter::start();
    let mut threads = crate::counters::threads::Meter::start();
    let mut details = mode.map(|r| {
        let coverage = r.pool.telemetry();
        (
            r,
            coverage,
            r.pool.worker_ids(),
            r.pool.activity(),
            Instant::now(),
        )
    });
    move || {
        let distribution = threads.read();
        let cores = clock
            .read()
            .map_or_else(|| "unavailable".into(), |n| format!("{n:.2}"));
        let affinity = hardware::masks()
            .map_or_else(|_| "unavailable".into(), |(mask, _)| format!("{mask:08X}"));
        match &mut details {
            Ok((runtime, coverage, worker_ids, activity, last)) => {
                let (s, callers) = runtime.stats.sample_by_caller();
                let jobs = coverage.sample();
                let next = runtime.pool.activity();
                let now = Instant::now();
                let lanes = crate::counters::WorkerDelta::new(activity, &next);
                let helper_cores = lanes
                    .occupancy(now.duration_since(*last))
                    .map_or_else(|| "na".into(), |n| format!("{n:.3}"));
                *last = now;
                let attribution = distribution.attribution(&callers, worker_ids);
                let render = crate::renderer::bridge::session_status();
                let device = crate::game_device::status();
                let panel = crate::game_device::panel::status();
                let row = format!(
                    "{s} process_cores={cores} helper_cores={helper_cores} {jobs} {distribution} {attribution} {lanes} {render} {device} {panel} affinity={affinity}"
                );
                *activity = next;
                row
            }
            Err(reason) => format!(
                "status=monitor reason={reason} process_cores={cores} {distribution} affinity={affinity}"
            ),
        }
    }
}

fn monitor(
    log: &Path,
    seconds: u32,
    mode: Result<(&Engine, Option<crate::game_device::Pending>), &'static str>,
) -> bool {
    if let Err(reason) = mode {
        let mask = hardware::masks().map_or(0, |(mask, _)| mask);
        write_line(
            log,
            format_args!("status=skipped reason={reason} affinity={mask:08X}"),
        );
    }
    let pending = mode.ok().and_then(|(_, p)| p);
    let mut read = (seconds != 0).then(|| intervals(mode.map(|(engine, _)| engine)));
    let period = Duration::from_secs(u64::from(seconds));
    let mut report = || {
        if let Some(sample) = read.as_mut() {
            write_line(log, format_args!("{}", sample()));
        }
    };
    let mut next = wait_for_window(
        period,
        || pending.as_ref().is_some_and(|p| p.poll()),
        &mut report,
    );
    if seconds == 0 {
        return true;
    }
    loop {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        report();
        next = Instant::now() + period;
    }
}

// Only the startup thread waits. Keep the first sample on its original
// deadline even when window creation takes longer than one log interval.
fn wait_for_window(
    period: Duration,
    mut pending: impl FnMut() -> bool,
    mut report: impl FnMut(),
) -> Instant {
    let mut next = Instant::now() + period;
    while pending() {
        let mut delay = Duration::from_millis(100);
        if !period.is_zero() {
            if Instant::now() >= next {
                report();
                next = Instant::now() + period;
            }
            delay = delay.min(next.saturating_duration_since(Instant::now()));
        }
        std::thread::sleep(delay);
    }
    next
}

fn vector_family(entries: [usize; 4]) -> Option<&'static str> {
    if entries == OPTIMIZED {
        Some("optimized")
    } else if [entries[1], entries[3]] == DEFAULTS {
        Some("standard")
    } else {
        None
    }
}

fn connect(settings: Settings, log: &Path) -> bool {
    let Some(table) = lookup() else { return false };
    std::thread::sleep(Duration::from_millis(100));
    if lookup() != Some(table) {
        return false;
    }
    // SAFETY: lookup verified all 24 bytes of the aligned vector table.
    let read = || unsafe {
        [8, 12, 16, 20].map(|i| AtomicUsize::from_ptr((table + i) as *mut usize).load(Acquire))
    };
    let entries = read();
    let Some(family) = vector_family(entries) else {
        return monitor(log, settings.log_seconds, Err("nonstandard_callbacks"));
    };
    let bulk = [entries[1], entries[3]];
    if !bulk.iter().all(|&p| page_contains(p, 1, CALLBACK_PAGES)) {
        return monitor(log, settings.log_seconds, Err("callback_page"));
    }
    let before = hardware::masks().map_or(0, |m| m.0);
    let Ok(topology) = Layout::discover(settings.expand, settings.threads) else {
        return monitor(log, settings.log_seconds, Err("processor_query"));
    };
    if topology.helpers() == 0 {
        return monitor(log, settings.log_seconds, Err("single_cpu"));
    }
    let Ok(pool) = Executor::new(topology.helpers()) else {
        return monitor(log, settings.log_seconds, Err("thread_pool"));
    };
    // SAFETY: both entries matched the stock RenderWare callbacks in this edition.
    let fallback = bulk.map(|p| unsafe { std::mem::transmute::<usize, Native>(p) });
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
    if lookup() != Some(table) || read() != entries {
        return false;
    }
    // SAFETY: recheck the allocation and live engine after creating the worker pool.
    let slots = unsafe { [12, 20].map(|i| AtomicUsize::from_ptr((table + i) as *mut usize)) };
    if LIVE.set(stage).is_err() || !install(slots, fallback) {
        return monitor(log, settings.log_seconds, Err("callback_changed"));
    }
    let pending = crate::game_device::Pending::new(table, settings);
    write_line(
        log,
        format_args!(
            "status=active physical={} threads={} initial_affinity={before:08X} affinity={:08X} min_batch={} burst_batch={burst} vectors={family}",
            topology.physical(),
            topology.helpers() + 1,
            topology.mask,
            settings.batch
        ),
    );
    monitor(
        log,
        settings.log_seconds,
        LIVE.get()
            .map(|engine| (engine, pending))
            .ok_or("callback_changed"),
    )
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

#[test]
fn match_complete_renderware_family_and_reject_mixed_slots() {
    assert_eq!(
        vector_family([0, DEFAULTS[0], 0, DEFAULTS[1]]),
        Some("standard")
    );
    let observed = [0x80d570, 0x80d440, 0x80d600, 0x80d4e0];
    assert_eq!(vector_family(observed), Some("optimized"));
    for i in 0..4 {
        let mut changed = observed;
        changed[i] = DEFAULTS[i / 2];
        assert_eq!(vector_family(changed), None);
    }
    assert_eq!(vector_family([0; 4]), None);
}

#[test]
fn copy_on_write_image_keeps_callback_slots_separate() {
    let page = |address: usize, protect| MEMORY_BASIC_INFORMATION {
        BaseAddress: (address & !4095) as *mut c_void,
        AllocationBase: BASE as *mut c_void,
        State: MEM_COMMIT,
        RegionSize: 4096,
        Type: MEM_IMAGE,
        Protect: protect,
        ..Default::default()
    };
    let header = page(BASE, PAGE_EXECUTE_WRITECOPY);
    assert!(contains(&header, BASE, 4096, HEADER_PAGES));
    assert!(!contains(&header, BASE, 4097, HEADER_PAGES));
    assert!(!contains(&header, BASE, 24, TABLE_PAGES));
    for address in DEFAULTS {
        assert!(contains(
            &page(address, PAGE_EXECUTE_WRITECOPY),
            address,
            1,
            CALLBACK_PAGES
        ));
        for mode in [
            PAGE_WRITECOPY,
            PAGE_READONLY,
            PAGE_NOACCESS,
            PAGE_EXECUTE_WRITECOPY | PAGE_GUARD,
        ] {
            assert!(!contains(&page(address, mode), address, 1, CALLBACK_PAGES));
        }
    }
    assert!(!contains(
        &page(BASE, PAGE_EXECUTE_WRITECOPY | PAGE_GUARD),
        BASE,
        1,
        HEADER_PAGES
    ));
    assert!(contains(
        &page(RW_GLOBALS, PAGE_EXECUTE_READWRITE),
        RW_GLOBALS,
        4,
        TABLE_PAGES
    ));
}

#[test]
fn process_only_samples_never_report_work_by_absent_helpers() {
    let before = hardware::masks().unwrap().0;
    let mut read = intervals(Err("nonstandard_callbacks"));
    std::thread::sleep(Duration::from_millis(20));
    for _ in 0..2 {
        let line = read();
        println!("{line}");
        assert!(line.starts_with("status=monitor reason=nonstandard_callbacks process_cores="));
        assert!(line.contains(" top3_ms=") && line.contains(" top3_pct="));
        assert!(line.ends_with(&format!(" affinity={before:08X}")));
        for field in [
            "observed_cpus=",
            "widest_job_cores=",
            "helper_cores=",
            "helper_elements=",
            "peak_tasks=",
            "worker_ms=",
            "renderer=",
        ] {
            assert!(!line.contains(field));
        }
    }
    assert_eq!(hardware::masks().unwrap().0, before);
}

#[test]
fn active_samples_keep_separate_process_and_helper_counters() {
    use crate::geometry::Triple;
    unsafe extern "C" fn unused(
        dst: *mut Triple,
        _: *const Triple,
        _: i32,
        _: *const f32,
    ) -> *mut Triple {
        dst
    }
    let engine = Engine {
        pool: Executor::new(1).unwrap().into(),
        cutoff: 65536,
        burst: 0,
        fallback: [unused; 2],
        stats: Default::default(),
    };
    let mut read = intervals(Ok(&engine));
    engine.stats.tiny(3, true);
    let first = read();
    assert!(first.starts_with("points=1 directions=0 max_batch=3 local_elements=3"));
    for field in [
        "process_cores=",
        "helper_cores=",
        "pool_jobs=0 ",
        "widest_job_cores=",
        "all_core_jobs=",
        "top3_ms=",
        "worker_ms=",
        "renderer=",
        "d3d9=",
        "affinity=",
    ] {
        assert!(first.contains(field), "{first}");
    }
    let input = vec![[1., 2., 3.]; 65536];
    let mut output = vec![[0.; 3]; input.len()];
    let axes = crate::geometry::Axes::new([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [0.; 3]]);
    let report = engine.pool.transform(
        &axes,
        crate::geometry::Kind::Position,
        &input,
        &mut output,
        65536,
    );
    assert!(report.scheduled);
    assert_eq!(input, output);
    let row = read();
    assert!(row.starts_with("points=0 directions=0 max_batch=0 local_elements=0"));
    assert!(row.contains(" pool_jobs=1 "), "{row}");
    assert!(read().contains(" pool_jobs=0 "));
}

#[test]
fn delayed_windows_do_not_depend_on_logging() {
    for period in [Duration::ZERO, Duration::from_millis(15)] {
        let mut probes = 0;
        let mut samples = 0;
        wait_for_window(
            period,
            || {
                probes += 1;
                probes < 4
            },
            || samples += 1,
        );
        assert_eq!(probes, 4);
        if period.is_zero() {
            assert_eq!(samples, 0);
        } else {
            assert!(samples >= 2);
        }
    }
}
