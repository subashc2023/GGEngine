//! `gg fetch`: fetches the files of a project's `fetch.ron` (gg-api's `Fetch`) with curl.
//!
//! Each file is checked against its SHA-256 before it takes its place. Each asset under the asset
//! root gets an ID file with the list's ID, so every checkout has the ID its scenes name. An asset
//! the list gives no ID gets a fresh one.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, IsTerminal as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

use gg_api::asset::{AssetId, AssetKind, Meta};
use gg_api::{Failure, Fetch, Project};
pub(crate) use gg_sha256::sha256;
use serde_json::json;

use crate::Scope;
use crate::codes;

/// Prints JSON lines as it goes, then one for the list.
///
/// A download is announced by a `fetching` line before it starts. Each file then gets a line with
/// `fetched` and its bytes, or `kept`, and `id` if an ID file was written. Both carry `file`, the
/// file's place in the list from 1, and `files`, the list's length. On a terminal, curl draws each
/// download's progress on stderr.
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
/// the list's ID unless it already holds that ID, and keeps its other settings, those this engine
/// doesn't know too. Without a list's ID, an asset without an ID file gets a fresh one.
///
/// Hands `print` a `fetching` line before each download and a JSON line per file. Returns the
/// counts fetched and kept.
///
/// Fails with `gg.fetch` for:
/// - a file that can't be read or written, or a download that fails;
/// - a download whose SHA-256 isn't the list's. The download is removed, and earlier files are
///   kept.
///
/// Fails with `asset.bad_meta` for an ID file that doesn't read where the list gives an ID. The
/// file is left as it is, like a run leaves it.
fn fetch_with(
    list: &Fetch,
    dir: &Path,
    root: &Path,
    checked: &mut Checked,
    download: impl Fn(&str, &Path) -> Result<(), Failure>,
    print: impl Fn(&str),
) -> Result<(usize, usize), Failure> {
    let failed = |message: String| Failure::new(codes::GG_FETCH, message);
    let (mut fetched, mut kept) = (0, 0);
    let files = list.files().count();
    for (index, file) in list.files().enumerate() {
        let place = index + 1;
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
            print(&json!({"fetching": file.path, "file": place, "files": files}).to_string());
            download(&file.url, &part)?;
            let data = fs::read(&part)
                .map_err(|error| failed(format!("can't read {}: {error}", part.display())))?;
            let got = sha256(&data);
            if got != file.sha256 {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the mismatch is returned, and a file left behind is hashed again"
                )]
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
        let asset = at.starts_with(root) && AssetKind::of(&at).is_some();
        // The ID file to write: the list's ID in place of another, keeping the file's settings.
        let written = match (file.id, meta.exists()) {
            _ if !asset => None,
            (None, true) => None,
            (None, false) => Some(Meta::new(AssetId::draw())),
            (Some(given), false) => Some(Meta::new(given)),
            (Some(given), true) => match Meta::read(&meta) {
                Ok(held) if held.id == given => None,
                Ok(held) => Some(Meta { id: given, ..held }),
                Err(failure) => {
                    let message = format!(
                        "{} doesn't read as an ID file: {}; it's left as it is, as it may be a \
                         merge's conflict or someone's edit: fix it, or remove it for this to \
                         write the list's ID",
                        meta.display(),
                        failure.message
                    );
                    return Err(Failure::new(gg_api::codes::ASSET_BAD_META, message));
                }
            },
        };
        line["file"] = json!(place);
        line["files"] = json!(files);
        if let Some(written) = written {
            fs::write(&meta, written.text())
                .map_err(|error| failed(format!("can't write {}: {error}", meta.display())))?;
            line["id"] = json!(written.id.to_string());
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
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the write after it fails the same way, and a lost record costs only a hash"
            )]
            let _ = fs::create_dir_all(parent);
        }
        let part = path.with_added_extension("part");
        if fs::write(&part, text).is_ok() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a lost record costs only a hash"
            )]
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
/// On a terminal, curl draws a progress bar on stderr, and says there why it failed. Elsewhere it's
/// silent, and its message joins the failure's.
///
/// Fails with `gg.no_curl` if curl doesn't start, and with `gg.fetch` and curl's message if curl
/// fails.
pub(crate) fn curl(url: &str, to: &Path) -> Result<(), Failure> {
    let shown = io::stderr().is_terminal();
    let mut command = Command::new("curl");
    command
        .args(["--fail", "--location", "--show-error"])
        .arg(if shown { "--progress-bar" } else { "--silent" })
        .arg("--output")
        .arg(to)
        .arg(url);
    if shown {
        command.stderr(Stdio::inherit());
    }
    let output = command.output().map_err(|error| {
        let message = format!("curl, which fetches the files, doesn't start: {error}");
        Failure::new(codes::GG_NO_CURL, message)
    })?;
    if output.status.success() {
        return Ok(());
    }
    let said = if shown {
        format!("{}, as it says above", output.status)
    } else {
        String::from_utf8_lossy(&output.stderr).trim().to_owned()
    };
    let message = format!("curl couldn't fetch {url}: {said}");
    Err(Failure::new(codes::GG_FETCH, message))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// Missing or changed files are fetched, and matching ones are kept.
    ///
    /// Assets get ID files with the list's ID. An ID file holding another ID gets the list's ID
    /// back, keeping its settings, a newer engine's too. One that doesn't read is refused and left
    /// as it is. An asset without a list's ID gets a fresh one, which is then kept. A wrong
    /// download is refused and leaves nothing in its place.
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
            fs::write(to, data).map_err(|error| Failure::new(codes::GG_FETCH, error.to_string()))
        };
        let at = |file: &str| dir.join("models").join("m").join(file);
        let id_of = |file: &str| Meta::read(&Meta::path(&at(file))).map(|meta| meta.id.to_string());
        let mut checked = Checked::default();
        let printed = std::cell::RefCell::new(Vec::new());
        let print = |line: &str| printed.borrow_mut().push(line.to_owned());
        let fetched = fetch_with(&list, &dir, &dir, &mut checked, serve, print);
        let printed: Vec<serde_json::Value> = printed
            .take()
            .iter()
            .map(|line| serde_json::from_str(line).expect("JSON"))
            .collect();
        let ids = [id_of("m.gltf"), id_of("m.png")];
        let unmeta = Meta::path(&at("m.bin")).exists();
        // Files stay as they are, except one whose bytes changed and an ID file with another ID.
        fs::write(at("m.bin"), b"changed").expect("written");
        let newer = vec![("mipmaps".to_owned(), "false".to_owned())];
        let other = Meta {
            exact: true,
            unknown: newer.clone(),
            ..Meta::new("0a1b2c3d4e5f6071".parse().expect("an ID"))
        };
        fs::write(Meta::path(&at("m.gltf")), other.text()).expect("written");
        let again = fetch_with(&list, &dir, &dir, &mut checked, serve, |_| {});
        let kept_ids = [id_of("m.gltf"), id_of("m.png")];
        let settings =
            Meta::read(&Meta::path(&at("m.gltf"))).map(|meta| (meta.exact, meta.unknown));
        let restored = fs::read(at("m.bin"));
        // An ID file that doesn't read.
        let conflict = "(\n<<<<<<< ours\n    id: \"0a1b2c3d4e5f6071\",\n";
        fs::write(Meta::path(&at("m.gltf")), conflict).expect("written");
        let unread = fetch_with(&list, &dir, &dir, &mut checked, serve, |_| {});
        let unread = unread.map_err(|failure| failure.code);
        let conflicted = fs::read_to_string(Meta::path(&at("m.gltf")));
        // A download that isn't the list's.
        fs::remove_file(at("m.gltf")).expect("removed");
        let wrong = |_: &str, to: &Path| {
            fs::write(to, b"other")
                .map_err(|error| Failure::new(codes::GG_FETCH, error.to_string()))
        };
        let refused = fetch_with(&list, &dir, &dir, &mut checked, wrong, |_| {});
        let refused = refused.map_err(|failure| failure.code);
        let left = [at("m.gltf"), at("m.gltf.part")].map(|path| path.exists());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(fetched, Ok((3, 0)));
        // Each download is announced, then done, with its place in the list.
        let said: Vec<_> = printed
            .iter()
            .map(|line| {
                let what = if line.get("fetching").is_some() {
                    "fetching"
                } else {
                    "fetched"
                };
                (what, line["file"].as_u64(), line["files"].as_u64())
            })
            .collect();
        let expected: Vec<_> = (1..=3)
            .flat_map(|place| ["fetching", "fetched"].map(|what| (what, Some(place), Some(3))))
            .collect();
        assert_eq!(said, expected);
        assert_eq!(ids[0].as_deref(), Ok(given));
        assert!(ids[1].is_ok(), "{ids:?}");
        assert!(!unmeta, "a model's buffer is no asset");
        assert_eq!(again, Ok((1, 2)));
        assert_eq!(downloads.get(), 4);
        assert_eq!(kept_ids, ids);
        assert_eq!(settings, Ok((true, newer)));
        assert_eq!(restored.as_deref().ok(), Some(buffer));
        assert_eq!(
            unread,
            Err(gg_api::codes::ASSET_BAD_META.as_str().to_owned())
        );
        assert_eq!(conflicted.as_deref().ok(), Some(conflict), "left as it is");
        assert_eq!(refused, Err(codes::GG_FETCH.as_str().to_owned()));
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
            fs::write(to, b"right")
                .map_err(|error| Failure::new(codes::GG_FETCH, error.to_string()))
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
