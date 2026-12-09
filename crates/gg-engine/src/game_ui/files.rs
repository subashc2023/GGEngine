//! The UIs' files and themes: where each is read, and how a saved one takes the place of the last.
//!
//! - A file goes by its path from the asset root, as a `use` names it.
//! - The engine's own files are built into the executable. A game's file at the same path replaces
//!   one, and `ui/gg.ui` replaces the library. A development build reads them from the engine's
//!   source, if that's there, so an engine's screen is edited live like a game's UI.
//! - [`Library::load`] takes one file at a time, and refuses one that another file doesn't fit. So
//!   [`Reads`] keeps what was refused and tries it again after each save, then all that's left
//!   together.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gg_core::{Error, Result};
use gg_ui::{AssetKind, DEFAULT_THEME, Diagnostic, LIBRARY, Library};

use crate::codes;
use crate::package::Files;

/// The most bytes of a file that are read. gg-ui says what's wrong with one past its own limit.
const MOST: u64 = 2 << 20;

/// The most faults of a file that an error or the log tells of. The rest mostly follow from them.
pub(super) const MOST_TOLD: usize = 8;

/// The game's file that replaces the engine's library.
pub(crate) const OWN_LIBRARY: &str = "ui/gg.ui";

/// The folder of the engine's own screens, as a game replaces them.
pub(crate) const SCREENS: &str = "ui/front_end/";

/// The text of the UI file or theme at `path`.
///
/// Fails with `ui.unreadable` if the file can't be read, isn't a regular file or isn't UTF-8.
pub(crate) fn read(path: &Path, files: &Files) -> Result<String> {
    let why = match files.read(path, MOST) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => return Ok(text),
            Err(error) => error.to_string(),
        },
        Err(error) => error.to_string(),
    };
    let message = format!("can't read the UI file at {}: {why}", path.display());
    Err(Error::new(codes::UI_UNREADABLE, message))
}

/// `found`, what's wrong with the files of UI or theme `what`, as one error of the first's code.
pub(crate) fn refused(what: &str, found: &[Diagnostic]) -> Error {
    let code = found
        .first()
        .map_or(gg_ui::codes::UI_SYNTAX.as_str(), |first| first.code);
    let mut message = format!("{what} can't be read");
    for one in found.iter().take(MOST_TOLD) {
        message += &format!("\n  {one}");
    }
    if found.len() > MOST_TOLD {
        message += &format!("\n  and {} more", found.len() - MOST_TOLD);
    }
    Error::new(code, message)
}

/// Where files are read from as a library loads them, and what it read.
pub(crate) struct Disk<'a> {
    pub(super) files: &'a Files,
    pub(super) root: Option<&'a Path>,
    /// The files built into the executable, by their paths.
    pub(super) embedded: &'a [(Arc<str>, &'static str)],
    /// What was read or looked for through `use`, the missing ones too.
    pub(super) read: Vec<Tried>,
}

/// A file that a library asked for.
pub(super) struct Tried {
    pub(super) key: Arc<str>,
    /// What it holds. `None` if it isn't there.
    pub(super) text: Option<Arc<str>>,
}

impl Disk<'_> {
    /// Where the file at `key` from the asset root is.
    pub(super) fn at(&self, key: &str) -> PathBuf {
        match self.root {
            Some(root) => root.join(key),
            None => PathBuf::from(key),
        }
    }

    /// The text of the file at `key`: the game's, else the engine's source's, else the one built
    /// in.
    pub(super) fn find(&self, key: &str) -> Result<String> {
        let refused = match own(key).map(|own| read(&self.at(own), self.files)) {
            Some(Ok(text)) => return Ok(text),
            Some(Err(error)) => error,
            None => Error::new(codes::UI_UNREADABLE, format!("{key} is the engine's own")),
        };
        if let Some(source) = engine_source(key)
            && let Ok(text) = read(&source, &Files::default())
        {
            return Ok(text);
        }
        let embedded = self.embedded.iter().find(|(path, _)| **path == *key);
        embedded.map_or(Err(refused), |(_, text)| Ok((*text).to_owned()))
    }

    /// Whether the game has a file of its own in place of the engine's at `key`.
    #[cfg(feature = "dev")]
    pub(super) fn replaces(&self, key: &str) -> bool {
        own(key).is_some_and(|own| self.files.file_of(&self.at(own)).is_some())
    }
}

impl gg_ui::Source for Disk<'_> {
    fn read(&mut self, path: &str) -> std::result::Result<String, String> {
        let found = self.find(path);
        self.read.push(Tried {
            key: path.into(),
            text: found.as_ref().ok().map(|text| (&**text).into()),
        });
        found.map_err(|error| error.to_string())
    }
}

/// The game's file, from its asset root, that's read as the one at `key`. `None` for the default
/// theme, which a game's theme lies over instead.
pub(super) fn own(key: &str) -> Option<&str> {
    match key {
        LIBRARY => Some(OWN_LIBRARY),
        DEFAULT_THEME => None,
        key => Some(key),
    }
}

/// The engine's own file at `key` in its source, which a development build reads in place of the
/// one built in, if it's there.
#[cfg(feature = "dev")]
pub(super) fn engine_source(key: &str) -> Option<PathBuf> {
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"));
    let at = match key {
        LIBRARY | DEFAULT_THEME => engine.join("../gg-ui/assets").join(key),
        key => engine
            .join("assets/front_end")
            .join(key.strip_prefix(SCREENS)?),
    };
    at.is_file().then_some(at)
}

/// None: only a development build reads the engine's source.
#[cfg(not(feature = "dev"))]
pub(super) fn engine_source(_: &str) -> Option<PathBuf> {
    None
}

/// What a file is to the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    /// A UI's, or one that another uses.
    File,
    /// The run's theme.
    Theme,
    /// [`LIBRARY`] or [`DEFAULT_THEME`].
    Engine,
}

/// A file that the library holds, or is to hold once it reads.
#[cfg(any(feature = "dev", test))]
#[derive(Debug)]
struct Read {
    key: Arc<str>,
    part: Part,
    /// What the library holds of it. `None` for a file that hasn't read yet.
    good: Option<Arc<str>>,
    /// What it was saved as since, if that was refused, and for what.
    refused: Option<(Arc<str>, Vec<Diagnostic>)>,
}

/// Every file that the library read, to read again as it changes.
#[cfg(any(feature = "dev", test))]
#[derive(Debug, Default)]
pub(super) struct Reads(Vec<Read>);

/// What a save did.
#[cfg(any(feature = "dev", test))]
#[derive(Debug, Default, PartialEq)]
pub(super) struct Saved {
    /// The files that took their saved texts' place, by their paths: the one saved, and those that
    /// it mended.
    pub(super) took: Vec<Arc<str>>,
    /// What's wrong with the file saved, and what's newly wrong with others, if they keep the texts
    /// they had.
    pub(super) refused: Vec<Diagnostic>,
}

#[cfg(any(feature = "dev", test))]
impl Reads {
    /// The place of the file at `key`, if it's known.
    pub(super) fn find(&self, part: Part, key: &str) -> Option<usize> {
        (self.0.iter()).position(|read| read.part == part && *read.key == *key)
    }

    #[cfg(feature = "dev")]
    pub(super) fn key(&self, read: usize) -> &Arc<str> {
        &self.0[read].key
    }

    /// What the library holds of the file at `key`.
    pub(super) fn text(&self, key: &str) -> Option<&str> {
        let held = self.0.iter().find(|read| *read.key == *key);
        held.and_then(|read| read.good.as_deref())
    }

    /// Notes that the library holds `text` as the file at `key`. Returns the file's place, and
    /// whether it's new.
    pub(super) fn took(&mut self, part: Part, key: &str, text: &str) -> (usize, bool) {
        let (at, new) = self.known(part, key);
        (self.0[at].good, self.0[at].refused) = (Some(text.into()), None);
        (at, new)
    }

    /// Notes that the file at `key` was asked for and the library doesn't hold it.
    pub(super) fn known(&mut self, part: Part, key: &str) -> (usize, bool) {
        if let Some(at) = self.find(part, key) {
            return (at, false);
        }
        self.0.push(Read {
            key: key.into(),
            part,
            good: None,
            refused: None,
        });
        (self.0.len() - 1, true)
    }

    /// Notes that `text` was refused as the file at `key`, to try again.
    pub(super) fn keep(
        &mut self,
        part: Part,
        key: &str,
        text: &str,
        why: Vec<Diagnostic>,
    ) -> (usize, bool) {
        let (at, new) = self.known(part, key);
        self.0[at].refused = Some((text.into(), why));
        (at, new)
    }

    /// Forgets the run's theme, as another takes its place.
    pub(super) fn forget_theme(&mut self) {
        for read in &mut self.0 {
            if read.part == Part::Theme {
                (read.good, read.refused) = (None, None);
            }
        }
    }

    /// Takes `text`, which file `read` was saved as, into `library`, and tries again what was
    /// refused before.
    pub(super) fn saved(
        &mut self,
        read: usize,
        text: &str,
        library: &mut Library,
        disk: &mut Disk<'_>,
    ) -> Saved {
        let mut saved = Saved::default();
        let file = &mut self.0[read];
        // A theme that isn't the run's any more.
        if file.part == Part::Theme && file.good.is_none() && file.refused.is_none() {
            return saved;
        }
        if file.good.as_deref() == Some(text) {
            // As it was. If it had been refused since, saying so ends that.
            if file.refused.take().is_some() {
                saved.took.push(file.key.clone());
            }
            return saved;
        }
        let before: Vec<_> = self.0.iter().map(|read| read.refused.clone()).collect();
        self.0[read].refused = Some((text.into(), Vec::new()));
        self.try_each(library, disk, &mut saved);
        if self.pending().count() > 1 {
            self.try_together(library, disk, &mut saved);
        }
        for (at, (file, before)) in self.0.iter().zip(before).enumerate() {
            // Whoever saved the file hears what's wrong with it, though it's what was wrong before.
            let known = before.filter(|_| at != read);
            let known = known.map_or_else(Vec::new, |(_, why)| why);
            let why = file.refused.iter().flat_map(|(_, why)| why);
            for one in why.take(MOST_TOLD) {
                if !known.contains(one) && !saved.refused.contains(one) {
                    saved.refused.push(one.clone());
                }
            }
        }
        saved
    }

    /// The places of the files whose saved texts were refused.
    fn pending(&self) -> impl Iterator<Item = usize> + '_ {
        let reads = self.0.iter().enumerate();
        reads.filter_map(|(at, read)| read.refused.as_ref().map(|_| at))
    }

    /// Gives `library` each refused text on its own, until none of them reads.
    fn try_each(&mut self, library: &mut Library, disk: &mut Disk<'_>, saved: &mut Saved) {
        let mut more = true;
        while std::mem::take(&mut more) {
            let pending: Vec<usize> = self.pending().collect();
            for at in pending {
                let read = &mut self.0[at];
                let Some((text, why)) = &mut read.refused else {
                    continue;
                };
                match give(library, read.part, &read.key, text, disk) {
                    Ok(()) => {
                        saved.took.push(read.key.clone());
                        read.good = Some(text.clone());
                        read.refused = None;
                        more = true;
                    }
                    Err(found) => *why = found,
                }
            }
        }
    }

    /// Gives a library anew every file's last text at once: two files may fit each other only as
    /// both were saved, such as after a component or a token was renamed in each.
    ///
    /// If that has faults, it tries again without the files they're in. `library` stays as it was
    /// if no two fit.
    fn try_together(&mut self, library: &mut Library, disk: &mut Disk<'_>, saved: &mut Saved) {
        let mut pending: Vec<usize> = self.pending().collect();
        while pending.len() > 1 {
            match self.anew(&pending, library, disk) {
                Ok(made) => {
                    *library = made;
                    for at in pending {
                        let read = &mut self.0[at];
                        read.good = read.refused.take().map(|(text, _)| text);
                        saved.took.push(read.key.clone());
                    }
                    return;
                }
                Err(found) => {
                    let before = pending.len();
                    let at_fault = |key: &str| found.iter().any(|one| *one.file == *key);
                    pending.retain(|&at| !at_fault(&self.0[at].key));
                    if pending.len() == before {
                        return;
                    }
                }
            }
        }
    }

    /// A library of every file's text, those of `pending` as they were saved. Each file that `was`
    /// holds keeps its [`FileId`](gg_ui::FileId), and the revision goes on from `was`'s, so the UIs
    /// take it up like any change.
    fn anew(
        &self,
        pending: &[usize],
        was: &Library,
        disk: &mut Disk<'_>,
    ) -> std::result::Result<Library, Vec<Diagnostic>> {
        let mut made = Library::new();
        let text = |at: usize| {
            let read = &self.0[at];
            let saved = read.refused.as_ref().filter(|_| pending.contains(&at));
            saved.map(|(text, _)| text).or(read.good.as_ref())
        };
        // Each file is there empty first, in its place, so the order of those below doesn't matter.
        let held = |&at: &usize| (self.0[at].part == Part::File).then(|| was.file(&self.0[at].key));
        let mut files: Vec<usize> = (0..self.0.len()).filter(|at| text(*at).is_some()).collect();
        files.sort_by_key(|at| held(at).flatten().map_or(u32::MAX, |id| id.0));
        if files.iter().any(|&at| &*self.0[at].key == LIBRARY) {
            made.set_embedded(LIBRARY, "")?;
        }
        for &at in files.iter().filter(|at| held(at).flatten().is_some()) {
            made.load(&self.0[at].key, "", disk)?;
        }
        // Tokens, then the library that reads them, then what uses it.
        files.sort_by_key(|&at| match (self.0[at].part, &*self.0[at].key) {
            (Part::Engine, DEFAULT_THEME) => 0,
            (Part::Theme, _) => 1,
            (Part::Engine, _) => 2,
            (Part::File, _) => 3,
        });
        loop {
            let (before, mut faults) = (files.len(), Vec::new());
            files.retain(|&at| {
                let (read, text) = (&self.0[at], text(at).expect("it has a text"));
                let given = give(&mut made, read.part, &read.key, text, disk);
                given.map_err(|found| faults.extend(found)).is_err()
            });
            if files.is_empty() {
                break;
            }
            if files.len() == before {
                return Err(faults);
            }
        }
        while made.revision() <= was.revision() {
            made.refresh();
        }
        Ok(made)
    }
}

/// Gives `library` `text` as its `part` at `key`.
pub(super) fn give(
    library: &mut Library,
    part: Part,
    key: &str,
    text: &str,
    disk: &mut Disk<'_>,
) -> std::result::Result<(), Vec<Diagnostic>> {
    match part {
        Part::File => library.load(key, text, disk).map(|_| ()),
        Part::Theme => library.set_theme(Some((key, text))),
        Part::Engine => library.set_embedded(key, text),
    }
}

/// Whether the file at `key` from the asset root replaces one of the engine's, rather than being a
/// UI of the game's own.
pub(crate) fn is_engines(key: &str) -> bool {
    key == OWN_LIBRARY || key.starts_with(SCREENS)
}

/// A UI file or a theme, checked for a game's package.
pub(crate) struct Checked {
    pub(crate) text: String,
    /// The fonts, images and sounds it names, or a file it uses or its theme does, each once. Not
    /// the engine's own, which every run has.
    pub(crate) named: Vec<(AssetKind, String)>,
}

/// Reads the file at `key` under asset root `root`, and checks it as a run would that starts with
/// `theme`, another path under it: a UI file, or a `.theme` if `is_theme`.
///
/// Fails as [`Context::add_ui`](crate::Context::add_ui) and
/// [`Context::set_ui_theme`](crate::Context::set_ui_theme) do.
pub(crate) fn check(
    root: &Path,
    key: &str,
    theme: Option<&str>,
    is_theme: bool,
) -> Result<Checked> {
    let files = Files::default();
    let mut disk = Disk {
        files: &files,
        root: Some(root),
        embedded: &[],
        read: Vec::new(),
    };
    let text = read(&disk.at(key), &files)?;
    let mut library = Library::new();
    let mut given = |part: Part, key: &str, text: &str, library: &mut Library| {
        let given = give(library, part, key, text, &mut disk);
        given.map_err(|found| refused(key, &found))
    };
    if key != OWN_LIBRARY
        && let Ok(own) = read(&root.join(OWN_LIBRARY), &files)
    {
        given(Part::Engine, LIBRARY, &own, &mut library)?;
    }
    if let Some(theme) = theme.filter(|_| !is_theme) {
        let text = read(&root.join(theme), &files)?;
        given(Part::Theme, theme, &text, &mut library)?;
    }
    // A theme's own names are those of the library's styles, which read its tokens.
    let part = match (is_theme, key) {
        (true, _) => Part::Theme,
        (false, OWN_LIBRARY) => Part::Engine,
        (false, _) => Part::File,
    };
    let key = if part == Part::Engine { LIBRARY } else { key };
    given(part, key, &text, &mut library)?;
    let held = if is_theme { LIBRARY } else { key };
    let id = library.file(held).expect("it was just loaded");
    let engines = |kind: AssetKind, name: &str| match kind {
        AssetKind::Font => name == "inter" || name == "inter-bold",
        AssetKind::Image | AssetKind::Sound => name.starts_with("gg:"),
    };
    let named = library
        .assets(id)
        .filter(|&(kind, name)| !engines(kind, name));
    let named = named.map(|(kind, name)| (kind, name.to_owned())).collect();
    Ok(Checked { text, named })
}
