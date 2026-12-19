use crate::renderer::Occlusion;
use std::io::{self, Read};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub threads: u32,
    pub expand: bool,
    pub batch: usize,
    pub burst_batch: usize,
    pub log_seconds: u32,
    pub windowed_d3d9: bool,
    pub immediate_d3d11: bool,
    pub hud: bool,
    pub adaptive_filtering: bool,
    pub occlusion: Occlusion,
    pub hbao: u32,
    pub late_mouse: u32,
    pub camera_hz: u32,
    pub motion_hz: u32,
    pub frame_limit: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            threads: 0,
            expand: true,
            batch: 65536,
            burst_batch: 8192,
            log_seconds: 5,
            windowed_d3d9: false,
            immediate_d3d11: false,
            hud: false,
            adaptive_filtering: false,
            occlusion: Occlusion::Auto,
            hbao: 0,
            late_mouse: 0,
            camera_hz: 0,
            motion_hz: 0,
            frame_limit: 0,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::File::open(path) {
            Ok(f) => {
                let mut s = String::new();
                f.take(16385).read_to_string(&mut s)?;
                Self::parse(&s)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }
    pub fn parse(text: &str) -> io::Result<Self> {
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidData, "Invalid stabilization settings");
        if text.len() > 16384 || text.contains('\0') {
            return Err(invalid());
        }
        let mut section = false;
        let mut result = Self::default();
        for row in text.trim_start_matches('\u{feff}').lines() {
            let row = row.split([';', '#']).next().unwrap_or("").trim();
            if row.is_empty() {
                continue;
            }
            if row.starts_with('[') {
                section = row.eq_ignore_ascii_case("[runtime]");
                continue;
            }
            if !section {
                continue;
            }
            let (k, v) = row.split_once('=').ok_or_else(invalid)?;
            let n = v.trim().parse::<u32>().map_err(|_| invalid())?;
            match k.trim().to_ascii_lowercase().as_str() {
                "enabled" if n <= 1 => result.enabled = n == 1,
                "threads" if n <= 32 => result.threads = n,
                "expandsinglecpu" if n <= 1 => result.expand = n == 1,
                "minbatch" if (512..=4194304).contains(&n) => result.batch = n as usize,
                "burstbatch" if n == 0 || (8192..=4194304).contains(&n) => {
                    result.burst_batch = n as usize
                }
                "logseconds" if n <= 600 => result.log_seconds = n,
                "windowedd3d9" if n <= 1 => result.windowed_d3d9 = n == 1,
                "immediated3d11" if n <= 1 => result.immediate_d3d11 = n == 1,
                "hud" if n <= 1 => result.hud = n == 1,
                "adaptivefiltering" if n <= 1 => result.adaptive_filtering = n == 1,
                "hiz" if n == 0 => result.occlusion = Occlusion::Off,
                "hiz" if n == 1 => result.occlusion = Occlusion::Auto,
                "hbao" if n <= 100 => result.hbao = n,
                "latemouse" if n <= 5000 => result.late_mouse = n,
                "camerahz" if n == 0 || (32..=1000).contains(&n) => result.camera_hz = n,
                "motionhz" if n == 0 || (32..=1000).contains(&n) => result.motion_hz = n,
                "framelimit" if n == 0 || (10..=10_000).contains(&n) => result.frame_limit = n,
                _ => return Err(invalid()),
            }
        }
        Ok(result)
    }
}

#[test]
fn factory_settings_and_bounds() {
    assert_eq!(
        Settings::parse(include_str!("../Stabilization-SAMP-Rust.ini")).unwrap(),
        Settings::default()
    );
    let v =
        Settings::parse("\u{feff}[runtime]\r\nEnabled=0 ; comment\r\nThreads=4\nExpandSingleCpu=0")
            .unwrap();
    assert!(!v.enabled && !v.expand && v.threads == 4);
    assert!(!v.windowed_d3d9);
    assert!(!v.immediate_d3d11);
    assert!(
        Settings::parse("[Runtime]\nImmediateD3D11=1")
            .unwrap()
            .immediate_d3d11
    );
    assert!(!v.hud);
    assert!(Settings::parse("[Runtime]\nHUD=1").unwrap().hud);
    assert!(!v.adaptive_filtering);
    assert_eq!(v.occlusion, Occlusion::Auto);
    assert_eq!(v.hbao, 0);
    assert_eq!(v.late_mouse, 0);
    assert_eq!(v.camera_hz, 0);
    assert_eq!(v.motion_hz, 0);
    assert_eq!(v.frame_limit, 0);
    for fps in [0, 10, 240, 10_000] {
        assert_eq!(
            Settings::parse(&format!("[Runtime]\nFrameLimit={fps}"))
                .unwrap()
                .frame_limit,
            fps
        );
    }
    assert_eq!(
        Settings::parse("[Runtime]\nMotionHz=240")
            .unwrap()
            .motion_hz,
        240
    );
    assert_eq!(
        Settings::parse("[Runtime]\nCameraHz=240")
            .unwrap()
            .camera_hz,
        240
    );
    assert_eq!(
        Settings::parse("[Runtime]\nLateMouse=5000")
            .unwrap()
            .late_mouse,
        5000
    );
    assert_eq!(Settings::parse("[Runtime]\nHBAO=100").unwrap().hbao, 100);
    assert_eq!(
        Settings::parse("[Runtime]\nHiZ=0").unwrap().occlusion,
        Occlusion::Off
    );
    assert!(
        Settings::parse("[Runtime]\nAdaptiveFiltering=1")
            .unwrap()
            .adaptive_filtering
    );
    assert_eq!(
        Settings::parse("[Runtime]\nBurstBatch=0")
            .unwrap()
            .burst_batch,
        0
    );
    assert_eq!(
        Settings::parse("[Runtime]\nBurstBatch=32768")
            .unwrap()
            .burst_batch,
        32768
    );
    assert!(
        Settings::parse("[Runtime]\nWindowedD3D9=1")
            .unwrap()
            .windowed_d3d9
    );
    for line in [
        "WindowedD3D9=2",
        "ImmediateD3D11=2",
        "Hud=2",
        "AdaptiveFiltering=2",
        "HiZ=2",
        "HBAO=101",
        "LateMouse=5001",
        "CameraHz=31",
        "CameraHz=1001",
        "MotionHz=31",
        "MotionHz=1001",
        "FrameLimit=9",
        "FrameLimit=10001",
        "Enabled=-1",
        "MinBatch=0",
        "BurstBatch=8191",
        "BurstBatch=4194305",
        "Threads=400",
        "LogSeconds=700",
        "Threads=2=3",
        "MinBatch=4294967296",
    ] {
        assert!(Settings::parse(&format!("[Runtime]\n{line}")).is_err());
    }
}
