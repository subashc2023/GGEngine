//! Whole-file I/O: regular files read with a bound, and files written whole or not at all.
//!
//! Scenes, sounds, and the art, ID files and manifests that tools change in place are written here,
//! as each can be the only copy. gg-engine's `dirs` keeps these by name for the engine's own files.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Reads the first `most` bytes of the file at `path`. Regular files only, so a FIFO or device
/// such as /dev/zero can neither hang the read nor fill memory.
pub fn read_file(path: &Path, most: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read_file_into(path, most, &mut bytes)?;
    Ok(bytes)
}

/// Like [`read_file`], into `bytes`, which keep what was read though the read fails partway.
pub fn read_file_into(path: &Path, most: u64, bytes: &mut Vec<u8>) -> io::Result<()> {
    // Checked before opening, because opening a FIFO waits for a writer.
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        let not_regular = "it isn't a regular file";
        return Err(io::Error::new(io::ErrorKind::InvalidInput, not_regular));
    }
    // An error, not `fs::read`'s abort, if memory runs out.
    bytes.try_reserve_exact(metadata.len().min(most).try_into().unwrap_or(0))?;
    File::open(path)?.take(most).read_to_end(bytes)?;
    Ok(())
}

/// Writes `data` to `path` whole or not at all, except to a file with other hard links.
///
/// A crash or power loss mid-write leaves the last file whole. It writes a file beside the one
/// `path` names (through any link), flushes it and renames it over that one, keeping its
/// permissions.
///
/// On Unix, a file with other hard links is written in place instead, so every link holds the new
/// bytes. A crash mid-write can leave that file torn, in every link. On Windows, std can't read a
/// link count, so such a file is replaced and its other links keep what it held.
///
/// It refuses a read-only file on every OS, like Windows' rename would. It makes no directories,
/// and removes what it wrote on failure.
pub fn write_whole(path: &Path, data: &[u8]) -> io::Result<()> {
    let (target, metadata) = destination(path)?;
    #[cfg(unix)]
    if let Some(meta) = &metadata
        && std::os::unix::fs::MetadataExt::nlink(meta) > 1
    {
        return write_in_place(&target, data);
    }
    let permissions = metadata.map(|meta| meta.permissions());
    let (temporary, file) = create_beside(&target, open_new)?;
    let written = flush(file, data, permissions).and_then(|()| fs::rename(&temporary, &target));
    if written.is_err() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the write error is returned, and a leftover temporary file is only clutter"
        )]
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// The file a write replaces through any link. A read-only file fails on every OS.
pub fn destination(path: &Path) -> io::Result<(PathBuf, Option<fs::Metadata>)> {
    match fs::canonicalize(path) {
        Ok(target) => {
            let metadata = fs::metadata(&target)?;
            if !metadata.is_file() {
                let message = "it isn't a regular file";
                return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
            }
            if metadata.permissions().readonly() {
                let message = "it's read only";
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
            }
            Ok((target, Some(metadata)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((path.to_owned(), None)),
        Err(e) => Err(e),
    }
}

/// Writes `data` over the file at `path`, then cuts it to `data`'s length, and flushes it.
///
/// Its bytes past where a failed write stopped are what it held.
#[cfg(unix)]
fn write_in_place(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = File::options().write(true).open(path)?;
    file.write_all(data)?;
    file.set_len(data.len() as u64)?;
    file.sync_all()
}

/// A new file beside `target`, made by `open`.
///
/// `open` must fail with `AlreadyExists` if the name is taken. The name is `target`'s plus process
/// ID, count and `.new`, so no existing file is emptied or replaced, even a user's.
pub fn create_beside(
    target: &Path,
    open: impl Fn(&Path) -> io::Result<File>,
) -> io::Result<(PathBuf, File)> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    loop {
        let mut name = target.as_os_str().to_owned();
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        name.push(format!(".{}-{count}.new", std::process::id()));
        let name = PathBuf::from(name);
        match open(&name) {
            Ok(file) => return Ok((name, file)),
            // Left by a crashed run whose process had this ID.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// Opens a file for writing at `path`, which fails if one is there already.
pub fn open_new(path: &Path) -> io::Result<File> {
    File::options().write(true).create_new(true).open(path)
}

/// Writes `data` to `file`, gives it `permissions` if any, and waits until the disk has it.
pub fn flush(mut file: File, data: &[u8], permissions: Option<fs::Permissions>) -> io::Result<()> {
    file.write_all(data)?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    file.sync_all()
}
