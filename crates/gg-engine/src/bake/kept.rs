//! What bakes keep of each model file in a folder, so that a bake draws only the files that changed.
//!
//! An entry is a file named by the SHA-256 of all that it's made from ([`Kept::key`]), and holds the
//! SHA-256 of its data, then the data, compressed by zstd.
//!
//! - Many bakes use the folder at once. An entry is written beside its name, then renamed.
//! - An entry that doesn't read, or whose data isn't what was written, is a miss.
//! - A hit dates its entry anew. A bake that added entries drops the longest unused past [`MOST`].
//! - The GPU and its driver aren't in a key, so a driver's fix shows once the folder is deleted.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use gg_sha256::sha256;

use super::Cell;
use crate::files::create_beside;

/// The most bytes the folder's entries take after a bake: about 200 characters' walks.
const MOST: u64 = 512 << 20;

/// The zstd level of entries: its fastest, as an entry is written once an edit.
const LEVEL: i32 = 1;

/// The length of a SHA-256 in hex, which starts an entry.
const DIGEST: usize = 64;

/// A folder of what bakes made.
pub(super) struct Kept {
    dir: PathBuf,
    /// What makes the entries: the running executable, by its SHA-256.
    maker: String,
}

impl Kept {
    /// The folder at `dir`, for this executable's bakes. `None` if its file can't be read.
    pub(super) fn open(dir: &Path) -> Option<Self> {
        let _zone = gg_core::zone!();
        let bytes = std::env::current_exe().and_then(fs::read);
        let bytes = bytes.inspect_err(|error| {
            tracing::debug!(%error, "Bakes keep nothing, as the baker can't read its executable");
        });
        Some(Self::of(dir, sha256(&bytes.ok()?)))
    }

    fn of(dir: &Path, maker: String) -> Self {
        Self {
            dir: dir.to_path_buf(),
            maker,
        }
    }

    /// The key of what's made from `from`, by this executable.
    pub(super) fn key(&self, from: &str) -> String {
        sha256(format!("{}\n{from}", self.maker).as_bytes())
    }

    /// The data kept under `key`.
    pub(super) fn get(&self, key: &str) -> Option<Vec<u8>> {
        let path = self.dir.join(key);
        let entry = fs::read(&path).ok()?;
        let (digest, packed) = entry.split_at_checked(DIGEST)?;
        if sha256(packed).as_bytes() != digest {
            return None;
        }
        let data = zstd::stream::decode_all(packed).ok()?;
        let dated = File::options().append(true).open(&path);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "an entry that keeps its old date is only dropped sooner"
        )]
        let _ = dated.and_then(|file| file.set_modified(SystemTime::now()));
        Some(data)
    }

    /// Keeps `data` under `key`. Logs at the debug level if it can't.
    pub(super) fn put(&self, key: &str, data: &[u8]) {
        let written = (|| -> io::Result<()> {
            let packed = zstd::bulk::compress(data, LEVEL)?;
            fs::create_dir_all(&self.dir)?;
            let path = self.dir.join(key);
            let new = |path: &Path| File::options().write(true).create_new(true).open(path);
            // Not flushed to the disk, since a torn entry is a miss.
            let (temporary, mut file) = create_beside(&path, new)?;
            let written =
                (file.write_all(sha256(&packed).as_bytes())).and_then(|()| file.write_all(&packed));
            drop(file);
            let written = written.and_then(|()| fs::rename(&temporary, &path));
            if written.is_err() {
                fs::remove_file(&temporary)?;
            }
            written
        })();
        if let Err(error) = written {
            tracing::debug!(dir = %self.dir.display(), %error, "A baked model can't be kept");
        }
    }

    /// Drops the entries longest unused until those left take [`MOST`] bytes or fewer.
    pub(super) fn tidy(&self) {
        self.tidy_to(MOST);
    }

    fn tidy_to(&self, most: u64) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut entries: Vec<(SystemTime, u64, PathBuf)> = (entries.flatten())
            .filter_map(|entry| {
                let data = entry.metadata().ok().filter(fs::Metadata::is_file)?;
                Some((data.modified().ok()?, data.len(), entry.path()))
            })
            .collect();
        let mut held: u64 = entries.iter().map(|(_, bytes, _)| bytes).sum();
        entries.sort();
        for (_, bytes, path) in entries {
            if held <= most {
                break;
            }
            if fs::remove_file(path).is_ok() {
                held -= bytes;
            }
        }
    }
}

/// `cells` as bytes: how many, then each one's place, size and maps.
pub(super) fn pack(cells: &[Cell]) -> Vec<u8> {
    let mut data = (cells.len() as u32).to_le_bytes().to_vec();
    for cell in cells {
        for at in cell.at {
            data.extend(at.to_le_bytes());
        }
        data.extend((cell.width as u32).to_le_bytes());
        data.extend(((cell.colors.len() / 4 / cell.width.max(1)) as u32).to_le_bytes());
        let more = [&cell.shadows, &cell.glows, &cell.tints];
        data.extend(more.map(|map| u8::from(map.is_some())));
        for map in [&cell.colors, &cell.normals, &cell.surfaces] {
            data.extend(map);
        }
        for map in more.into_iter().flatten() {
            data.extend(map);
        }
    }
    data
}

/// The cells that [`pack`] made `data` of, or `None` if it didn't.
pub(super) fn unpack(data: &[u8]) -> Option<Vec<Cell>> {
    let mut left = data;
    let word = |left: &mut &[u8]| left.split_off(..4)?.try_into().ok().map(u32::from_le_bytes);
    let count = word(&mut left)?;
    let mut cells = Vec::new();
    for _ in 0..count {
        let at = [
            word(&mut left)?.cast_signed(),
            word(&mut left)?.cast_signed(),
        ];
        let size = [word(&mut left)?, word(&mut left)?];
        let bytes = (size[0] as usize)
            .checked_mul(size[1] as usize)?
            .checked_mul(4)?;
        let has = left.split_off(..3)?;
        let mut map = || left.split_off(..bytes).map(<[u8]>::to_vec);
        cells.push(Cell {
            at,
            width: size[0] as usize,
            colors: map()?,
            normals: map()?,
            surfaces: map()?,
            shadows: if has[0] > 0 { Some(map()?) } else { None },
            glows: if has[1] > 0 { Some(map()?) } else { None },
            tints: if has[2] > 0 { Some(map()?) } else { None },
            heights: None,
            covered: Vec::new(),
        });
    }
    left.is_empty().then_some(cells)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// A folder of the test's own.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gg_kept_{name}_{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("removed");
        }
        dir
    }

    /// An entry is its executable's own, and one that isn't as it was written is a miss.
    #[test]
    fn an_entry_reads_for_its_maker_until_damaged() {
        let dir = folder("damaged");
        let kept = Kept::of(&dir, "one".into());
        let key = kept.key("a model");
        assert_eq!(kept.get(&key), None);
        kept.put(&key, b"its cells");
        assert_eq!(kept.get(&key).as_deref(), Some(&b"its cells"[..]));
        assert_ne!(Kept::of(&dir, "another".into()).key("a model"), key);
        assert_ne!(kept.key("another model"), key);

        let path = dir.join(&key);
        let whole = fs::read(&path).expect("reads");
        let mut turned = whole.clone();
        *turned.last_mut().expect("bytes") ^= 1;
        for damaged in [&whole[..whole.len() - 1], &whole[..10], &[], &turned] {
            fs::write(&path, damaged).expect("written");
            assert_eq!(kept.get(&key), None);
        }
        kept.put(&key, b"again");
        assert_eq!(kept.get(&key).as_deref(), Some(&b"again"[..]));
        assert_eq!(fs::read_dir(&dir).expect("lists").count(), 1);
        fs::remove_dir_all(&dir).expect("removed");
    }

    /// Past its most bytes, the folder drops what was used longest ago.
    #[test]
    fn a_full_folder_drops_the_longest_unused() {
        let dir = folder("full");
        let kept = Kept::of(&dir, "one".into());
        for (hours, key) in [(3, "a"), (2, "b"), (1, "c")] {
            kept.put(key, &[0; 9]);
            let then = SystemTime::now() - Duration::from_secs(hours * 3600);
            let file = File::options().append(true).open(dir.join(key));
            file.and_then(|file| file.set_modified(then))
                .expect("dated");
        }
        let bytes = fs::metadata(dir.join("a")).expect("there").len();
        assert!(kept.get("a").is_some(), "dated anew");
        kept.tidy_to(2 * bytes);
        let held = ["a", "b", "c"].map(|key| dir.join(key).exists());
        assert_eq!(held, [true, false, true]);
        fs::remove_dir_all(&dir).expect("removed");
    }

    #[test]
    fn cells_unpack_as_they_were() {
        let mut cell = Cell::new([2, 3]);
        cell.at = [-4, 5];
        cell.colors[7] = 9;
        cell.glows = Some(vec![7; 24]);
        let cells = [cell, Cell::new([1, 1])];
        let data = pack(&cells);
        let again = unpack(&data).expect("unpacks");
        assert_eq!(pack(&again), data);
        assert_eq!((again[0].at, again[0].width), ([-4, 5], 2));
        assert_eq!(again[0].glows, cells[0].glows);
        assert!(unpack(&data[1..]).is_none() && unpack(&data[..data.len() - 1]).is_none());
    }
}
