//! Display-only counters. The scene and its render-to-texture passes never
//! see the overlay. Only touch the final back buffer before presentation.
use super::{output, target::spec};
use crate::counters::{
    ProcessMeter,
    cores::{Reader, Sample},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
#[cfg(target_arch = "x86")]
use windows::Win32::Graphics::Direct3D9::{D3DCLEAR_TARGET, D3DRECT, IDirect3DDevice9};
use windows::Win32::Graphics::Direct3D11::*;

pub(super) const WIDTH: u32 = 276;
pub(super) const HEIGHT: u32 = 30;
const BARS: u32 = 204;
const BACK: u32 = 0xff10191f;
const RULE: u32 = 0xff2e414c;
const INK: u32 = 0xfff0f5f8;
const LABEL: u32 = 0xffa4b9c5;
const MINT: u32 = 0xff65e3b8;
const GOLD: u32 = 0xffffc476;

fn position([w, h]: [u32; 2]) -> Option<(u32, u32, u32)> {
    if w < WIDTH + 16 || h < HEIGHT + 16 {
        return None;
    }
    let scale = h.div_ceil(540).min(4).min((w - 16) / WIDTH);
    Some(((w - WIDTH * scale) / 2, h - (HEIGHT + 6) * scale, scale))
}

struct Reading {
    fps: u32,
    cpu: Option<f64>,
    cores: Sample,
}

pub(super) struct Hud {
    visible: Arc<AtomicBool>,
    jobs: Reader,
    clock: ProcessMeter,
    since: Option<Instant>,
    frames: u64,
    reading: Option<Reading>,
    tile: Option<ID3D11Texture2D>,
    scale: u32,
    failed: bool,
}

impl Hud {
    pub fn new(jobs: Reader, visible: Arc<AtomicBool>) -> Self {
        Self {
            visible,
            jobs,
            clock: ProcessMeter::start(),
            since: None,
            frames: 0,
            reading: None,
            tile: None,
            scale: 0,
            failed: false,
        }
    }

    fn sample(&mut self, now: Instant) -> bool {
        let Some(since) = self.since else {
            self.clock = ProcessMeter::start();
            self.jobs.sample();
            self.frames = 1;
            self.since = Some(now);
            self.reading = None;
            return true;
        };
        let elapsed = now.duration_since(since);
        if elapsed < Duration::from_secs(1) {
            self.frames += 1;
            return false;
        }
        self.reading = Some(Reading {
            fps: (self.frames as f64 / elapsed.as_secs_f64()).round() as u32,
            cpu: self.clock.read(),
            cores: self.jobs.sample(),
        });
        self.since = Some(now);
        self.frames = 1;
        true
    }

    pub fn draw(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        dst: &ID3D11Texture2D,
        [w, h]: [u32; 2],
    ) {
        let Some((x, y, scale)) =
            position([w, h]).filter(|_| !self.failed && self.visible.load(Relaxed))
        else {
            self.since = None;
            return;
        };
        let width = scale * WIDTH;
        if self.scale != scale {
            let desc = D3D11_TEXTURE2D_DESC {
                BindFlags: 0,
                ..spec(width, HEIGHT * scale)
            };
            // SAFETY: a single-sample copy source with the swap chain's format.
            let Ok(tile) = (unsafe { output(|p| device.CreateTexture2D(&desc, None, Some(p))) })
            else {
                self.failed = true;
                return;
            };
            self.tile = Some(tile);
            self.scale = scale;
            self.since = None;
        }
        let refresh = self.sample(Instant::now());
        let Some(tile) = &self.tile else { return };
        if refresh {
            let pixels = paint(self.reading.as_ref(), scale, true);
            // SAFETY: tightly packed BGRA rows, copied before returning.
            unsafe {
                ctx.UpdateSubresource(tile, 0, None, pixels.as_ptr().cast(), 4 * width, 0);
            }
        }
        // SAFETY: placement fits the single-sample swap chain. No game buffer
        // is mapped or retained and no graphics pipeline state is changed.
        unsafe {
            ctx.CopySubresourceRegion(dst, 0, x, y, 0, tile, 0, None);
        }
    }
}

#[cfg(target_arch = "x86")]
pub(super) struct NativeHud {
    monitor: Hud,
    size: [u32; 2],
    runs: [Vec<D3DRECT>; 6],
}

#[cfg(target_arch = "x86")]
impl NativeHud {
    const COLORS: [u32; 6] = [BACK, RULE, INK, LABEL, MINT, GOLD];

    pub fn new(jobs: Reader, visible: Arc<AtomicBool>) -> Self {
        Self {
            monitor: Hud::new(jobs, visible),
            size: [0; 2],
            runs: Default::default(),
        }
    }

    fn update(&mut self, x: u32, y: u32, scale: u32) {
        let area = |left, top, right, bottom| D3DRECT {
            x1: (x + left * scale) as i32,
            y1: (y + top * scale) as i32,
            x2: (x + right * scale) as i32,
            y2: (y + bottom * scale) as i32,
        };
        self.runs.iter_mut().for_each(Vec::clear);
        self.runs[0].push(area(0, 0, WIDTH, HEIGHT));
        let pixels = paint(self.monitor.reading.as_ref(), 1, false);
        for (row, line) in pixels.chunks_exact(WIDTH as usize).enumerate() {
            let mut start = 0;
            for run in line.chunk_by(|a, b| a == b) {
                let end = start + run.len() as u32;
                if run[0] != BACK
                    && let Some(i) = Self::COLORS.iter().position(|&c| c == run[0])
                {
                    self.runs[i].push(area(start, row as u32, end, row as u32 + 1));
                }
                start = end;
            }
        }
    }

    pub fn draw(&mut self, device: &IDirect3DDevice9, size: [u32; 2]) -> windows::core::Result<()> {
        let Some((x, y, scale)) = position(size).filter(|_| self.monitor.visible.load(Relaxed))
        else {
            self.monitor.since = None;
            return Ok(());
        };
        if self.monitor.sample(Instant::now()) || self.size != size {
            self.update(x, y, scale);
            self.size = size;
        }
        for (rects, color) in self.runs.iter().zip(Self::COLORS) {
            if !rects.is_empty() {
                // SAFETY: bounded back-buffer spans. A zero count would clear
                // the entire view. This path changes no D3D9 pipeline state.
                unsafe {
                    device.Clear(
                        rects.len() as u32,
                        rects.as_ptr(),
                        D3DCLEAR_TARGET as u32,
                        color,
                        1.,
                        0,
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'0' => [14, 17, 19, 21, 25, 17, 14],
        b'1' => [4, 12, 4, 4, 4, 4, 14],
        b'2' => [14, 17, 1, 2, 4, 8, 31],
        b'3' => [30, 1, 1, 14, 1, 1, 30],
        b'4' => [2, 6, 10, 18, 31, 2, 2],
        b'5' => [31, 16, 16, 30, 1, 1, 30],
        b'6' => [6, 8, 16, 30, 17, 17, 14],
        b'7' => [31, 1, 2, 4, 8, 8, 8],
        b'8' => [14, 17, 17, 14, 17, 17, 14],
        b'9' => [14, 17, 17, 15, 1, 2, 12],
        b'A' => [14, 17, 17, 31, 17, 17, 17],
        b'B' => [30, 17, 17, 30, 17, 17, 30],
        b'D' => [30, 17, 17, 17, 17, 17, 30],
        b'H' => [17, 17, 17, 31, 17, 17, 17],
        b'K' => [17, 18, 20, 24, 20, 18, 17],
        b'M' => [17, 27, 21, 21, 17, 17, 17],
        b'T' => [31, 4, 4, 4, 4, 4, 4],
        b'X' => [17, 17, 10, 4, 10, 17, 17],
        b'h' => [16, 16, 30, 17, 17, 17, 17],
        b'i' => [4, 0, 12, 4, 4, 4, 14],
        b'r' => [0, 0, 22, 25, 16, 16, 16],
        b'o' => [0, 0, 14, 17, 17, 17, 14],
        b'C' => [14, 17, 16, 16, 16, 17, 14],
        b'E' => [31, 16, 16, 30, 16, 16, 31],
        b'F' => [31, 16, 16, 30, 16, 16, 16],
        b'J' => [7, 2, 2, 2, 2, 18, 12],
        b'O' => [14, 17, 17, 17, 17, 17, 14],
        b'P' => [30, 17, 17, 30, 16, 16, 16],
        b'R' => [30, 17, 17, 30, 20, 18, 17],
        b'S' => [15, 16, 16, 14, 1, 1, 30],
        b'U' => [17, 17, 17, 17, 17, 17, 14],
        b'%' => [24, 25, 2, 4, 8, 19, 3],
        b'/' => [1, 1, 2, 4, 8, 16, 16],
        b'.' => [0, 0, 0, 0, 0, 6, 6],
        b'-' => [0, 0, 0, 14, 0, 0, 0],
        _ => [0; 7],
    }
}

fn paint(reading: Option<&Reading>, scale: u32, dx11: bool) -> Vec<u32> {
    let stride = (scale * WIDTH) as usize;
    let mut buffer = vec![BACK; stride * (scale * HEIGHT) as usize];
    let mut rect = |x: u32, y: u32, w: u32, h: u32, colour| {
        for row in y * scale..(y + h) * scale {
            let start = row as usize * stride + (x * scale) as usize;
            buffer[start..start + (w * scale) as usize].fill(colour);
        }
    };
    rect(0, 0, 2, HEIGHT, MINT);
    for x in [75, 115, 156, 196] {
        rect(x, 5, 1, 20, RULE);
    }
    let mut text = |x: u32, y: u32, label: &str, colour| {
        for (index, letter) in label.bytes().enumerate() {
            for (row, line) in glyph(letter).into_iter().enumerate() {
                for col in 0..5 {
                    if line & (16 >> col) != 0 {
                        rect(x + index as u32 * 6 + col, y + row as u32, 1, 1, colour);
                    }
                }
            }
        }
    };
    text(9, 5, "SA-MP RUST", INK);
    text(9, 18, "ShiroKSH", MINT);
    if dx11 {
        text(BARS, 5, "DX11", MINT);
    } else {
        text(BARS, 5, "DX9", GOLD);
    }
    for (x, label) in [(83, "FPS"), (123, "CPU"), (164, "CORES")] {
        text(x, 5, label, LABEL);
    }
    let Some(r) = reading else {
        for x in [83, 123, 164, BARS] {
            text(x, 18, "--", INK);
        }
        return buffer;
    };
    text(83, 18, &r.fps.min(99999).to_string(), INK);
    let load = r
        .cpu
        .filter(|v| v.is_finite())
        .map_or_else(|| "--".into(), |v| format!("{:.2}", v.clamp(0., 99.99)));
    text(123, 18, &load, INK);
    let n = r.cores.target as u32;
    if n == 0 {
        text(164, 18, "--", INK);
        text(BARS, 18, "--", INK);
        return buffer;
    }
    text(164, 18, &format!("{}/{}", r.cores.active(), n), MINT);
    let total = (r.cores.jobs - u64::from(r.cores.unknown)).max(1);
    for (id, &count) in r.cores.hits.iter().enumerate() {
        let x = id as u32 * 64 / n;
        let width = ((id as u32 + 1) * 64 / n - x).saturating_sub(1).max(1);
        let height = (count.min(total) * 9).div_ceil(total) as u32;
        rect(BARS + x, 16, width, 9, RULE);
        rect(BARS + x, 25 - height, width, height, MINT);
    }
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        executor::Executor,
        renderer::{Driver, Frame, Renderer, Target},
    };

    #[test]
    fn scaling_and_job_shares_fit_the_panel() {
        let mut sample = Reading {
            fps: 237,
            cpu: Some(6.87),
            cores: Sample {
                jobs: 12,
                target: 8,
                widest: 8,
                full: 0,
                unknown: 2,
                hits: vec![0, 1, 2, 4, 5, 7, 9, 10],
            },
        };
        let pixels = paint(Some(&sample), 1, true);
        for (i, expected) in [0, 1, 2, 4, 5, 7, 9, 9].into_iter().enumerate() {
            let count = (16..25)
                .filter(|y| pixels[y * WIDTH as usize + BARS as usize + i * 8] == MINT)
                .count();
            assert_eq!(count, expected);
        }
        let scaled = paint(Some(&sample), 4, true);
        for (index, &pixel) in scaled.iter().enumerate() {
            let stride = WIDTH as usize * 4;
            assert_eq!(
                pixel,
                pixels[(index / stride / 4) * WIDTH as usize + (index % stride) / 4]
            );
        }
        sample.fps = u32::MAX;
        sample.cpu = Some(f64::NAN);
        for target in 0..=32 {
            sample.cores.target = target;
            sample.cores.hits.resize(target, 100);
            assert_eq!(
                paint(Some(&sample), 2, true).len(),
                (4 * WIDTH * HEIGHT) as usize
            );
        }
    }

    #[test]
    fn visibility_starts_a_fresh_interval() {
        let pool = Executor::new(0).unwrap();
        let mut hud = Hud::new(pool.telemetry(), Arc::new(AtomicBool::new(true)));
        let start = Instant::now();
        assert!(hud.sample(start));
        assert!(hud.reading.is_none());
        for i in 1..100 {
            assert!(!hud.sample(start + Duration::from_millis(i * 10)));
        }
        assert!(hud.sample(start + Duration::from_secs(1)));
        assert_eq!(hud.reading.as_ref().unwrap().fps, 100);
        assert!(hud.sample(start + Duration::from_secs(2)));
        assert_eq!(hud.reading.unwrap().fps, 1);
    }

    #[cfg(target_arch = "x86")]
    #[test]
    #[ignore = "requires hardware D3D9"]
    fn hardware_native_hud_only_in_bottom_region() {
        use crate::game_device::fixture::{device9_mode, hidden_window_size, read_back_buffer};
        use windows::Win32::Graphics::Direct3D9::{D3DMULTISAMPLE_2_SAMPLES, D3DMULTISAMPLE_NONE};
        let pool = Executor::new(0).unwrap();
        let visible = Arc::new(AtomicBool::new(true));
        let [w, h] = [800, 600];
        let host = hidden_window_size(w as i32, h as i32);
        for mode in [D3DMULTISAMPLE_NONE, D3DMULTISAMPLE_2_SAMPLES] {
            let d = device9_mode(host.0, [w, h], mode).unwrap();
            let mut hud = NativeHud::new(pool.telemetry(), visible.clone());
            for enabled in [true, false, true] {
                visible.store(enabled, Relaxed);
                unsafe {
                    d.Clear(
                        0,
                        std::ptr::null(),
                        D3DCLEAR_TARGET as u32,
                        0xffff0000,
                        1.,
                        0,
                    )
                    .unwrap();
                }
                hud.draw(&d, [w, h]).unwrap();
                let frame = read_back_buffer(&d).unwrap();
                let mut expected = vec![[255, 0, 0, 255]; (w * h) as usize];
                if enabled {
                    let (x, y, scale) = position([w, h]).unwrap();
                    assert_eq!((x, y, scale), (124, 528, 2));
                    for (i, word) in paint(None, scale, false).into_iter().enumerate() {
                        let col = x + i as u32 % (WIDTH * scale);
                        let row = y + i as u32 / (WIDTH * scale);
                        let [a, r, g, b] = word.to_be_bytes();
                        expected[(row * w + col) as usize] = [r, g, b, a];
                    }
                }
                assert!(frame == expected);
            }
        }
    }

    #[test]
    fn warp_overlay_matches_the_tile_at_each_scale() {
        use crate::geometry::{Axes, Kind};
        let pool = Executor::new(2).unwrap();
        let mut log = pool.telemetry();
        let matrix = Axes::new([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [4., 5., 6.]]);
        let input = vec![[1., 2., 3.]; 65536];
        let mut output = vec![[0.; 3]; input.len()];
        let visible = Arc::new(AtomicBool::new(true));
        let mut hud = Hud::new(pool.telemetry(), visible.clone());
        let mut gpu = Renderer::new(Driver::Warp, 128, 64).unwrap();
        for [w, h, scale] in [
            [128, 64, 0],
            [292, 46, 1],
            [600, 600, 2],
            [850, 1200, 3],
            [1120, 1650, 4],
            [1120, 1650, 4],
        ] {
            gpu.resize(w, h).unwrap();
            gpu.draw(&Frame::default(), &pool).unwrap();
            let device = &gpu.assets.device;
            let ctx = &gpu.context;
            let mut copy = Target::new(device, w, h, 1, false).unwrap();
            // SAFETY: this test owns both matching BGRA single-sample buffers.
            unsafe {
                ctx.CopyResource(&copy.color, &gpu.target.color);
            }
            hud.draw(device, ctx, &copy.color, [w, h]);
            assert!(hud.reading.is_none());
            if scale != 0 {
                log.sample();
                for _ in 0..3 {
                    assert!(
                        pool.transform(&matrix, Kind::Position, &input, &mut output, 65536)
                            .scheduled
                    );
                }
                assert!(output.iter().all(|p| *p == [5., 7., 9.]));
                let per_core = log.sample();
                hud.since = Some(Instant::now() - Duration::from_secs(2));
                hud.draw(device, ctx, &copy.color, [w, h]);
                let measured = &hud.reading.as_ref().unwrap().cores;
                assert_eq!(measured.jobs, 3);
                assert_eq!(measured.hits, per_core.hits);
            }
            let pixels = copy.pixels(device, ctx).unwrap();
            let original = gpu.pixels().unwrap();
            let mut expected = original.clone();
            if scale != 0 {
                let tile = paint(hud.reading.as_ref(), scale, true);
                let width = WIDTH * scale;
                for (i, word) in tile.into_iter().enumerate() {
                    let x = (w - width) / 2 + i as u32 % width;
                    let y = h - (HEIGHT + 6) * scale + i as u32 / width;
                    let [a, r, g, b] = word.to_be_bytes();
                    expected[(y * w + x) as usize] = [r, g, b, a];
                }
            }
            assert!(pixels == expected);
            visible.store(false, Relaxed);
            unsafe {
                gpu.context.CopyResource(&copy.color, &gpu.target.color);
            }
            hud.draw(&gpu.assets.device, &gpu.context, &copy.color, [w, h]);
            assert!(hud.since.is_none());
            assert!(copy.pixels(&gpu.assets.device, &gpu.context).unwrap() == original);
            visible.store(true, Relaxed);
        }
    }
}
