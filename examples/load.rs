//! Load the real x86 artifact outside the game. It must remain inert in this host.
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

fn main() -> std::io::Result<()> {
    let name = std::env::args_os()
        .nth(1)
        .ok_or_else(|| std::io::Error::other("Pass an ASI file to load"))?;
    let path = std::fs::canonicalize(name)?;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    for _ in 0..5 {
        // SAFETY: only run this example on your own build. The loader owns one
        // reference for each successful LoadLibrary and releases it in this loop.
        unsafe {
            let module = LoadLibraryW(wide.as_ptr());
            if module.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let entry = GetProcAddress(module, c"DllMain".as_ptr().cast());
            if FreeLibrary(module) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if entry.is_none() {
                return Err(std::io::Error::other("Missing entry export"));
            }
        }
    }
    println!("Passed five ASI load and unload cycles");
    Ok(())
}
