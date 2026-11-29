//! Assets' ID files (`<file>.meta`) and the scan that finds them.
//!
//! An ID file sits beside each texture, model, font, prefab and UI under a game's asset root and
//! names the asset beyond its file's name (ARCHITECTURE.md's Project state).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{Failure, UNBUILT};

/// An asset's ID: a 64-bit number, never 0, written as 16 lowercase hex digits, as an entity's is,
/// such as `5f3c9a1e07b2d846`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId(NonZeroU64);

impl AssetId {
    /// An ID drawn at random from `RandomState`, whose keys std seeds from the OS, as a world's
    /// seed is drawn. It's drawn again until its text holds one of `a`, `b`, `c`, `d` and `f`, so
    /// that it never reads as a JSON number (digits and an exponent's `e`), as `gg set` reads a
    /// value as JSON first.
    pub fn draw() -> Self {
        loop {
            // std steps its hashers' keys for each `RandomState`, so each draw differs. About one
            // draw in 400, (11/16)^16, has none of the letters.
            let drawn = NonZeroU64::new(RandomState::new().hash_one(())).map(Self);
            if let Some(id) = drawn
                && id.to_string().contains(['a', 'b', 'c', 'd', 'f'])
            {
                return id;
            }
        }
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for AssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl fmt::Debug for AssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Exactly as `Display` writes one, so each ID has one text: 16 lowercase hex digits, not all
/// zero, digits alone too.
///
/// Fails with `asset.bad_id` for any other text.
impl FromStr for AssetId {
    type Err = Failure;

    fn from_str(text: &str) -> Result<Self, Failure> {
        let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        let n = (text.len() == 16 && text.bytes().all(hex))
            .then(|| u64::from_str_radix(text, 16).ok())
            .flatten()
            .and_then(NonZeroU64::new);
        n.map(Self).ok_or_else(|| {
            let message = format!(
                "`{text}` isn't an asset's ID: an ID is 16 lowercase hex digits, not all zero, \
                 such as `5f3c9a1e07b2d846`"
            );
            Failure::new("asset.bad_id", message)
        })
    }
}

/// What an asset is, by its file's extension, whatever its case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetKind {
    /// `.png`, `.jpg`, `.jpeg` or `.hdr`, as `Context::add_texture` loads.
    Texture,
    /// glTF, `.gltf` or `.glb`, as `Context::add_model` loads.
    Model,
    /// TrueType or OpenType, `.ttf` or `.otf`, as `Context::add_font` loads.
    Font,
    /// `.prefab`, a scene of one subtree, as `Context::add_prefab` loads.
    Prefab,
    /// `.ui`, a tree of named nodes, as `Context::add_ui` loads.
    Ui,
}

/// The kinds by their API names, as `assets`' `kind` takes them.
pub const KINDS: [&str; 5] = ["texture", "model", "font", "prefab", "ui"];

impl AssetKind {
    /// The kind of the file at `path`, by its extension, whatever its case; `None` for any other,
    /// as a shader, a scene or an ID file.
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" | "jpg" | "jpeg" | "hdr" => Some(Self::Texture),
            "gltf" | "glb" => Some(Self::Model),
            "ttf" | "otf" => Some(Self::Font),
            "prefab" => Some(Self::Prefab),
            "ui" => Some(Self::Ui),
            _ => None,
        }
    }
}

/// An asset's ID file, `<file>.meta` beside it.
///
/// It's canonical RON, a part to a line, as [`text`](Self::text) writes it: `(`,
/// `    id: "5f3c9a1e07b2d846",`, `)`. `id` is required; a part added later, as import settings
/// will be, takes its default where a file leaves it out; an unknown part is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub id: AssetId,
}

impl Meta {
    /// The extension an ID file adds to its asset's name.
    pub const EXTENSION: &str = "meta";

    /// The ID file of the asset at `asset`: its path with `.meta` after, such as `stone.png.meta`.
    pub fn path(asset: &Path) -> PathBuf {
        asset.with_added_extension(Self::EXTENSION)
    }

    /// Reads an ID file's text, past a byte-order mark, as some Windows editors write.
    ///
    /// Fails with `asset.bad_meta`: starting with the line and column where ron stopped, for text
    /// that isn't an ID file's, as one with an unknown part or no `id`; or naming `id` for one
    /// that isn't an ID.
    pub fn parse(text: &str) -> Result<Self, Failure> {
        /// An ID file's parts before its ID is checked, named as the type it reads, which ron's
        /// messages name.
        #[derive(Deserialize)]
        #[serde(rename = "Meta", deny_unknown_fields)]
        struct Read {
            id: String,
        }
        // ron's whitespace isn't Unicode's, so a byte-order mark would stop it at 1:1.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let read: Read = ron::from_str(text).map_err(|error| {
            let at = error.span.end;
            let message = format!("{}:{}: {}", at.line, at.col, error.code);
            Failure::new("asset.bad_meta", message)
        })?;
        let id = read.id.parse().map_err(|failure: Failure| {
            Failure::new("asset.bad_meta", format!("`id`: {}", failure.message))
        })?;
        Ok(Self { id })
    }

    /// Reads the ID file at `path`, as [`parse`](Self::parse) does.
    ///
    /// Fails with `asset.bad_meta` if it can't be read, or as `parse` does. The message doesn't
    /// name the file, which its caller names by its path from the asset root.
    pub fn read(path: &Path) -> Result<Self, Failure> {
        let text = fs::read_to_string(path).map_err(|error| {
            Failure::new("asset.bad_meta", format!("it can't be read: {error}"))
        })?;
        Self::parse(&text)
    }

    /// Its canonical text, which reads back as it is: a part to a line, four spaces to a level, a
    /// comma after each part, lines ending in `\n`, no byte-order mark.
    pub fn text(&self) -> String {
        format!("(\n    id: \"{}\",\n)\n", self.id)
    }
}

/// When a file last changed and its length, as its folder's listing gives them, to tell that it
/// changed.
pub type Stamp = (SystemTime, u64);

/// What [`scan`] found under an asset root, each list in path order: equal to another scan's while
/// nothing it lists changed between them.
#[derive(Debug, Default, PartialEq)]
pub struct Scan {
    /// The textures, models, fonts, prefabs and UIs.
    pub assets: Vec<Scanned>,
    /// The ID files whose assets aren't there.
    pub orphans: Vec<Orphan>,
    /// What the scan couldn't take.
    pub unread: Vec<Unread>,
}

/// An asset [`scan`] found.
///
/// It holds its path from the root, `/` between parts, such as `assets/stone.png`; the file, as the
/// scan reached it; its stamp, `None` if its listing gave none; its kind; and its ID file: `None`
/// if there's none, or what it holds, or why it doesn't. That's `asset.bad_meta` for one that
/// doesn't read or isn't a regular file, and `asset.meta_case` for one misnamed (see [`scan`]),
/// whose path from the root `misnamed` gives.
#[derive(Debug, PartialEq)]
pub struct Scanned {
    pub path: String,
    pub file: PathBuf,
    pub stamp: Option<Stamp>,
    pub kind: AssetKind,
    pub meta: Option<Result<Meta, Failure>>,
    pub misnamed: Option<String>,
}

/// An ID file whose asset isn't there as a regular file.
///
/// A link or a folder of the asset's name, which the scan doesn't take, may be. It holds the path
/// from the root, such as `assets/gone.png.meta`; the file, as the scan reached it; its asset's
/// kind; and what it holds, or why it doesn't read.
#[derive(Debug, PartialEq)]
pub struct Orphan {
    pub path: String,
    pub file: PathBuf,
    pub kind: AssetKind,
    pub meta: Result<Meta, Failure>,
}

/// What the scan couldn't take, by its path from the root, and why: a folder it couldn't list, `.`
/// for the root, or an entry it skips, whose name isn't Unicode or whose type it couldn't tell.
#[derive(Debug, PartialEq)]
pub struct Unread {
    pub path: String,
    pub error: String,
}

/// Scans the asset root `root` for assets and their ID files.
///
/// It looks in every folder under it but those starting `.`, those named `target`, and at its top
/// [`UNBUILT`]'s, which a package's root holds. It never goes through a link, and finds each ID
/// file by its exact name: asking the file system instead would answer otherwise on Windows' and
/// macOS's, which ignore case, than on Linux's.
///
/// An asset without an ID file of its exact name takes one misnamed beside it, if one is: named
/// for it in case alone, or else found by its ID file's name on Unix, as macOS's file system finds
/// a name in either Unicode form. Each misnamed ID file is the first such asset's by name.
pub fn scan(root: &Path) -> Scan {
    let mut scan = Scan::default();
    // Each folder still to scan, and its path from the root, `""` for the root itself.
    let mut folders = vec![(root.to_owned(), String::new())];
    while let Some((dir, at)) = folders.pop() {
        let Some(entries) = entries(&dir, &at, &mut scan.unread) else {
            continue;
        };
        // Each ID file, its extension in any case, by its lowercase name, but those named exactly
        // for an entry beside them: an asset without its own finds one named for it but for case.
        let mut misnamed = HashMap::new();
        for name in entries.keys() {
            let exact = (name.strip_suffix(".meta")).is_some_and(|of| entries.contains_key(of));
            if stem(name).is_some() && !exact {
                misnamed.entry(name.to_lowercase()).or_insert(name.as_str());
            }
        }
        let mut claimed = HashSet::new();
        for (name, &entry) in &entries {
            let Entry::File(stamp) = entry else {
                continue;
            };
            let Some(kind) = AssetKind::of(Path::new(name)) else {
                continue;
            };
            let id_file = format!("{name}.{}", Meta::EXTENSION);
            let mut found_as = None;
            let meta = match entries.get(&id_file) {
                Some(Entry::File(_)) => Some(Meta::read(&dir.join(&id_file))),
                Some(_) => Some(Err(Failure::new(
                    "asset.bad_meta",
                    "it isn't a regular file",
                ))),
                None => {
                    let unclaimed = |found: &&str| !claimed.contains(found);
                    let by_case = misnamed.get(&id_file.to_lowercase()).copied();
                    let found = match by_case.filter(unclaimed) {
                        Some(found) => Some((found, "in case alone")),
                        None => {
                            let left = misnamed.values().copied().filter(unclaimed);
                            let found = spelled_otherwise(&dir, &id_file, left);
                            found.map(|found| (found, "in a way this file system ignores"))
                        }
                    };
                    found.map(|(found, how)| {
                        claimed.insert(found);
                        found_as = Some(join(&at, found));
                        let message = format!(
                            "its ID file is `{found}`, whose name differs from `{id_file}` {how}"
                        );
                        Err(Failure::new("asset.meta_case", message))
                    })
                }
            };
            scan.assets.push(Scanned {
                path: join(&at, name),
                file: dir.join(name),
                stamp,
                kind,
                meta,
                misnamed: found_as,
            });
        }
        for (name, &entry) in &entries {
            // An asset is a regular file, so an ID file beside a link or a folder of its asset's
            // name is an orphan.
            let orphan = stem(name).filter(|&of| {
                matches!(entry, Entry::File(_))
                    && !matches!(entries.get(of), Some(Entry::File(_)))
                    && !claimed.contains(&**name)
            });
            if let Some(kind) = orphan.and_then(|of| AssetKind::of(Path::new(of))) {
                let file = dir.join(name);
                let meta = Meta::read(&file);
                let path = join(&at, name);
                scan.orphans.push(Orphan {
                    path,
                    file,
                    kind,
                    meta,
                });
            }
        }
        for (name, &entry) in &entries {
            if entry == Entry::Folder && !unbuilt(&at, name) {
                folders.push((dir.join(name), join(&at, name)));
            }
        }
    }
    scan.assets.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    scan.orphans.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    scan.unread.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    scan
}

/// A regular file [`files`] found: its path from the root, `/` between parts, such as
/// `sounds/dash.wav`, and the file, as the walk reached it.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub path: String,
    pub file: PathBuf,
}

/// Every regular file under the asset root `root`, through the folders [`scan`] goes through, in
/// path order, and what the walk couldn't take, as `scan` gives it: what `tools/cook` picks a
/// game's package from.
pub fn files(root: &Path) -> (Vec<Found>, Vec<Unread>) {
    let (mut found, mut unread) = (Vec::new(), Vec::new());
    let mut folders = vec![(root.to_owned(), String::new())];
    while let Some((dir, at)) = folders.pop() {
        let Some(entries) = entries(&dir, &at, &mut unread) else {
            continue;
        };
        for (name, &entry) in &entries {
            match entry {
                Entry::File(_) => found.push(Found {
                    path: join(&at, name),
                    file: dir.join(name),
                }),
                Entry::Folder if !unbuilt(&at, name) => {
                    folders.push((dir.join(name), join(&at, name)));
                }
                _ => {}
            }
        }
    }
    found.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    unread.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    (found, unread)
}

/// Whether [`scan`] and [`files`] reach the file at `path` from the asset root, by its names.
///
/// It holds when none is hidden and no folder is one they skip as built, so that an asset a game
/// writes there is in the next scan and its package. A link on the way, which they never go
/// through, is the caller's to look for, as a path the disk resolved has none.
pub fn reached(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let (_, folders) = parts.split_last().expect("a split gives a part at least");
    !parts.iter().any(|part| hidden(part.as_bytes()))
        && !(folders.iter().enumerate()).any(|(at, name)| unbuilt(&parts[..at].join("/"), name))
}

/// Whether the folder `name` in the folder at `at` from the root, `""` for the root, is one a scan
/// skips as built: every `target`, and at the top [`UNBUILT`]'s.
fn unbuilt(at: &str, name: &str) -> bool {
    name == "target" || (at.is_empty() && UNBUILT.contains(&name))
}

/// Whether an entry, folder or file, is hidden, which a scan skips: its name starts with `.`.
fn hidden(name: &[u8]) -> bool {
    name.starts_with(b".")
}

/// What a folder's entry is, as its listing tells without following links.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// With its stamp, `None` if the listing gave none.
    File(Option<Stamp>),
    Folder,
    /// To a folder or a file, which the scan never goes through; on Windows, a junction too.
    Link,
    /// Anything else, such as a FIFO or a device, which the scan never opens.
    Other,
}

/// The entries of folder `dir`, at `at` from the root, `""` for the root, by name, but those
/// starting `.`; `None` if it can't be listed. Each entry the scan can't take, and the folder if it
/// can't be listed, goes in `unread`.
fn entries(dir: &Path, at: &str, unread: &mut Vec<Unread>) -> Option<BTreeMap<String, Entry>> {
    // A listing cut short may leave out an asset's ID file, so a folder is taken whole or not.
    let listed = fs::read_dir(dir).and_then(|listing| listing.collect::<io::Result<Vec<_>>>());
    let listed = match listed {
        Ok(listed) => listed,
        Err(error) => {
            let path = if at.is_empty() { "." } else { at };
            unread.push(Unread {
                path: path.to_owned(),
                error: error.to_string(),
            });
            return None;
        }
    };
    let mut entries = BTreeMap::new();
    for entry in listed {
        let name = entry.file_name();
        if hidden(name.as_encoded_bytes()) {
            continue;
        }
        let name = match name.into_string() {
            Ok(name) => name,
            // Names that don't round-trip can't be kept apart once made lossy, and a scene
            // couldn't name such a file anyway.
            Err(name) => {
                let path = join(at, &name.to_string_lossy());
                let error = "its name isn't Unicode".to_owned();
                unread.push(Unread { path, error });
                continue;
            }
        };
        let kind = match entry.file_type() {
            Ok(kind) if kind.is_symlink() => Entry::Link,
            Ok(kind) if kind.is_dir() => Entry::Folder,
            // Windows' listing gives it with the type, and Unix's a stat that follows no link.
            Ok(kind) if kind.is_file() => {
                let metadata = entry.metadata().ok();
                Entry::File(metadata.and_then(|file| Some((file.modified().ok()?, file.len()))))
            }
            Ok(_) => Entry::Other,
            Err(error) => {
                let (path, error) = (join(at, &name), error.to_string());
                unread.push(Unread { path, error });
                continue;
            }
        };
        entries.insert(name, kind);
    }
    Some(entries)
}

/// The name of the file whose ID file `name` would be: `name` without its `.meta`, in any case;
/// `None` for a name that doesn't end so.
/// Which of `candidates`, ID files in folder `dir`, the file system finds by the name `id_file`,
/// though the folder lists it spelled otherwise: macOS's ignores Unicode's forms, so `café`
/// composed finds `café` decomposed. Told by the file each name reaches, which Unix alone says;
/// elsewhere, `None`.
#[cfg(unix)]
fn spelled_otherwise<'n>(
    dir: &Path,
    id_file: &str,
    candidates: impl Iterator<Item = &'n str>,
) -> Option<&'n str> {
    use std::os::unix::fs::MetadataExt;
    let mut candidates = candidates.peekable();
    // A stat per asset without its ID file, and only beside one misnamed.
    candidates.peek()?;
    let asked = fs::symlink_metadata(dir.join(id_file)).ok()?;
    let same = |name: &&str| {
        let found = fs::symlink_metadata(dir.join(name));
        found.is_ok_and(|found| (found.dev(), found.ino()) == (asked.dev(), asked.ino()))
    };
    candidates.find(same)
}

#[cfg(not(unix))]
fn spelled_otherwise<'n>(_: &Path, _: &str, _: impl Iterator<Item = &'n str>) -> Option<&'n str> {
    None
}

fn stem(name: &str) -> Option<&str> {
    let path = Path::new(name);
    let meta =
        (path.extension()).is_some_and(|extension| extension.eq_ignore_ascii_case(Meta::EXTENSION));
    path.file_stem().and_then(OsStr::to_str).filter(|_| meta)
}

/// The path from the root of entry `name` in the folder at `at`, `""` for the root, `/` between
/// parts.
fn join(at: &str, name: &str) -> String {
    if at.is_empty() {
        name.to_owned()
    } else {
        format!("{at}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    const STONE: &str = "(\n    id: \"5f3c9a1e07b2d846\",\n)\n";

    fn id(text: &str) -> AssetId {
        text.parse().expect("an ID")
    }

    #[test]
    fn an_asset_id_is_sixteen_lowercase_hex_digits_never_zero() {
        for text in ["5f3c9a1e07b2d846", "0000000000000001", "1234567890123456"] {
            assert_eq!(id(text).to_string(), text);
            assert_eq!(format!("{:?}", id(text)), text);
        }
        assert_eq!(id("0000000000000001").get(), 1);
        for text in [
            "",
            "5f3c9a1e07b2d84",
            "5f3c9a1e07b2d8461",
            "5F3C9A1E07B2D846",
            "0000000000000000",
            "5f3c9a1e07b2d84g",
            " f3c9a1e07b2d846",
            "+f3c9a1e07b2d846",
        ] {
            let failure = text.parse::<AssetId>().expect_err(text);
            assert_eq!(failure.code, "asset.bad_id", "{text:?}");
        }
    }

    /// A drawn ID's text has a letter but `e`, so that a JSON reader never takes it for a number,
    /// as `gg set` would read a value.
    #[test]
    fn a_drawn_id_holds_a_letter_and_never_reads_as_a_json_number() {
        let mut drawn = HashSet::new();
        for _ in 0..10_000 {
            let id = AssetId::draw();
            let text = id.to_string();
            assert!(text.contains(['a', 'b', 'c', 'd', 'f']), "{text}");
            let json = serde_json::from_str::<Value>(&text);
            assert!(!matches!(json, Ok(Value::Number(_))), "{text}");
            assert_eq!(text.parse(), Ok(id));
            drawn.insert(id);
        }
        assert_eq!(drawn.len(), 10_000, "each draw another");
    }

    /// An ID file reads back from the text it writes, and from what an editor may make of it: on
    /// a line, with Windows' line breaks, or after a byte-order mark.
    #[test]
    fn an_id_file_reads_and_writes_back_to_its_bytes() {
        let meta = Meta {
            id: id("5f3c9a1e07b2d846"),
        };
        assert_eq!(meta.text(), STONE);
        assert_eq!(Meta::parse(STONE), Ok(meta.clone()));
        for text in [
            "(id:\"5f3c9a1e07b2d846\")".to_owned(),
            STONE.replace('\n', "\r\n"),
            format!("\u{feff}{STONE}"),
        ] {
            assert_eq!(Meta::parse(&text), Ok(meta.clone()), "{text:?}");
        }
        assert_eq!(
            Meta::path(Path::new("assets/stone.png")),
            Path::new("assets/stone.png.meta")
        );
    }

    #[test]
    fn an_id_file_refuses_what_it_cant_be() {
        let refused = |text: &str| Meta::parse(text).expect_err(text);
        let unknown = STONE.replace("    id:", "    mipmaps: true,\n    id:");
        let upper = STONE.replace("5f3c9a1e07b2d846", "5F3C9A1E07B2D846");
        for (text, field) in [(&*unknown, "mipmaps"), ("(\n)\n", "id"), (&*upper, "id")] {
            let failure = refused(text);
            assert_eq!(failure.code, "asset.bad_meta");
            let named = format!("`{field}`");
            assert!(failure.message.contains(&named), "{failure:?}");
        }
        let syntax = refused("(id = \"5f3c9a1e07b2d846\")\n");
        assert_eq!(syntax.code, "asset.bad_meta");
        assert!(syntax.message.starts_with("1:"), "{syntax:?}");
        let unread = Meta::read(Path::new("no such folder/stone.png.meta")).unwrap_err();
        assert_eq!(unread.code, "asset.bad_meta");
        assert!(unread.message.starts_with("it can't be read"), "{unread:?}");
    }

    #[test]
    fn kinds_go_by_extension_whatever_its_case() {
        let kind = |name: &str| AssetKind::of(Path::new(name));
        for (name, expected) in [
            ("a.png", AssetKind::Texture),
            ("a.PNG", AssetKind::Texture),
            ("assets/b.jpg", AssetKind::Texture),
            ("b.JPEG", AssetKind::Texture),
            ("skies/sky.hdr", AssetKind::Texture),
            ("c.gltf", AssetKind::Model),
            ("c.GLB", AssetKind::Model),
            ("fonts/d.ttf", AssetKind::Font),
            ("d.OTF", AssetKind::Font),
            ("prefabs/lamp.prefab", AssetKind::Prefab),
            ("e.PREFAB", AssetKind::Prefab),
            ("ui/menu.ui", AssetKind::Ui),
            ("f.UI", AssetKind::Ui),
        ] {
            assert_eq!(kind(name), Some(expected), "{name}");
        }
        let others = [
            "a.slang",
            "arena.ron",
            "notes.meta",
            "x.png.meta",
            "png",
            "d.woff2",
        ];
        for name in others {
            assert_eq!(kind(name), None, "{name}");
        }
        for name in KINDS {
            let kind: AssetKind = serde_json::from_value(Value::from(name)).expect(name);
            assert_eq!(serde_json::to_value(kind).unwrap(), name);
        }
    }

    /// A scan lists each asset with what its ID file holds, or why it doesn't, and the ID files
    /// left without their assets; but nothing in hidden folders, `target`s, or a package's own
    /// tests, benches and examples, and never through a link, as `reached` says by a path's names.
    #[test]
    fn a_scan_lists_assets_with_their_id_files_and_skips_what_it_should() {
        let root = std::env::temp_dir().join(format!("gg-api-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let (case, gone, dir) = (
            id("0a1b2c3d4e5f6071"),
            id("1d2c3b4a59687f0e"),
            id("2b3c4d5e6f708192"),
        );
        write("assets/stone.png", "");
        write("assets/stone.png.meta", STONE);
        write("assets/new.jpg", "");
        write("assets/bad.png", "");
        write("assets/bad.png.meta", "(id: \"5f3c");
        write("assets/Case.png", "");
        write("assets/case.png.meta", &Meta { id: case }.text());
        write("assets/gone.png.meta", &Meta { id: gone }.text());
        // An ID file beside a folder of its asset's name, which isn't its asset.
        fs::create_dir_all(root.join("assets/dir.png")).unwrap();
        write("assets/dir.png.meta", &Meta { id: dir }.text());
        write("models/truck.glb", "");
        write("models/tree.gltf", "");
        fs::create_dir_all(root.join("models/tree.gltf.meta")).unwrap();
        write("ui/title.otf", "");
        write("notes.meta", "notes");
        write("shaders/a.slang", "");
        for skipped in ["target", "sub/target", "tests", ".hidden"] {
            write(&format!("{skipped}/x.png"), "");
        }
        write("sub/tests/y.png", "");

        /// Each asset's path, kind, and the ID its ID file holds or the code of why it doesn't.
        type Listed<'a> = (&'a str, AssetKind, Option<Result<AssetId, String>>);
        fn listed(found: &Scan) -> Vec<Listed<'_>> {
            let held = |meta: &Result<Meta, Failure>| {
                (meta.as_ref())
                    .map(|meta| meta.id)
                    .map_err(|failure| failure.code.clone())
            };
            (found.assets.iter())
                .map(|asset| (&*asset.path, asset.kind, asset.meta.as_ref().map(held)))
                .collect()
        }
        use AssetKind::{Font, Model, Texture};
        let code = |code: &str| Some(Err(code.to_owned()));
        let stone = Some(Ok(id("5f3c9a1e07b2d846")));
        let expected: [Listed; 8] = [
            ("assets/Case.png", Texture, code("asset.meta_case")),
            ("assets/bad.png", Texture, code("asset.bad_meta")),
            ("assets/new.jpg", Texture, None),
            ("assets/stone.png", Texture, stone),
            ("models/tree.gltf", Model, code("asset.bad_meta")),
            ("models/truck.glb", Model, None),
            ("sub/tests/y.png", Texture, None),
            ("ui/title.otf", Font, None),
        ];
        let found = scan(&root);
        assert_eq!(listed(&found), expected);
        let file = root.join("assets").join("stone.png");
        assert_eq!(found.assets[3].file, file);
        let length = |at: usize| found.assets[at].stamp.map(|(_, length)| length);
        assert_eq!((length(3), length(5)), (Some(0), Some(0)));
        assert_eq!(scan(&root), found, "nothing changed");
        // Every regular file, through the folders the scan goes through, in the order of its path.
        let (every, unread) = files(&root);
        let paths: Vec<&str> = every.iter().map(|found| &*found.path).collect();
        let walked = [
            "assets/Case.png",
            "assets/bad.png",
            "assets/bad.png.meta",
            "assets/case.png.meta",
            "assets/dir.png.meta",
            "assets/gone.png.meta",
            "assets/new.jpg",
            "assets/stone.png",
            "assets/stone.png.meta",
            "models/tree.gltf",
            "models/truck.glb",
            "notes.meta",
            "shaders/a.slang",
            "sub/tests/y.png",
            "ui/title.otf",
        ];
        assert_eq!(paths, walked);
        // What they reach, by the names on the way alone, as a game that saves an asset asks.
        assert!(paths.iter().all(|path| reached(path)), "{paths:?}");
        for skipped in ["target", "sub/target", "tests", ".hidden"] {
            let path = format!("{skipped}/x.png");
            assert!(!reached(&path), "{path}");
        }
        assert!(!reached(".x.png") && reached("sub/tests/y.png"));
        assert_eq!(every[7].file, file);
        assert_eq!(unread, []);
        let Some(Err(misnamed)) = &found.assets[0].meta else {
            panic!("a misnamed ID file: {:?}", found.assets[0]);
        };
        assert!(misnamed.message.contains("`case.png.meta`"), "{misnamed:?}");
        let misnamed = found.assets.iter().map(|asset| asset.misnamed.as_deref());
        let named = [
            Some("assets/case.png.meta"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ];
        assert_eq!(misnamed.collect::<Vec<_>>(), named);
        let Some(Err(folder)) = &found.assets[4].meta else {
            panic!("an ID file that's a folder: {:?}", found.assets[4]);
        };
        assert_eq!(folder.message, "it isn't a regular file");
        let orphans: Vec<_> = (found.orphans.iter())
            .map(|orphan| (&*orphan.path, orphan.kind, orphan.meta.clone()))
            .collect();
        let beside_folder = ("assets/dir.png.meta", Texture, Ok(Meta { id: dir }));
        let orphan = ("assets/gone.png.meta", Texture, Ok(Meta { id: gone }));
        assert_eq!(orphans, [beside_folder, orphan]);
        assert!(found.unread.is_empty(), "{:?}", found.unread);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(root.join("assets"), root.join("linked")).unwrap();
            symlink(root.join("assets/stone.png"), root.join("alias.png")).unwrap();
            write("alias.png.meta", STONE);
            let found = scan(&root);
            assert_eq!(listed(&found), expected, "links skipped");
            let beside_link = found
                .orphans
                .iter()
                .any(|orphan| orphan.path == "alias.png.meta");
            assert!(beside_link, "an ID file beside a link: {:?}", found.orphans);
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            fs::write(root.join(OsStr::from_bytes(b"bad\xff.png")), "").unwrap();
            let found = scan(&root);
            assert_eq!(listed(&found), expected);
            let unread: Vec<_> = (found.unread.iter())
                .map(|unread| (&*unread.path, &*unread.error))
                .collect();
            assert_eq!(unread, [("bad\u{fffd}.png", "its name isn't Unicode")]);
        }

        let unlisted = scan(&root.join("none"));
        assert!(unlisted.assets.is_empty());
        let unread: Vec<_> = unlisted.unread.iter().map(|unread| &*unread.path).collect();
        assert_eq!(unread, ["."], "the root itself");
        fs::remove_dir_all(&root).unwrap();
    }

    /// An ID file named for its asset in another Unicode form is its asset's, misnamed, where the
    /// file system takes the two for one name (APFS), and an orphan where it doesn't (Linux's).
    /// Where it stores names decomposed (HFS+, macOS's exFAT), the two are one. One named for two
    /// assets but for case is the first's.
    #[test]
    fn a_misnamed_id_file_is_one_asset_s_whatever_its_spelling() {
        let root = std::env::temp_dir().join(format!("gg-api-spelled-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (spelled, cased) = (root.join("spelled"), root.join("cased"));
        fs::create_dir_all(&spelled).unwrap();
        let (composed, decomposed) = ("caf\u{e9}.png", "cafe\u{301}.png");
        fs::write(spelled.join(decomposed), "").unwrap();
        fs::write(spelled.join(format!("{composed}.meta")), STONE).unwrap();
        let found = scan(&spelled);
        let one_name = fs::symlink_metadata(spelled.join(format!("{decomposed}.meta"))).is_ok();
        let stored = (fs::read_dir(&spelled).unwrap())
            .any(|entry| entry.unwrap().file_name() == *format!("{decomposed}.meta"));
        let asset = &found.assets[0];
        assert_eq!(asset.path, decomposed);
        if stored {
            let named = matches!(asset.meta, Some(Ok(_))) && asset.misnamed.is_none();
            assert!(named, "named alike: {asset:?}");
        } else if one_name {
            let Some(Err(failure)) = &asset.meta else {
                panic!("misnamed: {asset:?}");
            };
            assert_eq!(failure.code, "asset.meta_case", "{failure:?}");
            assert_eq!(asset.misnamed, Some(format!("{composed}.meta")));
            assert!(found.orphans.is_empty(), "{:?}", found.orphans);
        } else {
            assert_eq!((&asset.meta, &asset.misnamed), (&None, &None));
            assert_eq!(found.orphans[0].path, format!("{composed}.meta"));
        }

        // Two assets named alike but for case, where the file system tells them apart.
        fs::create_dir_all(&cased).unwrap();
        for name in ["CASE.png", "Case.png"] {
            fs::write(cased.join(name), "").unwrap();
        }
        fs::write(cased.join("case.png.meta"), STONE).unwrap();
        let found = scan(&cased);
        if found.assets.len() == 2 {
            let misnamed = found.assets.iter().map(|asset| asset.misnamed.as_deref());
            let first = [Some("case.png.meta"), None];
            assert_eq!(misnamed.collect::<Vec<_>>(), first);
            assert_eq!(found.assets[1].meta, None);
        }
        let _ = fs::remove_dir_all(&root);
    }
}
