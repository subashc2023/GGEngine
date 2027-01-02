//! A relay keeps its CRL history in a private directory across restarts.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use gg_core::files::{read_file, write_whole};
use gg_sha256::digest;

use super::{History, Version, invalid};

// Version 1 stores records in issuer order, then SHA-256 of the header and records.
// The checksum detects damage. The operator protects the directory against replacement.
const HEADER: &[u8] = b"GGCRL\0\0\x01";
const RECORD: usize = 32 + 20 + 8 + 32;
const MOST: usize = 4096;
const MAX_BYTES: usize = HEADER.len() + MOST * RECORD + 32;

pub(super) struct Store {
    // Lock a stable file because each save replaces the state file.
    lock: File,
    state: PathBuf,
    // Only the reload thread checks or changes this, including across trust replacements.
    save_failed: AtomicBool,
}

impl Drop for Store {
    fn drop(&mut self) {
        // A child between fork and exec can still hold a copy of the descriptor.
        // Release the lock when the last trust configuration lets the store go.
        drop(self.lock.unlock());
    }
}

impl Store {
    pub(super) fn open(dir: &Path) -> io::Result<(Self, History)> {
        let path = dir.join("crl.lock");
        regular(&path)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)?;
        lock.try_lock()
            .map_err(|error| invalid(format!("locking {}: {error}", path.display())))?;
        let store = Self {
            lock,
            state: dir.join("crl.state"),
            save_failed: AtomicBool::new(false),
        };
        let history = if store.exists()? {
            let history = store.read()?;
            // The first run could have stopped between the rename and the marker.
            store.mark_initialized()?;
            history
        } else {
            History::new()
        };
        Ok((store, history))
    }

    /// Check what a restart would read without repairing the marker or replacing the history.
    pub(super) fn check(&self, expected: &History) -> io::Result<()> {
        let lock = regular(&self.state.with_file_name("crl.lock"))?
            .ok_or_else(|| invalid("missing crl.lock"))?;
        let held = self.lock.metadata()?;
        if held.len() != 1 || lock.len() != 1 {
            return Err(invalid("invalid crl.lock marker"));
        }
        if lock.permissions().readonly() {
            return Err(invalid("read-only crl.lock"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (held.dev(), held.ino()) != (lock.dev(), lock.ino()) {
                return Err(invalid("crl.lock was replaced"));
            }
            let dir = self.state.with_file_name(".");
            if fs::metadata(dir)?.permissions().readonly() {
                return Err(invalid("read-only CRL state directory"));
            }
        }
        let state = regular(&self.state)?.ok_or_else(|| invalid("missing crl.state"))?;
        if state.permissions().readonly() {
            return Err(invalid("read-only crl.state"));
        }
        if &self.read()? != expected {
            return Err(invalid("crl.state differs from the relay's CRL history"));
        }
        if self.save_failed.load(Ordering::Relaxed) {
            return Err(invalid("the last CRL history write or sync failed"));
        }
        Ok(())
    }

    fn read(&self) -> io::Result<History> {
        decode(&read_file(&self.state, MAX_BYTES as u64 + 1)?)
    }

    pub(super) fn save(&self, history: &History) -> io::Result<()> {
        // Restoring an older file that matches memory cannot demonstrate that saves work.
        self.save_failed.store(true, Ordering::Relaxed);
        if !(1..=MOST).contains(&history.len()) {
            return Err(invalid(format!("CRL history needs 1 to {MOST} issuers")));
        }
        let first = !self.exists()?;
        let mut bytes = HEADER.to_vec();
        for (issuer, version) in history {
            bytes.extend_from_slice(issuer);
            bytes.extend_from_slice(&version.number);
            bytes.extend_from_slice(&version.issued.to_be_bytes());
            bytes.extend_from_slice(&version.content);
        }
        bytes.extend_from_slice(&digest(&bytes));
        write_whole(&self.state, &bytes)?;
        if first {
            self.mark_initialized()?;
        }
        // The rename already committed the new history. Report a durability failure
        // without allowing the relay to keep accepting lower numbers.
        #[cfg(unix)]
        if let Some(dir) = self.state.parent()
            && let Err(error) = File::open(dir).and_then(|file| file.sync_all())
        {
            tracing::warn!(
                code = crate::codes::RELAY_CRL_STATE.as_str(),
                status = "unhealthy",
                operation = "sync",
                path = %dir.display(),
                %error,
                "Could not sync the CRL state directory"
            );
            return Ok(());
        }
        self.save_failed.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn exists(&self) -> io::Result<bool> {
        let exists = regular(&self.state)?.is_some();
        match self.lock.metadata()?.len() {
            1 if !exists => Err(invalid("missing crl.state in an initialized directory")),
            0 | 1 => Ok(exists),
            _ => Err(invalid("invalid crl.lock")),
        }
    }

    // Leave the lock empty if validation failed before the first save.
    fn mark_initialized(&self) -> io::Result<()> {
        if self.lock.metadata()?.len() == 0 {
            self.lock.set_len(1)?;
            self.lock.sync_all()?;
        }
        Ok(())
    }
}

/// Refuse links before write_whole can follow one or update a shared inode in place.
fn regular(path: &Path) -> io::Result<Option<fs::Metadata>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() {
        return Err(invalid(format!("expected a file at {}", path.display())));
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&metadata) != 1 {
        return Err(invalid(format!("hard link at {}", path.display())));
    }
    Ok(Some(metadata))
}

fn decode(bytes: &[u8]) -> io::Result<History> {
    let corrupt = || invalid("invalid or damaged crl.state");
    let (data, checksum) = bytes.split_last_chunk::<32>().ok_or_else(corrupt)?;
    let body = data.strip_prefix(HEADER).ok_or_else(corrupt)?;
    let (records, tail) = body.as_chunks::<RECORD>();
    if !(1..=MOST).contains(&records.len()) || !tail.is_empty() || digest(data) != *checksum {
        return Err(corrupt());
    }
    let mut history = History::new();
    for record in records {
        let issuer = record[..32].try_into().unwrap();
        if history
            .last_key_value()
            .is_some_and(|(key, _)| key >= &issuer)
        {
            return Err(corrupt());
        }
        let version = Version {
            number: record[32..52].try_into().unwrap(),
            issued: i64::from_be_bytes(record[52..60].try_into().unwrap()),
            content: record[60..].try_into().unwrap(),
        };
        history.insert(issuer, version);
    }
    Ok(history)
}

#[cfg(unix)]
#[test]
fn an_inherited_descriptor_cannot_hold_the_lock_after_the_store_closes() {
    let id = u64::from_ne_bytes(crate::random().unwrap()[..8].try_into().unwrap());
    let dir = std::env::temp_dir().join(format!("gg-crl-{id}"));
    fs::create_dir(&dir).unwrap();
    let (store, _) = Store::open(&dir).unwrap();
    let inherited = store.lock.try_clone().unwrap();
    assert!(Store::open(&dir).is_err());
    drop(store);
    let (next, _) = Store::open(&dir).unwrap();
    drop(inherited);
    assert!(Store::open(&dir).is_err());
    drop(next);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn checks_detect_damage_and_an_older_valid_history_without_repairing_either() {
    let id = u64::from_ne_bytes(crate::random().unwrap()[..8].try_into().unwrap());
    let dir = std::env::temp_dir().join(format!("gg-crl-{id}"));
    fs::create_dir(&dir).unwrap();
    let (store, mut history) = Store::open(&dir).unwrap();
    let version = Version {
        number: [1; 20],
        issued: 1,
        content: [2; 32],
    };
    history.insert([3; 32], version);
    store.save(&history).unwrap();
    let old = fs::read(&store.state).unwrap();
    history.insert([4; 32], version);
    store.save(&history).unwrap();
    let current = fs::read(&store.state).unwrap();
    store.check(&history).unwrap();
    for bad in [old, vec![0]] {
        fs::write(&store.state, &bad).unwrap();
        assert!(store.check(&history).is_err());
        assert_eq!(fs::read(&store.state).unwrap(), bad);
    }
    fs::remove_file(&store.state).unwrap();
    assert!(store.check(&history).is_err());
    fs::write(&store.state, current).unwrap();
    store.check(&history).unwrap();
    let permissions = fs::metadata(&store.state).unwrap().permissions();
    let mut locked = permissions.clone();
    locked.set_readonly(true);
    fs::set_permissions(&store.state, locked).unwrap();
    assert!(store.check(&history).is_err());
    assert!(store.save(&history).is_err());
    fs::set_permissions(&store.state, permissions).unwrap();
    assert!(store.check(&history).is_err());
    store.save(&history).unwrap();
    store.check(&history).unwrap();
    store.lock.set_len(0).unwrap();
    assert!(store.check(&history).is_err());
    assert_eq!(store.lock.metadata().unwrap().len(), 0);
    #[cfg(unix)]
    {
        store.lock.set_len(1).unwrap();
        let lock = dir.join("crl.lock");
        fs::remove_file(&lock).unwrap();
        fs::write(lock, [0]).unwrap();
        assert!(store.check(&history).is_err());
    }
    drop(store);
    fs::remove_dir_all(dir).unwrap();
}
