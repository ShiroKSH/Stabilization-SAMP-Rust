//! A non-activating owned window, independent of the D3D9 device lifetime.
//! All window operations and frame-counter reads stay on the game thread.
use super::{STATE, Status, word};
use crate::counters::{
    ProcessMeter,
    cores::{Reader, Sample},
};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT, SIZE},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::*,
};

const GAME_FRAMES: usize = 0xb7cb4c;
const BACK: u32 = 0x101b23;
const LINE: u32 = 0x32424e;
const INK: u32 = 0xf3f7fa;
const GREY: u32 = 0xb2c3ce;
const MINT: u32 = 0x70edbf;
const GOLD: u32 = 0xffc87a;
const WIDTH: i32 = 496;
const STRIP: i32 = 60;
const MENU: i32 = 226;
const PERIODS: [u64; 3] = [500, 1000, 2000];

static MODE: AtomicU32 = AtomicU32::new(0);
static FPS: AtomicU32 = AtomicU32::new(u32::MAX);
thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

pub(crate) fn status() -> String {
    let mode = [
        "off",
        "ready",
        "visible",
        "menu",
        "hidden",
        "background",
        "error",
    ]
    .get(MODE.load(Relaxed) as usize)
    .copied()
    .unwrap_or("unknown");
    let fps = FPS.load(Relaxed);
    if fps == u32::MAX {
        format!("panel={mode}")
    } else {
        format!("panel={mode} game_fps={fps}")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Choices {
    open: bool,
    row: usize,
    show: bool,
    position: usize,
    scale: usize,
    period: usize,
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            open: false,
            row: 0,
            show: true,
            position: 0,
            scale: 1,
            period: 1,
        }
    }
}

impl Choices {
    fn key(&mut self, key: usize) -> bool {
        match key {
            0x7b => self.open = !self.open,
            _ if !self.open => return false,
            0x26 => self.row = (self.row + 3) % 4,
            0x28 => self.row = (self.row + 1) % 4,
            0x25 | 0x27 => {
                let step = if key == 0x25 { 2 } else { 1 };
                match self.row {
                    0 => self.show = !self.show,
                    1 => self.position = (self.position + step) % 3,
                    2 => self.scale = (self.scale + step) % 3,
                    _ => self.period = (self.period + step) % 3,
                }
            }
            _ => return false,
        }
        true
    }

    fn layout(self, width: i32, height: i32) -> Option<Layout> {
        if width < 336 || height < 240 {
            return None;
        }
        let auto = (height * 100 / 1080).clamp(85, 155);
        let scale = (auto * [80, 100, 120][self.scale] / 100)
            .min((width - 16) * 100 / WIDTH)
            .min((height - 72) * 100 / (MENU + STRIP));
        let w = WIDTH * scale / 100;
        let h = (STRIP + if self.open { MENU } else { 0 }) * scale / 100;
        let margin = (height / 20).max(44);
        let (x, y) = match self.position {
            0 => ((width - w) / 2, height - margin - h),
            1 => ((width - w) / 2, 12),
            _ => (width - w - 12, height - margin - h),
        };
        Some(Layout { x, y, w, h, scale })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: i32,
}

fn rate(previous: Option<u32>, next: Option<u32>, elapsed: Duration) -> Option<u32> {
    let delta = next?.wrapping_sub(previous?);
    let value = f64::from(delta) / elapsed.as_secs_f64();
    (value.is_finite() && value <= 100_000.).then(|| value.round() as u32)
}

fn output() -> (u64, u64) {
    if let Ok(state) = STATE.try_lock()
        && let Status::Running(weak) = &*state
        && let Some(metrics) = weak.upgrade()
        && let Ok(snapshot) = metrics.0.try_lock()
    {
        return (snapshot.totals.frames, snapshot.totals.native_frames);
    }
    (0, 0)
}

#[derive(Default)]
struct Reading {
    fps: Option<u32>,
    cpu: Option<f64>,
    cores: Option<Sample>,
    dx: u8,
}

struct Panel {
    host: HWND,
    popup: HWND,
    timer: usize,
    choices: Choices,
    visible: Arc<AtomicBool>,
    last: Option<Layout>,
    since: Instant,
    base: Option<u32>,
    previous: (u64, u64),
    cpu: ProcessMeter,
    jobs: Reader,
    reading: Reading,
}

pub(super) fn start(window: usize, jobs: Reader, visible: Arc<AtomicBool>) -> bool {
    let host = window as HWND;
    // SAFETY: this is an owned, click-through Win32 popup created on the host's UI thread.
    unsafe {
        let popup = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            windows_sys::w!("STATIC"),
            windows_sys::w!("SA-MP RUST"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            host,
            null_mut(),
            null_mut(),
            null(),
        );
        if popup.is_null() {
            MODE.store(6, Relaxed);
            return false;
        }
        let timer = SetTimer(null_mut(), 0, 60, Some(tick));
        if timer == 0 {
            DestroyWindow(popup);
            MODE.store(6, Relaxed);
            return false;
        }
        PANEL.set(Some(Panel {
            host,
            popup,
            timer,
            choices: Choices::default(),
            visible,
            last: None,
            since: Instant::now(),
            base: frame_counter(),
            previous: output(),
            cpu: ProcessMeter::start(),
            jobs,
            reading: Reading::default(),
        }));
        MODE.store(1, Relaxed);
        true
    }
}

fn frame_counter() -> Option<u32> {
    if cfg!(test) {
        None
    } else {
        word(GAME_FRAMES).map(|v| v as u32)
    }
}

pub(crate) fn hotkey(window: usize, key: usize) -> bool {
    PANEL.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return false;
        };
        let Some(panel) = state.as_mut() else {
            return false;
        };
        if panel.host.addr() != window || !panel.choices.key(key) {
            return false;
        }
        panel.visible.store(panel.choices.show, Relaxed);
        panel.last = None;
        true
    })
}

unsafe extern "system" fn tick(_: HWND, _: u32, timer: usize, _: u32) {
    PANEL.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return;
        };
        let Some(panel) = state.as_mut().filter(|p| p.timer == timer) else {
            return;
        };
        // SAFETY: the owner destroys its popups. Never act on a recycled HWND.
        unsafe {
            if IsWindow(panel.host) == 0 || GetWindow(panel.popup, GW_OWNER) != panel.host {
                KillTimer(null_mut(), timer);
                *state = None;
                MODE.store(0, Relaxed);
                return;
            }
        }
        panel.update();
    });
}

impl Panel {
    fn update(&mut self) {
        let elapsed = self.since.elapsed();
        let refresh = elapsed >= Duration::from_millis(PERIODS[self.choices.period]);
        if refresh {
            let frame = frame_counter();
            let current = output();
            self.reading = Reading {
                fps: rate(self.base, frame, elapsed),
                cpu: self.cpu.read(),
                cores: Some(self.jobs.sample()),
                dx: if current.0 > self.previous.0 {
                    11
                } else if current.1 > self.previous.1 {
                    9
                } else {
                    0
                },
            };
            FPS.store(self.reading.fps.unwrap_or(u32::MAX), Relaxed);
            self.previous = current;
            self.base = frame;
            self.since = Instant::now();
        }
        // SAFETY: the owner and popup were validated by the UI timer.
        unsafe {
            let mut r = RECT::default();
            let mut pt = POINT::default();
            let foreground = GetForegroundWindow() == self.host && IsIconic(self.host) == 0;
            let layout = (foreground
                && (self.choices.show || self.choices.open)
                && GetClientRect(self.host, &mut r) != 0
                && ClientToScreen(self.host, &mut pt) != 0)
                .then(|| self.choices.layout(r.right, r.bottom))
                .flatten();
            let Some(mut layout) = layout else {
                if IsWindowVisible(self.popup) != 0 {
                    ShowWindow(self.popup, SW_HIDE);
                }
                self.last = None;
                MODE.store(if foreground { 4 } else { 5 }, Relaxed);
                return;
            };
            layout.x += pt.x;
            layout.y += pt.y;
            if !refresh && self.last == Some(layout) {
                return;
            }
            let Some(canvas) = Canvas::new(layout) else {
                MODE.store(6, Relaxed);
                return;
            };
            canvas.draw(self.choices, &self.reading);
            if !canvas.publish(self.popup) {
                MODE.store(6, Relaxed);
                return;
            }
            ShowWindow(self.popup, SW_SHOWNOACTIVATE);
            self.last = Some(layout);
            MODE.store(if self.choices.open { 3 } else { 2 }, Relaxed);
        }
    }
}

struct Canvas {
    area: Layout,
    dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
}

fn color(rgb: u32) -> u32 {
    rgb.swap_bytes() >> 8
}

impl Canvas {
    fn new(area: Layout) -> Option<Self> {
        // SAFETY: SelectObject is undone before the bitmap and memory DC are released.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = area.w;
            info.bmiHeader.biHeight = -area.h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let original = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as i32);
            Some(Self {
                area,
                dc,
                bitmap,
                original,
            })
        }
    }

    fn pos(&self, n: i32) -> i32 {
        n * self.area.scale / 100
    }

    fn block(&self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        let r = RECT {
            left: self.pos(x),
            top: self.pos(y),
            right: self.pos(x + w),
            bottom: self.pos(y + h),
        };
        unsafe {
            let brush = CreateSolidBrush(color(rgb));
            if !brush.is_null() {
                FillRect(self.dc, &r, brush);
                DeleteObject(brush);
            }
        }
    }

    fn text(&self, x: i32, y: i32, size: i32, rgb: u32, label: &str) {
        let data: Vec<u16> = label.encode_utf16().collect();
        // SAFETY: explicit UTF-16 length, all objects belong to this paint call.
        unsafe {
            let font = CreateFontW(
                -self.pos(size),
                0,
                0,
                0,
                600,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                ANTIALIASED_QUALITY as u32,
                0,
                windows_sys::w!("Segoe UI"),
            );
            if font.is_null() {
                return;
            }
            let old = SelectObject(self.dc, font);
            SetTextColor(self.dc, color(rgb));
            TextOutW(
                self.dc,
                self.pos(x),
                self.pos(y),
                data.as_ptr(),
                data.len() as i32,
            );
            SelectObject(self.dc, old);
            DeleteObject(font);
        }
    }

    fn draw(&self, choices: Choices, data: &Reading) {
        self.block(0, 0, WIDTH, STRIP + MENU, BACK);
        let y = if choices.open { MENU } else { 0 };
        if choices.open {
            self.text(18, 12, 19, INK, "Настройки панели");
            self.text(380, 15, 13, GREY, "F12  Закрыть");
            let options = [
                ("Показывать панель", if choices.show { "Да" } else { "Нет" }),
                (
                    "Положение",
                    ["Снизу по центру", "Сверху по центру", "Справа внизу"][choices.position],
                ),
                ("Размер", ["Маленький", "Авто", "Большой"][choices.scale]),
                (
                    "Обновление",
                    ["0,5 секунды", "1 секунда", "2 секунды"][choices.period],
                ),
            ];
            for (i, (label, value)) in options.into_iter().enumerate() {
                let top = 46 + i as i32 * 36;
                let selected = i == choices.row;
                if selected {
                    self.block(9, top, WIDTH - 18, 34, 0x203e40);
                    self.block(9, top, 3, 34, MINT);
                    self.text(272, top + 5, 16, MINT, "‹");
                    self.text(462, top + 5, 16, MINT, "›");
                }
                self.text(20, top + 6, 16, if selected { INK } else { GREY }, label);
                self.text(295, top + 6, 16, if selected { MINT } else { INK }, value);
            }
            self.text(20, 198, 14, GREY, "↑ ↓   Выбор          ← →   Изменить");
            self.block(0, MENU - 1, WIDTH, 1, LINE);
        }
        self.block(0, y, 4, STRIP, MINT);
        self.text(16, y + 9, 15, INK, "SA-MP RUST");
        self.text(16, y + 30, 15, MINT, "ShiroKSH");
        for x in [125, 207, 286, 372] {
            self.block(x, y + 12, 1, 36, LINE);
        }
        for (x, title) in [(140, "FPS"), (222, "CPU"), (301, "ЯДРА")] {
            self.text(x, y + 7, 12, GREY, title);
        }
        self.text(
            140,
            y + 23,
            21,
            INK,
            &data.fps.map_or_else(|| "--".into(), |f| f.to_string()),
        );
        self.text(
            222,
            y + 23,
            21,
            INK,
            &data.cpu.map_or_else(|| "--".into(), |n| format!("{n:.2}")),
        );
        let count = data
            .cores
            .as_ref()
            .filter(|v| v.target != 0)
            .map_or_else(|| "--".into(), |v| format!("{}/{}", v.active(), v.target));
        self.text(301, y + 23, 21, MINT, &count);
        let (mode, tint) = match data.dx {
            11 => ("DX11", MINT),
            9 => ("DX9", GOLD),
            _ => ("RW", GOLD),
        };
        self.text(386, y + 7, 13, tint, mode);
        self.text(451, y + 7, 13, GREY, "F12");
        if let Some(cores) = &data.cores {
            let n = cores.hits.len() as i32;
            let total = cores.jobs.saturating_sub(cores.unknown as u64).max(1);
            for (i, &hits) in cores.hits.iter().enumerate() {
                let i = i as i32;
                let x = 96 * i / n;
                let w = (96 * (i + 1) / n - x - 2).max(1);
                let h = (hits.min(total) * 17).div_ceil(total) as i32;
                self.block(386 + x, y + 30, w, 17, LINE);
                if h > 0 {
                    self.block(386 + x, y + 47 - h, w, h, MINT);
                }
            }
        }
    }

    fn publish(&self, window: HWND) -> bool {
        let area = self.area;
        let dst = POINT {
            x: area.x,
            y: area.y,
        };
        let size = SIZE {
            cx: area.w,
            cy: area.h,
        };
        let alpha = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 244,
            ..Default::default()
        };
        // SAFETY: the source is exactly the bitmap selected in the memory DC.
        unsafe {
            UpdateLayeredWindow(
                window,
                null_mut(),
                &dst,
                &size,
                self.dc,
                &POINT::default(),
                0,
                &alpha,
                ULW_ALPHA,
            ) != 0
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.original);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a Windows desktop"]
    fn hardware_panel_without_device_or_focus_change() {
        let host = crate::game_device::fixture::hidden_window_size(1280, 720);
        let window = host.0.0.addr();
        let pool = crate::executor::Executor::new(0).unwrap();
        let visible = Arc::new(AtomicBool::new(true));
        let foreground = unsafe { GetForegroundWindow() };
        assert!(start(window, pool.telemetry(), visible.clone()));
        assert!(hotkey(window, 0x7b));
        assert!(hotkey(window, 0x27));
        assert!(!visible.load(Relaxed));
        PANEL.with(|state| {
            let mut slot = state.borrow_mut();
            let panel = slot.take().unwrap();
            assert!(panel.choices.open);
            let layout = panel.choices.layout(3440, 1440).unwrap();
            let canvas = Canvas::new(layout).unwrap();
            canvas.draw(panel.choices, &panel.reading);
            assert!(canvas.publish(panel.popup));
            unsafe {
                assert_eq!(GetWindow(panel.popup, GW_OWNER), host.0.0);
                assert_eq!(GetForegroundWindow(), foreground);
                assert_eq!(GetPixel(canvas.dc, 1, layout.h - 4), color(MINT));
                assert_eq!(GetPixel(canvas.dc, 1, 1), color(BACK));
                let mut rect = RECT::default();
                assert_ne!(GetWindowRect(panel.popup, &mut rect), 0);
                assert_eq!(
                    (
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top
                    ),
                    (layout.x, layout.y, layout.w, layout.h)
                );
                assert_ne!(KillTimer(null_mut(), panel.timer), 0);
                assert_ne!(DestroyWindow(panel.popup), 0);
            }
        });
    }
    #[test]
    fn menu_selects_and_wraps_only_while_open() {
        let mut m = Choices::default();
        assert!(!m.key(0x27));
        assert!(m.key(0x7b) && m.open);
        assert!(m.key(0x27) && !m.show);
        assert!(m.key(0x28) && m.key(0x25) && m.position == 2);
        assert!(m.key(0x28) && m.key(0x27) && m.scale == 2);
        assert!(m.key(0x28) && m.key(0x25) && m.period == 0);
        assert!(m.key(0x28) && m.row == 0);
        assert!(m.key(0x26) && m.row == 3);
        assert!(m.key(0x7b) && !m.open);
        assert!(!m.key(0x28));
    }

    #[test]
    fn bottom_strip_clears_the_clock_and_menu_stays_in_client() {
        for (w, h) in [
            (336, 240),
            (640, 480),
            (1280, 720),
            (3440, 1440),
            (3840, 2160),
        ] {
            for position in 0..3 {
                for scale in 0..3 {
                    for open in [true, false] {
                        let c = Choices {
                            position,
                            scale,
                            open,
                            ..Default::default()
                        };
                        let layout = c.layout(w, h).unwrap();
                        assert!(layout.x >= 0 && layout.y >= 0);
                        assert!(layout.x + layout.w <= w && layout.y + layout.h <= h);
                        if position == 0 && w == 3440 {
                            assert!(layout.y + layout.h <= 1368);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn game_rate_rejects_resets_and_handles_wrap() {
        let d = Duration::from_secs(1);
        assert_eq!(rate(Some(100), Some(367), d), Some(267));
        assert_eq!(rate(Some(1000), Some(0), d), None);
        assert_eq!(rate(Some(u32::MAX - 5), Some(2), d), Some(8));
        assert_eq!(rate(None, Some(123), d), None);
    }
}
