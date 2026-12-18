//! Shared by the build-time fixed pipeline and the runtime D3D9 translator.
use std::ffi::CStr;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D::{Fxc::*, ID3DBlob};
use windows::core::{Error, PCSTR, Result};

// Shared between the build host and the target's size assertion.
pub(super) const INSTANCE_WORDS: u32 = 32;

#[cfg(test)]
thread_local! {
    pub(super) static INVOCATIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(super) fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: shader bytecode and diagnostics are valid while the blob is alive.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()) }
}
pub(super) fn compile(source: &str, entry: &CStr, profile: &CStr) -> Result<ID3DBlob> {
    #[cfg(test)]
    INVOCATIONS.set(INVOCATIONS.get() + 1);
    let (mut code, mut diagnostics) = (None, None);
    // SAFETY: source comes from embedded files or bounded instruction templates.
    // No include handler or file access. Entry names and profiles are static.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr().cast()),
            PCSTR(profile.as_ptr().cast()),
            D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut diagnostics),
        )
    };
    if let Err(e) = result {
        if let Some(log) = diagnostics {
            return Err(Error::new(
                e.code(),
                String::from_utf8_lossy(bytes(&log)).trim_end_matches('\0'),
            ));
        }
        return Err(e);
    }
    code.ok_or_else(|| Error::new(E_FAIL, "shader compiler produced no code"))
}
