//! Cross-process shared memory backing a view's header and triple-buffered pixel slots.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::{Header, MAX_VIEW_BYTES, PIXEL, SLOTS, SLOTS_AT};

#[cfg(all(test, target_os = "linux"))]
pub(super) use linux::{create_raw, fetch_fd, serve_custom_fd};
#[cfg(all(test, target_os = "macos"))]
pub(super) use macos::create_raw;
#[cfg(all(test, windows))]
pub(super) use windows::create_raw;

/// The memories this process has made. The count numbers their names on Windows and macOS.
#[cfg(any(windows, target_os = "macos"))]
static MADE: AtomicU32 = AtomicU32::new(0);

/// Memory shared with another process, mapped into this one, by its name.
///
/// Each platform prevents a client from shrinking the mapping to trigger `SIGBUS`:
/// - Linux seals an anonymous `memfd` with `F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL` and passes
///   the descriptor over a same-UID Unix domain socket.
/// - macOS uses a POSIX shared memory object whose size XNU fixes after its first `ftruncate`.
/// - Windows uses a fixed-size paging-file mapping with an owner-only DACL.
pub(super) struct Memory {
    name: String,
    base: NonNull<u8>,
    len: usize,
    /// The bytes of each slot, as this end checked them. 0 until then.
    capacity: usize,
    /// The mapping, open while it's mapped. `Memory`'s drop unmaps it before its fields drop.
    #[cfg(windows)]
    _handle: windows::Handle,
    /// Local Unix socket server handing out the sealed memfd until `unlink` or drop.
    #[cfg(target_os = "linux")]
    server: Option<linux::FdServer>,
    /// Whether this process made it and its name hasn't been removed.
    #[cfg(target_os = "macos")]
    named: bool,
}

// SAFETY: the memory is reached only through atomics and copies, from whichever thread has the
// `Memory`. The other process reaches it whichever thread this process uses.
unsafe impl Send for Memory {}

// SAFETY: through a shared `Memory`, threads reach only the header, whose fields are atomic. A
// slot's pixels are written only through a `&mut Writer`. They are read only through the `Reader`,
// which owns its memory.
unsafe impl Sync for Memory {}

impl Memory {
    pub(super) fn header(&self) -> &Header {
        // SAFETY: `Memory::create` and `Memory::open` guarantee `self.len >= SLOTS_AT`, which is
        // at least `size_of::<Header>()`. The mapping is page-aligned and lives as long as `self`,
        // and each field is atomic so it may change underneath the reference.
        unsafe { self.base.cast::<Header>().as_ref() }
    }

    /// Where slot `slot`'s pixels begin.
    fn slot(&self, slot: u64) -> NonNull<u8> {
        assert!(slot < SLOTS, "a view has {SLOTS} slots");
        // SAFETY: the slot and its capacity's bytes are within the memory. This end checked the
        // capacity against the memory's length.
        unsafe { self.base.add(SLOTS_AT + slot as usize * self.capacity) }
    }

    /// Copies `from` into `slot` through aligned relaxed atomic stores, never forming a `&mut [u8]`
    /// over shared memory.
    pub(super) fn write_slot(&self, slot: u64, from: &[u8]) {
        assert!(
            from.len() <= self.capacity,
            "write of {} bytes exceeds slot capacity {}",
            from.len(),
            self.capacity
        );
        assert!(
            from.len().is_multiple_of(PIXEL),
            "write of {} bytes is not a multiple of a {PIXEL}-byte pixel",
            from.len()
        );
        let to = self.slot(slot);
        let (words, rest) = from.as_chunks::<8>();
        let mut offset = 0usize;
        for &chunk in words {
            let word = u64::from_ne_bytes(chunk);
            // SAFETY: `to` is page-aligned (`SLOTS_AT`) and holds `self.capacity >= from.len()`
            // bytes, as checked above. `offset` advances in 8-byte steps, so each pointer is
            // aligned for `AtomicU64` and within the slot.
            let dst = unsafe { &*to.as_ptr().add(offset).cast::<AtomicU64>() };
            dst.store(word, Ordering::Relaxed);
            offset += 8;
        }
        for &chunk in rest.as_chunks::<4>().0 {
            let word = u32::from_ne_bytes(chunk);
            // SAFETY: `offset` is 8-byte aligned and 4 bytes remain within the slot, as `from.len()`
            // was checked to be a multiple of `PIXEL` (4) and `<= self.capacity`.
            let dst = unsafe { &*to.as_ptr().add(offset).cast::<AtomicU32>() };
            dst.store(word, Ordering::Relaxed);
            offset += 4;
        }
    }

    /// Copies `into.len()` bytes from `slot` into `into` through aligned relaxed atomic loads,
    /// never forming a `&[u8]` over shared memory.
    pub(super) fn read_slot(&self, slot: u64, into: &mut [u8]) {
        assert!(
            into.len() <= self.capacity,
            "read of {} bytes exceeds slot capacity {}",
            into.len(),
            self.capacity
        );
        assert!(
            into.len().is_multiple_of(PIXEL),
            "read of {} bytes is not a multiple of a {PIXEL}-byte pixel",
            into.len()
        );
        let from = self.slot(slot);
        let (words, rest) = into.as_chunks_mut::<8>();
        let mut offset = 0usize;
        for chunk in words {
            // SAFETY: `from` is page-aligned (`SLOTS_AT`) and holds `self.capacity >= into.len()`
            // bytes, as checked above. `offset` advances in 8-byte steps, so each pointer is
            // aligned for `AtomicU64` and within the slot.
            let src = unsafe { &*from.as_ptr().add(offset).cast::<AtomicU64>() };
            *chunk = src.load(Ordering::Relaxed).to_ne_bytes();
            offset += 8;
        }
        for chunk in rest.as_chunks_mut::<4>().0 {
            // SAFETY: `offset` is 8-byte aligned and 4 bytes remain within the slot, as `into.len()`
            // was checked to be a multiple of `PIXEL` (4) and `<= self.capacity`.
            let src = unsafe { &*from.as_ptr().add(offset).cast::<AtomicU32>() };
            *chunk = src.load(Ordering::Relaxed).to_ne_bytes();
            offset += 4;
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn set_capacity(&mut self, capacity: usize) {
        assert!(
            capacity >= SLOTS_AT
                && capacity.is_multiple_of(SLOTS_AT)
                && (capacity.checked_mul(SLOTS as usize))
                    .and_then(|slots| slots.checked_add(SLOTS_AT))
                    .is_some_and(|need| need <= self.len),
            "slot capacity must be a positive multiple of the page size and fit within the memory"
        );
        self.capacity = capacity;
    }
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::ptr::NonNull;
    use std::sync::atomic::Ordering;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER,
        GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION,
        MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE,
        UnmapViewOfFile, VirtualQuery,
    };

    use super::{Header, MADE, MAX_VIEW_BYTES, Memory, SLOTS, SLOTS_AT};

    /// A file mapping's handle, closed as it drops.
    pub(super) struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is open, and nothing else closes it.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The mapping's name on Windows for `name`: in the session's namespace, as UTF-16 ending in 0.
    fn wide(name: &str) -> Vec<u16> {
        format!("Local\\{name}").encode_utf16().chain([0]).collect()
    }

    impl Memory {
        /// Makes `len` bytes of memory, zeroed, named for this process, with an owner-only DACL.
        pub(in crate::view) fn create(len: usize) -> io::Result<Self> {
            assert!(
                (SLOTS_AT..=MAX_VIEW_BYTES).contains(&len),
                "a view's memory holds at least its header and at most {MAX_VIEW_BYTES} bytes"
            );
            let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("gg-view-{}-{made}", std::process::id());
            let wide = wide(&name);
            let len64 = len as u64;
            let sd = crate::private::owner_security()?;
            let attributes = sd.attributes();
            // SAFETY: `wide` is NUL-terminated and `attributes` holds a live security descriptor
            // for the duration of the call; `INVALID_HANDLE_VALUE` backs the mapping with the
            // paging file.
            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    &attributes,
                    PAGE_READWRITE,
                    (len64 >> 32) as u32,
                    len64 as u32,
                    wide.as_ptr(),
                )
            };
            // Capture errors before `sd` drops and calls `LocalFree`.
            let last_error = if handle == 0 {
                Some(io::Error::last_os_error())
            } else {
                None
            };
            // SAFETY: called right after `CreateFileMappingW`, before freeing `sd`.
            let existed = handle != 0 && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            drop(sd);
            if let Some(error) = last_error {
                return Err(error);
            }
            let handle = Handle(handle);
            if existed {
                let message = format!("the memory {name:?} is there already");
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, message));
            }
            let (base, mapped) = map(&handle, len, &name)?;
            let memory = Self {
                name,
                base,
                len,
                capacity: 0,
                _handle: handle,
            };
            if mapped < len {
                let message = format!(
                    "the mapping for {:?} is shorter than requested",
                    memory.name
                );
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            Ok(memory)
        }

        /// Opens the memory named `name`.
        ///
        /// Maps only the [`SLOTS_AT`]-byte header first, validates the declared slot capacity
        /// against [`MAX_VIEW_BYTES`], then remaps only the validated byte range so an oversized
        /// section is never mapped whole into this process.
        pub(in crate::view) fn open(name: &str) -> io::Result<Self> {
            let wide = wide(name);
            // SAFETY: the name is a string ending in 0, which outlives the call.
            let handle =
                unsafe { OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, wide.as_ptr()) };
            if handle == 0 {
                return Err(io::Error::last_os_error());
            }
            let handle = Handle(handle);
            let need = {
                let (header_base, mapped) = map(&handle, SLOTS_AT, name)?;
                let _header_view = MappedView(header_base);
                if mapped < SLOTS_AT {
                    let message = format!(
                        "the memory {name:?} size {mapped} is smaller than its {SLOTS_AT}-byte header"
                    );
                    return Err(io::Error::new(io::ErrorKind::InvalidData, message));
                }
                // SAFETY: `header_base` is page-aligned and holds at least `SLOTS_AT >=
                // size_of::<Header>()` bytes, kept mapped by `_header_view` for this block; each
                // field of `Header` is atomic.
                let header = unsafe { header_base.cast::<Header>().as_ref() };
                let capacity = header.capacity.load(Ordering::Relaxed);
                let valid = capacity >= SLOTS_AT as u64 && capacity.is_multiple_of(SLOTS_AT as u64);
                let need = valid
                    .then(|| {
                        capacity
                            .checked_mul(SLOTS)
                            .and_then(|slots| slots.checked_add(SLOTS_AT as u64))
                            .and_then(|total| usize::try_from(total).ok())
                    })
                    .flatten()
                    .filter(|&total| (SLOTS_AT..=MAX_VIEW_BYTES).contains(&total));
                let Some(need) = need else {
                    let message = format!(
                        "the memory {name:?} declares invalid slot capacity {capacity} for \
                         {SLOTS_AT}..={MAX_VIEW_BYTES}"
                    );
                    return Err(io::Error::new(io::ErrorKind::InvalidData, message));
                };
                need
            };
            let (base, mapped) = map(&handle, need, name)?;
            let memory = Self {
                name: name.to_owned(),
                base,
                len: need,
                capacity: 0,
                _handle: handle,
            };
            if mapped < need {
                let message =
                    format!("the mapping for {name:?} is shorter than its declared {need} bytes");
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            Ok(memory)
        }

        /// Nothing: the mapping goes with its last handle.
        pub(in crate::view) fn unlink(&mut self) {}
    }

    /// Unmaps a temporary view on drop.
    struct MappedView(NonNull<u8>);

    impl Drop for MappedView {
        fn drop(&mut self) {
            let view = MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.0.as_ptr().cast(),
            };
            // SAFETY: `self.0` was mapped by `MapViewOfFile` and is unmapped once here.
            unsafe { UnmapViewOfFile(view) };
        }
    }

    /// Maps `len` bytes from the start of `handle`'s mapping, and returns its address and length in
    /// whole pages.
    fn map(handle: &Handle, len: usize, name: &str) -> io::Result<(NonNull<u8>, usize)> {
        // SAFETY: the handle is an open file mapping and `len > 0` bounds the mapped view.
        let view = unsafe { MapViewOfFile(handle.0, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, len) };
        let Some(base) = NonNull::new(view.Value.cast::<u8>()) else {
            let error = io::Error::last_os_error();
            if matches!(
                error.raw_os_error(),
                Some(code)
                    if code == ERROR_ACCESS_DENIED as i32
                        || code == ERROR_INVALID_PARAMETER as i32
            ) {
                let message =
                    format!("the memory {name:?} is shorter than the {len} bytes mapped: {error}");
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            return Err(error);
        };
        // SAFETY: the struct is plain integers and pointers, for which zeros are valid.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = size_of::<MEMORY_BASIC_INFORMATION>();
        // SAFETY: `base` is the start of the view just mapped, and `info` is as large as told.
        let queried = unsafe { VirtualQuery(view.Value, &raw mut info, size) };
        if queried == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: the view was mapped above and is unmapped once.
            unsafe { UnmapViewOfFile(view) };
            return Err(error);
        }
        Ok((base, info.RegionSize))
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            let view = MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.base.as_ptr().cast(),
            };
            // SAFETY: the view was mapped as the memory was made or opened. Nothing refers to it
            // past `self`. It's unmapped once, before its handle closes.
            unsafe { UnmapViewOfFile(view) };
        }
    }

    /// A shared-memory object of arbitrary byte size, kept alive until dropped.
    #[cfg(test)]
    pub(in crate::view) struct RawShm {
        pub(in crate::view) name: String,
        _handle: Handle,
    }

    #[cfg(test)]
    pub(in crate::view) fn create_raw(len: usize) -> io::Result<RawShm> {
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("gg-view-{}-{made}", std::process::id());
        let wide = wide(&name);
        // Windows rejects a 0-byte paging-file mapping with `ERROR_INVALID_PARAMETER`, so map at
        // least 1 byte to exercise undersized mappings.
        let len64 = len.max(1) as u64;
        // SAFETY: the name is a string ending in 0, which outlives the call. The paging file backs
        // the mapping because `INVALID_HANDLE_VALUE` asks for that.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                (len64 >> 32) as u32,
                len64 as u32,
                wide.as_ptr(),
            )
        };
        if handle == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: called right after the call whose error it reads.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let handle = Handle(handle);
        if existed {
            let message = format!("the memory {name:?} is there already");
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, message));
        }
        Ok(RawShm {
            name,
            _handle: handle,
        })
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::io::{self, IoSlice, IoSliceMut};
    use std::mem::MaybeUninit;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::ptr::{self, NonNull};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use rustix::event::{EventfdFlags, PollFd, PollFlags, eventfd, poll};
    use rustix::fd::{AsFd, OwnedFd};
    use rustix::fs::{
        FallocateFlags, MemfdFlags, SealFlags, fallocate, fcntl_add_seals, fcntl_get_seals, fstat,
        ftruncate, memfd_create,
    };
    use rustix::io::{Errno, write};
    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
    use rustix::net::sockopt::socket_peercred;
    use rustix::net::{
        RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
    };
    use rustix::process::{Uid, geteuid};

    use super::{MAX_VIEW_BYTES, Memory, SLOTS_AT};

    /// Linux `sockaddr_un.sun_path` is 108 bytes including its NUL terminator.
    const MAX_SUN_PATH: usize = 107;

    /// Serves a sealed `memfd` over a private same-UID Unix socket until stopped or dropped.
    pub(super) struct FdServer {
        sock_path: PathBuf,
        stop: Arc<AtomicBool>,
        wake: Arc<OwnedFd>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl FdServer {
        fn stop(&mut self) {
            if let Some(thread) = self.thread.take() {
                self.stop.store(true, Ordering::Release);
                // Signal the eventfd so `poll` wakes even if the socket file was unlinked externally.
                let one = 1u64.to_ne_bytes();
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "best-effort eventfd wake; EAGAIN means the counter is already non-zero"
                )]
                let _ = write(&self.wake, &one);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "best-effort socket cleanup on unlink or drop"
                )]
                let _ = fs::remove_file(&self.sock_path);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "best-effort join of fd-passing thread on unlink or drop"
                )]
                let _ = thread.join();
            }
        }
    }

    impl Drop for FdServer {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn ensure_private_socket_dir(dir: &Path, euid: u32) -> io::Result<()> {
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.file_type().is_dir()
            || meta.uid() != euid
            || (meta.permissions().mode() & 0o077) != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "view socket directory {} is not a private 0700 directory owned by uid {euid}",
                    dir.display()
                ),
            ));
        }
        Ok(())
    }

    fn socket_path(file_name: &str) -> io::Result<PathBuf> {
        let euid = geteuid().as_raw();
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
            let xdg = PathBuf::from(xdg);
            if xdg.is_absolute() && xdg.is_dir() {
                let dir = xdg.join("gg-view");
                let candidate = dir.join(file_name);
                if candidate.as_os_str().as_encoded_bytes().len() <= MAX_SUN_PATH {
                    ensure_private_socket_dir(&dir, euid)?;
                    return Ok(candidate);
                }
            }
        }
        let dir = PathBuf::from(format!("/tmp/gg-view-{euid}"));
        let candidate = dir.join(file_name);
        if candidate.as_os_str().as_encoded_bytes().len() > MAX_SUN_PATH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "view socket path {} exceeds the Unix socket path limit",
                    candidate.display()
                ),
            ));
        }
        ensure_private_socket_dir(&dir, euid)?;
        Ok(candidate)
    }

    fn serve_fd(stream: &UnixStream, fd: &OwnedFd, expected_uid: Uid) {
        let Ok(cred) = socket_peercred(stream) else {
            return;
        };
        if cred.uid != expected_uid {
            return;
        }
        if stream.set_nonblocking(false).is_err()
            || stream
                .set_write_timeout(Some(Duration::from_secs(1)))
                .is_err()
        {
            return;
        }
        let byte = [b'V'];
        let iov = [IoSlice::new(&byte)];
        let fds = [fd.as_fd()];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
            return;
        }
        loop {
            match sendmsg(stream, &iov, &mut control, SendFlags::NOSIGNAL) {
                Err(Errno::INTR) => continue,
                _ => break,
            }
        }
    }

    fn start_fd_server(fd: OwnedFd) -> io::Result<(FdServer, String)> {
        let mut rand = [0u8; 8];
        getrandom::fill(&mut rand)
            .map_err(|error| io::Error::other(format!("the OS gave no random numbers: {error}")))?;
        let file_name = format!("v-{}-{}.sock", std::process::id(), gg_sha256::hex(&rand));
        let sock_path = socket_path(&file_name)?;
        let listener = UnixListener::bind(&sock_path)?;
        let cleanup_sock = |sock_path: &Path| {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best-effort cleanup of bound socket after setup failure"
            )]
            let _ = fs::remove_file(sock_path);
        };
        if let Err(error) = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)) {
            cleanup_sock(&sock_path);
            return Err(error);
        }
        if let Err(error) = listener.set_nonblocking(true) {
            cleanup_sock(&sock_path);
            return Err(error);
        }
        let wake = match eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK) {
            Ok(wake) => Arc::new(wake),
            Err(error) => {
                cleanup_sock(&sock_path);
                return Err(error.into());
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&stop);
        let wake_poll = Arc::clone(&wake);
        let expected_uid = geteuid();
        let thread = match thread::Builder::new()
            .name("gg-view-fd".to_owned())
            .spawn(move || {
                while !running.load(Ordering::Acquire) {
                    let mut fds = [
                        PollFd::new(&listener, PollFlags::IN),
                        PollFd::new(wake_poll.as_ref(), PollFlags::IN),
                    ];
                    match poll(&mut fds, None) {
                        Ok(_) => {}
                        Err(Errno::INTR) => continue,
                        Err(_) => break,
                    }
                    if running.load(Ordering::Acquire) {
                        break;
                    }
                    if !fds[0].revents().is_empty() {
                        loop {
                            if running.load(Ordering::Acquire) {
                                break;
                            }
                            match listener.accept() {
                                Ok((stream, _)) => {
                                    if running.load(Ordering::Acquire) {
                                        break;
                                    }
                                    serve_fd(&stream, &fd, expected_uid);
                                }
                                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                                    continue;
                                }
                                Err(_) => return,
                            }
                        }
                    }
                }
            }) {
            Ok(thread) => thread,
            Err(error) => {
                cleanup_sock(&sock_path);
                return Err(error);
            }
        };
        let name = format!("gg-view-fd:{}", sock_path.display());
        Ok((
            FdServer {
                sock_path,
                stop,
                wake,
                thread: Some(thread),
            },
            name,
        ))
    }

    /// Connects to a `gg-view-fd:<path>` Unix socket, verifies peer UID, and receives its fd.
    pub(in crate::view) fn fetch_fd(name: &str) -> io::Result<OwnedFd> {
        let Some(sock_path) = name.strip_prefix("gg-view-fd:") else {
            let message = format!("{name:?} isn't a sealed view memory socket");
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        };
        let stream = UnixStream::connect(sock_path)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let cred = socket_peercred(&stream)?;
        let euid = geteuid();
        if cred.uid != euid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "view socket {sock_path:?} peer uid {} does not match current uid {}",
                    cred.uid.as_raw(),
                    euid.as_raw()
                ),
            ));
        }
        let mut byte = [0u8; 1];
        let mut iov = [IoSliceMut::new(&mut byte)];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let received = loop {
            match recvmsg(&stream, &mut iov, &mut control, RecvFlags::CMSG_CLOEXEC) {
                Err(Errno::INTR) => continue,
                done => break done?,
            }
        };
        if received.bytes == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("view socket {sock_path:?} closed without sending a file descriptor"),
            ));
        }
        let mut fd: Option<OwnedFd> = None;
        for msg in control.drain() {
            if let RecvAncillaryMessage::ScmRights(rights) = msg {
                for received_fd in rights {
                    if fd.is_none() {
                        fd = Some(received_fd);
                    }
                }
            }
        }
        fd.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("view socket {sock_path:?} sent no file descriptor"),
            )
        })
    }

    /// Maps `len` bytes of the object `fd` opens, shared.
    fn map(fd: &impl AsFd, len: usize) -> Result<NonNull<u8>, Errno> {
        if len == 0 {
            return Err(Errno::INVAL);
        }
        let flags = ProtFlags::READ | ProtFlags::WRITE;
        // SAFETY: this is a new mapping, where the OS picks, of an object the descriptor opens.
        // The mapping outlives the descriptor, and is unmapped once, as the memory drops.
        let base = unsafe { mmap(ptr::null_mut(), len, flags, MapFlags::SHARED, fd, 0) }?;
        NonNull::new(base.cast::<u8>()).ok_or(Errno::INVAL)
    }

    impl Memory {
        /// Creates a sealed `memfd` of `len` bytes, backs it with `fallocate`, and serves its
        /// descriptor on a private Unix domain socket.
        pub(in crate::view) fn create(len: usize) -> io::Result<Self> {
            assert!(
                (SLOTS_AT..=MAX_VIEW_BYTES).contains(&len),
                "a view's memory holds at least its header and at most {MAX_VIEW_BYTES} bytes"
            );
            let fd = memfd_create("gg-view", MemfdFlags::ALLOW_SEALING | MemfdFlags::CLOEXEC)?;
            ftruncate(&fd, len as u64)?;
            fallocate(&fd, FallocateFlags::empty(), 0, len as u64)?;
            fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
            let base = map(&fd, len)?;
            let (server, name) = match start_fd_server(fd) {
                Ok(started) => started,
                Err(error) => {
                    // SAFETY: `base` was mapped above with `len` bytes and is unmapped once here.
                    unsafe {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "cleanup of freshly mapped memory after socket setup failure"
                        )]
                        let _ = munmap(base.as_ptr().cast(), len);
                    }
                    return Err(error);
                }
            };
            Ok(Self {
                name,
                base,
                len,
                capacity: 0,
                server: Some(server),
            })
        }

        /// Receives a sealed `memfd` from `name` (`gg-view-fd:<sock>`), verifies `F_SEAL_SHRINK`
        /// and size bounds, reserves backing pages, and maps it.
        pub(in crate::view) fn open(name: &str) -> io::Result<Self> {
            let fd = fetch_fd(name)?;
            let seals = fcntl_get_seals(&fd).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("the view's file descriptor does not support seals: {error}"),
                )
            })?;
            if !seals.contains(SealFlags::SHRINK) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the view's file descriptor is not sealed with F_SEAL_SHRINK",
                ));
            }
            let stat = fstat(&fd)?;
            let len = usize::try_from(stat.st_size).unwrap_or(0);
            if !(SLOTS_AT..=MAX_VIEW_BYTES).contains(&len) {
                let message = format!(
                    "the memory {name:?} size {len} is outside {SLOTS_AT}..={MAX_VIEW_BYTES}"
                );
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            fallocate(&fd, FallocateFlags::empty(), 0, len as u64)?;
            let base = map(&fd, len)?;
            Ok(Self {
                name: name.to_owned(),
                base,
                len,
                capacity: 0,
                server: None,
            })
        }

        /// Stops serving the socket and unlinks it, leaving existing mappings intact.
        pub(in crate::view) fn unlink(&mut self) {
            if let Some(mut server) = self.server.take() {
                server.stop();
            }
        }
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            self.unlink();
            // SAFETY: the mapping was made as the memory was made or opened. Nothing refers to it
            // past `self`. It's unmapped once.
            unsafe {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "it fails only for a range never mapped, which the mapping rules out"
                )]
                let _ = munmap(self.base.as_ptr().cast(), self.len);
            }
        }
    }

    /// A test fd server kept alive until dropped.
    #[cfg(test)]
    pub(in crate::view) struct RawShm {
        pub(in crate::view) name: String,
        _server: FdServer,
    }

    #[cfg(test)]
    pub(in crate::view) fn serve_custom_fd(fd: OwnedFd) -> io::Result<RawShm> {
        let (server, name) = start_fd_server(fd)?;
        Ok(RawShm {
            name,
            _server: server,
        })
    }

    #[cfg(test)]
    pub(in crate::view) fn create_raw(len: usize) -> io::Result<RawShm> {
        let fd = memfd_create(
            "gg-view-raw",
            MemfdFlags::ALLOW_SEALING | MemfdFlags::CLOEXEC,
        )?;
        if len > 0 {
            ftruncate(&fd, len as u64)?;
        }
        fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
        serve_custom_fd(fd)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::io;
    use std::ptr::{self, NonNull};

    use rustix::fd::AsFd;
    use rustix::fs::{Mode, fstat, ftruncate};
    use rustix::io::Errno;
    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
    use rustix::process::geteuid;
    use rustix::shm;

    use super::{MADE, MAX_VIEW_BYTES, Memory, SLOTS_AT};

    /// The object's POSIX name for `name`: `name` after a slash.
    fn path(name: &str) -> String {
        format!("/{name}")
    }

    impl Memory {
        /// Makes `len` bytes of memory, zeroed, named for this process.
        ///
        /// Once `ftruncate` sizes a POSIX shared memory object on macOS, XNU refuses subsequent
        /// `ftruncate` calls with `EINVAL`, preventing shrinking after mapping.
        pub(in crate::view) fn create(len: usize) -> io::Result<Self> {
            assert!(
                (SLOTS_AT..=MAX_VIEW_BYTES).contains(&len),
                "a view's memory holds at least its header and at most {MAX_VIEW_BYTES} bytes"
            );
            let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("gg-view-{}-{made}", std::process::id());
            let flags = shm::OFlags::CREATE | shm::OFlags::EXCL | shm::OFlags::RDWR;
            let mode = Mode::RUSR | Mode::WUSR;
            let fd = match shm::open(path(&name), flags, mode) {
                Err(Errno::EXIST) => {
                    shm::unlink(path(&name))?;
                    shm::open(path(&name), flags, mode)?
                }
                opened => opened?,
            };
            let made = ftruncate(&fd, len as u64).and_then(|()| map(&fd, len));
            let base = match made {
                Ok(base) => base,
                Err(error) => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the mapping's own error is returned; a name left behind is \
                                  replaced by a later process given this ID"
                    )]
                    let _ = shm::unlink(path(&name));
                    return Err(error.into());
                }
            };
            Ok(Self {
                name,
                base,
                len,
                capacity: 0,
                named: true,
            })
        }

        /// Opens the memory named `name`, verifying ownership and size bounds before mapping.
        pub(in crate::view) fn open(name: &str) -> io::Result<Self> {
            let fd = shm::open(path(name), shm::OFlags::RDWR, Mode::empty())?;
            let stat = fstat(&fd)?;
            let euid = geteuid().as_raw();
            if stat.st_uid != euid {
                let message = format!(
                    "the memory {name:?} is owned by uid {}, not {euid}",
                    stat.st_uid
                );
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
            }
            let len = usize::try_from(stat.st_size).unwrap_or(0);
            if !(SLOTS_AT..=MAX_VIEW_BYTES).contains(&len) {
                let message = format!(
                    "the memory {name:?} size {len} is outside {SLOTS_AT}..={MAX_VIEW_BYTES}"
                );
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            let base = map(&fd, len)?;
            Ok(Self {
                name: name.to_owned(),
                base,
                len,
                capacity: 0,
                named: false,
            })
        }

        /// Removes the memory's name, if this process made it and hasn't removed it.
        pub(in crate::view) fn unlink(&mut self) {
            if self.named {
                self.named = false;
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a name already gone needs no removing, and a drop can do no more"
                )]
                let _ = shm::unlink(path(&self.name));
            }
        }
    }

    /// Maps `len` bytes of the object `fd` opens, shared.
    fn map(fd: &impl AsFd, len: usize) -> Result<NonNull<u8>, Errno> {
        if len == 0 {
            return Err(Errno::INVAL);
        }
        let flags = ProtFlags::READ | ProtFlags::WRITE;
        // SAFETY: this is a new mapping, where the OS picks, of an object the descriptor opens.
        // The mapping outlives the descriptor, and is unmapped once, as the memory drops.
        let base = unsafe { mmap(ptr::null_mut(), len, flags, MapFlags::SHARED, fd, 0) }?;
        NonNull::new(base.cast::<u8>()).ok_or(Errno::INVAL)
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            self.unlink();
            // SAFETY: the mapping was made as the memory was made or opened. Nothing refers to it
            // past `self`. It's unmapped once.
            unsafe {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "it fails only for a range never mapped, which the mapping rules out"
                )]
                let _ = munmap(self.base.as_ptr().cast(), self.len);
            }
        }
    }

    /// A shared-memory object of arbitrary byte size, unlinked when dropped.
    #[cfg(test)]
    pub(in crate::view) struct RawShm {
        pub(in crate::view) name: String,
    }

    #[cfg(test)]
    impl Drop for RawShm {
        fn drop(&mut self) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a test object already gone needs no removing"
            )]
            let _ = shm::unlink(path(&self.name));
        }
    }

    #[cfg(test)]
    pub(in crate::view) fn create_raw(len: usize) -> io::Result<RawShm> {
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("gg-view-{}-{made}", std::process::id());
        let flags = shm::OFlags::CREATE | shm::OFlags::EXCL | shm::OFlags::RDWR;
        let mode = Mode::RUSR | Mode::WUSR;
        let fd = match shm::open(path(&name), flags, mode) {
            Err(Errno::EXIST) => {
                shm::unlink(path(&name))?;
                shm::open(path(&name), flags, mode)?
            }
            opened => opened?,
        };
        if len > 0
            && let Err(error) = ftruncate(&fd, len as u64)
        {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the truncation's own error is returned"
            )]
            let _ = shm::unlink(path(&name));
            return Err(error.into());
        }
        Ok(RawShm { name })
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod unsupported {
    use std::io;

    use super::Memory;

    impl Memory {
        /// Refuses unsealed POSIX shared memory on platforms without shrink-proof view memory.
        pub(in crate::view) fn create(_len: usize) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "shared view memory requires sealed memfd or immutable shared memory on this OS",
            ))
        }

        /// Refuses unsealed POSIX shared memory on platforms without shrink-proof view memory.
        pub(in crate::view) fn open(_name: &str) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "shared view memory requires sealed memfd or immutable shared memory on this OS",
            ))
        }

        pub(in crate::view) fn unlink(&mut self) {}
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use std::fs;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::{Memory, SLOTS_AT};

    /// Stopping an `FdServer` whose Unix socket file was externally removed wakes the `poll` loop
    /// through its `eventfd` and joins immediately without deadlocking.
    #[test]
    fn fd_server_stop_does_not_deadlock_when_socket_is_unlinked_externally() {
        let mut memory = Memory::create(SLOTS_AT * 4).expect("sealed memfd view");
        let sock = memory
            .name()
            .strip_prefix("gg-view-fd:")
            .expect("fd socket name")
            .to_owned();
        fs::remove_file(&sock).expect("external unlink of socket");

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            memory.unlink();
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(2))
            .expect("FdServer::stop must wake via eventfd and join cleanly");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::io;
    use std::sync::atomic::Ordering;

    use super::{MAX_VIEW_BYTES, Memory, SLOTS_AT, create_raw};

    /// `Memory::open` refuses a section whose declared capacity exceeds `MAX_VIEW_BYTES` (or is
    /// zero/unaligned) after mapping only the `SLOTS_AT`-byte header.
    #[test]
    fn windows_open_refuses_oversized_or_uninitialized_sections_after_header_probe() {
        let raw = create_raw(MAX_VIEW_BYTES + SLOTS_AT).expect("oversized raw section");
        let err = Memory::open(&raw.name).err().expect("refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let valid = Memory::create(SLOTS_AT * 4).expect("valid view");
        valid
            .header()
            .capacity
            .store(MAX_VIEW_BYTES as u64, Ordering::Release);
        let err = Memory::open(valid.name())
            .err()
            .expect("oversized capacity refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
