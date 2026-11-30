//! `gg fetch`: fetches the files of a project's `fetch.ron` (gg-api's `Fetch`) with curl.
//!
//! Each file is checked against its SHA-256 before it takes its place. Each asset under the asset
//! root gets an ID file with the list's ID, so every checkout has the ID its scenes name. An asset
//! the list gives no ID gets a fresh one.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use gg_api::asset::{AssetId, AssetKind, Meta};
use gg_api::{Failure, Fetch, Project};
use serde_json::json;

use crate::Scope;

/// Prints a JSON line per file, then one for the list.
///
/// A file's line has `fetched` with its bytes, or `kept`. It has `id` if an ID file was written.
///
/// Fails like `Fetch::read`, `Project::read` and [`fetch_with`] do.
pub(crate) fn fetch(scope: &Scope) -> Result<(), Failure> {
    let dir = scope.dir();
    let project = Project::read(dir)?;
    let list = Fetch::read(dir)?;
    let root = project.assets_dir(dir);
    let record = crate::build::target_dir(Some(dir))?
        .join("gg")
        .join("fetched.json");
    let mut checked = Checked::read(&record);
    let fetched = fetch_with(&list, dir, &root, &mut checked, curl, crate::print);
    // Records what it hashed even if a download failed, so the next run doesn't hash it again.
    checked.write(&record);
    let (fetched, kept) = fetched?;
    let path = dir.join(Fetch::FILE);
    crate::print(&json!({"fetch": path, "fetched": fetched, "kept": kept}).to_string());
    Ok(())
}

/// Fetches into `dir` the files of `list` that aren't there with the list's SHA-256.
///
/// Each file comes through `<name>.part`, by `download` (a URL to a file). A file whose size and
/// modification time `checked` holds isn't hashed again. Each file hashed or fetched joins
/// `checked`.
///
/// Each asset (texture, model, font, prefab or UI) under `root` gets an ID file. The ID file gets
/// the list's ID unless it already holds that ID. Without a list's ID, an asset without an ID file
/// gets a fresh one.
///
/// Hands `print` a JSON line per file. Returns the counts fetched and kept.
///
/// Fails with `gg.fetch` for:
/// - a file that can't be read or written, or a download that fails;
/// - a download whose SHA-256 isn't the list's. The download is removed, and earlier files are
///   kept.
fn fetch_with(
    list: &Fetch,
    dir: &Path,
    root: &Path,
    checked: &mut Checked,
    download: impl Fn(&str, &Path) -> Result<(), Failure>,
    print: impl Fn(&str),
) -> Result<(usize, usize), Failure> {
    let failed = |message: String| Failure::new("gg.fetch", message);
    let (mut fetched, mut kept) = (0, 0);
    for file in list.files() {
        let at = file.at(dir);
        let have = checked.sha256(&at).is_some_and(|had| had == file.sha256);
        let mut line = if have {
            kept += 1;
            json!({"kept": file.path})
        } else {
            let part = at.with_added_extension("part");
            let parent = at.parent().unwrap_or(dir);
            fs::create_dir_all(parent).map_err(|error| {
                failed(format!(
                    "can't make the folder {}: {error}",
                    parent.display()
                ))
            })?;
            download(&file.url, &part)?;
            let data = fs::read(&part)
                .map_err(|error| failed(format!("can't read {}: {error}", part.display())))?;
            let got = sha256(&data);
            if got != file.sha256 {
                let _ = fs::remove_file(&part);
                return Err(failed(format!(
                    "{} came with the SHA-256 {got}, not the list's {}: the list's `from` \
                     names a folder pinned to what it holds, as a repository's at a commit, so \
                     what's there changed, or the download was cut short",
                    file.url, file.sha256
                )));
            }
            fs::rename(&part, &at).map_err(|error| {
                failed(format!("can't put {} in its place: {error}", at.display()))
            })?;
            checked.hashed(&at, got);
            fetched += 1;
            json!({"fetched": file.path, "bytes": data.len()})
        };
        let meta = Meta::path(&at);
        let id = match file.id {
            Some(given) => {
                (Meta::read(&meta).ok().map(|meta| meta.id) != Some(given)).then_some(given)
            }
            None => (!meta.exists()).then(AssetId::draw),
        };
        if let Some(id) = id.filter(|_| at.starts_with(root) && AssetKind::of(&at).is_some()) {
            fs::write(&meta, Meta { id }.text())
                .map_err(|error| failed(format!("can't write {}: {error}", meta.display())))?;
            line["id"] = json!(id.to_string());
        }
        print(&line.to_string());
    }
    Ok((fetched, kept))
}

/// What `gg fetch` last found of each file it hashed.
///
/// The record is the target directory's `gg/fetched.json`. It maps each path to the file's size,
/// modification time in nanoseconds, and SHA-256. A file whose size and time are as recorded isn't
/// hashed again, like rsync's quick check. The reason is that the showcase's 2.1 GB take minutes to
/// hash in a debug build. A lost record, or a touched file, costs only a hash.
#[derive(Default)]
struct Checked(BTreeMap<PathBuf, (u64, u64, String)>);

impl Checked {
    /// The record at `path`; empty if there's none or it doesn't read.
    fn read(path: &Path) -> Self {
        let text = fs::read(path).unwrap_or_default();
        let json: BTreeMap<PathBuf, (u64, u64, String)> =
            serde_json::from_slice(&text).unwrap_or_default();
        Self(json)
    }

    /// Writes the record to `path`, as best it can. Without the record, the next run hashes again.
    fn write(&self, path: &Path) {
        let Ok(text) = serde_json::to_vec(&self.0) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let part = path.with_added_extension("part");
        if fs::write(&part, text).is_ok() {
            let _ = fs::rename(&part, path);
        }
    }

    /// The SHA-256 of file `at`, or `None` if the file can't be read.
    ///
    /// If the file's size and time are as recorded, it's the recorded SHA-256. Otherwise the file
    /// is hashed, and its SHA-256 recorded.
    fn sha256(&mut self, at: &Path) -> Option<String> {
        let stamp = stamp(at)?;
        if let Some((size, time, sha256)) = self.0.get(at)
            && (*size, *time) == stamp
        {
            return Some(sha256.clone());
        }
        let hashed = sha256(&fs::read(at).ok()?);
        self.hashed(at, hashed.clone());
        Some(hashed)
    }

    /// Records that file `at`, as it stands, has SHA-256 `hashed`.
    fn hashed(&mut self, at: &Path, hashed: String) {
        match stamp(at) {
            Some((size, time)) => self.0.insert(at.to_owned(), (size, time, hashed)),
            None => self.0.remove(at),
        };
    }
}

/// File `at`'s size and modification time in nanoseconds since 1970; `None` if it has neither.
fn stamp(at: &Path) -> Option<(u64, u64)> {
    let metadata = fs::metadata(at).ok()?;
    let time = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((metadata.len(), u64::try_from(time.as_nanos()).ok()?))
}

/// Writes `url` to file `to` with curl, following redirects.
///
/// Fails with `gg.no_curl` if curl doesn't start, and with `gg.fetch` and curl's message if curl
/// fails.
pub(crate) fn curl(url: &str, to: &Path) -> Result<(), Failure> {
    let output = Command::new("curl")
        .args([
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--output",
        ])
        .arg(to)
        .arg(url)
        .output()
        .map_err(|error| {
            let message = format!("curl, which fetches the files, doesn't start: {error}");
            Failure::new("gg.no_curl", message)
        })?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let message = format!("curl couldn't fetch {url}: {}", said.trim());
    Err(Failure::new("gg.fetch", message))
}

/// The SHA-256 of `data` (FIPS 180-4), in lowercase hex.
pub(crate) fn sha256(data: &[u8]) -> String {
    /// The first 32 bits of the fractional parts of the cube roots of the first 64 primes.
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    // The first 32 bits of the fractional parts of the square roots of the first 8 primes.
    let mut hash: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    // The whole blocks, then the rest padded: a 1 bit, 0s, the message's length in bits (64).
    let (blocks, rest) = data.as_chunks::<64>();
    let mut last = rest.to_vec();
    last.push(0x80);
    while last.len() % 64 != 56 {
        last.push(0);
    }
    let bits = u64::try_from(data.len()).expect("fewer than 2^64 bytes") * 8;
    last.extend(bits.to_be_bytes());
    for block in blocks.iter().chain(last.as_chunks::<64>().0) {
        let mut w = [0u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = (w[i - 16].wrapping_add(s0))
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = hash;
        for (k, w) in K.iter().zip(w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let t1 = (h.wrapping_add(s1).wrapping_add(choice))
                .wrapping_add(*k)
                .wrapping_add(w);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (word, add) in hash.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *word = word.wrapping_add(add);
        }
    }
    hash.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// NIST's examples hash as NIST says. Some examples' padding spills into a block of its own,
    /// and some examples' padding doesn't.
    #[test]
    fn sha256_is_fips_180_4s() {
        let cases = [
            (
                &b""[..],
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklm\
                  nopqrlmnopqrsmnopqrstnopqrstu",
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
        ];
        for (data, hash) in cases {
            assert_eq!(sha256(data), hash, "{}", String::from_utf8_lossy(data));
        }
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256(&million),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    /// Missing or changed files are fetched, and matching ones are kept.
    ///
    /// Assets get ID files with the list's ID. An ID file holding another ID gets the list's ID
    /// back. An asset without a list's ID gets a fresh one, which is then kept. A wrong download is
    /// refused and leaves nothing in its place.
    #[test]
    fn fetching_puts_the_lists_files_in_place_and_refuses_others() {
        let dir = std::env::temp_dir().join(format!("gg-fetch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (model, image, buffer) = (&b"{}"[..], &b"png"[..], &b"\0\x01"[..]);
        let given = "5f3c9a1e07b2d846";
        let text = format!(
            "[\n    (\n        from: \"https://example.com/m\",\n        into: \"models/m\",\n        \
             files: {{\n            \"m.bin\": \"{}\",\n            \"m.gltf\": \"{}\",\n            \
             \"m.png\": \"{}\",\n        }},\n        ids: {{\n            \"m.gltf\": \
             \"{given}\",\n        }},\n    ),\n]\n",
            sha256(buffer),
            sha256(model),
            sha256(image)
        );
        let list = Fetch::parse(&text).expect("a list");
        let downloads = Cell::new(0);
        let serve = |url: &str, to: &Path| {
            downloads.set(downloads.get() + 1);
            let extension = url.rsplit('.').next();
            let data = match extension {
                Some("gltf") => model,
                Some("png") => image,
                _ => buffer,
            };
            fs::write(to, data).map_err(|error| Failure::new("gg.fetch", error.to_string()))
        };
        let at = |file: &str| dir.join("models").join("m").join(file);
        let id_of = |file: &str| Meta::read(&Meta::path(&at(file))).map(|meta| meta.id.to_string());
        let mut checked = Checked::default();
        let fetched = fetch_with(&list, &dir, &dir, &mut checked, serve, |_| {});
        let ids = [id_of("m.gltf"), id_of("m.png")];
        let unmeta = Meta::path(&at("m.bin")).exists();
        // Files stay as they are, except one whose bytes changed and an ID file with another ID.
        fs::write(at("m.bin"), b"changed").expect("written");
        let other = Meta {
            id: "0a1b2c3d4e5f6071".parse().expect("an ID"),
        };
        fs::write(Meta::path(&at("m.gltf")), other.text()).expect("written");
        let again = fetch_with(&list, &dir, &dir, &mut checked, serve, |_| {});
        let kept_ids = [id_of("m.gltf"), id_of("m.png")];
        let restored = fs::read(at("m.bin"));
        // A download that isn't the list's.
        fs::remove_file(at("m.gltf")).expect("removed");
        let wrong = |_: &str, to: &Path| {
            fs::write(to, b"other").map_err(|error| Failure::new("gg.fetch", error.to_string()))
        };
        let refused = fetch_with(&list, &dir, &dir, &mut checked, wrong, |_| {});
        let refused = refused.map_err(|failure| failure.code);
        let left = [at("m.gltf"), at("m.gltf.part")].map(|path| path.exists());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(fetched, Ok((3, 0)));
        assert_eq!(ids[0].as_deref(), Ok(given));
        assert!(ids[1].is_ok(), "{ids:?}");
        assert!(!unmeta, "a model's buffer is no asset");
        assert_eq!(again, Ok((1, 2)));
        assert_eq!(downloads.get(), 4);
        assert_eq!(kept_ids, ids);
        assert_eq!(restored.as_deref().ok(), Some(buffer));
        assert_eq!(refused, Err("gg.fetch".to_owned()));
        assert_eq!(left, [false, false]);
    }

    /// A file whose size and modification time are as recorded isn't hashed again.
    ///
    /// So bytes changed under the same size and time go unseen. Without the record, those bytes
    /// are hashed, and the file is fetched again.
    #[test]
    fn a_file_as_recorded_is_not_hashed_again() {
        let dir = std::env::temp_dir().join(format!("gg-fetch-checked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let text = format!(
            "[\n    (\n        from: \"https://example.com/t\",\n        into: \"t\",\n        \
             files: {{\n            \"t.bin\": \"{}\",\n        }},\n    ),\n]\n",
            sha256(b"right")
        );
        let list = Fetch::parse(&text).expect("a list");
        let serve = |_: &str, to: &Path| {
            fs::write(to, b"right").map_err(|error| Failure::new("gg.fetch", error.to_string()))
        };
        let mut checked = Checked::default();
        let first = fetch_with(&list, &dir, &dir, &mut checked, serve, |_| {});
        let at = dir.join("t").join("t.bin");
        let time = fs::metadata(&at).and_then(|metadata| metadata.modified());
        let time = time.expect("a modification time");
        fs::write(&at, b"wrong").expect("written");
        let file = fs::File::options().write(true).open(&at).expect("opened");
        file.set_modified(time).expect("set");
        drop(file);
        let recorded = fetch_with(&list, &dir, &dir, &mut checked, serve, |_| {});
        let unrecorded = fetch_with(&list, &dir, &dir, &mut Checked::default(), serve, |_| {});
        let fixed = fs::read(&at);
        // The record reads back as written.
        let record = dir.join("fetched.json");
        checked.write(&record);
        let read = Checked::read(&record);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(first, Ok((1, 0)));
        assert_eq!(recorded, Ok((0, 1)), "as recorded, it's kept unhashed");
        assert_eq!(unrecorded, Ok((1, 0)), "hashed, it's fetched again");
        assert_eq!(fixed.as_deref().ok(), Some(&b"right"[..]));
        assert_eq!(read.0, checked.0);
    }
}
