//! Observe foreground relative motion and the optional HUD key in the pinned game module.
//! Never register devices or consume messages on behalf of the application.
use super::{Motion, Mouse};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

struct Route {
    window: usize,
    mouse: Weak<Motion>,
    hud: Weak<AtomicBool>,
}

static ROUTE: Mutex<Option<Route>> = Mutex::new(None);

pub(crate) fn attached() -> bool {
    ROUTE.lock().is_ok_and(|route| {
        route
            .as_ref()
            .is_some_and(|source| source.mouse.strong_count() > 0)
    })
}

pub(crate) fn hud_requested() -> Option<bool> {
    let route = ROUTE.lock().ok()?;
    Some(route.as_ref()?.hud.upgrade()?.load(Relaxed))
}

pub(crate) fn listen(window: usize, mouse: Option<&Mouse>, hud: Option<&Arc<AtomicBool>>) -> bool {
    if mouse.is_none() && hud.is_none() {
        return false;
    }
    let hwnd = window as HWND;
    let mut process = 0;
    // SAFETY: this is called only from the supported host's window thread.
    // The pinned module remains loaded after the COM device is released.
    unsafe {
        if GetWindowThreadProcessId(hwnd, &mut process) != GetCurrentThreadId()
            || process != GetCurrentProcessId()
        {
            return false;
        }
        let Ok(mut route) = ROUTE.lock() else {
            return false;
        };
        if route.is_some() {
            return false;
        }
        *route = Some(Route {
            window,
            mouse: mouse.map(|m| Arc::downgrade(&m.0)).unwrap_or_default(),
            hud: hud.map(Arc::downgrade).unwrap_or_default(),
        });
        drop(route);
        if SetWindowSubclass(hwnd, Some(receive), 1, 0) == 0 {
            if let Ok(mut route) = ROUTE.lock() {
                *route = None;
            }
            return false;
        }
        true
    }
}

fn accept(mouse: &Mouse, data: &RAWMOUSE) {
    if data.usFlags & MOUSE_MOVE_ABSOLUTE != 0 {
        mouse.reset();
    } else if data.lLastX != 0 || data.lLastY != 0 {
        mouse.relative(data.lLastX, data.lLastY);
    }
}

fn read(mouse: &Mouse, lparam: LPARAM) {
    let raw = lparam as HRAWINPUT;
    let header_size = size_of::<RAWINPUTHEADER>() as u32;
    let mut header = RAWINPUTHEADER::default();
    let mut count = header_size;
    // SAFETY: read the type before requesting any payload. Both calls have
    // fixed-size aligned storage and run inside the original input message.
    unsafe {
        let n = GetRawInputData(
            raw,
            RID_HEADER,
            std::ptr::from_mut(&mut header).cast(),
            &mut count,
            header_size,
        );
        if n != header_size || header.dwType != RIM_TYPEMOUSE || header.wParam != RIM_INPUT as usize
        {
            return;
        }
        let mut data = RAWINPUT::default();
        count = size_of::<RAWINPUT>() as u32;
        let expected = header_size + size_of::<RAWMOUSE>() as u32;
        if header.dwSize != expected || count < expected {
            return;
        }
        let n = GetRawInputData(
            raw,
            RID_INPUT,
            std::ptr::from_mut(&mut data).cast(),
            &mut count,
            header_size,
        );
        if n == expected
            && data.header.dwType == RIM_TYPEMOUSE
            && data.header.wParam == RIM_INPUT as usize
        {
            accept(mouse, &data.data.mouse);
        }
    }
}

fn hud_key(msg: u32, key: WPARAM, flags: LPARAM) -> bool {
    // Bit 30 is set for repeated key-down messages.
    const F12: WPARAM = 0x7b;
    msg == WM_KEYDOWN && key == F12 && (flags & (1 << 30)) == 0
}

unsafe extern "system" fn receive(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    let handled = msg == WM_KEYDOWN
        && (l & (1 << 30)) == 0
        && matches!(w, 0x7b | 0x25..=0x28)
        && unsafe { GetForegroundWindow() } == hwnd
        && crate::game_device::panel::hotkey(hwnd.addr(), w);
    let toggle = !handled && hud_key(msg, w, l);
    if toggle
        || matches!(
            msg,
            WM_INPUT | WM_KILLFOCUS | WM_SETFOCUS | WM_CANCELMODE | WM_NCDESTROY
        )
    {
        let mut remove = msg == WM_NCDESTROY;
        let (mouse, hud) = ROUTE
            .lock()
            .ok()
            .and_then(|mut slot| {
                let route = slot.as_ref()?;
                if route.window != hwnd.addr() {
                    return None;
                }
                let mouse = route.mouse.upgrade().map(Mouse);
                let hud = toggle.then(|| route.hud.upgrade()).flatten();
                remove |= mouse.is_none() && route.hud.strong_count() == 0;
                if remove {
                    *slot = None;
                }
                Some((mouse, hud))
            })
            .unwrap_or_default();
        if remove {
            unsafe {
                RemoveWindowSubclass(hwnd, Some(receive), id);
            }
        }
        if toggle {
            if let Some(visible) = hud
                && unsafe { GetForegroundWindow() } == hwnd
            {
                visible.fetch_xor(true, Relaxed);
            }
        } else if let Some(mouse) = mouse {
            if msg != WM_INPUT
                || w != RIM_INPUT as usize
                || unsafe { GetForegroundWindow() } != hwnd
            {
                mouse.reset();
            } else {
                read(&mouse, l);
            }
        }
    }
    // SAFETY: all messages, including foreground input cleanup, follow the
    // original window procedure. No lock is held across this call.
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

#[test]
fn hud_key_only_accepts_first_f12_press() {
    assert!(hud_key(WM_KEYDOWN, 0x7b, 1));
    assert!(!hud_key(WM_KEYDOWN, 0x7b, (1 << 30) | 1));
    assert!(!hud_key(WM_KEYDOWN, 0x7a, 1));
    assert!(!hud_key(WM_KEYUP, 0x7b, 1));
    assert!(!hud_key(WM_INPUT, 0x7b, 1));
}

#[test]
fn absolute_and_cancelled_input_do_not_move_the_camera() {
    let mouse = Mouse::new(500).unwrap();
    let start = mouse.sample().unwrap();
    let mut movement = RAWMOUSE {
        lLastX: 3,
        lLastY: -1,
        ..Default::default()
    };
    accept(&mouse, &movement);
    let next = mouse.sample().unwrap();
    assert_eq!((next.original.x, next.original.y), (3, -1));
    movement.usFlags = MOUSE_MOVE_ABSOLUTE;
    accept(&mouse, &movement);
    let now = mouse.sample().unwrap();
    assert_ne!(now.original.epoch, start.original.epoch);
    assert_eq!((now.original.x, now.original.y), (0, 0));
}
