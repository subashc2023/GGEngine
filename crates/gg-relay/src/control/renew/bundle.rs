//! Keep each renewal exclusive until the private bundle's rename reaches disk.

use std::fs::{self, File, Metadata};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, fchown};
use std::path::{Path, PathBuf};

use gg_core::files::{create_beside, read_file};

use super::super::{invalid, pem::LIMIT};

struct LockedDirectory(File);

impl Drop for LockedDirectory {
    fn drop(&mut self) {
        // A concurrent fork can keep the open file description alive until exec.
        // Release the lock now so the next job can start immediately.
        drop(self.0.unlock());
    }
}

pub(super) struct Bundle {
    // Lock the directory because a successful renewal replaces the file's inode.
    directory: LockedDirectory,
    path: PathBuf,
    original: Metadata,
    bytes: Vec<u8>,
}

impl Bundle {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let directory = File::open(path.with_file_name("."))?;
        directory
            .try_lock()
            .map_err(|error| invalid(format!("locking the bundle directory: {error}")))?;
        let directory = LockedDirectory(directory);
        let original = fs::symlink_metadata(path)?;
        if !original.is_file() || original.nlink() != 1 {
            return Err(invalid("expected a regular bundle without links"));
        }
        if !matches!(original.mode() & 0o7777, 0o600 | 0o640) {
            return Err(invalid("the private bundle needs mode 0600 or 0640"));
        }
        if original.uid() != directory.0.metadata()?.uid() {
            return Err(invalid("the directory and bundle need the same owner"));
        }
        check_directory(&directory, path)?;
        let bytes = read_file(path, LIMIT + 1)?;
        if bytes.len() as u64 > LIMIT {
            return Err(invalid("TLS bundle exceeds 1 MiB"));
        }
        Ok(Self {
            directory,
            path: path.to_owned(),
            original,
            bytes,
        })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(super) fn publish(&self, replacement: &[u8]) -> io::Result<()> {
        if replacement.len() as u64 > LIMIT {
            return Err(invalid("TLS bundle exceeds 1 MiB"));
        }
        check_directory(&self.directory, &self.path)?;
        let (temporary, mut file) = create_beside(&self.path, |path| {
            File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
        })?;
        let written = (|| {
            let owner = file.metadata()?;
            let old = &self.original;
            if owner.uid() != old.uid() {
                return Err(invalid("run renewal as the bundle directory's owner"));
            }
            file.write_all(replacement)?;
            if owner.gid() != old.gid() {
                fchown(&file, None, Some(old.gid()))?;
            }
            file.set_permissions(old.permissions())?;
            file.sync_all()?;

            // A manual rotation may have intervened while the issuer ran.
            check_directory(&self.directory, &self.path)?;
            let live = fs::symlink_metadata(&self.path)?;
            if live.dev() != old.dev()
                || live.ino() != old.ino()
                || live.nlink() != 1
                || live.mode() != old.mode()
                || live.uid() != old.uid()
                || live.gid() != old.gid()
                || read_file(&self.path, LIMIT + 1)? != self.bytes
            {
                return Err(invalid("bundle changed during renewal"));
            }
            fs::rename(&temporary, &self.path)
        })();
        if let Err(error) = written {
            fs::remove_file(&temporary).map_err(|cleanup| {
                io::Error::other(format!(
                    "{error}. Couldn't remove {}: {cleanup}",
                    temporary.display()
                ))
            })?;
            return Err(error);
        }
        self.directory.0.sync_all().map_err(|error| {
            io::Error::other(format!(
                "bundle published but directory sync failed: {error}"
            ))
        })
    }
}

fn check_directory(directory: &LockedDirectory, path: &Path) -> io::Result<()> {
    let locked = directory.0.metadata()?;
    let live = fs::metadata(path.with_file_name("."))?;
    if live.dev() != locked.dev() || live.ino() != locked.ino() {
        return Err(invalid("bundle directory changed during renewal"));
    }
    if live.mode() & 0o022 != 0 {
        return Err(invalid("only the owner may write the bundle directory"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    use super::*;

    fn private_bundle() -> PathBuf {
        let id = u64::from_ne_bytes(crate::random().unwrap()[..8].try_into().unwrap());
        let dir = std::env::temp_dir().join(format!("gg-renew-{id}"));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let path = dir.join("host.pem");
        fs::write(&path, b"initial").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        path
    }

    #[test]
    fn renewal_preserves_access_and_replaces_the_whole_bundle_under_lock() {
        let path = private_bundle();
        let mut reader = File::open(&path).unwrap();
        let before = reader.metadata().unwrap();
        let bundle = Bundle::open(&path).unwrap();
        assert!(Bundle::open(&path).is_err());
        bundle.publish(b"renewed").unwrap();
        assert!(Bundle::open(&path).is_err());
        // Model a concurrent spawn between fork and exec.
        let _inherited = bundle.directory.0.try_clone().unwrap();
        drop(bundle);
        let mut old = Vec::new();
        reader.read_to_end(&mut old).unwrap();
        assert_eq!(old, b"initial");
        assert_eq!(Bundle::open(&path).unwrap().bytes(), b"renewed");
        let after = fs::metadata(&path).unwrap();
        assert_eq!(before.uid(), after.uid());
        assert_eq!(before.gid(), after.gid());
        assert_eq!(before.mode(), after.mode());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn renewal_rejects_links_public_access_and_concurrent_edits() {
        let path = private_bundle();
        let dir = path.parent().unwrap();
        let other = dir.join("link");
        symlink(&path, &other).unwrap();
        assert!(Bundle::open(&other).is_err());
        fs::remove_file(&other).unwrap();
        fs::hard_link(&path, &other).unwrap();
        assert!(Bundle::open(&path).is_err());
        fs::remove_file(&other).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Bundle::open(&path).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let bundle = Bundle::open(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(bundle.publish(b"renewed").is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&path, b"manual").unwrap();
        assert!(bundle.publish(b"renewed").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"manual");
        fs::write(&other, b"initial").unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&other, &path).unwrap();
        assert!(bundle.publish(b"renewed").is_err());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        drop(bundle);
        fs::set_permissions(dir, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(Bundle::open(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
