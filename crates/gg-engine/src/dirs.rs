//! The OS's per-user directories for an app's files, never beside the executable.
//!
//! They hold the player's data (saves and mods), state the app keeps across runs (the dock's
//! layout, logs) and a cache it can remake. The module also does whole-file I/O: reading regular
//! files, writing (a scene), creating (an asset's ID file), and writing private files (the tool
//! API's session file).

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Which per-user directory a file goes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// What the player would miss: saves and mods.
    Data,
    /// What the app keeps for itself: logs, the window's placement, the dock's layout.
    State,
    /// Remakable, so the user may delete it: the pipeline cache.
    Cache,
}

/// Where app `app` keeps files of `kind`:
///
/// - Windows, every kind: `%LOCALAPPDATA%\GGEngine\<app>`.
/// - macOS: `~/Library/Application Support/GGEngine/<app>`; caches in
///   `~/Library/Caches/GGEngine/<app>`.
/// - Elsewhere: `$XDG_DATA_HOME/ggengine/<app>`, default `~/.local/share/ggengine/<app>`; state in
///   `$XDG_STATE_HOME/ggengine/<app>`, default `~/.local/state/ggengine/<app>`; caches in
///   `$XDG_CACHE_HOME/ggengine/<app>`, default `~/.cache/ggengine/<app>`.
///
/// `os` is [`std::env::consts::OS`]; `var` reads the environment. `None` without the variables.
pub(crate) fn dir(
    app: &str,
    kind: Kind,
    os: &str,
    var: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let vendor = if matches!(os, "windows" | "macos") {
        "GGEngine"
    } else {
        "ggengine"
    };
    Some(base(kind, os, var)?.join(vendor).join(app))
}

/// Where the app of `identifier` ([`App::identifier`](crate::App::identifier)) keeps files of
/// `kind`: like [`dir`], with the identifier's own folder in place of `GGEngine/<app>`.
///
/// So `com.studio.game` keeps its data in `~/Library/Application Support/com.studio.game` on macOS,
/// and no other game shares it.
pub(crate) fn own_dir(
    identifier: &str,
    kind: Kind,
    os: &str,
    var: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    Some(base(kind, os, var)?.join(identifier))
}

/// The OS's per-user directory for files of `kind`, which [`dir`] and [`own_dir`] are under.
fn base(kind: Kind, os: &str, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |name| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    match (os, kind) {
        ("windows", _) => var("LOCALAPPDATA"),
        ("macos", Kind::Data | Kind::State) => {
            Some(var("HOME")?.join("Library/Application Support"))
        }
        ("macos", Kind::Cache) => Some(var("HOME")?.join("Library/Caches")),
        (_, kind) => {
            let (variable, in_home) = match kind {
                Kind::Data => ("XDG_DATA_HOME", ".local/share"),
                Kind::State => ("XDG_STATE_HOME", ".local/state"),
                Kind::Cache => ("XDG_CACHE_HOME", ".cache"),
            };
            // The XDG spec says to ignore a relative path.
            var(variable)
                .filter(|dir| dir.as_os_str().as_encoded_bytes().starts_with(b"/"))
                .or_else(|| Some(var("HOME")?.join(in_home)))
        }
    }
}

/// Whether `identifier` names one folder on every OS: 1 to 255 ASCII letters, digits, `.`, `-` and
/// `_`, not starting with `.`.
pub(crate) fn is_folder_name(identifier: &str) -> bool {
    (1..=255).contains(&identifier.len())
        && !identifier.starts_with('.')
        && (identifier.bytes()).all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
}

/// Reads the first `most` bytes of the file at `path`. Regular files only, so a FIFO or device
/// such as /dev/zero can neither hang the read nor fill memory.
pub(crate) fn read_file(path: &Path, most: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read_file_into(path, most, &mut bytes)?;
    Ok(bytes)
}

/// Like [`read_file`], into `bytes`, which keep what was read though the read fails partway.
pub(crate) fn read_file_into(path: &Path, most: u64, bytes: &mut Vec<u8>) -> io::Result<()> {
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

/// Like [`write_whole`], but makes the directories.
pub(crate) fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    write_whole(path, data)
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
pub(crate) fn write_whole(path: &Path, data: &[u8]) -> io::Result<()> {
    // The file a link names, so the link stays a link. Also the file's permissions, which the
    // renamed file takes instead of the umask's.
    let (target, permissions) = match fs::canonicalize(path) {
        Ok(target) => {
            let metadata = fs::metadata(&target)?;
            let permissions = metadata.permissions();
            if permissions.readonly() {
                let message = "it's read only";
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
            }
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&metadata) > 1 && metadata.is_file() {
                return write_in_place(&target, data);
            }
            (target, Some(permissions))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (path.to_owned(), None),
        Err(e) => return Err(e),
    };
    let (temporary, file) = create_beside(&target, open_new)?;
    let written = flush(file, data, permissions).and_then(|()| fs::rename(&temporary, &target));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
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

/// Like [`write()`], but only the user the process runs as can read the file.
///
/// It's for the tool API's session file, whose token unlocks the game. The file is written beside
/// `path`, readable only by the user from creation. Then it's renamed over whatever is at `path`
/// (a link too), and takes none of that file's permissions.
///
/// - Unix: file mode 0600, new directories 0700.
/// - Windows: the file's DACL allows only its owner, like `windows_private` says.
#[cfg(feature = "dev")]
pub(crate) fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    make_private_dir(path)?;
    let (temporary, file) = create_beside(path, open_private)?;
    let written = flush(file, data, None).and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// Like [`create`], but only the user the process runs as can read the file, as [`write_private`]
/// makes one, and it makes the directories, as `write_private` does.
///
/// It's for a host's key file, whose key lets a run pose as the host.
pub(crate) fn create_private(path: &Path, data: &[u8]) -> io::Result<()> {
    make_private_dir(path)?;
    let (temporary, file) = create_beside(path, open_private)?;
    let created =
        flush(file, data, None).and_then(|()| place(&temporary, path, link, open_private));
    let _ = fs::remove_file(&temporary);
    created
}

/// Makes the directories of `path`, 0700 on Unix.
fn make_private_dir(path: &Path) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
            .create(dir)?;
        #[cfg(not(unix))]
        fs::create_dir_all(dir)?;
    }
    Ok(())
}

/// A new file at `path`, open for writing, that only the user the process runs as can read.
///
/// - Unix: mode 0600. The umask can only narrow the mode it's created with.
/// - Windows: its DACL allows only its owner, like `windows_private` says.
///
/// Fails with `AlreadyExists` if anything is there.
#[cfg(unix)]
fn open_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(target_os = "windows")]
fn open_private(path: &Path) -> io::Result<File> {
    crate::windows_private::create_new(path)
}

/// Writes `data` as a new file at `path`, whole or not at all.
///
/// It fails with `AlreadyExists` if anything is there. The data is written beside `path`, flushed,
/// hard-linked at `path`, and removed either way. So two processes never both write one, and none
/// reads one half-written. Where links fail, as on FAT and exFAT, it's written at `path` as a new
/// file, and a reader may find it part written. Makes no directories.
#[cfg(feature = "dev")]
pub(crate) fn create(path: &Path, data: &[u8]) -> io::Result<()> {
    let (temporary, file) = create_beside(path, open_new)?;
    let created = flush(file, data, None).and_then(|()| place(&temporary, path, link, open_new));
    let _ = fs::remove_file(&temporary);
    created
}

/// Moves the file `from` to `to` once, never over a file there.
///
/// Of processes moving it at the same time, one does and the others fail. It's first renamed to a
/// name of this process's beside `from`, which only one rename can do. Then it's placed at `to`
/// like [`create`] places a file, and removed. Fails if `from` is gone or `to` is taken, leaving
/// the file at `from`.
#[cfg(feature = "dev")]
pub(crate) fn move_once(from: &Path, to: &Path) -> io::Result<()> {
    move_once_with(from, to, link)
}

/// [`move_once`], linking by `link`.
#[cfg(feature = "dev")]
fn move_once_with(
    from: &Path,
    to: &Path,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let mut claimed = from.as_os_str().to_owned();
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    claimed.push(format!(".{}-{count}.moving", std::process::id()));
    let claimed = PathBuf::from(claimed);
    fs::rename(from, &claimed)?;
    let placed = place(&claimed, to, &link, open_new);
    // Put the file back as it was placed, never over a file someone wrote at `from` meanwhile. If
    // that fails, it stays under the claimed name, which says what it was.
    let back = match &placed {
        Ok(()) => Ok(()),
        Err(_) => place(&claimed, from, &link, open_new),
    };
    if back.is_ok() {
        let _ = fs::remove_file(&claimed);
    }
    placed
}

/// Renames the file `from` to `to`, never over another file.
///
/// The names differ only in case or Unicode form, so the file system may treat them as the same
/// name. Where the names name two files, as on Linux, the file is linked at `to` and removed. The
/// link may be refused, because `to` names `from` itself or links fail. Then the file is renamed if
/// `to`'s folder lists no entry spelled like `to`.
#[cfg(feature = "dev")]
pub(crate) fn respell(from: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => fs::remove_file(from),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(error),
        Err(error) => {
            let (Some(dir), Some(name)) = (to.parent(), to.file_name()) else {
                return Err(error);
            };
            let listed = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
            if listed.iter().any(|entry| entry.file_name() == name) {
                return Err(error);
            }
            fs::rename(from, to)
        }
    }
}

/// [`fs::hard_link`], for any lifetimes of its paths.
fn link(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)
}

/// Places the file `temporary` at `path` by `link`.
///
/// It fails with `AlreadyExists` if anything is there. Where linking fails otherwise, as on FAT and
/// exFAT, it writes the file's bytes there as a new file made by `open`, removed if the write
/// fails. `open` must fail with `AlreadyExists` if anything is there.
fn place(
    temporary: &Path,
    path: &Path,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
    open: impl Fn(&Path) -> io::Result<File>,
) -> io::Result<()> {
    match link(temporary, path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
            let data = fs::read(temporary)?;
            let written = flush(open(path)?, &data, None);
            if written.is_err() {
                let _ = fs::remove_file(path);
            }
            written
        }
        linked => linked,
    }
}

/// A new file beside `target`, made by `open`.
///
/// `open` must fail with `AlreadyExists` if the name is taken. The name is `target`'s plus process
/// ID, count and `.new`, so no existing file is emptied or replaced, even a user's.
fn create_beside(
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

fn open_new(path: &Path) -> io::Result<File> {
    File::options().write(true).create_new(true).open(path)
}

fn flush(mut file: File, data: &[u8], permissions: Option<fs::Permissions>) -> io::Result<()> {
    file.write_all(data)?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    file.sync_all()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A test's temporary directory: emptied, not made, removed as the test ends, failed or not.
    pub(crate) struct Scratch(pub(crate) PathBuf);

    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("gg-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn each_kind_of_file_is_in_its_os_directory_for_the_user() {
        let env = |vars: &'static [(&str, &str)]| {
            move |name: &str| {
                let (_, value) = vars.iter().find(|(var, _)| *var == name)?;
                Some(OsString::from(value))
            }
        };
        let windows = env(&[("LOCALAPPDATA", r"C:\Users\Ada\AppData\Local")]);
        for kind in [Kind::Data, Kind::State, Kind::Cache] {
            assert_eq!(
                dir("Sandbox", kind, "windows", windows),
                Some(Path::new(r"C:\Users\Ada\AppData\Local").join("GGEngine/Sandbox"))
            );
        }
        let home = Path::new("/home/ada");
        let macos = env(&[("HOME", "/home/ada")]);
        for kind in [Kind::Data, Kind::State] {
            assert_eq!(
                dir("Sandbox", kind, "macos", macos),
                Some(home.join("Library/Application Support/GGEngine/Sandbox"))
            );
        }
        assert_eq!(
            dir("Sandbox", Kind::Cache, "macos", macos),
            Some(home.join("Library/Caches/GGEngine/Sandbox"))
        );
        let linux = env(&[
            ("HOME", "/home/ada"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_CACHE_HOME", "/cache"),
        ]);
        assert_eq!(
            dir("Sandbox", Kind::Data, "linux", linux),
            Some(Path::new("/data/ggengine/Sandbox").to_owned())
        );
        assert_eq!(
            dir("Sandbox", Kind::State, "linux", linux),
            Some(Path::new("/state/ggengine/Sandbox").to_owned())
        );
        assert_eq!(
            dir("Sandbox", Kind::Cache, "linux", linux),
            Some(Path::new("/cache/ggengine/Sandbox").to_owned())
        );
        // Without the XDG variables, or with relative ones, they're under the home directory.
        for linux in [
            env(&[("HOME", "/home/ada")]),
            env(&[
                ("HOME", "/home/ada"),
                ("XDG_DATA_HOME", "data"),
                ("XDG_STATE_HOME", "state"),
                ("XDG_CACHE_HOME", "cache"),
            ]),
        ] {
            assert_eq!(
                dir("Sandbox", Kind::Data, "linux", linux),
                Some(home.join(".local/share/ggengine/Sandbox"))
            );
            assert_eq!(
                dir("Sandbox", Kind::State, "linux", linux),
                Some(home.join(".local/state/ggengine/Sandbox"))
            );
            assert_eq!(
                dir("Sandbox", Kind::Cache, "linux", linux),
                Some(home.join(".cache/ggengine/Sandbox"))
            );
        }
        assert_eq!(dir("Sandbox", Kind::State, "windows", env(&[])), None);
    }

    /// An app keys the player's folders by its identifier, if it has one, else by its name.
    #[test]
    fn an_app_keys_its_player_s_folders_by_its_identifier() {
        let named = crate::App::new("Game").user_dir(Kind::Data);
        let identified = crate::App::new("Game").identifier("com.studio.game");
        let identified = identified.user_dir(Kind::Data);
        // `None` only without the OS's variables, as in a bare environment.
        if let (Some(named), Some(identified)) = (named, identified) {
            assert!(named.ends_with("Game"), "{}", named.display());
            let vendor = named.parent().and_then(Path::file_name);
            let vendor = vendor.and_then(|vendor| vendor.to_str());
            assert!(
                vendor.is_some_and(|vendor| vendor.eq_ignore_ascii_case("ggengine")),
                "{}",
                named.display()
            );
            assert!(identified.ends_with("com.studio.game"));
            assert_eq!(
                identified.parent(),
                named.parent().and_then(Path::parent),
                "beside the engine's folder, not in it"
            );
        }
    }

    #[test]
    #[should_panic(expected = "identifier")]
    fn an_identifier_that_isn_t_one_folder_is_refused() {
        let _ = crate::App::new("Game").identifier("../up");
    }

    /// An app with an identifier has folders of its own, so two games of one name share none.
    #[test]
    fn an_identifier_s_folders_are_its_own() {
        let env = |vars: &'static [(&str, &str)]| {
            move |name: &str| {
                let (_, value) = vars.iter().find(|(var, _)| *var == name)?;
                Some(OsString::from(value))
            }
        };
        let linux = env(&[("HOME", "/home/ada")]);
        assert_eq!(
            own_dir("com.studio.game", Kind::Data, "linux", linux),
            Some(Path::new("/home/ada/.local/share/com.studio.game").to_owned())
        );
        let macos = env(&[("HOME", "/home/ada")]);
        assert_eq!(
            own_dir("com.studio.game", Kind::State, "macos", macos),
            Some(Path::new("/home/ada/Library/Application Support/com.studio.game").to_owned())
        );
        let windows = env(&[("LOCALAPPDATA", r"C:\Users\Ada\AppData\Local")]);
        assert_eq!(
            own_dir("com.studio.game", Kind::Cache, "windows", windows),
            Some(Path::new(r"C:\Users\Ada\AppData\Local").join("com.studio.game"))
        );
        for good in ["com.studio.game", "Shards", "my-game_2"] {
            assert!(is_folder_name(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "a/b",
            r"a\b",
            "Café",
            "a b",
            &"x".repeat(256),
        ] {
            assert!(!is_folder_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_regular_file_is_read_as_far_as_asked_and_a_device_not_at_all() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let whole = fs::read(&manifest).expect("the manifest");
        assert_eq!(read_file(&manifest, 10).expect("its start"), whole[..10]);
        assert_eq!(read_file(&manifest, u64::MAX).expect("all of it"), whole);
        // A device would read as far as asked: zeros, or on Windows nothing.
        let device = if cfg!(windows) {
            "models/NUL"
        } else {
            "/dev/zero"
        };
        read_file(Path::new(device), 1 << 20).expect_err("a device");
    }

    /// A second create fails with `AlreadyExists` and keeps the first's bytes; neither leaves
    /// temporaries.
    #[cfg(feature = "dev")]
    #[test]
    fn a_file_is_created_whole_once_whoever_writes_first() {
        let scratch = Scratch::new("created-whole");
        fs::create_dir_all(&scratch.0).expect("a directory");
        let path = scratch.0.join("stone.png.meta");
        create(&path, b"first").expect("created");
        assert_eq!(fs::read(&path).expect("the file"), b"first");
        let second = create(&path, b"second").expect_err("there already");
        assert_eq!(second.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).expect("the file"), b"first");
        let names: Vec<String> = (fs::read_dir(&scratch.0).expect("listed"))
            .map(|entry| entry.expect("an entry").file_name().into_string())
            .collect::<Result<_, _>>()
            .expect("Unicode");
        assert_eq!(names, ["stone.png.meta"], "no file of its own left");
    }

    /// The names in `dir`, sorted.
    #[cfg(feature = "dev")]
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = (fs::read_dir(dir).expect("listed"))
            .map(|entry| entry.expect("an entry").file_name().into_string())
            .collect::<Result<_, _>>()
            .expect("Unicode");
        names.sort_unstable();
        names
    }

    /// Where links fail, as on FAT and exFAT, a file is written new instead of linked. It's never
    /// written over a file there, and a move still moves once.
    #[cfg(feature = "dev")]
    #[test]
    fn a_file_is_written_new_where_links_fail() {
        let scratch = Scratch::new("no-links");
        fs::create_dir_all(&scratch.0).expect("a directory");
        fn unlinked(_: &Path, _: &Path) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        let [a, b, c] = ["a.meta", "b.meta", "c.meta"].map(|name| scratch.0.join(name));
        fs::write(&a, b"held").expect("written");
        place(&a, &b, unlinked, open_new).expect("written new");
        assert_eq!(fs::read(&b).expect("the file"), b"held");
        let taken = place(&a, &b, unlinked, open_new).expect_err("there already");
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        move_once_with(&b, &c, unlinked).expect("moved");
        assert_eq!(fs::read(&c).expect("the file"), b"held");
        assert_eq!(names(&scratch.0), ["a.meta", "c.meta"]);
    }

    /// A move takes a file once and never over another; a failed one leaves it where it was.
    #[cfg(feature = "dev")]
    #[test]
    fn a_file_moves_once_and_never_over_another() {
        let scratch = Scratch::new("move-once");
        fs::create_dir_all(&scratch.0).expect("a directory");
        let [a, b, c] = ["a.meta", "b.meta", "c.meta"].map(|name| scratch.0.join(name));
        fs::write(&a, b"held").expect("written");
        fs::write(&c, b"other").expect("written");
        move_once(&a, &b).expect("moved");
        let gone = move_once(&a, &c).expect_err("moved already");
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        let taken = move_once(&b, &c).expect_err("there already");
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            names(&scratch.0),
            ["b.meta", "c.meta"],
            "nothing claimed left"
        );
        assert_eq!(fs::read(&b).expect("put back"), b"held");
        assert_eq!(fs::read(&c).expect("kept"), b"other");
    }

    /// A rename only in case or Unicode form takes, whether or not the file system tells the names
    /// apart. It never goes over another file.
    #[cfg(feature = "dev")]
    #[test]
    fn a_file_is_respelled_in_case_or_unicode_form_alone() {
        let scratch = Scratch::new("respelled");
        fs::create_dir_all(&scratch.0).expect("a directory");
        let at = |name: &str| scratch.0.join(name);
        let (composed, decomposed) = ("caf\u{e9}.png.meta", "cafe\u{301}.png.meta");
        for (from, to) in [("hero.png.meta", "Hero.png.meta"), (composed, decomposed)] {
            fs::write(at(from), b"held").expect("written");
            respell(&at(from), &at(to)).expect("respelled");
            assert_eq!(names(&scratch.0), [to], "{to:?}");
            assert_eq!(fs::read(at(to)).expect("the file"), b"held");
            fs::remove_file(at(to)).expect("removed");
        }
        fs::write(at("x.meta"), b"x").expect("written");
        fs::write(at("y.meta"), b"y").expect("written");
        respell(&at("x.meta"), &at("y.meta")).expect_err("another file");
        assert_eq!(fs::read(at("y.meta")).expect("kept"), b"y");
        let gone = respell(&at("z.meta"), &at("Z.meta")).expect_err("no such file");
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    /// A file with other hard links is written in place, so each link holds the new bytes. A file
    /// with one link is replaced, so a crash mid-write would leave it whole.
    #[cfg(unix)]
    #[test]
    fn a_hard_linked_file_is_written_through_every_link() {
        use std::os::unix::fs::MetadataExt;
        let scratch = Scratch::new("hard-linked");
        fs::create_dir_all(&scratch.0).expect("a directory");
        let [scene, linked, alone] = ["a.ron", "b.ron", "c.ron"].map(|name| scratch.0.join(name));
        let inode = |path: &Path| fs::metadata(path).expect("there").ino();
        fs::write(&scene, b"the scene as it was, at length").expect("written");
        fs::hard_link(&scene, &linked).expect("linked");
        let was = inode(&scene);
        write_whole(&scene, b"shorter").expect("written");
        assert_eq!(fs::read(&linked).expect("the other link"), b"shorter");
        assert_eq!(inode(&scene), was, "in place");
        write_whole(&linked, b"through the other").expect("written");
        assert_eq!(
            fs::read(&scene).expect("the first link"),
            b"through the other"
        );

        fs::write(&alone, b"one link").expect("written");
        let was = inode(&alone);
        write_whole(&alone, b"replaced").expect("written");
        assert_eq!(fs::read(&alone).expect("the file"), b"replaced");
        assert_ne!(inode(&alone), was, "renamed over");
    }

    /// A private file is 0600 in 0700 directories, even replacing a file others could read.
    #[cfg(all(unix, feature = "dev"))]
    #[test]
    fn a_private_file_is_the_user_s_alone_whatever_was_there() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("private-mode");
        let dir = scratch.0.join("sessions");
        let path = dir.join("game-1.json");
        let mode = |path: &Path| fs::metadata(path).expect("there").permissions().mode() & 0o777;
        write_private(&path, b"first").expect("written");
        assert_eq!(
            [mode(&scratch.0), mode(&dir), mode(&path)],
            [0o700, 0o700, 0o600]
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("readable by all");
        write_private(&path, b"second").expect("written");
        assert_eq!(mode(&path), 0o600);
        assert_eq!(fs::read(&path).expect("the file"), b"second");
    }
}
