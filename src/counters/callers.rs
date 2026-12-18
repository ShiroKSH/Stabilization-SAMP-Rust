//! Attribute completed helper work to the thread that submitted the vectors.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, GetThreadTimes};

pub(super) type Identity = (u32, u64);
const CAPACITY: usize = 16;

fn current() -> Option<Identity> {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the pseudo-handle is local to this thread. No open or close is required.
    unsafe {
        if GetThreadTimes(
            GetCurrentThread(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        ) == 0
        {
            return None;
        }
        let created = u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime);
        Some((GetCurrentThreadId(), created))
    }
}
thread_local! {
    static SOURCE: Option<Identity> = current();
}

#[derive(Default)]
struct Slot {
    owner: OnceLock<Identity>,
    count: AtomicU64,
}

#[derive(Default)]
pub(super) struct Callers {
    slots: [Slot; CAPACITY],
    unknown: AtomicU64,
}
#[derive(Default)]
pub(crate) struct Breakdown {
    entries: [(Option<Identity>, u64); CAPACITY],
    pub(super) unknown: u64,
}
impl Breakdown {
    pub(super) fn total(&self) -> u64 {
        self.unknown + self.entries.iter().map(|(_, n)| n).sum::<u64>()
    }
    #[cfg(any(test, target_arch = "x86"))]
    pub(super) fn work(&self, key: Identity) -> Option<u64> {
        self.entries
            .iter()
            .find(|(owner, _)| *owner == Some(key))
            .map(|(_, n)| *n)
            .or_else(|| (self.unknown == 0).then_some(0))
    }
}
impl Callers {
    pub(super) fn record(&self, n: u64) {
        if n != 0 {
            self.add(SOURCE.with(|source| *source), n);
        }
    }

    pub(super) fn add(&self, source: Option<Identity>, n: u64) {
        if let Some(key) = source {
            for slot in &self.slots {
                // Slots never change owners. A collector can drain a counter
                // without ever assigning its work to a recycled thread ID.
                if *slot.owner.get_or_init(|| key) == key {
                    slot.count.fetch_add(n, Ordering::Release);
                    return;
                }
            }
        }
        self.unknown.fetch_add(n, Ordering::Relaxed);
    }

    pub(super) fn drain(&self) -> Breakdown {
        let entries = std::array::from_fn(|i| {
            let slot = &self.slots[i];
            let n = slot.count.swap(0, Ordering::Acquire);
            (slot.owner.get().copied(), n)
        });
        Breakdown {
            entries,
            unknown: self.unknown.swap(0, Ordering::Relaxed),
        }
    }
}

#[test]
fn same_id_different_creation_and_overflow_remain_separate() {
    let sources = Callers::default();
    for created in 1..=CAPACITY as u64 {
        sources.add(Some((1, created)), created);
    }
    sources.add(Some((2, 1)), 4);
    sources.add(None, 7);
    sources.add(Some((1, 2)), u32::MAX as u64);
    let sample = sources.drain();
    assert_eq!(sample.work((1, 1)), Some(1));
    assert_eq!(sample.work((1, 2)), Some(u32::MAX as u64 + 2));
    assert_eq!(sample.work((2, 1)), None);
    assert_eq!(sample.unknown, 11);
    assert_eq!(
        sample.total(),
        (1..=CAPACITY as u64).sum::<u64>() + 11 + u32::MAX as u64
    );
    assert_eq!(sources.drain().total(), 0);
}

#[test]
fn concurrent_drains_preserve_the_total() {
    let sources = Callers::default();
    let mut total = 0;
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..7)
            .map(|_| {
                scope.spawn(|| {
                    for _ in 0..8000 {
                        sources.record(256);
                    }
                })
            })
            .collect();
        while workers.iter().any(|w| !w.is_finished()) {
            total += sources.drain().total();
            std::thread::yield_now();
        }
    });
    total += sources.drain().total();
    assert_eq!(total, 7 * 8000 * 256);
}
