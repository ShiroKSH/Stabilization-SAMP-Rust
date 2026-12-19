use super::*;
use crate::settings::Settings;
use std::cell::RefCell;
use std::ptr::null;
use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

fn settings() -> Settings {
    Settings {
        windowed_d3d9: true,
        frame_limit: 144,
        log_seconds: 0,
        ..Default::default()
    }
}

#[test]
fn wait_only_for_an_unchanged_host() {
    assert!(Pending::new(1, Settings::default()).is_none());
    assert!(
        Pending::new(
            1,
            Settings {
                hud: true,
                ..Default::default()
            }
        )
        .is_some()
    );
    let p = Pending::new(1, settings()).unwrap();
    let now = Instant::now();
    assert!(p.probe(Some(1), None, now).unwrap().is_none());
    assert!(matches!(p.probe(Some(1), None, p.until), Err("no_window")));
    for table in [Some(2), None] {
        assert!(matches!(
            p.probe(table, Some((5, 7)), now),
            Err("host_changed")
        ));
    }
    let plan = p.probe(Some(1), Some((5, 7)), now).unwrap().unwrap();
    assert_eq!((plan.window, plan.owner), (5, 7));
    assert_eq!(plan.request.settings, settings());
}

struct Session {
    plan: Plan,
    pool: Arc<Executor>,
    slot: AtomicPtr<c_void>,
    reads: std::cell::Cell<u32>,
    shared: bool,
}
thread_local! {
    static SESSION: RefCell<Option<Session>> = const {RefCell::new(None)};
}

unsafe extern "system" fn idle(_: *mut c_void, _: u32, id: usize, _: u32) {
    SESSION.with(|s| {
        let session = s.borrow();
        let Some(s) = session.as_ref() else {
            return;
        };
        // SAFETY: the test thread owns this live window and the entire slot.
        unsafe {
            s.plan.on_device(
                id,
                || {
                    s.reads.set(s.reads.get() + 1);
                    Some(&s.slot)
                },
                &s.pool,
                || GetWindowThreadProcessId(s.plan.window as _, null_mut()) == s.plan.owner,
                || s.shared,
            );
        }
    })
}

fn pump_until(done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(8);
    while !done() {
        assert!(
            Instant::now() < end,
            "{} {}",
            status(),
            bridge::session_status()
        );
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

// Exercise the same owner timer and device transfer on a real hidden window,
// without reading any game memory or changing the process-wide engine.
pub(super) fn delayed_device() {
    let p = Pending::new(42, settings()).unwrap();
    assert!(p.probe(Some(42), None, Instant::now()).unwrap().is_none());
    let owner = unsafe { GetCurrentThreadId() };
    let pool = Arc::new(Executor::new(7).unwrap());
    enum Case {
        HudOnly,
        Shared,
        Timeout,
        Closed,
        Extended,
        Pure,
        Ready,
    }
    for case in [
        Case::HudOnly,
        Case::Shared,
        Case::Timeout,
        Case::Closed,
        Case::Extended,
        Case::Ready,
        Case::Pure,
    ] {
        let host = fixture::hidden_window();
        let mut plan = p
            .probe(Some(42), Some((host.0.0.addr(), owner)), Instant::now())
            .unwrap()
            .unwrap();
        if matches!(case, Case::Timeout) {
            plan.request.until = Instant::now();
        }
        if matches!(case, Case::HudOnly | Case::Shared) {
            plan.request.settings.hud = true;
            plan.request.settings.windowed_d3d9 = matches!(case, Case::Shared);
        }
        SESSION.set(Some(Session {
            plan,
            pool: pool.clone(),
            slot: AtomicPtr::new(null_mut()),
            shared: matches!(case, Case::Shared),
            reads: std::cell::Cell::new(0),
        }));
        OWNER.store(owner, Release);
        std::thread::spawn(|| schedule(Some(idle))).join().unwrap();
        assert_eq!(TIMER.load(Acquire), 0);
        schedule(Some(idle));
        let id = TIMER.load(Acquire);
        assert_ne!(id, 0);
        if matches!(case, Case::HudOnly | Case::Shared) {
            pump_until(|| TIMER.load(Acquire) == 0);
            let session = SESSION.take().unwrap();
            assert_eq!(session.reads.get(), 0);
            assert!(session.plan.controls.get().unwrap().panel);
            assert!(panel::hotkey(session.plan.window, 0x7b));
            let expected = if session.shared {
                "d3d9=shared_device"
            } else {
                "d3d9=hud_only"
            };
            assert_eq!(status(), expected);
            println!("{} panel=true device_reads=0", status());
            drop(host);
            pump_until(|| panel::status().starts_with("panel=off"));
            continue;
        }
        if matches!(case, Case::Timeout) {
            pump_until(|| TIMER.load(Acquire) == 0);
            assert_eq!(status(), "d3d9=no_device");
            assert!(SESSION.take().unwrap().slot.load(Acquire).is_null());
            println!("delayed timeout {}", status());
            continue;
        }
        pump_until(|| status() == "d3d9=waiting_device");
        assert_eq!(TIMER.load(Acquire), id);
        if matches!(case, Case::Closed) {
            drop(host);
            pump_until(|| TIMER.load(Acquire) == 0);
            assert_eq!(status(), "d3d9=host_changed");
            assert!(SESSION.take().unwrap().slot.load(Acquire).is_null());
            println!("delayed close {}", status());
            continue;
        }
        if matches!(case, Case::Ready) {
            // A published pointer without an interface must not trigger COM
            // calls or consume the timer before a real device arrives.
            let mut placeholder = std::ptr::null::<c_void>();
            SESSION.with(|s| {
                s.borrow()
                    .as_ref()
                    .unwrap()
                    .slot
                    .store(std::ptr::addr_of_mut!(placeholder).cast(), Release)
            });
            pump_until(|| status() == "d3d9=device_table");
            assert_eq!(TIMER.load(Acquire), id);
            SESSION.with(|s| s.borrow().as_ref().unwrap().slot.store(null_mut(), Release));
        }
        let native = if matches!(case, Case::Extended) {
            fixture::device9ex(host.0)
                .cast::<IDirect3DDevice9>()
                .unwrap()
        } else if matches!(case, Case::Pure) {
            use windows::Win32::Graphics::Direct3D9::*;
            fixture::device9_processing(
                host.0,
                [128, 64],
                D3DMULTISAMPLE_NONE,
                (D3DCREATE_HARDWARE_VERTEXPROCESSING | D3DCREATE_PUREDEVICE) as u32,
            )
            .unwrap()
        } else {
            fixture::device9(host.0).unwrap()
        };
        SESSION.with(|s| {
            s.borrow()
                .as_ref()
                .unwrap()
                .slot
                .store(native.clone().into_raw(), Release)
        });
        pump_until(|| TIMER.load(Acquire) == 0);
        let session = SESSION.take().unwrap();
        let ptr = session.slot.swap(null_mut(), AcqRel);
        assert!(!ptr.is_null());
        // SAFETY: the slot transfers one COM reference to this owner.
        let d = unsafe { IDirect3DDevice9::from_raw(ptr) };
        if matches!(case, Case::Extended) {
            assert_eq!(ptr, native.as_raw());
            assert_eq!(status(), "d3d9=extended_device");
            assert!(unsafe { d.TestCooperativeLevel() }.is_ok());
            println!("delayed extended {}", status());
            continue;
        }
        assert_ne!(ptr, native.as_raw(), "{}", status());
        if matches!(case, Case::Pure) {
            use windows::Win32::Graphics::Direct3D9::*;
            let mut p = D3DPRESENT_PARAMETERS::default();
            unsafe {
                native
                    .GetSwapChain(0)
                    .unwrap()
                    .GetPresentParameters(&mut p)
                    .unwrap();
                p.BackBufferWidth = 256;
                d.Reset(&mut p).unwrap();
                p.BackBufferWidth = 128;
                d.Reset(&mut p).unwrap();
            }
            assert!(status().contains("resets_total=2 reset_errors_total=0"));
        }
        fixture::copies::patch(&d, 47);
        unsafe {
            d.Present(null(), null(), Default::default(), null())
                .unwrap();
        }
        pump_until(|| bridge::session_status().contains("colour_copies_total=3"));
        let progress = bridge::session_status();
        println!("delayed device {} {progress}", status());
        assert!(status().contains("translated_total=1 native_total=0 "));
        assert!(progress.contains("frame_limit=144 texture_passes_total=1 "));
        drop(d);
        assert_eq!(status(), "d3d9=released");
        assert!(unsafe { native.TestCooperativeLevel() }.is_ok());
    }
}
