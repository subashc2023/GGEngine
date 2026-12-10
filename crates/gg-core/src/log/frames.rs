//! A panic's frames, each a module and an offset.
//!
//! The build's kept symbols turn the frames into functions and lines offline (ARCHITECTURE.md's
//! Diagnostics). Each OS's own calls get the frames:
//!
//! - Windows: `RtlCaptureStackBackTrace` and `GetModuleHandleExW`.
//! - Linux: glibc's `backtrace` and `dladdr`.
//! - macOS: libSystem's `backtrace` and `dladdr`.

use std::fmt::Write as _;

/// The most frames a panic logs.
const MOST: usize = 64;

/// The caller's frames, innermost first, each `<module>+0x<offset>`, space-separated.
///
/// - The frames include this function's and the panic hook's.
/// - The module is its file name, not its path, because the path may name the player.
/// - The offset is from where the module is loaded. It's the offset of the return address less
///   one, which lies inside the call, where symbolizers take it to be.
/// - A frame no module holds is `?+0x<address>`.
/// - The text is empty on an OS whose calls this module doesn't make.
pub(super) fn capture() -> String {
    let mut text = String::new();
    for (module, offset) in frames() {
        if !text.is_empty() {
            text.push(' ');
        }
        write!(text, "{}+{offset:#x}", module.as_deref().unwrap_or("?"))
            .expect("a string takes any text");
    }
    text
}

/// A module's path's last part, after `/` or `\`.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(windows)]
fn frames() -> Vec<(Option<String>, usize)> {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };

    let mut addresses = [std::ptr::null_mut::<c_void>(); MOST];
    // SAFETY: the buffer holds `MOST` pointers, as many as it's asked for. The call may write a
    // hash, and is asked for none.
    let count = unsafe {
        RtlCaptureStackBackTrace(0, MOST as u32, addresses.as_mut_ptr(), std::ptr::null_mut())
    };
    let addresses = &addresses[..usize::from(count).min(MOST)];
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    (addresses.iter())
        .map(|&address| {
            let call = (address as usize).wrapping_sub(1);
            let mut module: HMODULE = 0;
            // SAFETY: with FROM_ADDRESS, the name is an address and needn't point at text. With
            // UNCHANGED_REFCOUNT, the module's count isn't raised, so that nothing is freed. The
            // call writes `module`.
            let found = unsafe { GetModuleHandleExW(flags, call as *const u16, &mut module) };
            if found == 0 {
                return (None, call);
            }
            let mut path = [0u16; 1024];
            // SAFETY: the buffer holds as many units as it's said to. `module` is a loaded module's
            // handle, and the module stays loaded while its code is on the stack.
            let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
            let path = String::from_utf16_lossy(&path[..(len as usize).min(path.len())]);
            let name = (!path.is_empty()).then(|| file_name(&path).to_owned());
            // A module's handle is the address it's loaded at.
            (name, call.wrapping_sub(module as usize))
        })
        .collect()
}

#[cfg(any(all(target_os = "linux", target_env = "gnu"), target_vendor = "apple"))]
fn frames() -> Vec<(Option<String>, usize)> {
    use std::ffi::{CStr, c_void};

    let mut addresses = [std::ptr::null_mut::<c_void>(); MOST];
    // SAFETY: the buffer holds `MOST` pointers, as many as it's asked for.
    let count = unsafe { libc::backtrace(addresses.as_mut_ptr(), MOST as libc::c_int) };
    let addresses = &addresses[..usize::try_from(count).unwrap_or(0).min(MOST)];
    (addresses.iter())
        .map(|&address| {
            let call = (address as usize).wrapping_sub(1);
            // SAFETY: an all-zero `Dl_info` has null pointers, and dladdr overwrites them.
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            // SAFETY: dladdr takes any address. It writes `info` if a loaded object holds the
            // address.
            let found = unsafe { libc::dladdr(call as *const c_void, &mut info) };
            if found == 0 || info.dli_fname.is_null() {
                return (None, call);
            }
            // SAFETY: the name is the loader's name of a loaded object, a C string that outlives
            // the call.
            let path = unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy();
            let name = file_name(&path).to_owned();
            // On Linux, this is the address addr2line takes, because the executable is
            // position-independent. On macOS, it's the offset from the image's header.
            (Some(name), call.wrapping_sub(info.dli_fbase as usize))
        })
        .collect()
}

#[cfg(not(any(
    windows,
    all(target_os = "linux", target_env = "gnu"),
    target_vendor = "apple"
)))]
fn frames() -> Vec<(Option<String>, usize)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_modules_file_name_is_its_paths_last_part() {
        assert_eq!(
            file_name(r"C:\Users\ada\Games\Foxball\Foxball.exe"),
            "Foxball.exe"
        );
        assert_eq!(file_name("/home/ada/foxball/Foxball"), "Foxball");
        assert_eq!(file_name("Foxball"), "Foxball");
    }
}
