//! The RenderWare bulk vector callback ABI uses consecutive 12-byte vectors
//! and four 16-byte matrix rows. Only the first three floats of a row are data.
use crate::{
    counters::Counters,
    executor::Executor,
    geometry::{Axes, Kind, Triple},
};
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{
    AtomicUsize,
    Ordering::{AcqRel, Acquire},
};
use std::sync::{Arc, OnceLock};

pub(crate) type Native =
    unsafe extern "C" fn(*mut Triple, *const Triple, i32, *const f32) -> *mut Triple;

pub(crate) struct Engine {
    pub pool: Arc<Executor>,
    pub cutoff: usize,
    pub fallback: [Native; 2],
    pub stats: Counters,
}
pub(crate) static LIVE: OnceLock<Engine> = OnceLock::new();

pub(crate) fn compatible(out: usize, input: usize, matrix: usize, count: usize) -> bool {
    if count == 0
        || count > 4_194_304
        || out == 0
        || input == 0
        || matrix == 0
        || (out | input | matrix) & 3 != 0
    {
        return false;
    }
    let bytes = count * size_of::<Triple>();
    let (Some(a), Some(b), Some(c)) = (
        out.checked_add(bytes),
        input.checked_add(bytes),
        matrix.checked_add(64),
    ) else {
        return false;
    };
    (out == input || a <= input || b <= out) && (a <= matrix || c <= out)
}

impl Engine {
    unsafe fn process(
        &self,
        which: Kind,
        dst: *mut Triple,
        src: *const Triple,
        n: i32,
        mat: *const f32,
    ) -> *mut Triple {
        let is_point = which == Kind::Position;
        #[cfg(target_arch = "x86")]
        crate::game_device::defer_on_owner();
        self.stats.call(n.max(0) as u32, is_point);
        if n < 32
            || ((n as usize) < self.cutoff && !is_x86_feature_detected!("avx2"))
            || !compatible(dst.addr(), src.addr(), mat.addr(), n as usize)
        {
            // SAFETY: delegate unchanged to the original ABI, including unusual aliasing.
            return unsafe { (self.fallback[usize::from(!is_point)])(dst, src, n, mat) };
        }
        // SAFETY: the engine owns these arrays through this synchronous call. The
        // scalar loads skip flag words and the caller retains all engine objects.
        let result = unsafe {
            let frame = Axes::new(std::array::from_fn(|r| {
                std::array::from_fn(|k| mat.add(r * 4 + k).read())
            }));
            self.pool
                .raw_transform(frame, which, src, dst, n as usize, self.cutoff)
        };
        self.stats.record(result);
        dst
    }
}
unsafe extern "C" fn points(
    d: *mut Triple,
    s: *const Triple,
    n: i32,
    m: *const f32,
) -> *mut Triple {
    // SAFETY: these function pointers become visible only after LIVE is set.
    let Some(engine) = LIVE.get() else {
        return ptr::null_mut();
    };
    unsafe { engine.process(Kind::Position, d, s, n, m) }
}
unsafe extern "C" fn directions(
    d: *mut Triple,
    s: *const Triple,
    n: i32,
    m: *const f32,
) -> *mut Triple {
    let Some(engine) = LIVE.get() else {
        return ptr::null_mut();
    };
    unsafe { engine.process(Kind::Direction, d, s, n, m) }
}

/// Publish both callbacks or roll back our own first write. Do not displace
/// handlers that another plug-in registered while this instance was starting.
pub(crate) fn install(slots: [&AtomicUsize; 2], stock: [Native; 2]) -> bool {
    let [p, v] = stock.map(|f| f as usize);
    let [new_p, new_v] = [points as Native, directions as Native].map(|f| f as usize);
    if slots[1].load(Acquire) != v
        || slots[0]
            .compare_exchange(p, new_p, AcqRel, Acquire)
            .is_err()
    {
        return false;
    }
    if slots[1]
        .compare_exchange(v, new_v, AcqRel, Acquire)
        .is_err()
    {
        let _ = slots[0].compare_exchange(new_p, p, AcqRel, Acquire);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static FALLBACK: AtomicU32 = AtomicU32::new(0);
    unsafe extern "C" fn original(
        dst: *mut Triple,
        _: *const Triple,
        _: i32,
        _: *const f32,
    ) -> *mut Triple {
        FALLBACK.fetch_add(1, Relaxed);
        dst
    }
    #[test]
    fn registration_calls_and_foreign_callbacks() {
        let fallback = [original as Native; 2];
        let first = AtomicUsize::new(fallback[0] as usize);
        let second = AtomicUsize::new(3);
        assert!(!install([&first, &second], fallback));
        assert_eq!(first.load(Relaxed), fallback[0] as usize);
        second.store(fallback[1] as usize, Relaxed);
        assert!(
            LIVE.set(Engine {
                pool: Executor::new(7).unwrap().into(),
                cutoff: 2048,
                fallback,
                stats: Default::default()
            })
            .is_ok()
        );
        assert!(install([&first, &second], fallback));
        assert!(!install([&first, &second], fallback));
        let p: Native = unsafe { std::mem::transmute(first.load(Acquire)) };
        let d: Native = unsafe { std::mem::transmute(second.load(Acquire)) };
        let a = [
            1.,
            0.,
            0.,
            f32::NAN,
            0.,
            1.,
            0.,
            f32::NAN,
            0.,
            0.,
            1.,
            f32::NAN,
            5.,
            6.,
            7.,
            f32::NAN,
        ];
        let mut data = vec![[1., 2., 3.]; 100003];
        let buf = data.as_mut_ptr();
        unsafe {
            p(buf, buf, 1, a.as_ptr());
            d(buf.add(1), buf, 65536, a.as_ptr());
            d(buf, buf, 193, a.as_ptr());
            assert_eq!(p(buf, buf, 100003, a.as_ptr()), buf);
            assert_eq!(d(buf, buf, 100003, a.as_ptr()), buf);
        }
        let simd = is_x86_feature_detected!("avx2");
        assert_eq!(FALLBACK.load(Relaxed), if simd { 2 } else { 3 });
        assert!(data.iter().all(|v| *v == [6., 8., 10.]));
        let snapshot = LIVE.get().unwrap().stats.sample();
        assert_eq!(
            (snapshot.points, snapshot.directions, snapshot.parallel),
            (2, 3, 2)
        );
        assert_eq!(snapshot.local, if simd { 193 } else { 0 });
        assert_eq!(snapshot.elements, 200006);
        assert_eq!(LIVE.get().unwrap().stats.sample().parallel, 0);
    }
    #[test]
    fn rejects_partial_aliases_and_overflows() {
        assert!(!compatible(4, 8, 40000, 4096));
        assert!(!compatible(4, 4, 8, 4096));
        assert!(!compatible(usize::MAX - 3, 8, 40, 4096));
        assert!(!compatible(4, 8, 40, usize::MAX));
        assert!(compatible(4, 4, 60000, 4096));
    }
}
