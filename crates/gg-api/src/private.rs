//! Owner-only directories, owner-only files, and zero-TOCTOU owner-verified reads.
//!
//! Session files and art-worker records carry bearer tokens and loopback ports. Creating both the
//! containing directories and files with owner-only permissions prevents other local users from
//! reading tokens or planting decoy records. Reading through [`read_owned`] opens the file first
//! and checks ownership on the open handle before reading a byte, preventing TOCTOU swaps.

use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(windows)]
pub(crate) use windows::owner_security;

/// Creates `dir` and any missing ancestors with owner-only permissions.
///
/// - Unix: mode `0o700` on newly created directories.
/// - Windows: protected owner-only DACL `D:P(A;OICI;FA;;;OW)` on each newly created directory.
///
/// # Errors
///
/// - `InvalidInput` if `dir` contains an interior NUL.
/// - Any OS I/O error creating a directory.
pub fn create_dir_all(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        unix::create_dir_all(dir)
    }
    #[cfg(windows)]
    {
        windows::create_dir_all(dir)
    }
}

/// Creates a new file at `path`, open for writing, readable and writable only by its owner from
/// creation.
///
/// - Unix: `create_new(true)` with mode `0o600`.
/// - Windows: `CreateFileW` with `CREATE_NEW | FILE_FLAG_OPEN_REPARSE_POINT` and protected
///   owner-only DACL `D:P(A;;FA;;;OW)`.
///
/// # Errors
///
/// - `AlreadyExists` if anything already exists at `path` (including a link).
/// - `InvalidInput` if `path` contains an interior NUL.
/// - Any OS I/O error creating the file.
pub fn create_new(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        unix::create_new(path)
    }
    #[cfg(windows)]
    {
        windows::create_new(path)
    }
}

/// Opens `path`, verifies on the open handle that it is a regular file owned by the current user,
/// and reads its bytes from that same handle.
///
/// Returns `Ok(None)` when the path is a symlink or reparse point, is not a regular file, or is
/// owned by another user, without deleting or modifying it.
///
/// # Errors
///
/// - Any OS I/O error opening, inspecting ownership of, or reading `path`.
pub fn read_owned(path: &Path) -> io::Result<Option<Vec<u8>>> {
    #[cfg(unix)]
    {
        unix::read_owned(path)
    }
    #[cfg(windows)]
    {
        windows::read_owned(path)
    }
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, File};
    use std::io::{self, Read};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::path::Path;

    pub(super) fn create_dir_all(dir: &Path) -> io::Result<()> {
        if dir.as_os_str().is_empty() {
            return Ok(());
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }

    pub(super) fn create_new(path: &Path) -> io::Result<File> {
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }

    pub(super) fn read_owned(path: &Path) -> io::Result<Option<Vec<u8>>> {
        let flags = (rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW).bits() as i32;
        let mut file = match File::options().read(true).custom_flags(flags).open(path) {
            Ok(file) => file,
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        if !meta.file_type().is_file() || meta.uid() != rustix::process::geteuid().as_raw() {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }
}

// Creating directories and files with an owner-only DACL and querying the open handle's owner SID
// call Windows security APIs that require unsafe code, confined to this submodule.
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::fs::{self, File};
    use std::io::{self, Read};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE, LocalFree, PSID,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        SECURITY_ATTRIBUTES, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// Protected owner-only DACL for files and paging-file mappings.
    const OWNER_ALONE: &str = "D:P(A;;FA;;;OW)";

    /// Protected owner-only inheritable DACL for private directories.
    const OWNER_DIR: &str = "D:P(A;OICI;FA;;;OW)";

    /// An SDDL-parsed `SECURITY_DESCRIPTOR`, freed via `LocalFree` on drop.
    pub(crate) struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

    impl SecurityDescriptor {
        fn parse(sddl: &str) -> io::Result<Self> {
            let wide: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
            let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
            // SAFETY: `wide` is NUL-terminated and outlives the call; `descriptor` receives a
            // LocalAlloc-allocated security descriptor freed once in `Drop`.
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
            Ok(Self(descriptor))
        }

        pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.0,
                bInheritHandle: 0,
            }
        }
    }

    impl Drop for SecurityDescriptor {
        fn drop(&mut self) {
            // SAFETY: `self.0` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`
            // and is freed once here after callers have finished using `SECURITY_ATTRIBUTES`.
            unsafe { LocalFree(self.0) };
        }
    }

    /// Parses [`OWNER_ALONE`] into a [`SecurityDescriptor`] for owner-only files or mappings.
    pub(crate) fn owner_security() -> io::Result<SecurityDescriptor> {
        SecurityDescriptor::parse(OWNER_ALONE)
    }

    fn encode_wide(path: &Path) -> io::Result<Vec<u16>> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        if wide[..wide.len() - 1].contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the path has a NUL in it",
            ));
        }
        Ok(wide)
    }

    pub(super) fn create_dir_all(dir: &Path) -> io::Result<()> {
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
        let sd = SecurityDescriptor::parse(OWNER_DIR)?;
        let attributes = sd.attributes();
        let created = (|| -> io::Result<()> {
            for ancestor in missing.into_iter().rev() {
                create_dir_one(ancestor, &attributes)?;
            }
            Ok(())
        })();
        // Drop after `create_dir_one` has captured any `last_os_error()`.
        drop(sd);
        created
    }

    fn create_dir_one(path: &Path, attributes: &SECURITY_ATTRIBUTES) -> io::Result<()> {
        let verbatim;
        let target = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name))
                if !parent.as_os_str().is_empty() && path.as_os_str().len() >= 248 =>
            {
                verbatim = fs::canonicalize(parent)?.join(name);
                &verbatim
            }
            _ => path,
        };
        let wide = encode_wide(target)?;
        // SAFETY: `wide` is NUL-terminated and `attributes` points to a live `SECURITY_DESCRIPTOR`
        // for the duration of `CreateDirectoryW`, which copies the descriptor onto the directory.
        let made = unsafe { CreateDirectoryW(wide.as_ptr(), attributes) };
        if made != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) && target.is_dir() {
            return Ok(());
        }
        Err(error)
    }

    pub(super) fn create_new(path: &Path) -> io::Result<File> {
        let verbatim;
        let path = match (path.parent(), path.file_name()) {
            (Some(dir), Some(name))
                if !dir.as_os_str().is_empty() && path.as_os_str().len() >= 248 =>
            {
                verbatim = fs::canonicalize(dir)?.join(name);
                &verbatim
            }
            _ => path,
        };
        let wide = encode_wide(path)?;
        let sd = SecurityDescriptor::parse(OWNER_ALONE)?;
        let attributes = sd.attributes();
        // SAFETY: `wide` is NUL-terminated and `attributes` points to a live `SECURITY_DESCRIPTOR`
        // for the duration of `CreateFileW`, which copies the descriptor onto the new file.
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
        // Capture `last_os_error` before `sd` drops and calls `LocalFree`.
        let created = if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(handle)
        };
        drop(sd);
        let handle = created?;
        // SAFETY: `handle` is an open file handle freshly created by `CreateFileW`; nothing else
        // owns or closes it.
        Ok(unsafe { File::from_raw_handle(handle as RawHandle) })
    }

    struct LocalGuard(PSECURITY_DESCRIPTOR);

    impl Drop for LocalGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was allocated by `GetSecurityInfo` and is freed once here.
            unsafe { LocalFree(self.0) };
        }
    }

    struct HandleGuard(HANDLE);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an open kernel handle from `OpenProcessToken`, closed once here.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn query_token_info(token: HANDLE, class: i32) -> io::Result<Vec<usize>> {
        let mut needed: u32 = 0;
        // SAFETY: querying the required buffer size with a null buffer and 0 length is documented
        // for `GetTokenInformation`.
        let _ = unsafe { GetTokenInformation(token, class, ptr::null_mut(), 0, &mut needed) };
        let probe_err = io::Error::last_os_error();
        if needed == 0 || probe_err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(probe_err);
        }
        let words = (needed as usize).div_ceil(size_of::<usize>());
        let mut buf = vec![0usize; words];
        // SAFETY: `buf` is pointer-aligned (`usize`) and holds at least `needed` bytes.
        let got = unsafe {
            GetTokenInformation(token, class, buf.as_mut_ptr().cast(), needed, &mut needed)
        };
        if got == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }

    pub(super) fn read_owned(path: &Path) -> io::Result<Option<Vec<u8>>> {
        let mut file = match File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            Ok(file) => file,
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    && (path.is_dir()
                        || fs::symlink_metadata(path).is_ok_and(|meta| {
                            (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                        })) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file() {
            return Ok(None);
        }
        let handle = file.as_raw_handle() as HANDLE;
        let mut file_owner: PSID = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `handle` is an open file handle owned by `file`. `file_owner` points inside
        // `descriptor`, which `_descriptor` keeps alive until `EqualSid` finishes.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut file_owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _descriptor = LocalGuard(descriptor);
        if file_owner.is_null() {
            return Ok(None);
        }

        let mut token: HANDLE = 0;
        // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle; `token` takes
        // the opened token handle closed by `_token`.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened == 0 {
            return Err(io::Error::last_os_error());
        }
        let _token = HandleGuard(token);

        let user_buf = query_token_info(token, TokenUser)?;
        if user_buf.len() * size_of::<usize>() < size_of::<TOKEN_USER>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "short TOKEN_USER buffer",
            ));
        }
        // SAFETY: `query_token_info(TokenUser)` populated a pointer-aligned `TOKEN_USER` at `user_buf`.
        let user_sid = unsafe { (*user_buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let matches_user = !user_sid.is_null() && {
            // SAFETY: `file_owner` (in `_descriptor`) and `user_sid` (in `user_buf`) are valid SIDs.
            unsafe { EqualSid(file_owner, user_sid) != 0 }
        };
        let matches_owner = if matches_user {
            true
        } else {
            // On Windows Server elevated processes default newly created objects' owner to
            // `TokenOwner` (`BUILTIN\Administrators`) rather than `TokenUser`.
            let owner_buf = query_token_info(token, TokenOwner)?;
            if owner_buf.len() * size_of::<usize>() < size_of::<TOKEN_OWNER>() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "short TOKEN_OWNER buffer",
                ));
            }
            // SAFETY: `query_token_info(TokenOwner)` populated a pointer-aligned `TOKEN_OWNER`.
            let owner_sid = unsafe { (*owner_buf.as_ptr().cast::<TOKEN_OWNER>()).Owner };
            !owner_sid.is_null() && {
                // SAFETY: `file_owner` (in `_descriptor`) and `owner_sid` (in `owner_buf`) are valid SIDs.
                unsafe { EqualSid(file_owner, owner_sid) != 0 }
            }
        };
        if !matches_owner {
            return Ok(None);
        }

        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    #[cfg(test)]
    pub(super) fn dacl(path: &Path) -> String {
        use windows_sys::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
        };
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
        use windows_sys::core::PWSTR;

        let wide = encode_wide(path).expect("valid path");
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated; `descriptor` is freed via `LocalFree` below.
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
        assert_eq!(read, 0, "GetNamedSecurityInfoW failed: {read}");
        let mut sddl: PWSTR = ptr::null_mut();
        let mut len = 0;
        // SAFETY: `descriptor` is alive; `sddl` receives a LocalAlloc UTF-16 string freed below.
        let converted = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut sddl,
                &mut len,
            )
        };
        assert_ne!(converted, 0, "SDDL conversion failed");
        // SAFETY: `sddl` points to `len` UTF-16 code units valid until `LocalFree` below.
        let units = unsafe { std::slice::from_raw_parts(sddl, len as usize) };
        let text = String::from_utf16(units).expect("UTF-16");
        // SAFETY: both pointers were allocated by Windows security APIs and are freed once.
        unsafe {
            LocalFree(sddl.cast());
            LocalFree(descriptor);
        }
        text.trim_end_matches('\0').to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Write};
    #[cfg(unix)]
    use std::path::Path;

    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("gg-api-private-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn create_dir_all_and_create_new_and_read_owned_round_trip() {
        let root = scratch("roundtrip");
        let nested = root.join("a").join("b");
        create_dir_all(&nested).expect("nested private dirs created");
        // Idempotent when the directory already exists.
        create_dir_all(&nested).expect("existing dir succeeds");

        let file_path = nested.join("secret.json");
        let mut file = create_new(&file_path).expect("private file created");
        file.write_all(b"bearer-token").expect("written");
        drop(file);

        // Second `create_new` refuses to overwrite.
        let err = create_new(&file_path).expect_err("already exists");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);

        // `read_owned` reads our own file and skips directories.
        assert_eq!(
            read_owned(&file_path).expect("reads owned"),
            Some(b"bearer-token".to_vec())
        );
        assert_eq!(read_owned(&nested).expect("dir skipped"), None);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&root), 0o700);
            assert_eq!(mode(&root.join("a")), 0o700);
            assert_eq!(mode(&nested), 0o700);
            assert_eq!(mode(&file_path), 0o600);
        }

        #[cfg(windows)]
        {
            assert_eq!(windows::dacl(&root), "D:P(A;OICI;FA;;;OW)");
            assert_eq!(windows::dacl(&nested), "D:P(A;OICI;FA;;;OW)");
            assert_eq!(windows::dacl(&file_path), "D:P(A;;FA;;;OW)");
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn read_owned_skips_files_owned_by_another_user() {
        let euid = rustix::process::geteuid().as_raw();
        let hosts = Path::new("/etc/hosts");
        if euid != 0 && hosts.is_file() {
            assert_eq!(
                read_owned(hosts).expect("unowned file returns Ok(None)"),
                None
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_owned_skips_symlinks_and_fifos_without_blocking() {
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let root = scratch("symlink-fifo");
        create_dir_all(&root).expect("private dir created");

        let target = root.join("real.json");
        let mut file = create_new(&target).expect("regular file created");
        file.write_all(b"secret").expect("written");
        drop(file);

        let link = root.join("link.json");
        symlink(&target, &link).expect("symlink created");
        assert_eq!(
            read_owned(&link).expect("symlink returns Ok(None)"),
            None,
            "symlink to owned regular file must not be followed"
        );
        assert_eq!(
            read_owned(&target).expect("direct regular file still reads"),
            Some(b"secret".to_vec())
        );

        let fifo = root.join("pipe.json");
        let status = Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo runs");
        assert!(status.success(), "mkfifo succeeded");
        assert_eq!(
            read_owned(&fifo).expect("fifo returns Ok(None) without blocking"),
            None,
            "FIFO must be rejected immediately without hanging"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_private_dirs_and_files_work_past_max_path_and_reject_nul() {
        let root = scratch("long");
        let deep = root.join("d".repeat(150)).join("e".repeat(150));
        create_dir_all(&deep).expect("long dir created");
        let canon_dir = fs::canonicalize(&deep).expect("canonical dir");
        assert_eq!(windows::dacl(&canon_dir), "D:P(A;OICI;FA;;;OW)");

        let file_path = deep.join("worker.json");
        let mut file = create_new(&file_path).expect("long file created");
        file.write_all(b"ok").expect("written");
        drop(file);
        let canon_file = fs::canonicalize(&file_path).expect("canonical file");
        assert_eq!(windows::dacl(&canon_file), "D:P(A;;FA;;;OW)");
        assert_eq!(read_owned(&canon_file).expect("read"), Some(b"ok".to_vec()));

        let with_nul = root.join("bad\0name");
        assert_eq!(
            create_dir_all(&with_nul).expect_err("nul dir").kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            create_new(&with_nul).expect_err("nul file").kind(),
            io::ErrorKind::InvalidInput
        );
        let _ = fs::remove_dir_all(&root);
    }
}
