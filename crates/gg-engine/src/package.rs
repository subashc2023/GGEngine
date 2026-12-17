//! A game's package: the files under its project's asset root that its runs read, in one file.
//!
//! `tools/cook` writes it (see its root), and a build without `dev` runs from it. A file is cooked
//! in two cases:
//!
//! - the engine would otherwise make something of it as it loads (a shader's SPIR-V);
//! - it draws faster cooked (a compressed texture, a model's optimized meshes).
//!
//! A font goes as its file, checked as a run reads it, because glyphs bake as text first draws
//! them.
//!
//! [`Files`] is where a run reads the files: its package or the disk.
//!
//! The format, every number little-endian:
//!
//! ```text
//! header   64 bytes: "GGPK", the version (12), the number of entries, the string table's length,
//!          then the asset root's path and the start scene's, each from the project's directory,
//!          the project's relay, its UIs' theme's path from the asset root, its identifier, and its
//!          fallback fonts' paths from the asset root, `\n` between them, as its manifest gives
//!          them, each its start and length in the string table, all but the asset root's 0 long
//!          for none
//! entries  40 bytes each, in the order of their paths' bytes: an ID (0 for none), the offset and
//!          length of its data, its length once read, its path's start in the string table, its
//!          path's length (16 bits), its kind and its codec (8 bits each)
//! strings  the paths, UTF-8, `/` between their parts
//! data     each entry's, at an offset that's a multiple of 16
//! ```
//!
//! Codec 0 is data as it is, whose two lengths are one. Codec 1 is data compressed by zstd. The
//! writer compresses an entry that gets an eighth smaller or more. Fonts, meshes and text do.
//! Textures, music and models made mostly of textures don't. Each entry is compressed by itself, so
//! a run reads one without the others.
//!
//! Offsets are from the file's start and point nowhere else, so the file could be mapped into
//! memory. A run reads the file at those offsets instead. Mapping a file is unsafe where another
//! process may change it, and an error reading a mapped page ends the process.
//!
//! A package can be a stranger's. So a run checks the table whole as it opens one, and an entry
//! decompresses to the length the table gives or fails.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gg_core::{Error, Result};

use crate::codes;
use crate::{dirs, jobs};

const MAGIC: &[u8; 4] = b"GGPK";
/// The format's version.
///
/// It changes whenever the format changes, or what an entry of some kind holds (a font's, a cooked
/// model's). It is 13 since a cooked model's materials hold their specular factor.
const VERSION: u32 = 13;
const HEADER: usize = 64;
const ENTRY: usize = 40;
/// Each entry's data starts at a multiple of this, so mapped data is aligned for any of the GPU's
/// types.
const ALIGN: u64 = 16;
/// The zstd level of compressed entries: the highest short of the ultra levels, which take far more
/// memory. Only the cooker waits for it.
const LEVEL: i32 = 19;
/// The most bytes a compressed entry may decompress to, so that a small package can't have a run
/// take all its memory. A larger entry is stored as it is.
const MOST_DECOMPRESSED: u64 = 1 << 30;

/// What an entry holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The file as it is under the asset root, such as a texture's PNG or a scene's text.
    File,
    /// A font's file, baked like [`Context::add_font`](crate::Context::add_font) does.
    Font,
    /// A game's shader, compiled to SPIR-V like
    /// [`Context::add_shader`](crate::Context::add_shader) does.
    Shader,
    /// A texture's PNG or JPEG compressed to BC7 in KTX2.
    ///
    /// It has the one level [`Context::add_texture`](crate::Context::add_texture) gives a texture.
    /// See [`decode_ktx2`](crate::image::decode_ktx2).
    Texture,
    /// A model's glTF file and the files it names, like
    /// [`Context::add_model`](crate::Context::add_model) reads them.
    ///
    /// It holds optimized meshes, levels of detail and compressed images (see gg-engine's `cooked`
    /// module).
    Model,
    /// A baked sheet's `.sheet`, as the [`SheetCells`](crate::cook::SheetCells) a run draws by.
    Sheet,
}

impl Kind {
    fn byte(self) -> u8 {
        match self {
            Self::File => 0,
            Self::Font => 1,
            Self::Shader => 2,
            Self::Texture => 3,
            Self::Model => 4,
            Self::Sheet => 5,
        }
    }

    fn of(byte: u8) -> Option<Self> {
        Some(match byte {
            0 => Self::File,
            1 => Self::Font,
            2 => Self::Shader,
            3 => Self::Texture,
            4 => Self::Model,
            5 => Self::Sheet,
            _ => return None,
        })
    }

    /// What the kind is, in words, for errors.
    fn words(self) -> &'static str {
        match self {
            Self::File => "a file",
            Self::Font => "a font's file",
            Self::Shader => "a compiled shader",
            Self::Texture => "a compressed texture",
            Self::Model => "a cooked model",
            Self::Sheet => "a sheet's cooked description",
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    path: Box<str>,
    id: u64,
    offset: u64,
    /// The length of its data in the file.
    stored: u64,
    /// Its length once read, which is `stored` unless it's compressed.
    len: u64,
    kind: Kind,
    zstd: bool,
}

/// A game's package, opened: its table, read whole, and its file, with data read on request.
#[derive(Debug)]
pub(crate) struct Package {
    file: File,
    /// Where it was opened from, for errors.
    path: PathBuf,
    /// In path order.
    entries: Vec<Entry>,
    /// Each entry's index by ID, for those with one.
    by_id: BTreeMap<u64, usize>,
    /// The asset root's path from the project's directory, `/` between parts.
    assets: Box<str>,
    /// The start scene's path from the project's directory.
    start: Option<Box<str>>,
    /// `host:port`.
    relay: Option<Box<str>>,
    /// The path of the UIs' theme from the asset root.
    theme: Option<Box<str>>,
    /// A folder's name on every OS.
    identifier: Option<Box<str>>,
    /// The paths of the fallback fonts from the asset root, first to last.
    fallback_fonts: Vec<Box<str>>,
}

impl Package {
    /// Opens the package at `path`, reading its table.
    ///
    /// # Errors
    ///
    /// - `package.unreadable`: the file can't be opened or read.
    /// - `package.bad`: the file isn't a package of this version, or its table doesn't hold
    ///   together. That covers an entry past the file's end, and a path that isn't UTF-8 or isn't
    ///   inside the asset root on every OS (like [`Writer::add`] refuses). It also covers paths out
    ///   of order or twice, an ID twice, a kind or codec this engine doesn't know, lengths its
    ///   codec can't have, and more fallback fonts than a manifest may name.
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let unreadable = |error: io::Error| {
            let message = format!("can't read the package {}", path.display());
            Error::new(codes::PACKAGE_UNREADABLE, message)
                .with_about(crate::assets::about_file(None, path))
                .with_source(error)
        };
        let bad = |problem: String| {
            let message = format!(
                "{} isn't a package this engine reads: {problem}",
                path.display()
            );
            Error::new(codes::PACKAGE_BAD, message)
                .with_about(crate::assets::about_file(None, path))
        };
        // Opened first with `O_NONBLOCK` on Unix so a FIFO never blocks, then checked via the open
        // handle to avoid TOCTOU between metadata and open.
        let file = open_nonblock(path).map_err(unreadable)?;
        let metadata = file.metadata().map_err(unreadable)?;
        if !metadata.is_file() {
            return Err(bad("it isn't a regular file".to_owned()));
        }
        let size = metadata.len();
        let mut header = [0; HEADER];
        if size < HEADER as u64 {
            return Err(bad(format!("it's {size} bytes, shorter than a header")));
        }
        read_at(&file, 0, &mut header).map_err(unreadable)?;
        if &header[..4] != MAGIC {
            return Err(bad("it doesn't begin with GGPK".to_owned()));
        }
        let version = u32_at(&header, 4);
        if version != VERSION {
            return Err(bad(format!("it's of version {version}, not {VERSION}")));
        }
        let count = u64::from(u32_at(&header, 8));
        let strings_len = u64::from(u32_at(&header, 12));
        let table_len = (count * ENTRY as u64) + strings_len;
        if HEADER as u64 + table_len > size {
            return Err(bad("its table runs past its end".to_owned()));
        }
        let table = read_len(&file, HEADER as u64, table_len).map_err(unreadable)?;
        let (rows, strings) = table.split_at(count as usize * ENTRY);
        let string = |start: u32, len: u64| -> std::result::Result<Box<str>, String> {
            let start = start as usize;
            let bytes = (strings.get(start..start + len as usize))
                .ok_or("a path runs past the string table")?;
            let text = std::str::from_utf8(bytes).map_err(|_| "a path isn't UTF-8")?;
            Ok(text.into())
        };
        let assets = string(u32_at(&header, 16), u64::from(u32_at(&header, 20))).map_err(bad)?;
        let optional = |at: usize| match u64::from(u32_at(&header, at + 4)) {
            0 => Ok(None),
            len => string(u32_at(&header, at), len).map(Some),
        };
        let start = optional(24).map_err(bad)?;
        let relay = optional(32).map_err(bad)?;
        let theme = optional(40).map_err(bad)?;
        let identifier = optional(48).map_err(bad)?;
        let fallback_fonts: Vec<Box<str>> = (optional(56).map_err(bad)?.iter())
            .flat_map(|fonts| fonts.split('\n'))
            .map(Box::from)
            .collect();
        if fallback_fonts.len() > crate::font::MOST_FALLBACK_FONTS {
            let most = crate::font::MOST_FALLBACK_FONTS;
            return Err(bad(format!("it names more than {most} fallback fonts")));
        }
        if fallback_fonts.iter().any(|font| !inside(font)) {
            return Err(bad(
                "a fallback font isn't a path inside the asset root".to_owned()
            ));
        }
        if identifier
            .as_deref()
            .is_some_and(|identifier| !dirs::is_folder_name(identifier))
        {
            return Err(bad("its identifier isn't a folder's name".to_owned()));
        }
        if relay.as_deref().is_some_and(|relay| !is_relay(relay)) {
            return Err(bad("its relay isn't a host:port".to_owned()));
        }
        if theme.as_deref().is_some_and(|theme| !inside(theme)) {
            return Err(bad(
                "its theme isn't a path inside the asset root".to_owned()
            ));
        }
        if !(&*assets == "." || inside(&assets))
            || start.as_deref().is_some_and(|start| !inside(start))
        {
            return Err(bad(
                "its asset root or its start scene isn't a path inside the project's directory"
                    .to_owned(),
            ));
        }
        let mut entries: Vec<Entry> = Vec::new();
        let mut by_id = BTreeMap::new();
        // Each entry keeps a copy of its path. Paths that shared bytes would come to far more than
        // the table, and the writer makes none.
        let mut unread = strings.len();
        for row in rows.as_chunks::<ENTRY>().0 {
            let id = u64_at(row, 0);
            let offset = u64_at(row, 8);
            let stored = u64_at(row, 16);
            let len = u64_at(row, 24);
            let path = string(u32_at(row, 32), u64::from(u16_at(row, 36))).map_err(bad)?;
            unread = (unread.checked_sub(path.len()))
                .ok_or_else(|| bad("its paths share their bytes".to_owned()))?;
            if !inside(&path) {
                return Err(bad(format!("`{path}` isn't a path inside the asset root")));
            }
            let kind = Kind::of(row[38])
                .ok_or_else(|| bad(format!("`{path}` is of a kind it doesn't know")))?;
            let (zstd, fits) = match row[39] {
                0 => (false, len == stored),
                1 => (true, len <= MOST_DECOMPRESSED),
                _ => {
                    return Err(bad(format!(
                        "`{path}` is compressed in a way it doesn't know"
                    )));
                }
            };
            if !fits {
                return Err(bad(format!(
                    "`{path}` can't come to {len} bytes from {stored}"
                )));
            }
            if !offset.is_multiple_of(ALIGN)
                || offset.checked_add(stored).is_none_or(|end| end > size)
            {
                return Err(bad(format!("`{path}`'s data isn't within it, aligned")));
            }
            if entries.last().is_some_and(|last| *last.path >= *path) {
                return Err(bad(format!("`{path}` is out of order, or there twice")));
            }
            if id != 0 && by_id.insert(id, entries.len()).is_some() {
                return Err(bad(format!("`{path}`'s ID, {id:016x}, is another's too")));
            }
            entries.push(Entry {
                path,
                id,
                offset,
                stored,
                len,
                kind,
                zstd,
            });
        }
        Ok(Self {
            file,
            path: path.to_owned(),
            entries,
            by_id,
            assets,
            start,
            relay,
            theme,
            identifier,
            fallback_fonts,
        })
    }

    /// The asset root's path, as the manifest gives it.
    pub(crate) fn assets(&self) -> &str {
        &self.assets
    }

    /// The start scene's path, as the manifest gives it, if any.
    pub(crate) fn start(&self) -> Option<&str> {
        self.start.as_deref()
    }

    /// The relay the game's own sessions meet through, as the manifest names it, if any.
    pub(crate) fn relay(&self) -> Option<&str> {
        self.relay.as_deref()
    }

    /// The path of the UIs' theme from the asset root, as the manifest gives it, if any.
    pub(crate) fn theme(&self) -> Option<&str> {
        self.theme.as_deref()
    }

    /// The game's identifier, as the manifest gives it, if any.
    pub(crate) fn identifier(&self) -> Option<&str> {
        self.identifier.as_deref()
    }

    /// The paths of the fallback fonts from the asset root, as the manifest gives them.
    pub(crate) fn fallback_fonts(&self) -> impl Iterator<Item = &str> {
        self.fallback_fonts.iter().map(|font| &**font)
    }

    /// Whether it holds any model.
    pub(crate) fn holds_models(&self) -> bool {
        self.entries.iter().any(|entry| entry.kind == Kind::Model)
    }

    fn entry(&self, path: &str) -> Option<&Entry> {
        let found = self
            .entries
            .binary_search_by(|entry| (*entry.path).cmp(path));
        found.ok().map(|at| &self.entries[at])
    }

    /// The ID of the entry at `path` from the asset root, if it's there and has one.
    pub(crate) fn id(&self, path: &str) -> Option<u64> {
        self.entry(path).map(|entry| entry.id).filter(|&id| id != 0)
    }

    /// The path from the asset root of the entry whose ID is `id`.
    pub(crate) fn path_of(&self, id: u64) -> Option<&str> {
        self.by_id.get(&id).map(|&at| &*self.entries[at].path)
    }

    /// Reads the entry of `kind` at `path` from the asset root, refusing entries larger than
    /// `most` bytes.
    ///
    /// # Errors
    ///
    /// - `NotFound`: the package hasn't `path`.
    /// - `InvalidData`: the entry is of another kind, is longer than `most`, or doesn't decompress
    ///   to its length.
    pub(crate) fn read(&self, path: &str, kind: Kind, most: u64) -> io::Result<Vec<u8>> {
        let Some(entry) = self.entry(path) else {
            let message = format!("the package {} hasn't `{path}`", self.path.display());
            return Err(io::Error::new(io::ErrorKind::NotFound, message));
        };
        if entry.kind != kind {
            let message = format!(
                "the package {} has `{path}` as {}, not {}",
                self.path.display(),
                entry.kind.words(),
                kind.words()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        if entry.len > most {
            let message = format!(
                "`{path}` in the package {} is {} bytes, past the {most}-byte limit",
                self.path.display(),
                entry.len
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        if !entry.zstd {
            return read_len(&self.file, entry.offset, entry.len);
        }
        let stored = read_len(&self.file, entry.offset, entry.stored)?;
        let expected = usize::try_from(entry.len).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "`{path}` in the package {} is {} bytes, past memory",
                    self.path.display(),
                    entry.len
                ),
            )
        })?;
        let decompress = || -> io::Result<Vec<u8>> {
            let mut from = zstd::stream::read::Decoder::with_buffer(&stored[..])?;
            // Level 19 uses at most an 8 MiB window (2^23); cap decoder memory to match.
            from.window_log_max(23)?;
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 64 << 10];
            while bytes.len() < expected {
                let left = expected - bytes.len();
                let want = left.min(chunk.len());
                let read = from.read(&mut chunk[..want])?;
                if read == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("ended at {} bytes", bytes.len()),
                    ));
                }
                if bytes.capacity() - bytes.len() < read {
                    let grow = bytes.len().max(read).min(left);
                    bytes.try_reserve_exact(grow)?;
                }
                bytes.extend_from_slice(&chunk[..read]);
            }
            // Past the whole entry there's nothing more.
            if from.read(&mut [0])? != 0 {
                return Err(io::Error::other("it goes on past them"));
            }
            Ok(bytes)
        };
        decompress().map_err(|error: io::Error| {
            let message = format!(
                "`{path}` in the package {} doesn't decompress to its {} bytes: {error}",
                self.path.display(),
                entry.len
            );
            io::Error::new(io::ErrorKind::InvalidData, message)
        })
    }

    /// The digest of the package file's bytes.
    ///
    /// Matches `crate::ecs::bytes_digest`, streaming the file in fixed 64 KiB chunks so a large
    /// package isn't loaded into memory whole. A session's hello names the run's build by it
    /// (see [`Build`](crate::net::Build)), so runs of other packages don't join.
    ///
    /// # Errors
    ///
    /// - `package.unreadable`: the file can't be read.
    pub(crate) fn digest(&self) -> Result<u64> {
        let unreadable = |error: io::Error| {
            let message = format!("can't read the package {}", self.path.display());
            Error::new(codes::PACKAGE_UNREADABLE, message)
                .with_about(crate::assets::about_file(None, &self.path))
                .with_source(error)
        };
        let len = self.file.metadata().map_err(unreadable)?.len();
        let mut digest = crate::ecs::BytesDigest::new(len);
        let mut buf = [0u8; 64 << 10];
        let mut offset = 0u64;
        while offset < len {
            let want = (len - offset).min(buf.len() as u64) as usize;
            read_at(&self.file, offset, &mut buf[..want]).map_err(unreadable)?;
            digest.update(&buf[..want]);
            offset += want as u64;
        }
        Ok(digest.finish())
    }
}

/// Where a run reads the files under its asset root: the disk, or its game's package.
///
/// In the package, each file is found by its path from `root` exactly as written, case and all. So
/// a package runs alike wherever it's copied and on every OS.
#[derive(Clone, Debug, Default)]
pub(crate) struct Files {
    package: Option<(Arc<Package>, PathBuf)>,
}

impl Files {
    pub(crate) fn package(package: Arc<Package>, root: PathBuf) -> Self {
        Self {
            package: Some((package, root)),
        }
    }

    pub(crate) fn packaged(&self) -> Option<&Package> {
        self.package.as_ref().map(|(package, _)| &**package)
    }

    /// The paths of the files the package holds, in the order of their paths' bytes.
    ///
    /// Each is joined to the root by [`under`]. The disk gives none.
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        let Some((package, root)) = &self.package else {
            return Vec::new();
        };
        let entries = package.entries.iter();
        entries.map(|entry| under(root, &entry.path)).collect()
    }

    /// Reads the first `most` bytes of the file at `path`, like [`dirs::read_file`].
    ///
    /// If the run reads a package, it reads the file from the package, as it is under the asset
    /// root.
    pub(crate) fn read(&self, path: &Path, most: u64) -> io::Result<Vec<u8>> {
        self.read_as(path, Kind::File, most)
    }

    /// Like [`read`](Self::read), but refuses a file on the disk that a link leads out of `folder`.
    ///
    /// This is because a model's buffers and images may not leave its folder. A package holds no
    /// links.
    pub(crate) fn read_within(&self, path: &Path, folder: &Path, most: u64) -> io::Result<Vec<u8>> {
        if self.package.is_none() {
            let (file, within) = (path.canonicalize()?, folder.canonicalize()?);
            if !file.starts_with(&within) {
                let message = format!(
                    "{} leads out of {} through a link, to {}",
                    path.display(),
                    folder.display(),
                    file.display()
                );
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
            }
        }
        self.read(path, most)
    }

    /// Reads the first `most` bytes of what the package holds of `kind` for the file at `path`.
    ///
    /// It reads like [`Package::read`]. Without a package, it reads the file from the disk as it
    /// is, at any `kind`.
    pub(crate) fn read_as(&self, path: &Path, kind: Kind, most: u64) -> io::Result<Vec<u8>> {
        match &self.package {
            None => dirs::read_file(path, most),
            Some((package, root)) => {
                let Some(within) = within(root, path) else {
                    let message = format!(
                        "{} is outside the asset root, {}, whose files alone the package holds",
                        path.display(),
                        root.display()
                    );
                    return Err(io::Error::new(io::ErrorKind::NotFound, message));
                };
                package.read(&within, kind, most)
            }
        }
    }

    /// The file at `path`, one file however the path is written.
    ///
    /// On the disk, it is the file [`assets::file_of`] resolves. In the package, it is the file's
    /// path from the root joined to the root, with `.` and `..` taken away as written. `None` for a
    /// path outside the root or one the package hasn't.
    ///
    /// [`assets::file_of`]: crate::assets::file_of
    pub(crate) fn file_of(&self, path: &Path) -> Option<PathBuf> {
        match &self.package {
            None => crate::assets::file_of(path),
            Some((package, root)) => {
                let within = within(root, path)?;
                package.entry(&within)?;
                Some(root.join(within))
            }
        }
    }

    /// The path from the asset root of the file at `path`, in the form the package names entries.
    ///
    /// `None` unless the run reads a package and the path is inside the root as written.
    pub(crate) fn within(&self, path: &Path) -> Option<String> {
        let (_, root) = self.package.as_ref()?;
        within(root, path)
    }
}

/// Whether `path`, `/` between parts, is inside the directory it's from on every OS.
///
/// It checks like a manifest's check. No part is empty, `.` or `..`, or holds `:` (a Windows
/// drive's), `\` (a separator there) or a control character.
pub(crate) fn inside(path: &str) -> bool {
    !(path.split('/')).any(|part| {
        matches!(part, "" | "." | "..")
            || part
                .chars()
                .any(|c| matches!(c, ':' | '\\') || c.is_control())
    })
}

/// Whether `address` is a relay's `host:port`, matching `gg_api::Project::check`.
fn is_relay(address: &str) -> bool {
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    let port = !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port > 0);
    let host = match host.strip_prefix('[').and_then(|ip| ip.strip_suffix(']')) {
        Some(ip) => ip.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && (host.chars()).all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        }
    };
    port && host
}

/// Opens `path` for reading without blocking on a FIFO on Unix.
fn open_nonblock(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        File::open(path)
    }
}

/// `path`, relative, `/` between parts, joined to `dir` a part at a time.
///
/// So separators are the OS's. `.` gives `dir`, like gg-api joins a manifest's paths.
pub(crate) fn under(dir: &Path, path: &str) -> PathBuf {
    let parts = path.split('/').filter(|&part| part != ".");
    parts.fold(dir.to_owned(), |under, part| under.join(part))
}

/// The path from `root` of the file at `path`, as written, `/` between parts.
///
/// This is how a package names its entries. Both paths are taken like the disk takes them: a
/// relative path is from the working directory. The disk isn't read, and `.` and `..` are taken
/// away as written. `None` for a path outside the root, or the root itself.
pub(crate) fn within(root: &Path, path: &Path) -> Option<String> {
    let (root, path) = (lexical(root)?, lexical(path)?);
    let parts = path.strip_prefix(root).ok()?.components();
    let parts: Option<Vec<&str>> = parts.map(|part| part.as_os_str().to_str()).collect();
    let parts = parts?;
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// `path` made absolute without reading the disk.
///
/// A relative path is from the working directory. `.` and `..` are taken away as written. `None`
/// if the working directory can't be had.
fn lexical(path: &Path) -> Option<PathBuf> {
    let mut lexical = PathBuf::new();
    for component in std::path::absolute(path).ok()?.components() {
        match component {
            Component::CurDir => {}
            // At the top, `..` is the top, like on the disk.
            Component::ParentDir => {
                lexical.pop();
            }
            component => lexical.push(component),
        }
    }
    Some(lexical)
}

/// `len` zeros to read into. An error, not an abort, if there's no memory for them, like
/// [`dirs::read_file`].
fn zeros(len: u64) -> io::Result<Vec<u8>> {
    let len = usize::try_from(len).map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

/// Reads `len` bytes of `file` from `offset`.
fn read_len(file: &File, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut bytes = zeros(len)?;
    read_at(file, offset, &mut bytes)?;
    Ok(bytes)
}

/// Reads `buf.len()` bytes of `file` from `offset`, without moving a cursor another read shares.
fn read_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            let read = std::os::windows::fs::FileExt::seek_read(
                file,
                &mut buf[done..],
                offset + done as u64,
            )?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            done += read;
        }
        Ok(())
    }
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}

/// `data` compressed by zstd, if that makes it an eighth smaller or more.
///
/// A quick level tells first, so data compressed already, which can be most of a package, doesn't
/// wait for the slow one.
fn compressed(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() as u64 > MOST_DECOMPRESSED {
        return None;
    }
    let at = |level| {
        let compressed = zstd::bulk::compress(data, level).ok()?;
        (compressed.len() <= data.len() / 8 * 7).then_some(compressed)
    };
    at(1)?;
    at(LEVEL)
}

/// A package like `tools/cook` makes it: built entry by entry, written whole.
#[derive(Debug, Default)]
pub struct Writer {
    assets: String,
    start: Option<String>,
    relay: Option<String>,
    theme: Option<String>,
    identifier: Option<String>,
    /// `\n` between them, as the header holds them; `None` for none.
    fallback_fonts: Option<String>,
    /// Each entry's ID (0 for none), kind and data, by path.
    entries: BTreeMap<String, (u64, Kind, Vec<u8>)>,
}

impl Writer {
    /// A package of a project whose asset root is `assets` from its directory, `/` between parts.
    ///
    /// It has the start scene `start` (a path in the same form) and `relay`, if the project's
    /// manifest has them.
    pub fn new(assets: &str, start: Option<&str>, relay: Option<&str>) -> Self {
        Self {
            assets: assets.to_owned(),
            start: start.map(str::to_owned),
            relay: relay.map(str::to_owned),
            theme: None,
            identifier: None,
            fallback_fonts: None,
            entries: BTreeMap::new(),
        }
    }

    /// Names the UIs' theme, by its path from the asset root, if the project's manifest does.
    #[must_use]
    pub fn theme(mut self, theme: Option<&str>) -> Self {
        self.theme = theme.map(str::to_owned);
        self
    }

    /// Names the game's identifier, if the project's manifest does.
    #[must_use]
    pub fn identifier(mut self, identifier: Option<&str>) -> Self {
        self.identifier = identifier.map(str::to_owned);
        self
    }

    /// Names the fallback fonts, by their paths from the asset root, as the project's manifest
    /// does.
    ///
    /// The manifest's checks keep their number and paths to what a run reads.
    #[must_use]
    pub fn fallback_fonts<'a>(mut self, fonts: impl IntoIterator<Item = &'a str>) -> Self {
        let fonts: Vec<&str> = fonts.into_iter().collect();
        self.fallback_fonts = (!fonts.is_empty()).then(|| fonts.join("\n"));
        self
    }

    /// Adds the entry of `kind` at `path` from the asset root, `/` between parts, holding `data`.
    ///
    /// The entry has ID `id` if it has one.
    ///
    /// # Errors
    ///
    /// - `package.bad`: the package has `path`.
    /// - `package.bad`: `path` is longer than 65,535 bytes, or isn't inside the asset root on every
    ///   OS (an empty part, `.` or `..`, or holding `:` or `\`).
    /// - `package.bad`: another entry has the ID.
    pub fn add(&mut self, path: &str, id: Option<u64>, kind: Kind, data: Vec<u8>) -> Result<()> {
        let bad = |problem: &str| {
            Error::new(
                codes::PACKAGE_BAD,
                format!("can't add `{path}` to a package: {problem}"),
            )
        };
        if path.len() > usize::from(u16::MAX) {
            return Err(bad("its path is longer than 65,535 bytes"));
        }
        if !inside(path) {
            return Err(bad(
                "its path has an empty part, `.` or `..`, or holds `:` or `\\`",
            ));
        }
        let id = id.unwrap_or(0);
        if id != 0 && self.entries.values().any(|&(other, ..)| other == id) {
            return Err(bad(&format!("another entry has its ID, {id:016x}")));
        }
        if self.entries.contains_key(path) {
            return Err(bad("it's there already"));
        }
        self.entries.insert(path.to_owned(), (id, kind, data));
        Ok(())
    }

    /// The package as its file holds it.
    ///
    /// Entries are in the order of their paths' bytes, so the same entries make the same bytes.
    /// They compress on the job system's threads if the caller is one of them.
    ///
    /// # Errors
    ///
    /// - `package.bad`: past 4 GiB of paths or 2³² entries, which the table can't count.
    // Made whole in memory, because packages are some megabytes. A package of gigabytes would want
    // writing as each entry is cooked.
    pub fn bytes(&self) -> Result<Vec<u8>> {
        let too_big = || Error::new(codes::PACKAGE_BAD, "a package's table can't count so many");
        let mut strings = Vec::new();
        let mut string = |text: &str| -> Result<(u32, u32)> {
            let start = u32::try_from(strings.len()).map_err(|_| too_big())?;
            strings.extend_from_slice(text.as_bytes());
            let len = u32::try_from(text.len()).map_err(|_| too_big())?;
            Ok((start, len))
        };
        let assets = string(&self.assets)?;
        let mut optional = |text: &Option<String>| match text {
            Some(text) => string(text),
            None => Ok((0, 0)),
        };
        let start = optional(&self.start)?;
        let relay = optional(&self.relay)?;
        let theme = optional(&self.theme)?;
        let identifier = optional(&self.identifier)?;
        let fallback_fonts = optional(&self.fallback_fonts)?;
        let mut paths = Vec::with_capacity(self.entries.len());
        for path in self.entries.keys() {
            paths.push(string(path)?);
        }
        let count = u32::try_from(self.entries.len()).map_err(|_| too_big())?;
        let strings_len = u32::try_from(strings.len()).map_err(|_| too_big())?;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        for number in [
            VERSION,
            count,
            strings_len,
            assets.0,
            assets.1,
            start.0,
            start.1,
            relay.0,
            relay.1,
            theme.0,
            theme.1,
            identifier.0,
            identifier.1,
            fallback_fonts.0,
            fallback_fonts.1,
        ] {
            bytes.extend_from_slice(&number.to_le_bytes());
        }
        let table_end = (HEADER + self.entries.len() * ENTRY + strings.len()) as u64;
        let mut offset = table_end.next_multiple_of(ALIGN);
        let entries: Vec<_> = self.entries.values().collect();
        let stored = jobs::in_order(entries, &|(_, _, data)| match compressed(data) {
            Some(compressed) => (1, Cow::Owned(compressed)),
            None => (0, Cow::Borrowed(&data[..])),
        });
        for (((id, kind, data), (codec, stored)), (start, len)) in
            self.entries.values().zip(&stored).zip(&paths)
        {
            bytes.extend_from_slice(&id.to_le_bytes());
            bytes.extend_from_slice(&offset.to_le_bytes());
            bytes.extend_from_slice(&(stored.len() as u64).to_le_bytes());
            bytes.extend_from_slice(&(data.len() as u64).to_le_bytes());
            bytes.extend_from_slice(&start.to_le_bytes());
            bytes.extend_from_slice(&(*len as u16).to_le_bytes());
            bytes.extend_from_slice(&[kind.byte(), *codec]);
            offset = (offset + stored.len() as u64).next_multiple_of(ALIGN);
        }
        bytes.extend_from_slice(&strings);
        for (_, stored) in &stored {
            bytes.resize(bytes.len().next_multiple_of(ALIGN as usize), 0);
            bytes.extend_from_slice(stored);
        }
        Ok(bytes)
    }

    /// Writes the package to the file at `path`, whole or not at all, making its directories.
    ///
    /// # Errors
    ///
    /// - Like [`bytes`](Self::bytes).
    /// - `package.unwritten`: the file can't be written.
    pub fn write(&self, path: &Path) -> Result<()> {
        let bytes = self.bytes()?;
        dirs::write(path, &bytes).map_err(|error| {
            let message = format!("can't write the package {}", path.display());
            Error::new(codes::PACKAGE_UNWRITTEN, message)
                .with_about(crate::assets::about_file(None, path))
                .with_source(error)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(writer: &Writer, name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gg-package-{}-{name}", std::process::id()));
        let path = dir.join("game.ggpk");
        writer.write(&path).expect("written");
        path
    }

    /// What's written reads back.
    ///
    /// That covers each entry by path and kind, its ID both ways, the asset root, the start scene,
    /// the relay, the theme and the fallback fonts. The same entries, added in any order, make the
    /// same bytes.
    #[test]
    fn a_package_reads_back_what_was_written() {
        let (relay, theme) = (Some("relay.example.com:7800"), Some("ui/night.theme"));
        let fonts = ["fonts/jp.otf", "fonts/kr.ttf"];
        let named = |writer: Writer| {
            let writer = writer.theme(theme).identifier(Some("com.studio.game"));
            writer.fallback_fonts(fonts)
        };
        let mut writer = named(Writer::new(".", Some("scenes/arena.ron"), relay));
        let id = 0x5f3c_9a1e_07b2_d846;
        writer
            .add("textures/stone.png", Some(id), Kind::File, vec![1, 2, 3])
            .unwrap();
        writer
            .add("shaders/floor.slang", None, Kind::Shader, vec![7; 33])
            .unwrap();
        writer
            .add("scenes/arena.ron", None, Kind::File, b"()".to_vec())
            .unwrap();
        let path = written(&writer, "reads");
        let package = Package::open(&path).unwrap();
        assert_eq!(package.assets(), ".");
        assert_eq!(package.start(), Some("scenes/arena.ron"));
        assert_eq!((package.relay(), package.theme()), (relay, theme));
        assert_eq!(package.identifier(), Some("com.studio.game"));
        assert!(package.fallback_fonts().eq(fonts));
        let stone = package
            .read("textures/stone.png", Kind::File, u64::MAX)
            .unwrap();
        assert_eq!(stone, [1, 2, 3]);
        let too_large = package
            .read("textures/stone.png", Kind::File, 2)
            .unwrap_err();
        assert_eq!(too_large.kind(), io::ErrorKind::InvalidData);
        let floor = package
            .read("shaders/floor.slang", Kind::Shader, u64::MAX)
            .unwrap();
        assert_eq!(floor, [7; 33]);
        assert_eq!(package.id("textures/stone.png"), Some(id));
        assert_eq!(package.id("scenes/arena.ron"), None);
        assert_eq!(package.path_of(id), Some("textures/stone.png"));
        let missing = package
            .read("textures/gone.png", Kind::File, u64::MAX)
            .unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let wrong = package
            .read("shaders/floor.slang", Kind::File, u64::MAX)
            .unwrap_err();
        assert_eq!(wrong.kind(), io::ErrorKind::InvalidData);

        let mut reversed = named(Writer::new(".", Some("scenes/arena.ron"), relay));
        reversed
            .add("scenes/arena.ron", None, Kind::File, b"()".to_vec())
            .unwrap();
        reversed
            .add("shaders/floor.slang", None, Kind::Shader, vec![7; 33])
            .unwrap();
        reversed
            .add("textures/stone.png", Some(id), Kind::File, vec![1, 2, 3])
            .unwrap();
        assert_eq!(reversed.bytes().unwrap(), writer.bytes().unwrap());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A writer refuses a path twice, an ID twice, and paths with empty parts, `.` or `..`.
    ///
    /// It also refuses paths holding `\` or `:`, because Windows reads them as a separator and a
    /// drive's.
    #[test]
    fn a_writer_refuses_what_wouldnt_read_back() {
        let mut writer = Writer::new(".", None, None);
        writer
            .add("a.png", Some(1), Kind::File, Vec::new())
            .unwrap();
        for (path, id) in [
            ("a.png", None),
            ("b.png", Some(1)),
            ("c//d.png", None),
            ("../e.png", None),
            (r"..\f.png", None),
            ("C:g.png", None),
        ] {
            let error = writer.add(path, id, Kind::File, Vec::new()).unwrap_err();
            assert_eq!(error.code(), "package.bad", "{path}");
        }
    }

    /// A package that doesn't hold together is refused with `package.bad`.
    ///
    /// - A file that isn't a package.
    /// - A table that doesn't hold together.
    /// - An asset root, start scene, theme, identifier or fallback fonts a manifest couldn't have.
    /// - An entry's path outside the root, or one that shares its bytes with another's.
    ///
    /// A file that isn't there is `package.unreadable`.
    #[test]
    fn a_package_that_doesnt_hold_together_is_refused() {
        let mut writer = Writer::new("assets", None, None);
        writer
            .add("a.png", Some(1), Kind::File, vec![0; 5])
            .unwrap();
        writer
            .add("b.png", Some(2), Kind::File, vec![0; 5])
            .unwrap();
        let path = written(&writer, "refused");
        let good = std::fs::read(&path).unwrap();
        let package = Package::open(&path).unwrap();
        assert_eq!((package.start(), package.relay()), (None, None));
        assert_eq!((package.theme(), package.identifier()), (None, None));
        assert_eq!(package.fallback_fonts().count(), 0);
        let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
        let mut magic = good.clone();
        magic[0] = b'X';
        cases.push(("magic", magic));
        // The next version's, and the last version's.
        for number in [VERSION + 1, VERSION - 1] {
            let mut version = good.clone();
            version[4..8].copy_from_slice(&number.to_le_bytes());
            cases.push(("version", version));
        }
        cases.push(("short", good[..HEADER + ENTRY].to_vec()));
        // The second entry's ID made the first's.
        let mut twice = good.clone();
        twice[HEADER + ENTRY] = 1;
        cases.push(("ID twice", twice));
        // The second entry's offset past the end.
        let mut past = good.clone();
        past[HEADER + ENTRY + 8..HEADER + ENTRY + 16].copy_from_slice(&u64::MAX.to_le_bytes());
        cases.push(("past the end", past));
        let mut kind = good.clone();
        kind[HEADER + 38] = 9;
        cases.push(("kind", kind));
        let mut codec = good.clone();
        codec[HEADER + 39] = 2;
        cases.push(("codec", codec));
        // The first entry's length once read: another than its data's, and compressed, too long.
        let mut longer = good.clone();
        longer[HEADER + 24] += 1;
        cases.push(("longer than its data", longer));
        let mut vast = good.clone();
        vast[HEADER + 24..HEADER + 32].copy_from_slice(&(MOST_DECOMPRESSED + 1).to_le_bytes());
        vast[HEADER + 39] = 1;
        cases.push(("too long compressed", vast));
        // The first entry's path in the string table, made to go up a folder, through Windows'
        // separator, or to a drive. Each still sorts before the second entry's path.
        let at = (good.windows(5).position(|bytes| bytes == b"a.png")).unwrap();
        for path in [b"../ab", br"a\png", b"a:png"] {
            let mut outside = good.clone();
            outside[at..at + 5].copy_from_slice(path);
            cases.push(("an entry outside the root", outside));
        }
        // Paths `a`, `aa`, `aaa` and on, all from the same bytes. Copied, they'd come to gigabytes.
        let count = 2_000_u32;
        let mut shared = Vec::from(&good[..HEADER]);
        shared[8..12].copy_from_slice(&count.to_le_bytes());
        shared[12..16].copy_from_slice(&count.to_le_bytes());
        shared[16..20].copy_from_slice(&0_u32.to_le_bytes());
        shared[20..24].copy_from_slice(&1_u32.to_le_bytes());
        for len in 1..=count as u16 {
            let mut row = [0; ENTRY];
            row[36..38].copy_from_slice(&len.to_le_bytes());
            shared.extend(row);
        }
        shared.resize(shared.len() + count as usize, b'a');
        cases.push(("paths that share their bytes", shared));
        for (case, bytes) in cases {
            std::fs::write(&path, bytes).unwrap();
            let error = Package::open(&path).unwrap_err();
            assert_eq!(error.code(), "package.bad", "{case}: {error:#}");
            let shares = error.to_string().contains("share their bytes");
            assert_eq!(shares, case == "paths that share their bytes", "{error:#}");
        }
        // An asset root or a start scene outside the project's directory, or a theme outside the
        // asset root, which no manifest has.
        let outside = [
            ("..", None, None),
            ("assets", Some("../main.ron"), None),
            ("C:/assets", None, None),
            ("assets", None, Some("../night.theme")),
        ];
        for (assets, start, theme) in outside {
            let path = written(&Writer::new(assets, start, None).theme(theme), "outside");
            let error = Package::open(&path).unwrap_err();
            assert_eq!(error.code(), "package.bad", "{assets}: {error:#}");
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
        let many: Vec<String> = (0..=crate::font::MOST_FALLBACK_FONTS)
            .map(|font| format!("{font}.ttf"))
            .collect();
        for fonts in [
            vec!["a.ttf", "../b.ttf"],
            many.iter().map(String::as_str).collect(),
        ] {
            let path = written(&Writer::new(".", None, None).fallback_fonts(fonts), "fonts");
            let error = Package::open(&path).unwrap_err();
            assert_eq!(error.code(), "package.bad", "{error:#}");
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
        for identifier in ["..", "com.studio/game", "/tmp", ""] {
            let writer = Writer::new(".", None, None).identifier(Some(identifier));
            let path = written(&writer, "identified");
            let opened = Package::open(&path);
            match identifier {
                // As none.
                "" => assert_eq!(opened.unwrap().identifier(), None),
                _ => assert_eq!(opened.unwrap_err().code(), "package.bad", "{identifier}"),
            }
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
        let gone = Package::open(&path.with_file_name("gone.ggpk")).unwrap_err();
        assert_eq!(gone.code(), "package.unreadable");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Text compresses and reads back whole, and fails if `most` is below its length. What gets
    /// less than an eighth smaller is stored as it is.
    #[test]
    fn an_entry_that_gets_smaller_is_compressed() {
        let text = "(name: \"crate\", at: (1.0, 2.0))\n"
            .repeat(3000)
            .into_bytes();
        let mut state = 1;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            state = gg_core::math::lowbias32(state);
            state as u8
        })
        .take(9000)
        .collect();
        let mut writer = Writer::new(".", None, None);
        let entries = [("a.ron", &text), ("b.ogg", &noise), ("c.ron", &Vec::new())];
        for (path, data) in entries {
            writer.add(path, None, Kind::File, data.clone()).unwrap();
        }
        let path = written(&writer, "compressed");
        let package = Package::open(&path).unwrap();
        let compressed: Vec<bool> = package.entries.iter().map(|entry| entry.zstd).collect();
        assert_eq!(compressed, [true, false, false]);
        assert!(package.entries[0].stored < 500, "{:?}", package.entries[0]);
        for (path, data) in entries {
            for most in [0, 1, 7000, data.len() as u64, u64::MAX] {
                let result = package.read(path, Kind::File, most);
                if (data.len() as u64) > most {
                    let error = result.expect_err("entry larger than most");
                    assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{path} to {most}");
                } else {
                    assert_eq!(result.unwrap(), *data, "{path} to {most}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A compressed entry that comes to another length than the table's doesn't read. Nor does one
    /// whose data is damaged, unless it comes to its length. Nothing panics.
    #[test]
    fn a_damaged_entry_comes_to_its_length_or_doesnt_read() {
        let mut writer = Writer::new(".", None, None);
        let text: Vec<u8> = (0..80)
            .flat_map(|i| format!("entity {i}\n").into_bytes())
            .collect();
        writer.add("a.ron", None, Kind::File, text.clone()).unwrap();
        let path = written(&writer, "damaged");
        let good = std::fs::read(&path).unwrap();
        let read = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            (Package::open(&path).ok()).map(|package| package.read("a.ron", Kind::File, u64::MAX))
        };
        assert_eq!(read(&good).unwrap().unwrap(), text);
        for len in [0, 1, text.len() - 1, text.len() + 1, 1 << 20] {
            let mut other = good.clone();
            other[HEADER + 24..HEADER + 32].copy_from_slice(&(len as u64).to_le_bytes());
            let error = read(&other)
                .expect("a whole table")
                .expect_err("another length");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{len}: {error}");
            assert!(error.to_string().contains("a.ron"), "{error}");
        }
        for len in 0..good.len() {
            assert!(read(&good[..len]).is_none(), "cut to {len} bytes");
        }
        for (at, flipped) in (0..good.len()).flat_map(|at| [1, 64, 255].map(|by| (at, by))) {
            let mut damaged = good.clone();
            damaged[at] ^= flipped;
            if let Some(Ok(bytes)) = read(&damaged) {
                assert_eq!(bytes.len(), text.len(), "byte {at} changed");
            }
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A package's files are listed under the root, like layers name them, in path order.
    ///
    /// Each is found again by its path. The disk lists none.
    #[test]
    fn a_packages_files_are_listed_under_the_root_in_the_order_of_their_paths() {
        let mut writer = Writer::new(".", Some("scenes/arena.ron"), None);
        for path in ["scripts/spin.luau", "scenes/arena.ron", "scripts/bob.luau"] {
            writer.add(path, None, Kind::File, Vec::new()).unwrap();
        }
        let path = written(&writer, "listed");
        let root = std::env::temp_dir().join("game");
        let files = Files::package(Arc::new(Package::open(&path).unwrap()), root.clone());
        let listed = files.paths();
        let parts = ["scenes/arena.ron", "scripts/bob.luau", "scripts/spin.luau"];
        assert_eq!(listed, parts.map(|part| under(&root, part)));
        for (file, part) in listed.iter().zip(parts) {
            assert_eq!(files.within(file).as_deref(), Some(part));
        }
        assert!(Files::default().paths().is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A path is found in the package by its path from the root as written.
    ///
    /// `.` and `..` are taken away. A relative path or root is taken from the working directory,
    /// like on the disk. No path outside the root is found.
    #[test]
    fn paths_are_found_by_their_paths_from_the_root() {
        let root = std::env::temp_dir().join("game");
        assert_eq!(
            within(&root, &root.join("textures/stone.png")).as_deref(),
            Some("textures/stone.png")
        );
        assert_eq!(
            within(&root, &root.join("a/../b/./c.png")).as_deref(),
            Some("b/c.png")
        );
        assert_eq!(
            within(&root, &root.join("../game/x.png")).as_deref(),
            Some("x.png")
        );
        // A relative root, like a project's directory may be, holds the relative paths under it.
        let relative = Path::new("games/arena");
        assert_eq!(
            within(relative, &relative.join("scenes/arena.ron")).as_deref(),
            Some("scenes/arena.ron")
        );
        let working = std::env::current_dir().unwrap();
        assert_eq!(
            within(&working.join(relative), Path::new("games/arena/x.png")).as_deref(),
            Some("x.png")
        );
        assert_eq!(within(relative, Path::new("scenes/arena.ron")), None);
        assert_eq!(within(&root, &root.join("../other/x.png")), None);
        assert_eq!(within(&root, &std::env::temp_dir().join("x.png")), None);
        assert_eq!(within(&root, &root), None);
    }

    /// A zstd entry claiming 1 GiB from a tiny stream fails without allocating 1 GiB.
    #[test]
    fn a_zstd_entry_claiming_a_gigabyte_from_a_tiny_stream_fails_incrementally() {
        let mut writer = Writer::new(".", None, None);
        let text = "entity\n".repeat(128).into_bytes();
        writer.add("a.ron", None, Kind::File, text).unwrap();
        let path = written(&writer, "zstd-bomb");
        let mut bytes = std::fs::read(&path).unwrap();
        // Patch the entry's claimed uncompressed length to the full 1 GiB cap.
        bytes[HEADER + 24..HEADER + 32].copy_from_slice(&MOST_DECOMPRESSED.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        let package = Package::open(&path).unwrap();
        let error = package.read("a.ron", Kind::File, u64::MAX).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
        std::fs::remove_dir_all(path.parent().unwrap()).expect("removed");
    }

    /// Control characters are rejected in `inside`, `Writer::add`, and `Package::open`.
    #[test]
    fn control_characters_in_paths_are_rejected() {
        for bad in [
            "a\0b.png",
            "a\nb.png",
            "a\rb.png",
            "a\x1bb.png",
            "a\x7fb.png",
            "a\u{0085}b.png",
        ] {
            assert!(!inside(bad), "{bad:?}");
            let mut writer = Writer::new(".", None, None);
            let error = writer.add(bad, None, Kind::File, Vec::new()).unwrap_err();
            assert_eq!(error.code(), "package.bad", "{bad:?}");
        }
        // A crafted package table containing a control char in a path is refused on open.
        let mut writer = Writer::new(".", None, None);
        writer.add("a.png", None, Kind::File, vec![0; 4]).unwrap();
        let path = written(&writer, "ctrl");
        let mut bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(5).position(|w| w == b"a.png").unwrap();
        bytes[at + 1] = b'\n';
        std::fs::write(&path, bytes).unwrap();
        let error = Package::open(&path).unwrap_err();
        assert_eq!(error.code(), "package.bad");
        std::fs::remove_dir_all(path.parent().unwrap()).expect("removed");
    }

    /// Invalid relay strings in a package header are rejected on open, while valid ones succeed.
    #[test]
    fn invalid_relays_in_package_header_are_rejected() {
        for bad in [
            "relay.example.com",
            "relay.example.com:0",
            "relay.example.com:70000",
            "relay.example.com:abc",
            "bad host:7800",
            "relay\n.example.com:7800",
            ":7800",
            "[::1]",
            "[not-ipv6]:7800",
        ] {
            let path = written(&Writer::new(".", None, Some(bad)), "bad-relay");
            let error = Package::open(&path).unwrap_err();
            assert_eq!(error.code(), "package.bad", "{bad:?}: {error:#}");
            std::fs::remove_dir_all(path.parent().unwrap()).expect("removed");
        }
        for good in ["", "relay.example.com:7800", "127.0.0.1:1", "[::1]:7800"] {
            let path = written(&Writer::new(".", None, Some(good)), "good-relay");
            let package = Package::open(&path).unwrap();
            let expected = (!good.is_empty()).then_some(good);
            assert_eq!(package.relay(), expected, "{good:?}");
            std::fs::remove_dir_all(path.parent().unwrap()).expect("removed");
        }
    }

    /// Streaming `Package::digest` matches `bytes_digest` of the full file across multiple 64 KiB
    /// chunks.
    #[test]
    fn streaming_digest_matches_full_file_bytes_digest() {
        let mut state = 7;
        let payload: Vec<u8> = std::iter::repeat_with(|| {
            state = gg_core::math::lowbias32(state);
            state as u8
        })
        .take((130 << 10) + 17)
        .collect();
        let mut writer = Writer::new(".", None, None);
        writer.add("big.bin", None, Kind::File, payload).unwrap();
        let path = written(&writer, "digest");
        let package = Package::open(&path).unwrap();
        let digest = package.digest().unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.len() > 128 << 10, "spans more than two 64 KiB chunks");
        assert_eq!(digest, crate::ecs::bytes_digest(&raw));
        std::fs::remove_dir_all(path.parent().unwrap()).expect("removed");
    }
}
