//! A relay keeps its CRL history in a private directory across restarts.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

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
        };
        let history = if store.exists()? {
            let history = decode(&read_file(&store.state, MAX_BYTES as u64 + 1)?)?;
            // The first run could have stopped between the rename and the marker.
            store.mark_initialized()?;
            history
        } else {
            History::new()
        };
        Ok((store, history))
    }

    pub(super) fn save(&self, history: &History) -> io::Result<()> {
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
                code = crate::codes::RELAY_TRUST.as_str(),
                path = %dir.display(),
                %error,
                "Could not sync the CRL state directory"
            );
        }
        Ok(())
    }

    fn exists(&self) -> io::Result<bool> {
        let exists = regular(&self.state)?;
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
fn regular(path: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() {
        return Err(invalid(format!("expected a file at {}", path.display())));
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&metadata) != 1 {
        return Err(invalid(format!("hard link at {}", path.display())));
    }
    Ok(true)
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
