use super::{Buffer, Kind};
#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;
use std::ops::Range;

// Each 128-bit half handles four packed XYZ vectors. The three reads finish
// before the first write, including for in-place transforms with no padding.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn eight(job: &Buffer, range: Range<usize>) -> usize {
    let [a, b, c, t] = job.transform.0;
    let coordinate = |v: __m256, w: __m256, u: __m256, i: usize| {
        let p = _mm256_mul_ps(v, _mm256_set1_ps(a[i]));
        let q = _mm256_mul_ps(w, _mm256_set1_ps(b[i]));
        let r = _mm256_mul_ps(u, _mm256_set1_ps(c[i]));
        let s = _mm256_add_ps(_mm256_add_ps(p, q), r);
        if job.kind == Kind::Position {
            _mm256_add_ps(s, _mm256_set1_ps(t[i]))
        } else {
            s
        }
    };
    let mut i = range.start;
    while i + 8 <= range.end {
        // SAFETY: eight triples occupy 24 floats in this tile. The second half
        // starts twelve floats after the first. Neither pointer needs SIMD alignment.
        unsafe {
            let from = job.input.add(i).cast::<f32>();
            let to = job.output.add(i).cast::<f32>();
            let r0 = _mm256_loadu2_m128(from.add(12), from);
            let r1 = _mm256_loadu2_m128(from.add(16), from.add(4));
            let r2 = _mm256_loadu2_m128(from.add(20), from.add(8));
            let hi = _mm256_shuffle_ps::<0x9e>(r1, r2);
            let lo = _mm256_shuffle_ps::<0x49>(r0, r1);
            let x = _mm256_shuffle_ps::<0x8c>(r0, hi);
            let y = _mm256_shuffle_ps::<0xd8>(lo, hi);
            let z = _mm256_shuffle_ps::<0xcd>(lo, r2);
            let p = coordinate(x, y, z, 0);
            let q = coordinate(x, y, z, 1);
            let r = coordinate(x, y, z, 2);
            let first =
                _mm256_shuffle_ps::<0xc4>(_mm256_unpacklo_ps(p, q), _mm256_unpacklo_ps(r, p));
            let second =
                _mm256_shuffle_ps::<0x4e>(_mm256_unpacklo_ps(q, r), _mm256_unpackhi_ps(p, q));
            let third =
                _mm256_shuffle_ps::<0xec>(_mm256_unpackhi_ps(r, p), _mm256_unpackhi_ps(q, r));
            _mm256_storeu2_m128(to.add(12), to, first);
            _mm256_storeu2_m128(to.add(16), to.add(4), second);
            _mm256_storeu2_m128(to.add(20), to.add(8), third);
        }
        i += 8;
    }
    i
}
