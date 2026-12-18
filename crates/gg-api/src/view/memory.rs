//! Cross-process shared memory backing a view's header and triple-buffered pixel slots.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::{Header, PIXEL, SLOTS, SLOTS_AT};

#[cfg(all(test, not(windows)))]
pub(super) use posix::create_raw;
#[cfg(all(test, windows))]
pub(super) use windows::create_raw;

/// The memories this process has made. The count numbers their names.
static MADE: AtomicU32 = AtomicU32::new(0);

/// Memory shared with another process, mapped into this one, by its name.
///
/// Except on Windows, a process can shrink the POSIX object once it's mapped. Any of the user's own
/// processes can. A read or write past the new end then faults with `SIGBUS`, which ends this
/// process. That is a crash, not a read of anything else, as DEFECTS.md says. On Windows the
/// mapping keeps its size.
pub(super) struct Memory {
    name: String,
    base: NonNull<u8>,
    len: usize,
    /// The bytes of each slot, as this end checked them. 0 until then.
    capacity: usize,
    /// The mapping, open while it's mapped. `Memory`'s drop unmaps it before its fields drop.
    #[cfg(windows)]
    _handle: windows::Handle,
    /// Whether this process made it and its name hasn't been removed.
    #[cfg(not(windows))]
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
    use std::ptr::{self, NonNull};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION,
        MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE,
        UnmapViewOfFile, VirtualQuery,
    };

    use super::{MADE, Memory, SLOTS_AT};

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
        /// Makes `len` bytes of memory, zeroed, named for this process.
        pub(in crate::view) fn create(len: usize) -> io::Result<Self> {
            assert!(len >= SLOTS_AT, "a view's memory holds at least its header");
            let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("gg-view-{}-{made}", std::process::id());
            let wide = wide(&name);
            let len64 = len as u64;
            // SAFETY: the name is a string ending in 0, which outlives the call. The paging file
            // backs the mapping, because `INVALID_HANDLE_VALUE` asks for that.
            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    ptr::null(),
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
            let (base, mapped) = map(&handle)?;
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
        pub(in crate::view) fn open(name: &str) -> io::Result<Self> {
            let wide = wide(name);
            // SAFETY: the name is a string ending in 0, which outlives the call.
            let handle =
                unsafe { OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, wide.as_ptr()) };
            if handle == 0 {
                return Err(io::Error::last_os_error());
            }
            let handle = Handle(handle);
            let (base, len) = map(&handle)?;
            let memory = Self {
                name: name.to_owned(),
                base,
                len,
                capacity: 0,
                _handle: handle,
            };
            if memory.len < SLOTS_AT {
                let message = format!("the memory {name:?} isn't laid out as a view's");
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            Ok(memory)
        }

        /// Nothing: the mapping goes with its last handle.
        pub(in crate::view) fn unlink(&mut self) {}
    }

    /// Maps all of `handle`'s mapping, and returns its address and its length in whole pages.
    fn map(handle: &Handle) -> io::Result<(NonNull<u8>, usize)> {
        // SAFETY: the handle is an open file mapping. A length of 0 maps all of it.
        let view = unsafe { MapViewOfFile(handle.0, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0) };
        let Some(base) = NonNull::new(view.Value.cast::<u8>()) else {
            return Err(io::Error::last_os_error());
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
                ptr::null(),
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

#[cfg(not(windows))]
mod posix {
    use std::io;
    use std::ptr::{self, NonNull};

    use rustix::fd::AsFd;
    use rustix::fs::{Mode, fstat, ftruncate};
    use rustix::io::Errno;
    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
    use rustix::shm;

    use super::{MADE, Memory, SLOTS_AT};

    /// The object's POSIX name for `name`: `name` after a slash.
    fn path(name: &str) -> String {
        format!("/{name}")
    }

    impl Memory {
        /// Makes `len` bytes of memory, zeroed, named for this process.
        ///
        /// It replaces an object of that name left by another process. That process had this
        /// process's ID and has ended.
        pub(in crate::view) fn create(len: usize) -> io::Result<Self> {
            assert!(len >= SLOTS_AT, "a view's memory holds at least its header");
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
            let made = ftruncate(&fd, len as u64)
                .and_then(|()| reserve(&fd, len))
                .and_then(|()| map(&fd, len));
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

        /// Opens the memory named `name`.
        pub(in crate::view) fn open(name: &str) -> io::Result<Self> {
            let fd = shm::open(path(name), shm::OFlags::RDWR, Mode::empty())?;
            let len = usize::try_from(fstat(&fd)?.st_size).unwrap_or(0);
            if len < SLOTS_AT {
                let message = format!("the memory {name:?} isn't laid out as a view's");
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

    /// Reserves the `len` bytes of the object `fd` opens.
    ///
    /// Otherwise Linux's `/dev/shm` backs the bytes only as they're first written. Once `/dev/shm`
    /// is full, that first write fails with `SIGBUS`.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn reserve(fd: &impl AsFd, len: usize) -> Result<(), Errno> {
        rustix::fs::fallocate(fd, rustix::fs::FallocateFlags::empty(), 0, len as u64)
    }

    /// Does nothing outside Linux. The reservation is for Linux's `/dev/shm`.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn reserve(_: &impl AsFd, _: usize) -> Result<(), Errno> {
        Ok(())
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
