//! Assets' ID files (`<file>.meta`) and the scan that finds them.
//!
//! An ID file sits beside each texture, model, font, prefab and UI under a game's asset root. It
//! names the asset beyond its file's name. See ARCHITECTURE.md's Project state.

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

pub use gg_sha256::sha256;
use serde::{Deserialize, Serialize};

use crate::codes;
use crate::{Failure, Project, UNBUILT};

/// An asset's ID: a 64-bit number, never 0.
///
/// It's written as 16 lowercase hex digits, like an entity's ID, such as `5f3c9a1e07b2d846`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId(NonZeroU64);

impl AssetId {
    /// Draws an ID at random from `RandomState`.
    ///
    /// std seeds `RandomState`'s keys from the OS, the same way a world's seed is drawn. The ID is
    /// drawn again until its text holds one of `a`, `b`, `c`, `d` and `f`. So it never reads as a
    /// JSON number (digits and an exponent's `e`), because `gg set` reads a value as JSON first.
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

/// Parses an ID exactly as `Display` writes one, so each ID has one text.
///
/// That text is 16 lowercase hex digits, not all zero. Text of only digits parses too.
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
            Failure::new(codes::ASSET_BAD_ID, message)
        })
    }
}

/// What an asset is, by its file's extension in any case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetKind {
    /// `.png`, `.jpg`, `.jpeg` or `.hdr`, which `Context::add_texture` loads.
    Texture,
    /// glTF, `.gltf` or `.glb`, or shapes in Luau, `.model`, which `Context::add_model` loads.
    Model,
    /// TrueType or OpenType, `.ttf` or `.otf`, or a pixel font drawn as text, `.font`, which
    /// `Context::add_font` loads.
    Font,
    /// `.prefab`, a scene of one subtree, which `Context::add_prefab` loads.
    Prefab,
    /// `.ui`, a tree of named nodes, which `Context::add_ui` loads.
    Ui,
}

/// The kinds by their API names, the values `assets`' `kind` takes.
pub const KINDS: [&str; 5] = ["texture", "model", "font", "prefab", "ui"];

impl AssetKind {
    /// The kind of the file at `path`, by its extension in any case.
    ///
    /// `None` for any other file, such as a shader, a scene or an ID file.
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" | "jpg" | "jpeg" | "hdr" => Some(Self::Texture),
            "gltf" | "glb" | "model" => Some(Self::Model),
            "ttf" | "otf" | "font" => Some(Self::Font),
            "prefab" => Some(Self::Prefab),
            "ui" => Some(Self::Ui),
            _ => None,
        }
    }
}

/// File extensions of recorded audio formats the engine decodes.
pub const AUDIO_EXTENSIONS: &[&str] = &["wav", "ogg", "flac", "mp3"];

/// File extensions of sound files, covering recorded audio and `.sound` patches.
pub const SOUND_EXTENSIONS: &[&str] = &["wav", "ogg", "flac", "mp3", "sound"];

/// Whether `path`'s extension matches one of `extensions`, ignoring ASCII case.
pub fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    extensions
        .iter()
        .any(|&wanted| ext.eq_ignore_ascii_case(wanted))
}

/// An asset's ID file, `<file>.meta` beside it.
///
/// It's canonical RON, a part to a line, as [`text`](Self::text) writes it: `(`,
/// `    id: "5f3c9a1e07b2d846",`, `)`.
///
/// - `id` is required.
/// - Import settings follow it. Each takes its default where a file leaves it out, and the text
///   names only those that aren't their default.
/// - A part this engine doesn't know, such as a newer engine's setting or a misspelt one, is kept
///   in [`unknown`](Self::unknown). So the ID still reads, and a rewrite keeps the part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub id: AssetId,
    /// A texture's: whether a package keeps its texels exactly, as RGBA8, instead of compressing
    /// them to BC7. BC7 moves a few levels of a block of 4 by 4 texels with several colors, which
    /// pixel art and data drawn as colors can't take. It costs 4 times BC7's bytes before
    /// supercompression. Default `false`.
    ///
    /// A run keeps them too, unless they're a sheet's. It gives any other texture's transparent
    /// texels the colors of visible ones near them, or black would rim soft edges.
    pub exact: bool,
    /// The parts this engine doesn't know, in the file's order: each one's name and its value's
    /// text, as the file gives them.
    ///
    /// This engine can't honour them. A development run warns of them (`asset.meta_unknown`), and
    /// the cooker and [`Scan::assert_committed`] refuse them. [`text`](Self::text) writes them back
    /// after the parts it knows.
    pub unknown: Vec<(String, String)>,
}

impl Meta {
    /// The extension an ID file adds to its asset's name.
    pub const EXTENSION: &str = "meta";

    /// The parts this engine knows.
    const KNOWN: [&str; 2] = ["id", "exact"];

    /// An ID file holding `id`, its import settings their defaults.
    pub fn new(id: AssetId) -> Self {
        Self {
            id,
            exact: false,
            unknown: Vec::new(),
        }
    }

    /// The names of [`unknown`](Self::unknown)'s parts as a list in a sentence, such as
    /// `` `mipmaps` and `filter` ``; for warnings.
    pub fn unknown_names(&self) -> String {
        let names: Vec<String> = (self.unknown.iter())
            .map(|(name, _)| format!("`{name}`"))
            .collect();
        match names.split_last() {
            None => String::new(),
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        }
    }

    /// The ID file of the asset at `asset`: its path with `.meta` after, such as `stone.png.meta`.
    pub fn path(asset: &Path) -> PathBuf {
        asset.with_added_extension(Self::EXTENSION)
    }

    /// Reads an ID file's text, skipping a byte-order mark like some Windows editors write.
    ///
    /// A part it doesn't know goes in [`unknown`](Self::unknown), whatever its value, so the ID
    /// reads beside a newer engine's settings.
    ///
    /// Fails with `asset.bad_meta`:
    ///
    /// - for text that isn't an ID file's RON, such as one with no `id`, a part given twice, or a
    ///   known part's value of the wrong kind; the message starts with the line and column where
    ///   ron stopped;
    /// - for an `id` that isn't an ID; the message names `id`.
    pub fn parse(text: &str) -> Result<Self, Failure> {
        /// An ID file's parts before its ID is checked. ron reads each other part's value and
        /// passes over it.
        ///
        /// It's named after the type it reads, because ron's messages name it.
        #[derive(Deserialize)]
        #[serde(rename = "Meta")]
        struct Read {
            id: String,
            #[serde(default)]
            exact: bool,
        }
        // ron's whitespace isn't Unicode's, so a byte-order mark would stop it at 1:1.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let read: Read = ron::from_str(text).map_err(|error| {
            let at = error.span.end;
            let message = format!("{}:{}: {}", at.line, at.col, error.code);
            Failure::new(codes::ASSET_BAD_META, message)
        })?;
        let id = read.id.parse().map_err(|failure: Failure| {
            Failure::new(codes::ASSET_BAD_META, format!("`id`: {}", failure.message))
        })?;
        let parts = parts(text).map_err(|why| {
            Failure::new(
                codes::ASSET_BAD_META,
                format!("its parts can't be told apart: {why}"),
            )
        })?;
        let unknown = (parts.into_iter())
            .filter(|(name, _)| {
                let name = name.strip_prefix("r#").unwrap_or(name);
                !Self::KNOWN.contains(&name)
            })
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        Ok(Self {
            id,
            exact: read.exact,
            unknown,
        })
    }

    /// Reads the ID file at `path`, like [`parse`](Self::parse).
    ///
    /// Fails with `asset.bad_meta` if the file can't be read, or as `parse` fails. The message
    /// doesn't name the file, because its caller names it by its path from the asset root.
    pub fn read(path: &Path) -> Result<Self, Failure> {
        let text = fs::read_to_string(path).map_err(|error| {
            Failure::new(codes::ASSET_BAD_META, format!("it can't be read: {error}"))
        })?;
        Self::parse(&text)
    }

    /// Its canonical text, which reads back unchanged.
    ///
    /// The text has a part to a line, four spaces to a level, a comma after each part, lines
    /// ending in `\n`, and no byte-order mark. The [`unknown`](Self::unknown) parts come last, in
    /// their order, each value's text as the file gave it. So a rewrite drops no part a newer
    /// engine wrote, though it may move it after the parts this engine knows.
    pub fn text(&self) -> String {
        let mut text = format!("(\n    id: \"{}\",\n", self.id);
        if self.exact {
            text.push_str("    exact: true,\n");
        }
        for (name, value) in &self.unknown {
            text.push_str(&format!("    {name}: {value},\n"));
        }
        text.push_str(")\n");
        text
    }
}

/// Each part of `text`, a struct's RON that ron reads as a [`Meta`], in order: its name as
/// written, such as `exact` or `r#type`, and its value's text.
///
/// ron itself finds where each name and value ends, and passes over the whitespace and comments
/// between them. So any value ron reads keeps its text whole, comments inside it too.
///
/// Fails, saying why, where the text isn't a struct's parts, which ron's read refused already.
fn parts(text: &str) -> Result<Vec<(&str, &str)>, String> {
    use ron::{Deserializer, Options};
    use serde::de::{Deserializer as _, IgnoredAny};

    /// What follows the whitespace and comments at `rest`'s start.
    fn skip<'t>(rest: &'t str, options: &Options) -> Result<&'t str, String> {
        let reading = Deserializer::from_str_with_options(rest, options);
        Ok(reading.map_err(|error| error.to_string())?.remainder())
    }
    /// What follows the name, or else the value, at `rest`'s start.
    fn after<'t>(rest: &'t str, options: &Options, name: bool) -> Result<&'t str, String> {
        let mut reading = Deserializer::from_str_with_options(rest, options)
            .map_err(|error| error.to_string())?;
        let read = match name {
            true => (&mut reading).deserialize_identifier(IgnoredAny),
            false => IgnoredAny::deserialize(&mut reading),
        };
        read.map_err(|error| error.to_string())?;
        Ok(reading.remainder())
    }

    let first = Deserializer::from_str(text).map_err(|error| error.to_string())?;
    let options = &Options::default().with_default_extension(first.extensions());
    let mut rest = first.remainder();
    // The struct's name, `Meta`, which may be left out.
    if !rest.starts_with('(') {
        rest = skip(after(rest, options, true)?, options)?;
    }
    rest = rest.strip_prefix('(').ok_or("no `(` opens its parts")?;
    let mut parts = Vec::new();
    loop {
        rest = skip(rest, options)?;
        if rest.starts_with(')') {
            return Ok(parts);
        }
        let end = after(rest, options, true)?;
        let name = &rest[..rest.len() - end.len()];
        rest = skip(end, options)?;
        rest = rest
            .strip_prefix(':')
            .ok_or_else(|| format!("no `:` after `{name}`"))?;
        rest = skip(rest, options)?;
        let end = after(rest, options, false)?;
        parts.push((name, rest[..rest.len() - end.len()].trim_end()));
        rest = skip(end, options)?;
        match rest.strip_prefix(',') {
            Some(after) => rest = after,
            None if rest.starts_with(')') => {}
            None => return Err(format!("no `,` or `)` after `{name}`'s value")),
        }
    }
}

/// When a file last changed and its length, as its folder's listing gives them.
///
/// A stamp tells that the file changed.
pub type Stamp = (SystemTime, u64);

/// What [`scan`] found under an asset root, each list in path order.
///
/// It equals another scan's result while nothing it lists changed between the two scans.
#[derive(Debug, Default, PartialEq)]
pub struct Scan {
    /// The textures, models, fonts, prefabs and UIs.
    pub assets: Vec<Scanned>,
    /// The ID files whose assets aren't there.
    pub orphans: Vec<Orphan>,
    /// What the scan couldn't take.
    pub unread: Vec<Unread>,
}

impl Scan {
    /// Checks that each asset has an ID file of its own beside it, and that nothing is left over:
    /// the check a game's tests make of its committed assets.
    ///
    /// # Panics
    ///
    /// - An asset has no ID file, or one that doesn't hold an ID.
    /// - An ID file holds parts this engine doesn't know ([`Meta::unknown`]).
    /// - Two assets' ID files hold the same ID.
    /// - An ID file's asset is gone, or the scan couldn't take a file.
    #[doc(hidden)]
    pub fn assert_committed(&self) {
        let mut ids = HashSet::new();
        for asset in &self.assets {
            let path = &asset.path;
            match &asset.meta {
                Some(Ok(meta)) => {
                    let id = meta.id;
                    assert!(ids.insert(id), "{path}.meta holds {id}, another asset's ID");
                    assert!(
                        meta.unknown.is_empty(),
                        "{path}.meta holds settings this engine doesn't know: {}",
                        meta.unknown_names()
                    );
                }
                Some(Err(failure)) => panic!("{path}'s ID file: {}: {failure}", failure.code),
                None => panic!(
                    "{path} has no ID file, {path}.meta: a run that serves the tool API writes it; \
                     commit it beside its file"
                ),
            }
        }
        assert!(self.orphans.is_empty(), "{:?}", self.orphans);
        assert!(self.unread.is_empty(), "{:?}", self.unread);
    }
}

/// An asset [`scan`] found.
///
/// It holds:
///
/// - its path from the root, `/` between parts, such as `assets/stone.png`;
/// - the file, as the scan reached it;
/// - its stamp, `None` if its listing gave none;
/// - its kind;
/// - its ID file: `None` if there's none, or what it holds, or why it doesn't hold an ID.
///
/// The reason is `asset.bad_meta` for an ID file that doesn't read or isn't a regular file. It is
/// `asset.meta_case` for a misnamed one (see [`scan`]). `misnamed` gives the misnamed file's path
/// from the root.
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
/// A link or a folder of the asset's name may be there, but the scan doesn't take those. It holds:
///
/// - the path from the root, such as `assets/gone.png.meta`;
/// - the file, as the scan reached it;
/// - its asset's kind;
/// - what it holds, or why it doesn't read.
#[derive(Debug, PartialEq)]
pub struct Orphan {
    pub path: String,
    pub file: PathBuf,
    pub kind: AssetKind,
    pub meta: Result<Meta, Failure>,
}

/// What the scan couldn't take, by its path from the root, and why.
///
/// It's a folder the scan couldn't list, `.` for the root. Or it's an entry the scan skips,
/// because its name isn't Unicode or the scan couldn't tell its type.
#[derive(Debug, PartialEq)]
pub struct Unread {
    pub path: String,
    pub error: String,
}

/// Scans the asset root `root` for assets and their ID files.
///
/// It looks in every folder under `root` except:
///
/// - those starting `.`;
/// - those named `target`;
/// - at its top, [`UNBUILT`]'s, which a package's root holds;
/// - `art` beside a project's manifest, whose recipes and models are what its art is made from.
///
/// It never goes through a link. It finds each ID file by its exact name. Asking the file system
/// instead would answer differently on Windows' and macOS's file systems, which ignore case, than
/// on Linux's.
///
/// An asset without an ID file of its exact name takes a misnamed one beside it, if there is one.
/// The misnamed one differs from the asset's name only in case. Or else, on Unix, the file system
/// finds it by the ID file's exact name, because macOS's file system finds a name in either
/// Unicode form. Each misnamed ID file belongs to the first such asset by name.
pub fn scan(root: &Path) -> Scan {
    let mut scan = Scan::default();
    // Each folder still to scan, and its path from the root, `""` for the root itself.
    let mut folders = vec![(root.to_owned(), String::new())];
    while let Some((dir, at)) = folders.pop() {
        let Some(entries) = entries(&dir, &at, &mut scan.unread) else {
            continue;
        };
        let sources = at.is_empty() && entries.contains_key(Project::FILE);
        // Each ID file, its extension in any case, by its lowercase name, except those named
        // exactly for an entry beside them. An asset without its own ID file finds one whose name
        // differs from its own only in case.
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
                    codes::ASSET_BAD_META,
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
                        Err(Failure::new(codes::ASSET_META_CASE, message))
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
            if entry == Entry::Folder && !unbuilt(&at, name) && !(sources && name == RECIPES) {
                folders.push((dir.join(name), join(&at, name)));
            }
        }
    }
    scan.assets.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    scan.orphans.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    scan.unread.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    scan
}

/// A regular file [`files`] found.
///
/// It holds its path from the root, `/` between parts, such as `sounds/dash.wav`, and the file, as
/// the walk reached it.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub path: String,
    pub file: PathBuf,
}

/// Every regular file under the asset root `root`, in path order, and what the walk couldn't take.
///
/// The walk goes through the folders [`scan`] goes through, and reports what it couldn't take the
/// way `scan` does. `tools/cook` picks a game's package from these files.
pub fn files(root: &Path) -> (Vec<Found>, Vec<Unread>) {
    let (mut found, mut unread) = (Vec::new(), Vec::new());
    let mut folders = vec![(root.to_owned(), String::new())];
    while let Some((dir, at)) = folders.pop() {
        let Some(entries) = entries(&dir, &at, &mut unread) else {
            continue;
        };
        let sources = at.is_empty() && entries.contains_key(Project::FILE);
        for (name, &entry) in &entries {
            match entry {
                Entry::File(_) => found.push(Found {
                    path: join(&at, name),
                    file: dir.join(name),
                }),
                Entry::Folder if !unbuilt(&at, name) && !(sources && name == RECIPES) => {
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

/// Whether [`scan`] and [`files`] reach the file at `path` from the asset root `root`, by its names.
///
/// It holds when no name is hidden and no folder is one they skip as built. Then an asset a game
/// writes there is in the next scan and in its package. They never go through a link. Looking for
/// a link on the way is the caller's job, because a path the disk resolved has none.
pub fn reached(root: &Path, path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let (_, folders) = parts.split_last().expect("a split gives a part at least");
    let sources = folders.first() == Some(&RECIPES) && root.join(Project::FILE).is_file();
    !sources
        && !parts.iter().any(|part| hidden(part.as_bytes()))
        && !(folders.iter().enumerate()).any(|(at, name)| unbuilt(&parts[..at].join("/"), name))
}

/// The folder of a project's recipes, beside its manifest.
const RECIPES: &str = "art";

/// Whether a scan skips the folder `name` as built.
///
/// `name` is in the folder at `at` from the root, `""` for the root. A scan skips every `target`,
/// and at the top [`UNBUILT`]'s.
fn unbuilt(at: &str, name: &str) -> bool {
    name == "target" || (at.is_empty() && UNBUILT.contains(&name))
}

/// Whether an entry, folder or file, is hidden: its name starts with `.`. A scan skips it.
fn hidden(name: &[u8]) -> bool {
    name.starts_with(b".")
}

/// What a folder's entry is, as its listing tells without following links.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// A file with its stamp, `None` if the listing gave none.
    File(Option<Stamp>),
    Folder,
    /// A link to a folder or a file, which the scan never goes through. On Windows, a junction
    /// too.
    Link,
    /// Anything else, such as a FIFO or a device. The scan never opens it.
    Other,
}

/// The entries of folder `dir` by name, except those starting `.`.
///
/// `dir` is at `at` from the root, `""` for the root. Returns `None` if the folder can't be
/// listed. Each entry the scan can't take goes in `unread`, and so does the folder if it can't be
/// listed.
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
            // Names that don't round-trip can't be kept apart once made lossy. A scene couldn't
            // name such a file anyway.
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
            // Windows' listing gives the metadata with the type. On Unix it's a stat that follows
            // no link.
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

/// Which of `candidates`, ID files in folder `dir`, the file system finds by the name `id_file`,
/// though the folder lists it spelled differently. macOS's file system ignores Unicode's forms, so
/// `café` composed finds `café` decomposed. The match is told by the file each name reaches,
/// which only Unix says. Elsewhere, `None`.
#[cfg(unix)]
fn spelled_otherwise<'n>(
    dir: &Path,
    id_file: &str,
    candidates: impl Iterator<Item = &'n str>,
) -> Option<&'n str> {
    use std::os::unix::fs::MetadataExt;
    let mut candidates = candidates.peekable();
    // One stat per asset without its ID file, and only when a misnamed one is beside it.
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

/// The name of the file whose ID file `name` would be: `name` without its `.meta`, in any letter
/// case. `None` for a name that doesn't end in `.meta`.
fn stem(name: &str) -> Option<&str> {
    let path = Path::new(name);
    let meta =
        (path.extension()).is_some_and(|extension| extension.eq_ignore_ascii_case(Meta::EXTENSION));
    path.file_stem().and_then(OsStr::to_str).filter(|_| meta)
}

/// The path from the root of entry `name`, `/` between parts.
///
/// `name` is in the folder at `at`, `""` for the root.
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
            assert_eq!(failure.code, codes::ASSET_BAD_ID.as_str(), "{text:?}");
        }
    }

    /// A drawn ID's text has a letter other than `e`, so a JSON reader never takes it for a
    /// number, the way `gg set` would read a value.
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

    /// An ID file reads back from the text it writes. It also reads from what an editor may make
    /// of that text: one line, Windows' line breaks, or a byte-order mark before it.
    #[test]
    fn an_id_file_reads_and_writes_back_to_its_bytes() {
        let meta = Meta::new(id("5f3c9a1e07b2d846"));
        assert_eq!(meta.text(), STONE);
        let exact = Meta {
            exact: true,
            ..meta.clone()
        };
        let text = STONE.replace(",\n)", ",\n    exact: true,\n)");
        assert_eq!(exact.text(), text);
        assert_eq!(Meta::parse(&text), Ok(exact));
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

    /// An ID file's ID reads beside parts a newer engine wrote, whatever their values. Its text
    /// writes them back as the file gave them, after the parts this engine knows.
    #[test]
    fn an_id_file_keeps_its_id_and_the_parts_it_doesnt_know() {
        let unknown = STONE.replace("    id:", "    mipmaps: true,\n    id:");
        let read = Meta::parse(&unknown).expect("an ID beside a part it doesn't know");
        let part = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let mipmaps = Meta {
            unknown: vec![part("mipmaps", "true")],
            ..Meta::new(id("5f3c9a1e07b2d846"))
        };
        assert_eq!(read, mipmaps);
        assert_eq!(read.unknown_names(), "`mipmaps`");
        let text = STONE.replace(",\n)", ",\n    mipmaps: true,\n)");
        assert_eq!(read.text(), text);
        assert_eq!(Meta::parse(&text), Ok(mipmaps.clone()));
        assert_eq!(
            Meta::parse("(id:\"5f3c9a1e07b2d846\",mipmaps:true)"),
            Ok(mipmaps)
        );

        // Values of every kind ron reads, written by hand, comments and all.
        let text = "Meta( // a newer engine's
    filter: Nearest,
    id: \"5f3c9a1e07b2d846\",
    atlas: Some((
        cols: 4, // across
        rows: 2,
    )),
    exact: true,
    /* names */ names: [\"a, b\", \"c)\", r#\"d\"e\"#],
    r#type: 'x',
    sizes: {\"small\": (8, 8)},
    scale: -2.5e0 /* halved */ // last
)";
        let read = Meta::parse(text).expect("an ID beside parts it doesn't know");
        let atlas = "Some((\n        cols: 4, // across\n        rows: 2,\n    ))";
        let names = "[\"a, b\", \"c)\", r#\"d\"e\"#]";
        let expected = Meta {
            id: id("5f3c9a1e07b2d846"),
            exact: true,
            unknown: vec![
                part("filter", "Nearest"),
                part("atlas", atlas),
                part("names", names),
                part("r#type", "'x'"),
                part("sizes", "{\"small\": (8, 8)}"),
                part("scale", "-2.5e0"),
            ],
        };
        assert_eq!(read, expected);
        let names = "`filter`, `atlas`, `names`, `r#type`, `sizes` and `scale`";
        assert_eq!(read.unknown_names(), names);
        let rewritten = read.text();
        assert!(rewritten.starts_with("(\n    id: \"5f3c9a1e07b2d846\",\n    exact: true,\n"));
        assert!(
            rewritten.ends_with("    scale: -2.5e0,\n)\n"),
            "{rewritten}"
        );
        assert_eq!(Meta::parse(&rewritten), Ok(expected), "{rewritten}");
    }

    #[test]
    fn an_id_file_refuses_what_it_cant_be() {
        let refused = |text: &str| Meta::parse(text).expect_err(text);
        let upper = STONE.replace("5f3c9a1e07b2d846", "5F3C9A1E07B2D846");
        let twice = STONE.replace(",\n)", ",\n    exact: true,\n    exact: false,\n)");
        let kind = STONE.replace(",\n)", ",\n    exact: 1,\n)");
        let cases = [
            ("(\n)\n", "id"),
            (&*upper, "id"),
            (&*twice, "exact"),
            (&*kind, "3:"),
        ];
        for (text, named) in cases {
            let failure = refused(text);
            assert_eq!(failure.code, codes::ASSET_BAD_META.as_str());
            assert!(failure.message.contains(named), "{failure:?}");
        }
        let syntax = refused("(id = \"5f3c9a1e07b2d846\")\n");
        assert_eq!(syntax.code, codes::ASSET_BAD_META.as_str());
        assert!(syntax.message.starts_with("1:"), "{syntax:?}");
        let unclosed = refused("(id: \"5f3c9a1e07b2d846\", mipmaps: (true,)\n");
        assert_eq!(unclosed.code, codes::ASSET_BAD_META.as_str());
        let unread = Meta::read(Path::new("no such folder/stone.png.meta")).unwrap_err();
        assert_eq!(unread.code, codes::ASSET_BAD_META.as_str());
        assert!(unread.message.starts_with("it can't be read"), "{unread:?}");
    }

    /// A game's check of its committed assets refuses a setting this engine can't honour, as the
    /// cooker does.
    #[test]
    #[should_panic(expected = "a.png.meta holds settings this engine doesn't know: `mipmaps`")]
    fn committed_id_files_hold_only_what_the_engine_knows() {
        let root = std::env::temp_dir().join(format!("gg-api-committed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.png"), "").unwrap();
        let text = STONE.replace(",\n)", ",\n    mipmaps: false,\n)");
        fs::write(root.join("a.png.meta"), text).unwrap();
        let found = scan(&root);
        let _ = fs::remove_dir_all(&root);
        found.assert_committed();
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
            ("fonts/pixel.font", AssetKind::Font),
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

    #[test]
    fn audio_and_sound_extensions_match_ignoring_ascii_case() {
        for ext in AUDIO_EXTENSIONS {
            assert!(SOUND_EXTENSIONS.contains(ext), "{ext}");
        }
        assert!(SOUND_EXTENSIONS.contains(&"sound"));
        assert!(!AUDIO_EXTENSIONS.contains(&"sound"));

        for path in [
            "hit.wav",
            "sounds/hit.WAV",
            "music/loop.Ogg",
            "voice.FLAC",
            "track.Mp3",
        ] {
            let path = Path::new(path);
            assert!(has_extension(path, AUDIO_EXTENSIONS), "{path:?}");
            assert!(has_extension(path, SOUND_EXTENSIONS), "{path:?}");
        }
        for path in ["zap.sound", "sounds/zap.SOUND"] {
            let path = Path::new(path);
            assert!(!has_extension(path, AUDIO_EXTENSIONS), "{path:?}");
            assert!(has_extension(path, SOUND_EXTENSIONS), "{path:?}");
        }
        for path in ["hit.wav.meta", "logo.png", "wav", "sounds/hit", ""] {
            let path = Path::new(path);
            assert!(!has_extension(path, SOUND_EXTENSIONS), "{path:?}");
        }
        assert!(!has_extension(Path::new("hit.wav"), &[]));
    }

    /// A scan lists each asset with what its ID file holds, or why it doesn't, and the ID files
    /// left without their assets. It lists nothing in hidden folders, `target`s, or a package's
    /// own tests, benches and examples. It never goes through a link. `reached` agrees by a path's
    /// names.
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
        write("assets/case.png.meta", &Meta::new(case).text());
        write("assets/gone.png.meta", &Meta::new(gone).text());
        // An ID file beside a folder of its asset's name. The folder isn't its asset.
        fs::create_dir_all(root.join("assets/dir.png")).unwrap();
        write("assets/dir.png.meta", &Meta::new(dir).text());
        write("models/truck.glb", "");
        write("models/tree.gltf", "");
        fs::create_dir_all(root.join("models/tree.gltf.meta")).unwrap();
        write("ui/title.otf", "");
        write("notes.meta", "notes");
        write("shaders/a.slang", "");
        // A project's own folder holds its recipes, which aren't assets.
        const SKIPPED: [&str; 5] = ["target", "sub/target", "tests", ".hidden", "art"];
        write(Project::FILE, "");
        for skipped in SKIPPED {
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
            (
                "assets/Case.png",
                Texture,
                code(codes::ASSET_META_CASE.as_str()),
            ),
            (
                "assets/bad.png",
                Texture,
                code(codes::ASSET_BAD_META.as_str()),
            ),
            ("assets/new.jpg", Texture, None),
            ("assets/stone.png", Texture, stone),
            (
                "models/tree.gltf",
                Model,
                code(codes::ASSET_BAD_META.as_str()),
            ),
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
            "project.ron",
            "shaders/a.slang",
            "sub/tests/y.png",
            "ui/title.otf",
        ];
        assert_eq!(paths, walked);
        // What they reach, by only the names on the way, as a game that saves an asset asks.
        assert!(paths.iter().all(|path| reached(&root, path)), "{paths:?}");
        for skipped in SKIPPED {
            let path = format!("{skipped}/x.png");
            assert!(!reached(&root, &path), "{path}");
        }
        assert!(!reached(&root, ".x.png") && reached(&root, "sub/tests/y.png"));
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
        let beside_folder = ("assets/dir.png.meta", Texture, Ok(Meta::new(dir)));
        let orphan = ("assets/gone.png.meta", Texture, Ok(Meta::new(gone)));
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

    /// An ID file named for its asset in another Unicode form depends on the file system.
    ///
    /// - Where the file system treats the two as one name (APFS), it's its asset's, misnamed.
    /// - Where the file system doesn't (Linux's), it's an orphan.
    /// - Where the file system stores names decomposed (HFS+, macOS's exFAT), the two are one.
    ///
    /// An ID file named for two assets that differ only in case is the first asset's.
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
            assert_eq!(failure.code, codes::ASSET_META_CASE.as_str(), "{failure:?}");
            assert_eq!(asset.misnamed, Some(format!("{composed}.meta")));
            assert!(found.orphans.is_empty(), "{:?}", found.orphans);
        } else {
            assert_eq!((&asset.meta, &asset.misnamed), (&None, &None));
            assert_eq!(found.orphans[0].path, format!("{composed}.meta"));
        }

        // Two assets whose names differ only in case, where the file system tells them apart.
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
