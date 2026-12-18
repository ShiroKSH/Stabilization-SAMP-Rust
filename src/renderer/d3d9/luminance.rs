//! D3D9 luminance samples replicate the first channel into RGB. Expand
//! once on upload so fixed-function and programmable sampling agree.
use super::{Assets, Executor, Report, Texture, invalid};
use std::ffi::c_void;
use std::ops::Range;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::core::Result;

struct Rows<'a> {
    source: &'a [u8],
    pitch: usize,
    width: usize,
    alpha: bool,
    destination: *mut [u8; 4],
}

unsafe fn convert(data: *const c_void, range: Range<usize>) {
    // SAFETY: the owner validates the complete pitched input and reserves
    // width * height output pixels. Each task initializes distinct rows.
    let work = unsafe { &*data.cast::<Rows<'_>>() };
    for row in range {
        let start = row * work.pitch;
        let dest = unsafe { work.destination.add(row * work.width) };
        if work.alpha {
            let input = &work.source[start..start + 2 * work.width];
            for (x, pair) in input.chunks_exact(2).enumerate() {
                let l = pair[0];
                unsafe { dest.add(x).write([l, l, l, pair[1]]) };
            }
        } else {
            for (x, &l) in work.source[start..start + work.width].iter().enumerate() {
                unsafe { dest.add(x).write([l, l, l, 255]) };
            }
        }
    }
}

fn expand(
    [width, height]: [usize; 2],
    alpha: bool,
    (pitch, source): (u32, &[u8]),
    pool: Option<&Executor>,
) -> Result<(Vec<[u8; 4]>, Report)> {
    let pitch = pitch as usize;
    if !(1..=8192).contains(&width)
        || !(1..=8192).contains(&height)
        || pitch < width * (1 + usize::from(alpha))
        || pitch > source.len() / height
    {
        return Err(invalid("invalid luminance dimensions or row pitch"));
    }
    let pixels = width * height;
    let mut dst = Vec::new();
    dst.try_reserve_exact(pixels)
        .map_err(|_| invalid("luminance texture allocation failed"))?;
    let work = Rows {
        source,
        pitch,
        width,
        alpha,
        destination: dst.as_mut_ptr(),
    };
    let raw = std::ptr::from_ref(&work).cast();
    // SAFETY: both paths join before setting the vector length. Each
    // output row is written once and no source padding is interpreted.
    let report = unsafe {
        let result = if let Some(pool) = pool.filter(|_| pixels >= 128 * 1024) {
            pool.dispatch_tiled(height, 1, 8192usize.div_ceil(width), convert, raw)
        } else {
            convert(raw, 0..height);
            Report {
                items: height,
                peak: 1,
                ..Default::default()
            }
        };
        dst.set_len(pixels);
        result
    };
    Ok((dst, report))
}

pub(super) fn upload(
    assets: &Assets,
    [w, h]: [u32; 2],
    alpha: bool,
    levels: &[(u32, &[u8])],
    pool: Option<&Executor>,
) -> Result<Texture> {
    if !(1..=8192).contains(&w)
        || !(1..=8192).contains(&h)
        || levels.is_empty()
        || levels.len() > w.max(h).ilog2() as usize + 1
    {
        return Err(invalid("invalid luminance texture or mip count"));
    }
    let mut expanded = Vec::with_capacity(levels.len());
    for (i, &source) in levels.iter().enumerate() {
        let size = [w, h].map(|n| (n >> i).max(1) as usize);
        let (data, _) = expand(size, alpha, source, pool)?;
        expanded.push((size[0] as u32 * 4, data));
    }
    let rows: Vec<_> = expanded
        .iter()
        .map(|(pitch, data)| (*pitch, data.as_flattened()))
        .collect();
    assets.texture_data(w, h, DXGI_FORMAT_R8G8B8A8_UNORM, &rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn padded_luminance_rows_match_in_parallel() {
        let pool = Executor::new(7).unwrap();
        for alpha in [false, true] {
            let (w, h) = (1021, 513);
            let pitch = w * (1 + usize::from(alpha)) + 11;
            let source: Vec<_> = (0..pitch * h)
                .map(|i| (i.wrapping_mul(31) ^ i.rotate_left(7)) as u8)
                .collect();
            let decode =
                |execution| expand([w, h], alpha, (pitch as u32, &source), execution).unwrap();
            let (parallel, report) = decode(Some(&pool));
            println!(
                "luminance alpha={alpha} pixels={} {report:?}",
                parallel.len()
            );
            assert!(report.scheduled);
            assert_eq!(report.items, h);
            assert_eq!(parallel, decode(None).0);
            for (index, p) in parallel.iter().enumerate() {
                let at = index / w * pitch + index % w * (1 + usize::from(alpha));
                let l = source[at];
                let a = if alpha { source[at + 1] } else { 255 };
                assert_eq!(*p, [l, l, l, a]);
            }
        }
        assert!(expand([4, 1], true, (7, &[1; 8]), None).is_err());
        assert!(expand([2, 4], false, (u32::MAX, &[1; 8]), None).is_err());
        assert!(expand([1, 0], false, (1, &[]), None).is_err());
    }
}
