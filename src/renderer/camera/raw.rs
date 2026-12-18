//! Observe an existing foreground WM_INPUT route in the pinned game module.
//! Never register devices or consume messages on behalf of the application.
use super::{Motion, Mouse};
use std::sync::{Arc, Mutex, Weak};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static ROUTE: Mutex<Option<(usize, Weak<Motion>)>> = Mutex::new(None);

pub(crate) fn attached() -> bool {
    ROUTE.lock().is_ok_and(|route| {
        route
            .as_ref()
            .is_some_and(|(_, source)| source.strong_count() > 0)
    })
}

pub(crate) fn listen(window: usize, mouse: &Mouse) -> bool {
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
        *route = Some((window, Arc::downgrade(&mouse.0)));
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

unsafe extern "system" fn receive(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if matches!(
        msg,
        WM_INPUT | WM_KILLFOCUS | WM_SETFOCUS | WM_CANCELMODE | WM_NCDESTROY
    ) {
        let mouse = ROUTE.lock().ok().and_then(|mut slot| {
            let (window, reader) = slot.as_ref()?;
            if *window != hwnd.addr() {
                return None;
            }
            let mouse = reader.upgrade().map(Mouse);
            if msg == WM_NCDESTROY || mouse.is_none() {
                *slot = None;
            }
            mouse
        });
        if msg == WM_NCDESTROY || mouse.is_none() {
            unsafe {
                RemoveWindowSubclass(hwnd, Some(receive), id);
            }
        }
        if let Some(mouse) = mouse {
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
