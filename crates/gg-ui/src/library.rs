//! Every UI file and theme of a run, parsed, checked and compiled together.
//!
//! A change is all or nothing. What's loaded is compiled with every file that uses it, and kept
//! only if none of them has a fault. So a UI never sees a file that a save half broke.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};

use gg_diag::Code;

use crate::ast::File;
use crate::codes;
use crate::diag::{Checked, Diagnostic, Diags, Span, Text, brief};
use crate::host::{AssetKind, Source};
use crate::lex;
use crate::style;
use crate::syntax;
use crate::template::{self, Compiled};
use crate::theme::{Theme, Tokens};
use crate::value::Lit;

/// The path of the engine's own styles and components, which every file sees without a `use`.
pub const LIBRARY: &str = "gg.ui";

/// The path of the theme that every theme lies over.
pub const DEFAULT_THEME: &str = "default.theme";

/// The most files that a file reaches through `use`, itself and the library counted.
const MOST_FILES: usize = 64;

/// What a file that didn't parse whole is refused for too, though only for what it left out.
const FOLLOWS_FROM_SYNTAX: [Code; 6] = [
    codes::UI_NO_STYLE,
    codes::UI_NO_COMPONENT,
    codes::UI_NO_DATA,
    codes::UI_BAD_PARAM,
    codes::UI_NO_NODE,
    codes::UI_WRONG_TYPE,
];

/// The embedded [`LIBRARY`] and [`DEFAULT_THEME`], parsed and compiled once per process.
static EMBEDDED: LazyLock<Library> = LazyLock::new(Library::embedded);

/// Every file and theme loaded, parsed and checked.
#[derive(Clone, Debug)]
pub struct Library {
    default: Theme,
    theme: Option<Theme>,
    tokens: Tokens,
    files: Vec<Loaded>,
    by_path: HashMap<Arc<str>, FileId>,
    revision: u64,
    /// The revision that [`refresh`](Library::refresh) last made.
    refreshed: u64,
}

/// A file of a [`Library`]. It stays good, and the same file's, as the file is loaded again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId(pub u32);

#[derive(Clone, Debug)]
struct Loaded {
    file: Arc<File>,
    /// Every path it reached through `use`, itself first and the library last.
    reaches: Vec<Arc<str>>,
    compiled: Arc<Compiled>,
}

/// Files parsed and not yet kept, by path. In order, so diagnostics come the same each time.
type Staged = BTreeMap<Arc<str>, Arc<File>>;

/// A file and those it reaches, with what each one's names mean. The file is the first.
pub(crate) struct Linked<'a> {
    pub(crate) files: Vec<&'a File>,
    pub(crate) scopes: Vec<Scope<'a>>,
    pub(crate) tokens: &'a Tokens,
}

/// The styles and components in scope in a file, each by its file and its place there.
///
/// They are the file's own, else those of the last `use` that has one, else the library's.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scope<'a> {
    pub(crate) styles: HashMap<&'a str, (usize, usize)>,
    /// Without the file's own, for a style that extends the one it replaces.
    pub(crate) outer_styles: HashMap<&'a str, (usize, usize)>,
    pub(crate) components: HashMap<&'a str, (usize, usize)>,
}

impl Default for Library {
    fn default() -> Self {
        Self::new()
    }
}

impl Library {
    /// Holds the embedded [`LIBRARY`] and [`DEFAULT_THEME`].
    ///
    /// # Panics
    ///
    /// - Either embedded file has a fault, which this crate's tests rule out.
    pub fn new() -> Self {
        EMBEDDED.clone()
    }

    fn embedded() -> Self {
        let mut diags = Diags::default();
        let default = include_str!("../assets/default.theme");
        let default = Theme::parse(text(DEFAULT_THEME, default), &mut diags);
        let tokens = Tokens::resolve(&default, None, &mut diags);
        let mut library = Self {
            default,
            theme: None,
            tokens,
            files: Vec::new(),
            by_path: HashMap::new(),
            revision: 0,
            refreshed: 0,
        };
        library.need_tokens(&library.default, &library.tokens, &mut diags);
        let mut faults = diags.finish(DEFAULT_THEME);
        if faults.is_empty()
            && let Err(found) = library.set_embedded(LIBRARY, include_str!("../assets/gg.ui"))
        {
            faults = found;
        }
        let faults: Vec<String> = faults.iter().map(Diagnostic::to_string).collect();
        assert!(faults.is_empty(), "embedded UI: {}", faults.join("\n"));
        library
    }

    /// Parses `text` as the file at `path`, loading what it uses and isn't loaded through `source`.
    ///
    /// A file loaded before is replaced, in every file that uses it too. The theme is the one set
    /// now, so set it before loading files that read tokens of its own.
    ///
    /// # Errors
    ///
    /// With every fault found, of this file, those it uses and those that use it, up to 64. Nothing
    /// changes then: the file loaded before stays. A file that was refused for another's fault
    /// isn't tried again when that one is fixed, so load it again.
    pub fn load(&mut self, path: &str, text: &str, source: &mut dyn Source) -> Checked<FileId> {
        let _zone = gg_core::zone!("load a UI file");
        let mut diags = Diags::default();
        let mut staged = Staged::new();
        let path: Arc<str> = path.into();
        staged.insert(path.clone(), parse(&path, text, &mut diags));
        self.gather(&path, &mut staged, source, &mut diags);
        self.keep(staged, &path, diags)?;
        Ok(self.by_path[&path])
    }

    /// Sets the run's theme, its path and text, over the default. `None` is the default alone.
    ///
    /// # Errors
    ///
    /// With every fault found, of the theme and of each file loaded that can't be drawn with it.
    /// The theme set before stays.
    pub fn set_theme(&mut self, theme: Option<(&str, &str)>) -> Checked<()> {
        let mut diags = Diags::default();
        let theme = theme.map(|(path, given)| Theme::parse(text(path, given), &mut diags));
        let tokens = Tokens::resolve(&self.default, theme.as_ref(), &mut diags);
        self.restyle(tokens, theme.as_ref(), diags)?;
        self.theme = theme;
        Ok(())
    }

    /// Replaces the text of [`LIBRARY`] or [`DEFAULT_THEME`], for a development build that watches
    /// the engine's tree, or a game with a library of its own.
    ///
    /// # Errors
    ///
    /// As [`load`](Self::load) and [`set_theme`](Self::set_theme) do, and with `ui.no_file` for
    /// another path.
    pub fn set_embedded(&mut self, path: &str, given: &str) -> Checked<()> {
        let mut diags = Diags::default();
        match path {
            LIBRARY => {
                let path: Arc<str> = path.into();
                let file = parse(&path, given, &mut diags);
                if let Some(used) = file.uses.first() {
                    let message = "the library is what every file uses, so it uses none itself";
                    diags.add(&file.source, used.span, codes::UI_CYCLE, message);
                }
                self.keep(Staged::from([(path.clone(), file)]), &path, diags)
            }
            DEFAULT_THEME => {
                let default = Theme::parse(text(path, given), &mut diags);
                let tokens = Tokens::resolve(&default, self.theme.as_ref(), &mut diags);
                self.need_tokens(&default, &tokens, &mut diags);
                self.restyle(tokens, Some(&default), diags)?;
                self.default = default;
                Ok(())
            }
            _ => {
                let message = format!("the engine embeds `{LIBRARY}` and `{DEFAULT_THEME}`");
                Err(vec![Diagnostic {
                    code: codes::UI_NO_FILE,
                    file: path.into(),
                    line: 0,
                    column: 0,
                    message,
                }])
            }
        }
    }

    /// The file loaded from `path`.
    pub fn file(&self, path: &str) -> Option<FileId> {
        self.by_path.get(path).copied()
    }

    /// The path that `file` was loaded from.
    pub fn path(&self, file: FileId) -> &str {
        &self.loaded(file).file.source.path
    }

    /// The path of the run's theme. `None` is the default alone.
    pub fn theme(&self) -> Option<&str> {
        self.theme.as_ref().map(|theme| &*theme.source.path)
    }

    /// Every path that `file` reached through `use`, itself first, then [`LIBRARY`] last.
    pub fn reaches(&self, file: FileId) -> impl Iterator<Item = &str> {
        self.loaded(file).reaches.iter().map(|path| &**path)
    }

    /// Moves whenever a file or the theme changes. A UI rebuilds when it differs from the last.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Has every UI ask the host for its assets and its texts' sizes again, as after a font or a
    /// texture loaded or was read again.
    pub fn refresh(&mut self) {
        self.revision += 1;
        self.refreshed = self.revision;
    }

    /// The revision since which texts' sizes hold.
    pub(crate) fn refreshed(&self) -> u64 {
        self.refreshed
    }

    /// Warnings on loaded files and the active theme.
    ///
    /// Reports theme tokens that no loaded file reads and that resemble a default token
    /// (`ui.no_token`), and interactive UI files that lack `confirm`/`move` prompts or `wasd: true`
    /// on multi-control modal traps (`ui.no_prompts`).
    ///
    /// A file loaded later may read a theme token, so call once a UI's files are loaded, and again
    /// after the theme or a file changes.
    pub fn warnings(&self) -> Vec<Diagnostic> {
        let mut diags = Diags::default();
        let first = match &self.theme {
            Some(theme) => {
                let files = self.files.iter().map(|loaded| &loaded.file.source);
                let reads = files.chain([&theme.source]).flat_map(lex::tokens).collect();
                theme.misspelled(&self.default, &reads, &mut diags);
                &*theme.source.path
            }
            None => "",
        };
        for loaded in &self.files {
            if &*loaded.file.source.path == LIBRARY {
                continue;
            }
            let template = &loaded.compiled.template;
            if template.no_prompts || template.steps.is_empty() {
                continue;
            }
            let summary = template.prompt_summary();
            if summary.focusables == 0 {
                continue;
            }
            let needs_wasd = template.traps && summary.focusables > 1 && !template.wasd;
            let message = if !summary.has_confirm {
                let missing = if summary.focusables > 1 && !summary.has_move {
                    "`move` or `confirm` prompt"
                } else {
                    "`confirm` prompt"
                };
                let wasd_note = if needs_wasd {
                    " (and `wasd: true` for its modal focus trap)"
                } else {
                    ""
                };
                format!(
                    "interactive UI has no {missing}{wasd_note}: add `Prompt` or `Footer`, or \
                     `prompts: none` if pointer-only"
                )
            } else if needs_wasd {
                "modal UI traps focus across multiple controls without `wasd: true`: add \
                 `wasd: true`, or `prompts: none`"
                    .to_owned()
            } else {
                continue;
            };
            diags.add(
                &loaded.file.source,
                Span::default(),
                codes::UI_NO_PROMPTS,
                message,
            );
        }
        diags.finish(first)
    }

    /// The assets that `file` names, in its styles and those it uses and in its data's defaults.
    ///
    /// The host loads them, and the cooker checks them. Each comes once.
    pub fn assets(&self, file: FileId) -> impl Iterator<Item = (AssetKind, &str)> {
        let names = &self.loaded(file).compiled.sheet.names;
        names.iter().map(|(kind, name)| (*kind, &**name))
    }

    /// Sound asset names referenced by the active theme's `sound.*` tokens and all loaded UI
    /// files, sorted and deduplicated.
    pub fn theme_sounds(&self) -> Vec<&str> {
        let mut sounds = Vec::new();
        for loaded in &self.files {
            for (kind, name) in &loaded.compiled.sheet.names {
                if *kind == AssetKind::Sound {
                    sounds.push(&**name);
                }
            }
        }
        for (token, lits) in self.tokens.iter() {
            if !token.starts_with("sound.") {
                continue;
            }
            if let [Lit::Word(name) | Lit::Text(name)] = lits
                && &**name != "none"
            {
                sounds.push(&**name);
            }
        }
        sounds.sort_unstable();
        sounds.dedup();
        sounds
    }

    pub(crate) fn compiled(&self, file: FileId) -> &Arc<Compiled> {
        &self.loaded(file).compiled
    }

    fn loaded(&self, file: FileId) -> &Loaded {
        &self.files[file.0 as usize]
    }

    /// Refuses a default theme without the tokens that plain text is drawn with.
    fn need_tokens(&self, default: &Theme, tokens: &Tokens, diags: &mut Diags) {
        if !diags.is_empty() {
            return;
        }
        for token in style::lacking(tokens) {
            let message = format!("the default theme gives no `{token}` that plain text can have");
            diags.add(
                &default.source,
                Span::default(),
                codes::UI_NO_TOKEN,
                message,
            );
        }
    }

    /// Parses into `staged` every file that the one at `path` uses, and those use, that isn't there
    /// or loaded.
    fn gather(
        &self,
        path: &Arc<str>,
        staged: &mut Staged,
        source: &mut dyn Source,
        diags: &mut Diags,
    ) {
        let mut todo = vec![path.clone()];
        while let Some(path) = todo.pop() {
            let file = staged[&path].clone();
            for used in &file.uses {
                let name = &used.text;
                let known =
                    |staged: &Staged| staged.contains_key(name) || self.by_path.contains_key(name);
                if !is_path(name) {
                    let message = format!(
                        "`{}` isn't a path from the asset root, such as `ui/common.ui`",
                        brief(name)
                    );
                    diags.add(&file.source, used.span, codes::UI_NO_FILE, message);
                    continue;
                }
                if known(staged) || diags.full() {
                    continue;
                }
                if staged.len() == MOST_FILES {
                    let message = format!("a file uses at most {MOST_FILES} files, theirs counted");
                    diags.add(&file.source, used.span, codes::UI_TOO_BIG, message);
                    return;
                }
                match source.read(name) {
                    Ok(text) => {
                        staged.insert(name.clone(), parse(name, &text, diags));
                        todo.push(name.clone());
                    }
                    Err(why) => {
                        let message = format!("can't read `{}`: {why}", brief(name));
                        diags.add(&file.source, used.span, codes::UI_NO_FILE, message);
                    }
                }
            }
        }
    }

    /// Compiles `staged` and every file that uses one of them, then keeps them, unless `diags` has
    /// a fault by then.
    fn keep(&mut self, staged: Staged, first: &str, mut diags: Diags) -> Checked<()> {
        let parsed = diags.is_empty();
        let mut paths: Vec<Arc<str>> = staged.keys().cloned().collect();
        if parsed {
            let users = self.files.iter().filter(|loaded| {
                let path = &loaded.file.source.path;
                let reached = loaded.reaches.iter().any(|path| staged.contains_key(path));
                reached && !staged.contains_key(path)
            });
            paths.extend(users.map(|loaded| loaded.file.source.path.clone()));
        }
        let mut made = Vec::new();
        for path in paths {
            if diags.full() {
                break;
            }
            let from = diags.len();
            let get = |path: &str| self.get(path, &staged);
            let linked = link(&path, &get, &self.tokens, &mut diags);
            let compiled = template::compile(&linked, &mut diags);
            if !parsed {
                diags.forget(from, &FOLLOWS_FROM_SYNTAX);
            }
            let reaches = linked.files.iter().map(|file| file.source.path.clone());
            made.push((path, reaches.collect(), compiled));
        }
        if !diags.is_empty() {
            return Err(diags.finish(first));
        }
        for (path, reaches, compiled) in made {
            let file = match staged.get(&path) {
                Some(file) => file.clone(),
                None => self.files[self.by_path[&path].0 as usize].file.clone(),
            };
            let loaded = Loaded {
                file,
                reaches,
                compiled: Arc::new(compiled),
            };
            match self.by_path.get(&path) {
                Some(at) => self.files[at.0 as usize] = loaded,
                None => {
                    self.by_path.insert(path, FileId(self.files.len() as u32));
                    self.files.push(loaded);
                }
            }
        }
        self.revision += 1;
        Ok(())
    }

    /// Compiles every file with `tokens`, then keeps them all, unless `diags` has a fault by then.
    /// `theme` is what changed.
    fn restyle(&mut self, tokens: Tokens, theme: Option<&Theme>, mut diags: Diags) -> Checked<()> {
        let mut made = Vec::new();
        if diags.is_empty() {
            let none = Staged::new();
            for loaded in &self.files {
                let get = |path: &str| self.get(path, &none);
                let linked = link(&loaded.file.source.path, &get, &tokens, &mut diags);
                made.push(Arc::new(template::compile(&linked, &mut diags)));
            }
        }
        if !diags.is_empty() {
            let first = theme.map_or(DEFAULT_THEME, |theme| &theme.source.path);
            let found = diags.finish(first);
            return Err(match theme {
                Some(theme) => self.blame(theme, found),
                None => found,
            });
        }
        for (loaded, compiled) in self.files.iter_mut().zip(made) {
            loaded.compiled = compiled;
        }
        self.tokens = tokens;
        self.revision += 1;
        Ok(())
    }

    /// `found` with each fault of a file that's at a token of `theme` told where `theme` gives it.
    ///
    /// The files drew with the theme before, so the token's new value is what's wrong.
    fn blame(&self, theme: &Theme, found: Vec<Diagnostic>) -> Vec<Diagnostic> {
        let mut told = Vec::new();
        for mut one in found {
            let file = self.file(&one.file).map(|file| &self.loaded(file).file);
            let line = file.and_then(|file| {
                let mut lines = file.source.text.split('\n');
                lines.nth(one.line.saturating_sub(1) as usize)
            });
            let token = line.and_then(|line| {
                let at = line
                    .char_indices()
                    .nth(one.column.saturating_sub(1) as usize)?;
                let name = line[at.0..].strip_prefix('$')?;
                let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
                Some(&name[..name.find(|c| !plain(c)).unwrap_or(name.len())])
            });
            if let Some((line, column)) = token.and_then(|token| theme.place(token)) {
                let Diagnostic { file, message, .. } = &one;
                let message = format!("{message} ({file}:{}:{} reads it)", one.line, one.column);
                (one.line, one.column, one.message) = (line, column, message);
                one.file = theme.source.path.clone();
            }
            let same = |told: &Diagnostic| {
                let place = |one: &Diagnostic| (one.file.clone(), one.line, one.column, one.code);
                place(told) == place(&one)
            };
            if !told.iter().any(same) {
                told.push(one);
            }
        }
        told
    }

    /// The file at `path`, staged or else loaded.
    fn get<'a>(&'a self, path: &str, staged: &'a Staged) -> Option<&'a File> {
        match staged.get(path) {
            Some(file) => Some(file),
            None => Some(&self.loaded(self.file(path)?).file),
        }
    }
}

fn text(path: &str, text: &str) -> Text {
    Text {
        path: path.into(),
        text: text.into(),
    }
}

/// Parses `given` as the file at `path`, and refuses names given twice in it.
fn parse(path: &str, given: &str, diags: &mut Diags) -> Arc<File> {
    let file = syntax::parse(text(path, given), diags);
    let styles = file.styles.iter().map(|style| (&style.name, "style"));
    let components = (file.components.iter()).map(|component| (&component.name, "component"));
    let mut seen = HashMap::new();
    for (name, what) in styles.chain(components) {
        if diags.full() {
            break;
        }
        if let Some(first) = seen.insert((what, &*name.text), name.span) {
            let (line, _) = first.place(&file.source.text);
            let message = format!(
                "a {what} is named `{}` on line {line} already",
                brief(&name.text)
            );
            diags.add(&file.source, name.span, codes::UI_DUPLICATE_NAME, message);
        }
    }
    Arc::new(file)
}

/// Whether `path` is one from the asset root, spelled one way: no `..`, `\` or leading `/`.
fn is_path(path: &str) -> bool {
    let plain = |part: &str| !part.is_empty() && part != "." && part != "..";
    path.split('/').all(plain) && !path.contains(['\\', ':', '\0'])
}

/// The file at `path` and those it reaches. Refuses a `use` that comes back to a file it's from.
fn link<'a>(
    path: &str,
    get: &dyn Fn(&str) -> Option<&'a File>,
    tokens: &'a Tokens,
    diags: &mut Diags,
) -> Linked<'a> {
    let mut files: Vec<&'a File> = Vec::new();
    // Each file being looked through, its place among the files and its next `use`.
    let mut open: Vec<(usize, usize)> = Vec::new();
    if let Some(file) = get(path) {
        files.push(file);
        open.push((0, 0));
    }
    while let Some((at, next)) = open.last_mut() {
        let file = files[*at];
        let Some(used) = file.uses.get(*next) else {
            open.pop();
            continue;
        };
        *next += 1;
        if &*used.text == LIBRARY {
            continue;
        }
        let known = (files.iter()).position(|file| file.source.path == used.text);
        if let Some(known) = known {
            if open.iter().any(|(at, _)| *at == known) {
                let message = format!("`{}` uses this file, through others maybe", used.text);
                diags.add(&file.source, used.span, codes::UI_CYCLE, message);
            }
        } else if files.len() == MOST_FILES {
            let message = format!("a file uses at most {MOST_FILES} files, theirs counted");
            diags.add(&file.source, used.span, codes::UI_TOO_BIG, message);
        } else if let Some(used) = get(&used.text) {
            files.push(used);
            open.push((files.len() - 1, 0));
        }
    }
    if path != LIBRARY {
        files.extend(get(LIBRARY));
    }
    let at = |path: &str| files.iter().position(|file| &*file.source.path == path);
    let scopes = files.iter().enumerate().map(|(own, file)| {
        let mut scope = Scope::default();
        let used = file.uses.iter().filter(|used| &*used.text != LIBRARY);
        let used = used.filter_map(|used| at(&used.text));
        let library = at(LIBRARY).filter(|at| *at != own);
        for from in library.into_iter().chain(used).chain([own]) {
            if from == own {
                scope.outer_styles = scope.styles.clone();
            }
            for (at, style) in files[from].styles.iter().enumerate() {
                scope.styles.insert(&style.name.text, (from, at));
            }
            for (at, component) in files[from].components.iter().enumerate() {
                scope.components.insert(&component.name.text, (from, at));
            }
        }
        scope
    });
    let scopes = scopes.collect();
    Linked {
        files,
        scopes,
        tokens,
    }
}
