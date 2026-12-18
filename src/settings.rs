use std::io::{self, Read};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub threads: u32,
    pub expand: bool,
    pub batch: usize,
    pub log_seconds: u32,
    pub windowed_d3d9: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            threads: 0,
            expand: true,
            batch: 65536,
            log_seconds: 5,
            windowed_d3d9: false,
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
                "logseconds" if n <= 600 => result.log_seconds = n,
                "windowedd3d9" if n <= 1 => result.windowed_d3d9 = n == 1,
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
    assert!(
        Settings::parse("[Runtime]\nWindowedD3D9=1")
            .unwrap()
            .windowed_d3d9
    );
    for line in [
        "WindowedD3D9=2",
        "Enabled=-1",
        "MinBatch=0",
        "Threads=400",
        "LogSeconds=700",
        "Threads=2=3",
        "MinBatch=4294967296",
    ] {
        assert!(Settings::parse(&format!("[Runtime]\n{line}")).is_err());
    }
}
