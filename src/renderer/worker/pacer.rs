//! One-shot camera deadlines. A submitted frame can interrupt a pending redraw.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;
use std::time::Duration;
use windows_sys::Win32::System::Threading::*;

pub(super) struct Pacer {
    timer: OwnedHandle,
    signal: OwnedHandle,
}

impl Pacer {
    pub fn new() -> Option<Self> {
        // SAFETY: unnamed, non-inheritable objects. Transfer each successful
        // creation to exactly one OwnedHandle, including partial setup.
        unsafe {
            let raw = CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
            );
            if raw.is_null() {
                return None;
            }
            let timer = OwnedHandle::from_raw_handle(raw);
            let event = CreateEventW(null(), 0, 0, null());
            if event.is_null() {
                return None;
            }
            Some(Self {
                timer,
                signal: OwnedHandle::from_raw_handle(event),
            })
        }
    }

    pub fn arm(&self, delay: Duration) -> bool {
        // Relative deadlines use negative counts of 100 ns units. The mailbox
        // is locked until both handles are ready, so no frame can be missed.
        let due = -(delay.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64);
        unsafe {
            ResetEvent(self.signal.as_raw_handle()) != 0
                && SetWaitableTimer(self.timer.as_raw_handle(), &due, 0, None, null(), 0) != 0
        }
    }

    pub fn wait(&self) {
        let handles = [self.signal.as_raw_handle(), self.timer.as_raw_handle()];
        // SAFETY: both handles outlive the wait. Always recheck the queue and
        // sample age after a signal, timeout or spurious wake.
        unsafe {
            WaitForMultipleObjects(2, handles.as_ptr(), 0, 40);
        }
    }

    pub fn interrupt(&self) {
        // SAFETY: the mailbox owns this event for the entire call.
        unsafe {
            SetEvent(self.signal.as_raw_handle());
        }
    }
}
