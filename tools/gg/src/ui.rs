//! `gg ui check`: checks UI files and themes as a game reads them, without running one.
//!
//! gg-ui parses and checks them. This module finds the files, reads what they `use`, and looks in
//! the project for the fonts, images and sounds they name.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gg_api::asset::{self, AssetKind as FileKind, SOUND_EXTENSIONS, has_extension};
use gg_api::{Failure, Project};
use gg_ui::{AssetKind, DEFAULT_THEME, Diagnostic, LIBRARY, Library, Source};
use serde_json::{Map, Value, json};

use crate::codes;

/// The engine's fonts, by the names a UI gives them.
const FONTS: [&str; 2] = ["inter", "inter-bold"];

/// The engine's sounds, which a UI names `gg:move`: the files of gg-engine's `assets/front_end`.
const SOUNDS: [&str; 9] = [
    "back", "change", "close", "confirm", "deny", "move", "open", "start", "sting",
];

/// The engine's images, which a UI names `gg:mark` and `gg:mark_small`.
const IMAGES: [&str; 2] = ["mark", "mark_small"];

/// The folder that the engine's screens go by, for a `use` and for a game's that replace them.
const SCREENS: &str = "ui/front_end/";

/// Where those are in the engine's checkout.
const FRONT_END: &str = "crates/gg-engine/assets/front_end";

/// The game's file that replaces the engine's library.
const OWN_LIBRARY: &str = "ui/gg.ui";

/// The most faults an MCP answer holds, so a broken file doesn't fill an agent's context.
const MOST_ANSWERED: usize = 50;

/// The most characters of a line that a fault quotes.
const MOST_QUOTED: usize = 120;

/// What `gg ui check` checks.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Check {
    /// By path from the working directory, or else from the project's asset root. Empty for every
    /// UI file and theme of the project.
    files: Vec<String>,
    /// The theme the files are drawn with, named as they are. `None` for the one that their
    /// project's manifest names, or else the engine's alone.
    theme: Option<String>,
    /// The folder of the project gg works in, for files that are in none.
    project: Option<PathBuf>,
}

impl Check {
    /// Fails with `gg.args` for a file that's neither a UI's nor a theme, and for no file outside a
    /// project.
    pub(crate) fn new(
        files: Vec<String>,
        theme: Option<String>,
        project: Option<PathBuf>,
    ) -> Result<Self, Failure> {
        let bad = |message: String| Err(Failure::new(codes::GG_ARGS, message));
        if let Some(other) = files.iter().find(|file| !is_ui(file) && !is_theme(file)) {
            return bad(format!(
                "`gg ui check` takes `.ui` and `.theme` files, not `{other}`: without a file, it \
                 checks every one of the project"
            ));
        }
        if let Some(other) = theme.as_ref().filter(|theme| !is_theme(theme)) {
            return bad(format!("`--theme` takes a `.theme` file, not `{other}`"));
        }
        if files.is_empty() && project.is_none() {
            return bad(
                "outside a project, `gg ui check` takes the files to check: name them, run it in a \
                 game's folder, or name the game's with `--project`"
                    .to_owned(),
            );
        }
        Ok(Self {
            files,
            theme,
            project,
        })
    }

    /// What MCP's `ui` asks with `check`, for the project whose manifest is at `project`.
    ///
    /// Fails with `gg.args` as [`new`](Self::new) does, and for arguments that aren't text.
    pub(crate) fn from_arguments(
        arguments: &Map<String, Value>,
        project: Option<&Path>,
    ) -> Result<Self, Failure> {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let files = arguments.get("check").and_then(Value::as_array);
        let files = files.and_then(|files| files.iter().map(text).collect());
        let Some(files) = files else {
            let message = "`check` is an array of files' paths: `[]` for every one of the project";
            return Err(Failure::new(codes::GG_ARGS, message));
        };
        let theme = match arguments.get("theme") {
            None | Some(Value::Null) => None,
            Some(theme) => match text(theme) {
                Some(theme) => Some(theme),
                None => return Err(Failure::new(codes::GG_ARGS, "`theme` is a theme's path")),
            },
        };
        let project = project.and_then(Path::parent).map(Path::to_owned);
        Self::new(files, theme, project)
    }
}

/// What a check found.
#[derive(Debug)]
pub(crate) struct Checked {
    files: usize,
    /// The themes they were checked with, as its caller can open them: one, unless the files are of
    /// several projects.
    themes: Vec<String>,
    /// Whether a file outside every project names assets, so nothing says if they're there.
    unsought: bool,
    /// What's wrong, and what's likely wrong ([`Fault::warns`]).
    faults: Vec<Fault>,
}

impl Checked {
    /// Whether nothing is wrong. What only warns doesn't fail a check.
    pub(crate) fn passed(&self) -> bool {
        self.faults.iter().all(|fault| fault.warns)
    }

    /// A line of JSON for each fault, then one for the check.
    pub(crate) fn lines(&self) -> impl Iterator<Item = String> {
        let faults = self.faults.iter().map(Fault::json);
        faults.chain([self.whole().to_string()])
    }

    /// The check as one JSON object, its first [`MOST_ANSWERED`] faults in it.
    pub(crate) fn answer(&self) -> String {
        let mut whole = self.whole();
        let more = self.faults.len().saturating_sub(MOST_ANSWERED);
        if more > 0 {
            whole["found_more"] = json!(more);
        }
        let mut answer = whole.to_string();
        answer.pop();
        let found = self.faults.iter().take(MOST_ANSWERED).map(Fault::json);
        let found = found.collect::<Vec<_>>().join(",");
        format!("{answer},\"found\":[{found}]}}")
    }

    fn whole(&self) -> Value {
        let warnings = self.faults.iter().filter(|fault| fault.warns).count();
        let mut whole = json!({
            "ui_check": if self.passed() { "passed" } else { "failed" },
            "files": self.files,
            "faults": self.faults.len() - warnings,
            "warnings": warnings,
            "theme": match self.themes.is_empty() {
                true => "the engine's default".to_owned(),
                false => self.themes.join(", "),
            },
        });
        if self.unsought {
            whole["note"] = json!(
                "a file is in no project, so the fonts, images and sounds it names weren't looked \
                 for: `--project` names one to look in"
            );
        }
        if !self.passed() {
            whole["reference"] = json!(reference());
        }
        whole
    }
}

/// The checkout of the engine that gg was built from, which may be gone.
fn engine() -> &'static Path {
    let gg = Path::new(env!("CARGO_MANIFEST_DIR"));
    gg.ancestors().nth(2).unwrap_or(gg)
}

/// Where the language's reference is: gg-ui's root.
fn reference() -> String {
    let root = engine().join("crates/gg-ui/src/lib.rs");
    match root.is_file() {
        true => root.display().to_string(),
        false => "`cargo doc -p gg-ui --open`".to_owned(),
    }
}

/// What's wrong, where, and what to write instead.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Fault {
    /// Its path from the working directory, or whole if it's elsewhere.
    file: String,
    /// From 1, and the column in characters. 0 for what has no place in the file.
    place: (u32, u32),
    /// Whether it's only likely a mistake, and a game takes the file.
    warns: bool,
    code: &'static str,
    message: String,
    /// The line it's on, trimmed. Empty without a place.
    source: String,
}

impl Fault {
    /// Its fields in the order a reader wants them: the place first.
    fn json(&self) -> String {
        let (line, column) = self.place;
        let mut json = format!("{{\"file\":{}", json!(self.file));
        if line > 0 {
            json += &format!(",\"line\":{line},\"column\":{column}");
        }
        let level = if self.warns { "warning" } else { "error" };
        let (code, message) = (json!(self.code), json!(self.message));
        json += &format!(",\"level\":\"{level}\",\"code\":{code},\"message\":{message}");
        if !self.source.is_empty() {
            json += &format!(",\"source\":{}", json!(self.source));
        }
        json + "}"
    }
}

/// Checks what `asked` says, each file with those it uses.
///
/// Fails with `gg.args` if gg can't tell which folder it runs in, and as `Project::read` does.
pub(crate) fn check(asked: &Check) -> Result<Checked, Failure> {
    let here = std::env::current_dir().map_err(|error| {
        let message = format!("can't tell which directory gg runs in: {error}");
        Failure::new(codes::GG_ARGS, message)
    })?;
    let project = asked.project.as_deref();
    let home = project.map(read_project).transpose()?.map(|(root, _)| root);
    let found = |given: &str| {
        let path = here.join(given);
        let under = home.as_ref().map(|home| home.join(given));
        match under {
            Some(under) if !path.exists() && under.exists() => under,
            _ => path,
        }
    };
    let theme = asked.theme.as_deref().map(found);
    let files: Vec<PathBuf> = match &home {
        Some(home) if asked.files.is_empty() => {
            let files = asset::files(home).0.into_iter();
            let files = files.filter(|file| is_ui(&file.path) || is_theme(&file.path));
            files.map(|file| file.file).collect()
        }
        _ => asked.files.iter().map(|given| found(given)).collect(),
    };
    let mut faults = Vec::new();
    let mut benches: Vec<Bench> = Vec::new();
    for path in &files {
        let folder = path.parent().unwrap_or(&here);
        let inside = Project::find(folder).or(asked.project.clone());
        let outside = if path.starts_with(&here) {
            &here
        } else {
            folder
        };
        let from = inside.as_deref().unwrap_or(outside);
        let at = match benches.iter().position(|bench| bench.from == from) {
            Some(at) => at,
            None => {
                let (root, own) = match &inside {
                    Some(project) => {
                        let (root, theme) = read_project(project)?;
                        (Root::of_project(root), theme)
                    }
                    None => (Root::outside(outside, folder), None),
                };
                let theme = theme.clone().or(own);
                let (bench, wrong) = Bench::new(from, root, theme, &here);
                faults.extend(wrong);
                benches.push(bench);
                benches.len() - 1
            }
        };
        faults.extend(benches[at].check(path));
    }
    faults.extend(benches.iter_mut().flat_map(Bench::warnings));
    // A file that several use, or that's checked itself, gives its faults each time.
    let mut told = HashSet::new();
    faults.retain(|fault| told.insert(fault.clone()));
    Ok(Checked {
        files: files.len(),
        themes: (benches.iter())
            .filter_map(|bench| Some(shown(bench.theme.as_deref()?, &here)))
            .collect(),
        unsought: benches.iter().any(|bench| bench.files.unsought),
        faults,
    })
}

/// The asset root of the project in folder `dir`, and where the theme that its manifest names is.
///
/// Fails as `Project::read` does.
fn read_project(dir: &Path) -> Result<(PathBuf, Option<PathBuf>), Failure> {
    let project = Project::read(dir)?;
    let root = project.assets_dir(dir);
    let theme = project.theme.map(|theme| root.join(theme));
    Ok((root, theme))
}

/// Files of one asset root, checked together with one theme.
struct Bench {
    /// The project's folder, or the root outside one.
    from: PathBuf,
    files: Files,
    library: Library,
    /// Where the theme is that its files are drawn with, over the engine's.
    theme: Option<PathBuf>,
    /// Whether that theme was refused, so files are checked without its tokens.
    themeless: bool,
    /// The themes checked by themselves.
    alone: Vec<PathBuf>,
}

impl Bench {
    /// A bench with the theme at `theme`, and what's wrong with that and with the engine's own
    /// files, or the game's in their place.
    fn new(from: &Path, root: Root, theme: Option<PathBuf>, here: &Path) -> (Self, Vec<Fault>) {
        let mut bench = Self {
            from: from.to_owned(),
            files: Files {
                root,
                here: here.to_owned(),
                read: HashMap::new(),
                unsought: false,
            },
            library: Library::new(),
            theme,
            themeless: false,
            alone: Vec::new(),
        };
        let (library, mut faults) = bench.engines();
        bench.library = library;
        if let Some(theme) = bench.theme.clone() {
            faults.extend(bench.set_theme(&theme));
            bench.themeless = bench.library.theme().is_none();
        }
        (bench, faults)
    }

    /// A library of the engine's files as a run starts with them, and what's wrong with them: the
    /// source's, if it's there, and the game's `ui/gg.ui`.
    fn engines(&mut self) -> (Library, Vec<Fault>) {
        let (mut library, mut faults) = (Library::new(), Vec::new());
        for own in [DEFAULT_THEME, LIBRARY] {
            let path = match own == LIBRARY && self.files.root.has(OWN_LIBRARY) {
                true => self.files.root.dir.join(OWN_LIBRARY),
                false => self.files.root.engine.join("crates/gg-ui/assets").join(own),
            };
            let Ok(text) = self.files.open(own, &path) else {
                continue;
            };
            if let Err(found) = library.set_embedded(own, &text) {
                faults.extend(self.told(found));
            }
        }
        (library, faults)
    }

    /// Warnings on checked files (`ui.no_prompts`) and themes (`ui.no_token`).
    ///
    /// Any UI of the game may read a theme token, so every one of the project is loaded to check
    /// themes.
    fn warnings(&mut self) -> Vec<Fault> {
        let mut faults = Vec::new();
        let file_warnings = self
            .library
            .warnings()
            .into_iter()
            .filter(|one| one.code != gg_ui::codes::UI_NO_TOKEN)
            .collect();
        let file_warnings = self.told(file_warnings).into_iter();
        faults.extend(file_warnings.map(|fault| Fault {
            warns: true,
            ..fault
        }));
        let themes: Vec<PathBuf> = self.alone.drain(..).chain(self.theme.clone()).collect();
        for theme in themes {
            let (mut library, _) = self.engines();
            let name = self.files.root.name(&theme);
            let Ok(text) = self.files.open(&name, &theme) else {
                continue;
            };
            if library.set_theme(Some((&name, &text))).is_err() {
                continue;
            }
            let uis = self.files.root.paths().filter(|path| is_ui(path));
            let uis = uis.filter(|path| *path != OWN_LIBRARY).map(str::to_owned);
            for ui in uis.collect::<Vec<_>>() {
                if let Ok(text) = self.files.read(&ui) {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a file's faults are reported when that file is checked"
                    )]
                    let _ = library.load(&ui, &text, &mut self.files);
                }
            }
            let theme_warnings = library
                .warnings()
                .into_iter()
                .filter(|one| one.code == gg_ui::codes::UI_NO_TOKEN)
                .collect();
            let warnings = self.told(theme_warnings).into_iter();
            faults.extend(warnings.map(|fault| Fault {
                warns: true,
                ..fault
            }));
        }
        faults
    }

    /// What's wrong with the file at `path`, and with those it uses.
    fn check(&mut self, path: &Path) -> Vec<Fault> {
        let name = self.files.root.name(path);
        // The engine's own two files, and the game's library in place of the engine's, aren't
        // loaded as others are.
        let own = match self.files.root.held {
            Some(_) => (name == OWN_LIBRARY).then_some(LIBRARY),
            None => [LIBRARY, DEFAULT_THEME]
                .into_iter()
                .find(|own| path.ends_with(own)),
        };
        if let Some(own) = own {
            return match self.files.open(own, path) {
                Ok(text) => match self.engines().0.set_embedded(own, &text) {
                    Ok(()) => Vec::new(),
                    Err(found) => self.told(found),
                },
                Err(faults) => faults,
            };
        }
        if is_theme(&name) {
            // It's checked over the engine's default, whatever the bench's is.
            let library = self.engines().0;
            let before = std::mem::replace(&mut self.library, library);
            let faults = self.set_theme(path);
            self.library = before;
            self.alone.push(path.to_owned());
            return faults;
        }
        let text = match self.files.open(&name, path) {
            Ok(text) => text,
            Err(faults) => return faults,
        };
        let file = match self.library.load(&name, &text, &mut self.files) {
            Ok(file) => file,
            Err(mut found) => {
                found.retain(|one| !(self.themeless && one.code == gg_ui::codes::UI_NO_TOKEN));
                return self.told(found);
            }
        };
        let named = self.library.assets(file);
        let named = named.map(|(kind, name)| (kind, name.to_owned())).collect();
        let mut texts: Vec<&str> = self.library.reaches(file).collect();
        texts.extend(self.library.theme());
        self.files.missing(named, &texts)
    }

    /// Sets the theme at `path`, and says what's wrong with it. A theme that's refused isn't set.
    fn set_theme(&mut self, path: &Path) -> Vec<Fault> {
        let name = self.files.root.name(path);
        let text = match self.files.open(&name, path) {
            Ok(text) => text,
            Err(faults) => return faults,
        };
        if let Err(found) = self.library.set_theme(Some((&name, &text))) {
            return self.told(found);
        }
        let library = self.library.file(LIBRARY);
        let named = library
            .into_iter()
            .flat_map(|file| self.library.assets(file));
        let named = named.map(|(kind, name)| (kind, name.to_owned()));
        // The engine's styles read none of a theme's own tokens, so those go by their files' kinds.
        let own = values(&text).into_iter();
        let own = own.filter_map(|value| Some((kind_of(value.text)?, value.text.to_owned())));
        let mut named: Vec<_> = named.chain(own).collect();
        named.sort_unstable();
        named.dedup();
        // A name that only the default theme has is the engine's.
        named.retain(|(_, name)| values(&text).iter().any(|value| value.text == name));
        self.files.missing(named, &[&name])
    }

    /// `found` as faults, each with what only the project can say.
    fn told(&self, found: Vec<Diagnostic>) -> Vec<Fault> {
        let told = found.into_iter().map(|one| {
            let place = (one.line, one.column);
            let mut fault = self
                .files
                .fault(&one.file, place, one.code.as_str(), one.message);
            let text = self.files.read.get(&*one.file).map(|(_, text)| &**text);
            let name = text.and_then(|text| name_at(text, place)).unwrap_or("");
            let in_ui = is_ui(&one.file);
            let elsewhere = match one.code {
                code if code == gg_ui::codes::UI_NO_TOKEN && in_ui && self.theme.is_none() => {
                    self.files.holder(name, is_theme).map(|theme| {
                        let at = shown(&self.files.root.dir.join(theme), &self.files.here);
                        format!(
                            "`{theme}` does: have the game start with it by `theme: \
                             Some(\"{theme}\")` in `project.ron`, or check with `--theme {at}`"
                        )
                    })
                }
                code if code == gg_ui::codes::UI_NO_STYLE
                    || code == gg_ui::codes::UI_NO_COMPONENT =>
                {
                    let what = &one.code.as_str()["ui.no_".len()..];
                    let file = self.files.holder(&format!("{what} {name}"), is_ui);
                    file.map(|file| format!("`{file}` has one: `use \"{file}\"`"))
                }
                _ => None,
            };
            if let Some(elsewhere) = elsewhere {
                let end = if fault.message.ends_with('?') {
                    ""
                } else {
                    "."
                };
                fault.message += &format!("{end} The project's {elsewhere}");
            }
            fault
        });
        told.collect()
    }
}

/// The files of an asset root, as checks read them.
struct Files {
    root: Root,
    /// The working directory, which faults' paths are from.
    here: PathBuf,
    /// Each file read, by its name: where it is, and its text.
    read: HashMap<String, (PathBuf, String)>,
    /// Whether a file named assets that nothing says are there ([`Root::held`]).
    unsought: bool,
}

impl Source for Files {
    fn read(&mut self, name: &str) -> Result<String, String> {
        // The engine's screens, unless the game has its own.
        if let Some(screen) = name.strip_prefix(SCREENS)
            && !self.root.has(name)
        {
            let path = self.root.engine.join(FRONT_END).join(screen);
            if let Ok(text) = read(&path) {
                self.read.insert(name.to_owned(), (path, text.clone()));
                return Ok(text);
            }
        }
        if self.root.held.is_some() && !self.root.has(name) {
            let root = self.root.called(&self.here);
            let near = self.root.suggest(name, &[], is_ui);
            let near =
                near.unwrap_or(". A `use` is a path from there, such as `ui/common.ui`".into());
            return Err(format!("{root} has no such file{near}"));
        }
        let path = self.root.dir.join(name);
        let text = read(&path)?;
        self.read.insert(name.to_owned(), (path, text.clone()));
        Ok(text)
    }
}

impl Files {
    /// The text of the file at `path`, kept as `name`'s.
    ///
    /// Fails with a fault, `ui.no_file`, if it can't be read.
    fn open(&mut self, name: &str, path: &Path) -> Result<String, Vec<Fault>> {
        match read(path) {
            Ok(text) => {
                let kept = (path.to_owned(), text.clone());
                self.read.insert(name.to_owned(), kept);
                Ok(text)
            }
            Err(why) => {
                let alike = |path: &str| match is_theme(name) {
                    true => is_theme(path),
                    false => is_ui(path),
                };
                let near = self.root.suggest(name, &[], alike).unwrap_or_default();
                let mut fault = self.fault(
                    name,
                    (0, 0),
                    gg_ui::codes::UI_NO_FILE.as_str(),
                    format!("{why}{near}"),
                );
                fault.file = shown(path, &self.here);
                Err(vec![fault])
            }
        }
    }

    fn fault(&self, name: &str, place: (u32, u32), code: &'static str, message: String) -> Fault {
        let read = self.read.get(name);
        let source = match (read, place.0) {
            (Some((_, text)), 1..) => line(text, place.0).trim(),
            _ => "",
        };
        let source = match source.char_indices().nth(MOST_QUOTED) {
            Some((at, _)) => format!("{}…", &source[..at]),
            None => source.to_owned(),
        };
        Fault {
            file: read.map_or(name.to_owned(), |(path, _)| shown(path, &self.here)),
            place,
            warns: false,
            code,
            message,
            source,
        }
    }

    /// A fault for each asset of `named` that isn't there, at each place in the files `texts` that
    /// names it. The first of them is the file checked, which takes one that has no place.
    fn missing(&mut self, named: Vec<(AssetKind, String)>, texts: &[&str]) -> Vec<Fault> {
        let mut faults = Vec::new();
        for (kind, asset) in named {
            // Data's way to say no image, such as an empty slot's.
            if asset.is_empty() {
                continue;
            }
            let Some(why) = self.root.lacks(kind, &asset, &self.here) else {
                self.unsought |= self.root.held.is_none() && !is_engines(kind, &asset);
                continue;
            };
            let code = match kind {
                AssetKind::Font => "asset.no_font",
                AssetKind::Image => "asset.no_texture",
                AssetKind::Sound => "asset.no_sound",
            };
            let before = faults.len();
            for name in texts {
                let Some((_, text)) = self.read.get(*name) else {
                    continue;
                };
                let places = values(text).into_iter();
                let places = places.filter(|value| value.text == asset);
                faults.extend(places.map(|value| self.fault(name, value.place, code, why.clone())));
            }
            if let (true, Some(first)) = (faults.len() == before, texts.first()) {
                faults.push(self.fault(first, (0, 0), code, why));
            }
        }
        faults.sort_by(|a, b| (&a.file, a.place).cmp(&(&b.file, b.place)));
        faults
    }

    /// The first of the project's files that `fits` to have a line that starts with `name`, such as
    /// a theme's token, or with a style's or a component's word before it.
    fn holder(&self, name: &str, fits: impl Fn(&str) -> bool) -> Option<&str> {
        let starts = |line: &str| {
            let rest = line.trim_start().strip_prefix(name);
            !name.is_empty() && rest.is_some_and(|rest| !rest.starts_with(in_name))
        };
        let mut paths = self.root.paths().filter(|path| fits(path));
        paths.find(|path| {
            let text = read(&self.root.dir.join(path));
            text.is_ok_and(|text| text.lines().any(starts))
        })
    }
}

/// Where the names that a file writes lead.
struct Root {
    /// The project's asset root. Outside a project, the working directory, or the file's own
    /// folder if it's elsewhere.
    dir: PathBuf,
    /// What's under it. `None` outside a project, where nothing says which files are a game's.
    held: Option<Held>,
    /// The engine's checkout, whose own files a run reads: the one that gg was built from, or the
    /// one that the file itself is in.
    engine: PathBuf,
}

struct Held {
    /// Every file's path from the root, `/` between parts, in order.
    paths: Vec<String>,
    /// The path and the kind of each asset with an ID file, by its ID.
    ids: HashMap<String, (String, FileKind)>,
}

impl Root {
    /// The asset root at `dir`, and what it holds.
    fn of_project(dir: PathBuf) -> Self {
        let ids = asset::scan(&dir).assets.into_iter().filter_map(|asset| {
            let id = asset.meta?.ok()?.id.to_string();
            Some((id, (asset.path, asset.kind)))
        });
        let held = Held {
            paths: (asset::files(&dir).0.into_iter())
                .map(|file| file.path)
                .collect(),
            ids: ids.collect(),
        };
        Self {
            dir,
            held: Some(held),
            engine: engine().to_owned(),
        }
    }

    /// For the files in `folder`, which is in no project, named from `dir`.
    fn outside(dir: &Path, folder: &Path) -> Self {
        let inside = |engine: &&Path| engine.join("crates/gg-ui/src/lib.rs").is_file();
        let around = folder.ancestors().find(inside);
        Self {
            dir: dir.to_owned(),
            held: None,
            engine: around.unwrap_or(engine()).to_owned(),
        }
    }

    fn paths(&self) -> impl Iterator<Item = &str> {
        let held = self.held.iter();
        held.flat_map(|held| held.paths.iter().map(String::as_str))
    }

    /// Whether the project holds `path`, in the case it's written in.
    fn has(&self, path: &str) -> bool {
        self.paths().any(|held| held == path)
    }

    /// What the file at `path` is called in `use` and in messages: its path from the root. One of
    /// the engine's screens goes by the path that a game replaces it at.
    fn name(&self, path: &Path) -> String {
        if self.held.is_none()
            && path.parent() == Some(&*self.engine.join(FRONT_END))
            && let Some(name) = path.file_name()
        {
            return format!("{SCREENS}{}", name.to_string_lossy());
        }
        let name = path.strip_prefix(&self.dir).unwrap_or(path);
        let parts = name.iter().map(|part| part.to_string_lossy());
        match name.is_absolute() {
            true => name.display().to_string(),
            false => parts.collect::<Vec<_>>().join("/"),
        }
    }

    /// Why a game here has no `kind` called `name`, and what to write. `None` if it has one, or if
    /// nothing says.
    fn lacks(&self, kind: AssetKind, name: &str, here: &Path) -> Option<String> {
        if is_engines(kind, name) {
            return None;
        }
        let own = match kind {
            AssetKind::Font => None,
            AssetKind::Image => Some(("image", &IMAGES[..])),
            AssetKind::Sound => Some(("sound", &SOUNDS[..])),
        };
        if let Some((what, own)) = own.filter(|_| name.starts_with("gg:")) {
            let own: Vec<String> = own.iter().map(|own| format!("`gg:{own}`")).collect();
            let own = own.join(", ");
            return Some(format!(
                "the engine has no {what} `{name}`: its own are {own}"
            ));
        }
        let held = self.held.as_ref()?;
        let (what, takes) = match kind {
            AssetKind::Font => (
                "font",
                "`inter`, `inter-bold`, or a `.ttf`, `.otf` or `.font` file",
            ),
            AssetKind::Image => ("image", "a `.png` or `.jpg` file"),
            AssetKind::Sound => (
                "sound",
                "a `.sound`, `.wav`, `.ogg`, `.flac` or `.mp3` file",
            ),
        };
        // A model's image is named by the model and its place in it.
        let model = name.rsplit_once('#').filter(|(_, image)| {
            kind == AssetKind::Image && image.bytes().all(|b| b.is_ascii_digit())
        });
        let asset = model.map_or(name, |(model, _)| model);
        let fits = |file: FileKind| match model {
            Some(_) => file == FileKind::Model,
            None => match kind {
                AssetKind::Font => file == FileKind::Font,
                AssetKind::Image => file == FileKind::Texture,
                AssetKind::Sound => false,
            },
        };
        let root = self.called(here);
        // Sounds have no ID files.
        if kind != AssetKind::Sound && asset.parse::<asset::AssetId>().is_ok() {
            return match held.ids.get(asset) {
                Some((_, file)) if fits(*file) => None,
                Some((path, _)) => Some(format!(
                    "`{asset}` is the ID of `{path}`, which is no {what}: name {takes}"
                )),
                None => Some(format!(
                    "{root} has no {what} of ID `{asset}`: an asset's ID is in its ID file, \
                     `<file>.meta`. Its path names it too"
                )),
            };
        }
        let right = |path: &str| match kind {
            AssetKind::Sound => is_audio(path),
            _ => FileKind::of(Path::new(path)).is_some_and(fits),
        };
        match (self.has(asset), right(asset)) {
            (true, true) => None,
            (true, false) => Some(format!(
                "`{asset}` is no {what} that a game loads: name {takes}"
            )),
            (false, _) => {
                let own = match kind {
                    AssetKind::Font => &FONTS[..],
                    _ => &[],
                };
                let near = self.suggest(asset, own, right);
                let near = near.unwrap_or_else(|| {
                    format!(". Add the file, or name {takes} by its path from there")
                });
                Some(format!("{root} has no {what} `{name}`{near}"))
            }
        }
    }

    /// What messages call it.
    fn called(&self, here: &Path) -> String {
        match &*shown(&self.dir, here) {
            "." => "the asset root".to_owned(),
            dir => format!("the asset root, {dir},"),
        }
    }

    /// The end of a message that suggests the name most like `name`, of `own` and the paths that
    /// fit: one with its file's name, whatever its extension, else one a few letters off.
    fn suggest(&self, name: &str, own: &[&str], fits: impl Fn(&str) -> bool) -> Option<String> {
        let stem = |path: &str| {
            let stem = Path::new(path).file_stem().unwrap_or_default();
            stem.to_string_lossy().to_lowercase()
        };
        let paths = self.paths().filter(|path| fits(path) && *path != name);
        let names = paths.chain(own.iter().copied());
        let far = |other: &str| (stem(other) != stem(name), distance(other, name));
        let (far, near) = names.map(|other| (far(other), other)).min()?;
        let like = !far.0 || far.1 <= name.len() / 4;
        like.then(|| format!("; did you mean `{near}`?"))
    }
}

/// Whether `name` is of a font, an image or a sound that the engine holds.
fn is_engines(kind: AssetKind, name: &str) -> bool {
    match kind {
        AssetKind::Font => FONTS.contains(&name),
        AssetKind::Image => (name.strip_prefix("gg:")).is_some_and(|own| IMAGES.contains(&own)),
        AssetKind::Sound => (name.strip_prefix("gg:")).is_some_and(|own| SOUNDS.contains(&own)),
    }
}

/// How many letters to add, drop or change to make `a` `b`, whatever their case.
fn distance(a: &str, b: &str) -> usize {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let mut row: Vec<usize> = (0..=b.chars().count()).collect();
    for (i, was) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, is) in b.chars().enumerate() {
            let changed = corner + usize::from(was != is);
            corner = row[j + 1];
            row[j + 1] = changed.min(corner + 1).min(row[j] + 1);
        }
    }
    row[row.len() - 1]
}

/// `path` as whoever runs gg can open it: from the working directory `here` if that's within a few
/// folders, or else whole.
///
/// From the working directory it has `/` between its parts on Windows too, as a `use` and a
/// manifest write it. So a file is called one thing, and its faults are told once.
fn shown(path: &Path, here: &Path) -> String {
    let above = here.ancestors().take(4);
    let above = above.filter(|above| above.parent().is_some());
    let near = above.enumerate().find_map(|(up, above)| {
        let under = path.strip_prefix(above).ok()?;
        let ups = std::iter::repeat_n(Path::new(".."), up);
        // Joining an empty path would add a `/`.
        let under = Some(under).filter(|under| !under.as_os_str().is_empty());
        let near: PathBuf = ups.chain(under).collect();
        let parts = near.iter().map(|part| part.to_string_lossy());
        Some(parts.collect::<Vec<_>>().join("/"))
    });
    match near {
        Some(near) if near.is_empty() => ".".to_owned(),
        Some(near) => near,
        // Whole, it's as the OS writes it, because Windows takes no `/` in some paths.
        None => path.components().collect::<PathBuf>().display().to_string(),
    }
}

/// Fails with why, for a message.
fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => "there's no such file".to_owned(),
        io::ErrorKind::InvalidData => "it isn't UTF-8 text".to_owned(),
        _ => format!("it can't be read: {error}"),
    })
}

fn is_ui(path: &str) -> bool {
    has_extension(Path::new(path), &["ui"])
}

fn is_theme(path: &str) -> bool {
    has_extension(Path::new(path), &["theme"])
}

fn is_audio(path: &str) -> bool {
    has_extension(Path::new(path), SOUND_EXTENSIONS)
}

/// The kind of asset that `value`, a token's, names by its extension.
fn kind_of(value: &str) -> Option<AssetKind> {
    match FileKind::of(Path::new(value)) {
        Some(FileKind::Font) => Some(AssetKind::Font),
        Some(FileKind::Texture) => Some(AssetKind::Image),
        _ => (is_audio(value) || value.starts_with("gg:")).then_some(AssetKind::Sound),
    }
}

/// Line `number`, from 1, of `text`.
fn line(text: &str, number: u32) -> &str {
    let mut lines = text.split('\n');
    lines.nth(number as usize - 1).unwrap_or_default()
}

fn in_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_-.".contains(c)
}

/// The name that `text` has at a place, a token's without its `$`.
fn name_at(text: &str, (number, column): (u32, u32)) -> Option<&str> {
    let line = line(text, number.max(1)).trim_start_matches('\u{feff}');
    let (start, _) = line.char_indices().nth(column.checked_sub(1)? as usize)?;
    let name = line[start..].trim_start_matches('$');
    Some(&name[..name.find(|c| !in_name(c)).unwrap_or(name.len())])
}

/// A word or a string that a UI file or a theme writes as a value.
struct Written<'a> {
    /// A string's without its quotes.
    text: &'a str,
    /// The line from 1, then the column in characters.
    place: (u32, u32),
}

/// The words and strings of `text` that are values: after a `:` or a `=` in their statement.
///
/// A name that's the same word, such as a node's, isn't one. gg-ui says which assets a file names,
/// and this says where.
fn values(text: &str) -> Vec<Written<'_>> {
    let mut found = Vec::new();
    for (number, line) in text.split('\n').enumerate() {
        let line = line.trim_start_matches('\u{feff}');
        let mut value = false;
        let mut at = 0;
        while let Some(c) = line[at..].chars().next() {
            let rest = &line[at..];
            // How much of `rest` is taken, and how much of that is a quote on each side.
            let (len, quote) = match c {
                '"' => (string(rest), 1),
                '/' if rest.starts_with("//") => break,
                // In a value, a colon is a name's: `gg:move`.
                c if c.is_alphanumeric() || c == '_' => {
                    let inside =
                        |c: char| c.is_alphanumeric() || "_-./".contains(c) || (value && c == ':');
                    (rest.find(|c| !inside(c)).unwrap_or(rest.len()), 0)
                }
                c => {
                    value = match c {
                        ':' | '=' => true,
                        '{' | '}' | ';' | ',' => false,
                        _ => value,
                    };
                    at += c.len_utf8();
                    continue;
                }
            };
            if value {
                let column = line[..at].chars().count() as u32 + 1;
                found.push(Written {
                    text: rest.get(quote..len - quote).unwrap_or_default(),
                    place: (number as u32 + 1, column),
                });
            }
            at += len;
        }
    }
    found
}

/// How many bytes the string that `rest` starts with takes, its quotes counted.
fn string(rest: &str) -> usize {
    let mut escaped = false;
    for (at, c) in rest.char_indices().skip(1) {
        match c {
            '"' if !escaped => return at + 1,
            _ => escaped = c == '\\' && !escaped,
        }
    }
    rest.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value is found where it's written, and a name, a comment or a binding isn't one.
    #[test]
    fn values_are_found_where_files_write_them() {
        let text = "\u{feff}// coin: coin.png\r\n\
                    data { coin: \"ui/coin.png\"; on: {coin} }\r\n\
                    é: \"a \\\" b\"; image coin { source: ui/coin.png; sound.press:gg:move }\n\
                    component Icon(name = coin, b) { text \"coin\" }\n\
                    open: \"";
        let found = values(text);
        let found: Vec<_> = (found.iter())
            .map(|value| (value.text, value.place))
            .collect();
        let want = [
            ("ui/coin.png", (2, 14)),
            ("a \\\" b", (3, 4)),
            ("ui/coin.png", (3, 35)),
            ("gg:move", (3, 60)),
            ("coin", (4, 23)),
            ("", (5, 7)),
        ];
        assert_eq!(found, want);
    }

    #[test]
    fn paths_are_shown_from_the_working_directory() {
        let here = Path::new("/home/me/game/src");
        let shown = |path: &str| shown(Path::new(path), here).replace('\\', "/");
        assert_eq!(shown("/home/me/game/src/a.ui"), "a.ui");
        assert_eq!(shown("/home/me/game/src"), ".");
        assert_eq!(shown("/home/me/game"), "..");
        assert_eq!(shown("/home/me/game/ui/a.ui"), "../ui/a.ui");
        assert_eq!(shown("/tmp/a.ui"), "/tmp/a.ui");
    }

    #[test]
    fn the_engines_sounds_are_its_files() {
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/gg-engine");
        let files = fs::read_dir(engine.join("assets/front_end")).expect("the engine's sounds");
        let files = files.map(|file| file.expect("a file").path());
        let sounds = files.filter(|path| path.extension().is_some_and(|found| found == "sound"));
        let names = sounds.filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()));
        let mut names: Vec<String> = names.collect();
        names.sort_unstable();
        assert_eq!(names, SOUNDS);
    }

    /// The tool API names a node's kind as files do.
    #[test]
    fn the_tool_apis_kinds_are_the_languages() {
        for kind in gg_ui::Kind::ALL {
            let name = json!(kind.name());
            let read = serde_json::from_value::<gg_api::UiKind>(name.clone());
            let back = read.map(|read| json!(read));
            assert_eq!(back.ok(), Some(name));
        }
    }

    /// An MCP answer holds the first faults, and counts the rest.
    #[test]
    fn an_answer_is_cut_short() {
        let fault = |line| Fault {
            file: "ui/hud.ui".to_owned(),
            place: (line, 1),
            warns: false,
            code: gg_ui::codes::UI_NO_TOKEN.as_str(),
            message: "no".to_owned(),
            source: String::new(),
        };
        let checked = Checked {
            files: 1,
            themes: Vec::new(),
            unsought: false,
            faults: (1..=MOST_ANSWERED as u32 + 2).map(fault).collect(),
        };
        let answer: Value = serde_json::from_str(&checked.answer()).expect("JSON");
        let found = answer["found"].as_array().expect("what it found");
        assert_eq!(found.len(), MOST_ANSWERED);
        assert_eq!(found[1]["line"], 2);
        assert_eq!(
            (&answer["found_more"], &answer["ui_check"]),
            (&json!(2), &json!("failed"))
        );
        assert_eq!(checked.lines().count(), MOST_ANSWERED + 3);
    }

    #[test]
    fn mcps_arguments_are_files_and_a_theme() {
        let asked = |arguments: Value| {
            let Value::Object(arguments) = arguments else {
                panic!("an object");
            };
            Check::from_arguments(&arguments, Some(Path::new("/game/project.ron")))
        };
        let want = Check {
            files: vec!["ui/hud.ui".to_owned()],
            theme: Some("ui/night.theme".to_owned()),
            project: Some(PathBuf::from("/game")),
        };
        let given = json!({"check": ["ui/hud.ui"], "theme": "ui/night.theme"});
        assert_eq!(asked(given), Ok(want));
        assert!(asked(json!({"check": [], "theme": null})).is_ok());
        for refused in [
            json!({"theme": "ui/night.theme"}),
            json!({"check": "ui/hud.ui"}),
            json!({"check": [3]}),
            json!({"check": [], "theme": 3}),
            json!({"check": ["project.ron"]}),
        ] {
            let code = asked(refused.clone()).err().map(|failure| failure.code);
            assert_eq!(code.as_deref(), Some(codes::GG_ARGS.as_str()), "{refused}");
        }
    }

    #[test]
    fn extensions_match_case_insensitively() {
        for sound in [
            "hit.wav",
            "HIT.WAV",
            "music.OGG",
            "loop.flac",
            "fx.Mp3",
            "ui.SOUND",
        ] {
            assert!(is_audio(sound), "{sound}");
            assert_eq!(kind_of(sound), Some(AssetKind::Sound), "{sound}");
        }
        assert!(is_ui("hud.UI"));
        assert!(is_theme("night.Theme"));
        assert!(!is_audio("hud.ui"));
        assert!(!is_ui("night.theme"));
        assert_eq!(kind_of("gg:move"), Some(AssetKind::Sound));
        assert_eq!(kind_of("coin.PNG"), Some(AssetKind::Image));
        assert_eq!(kind_of("inter.TTF"), Some(AssetKind::Font));
        assert_eq!(kind_of("notes.txt"), None);
    }
}
