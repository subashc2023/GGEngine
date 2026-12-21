//! A file only its owner can open, on Windows.
//!
//! The tool API's session file must be such a file, because its token unlocks the game. So must a
//! host's key file, whose key lets a run pose as the host. The file is created with its own DACL:
//!
//! - No ACEs inherited from its directory.
//! - All access for its owner, the user the process runs as.
//! - No access for anyone else.
//!
//! So no other user ever holds a handle, even one opened before a byte is written. This module
//! calls `CreateFileW` itself. std's `OpenOptions` inherits its directory's ACEs, and a DACL set
//! afterwards leaves earlier handles as they were.

use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::path::Path;
use std::ptr;

#[cfg(any(not(feature = "dev"), test))]
use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
#[cfg(any(not(feature = "dev"), test))]
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};

/// A private file's DACL, in SDDL.
///
/// The DACL is protected (`P`) and inherits no ACEs. Its one ACE allows (`A`) all file access
/// rights (`FA`) to the file's owner (`OW`, the Owner Rights SID). That ACE replaces the read and
/// change-DACL rights an owner has without one.
///
/// The owner is the creator token's default: the user the process runs as. For an elevated
/// administrator where policy says so (Windows Server's default), the owner is the Administrators
/// group. Members of that group can take any file anyway.
const OWNER_ALONE: &str = "D:P(A;;FA;;;OW)";

/// A private directory's DACL, in SDDL: protected and inherited by objects and child containers.
#[cfg(any(not(feature = "dev"), test))]
const OWNER_DIR: &str = "D:P(A;OICI;FA;;;OW)";

fn encode_wide(path: &Path) -> io::Result<Vec<u16>> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    if wide[..wide.len() - 1].contains(&0) {
        let message = "the path has a NUL in it";
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }
    Ok(wide)
}

fn parse_sddl(sddl: &str) -> io::Result<PSECURITY_DESCRIPTOR> {
    let wide: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: the SDDL ends in 0 and outlives the call. `descriptor` takes the descriptor made,
    // which callers free via `LocalFree`. Its size isn't asked for.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(descriptor)
}

/// Creates `dir` and any missing ancestors with [`OWNER_DIR`] from creation.
///
/// Used by builds without `dev` (which omit `gg-api`). Fails with `InvalidInput` for a path with
/// a NUL.
#[cfg(any(not(feature = "dev"), test))]
pub(crate) fn create_dir_all(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let _ = encode_wide(dir)?;
    if dir.is_dir() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cursor = dir;
    while !cursor.is_dir() {
        missing.push(cursor);
        match cursor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != cursor => {
                cursor = parent;
            }
            _ => break,
        }
    }
    let descriptor = parse_sddl(OWNER_DIR)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let created = (|| -> io::Result<()> {
        for ancestor in missing.into_iter().rev() {
            let verbatim;
            let target = match (ancestor.parent(), ancestor.file_name()) {
                (Some(parent), Some(name))
                    if !parent.as_os_str().is_empty() && ancestor.as_os_str().len() >= 248 =>
                {
                    verbatim = fs::canonicalize(parent)?.join(name);
                    &verbatim
                }
                _ => ancestor,
            };
            let wide = encode_wide(target)?;
            // SAFETY: `wide` ends in 0 and `attributes` holds the live descriptor for the call,
            // which copies it into the created directory.
            let made = unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) };
            if made == 0 {
                let error = io::Error::last_os_error();
                if !(error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) && target.is_dir()) {
                    return Err(error);
                }
            }
        }
        Ok(())
    })();
    // SAFETY: `descriptor` was allocated by `parse_sddl` and is freed once after any error is read.
    unsafe { LocalFree(descriptor) };
    created
}

/// Creates a new file at `path`, open for writing, with [`OWNER_ALONE`] from creation.
///
/// Fails with `AlreadyExists` if anything is there, a link too. A link isn't followed, like
/// `O_EXCL` on Unix. Fails with `InvalidInput` for a path with a NUL, like std does.
pub(crate) fn create_new(path: &Path) -> io::Result<File> {
    // Paths as long as std's threshold (MAX_PATH less room for an 8.3 name) work only in verbatim
    // form, `\\?\`. std uses that form for its own calls. `fs::canonicalize` gives the directory
    // in that form.
    let verbatim;
    let path = match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) if !dir.as_os_str().is_empty() && path.as_os_str().len() >= 248 => {
            verbatim = fs::canonicalize(dir)?.join(name);
            &verbatim
        }
        _ => path,
    };
    let wide = encode_wide(path)?;
    let descriptor = parse_sddl(OWNER_ALONE)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: the path ends in 0, and the attributes hold the descriptor just made. Both outlive
    // the call, which copies the descriptor into the file. The file is shared like std shares the
    // files it opens.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            CREATE_NEW,
            FILE_FLAG_OPEN_REPARSE_POINT,
            0,
        )
    };
    // The error is read before freeing the descriptor, because freeing may set the thread's last
    // error.
    let created = if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(handle)
    };
    // SAFETY: the conversion above allocated the descriptor the way `LocalFree` frees. Nothing
    // refers to it now that `CreateFileW` has returned, and it's freed once.
    unsafe { LocalFree(descriptor) };
    let handle = created?;
    // SAFETY: the handle is an open file's, just returned by `CreateFileW`; nothing else owns or
    // closes it.
    Ok(unsafe { File::from_raw_handle(handle as RawHandle) })
}

// The tests write through `write_private`, which only development builds have.
#[cfg(all(test, feature = "dev"))]
mod tests {
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
    use windows_sys::core::PWSTR;

    use super::*;
    use crate::dirs::tests::Scratch;

    /// The DACL of the file at `path`, in SDDL, as Windows reads it back.
    fn dacl(path: &Path) -> String {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: the path ends in 0 and outlives the call. `descriptor` takes the descriptor
        // allocated, which is freed below. The DACL pointer (into it), owner, group and SACL
        // aren't asked for.
        let read = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        assert_eq!(read, 0, "the file's DACL wasn't read");
        let mut sddl: PWSTR = ptr::null_mut();
        let mut len = 0;
        // SAFETY: the descriptor is the one just read. `sddl` takes the string allocated, which
        // is freed below. `len` takes its length, its 0 included.
        let converted = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut sddl,
                &mut len,
            )
        };
        assert_ne!(converted, 0, "the DACL wasn't written as SDDL");
        // SAFETY: the string is `len` UTF-16 units, alive until freed after this.
        let units = unsafe { std::slice::from_raw_parts(sddl, len as usize) };
        let text = String::from_utf16(units).expect("UTF-16");
        // SAFETY: each was allocated by its call the way `LocalFree` frees. Each is freed once,
        // with nothing referring to it after.
        unsafe {
            LocalFree(sddl.cast());
            LocalFree(descriptor);
        }
        text.trim_end_matches('\0').to_owned()
    }

    /// A private file's DACL is [`OWNER_ALONE`], and the owner can read the file. This holds over
    /// a file there before, whose DACL it doesn't take, and past MAX_PATH.
    #[test]
    fn a_private_file_is_its_owner_s_alone_whatever_was_there() {
        let scratch = Scratch::new("private-dacl");
        let path = scratch.0.join("sessions").join("game-1.json");
        crate::dirs::write(&path, b"old").expect("written");
        let inherited = dacl(&path);
        assert!(inherited.contains("ID;"), "{inherited}");
        crate::dirs::write_private(&path, b"token").expect("written");
        assert_eq!(dacl(&path), OWNER_ALONE);
        assert_eq!(fs::read(&path).expect("its owner reads it"), b"token");
        let long = (scratch.0.join("d".repeat(150)).join("e".repeat(150))).join("game-1.json");
        crate::dirs::write_private(&long, b"token").expect("written");
        // `GetNamedSecurityInfoW` reaches it through its verbatim form.
        assert_eq!(dacl(&fs::canonicalize(&long).expect("there")), OWNER_ALONE);
        assert_eq!(
            dacl(&fs::canonicalize(long.parent().expect("dir")).expect("there")),
            OWNER_DIR
        );
        let direct_dir = scratch.0.join("direct_private").join("nested");
        create_dir_all(&direct_dir).expect("created with OWNER_DIR");
        assert_eq!(dacl(&direct_dir), OWNER_DIR);
    }
}
