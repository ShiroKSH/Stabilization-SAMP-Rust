//! Consider only physical cores present in the process affinity mask.
use std::io;
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformation, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessAffinityMask, SetProcessAffinityMask,
};

#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub mask: usize,
    cores: u32,
    lanes: u32,
}

impl Layout {
    /// A zero limit selects one participant per physical core, including the caller.
    pub fn new(mask: usize, partitions: &[usize], limit: u32) -> Self {
        let mut unused = mask;
        let mut cores = 0;
        for &siblings in partitions {
            if unused & siblings != 0 {
                unused &= !siblings;
                cores += 1;
            }
        }
        let cores = if cores == 0 {
            mask.count_ones().max(1)
        } else {
            cores
        };
        let lanes = if limit == 0 { cores } else { cores.min(limit) };
        Self { mask, cores, lanes }
    }
    pub fn physical(&self) -> u32 {
        self.cores
    }
    pub fn helpers(&self) -> u32 {
        self.lanes - 1
    }
    pub fn request_mask(allowed: usize, machine: usize, unlock: bool) -> Option<usize> {
        (unlock && allowed.is_power_of_two() && machine.count_ones() > 1 && machine & allowed != 0)
            .then_some(machine)
    }
    /// Applies to the current process only. Keep partial multi-CPU masks intact.
    pub fn discover(unlock: bool, limit: u32) -> io::Result<Self> {
        let (mut allowed, system) = masks()?;
        if let Some(target) = Self::request_mask(allowed, system, unlock) {
            // SAFETY: the pseudo-handle is local, target was returned by Windows for this group.
            if unsafe { SetProcessAffinityMask(GetCurrentProcess(), target) } != 0 {
                allowed = masks()?.0;
            }
        }
        let mut bytes = 0;
        // SAFETY: first request only asks for the required buffer size.
        unsafe {
            GetLogicalProcessorInformation(std::ptr::null_mut(), &mut bytes);
        }
        let record = size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
        let mut masks = Vec::new();
        if (record..=1024 * 1024).contains(&(bytes as usize)) {
            let mut rows = vec![
                SYSTEM_LOGICAL_PROCESSOR_INFORMATION::default();
                (bytes as usize).div_ceil(record)
            ];
            // SAFETY: rows holds at least the requested number of writable bytes.
            if unsafe { GetLogicalProcessorInformation(rows.as_mut_ptr(), &mut bytes) } != 0 {
                masks.extend(
                    rows.iter()
                        .take(bytes as usize / record)
                        .filter(|r| r.Relationship == RelationProcessorCore)
                        .map(|r| r.ProcessorMask),
                );
            }
        }
        Ok(Self::new(allowed, &masks, limit))
    }
}
pub fn masks() -> io::Result<(usize, usize)> {
    let (mut active, mut system) = (0, 0);
    // SAFETY: valid pseudo-handle, two disjoint pointer-sized out parameters.
    if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut active, &mut system) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((active, system))
}
