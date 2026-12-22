//! Tells an edit a patch carries, inside function bodies, from one that needs a rebuild.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use syn::buffer::{Cursor, TokenBuffer};
use syn::punctuated::Punctuated;
use syn::visit_mut::{self, VisitMut};
use syn::{
    Attribute, Block, Expr, ExprInfer, File, GenericArgument, Ident, ImplItem, ImplItemConst,
    ImplItemFn, Item, ItemConst, ItemExternCrate, ItemFn, ItemImpl, ItemMod, ItemUse, Macro, Meta,
    MetaList, Signature, Stmt, StmtMacro, Token, TraitItemConst, TraitItemFn, Type, UseRename,
    UseTree, Visibility,
};

/// What an edit to a module is, as a patch sees it.
#[derive(Debug, PartialEq)]
pub(crate) enum Edit {
    /// The edit is inside what a patch carries.
    ///
    /// A patch carries function bodies, constants' values, `use`s, and functions added, removed or
    /// re-signed. `consts` names the constants whose values differ, sorted. A patch carries those
    /// constants only where [`uses`] says. `imports` names what the `use`s that differ bring in,
    /// sorted, which a patch carries only where [`reached`] finds nothing. [`reach`](crate::reach)
    /// judges code that only startup or `attach` reaches.
    Bodies {
        consts: Vec<String>,
        imports: Vec<String>,
    },
    /// Only doc comments or items under `#[cfg(test)]` differ, so there is nothing to patch.
    ///
    /// Doc comments and test items make no code that the game's binary holds.
    Same,
    /// The new text doesn't parse.
    ///
    /// A patch's build shows what rustc makes of the text. If the patch builds, rustc read what gg
    /// can't, so the game is rebuilt.
    Unreadable,
    /// A patch can't carry the edit, for the given reason.
    Rebuild(&'static str),
}

/// Classifies the edit from `old` to `new`.
///
/// `old` is a module's text as of the game's build. The edit is `Same` if the two differ only in
/// doc comments (`///`, `//!`, `#[doc]`) and items under `#[cfg(test)]`. Otherwise the edit is
/// inside function bodies if the two are the same token for token, except for:
/// - non-`const` function bodies, though the items they declare, and macros that may declare
///   some, still count;
/// - constants' values, doc comments and `use`s;
/// - the functions [`free`] lets come and go.
///
/// Items under `#[cfg(test)]` are left out of the comparison.
///
/// An edit inside code that runs as the game starts (`main`, a `Layer`'s `load`, `restored` and
/// `ticks`) needs a rebuild, because a patch would come after that code ran. A `Ticker`'s methods
/// run as the game runs. [`reach`](crate::reach) also checks for startup calls across modules,
/// saved callbacks, hidden layouts and code only `attach` reaches.
///
/// A patch carries a changed `use` where only its module's function bodies use the names it brings
/// in. Names match as words, like [`uses`] matches constants. A `pub use`, a glob's `use` or an
/// anonymous `use ... as _` rebuilds, because it could change names or method resolution gg can't
/// see. [`reached`] looks for the names in the other modules.
///
/// Any edit to old text that doesn't parse rebuilds, because that text can't be compared with.
pub(crate) fn classify(old: &str, new: &str) -> Edit {
    let Ok(old) = syn::parse_file(old) else {
        return Edit::Rebuild("an edit to a module gg can't read as it was built");
    };
    let Ok(new) = syn::parse_file(new) else {
        return Edit::Unreadable;
    };
    if old != new {
        let (mut old_bare, mut new_bare) = (old.clone(), new.clone());
        for file in [&mut old_bare, &mut new_bare] {
            untested(file);
            Undocumented.visit_file_mut(file);
        }
        if old_bare == new_bare {
            return Edit::Same;
        }
    }
    let old_bare = bare(old.clone(), Keep::None);
    let new_bare = bare(new.clone(), Keep::None);
    if old_bare.values.len() != new_bare.values.len() {
        return Edit::Rebuild("an edit outside function bodies");
    }
    if old_bare.file != new_bare.file {
        let macros = without_macros(old_bare.file) == without_macros(new_bare.file);
        return Edit::Rebuild(if macros {
            DECLARING
        } else {
            "an edit outside function bodies"
        });
    }
    let names = match renamed(&old_bare.uses, &new_bare.uses) {
        Ok(names) => names,
        Err(why) => return Edit::Rebuild(why),
    };
    if bare(old.clone(), Keep::Startup).file != bare(new.clone(), Keep::Startup).file {
        return Edit::Rebuild(STARTS);
    }
    let imports: Vec<String> = names.keys().cloned().collect();
    if !names.is_empty()
        && let Err(why) = named(new, names)
    {
        return Edit::Rebuild(why);
    }
    // The trees match, so their constants come in the same order.
    let values = old_bare.values.into_iter().zip(new_bare.values);
    let mut consts: Vec<String> = values
        .filter(|(old, new)| old != new)
        .map(|((name, _), _)| name)
        .collect();
    consts.sort();
    consts.dedup();
    Edit::Bodies { consts, imports }
}

/// The names `use`s bring in that differ from `old` to `new`.
///
/// Each name comes with index 0, the form [`Find`] takes. Returns why a patch can't carry the
/// change instead, if it can't.
fn renamed(old: &[Binding], new: &[Binding]) -> Result<BTreeMap<String, usize>, &'static str> {
    // Counted because one of two alike, in different modules or bodies, may change by itself.
    let mut counts: BTreeMap<&Binding, isize> = BTreeMap::new();
    for binding in old {
        *counts.entry(binding).or_default() += 1;
    }
    for binding in new {
        *counts.entry(binding).or_default() -= 1;
    }
    let mut names = BTreeMap::new();
    for (binding, _) in counts.into_iter().filter(|&(_, count)| count != 0) {
        if binding.public {
            return Err(PUBLIC_USE);
        }
        match &binding.name {
            None => return Err(GLOB),
            Some(name) if name == "_" => return Err(ANONYMOUS_USE),
            Some(name) => {
                names.insert(name.clone(), 0);
            }
        }
    }
    Ok(names)
}

/// Checks whether code of the edited module that a patch doesn't carry uses any of `names`.
///
/// `names` are the names changed `use`s bring in. Returns why a patch can't carry the change, if
/// such code uses one.
fn named(mut file: File, names: BTreeMap<String, usize>) -> Result<(), &'static str> {
    untested(&mut file);
    Free(Vec::new()).visit_file_mut(&mut file);
    let mut find = Find {
        names,
        kind: Kind::Use,
        place: Place::Item,
        types: 0,
        layer: false,
        found: None,
    };
    find.visit_file_mut(&mut file);
    match find.found {
        Some((_, why)) => Err(why),
        None => Ok(()),
    }
}

const STARTS: &str = "an edit to code that runs as the game starts, as a patch comes after";
const PUBLIC_USE: &str = "an edit to a `pub use`, which other modules may import through";
const GLOB: &str = "an edit to a glob `use`, whose names gg can't tell";
const ANONYMOUS_USE: &str =
    "an edit to a `use ... as _`, which may change method resolution outside function bodies";
const USED_OUTSIDE: &str = "an edit to a `use` of a name used outside function bodies";
const USED_AT_START: &str =
    "an edit to a `use` of a name code that runs as the game starts uses, as a patch comes after";
pub(crate) const IN_A_TYPE: &str =
    "an edit to a constant a type uses, as an array's length or a generic argument";
pub(crate) const OUTSIDE_BODIES: &str =
    "an edit to a constant used outside function bodies, as in a static or a `const fn`";
pub(crate) const AT_START: &str =
    "an edit to a constant code that runs as the game starts uses, as a patch comes after";
pub(crate) const UNREAD: &str = "an edit to a constant beside a module gg can't read";
pub(crate) const DECLARING: &str =
    "an edit to a macro in a function body that may declare items, as `thread_local!` does";
pub(crate) const USED_DECLARING: &str =
    "an edit to a constant a macro in a function body uses, which may declare items with it";
pub(crate) const USED_BELOW: &str =
    "an edit to a `use` of a name other modules take through this one";
const UNREAD_BESIDE: &str = "an edit to a `use` beside a module gg can't read";
const USE_DECLARING: &str =
    "an edit to a `use` of a name a macro in a function body uses, which may declare items with it";

/// Finds where an edit to the constants `edited` reaches in the game's `modules`.
///
/// `edited` names the constants, and `modules` holds each module's path and text.
///
/// rustc copies a constant's value into the code that uses it, so a patch of that code carries the
/// edit. Constants whose values name an edited one are followed too, and so are the names a `use`
/// gives one. A use anywhere else needs a rebuild:
/// - in a type, such as an array's length or a const generic argument: values the game holds keep
///   the old layout, and components of the old type no longer match;
/// - outside function bodies, such as in a static, an enum's discriminant or a `const fn`: the
///   build evaluated it into data or types a patch doesn't replace;
/// - in code run as the game starts, because a patch comes after that code runs.
///
/// Names match as words, in macros' tokens too, regardless of what they resolve to. A word that
/// only shares a name rebuilds needlessly. Items under `#[cfg(test)]` aren't the game's. A text
/// that doesn't parse could hide a use, so it rebuilds.
pub(crate) fn uses(modules: &[(&Path, &str)], edited: &[String]) -> Uses {
    with_trees(modules, |read| {
        read.map_or(Uses::Rebuild(0, UNREAD), |mut read| {
            uses_in(&mut read, edited)
        })
    })
}

/// Runs `run` with the trees of `modules`, in order and without test code. It gets `None` if one
/// doesn't parse.
fn with_trees<T>(modules: &[(&Path, &str)], run: impl FnOnce(Option<Vec<&mut File>>) -> T) -> T {
    PARSED.with_borrow_mut(|parsed| {
        let mut files: Vec<(PathBuf, String, Option<File>)> = (modules.iter())
            .map(|&(path, text)| match parsed.remove(path) {
                Some((had, file)) if had == text => (path.to_owned(), had, file),
                _ => (path.to_owned(), text.to_owned(), tree(text)),
            })
            .collect();
        let found = run(files.iter_mut().map(|(.., file)| file.as_mut()).collect());
        parsed.extend(
            files
                .into_iter()
                .map(|(path, text, file)| (path, (text, file))),
        );
        found
    })
}

thread_local! {
    /// The modules [`with_trees`] read last, by path, each with the text read and its tree.
    ///
    /// A tree leaves out test code, and is `None` if the text doesn't parse. An edit to a constant
    /// or a `use` reads again only modules whose text changed. Reading the showcase's modules took
    /// about 30 of 36 ms in a debug build on an M3 Pro.
    static PARSED: RefCell<BTreeMap<PathBuf, (String, Option<File>)>> =
        const { RefCell::new(BTreeMap::new()) };
}

/// The tree of `text` without test code, if `text` parses.
fn tree(text: &str) -> Option<File> {
    let mut file = syn::parse_file(text).ok()?;
    untested(&mut file);
    Some(file)
}

/// Runs [`uses`] in `files`. Neither [`Links`] nor [`Find`] changes `files`.
fn uses_in(files: &mut [&mut File], edited: &[String]) -> Uses {
    let mut links = Links(Vec::new());
    for file in &mut *files {
        links.visit_file_mut(file);
    }
    let edited = edited.iter().enumerate();
    let mut names: BTreeMap<String, usize> = edited.map(|(at, name)| (name.clone(), at)).collect();
    loop {
        let reached = names.len();
        for (name, words) in &links.0 {
            if !names.contains_key(name)
                && let Some(from) = words.iter().find_map(|word| names.get(word).copied())
            {
                names.insert(name.clone(), from);
            }
        }
        if names.len() == reached {
            break;
        }
    }
    let mut find = Find {
        names,
        kind: Kind::Const,
        place: Place::Item,
        types: 0,
        layer: false,
        found: None,
    };
    for file in files {
        find.visit_file_mut(file);
    }
    match find.found {
        Some((at, why)) => Uses::Rebuild(at, why),
        None => Uses::Bodies,
    }
}

/// Where edited constants are used, found by [`uses`].
#[derive(Debug, PartialEq)]
pub(crate) enum Uses {
    /// Only in function bodies, which a patch carries.
    Bodies,
    /// Somewhere a patch can't carry the edited constant, given by index, for the given reason.
    Rebuild(usize, &'static str),
}

/// Finds a name in `edited` that another module takes through the module whose `use` changed.
///
/// `edited` holds each name the changed `use`s bring in, with its module. `modules` holds the
/// game's modules by path and text, and `root` is the directory of the crate's root. Returns the
/// name's index and why a patch can't carry the edit.
///
/// A private `use` brings its name into the modules below its own too, as `crate::Cell` or by
/// `use super::*`. The edit then changes what those modules' types and startup code mean, though
/// their text is the same. So any such mention needs a restart in place, even in a function body.
///
/// Paths are resolved through the game's modules and the names `use`s give those, so a module's own
/// `use` of the same name doesn't count. Where a path may lead further than gg can tell, each word
/// counts instead:
/// - in a module with a glob `use` of the edited module or one above it;
/// - in all modules if such a glob isn't private, or if a file may not be the module its path says
///   (`#[path]`, `include!`, `extern crate self` or another binary);
/// - in a `macro_rules!`, whose names resolve where it's called.
pub(crate) fn reached(
    modules: &[(&Path, &str)],
    root: &Path,
    edited: &[(String, PathBuf)],
) -> Option<(usize, &'static str)> {
    let read = with_trees(modules, |read| {
        let read = read?.into_iter().zip(modules);
        let mentions = read.map(|(file, (path, _))| Mentions::read(file, module(root, path)));
        Some(mentions.collect::<Vec<Mentions>>())
    });
    let Some(read) = read else {
        return Some((0, UNREAD_BESIDE));
    };
    let unsure = read.iter().any(|module| module.unsure)
        || !read.iter().any(|module| module.inside[0].is_empty());
    let found = edited.iter().position(|(name, from)| {
        let name = name.trim_start_matches("r#");
        let Some(at) = modules.iter().position(|(path, _)| path == from) else {
            return true;
        };
        let doors = doors(&read[at].inside, &read);
        let globbed = |to: &[String]| doors.iter().any(|door| door.starts_with(to));
        let open = unsure
            || (read.iter().flat_map(|module| &module.globs))
                .any(|(public, to)| *public && globbed(to));
        let through = |path: &Vec<String>| {
            doors.iter().any(|door| {
                path.starts_with(door) && path.get(door.len()).is_some_and(|word| word == name)
            })
        };
        let mut others = read.iter().enumerate().filter(|&(other, _)| other != at);
        others.any(|(_, module)| {
            module.templates.contains(name)
                || module.paths.iter().any(through)
                || (module.words.contains(name)
                    && (open || module.globs.iter().any(|(_, to)| globbed(to))))
        })
    });
    found.map(|at| (at, USED_BELOW))
}

/// The paths that lead to `inside`, a file's module and those declared in its text: their own, and
/// those through the names that `use`s in `read` give them or the modules above them.
///
/// It follows three `use`s in a row. More would go in circles, as `use crate as game` does.
fn doors(inside: &[Vec<String>], read: &[Mentions]) -> BTreeSet<Vec<String>> {
    let mut doors: BTreeSet<Vec<String>> = inside.iter().cloned().collect();
    for _ in 0..3 {
        let named: Vec<Vec<String>> = (read.iter().flat_map(|module| &module.named))
            .flat_map(|(name, to)| {
                let past = doors.iter().filter_map(|door| door.strip_prefix(&to[..]));
                past.map(|past| [name, past].concat())
            })
            .collect();
        doors.extend(named);
    }
    doors
}

/// The path of the module in the file `path`, from the crate's root in the directory `root`.
///
/// It's empty for the crate's root. `None` if the file's place doesn't say which module it is.
fn module(root: &Path, path: &Path) -> Option<Vec<String>> {
    let path = path.strip_prefix(root).ok()?.with_extension("");
    let mut at: Vec<String> = (path.iter())
        .map(|part| part.to_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    let alone = at.len() == 1;
    if at.last()? == "mod" || (alone && matches!(at[0].as_str(), "main" | "lib")) {
        at.pop();
    }
    (at.first().is_none_or(|first| first != "bin")).then_some(at)
}

/// What a module's text names of other modules, as [`reached`] looks for it.
///
/// Modules are named by their paths from the crate's root. Another crate's path is resolved like
/// a module's below the one naming it, and so matches none.
#[derive(Default)]
struct Mentions {
    /// The module being visited.
    at: Vec<String>,
    /// The file's module, then those declared in its text.
    inside: Vec<Vec<String>>,
    /// The paths of two or more words, resolved, and what its `use`s name.
    paths: BTreeSet<Vec<String>>,
    /// The paths its `use`s give what they name, each with the path it stands for.
    named: Vec<(Vec<String>, Vec<String>)>,
    /// What its glob `use`s bring in all of, with whether they're more than private.
    globs: Vec<(bool, Vec<String>)>,
    /// Every word outside comments.
    words: BTreeSet<String>,
    /// The words in its `macro_rules!`.
    templates: BTreeSet<String>,
    /// Whether it may hold a file that isn't the module its path says, or be one.
    unsure: bool,
}

impl Mentions {
    fn read(file: &mut File, at: Option<Vec<String>>) -> Self {
        let mut read = Self {
            unsure: at.is_none(),
            at: at.unwrap_or_default(),
            ..Self::default()
        };
        read.inside.push(read.at.clone());
        read.visit_file_mut(file);
        read
    }

    /// Where `path` leads from the module being visited.
    fn resolve<'a>(&self, path: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut to = self.at.clone();
        for word in path {
            match word {
                "crate" => to.clear(),
                "self" => {}
                "super" => {
                    to.pop();
                }
                word => to.push(word.trim_start_matches("r#").to_owned()),
            }
        }
        to
    }

    /// Reads a macro's or an attribute's tokens, inside their literals too.
    fn tokens(&mut self, tokens: &impl ToString) {
        let text = tokens.to_string();
        self.words.extend(self::tokens(&text));
        let text = text.replace(" ::", "::").replace(":: ", "::");
        for path in text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':')) {
            let path = path.trim_matches(':');
            if path.contains("::") {
                self.paths.insert(self.resolve(path.split("::")));
            }
        }
    }
}

impl VisitMut for Mentions {
    fn visit_item_mod_mut(&mut self, item: &mut ItemMod) {
        self.unsure |= item.attrs.iter().any(|attr| attr.path().is_ident("path"));
        let name = item.ident.to_string();
        self.at.push(name.trim_start_matches("r#").to_owned());
        if item.content.is_some() {
            self.inside.push(self.at.clone());
        }
        visit_mut::visit_item_mod_mut(self, item);
        self.at.pop();
    }

    fn visit_item_extern_crate_mut(&mut self, item: &mut ItemExternCrate) {
        self.unsure |= item.ident == "self";
    }

    fn visit_item_use_mut(&mut self, item: &mut ItemUse) {
        let mut brought = Vec::new();
        bindings(item, &mut brought);
        for binding in brought {
            self.words.extend(tokens(&binding.path));
            // A path from `::` starts at another crate.
            if !binding.path.starts_with("::") {
                let to = self.resolve(binding.path.split("::").filter(|word| !word.is_empty()));
                self.paths.insert(to.clone());
                match binding.name {
                    Some(name) => self.named.push((self.resolve([name.as_str()]), to)),
                    None => self.globs.push((binding.public, to)),
                }
            }
        }
    }

    fn visit_path_mut(&mut self, path: &mut syn::Path) {
        if path.leading_colon.is_none() && path.segments.len() > 1 {
            let words: Vec<String> = (path.segments.iter())
                .map(|segment| segment.ident.to_string())
                .collect();
            (self.paths).insert(self.resolve(words.iter().map(String::as_str)));
        }
        visit_mut::visit_path_mut(self, path);
    }

    fn visit_ident_mut(&mut self, ident: &mut Ident) {
        let word = ident.to_string();
        self.words.insert(word.trim_start_matches("r#").to_owned());
    }

    fn visit_macro_mut(&mut self, mac: &mut Macro) {
        self.unsure |= mac.path.is_ident("include");
        if mac.path.is_ident("macro_rules") {
            self.templates.extend(tokens(&mac.tokens));
        }
        self.visit_path_mut(&mut mac.path);
        self.tokens(&mac.tokens);
    }

    fn visit_meta_list_mut(&mut self, list: &mut MetaList) {
        visit_mut::visit_meta_list_mut(self, list);
        self.tokens(&list.tokens);
    }
}

/// Each constant with the words its value holds, and each name a `use` gives with the name it
/// renames.
struct Links(Vec<(String, Vec<String>)>);

impl VisitMut for Links {
    fn visit_item_const_mut(&mut self, item: &mut ItemConst) {
        self.0.push((item.ident.to_string(), words(&mut item.expr)));
        visit_mut::visit_item_const_mut(self, item);
    }

    fn visit_impl_item_const_mut(&mut self, item: &mut ImplItemConst) {
        self.0.push((item.ident.to_string(), words(&mut item.expr)));
        visit_mut::visit_impl_item_const_mut(self, item);
    }

    fn visit_trait_item_const_mut(&mut self, item: &mut TraitItemConst) {
        if let Some((_, value)) = &mut item.default {
            self.0.push((item.ident.to_string(), words(value)));
        }
        visit_mut::visit_trait_item_const_mut(self, item);
    }

    fn visit_use_rename_mut(&mut self, item: &mut UseRename) {
        if item.rename != "_" {
            let renamed = vec![item.ident.to_string()];
            self.0.push((item.rename.to_string(), renamed));
        }
    }
}

/// The words in `expr`: its identifiers and its macros' tokens'.
pub(crate) fn words(expr: &mut Expr) -> Vec<String> {
    struct Words(Vec<String>);
    impl VisitMut for Words {
        fn visit_ident_mut(&mut self, ident: &mut Ident) {
            self.0.push(ident.to_string());
        }

        fn visit_macro_mut(&mut self, mac: &mut Macro) {
            self.visit_path_mut(&mut mac.path);
            self.0.extend(tokens(&mac.tokens));
        }
    }
    let mut words = Words(Vec::new());
    words.visit_expr_mut(expr);
    words.0
}

/// The words in a macro's or an attribute's tokens, inside their literals too.
pub(crate) fn tokens(tokens: &impl ToString) -> Vec<String> {
    let text = tokens.to_string();
    let words = text.split(|c: char| !(c.is_alphanumeric() || c == '_'));
    words
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Where a word stands, as [`Find`] sees it.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// Outside function bodies.
    Item,
    /// A constant's value. Where the constant is used decides.
    Value,
    /// A non-`const` function's body, which a patch carries.
    Body,
    /// `main`'s body, or a `Layer` impl's `load`, `restored` or `ticks`.
    Startup,
    /// A macro in a non-`const` function's body that may declare items ([`may_declare`]).
    Declaring,
}

/// What [`Find`] looks for the uses of.
#[derive(Clone, Copy)]
enum Kind {
    /// Edited constants. A use in a type rebuilds, even in a body.
    Const,
    /// Names changed `use`s bring in. A body may use them anywhere.
    Use,
}

/// Finds the first use of a name a patch can't carry.
struct Find {
    /// Each name sought, with the index of the edited constant it reaches.
    names: BTreeMap<String, usize>,
    kind: Kind,
    place: Place,
    /// How many types the word is inside.
    types: u32,
    /// Whether the impl being visited is one of `Layer`.
    layer: bool,
    found: Option<(usize, &'static str)>,
}

impl Find {
    fn word(&mut self, word: &str) {
        let Some(&at) = self.names.get(word) else {
            return;
        };
        let why = match (self.kind, self.place) {
            (Kind::Const, _) if self.types > 0 => IN_A_TYPE,
            (Kind::Const, Place::Item) => OUTSIDE_BODIES,
            (Kind::Const, Place::Startup) => AT_START,
            (Kind::Use, Place::Item | Place::Value) => USED_OUTSIDE,
            (Kind::Use, Place::Startup) => USED_AT_START,
            (Kind::Const, Place::Declaring) => USED_DECLARING,
            (Kind::Use, Place::Declaring) => USE_DECLARING,
            (_, Place::Value | Place::Body) => return,
        };
        self.found.get_or_insert((at, why));
    }

    /// Visits with `place` as the place.
    fn within(&mut self, place: Place, visit: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.place, place);
        visit(self);
        self.place = outer;
    }

    /// Visits a constant's type and value, but not its name.
    fn constant(&mut self, ty: &mut Type, value: Option<&mut Expr>) {
        self.visit_type_mut(ty);
        if let Some(value) = value {
            self.within(Place::Value, |find| find.visit_expr_mut(value));
        }
    }
}

impl VisitMut for Find {
    fn visit_item_mut(&mut self, item: &mut Item) {
        self.within(Place::Item, |find| visit_mut::visit_item_mut(find, item));
    }

    /// A `use` names what it brings in; [`Links`] follows a rename.
    fn visit_item_use_mut(&mut self, _: &mut ItemUse) {}

    fn visit_item_const_mut(&mut self, item: &mut ItemConst) {
        self.visit_generics_mut(&mut item.generics);
        self.constant(&mut item.ty, Some(&mut item.expr));
    }

    fn visit_impl_item_const_mut(&mut self, item: &mut ImplItemConst) {
        self.visit_generics_mut(&mut item.generics);
        self.constant(&mut item.ty, Some(&mut item.expr));
    }

    fn visit_trait_item_const_mut(&mut self, item: &mut TraitItemConst) {
        self.visit_generics_mut(&mut item.generics);
        let value = item.default.as_mut().map(|(_, value)| value);
        self.constant(&mut item.ty, value);
    }

    fn visit_item_fn_mut(&mut self, item: &mut ItemFn) {
        self.visit_signature_mut(&mut item.sig);
        let place = match () {
            _ if item.sig.constness.is_some() => Place::Item,
            _ if item.sig.ident == "main" => Place::Startup,
            _ => Place::Body,
        };
        self.within(place, |find| find.visit_block_mut(&mut item.block));
    }

    fn visit_item_impl_mut(&mut self, item: &mut ItemImpl) {
        let outer = std::mem::replace(&mut self.layer, layer(item));
        visit_mut::visit_item_impl_mut(self, item);
        self.layer = outer;
    }

    fn visit_impl_item_fn_mut(&mut self, item: &mut ImplItemFn) {
        self.visit_signature_mut(&mut item.sig);
        let name = &item.sig.ident;
        let place = match () {
            _ if item.sig.constness.is_some() => Place::Item,
            _ if self.layer && starts(name) => Place::Startup,
            _ => Place::Body,
        };
        self.within(place, |find| find.visit_block_mut(&mut item.block));
    }

    fn visit_trait_item_fn_mut(&mut self, item: &mut TraitItemFn) {
        self.visit_signature_mut(&mut item.sig);
        let place = match item.sig.constness {
            Some(_) => Place::Item,
            None => Place::Body,
        };
        if let Some(body) = &mut item.default {
            self.within(place, |find| find.visit_block_mut(body));
        }
    }

    fn visit_type_mut(&mut self, ty: &mut Type) {
        self.types += 1;
        visit_mut::visit_type_mut(self, ty);
        self.types -= 1;
    }

    fn visit_generic_argument_mut(&mut self, arg: &mut GenericArgument) {
        self.types += 1;
        visit_mut::visit_generic_argument_mut(self, arg);
        self.types -= 1;
    }

    fn visit_ident_mut(&mut self, ident: &mut Ident) {
        self.word(&ident.to_string());
    }

    /// A macro can use a constant in an item even in expression position.
    fn visit_macro_mut(&mut self, mac: &mut Macro) {
        let place = if self.place == Place::Body && may_declare(mac) {
            Place::Declaring
        } else {
            self.place
        };
        self.within(place, |find| {
            find.visit_path_mut(&mut mac.path);
            for word in tokens(&mac.tokens) {
                find.word(&word);
            }
        });
    }

    /// An attribute's arguments, such as the names a derive takes.
    fn visit_meta_list_mut(&mut self, list: &mut MetaList) {
        visit_mut::visit_meta_list_mut(self, list);
        for word in tokens(&list.tokens) {
            self.word(&word);
        }
    }
}

/// Whether `item` is an impl of `Layer`.
fn layer(item: &ItemImpl) -> bool {
    trait_name(item).is_some_and(|name| name == "Layer")
}

/// Whether a `Layer`'s method `name` runs as the game starts: `load`, `restored`, and `ticks`,
/// which hands over the layer's ticker after `attach` or `restored`.
pub(crate) fn starts(name: &Ident) -> bool {
    name == "load" || name == "restored" || name == "ticks"
}

/// The last name of the trait `item` implements, if it implements one.
pub(crate) fn trait_name(item: &ItemImpl) -> Option<&Ident> {
    let (path, _) = item.trait_.as_ref()?;
    path.segments.last().map(|last| &last.ident)
}

/// The bodies [`bare`] keeps in addition to those of `const fn`s.
#[derive(Clone, Copy, PartialEq)]
enum Keep {
    None,
    /// `main`, and a `Layer` impl's `load`, `restored` and `ticks`.
    Startup,
}

/// `file` without doc comments (`#[doc]` attributes), `#[cfg(test)]` items and `use`s.
///
/// It also lacks the functions [`free`] lets come and go, constants' values and non-`const`
/// function bodies. It still has the items declared in those bodies, and the bodies `keep` keeps.
fn bare(mut file: File, keep: Keep) -> Bared {
    untested(&mut file);
    let mut bare = Bare {
        keep,
        layer: false,
        values: Vec::new(),
    };
    bare.visit_file_mut(&mut file);
    let mut free = Free(Vec::new());
    free.visit_file_mut(&mut file);
    Bared {
        file,
        values: bare.values,
        uses: free.0,
    }
}

/// A module as [`bare`] leaves it.
struct Bared {
    file: File,
    /// Each constant's name and value, in the order the tree holds them.
    values: Vec<(String, Expr)>,
    /// What its `use`s bring in.
    uses: Vec<Binding>,
}

/// A name a `use` brings in.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Binding {
    /// Whether it's more than private, so other modules may import through it.
    public: bool,
    /// `None` for a glob's binding. `_` for a trait's, brought in only for its methods.
    pub(crate) name: Option<String>,
    /// What it names, as `std::time::Duration`; a glob's ends in `::`.
    pub(crate) path: String,
}

/// Collects into `into` what `item` brings in.
pub(crate) fn bindings(item: &ItemUse, into: &mut Vec<Binding>) {
    fn walk(tree: &UseTree, path: String, public: bool, into: &mut Vec<Binding>) {
        let mut bind = |name: Option<String>, path: String| {
            into.push(Binding { public, name, path });
        };
        match tree {
            UseTree::Path(step) => {
                walk(&step.tree, format!("{path}{}::", step.ident), public, into)
            }
            UseTree::Name(leaf) if leaf.ident == "self" => {
                let parent = path.trim_end_matches("::").rsplit("::").next();
                bind(parent.map(str::to_owned), format!("{path}self"));
            }
            UseTree::Name(leaf) => bind(
                Some(leaf.ident.to_string()),
                format!("{path}{}", leaf.ident),
            ),
            UseTree::Rename(leaf) => {
                bind(
                    Some(leaf.rename.to_string()),
                    format!("{path}{}", leaf.ident),
                );
            }
            UseTree::Glob(_) => bind(None, path),
            UseTree::Group(group) => {
                for tree in &group.items {
                    walk(tree, path.clone(), public, into);
                }
            }
        }
    }
    let public = !matches!(item.vis, Visibility::Inherited);
    let root = if item.leading_colon.is_some() {
        "::"
    } else {
        ""
    };
    walk(&item.tree, root.to_owned(), public, into);
}

/// Takes `use`s out of a tree and collects what they bring in.
///
/// It also takes out the functions [`free`] lets come and go, and the inherent impls those
/// functions leave empty.
struct Free(Vec<Binding>);

impl Free {
    /// Whether `item` stays in the tree.
    fn stays(&mut self, item: &mut Item) -> bool {
        match item {
            Item::Use(item) => {
                bindings(item, &mut self.0);
                false
            }
            Item::Fn(item) => !free(&item.attrs, &item.sig, &mut item.block),
            Item::Impl(item) => {
                !(item.trait_.is_none() && item.items.is_empty() && plain(&item.attrs))
            }
            _ => true,
        }
    }
}

impl VisitMut for Free {
    fn visit_file_mut(&mut self, file: &mut File) {
        visit_mut::visit_file_mut(self, file);
        file.items.retain_mut(|item| self.stays(item));
    }

    fn visit_item_mod_mut(&mut self, item: &mut ItemMod) {
        visit_mut::visit_item_mod_mut(self, item);
        if let Some((_, items)) = &mut item.content {
            items.retain_mut(|item| self.stays(item));
        }
    }

    fn visit_block_mut(&mut self, block: &mut Block) {
        visit_mut::visit_block_mut(self, block);
        block.stmts.retain_mut(|stmt| match stmt {
            Stmt::Item(item) => self.stays(item),
            _ => true,
        });
    }

    fn visit_item_impl_mut(&mut self, item: &mut ItemImpl) {
        visit_mut::visit_item_impl_mut(self, item);
        if item.trait_.is_none() && plain(&item.attrs) {
            item.items.retain_mut(|item| match item {
                ImplItem::Fn(item) => !free(&item.attrs, &item.sig, &mut item.block),
                _ => true,
            });
        }
    }
}

/// Whether a patch may add, remove or re-sign the function, free or an inherent impl's.
///
/// A patch recompiles all the function's callers in the game's crate. `HotFn`, the one way into
/// patched code, calls only `Layer` methods, and the `Layer` trait fixes those. A patch may not
/// add, remove or re-sign the function if it's:
/// - a `const fn`, because the build may evaluate it into a type or a static;
/// - `main`, or of another ABI, because code outside the crate calls it;
/// - given an attribute that may add code or change its symbol, such as a macro's or
///   `#[no_mangle]`;
/// - declaring items, or holding a macro that may, because the running game may hold values of a
///   type among them.
fn free(attrs: &[Attribute], sig: &Signature, block: &mut Block) -> bool {
    sig.constness.is_none()
        && sig.abi.is_none()
        && sig.ident != "main"
        && plain(attrs)
        && !declares(block)
}

/// Whether `attrs` only document, configure, hint or lint.
pub(crate) fn plain(attrs: &[Attribute]) -> bool {
    const PLAIN: [&str; 12] = [
        "allow",
        "cfg",
        "cold",
        "deny",
        "deprecated",
        "doc",
        "expect",
        "forbid",
        "inline",
        "must_use",
        "track_caller",
        "warn",
    ];
    attrs.iter().all(|attr| {
        let path = attr.path();
        let first = path.segments.first().map(|first| first.ident.to_string());
        let tool =
            path.segments.len() > 1 && matches!(first.as_deref(), Some("clippy" | "rustfmt"));
        tool || PLAIN.iter().any(|name| path.is_ident(name))
    })
}

/// Whether `block` declares an item, however deep, or holds a macro that may ([`may_declare`]).
/// Test code doesn't count.
fn declares(block: &mut Block) -> bool {
    struct Declares(bool);
    impl VisitMut for Declares {
        fn visit_item_mut(&mut self, _: &mut Item) {
            self.0 = true;
        }

        fn visit_macro_mut(&mut self, mac: &mut Macro) {
            self.0 |= may_declare(mac);
        }
    }
    let mut declares = Declares(false);
    declares.visit_block_mut(block);
    declares.0
}

/// Empties function bodies: free functions', methods' and default methods'.
///
/// - It keeps the bodies of `const fn`s, because the build may evaluate them into a type or a
///   static. It also keeps the bodies `keep` keeps.
/// - It keeps items declared in a body, however deep, because the running game may hold values of
///   a type among them. It also keeps the macros there that may declare some, like
///   `thread_local!` ([`may_declare`]).
/// - It drops doc comments.
/// - It takes out constants' values, which [`uses`] judges.
struct Bare {
    keep: Keep,
    /// Whether the impl being visited is one of `Layer`.
    layer: bool,
    values: Vec<(String, Expr)>,
}

impl Bare {
    fn take(&mut self, name: &Ident, value: &mut Expr) {
        let infer = Expr::Infer(ExprInfer {
            attrs: Vec::new(),
            underscore_token: Default::default(),
        });
        let value = std::mem::replace(value, infer);
        self.values.push((name.to_string(), value));
    }
}

impl VisitMut for Bare {
    fn visit_attributes_mut(&mut self, attrs: &mut Vec<Attribute>) {
        attrs.retain(|attr| !attr.path().is_ident("doc"));
    }

    fn visit_item_const_mut(&mut self, item: &mut ItemConst) {
        self.take(&item.ident, &mut item.expr);
        visit_mut::visit_item_const_mut(self, item);
    }

    fn visit_impl_item_const_mut(&mut self, item: &mut ImplItemConst) {
        self.take(&item.ident, &mut item.expr);
        visit_mut::visit_impl_item_const_mut(self, item);
    }

    fn visit_trait_item_const_mut(&mut self, item: &mut TraitItemConst) {
        if let Some((_, value)) = &mut item.default {
            self.take(&item.ident, value);
        }
        visit_mut::visit_trait_item_const_mut(self, item);
    }

    fn visit_item_fn_mut(&mut self, item: &mut ItemFn) {
        let kept = self.keep == Keep::Startup && item.sig.ident == "main";
        if item.sig.constness.is_none() && !kept {
            keep_items(&mut item.block);
        }
        visit_mut::visit_item_fn_mut(self, item);
    }

    fn visit_item_impl_mut(&mut self, item: &mut ItemImpl) {
        let outer = std::mem::replace(&mut self.layer, layer(item));
        visit_mut::visit_item_impl_mut(self, item);
        self.layer = outer;
    }

    fn visit_impl_item_fn_mut(&mut self, item: &mut ImplItemFn) {
        let name = &item.sig.ident;
        let kept = self.layer && self.keep == Keep::Startup && starts(name);
        if item.sig.constness.is_none() && !kept {
            keep_items(&mut item.block);
        }
        visit_mut::visit_impl_item_fn_mut(self, item);
    }

    fn visit_trait_item_fn_mut(&mut self, item: &mut TraitItemFn) {
        if item.sig.constness.is_none()
            && let Some(body) = &mut item.default
        {
            keep_items(body);
        }
        visit_mut::visit_trait_item_fn_mut(self, item);
    }
}

/// Takes every `doc` attribute out of the file, its items and what they hold.
struct Undocumented;

impl VisitMut for Undocumented {
    fn visit_attributes_mut(&mut self, attrs: &mut Vec<Attribute>) {
        attrs.retain(|attr| !attr.path().is_ident("doc"));
    }
}

/// Takes the items under `#[cfg(test)]` out of `file`, however deep in modules and impls.
///
/// The same exclusions apply to the bodies [`crate::reach`] checks for retained values.
pub(crate) fn untested(file: &mut File) {
    Untested.visit_file_mut(file);
}

struct Untested;

impl VisitMut for Untested {
    fn visit_block_mut(&mut self, block: &mut Block) {
        block.stmts.retain(|stmt| match stmt {
            Stmt::Item(item) => !tested(item),
            Stmt::Macro(stmt) => !cfg_test(&stmt.attrs),
            Stmt::Local(local) => !cfg_test(&local.attrs),
            Stmt::Expr(Expr::Macro(expr), _) => !cfg_test(&expr.attrs),
            Stmt::Expr(..) => true,
        });
        visit_mut::visit_block_mut(self, block);
    }

    fn visit_file_mut(&mut self, file: &mut File) {
        file.items.retain(|item| !tested(item));
        visit_mut::visit_file_mut(self, file);
    }

    fn visit_item_mod_mut(&mut self, item: &mut ItemMod) {
        if let Some((_, items)) = &mut item.content {
            items.retain(|item| !tested(item));
        }
        visit_mut::visit_item_mod_mut(self, item);
    }

    fn visit_item_impl_mut(&mut self, item: &mut ItemImpl) {
        item.items.retain(|item| !tested_impl(item));
        visit_mut::visit_item_impl_mut(self, item);
    }
}

/// Whether `attrs` hold a `#[cfg(...)]` predicate that requires `test`.
fn cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<Meta>()
                .is_ok_and(|meta| requires_test(&meta))
    })
}

/// Whether `cfg` predicate `meta` holds only in test builds.
fn requires_test(meta: &Meta) -> bool {
    match meta {
        Meta::Path(path) => path.is_ident("test"),
        Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|nested| nested.iter().any(requires_test)),
        Meta::List(list) if list.path.is_ident("any") => list
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|nested| !nested.is_empty() && nested.iter().all(requires_test)),
        _ => false,
    }
}

/// Whether `item` is under `#[cfg(test)]`.
fn tested(item: &Item) -> bool {
    match item {
        Item::Const(item) => cfg_test(&item.attrs),
        Item::Enum(item) => cfg_test(&item.attrs),
        Item::ExternCrate(item) => cfg_test(&item.attrs),
        Item::Fn(item) => cfg_test(&item.attrs),
        Item::ForeignMod(item) => cfg_test(&item.attrs),
        Item::Impl(item) => cfg_test(&item.attrs),
        Item::Macro(item) => cfg_test(&item.attrs),
        Item::Mod(item) => cfg_test(&item.attrs),
        Item::Static(item) => cfg_test(&item.attrs),
        Item::Struct(item) => cfg_test(&item.attrs),
        Item::Trait(item) => cfg_test(&item.attrs),
        Item::TraitAlias(item) => cfg_test(&item.attrs),
        Item::Type(item) => cfg_test(&item.attrs),
        Item::Union(item) => cfg_test(&item.attrs),
        Item::Use(item) => cfg_test(&item.attrs),
        _ => false,
    }
}

/// Whether `item`, of an impl, is under `#[cfg(test)]`.
fn tested_impl(item: &ImplItem) -> bool {
    match item {
        ImplItem::Const(item) => cfg_test(&item.attrs),
        ImplItem::Fn(item) => cfg_test(&item.attrs),
        ImplItem::Type(item) => cfg_test(&item.attrs),
        ImplItem::Macro(item) => cfg_test(&item.attrs),
        _ => false,
    }
}

/// Whether the module `name` is declared apart from `parent` and under `#[cfg(test)]`.
///
/// `parent` is the text of the file that declares the module, as in `#[cfg(test)] mod tests;`.
/// Such a module's file isn't in the game's binary.
pub(crate) fn declares_test(parent: &str, name: &str) -> bool {
    struct Find<'a>(&'a str, bool);
    impl VisitMut for Find<'_> {
        fn visit_item_mod_mut(&mut self, item: &mut ItemMod) {
            let apart = item.content.is_none() && item.ident == self.0;
            self.1 |= apart && cfg_test(&item.attrs);
            visit_mut::visit_item_mod_mut(self, item);
        }
    }
    let Ok(mut file) = syn::parse_file(parent) else {
        return false;
    };
    let mut find = Find(name, false);
    find.visit_file_mut(&mut file);
    find.1
}

/// Empties `block` except the items declared in it, however deep, kept in order.
fn keep_items(block: &mut Block) {
    let mut items = Items(Vec::new());
    items.visit_block_mut(block);
    block.stmts = items.0;
}

/// Collects the items a block declares and the macros that may declare some ([`may_declare`]).
struct Items(Vec<Stmt>);

impl VisitMut for Items {
    fn visit_item_mut(&mut self, item: &mut Item) {
        self.0.push(Stmt::Item(item.clone()));
    }

    fn visit_stmt_macro_mut(&mut self, stmt: &mut StmtMacro) {
        if may_declare(&stmt.mac) {
            self.0.push(Stmt::Macro(stmt.clone()));
        }
    }

    fn visit_macro_mut(&mut self, mac: &mut Macro) {
        // Keep macros nested in expressions, types and patterns alongside statement macros.
        if may_declare(mac) {
            self.0.push(Stmt::Macro(StmtMacro {
                attrs: Vec::new(),
                mac: mac.clone(),
                semi_token: None,
            }));
        }
    }
}

/// The ordinary macros whose arguments can change with a patch.
///
/// They are std's macros that print, format, assert or panic, tracing's and log's, and gg-core's
/// `zone!`.
const DECLARE_NOTHING: [&str; 36] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "print",
    "println",
    "eprint",
    "eprintln",
    "write",
    "writeln",
    "format",
    "format_args",
    "panic",
    "todo",
    "unimplemented",
    "unreachable",
    "dbg",
    "vec",
    "matches",
    "trace",
    "debug",
    "info",
    "warn",
    "error",
    "event",
    "span",
    "trace_span",
    "debug_span",
    "info_span",
    "warn_span",
    "error_span",
    "zone",
    "bail",
    "ensure",
];

/// Whether the macro `mac` in a function body may declare items.
///
/// Even a known macro may wrap another invocation or a block declaring a static. Inspect tokens
/// because macros like `tracing::info!` take more than Rust expressions. Skip string literals.
pub(crate) fn may_declare(mac: &Macro) -> bool {
    let mut path = mac.path.segments.iter();
    let Some(name) = path.next_back() else {
        return true;
    };
    if !DECLARE_NOTHING.iter().any(|known| name.ident == known) {
        return true;
    }
    if let Some(root) = path.next()
        && (path.next().is_some() || !known_root(&root.ident.to_string()))
    {
        return true;
    }
    nested(TokenBuffer::new2(mac.tokens.clone()).begin())
}

pub(crate) fn known_root(root: &str) -> bool {
    matches!(
        root,
        "std" | "core" | "alloc" | "tracing" | "log" | "gg_core" | "gg_engine" | "anyhow"
    )
}

fn nested(mut cursor: Cursor<'_>) -> bool {
    while let Some((_, next)) = cursor.token_tree() {
        if let Some((inside, ..)) = cursor.any_group()
            && nested(inside)
        {
            return true;
        }
        if let Some((word, _)) = cursor.ident() {
            let invocation = next
                .punct()
                .is_some_and(|(p, after)| p.as_char() == '!' && after.any_group().is_some());
            if invocation
                || matches!(
                    word.to_string().as_str(),
                    "static"
                        | "struct"
                        | "enum"
                        | "union"
                        | "trait"
                        | "impl"
                        | "fn"
                        | "mod"
                        | "type"
                )
            {
                return true;
            }
        }
        cursor = next;
    }
    false
}

/// `file` without the macros [`keep_items`] kept in its bodies, those that may declare items.
fn without_macros(mut file: File) -> File {
    struct Drop;
    impl VisitMut for Drop {
        fn visit_block_mut(&mut self, block: &mut Block) {
            block
                .stmts
                .retain(|stmt| !matches!(stmt, Stmt::Macro(stmt) if may_declare(&stmt.mac)));
            visit_mut::visit_block_mut(self, block);
        }
    }
    Drop.visit_file_mut(&mut file);
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game's module: types, a static, a `const fn`, functions, a trait with a default method,
    /// impls (one with methods named like a `Layer`'s, one of `Layer`, one of `Ticker`), and
    /// `main`.
    const MODULE: &str = r#"
//! The game.

use std::time::Duration;

static SPEED: f32 = 1.0;

/// Where it is.
struct Ship {
    x: f32,
}

const fn lanes() -> u32 {
    3
}

fn steer(ship: &mut Ship, by: f32) {
    // Right is positive.
    ship.x += by * SPEED;
}

fn launch() -> u32 {
    struct Burst {
        count: u32,
    }
    fn count(burst: &Burst) -> u32 {
        burst.count
    }
    count(&Burst { count: 3 })
}

trait Turn {
    fn turn(&mut self) {
        println!("turning");
    }
}

impl Turn for Ship {}

impl Ship {
    fn stop(&mut self) {
        self.x = 0.0;
    }

    fn load(&mut self) {
        self.x = 2.0;
    }

    fn attach(&mut self) {
        self.x = 1.0;
    }
}

impl Layer for Ship {
    fn load(&mut self, cx: &mut Context) {
        cx.add_texture("ship.png");
    }

    fn attach(&mut self, cx: &mut Context) {
        cx.world_mut().spawn(Ship { x: 0.0 });
    }

    fn restored(&mut self, cx: &mut Context) {
        cx.play_music("theme.ogg");
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(Sail { x: 0.5 }))
    }
}

impl Ticker for Sail {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        self.x += 1.0;
    }
}

fn main() {
    App::new("Ships").run();
}
"#;

    /// `MODULE` with `from` replaced by `to`. `MODULE` holds `from` once.
    fn edited(from: &str, to: &str) -> String {
        assert_eq!(MODULE.matches(from).count(), 1, "{from}");
        MODULE.replace(from, to)
    }

    /// An edit to the values of `consts` and to `use`s of `imports`.
    fn patched(consts: &[&str], imports: &[&str]) -> Edit {
        let [consts, imports] =
            [consts, imports].map(|names| names.iter().map(|name| name.to_string()).collect());
        Edit::Bodies { consts, imports }
    }

    /// An edit inside function bodies, with no constants or `use`s.
    fn bodies() -> Edit {
        patched(&[], &[])
    }

    /// Constants: free, an impl's, a trait's default, one declared in a body, and one an array's
    /// length uses.
    const CONSTS: &str = r#"
const SPEED: f32 = 2.0;
const LANES: usize = 3;

struct Road {
    lanes: [f32; LANES],
}

impl Ship {
    const TURN: f32 = 0.5;
}

trait Grip {
    const GRIP: f32 = 0.9;
}

fn steer() -> f32 {
    const DRAG: f32 = 0.1;
    DRAG * SPEED
}
"#;

    #[test]
    fn edits_to_constants_values_name_them() {
        for (from, to, consts) in [
            ("2.0", "3.5", &["SPEED"][..]),
            ("0.5", "0.5 * 2.0", &["TURN"]),
            ("0.9", "0.8", &["GRIP"]),
            ("0.1", "0.2", &["DRAG"]),
            ("= 3;", "= 4;", &["LANES"]),
        ] {
            assert_eq!(CONSTS.matches(from).count(), 1, "{from}");
            let edit = classify(CONSTS, &CONSTS.replace(from, to));
            assert_eq!(edit, patched(consts, &[]), "{from} -> {to}");
        }
        // Two at once, beside an edit inside a function body, sorted.
        let both = CONSTS.replace("2.0", "1.0").replace("0.1", "0.3");
        let both = both.replace("DRAG * SPEED", "DRAG * SPEED * 2.0");
        assert_eq!(classify(CONSTS, &both), patched(&["DRAG", "SPEED"], &[]));
        // A constant's type, name or visibility is outside function bodies, and so is an added one.
        for (from, to) in [
            ("SPEED: f32", "SPEED: f64"),
            ("const TURN", "const TURNING"),
            ("const SPEED", "pub const SPEED"),
            (
                "    const DRAG",
                "    const PULL: f32 = 1.0;\n    const DRAG",
            ),
        ] {
            assert_eq!(CONSTS.matches(from).count(), 1, "{from}");
            let edit = classify(CONSTS, &CONSTS.replace(from, to));
            let outside = Edit::Rebuild("an edit outside function bodies");
            assert_eq!(edit, outside, "{from} -> {to}");
        }
        // One in code run as the game starts.
        let main = "fn main() {\n    const TITLE: &str = \"Ships\";\n    run(TITLE);\n}\n";
        let edit = classify(main, &main.replace("Ships", "Boats"));
        assert_eq!(edit, patched(&["TITLE"], &[]));
    }

    /// Modules using `SPEED`, edited, and `HALF`, which its value names.
    const USED: &str = "pub const SPEED: f32 = 2.0;\npub const HALF: f32 = SPEED / 2.0;\n";

    /// A module [`uses`] read is read again when its text changes, so a module fixed since reads.
    #[test]
    fn a_module_fixed_since_its_last_read_reads() {
        let speed = ["SPEED".to_owned()];
        assert_eq!(uses_of(&[USED, "fn {"], &speed), Uses::Rebuild(0, UNREAD));
        let fixed = "fn speed() -> f32 {\n    SPEED\n}\n";
        assert_eq!(uses_of(&[USED, fixed], &speed), Uses::Bodies);
        let typed = "struct Lanes([f32; SPEED as usize]);\n";
        assert_eq!(uses_of(&[USED, typed], &speed), Uses::Rebuild(0, IN_A_TYPE));
        assert_eq!(uses_of(&[USED, fixed], &speed), Uses::Bodies);
    }

    /// [`uses`] in `texts`, each a module of its own: `src/0.rs`, `src/1.rs`...
    fn uses_of(texts: &[&str], edited: &[String]) -> Uses {
        let paths: Vec<PathBuf> = (0..texts.len())
            .map(|at| PathBuf::from(format!("src/{at}.rs")))
            .collect();
        let modules: Vec<(&Path, &str)> = paths
            .iter()
            .map(PathBuf::as_path)
            .zip(texts.iter().copied())
            .collect();
        uses(&modules, edited)
    }

    #[test]
    fn an_edited_constant_patches_where_function_bodies_alone_use_it() {
        let speed = ["SPEED".to_string()];
        let patchable = [
            // Function bodies, a macro's tokens among them, and through a `use`'s rename.
            "use crate::consts::HALF as H;\n\nfn steer(x: &mut f32) {\n    *x += H * 2.0;\n    \
             println!(\"{}\", SPEED);\n}\n",
            // A repeat's length in a body, a pattern, a closure and a default method.
            "fn lanes() -> usize {\n    let lanes = [0.0; SPEED as usize];\n    match 1.0 {\n        \
             SPEED => 1,\n        _ => (|| HALF as usize)(),\n    }\n}\n",
            "trait Turn {\n    fn turn(&self) -> f32 {\n        SPEED\n    }\n}\n",
            // Not uses: a `use`, a doc comment and a word in a string. A patch carries the uses in
            // a `load` of an impl not of `Layer`, and in test code, which the game doesn't hold.
            "/// Twice SPEED.\nuse crate::consts::SPEED;\n\nfn speed() -> &'static str {\n    \
             \"HALF\"\n}\n",
            "impl Ship {\n    fn load(&self) -> f32 {\n        SPEED\n    }\n}\n",
            // A `Ticker`'s `tick`, which runs as the game runs.
            "impl Ticker for Play {\n    fn tick(&mut self) -> f32 {\n        SPEED\n    }\n}\n",
            "#[cfg(test)]\nstatic TOP: f32 = SPEED;\n\n#[cfg(test)]\nmod tests {\n    \
             struct Lanes([f32; SPEED as usize]);\n}\n",
        ];
        for module in patchable {
            assert_eq!(uses_of(&[USED, module], &speed), Uses::Bodies, "{module}");
        }
        // A layer's `attach`, which [`reach`](crate::reach) reports.
        let attach = "impl Layer for Game {\n    fn attach(&mut self) {\n        spawn(HALF);\n    \
                      }\n}\n";
        let both = ["LANES".to_string(), "SPEED".to_string()];
        assert_eq!(uses_of(&[USED, attach], &both), Uses::Bodies);
        for (module, why) in [
            // In a type, outside function bodies or in one.
            (
                "struct Road {\n    lanes: [f32; HALF as usize],\n}\n",
                IN_A_TYPE,
            ),
            (
                "fn spawn() {\n    let lanes: [f32; SPEED as usize] = todo!();\n}\n",
                IN_A_TYPE,
            ),
            (
                "fn grid() -> usize {\n    size::<Grid<{ H }>>()\n}\n",
                IN_A_TYPE,
            ),
            ("fn steer(by: [f32; SPEED as usize]) {}\n", IN_A_TYPE),
            // Outside function bodies.
            ("static TOP: f32 = SPEED;\n", OUTSIDE_BODIES),
            (
                "enum Lane {\n    Left = SPEED as isize,\n}\n",
                OUTSIDE_BODIES,
            ),
            ("const fn top() -> f32 {\n    HALF\n}\n", OUTSIDE_BODIES),
            (
                "thread_local! {\n    static TOP: f32 = SPEED;\n}\n",
                OUTSIDE_BODIES,
            ),
            (
                "fn steer() {\n    static TOP: f32 = SPEED;\n}\n",
                OUTSIDE_BODIES,
            ),
            // In a body, in a macro that may declare items with it.
            (
                "fn steer() {\n    thread_local! {\n        static TOP: f32 = SPEED;\n    }\n}\n",
                USED_DECLARING,
            ),
            ("fn steer() { let _ = cached!(SPEED); }", USED_DECLARING),
            ("fn steer() { dbg!(cached!(SPEED)); }", USED_DECLARING),
            // In code run as the game starts.
            ("fn main() {\n    run(SPEED);\n}\n", AT_START),
            (
                "impl Layer for Game {\n    fn load(&mut self) {\n        speed(HALF);\n    }\n}\n",
                AT_START,
            ),
            (
                "impl Layer for Game {\n    fn ticks(&mut self) {\n        speed(HALF);\n    }\n}\n",
                AT_START,
            ),
        ] {
            let module = format!("use crate::consts::HALF as H;\n\n{module}");
            assert_eq!(
                uses_of(&[USED, &module], &speed),
                Uses::Rebuild(0, why),
                "{module}"
            );
        }
        // The edited constant named in the rebuild is the one the use reaches.
        let typed = "struct Road {\n    lanes: [f32; HALF as usize],\n}\n";
        assert_eq!(uses_of(&[USED, typed], &both), Uses::Rebuild(1, IN_A_TYPE));
        // A module that doesn't parse could hide a use.
        assert_eq!(uses_of(&[USED, "fn {"], &speed), Uses::Rebuild(0, UNREAD));
    }

    #[test]
    fn edits_inside_function_bodies_are_patchable() {
        for (from, to) in [
            // Bodies of: a method, a default method, a `Ticker`'s `tick`, a function declared in a
            // body, and another impl's method named like a `Layer`'s.
            ("ship.x += by * SPEED;", "ship.x -= by * SPEED * 2.0;"),
            (
                "self.x = 0.0;",
                "self.x = 0.0;\n        println!(\"stopped\");",
            ),
            ("println!(\"turning\");", "println!(\"turning left\");"),
            ("self.x += 1.0;", "self.x += 2.0;"),
            ("burst.count\n", "burst.count * 2\n"),
            ("self.x = 2.0;", "self.x = 3.0;"),
            // Comments and whitespace.
            ("// Right is positive.", "// Left is negative."),
            (
                "fn steer(ship: &mut Ship, by: f32) {",
                "fn steer(ship:&mut Ship,by:f32){",
            ),
        ] {
            let edit = classify(MODULE, &edited(from, to));
            assert_eq!(edit, bodies(), "{from} -> {to}");
        }
    }

    /// An edit inside a `Layer`'s `attach` is patched, even beside other edits.
    ///
    /// So is an edit to another impl's method of that name. [`reach`](crate::reach) reports the
    /// edit inside `attach`.
    #[test]
    fn edits_inside_a_layers_attach_are_patched() {
        let attached = edited("Ship { x: 0.0 }", "Ship { x: 5.0 }");
        assert_eq!(classify(MODULE, &attached), bodies());
        let beside = attached.replace("self.x += 1.0;", "self.x += 2.0;");
        assert_eq!(classify(MODULE, &beside), bodies());
        let other = classify(MODULE, &edited("self.x = 1.0;", "self.x = 4.0;"));
        assert_eq!(other, bodies());
    }

    /// An edit to test code is no change.
    ///
    /// Items under `#[cfg(test)]`, a module of tests and a declaration of one apart aren't in the
    /// game's binary. Editing, adding or removing one is no change.
    #[test]
    fn edits_to_test_code_are_no_change() {
        let tested = format!(
            "{MODULE}
#[cfg(test)]
mod tests {{
    use super::*;

    #[test]
    fn steers() {{
        assert_eq!(1, 1);
    }}
}}

#[cfg(test)]
mod more;

#[cfg(test)]
fn helper() -> u32 {{
    1
}}

#[cfg(test)]
impl Ship {{
    fn at(&self) -> f32 {{
        self.x
    }}
}}

impl Ship {{
    #[cfg(test)]
    fn peek(&self) -> f32 {{
        self.x
    }}
}}
"
        );
        for (from, to) in [
            ("assert_eq!(1, 1);", "assert_eq!(2, 2);\n        helper();"),
            ("fn steers()", "fn steers_right()"),
            ("use super::*;", "use super::*;\n    use std::fmt;"),
            ("mod more;", "mod fewer;"),
            (
                "fn helper() -> u32 {\n    1",
                "fn helper() -> f32 {\n    1.0",
            ),
            ("self.x\n    }\n}\n\nimpl", "self.x * 2.0\n    }\n}\n\nimpl"),
            ("fn peek(&self) -> f32", "fn peek(&self) -> f64"),
        ] {
            assert_eq!(tested.matches(from).count(), 1, "{from}");
            let edited = tested.replace(from, to);
            assert_eq!(classify(&tested, &edited), Edit::Same, "{from} -> {to}");
        }
        // Added or removed.
        let module = format!("{MODULE}\n#[cfg(test)]\nmod tests {{\n    fn one() {{}}\n}}\n");
        assert_eq!(classify(MODULE, &module), Edit::Same);
        assert_eq!(classify(&module, MODULE), Edit::Same);
        // Beside an edit inside a function body, only that edit counts.
        let beside = tested.replace("assert_eq!(1, 1);", "assert_eq!(3, 3);");
        let beside = beside.replace("self.x += 1.0;", "self.x += 2.0;");
        assert_eq!(classify(&tested, &beside), bodies());
        // A module of that name not under `#[cfg(test)]` is the game's.
        let plain = MODULE.replace(
            "fn main()",
            "mod tests {\n    pub fn one() {}\n}\n\nfn main()",
        );
        let outside = Edit::Rebuild("an edit outside function bodies");
        assert_eq!(classify(MODULE, &plain), outside);
    }

    /// An edit only to doc comments is no change, because doc comments make no code.
    #[test]
    fn edits_to_doc_comments_are_no_change() {
        let docs = MODULE.replace(
            "fn launch()",
            "/// Launches.\n#[doc = \"Old.\"]\nfn launch()",
        );
        for (from, to) in [
            ("//! The game.", "//! The game, a ship.\n//! More."),
            ("/// Launches.", "/// Launches a ship."),
            ("#[doc = \"Old.\"]", "#[doc = \"New.\"]"),
            ("/// Launches.\n", ""),
            ("/// Where it is.", "/// Where it is, in meters."),
        ] {
            assert_eq!(docs.matches(from).count(), 1, "{from}");
            let edited = docs.replace(from, to);
            assert_eq!(classify(&docs, &edited), Edit::Same, "{from} -> {to}");
        }
        let body = docs
            .replace("/// Launches.", "/// Steered.")
            .replace("self.x += 1.0;", "self.x += 2.0;");
        assert_eq!(classify(&docs, &body), bodies());
    }

    #[test]
    fn a_module_declared_apart_under_cfg_test_is_found() {
        let parent = "mod ship;\n\n#[cfg(test)]\nmod tests;\n\nmod inner {\n    #[cfg(test)]\n    mod checks;\n}\n";
        for name in ["tests", "checks"] {
            assert!(declares_test(parent, name), "{name}");
        }
        for name in ["ship", "nope"] {
            assert!(!declares_test(parent, name), "{name}");
        }
        assert!(!declares_test("mod tests {}", "tests"));
        assert!(!declares_test("#[cfg(test)] mod tests {}", "tests"));
        assert!(!declares_test("fn {", "tests"));
    }

    #[test]
    fn functions_and_uses_patch_as_they_come_go_and_change() {
        for (from, to) in [
            // A function re-signed, made public, added or removed.
            (
                "fn steer(ship: &mut Ship, by: f32)",
                "fn steer(ship: &mut Ship, by: f64)",
            ),
            ("fn steer(", "pub(crate) fn steer("),
            (
                "impl Turn for Ship {}",
                "impl Turn for Ship {}\n\nfn dock(ship: &mut Ship) -> Duration {\n    \
                 ship.x = 0.0;\n    Duration::ZERO\n}",
            ),
            (
                "fn steer(ship: &mut Ship, by: f32) {\n    // Right is positive.\n    \
                 ship.x += by * SPEED;\n}\n",
                "",
            ),
            // Methods: given hints, added, and in an impl of their own.
            (
                "    fn stop(&mut self) {",
                "    #[inline]\n    #[allow(dead_code)]\n    fn stop(&mut self) {",
            ),
            (
                "    fn stop(&mut self) {",
                "    fn dock(&mut self) {}\n\n    fn stop(&mut self) {",
            ),
            (
                "impl Turn for Ship {}",
                "impl Turn for Ship {}\n\nimpl Ship {\n    fn dock(&self) {}\n}",
            ),
            // One declared in a body.
            (
                "    count(&Burst { count: 3 })",
                "    fn twice(n: u32) -> u32 {\n        n * 2\n    }\n    \
                 twice(count(&Burst { count: 3 }))",
            ),
            // A `use` added, removed, and in a body.
            (
                "use std::time::Duration;",
                "use std::time::{Duration, Instant};",
            ),
            ("use std::time::Duration;\n", ""),
            (
                "self.x += 1.0;",
                "use std::f32::consts::PI;\n        self.x += PI;",
            ),
        ] {
            let edit = classify(MODULE, &edited(from, to));
            let patches = matches!(&edit, Edit::Bodies { consts, .. } if consts.is_empty());
            assert!(patches, "{from} -> {to}: {edit:?}");
        }
        // A function added with the `use` its signature needs.
        let since = edited(
            "use std::time::Duration;",
            "use std::time::{Duration, Instant};\n\nfn since(at: Instant) -> Duration {\n    \
             at.elapsed()\n}",
        );
        assert_eq!(classify(MODULE, &since), patched(&[], &["Instant"]));
    }

    #[test]
    fn a_changed_use_rebuilds_where_code_a_patch_doesnt_carry_uses_its_names() {
        // Each module's `use` changes from `gg` to `other`.
        let changed = |module: &str| classify(module, &module.replace("gg::", "other::"));
        for (module, why) in [
            // In a type, a derive, a `Layer` method's signature and a constant's value.
            ("use gg::Wait;\n\nstruct Ship(Wait);\n", USED_OUTSIDE),
            (
                "use gg::Component;\n\n#[derive(Component)]\nstruct Ship;\n",
                USED_OUTSIDE,
            ),
            (
                "use gg::Context;\n\nimpl Layer for Game {\n    fn update(&mut self, cx: &mut \
                 Context) {}\n}\n",
                USED_OUTSIDE,
            ),
            (
                "use gg::LANES;\n\nconst ROAD: usize = LANES * 2;\n",
                USED_OUTSIDE,
            ),
            // In code run as the game starts.
            (
                "use gg::App;\n\nfn main() {\n    App::new().run();\n}\n",
                USED_AT_START,
            ),
            // A `use` other modules may import through, a glob's, or an anonymous trait import.
            ("pub use gg::Wait;\n", PUBLIC_USE),
            ("pub(crate) use gg::Wait;\n", PUBLIC_USE),
            ("use gg::*;\n", GLOB),
            ("use gg::Trait as _;\n", ANONYMOUS_USE),
        ] {
            assert_eq!(changed(module), Edit::Rebuild(why), "{module}");
        }
        // Only one of two alike, removed.
        let twice = "use gg::Wait;\n\nstruct Ship(Wait);\n\nfn wait() {\n    use gg::Wait;\n}\n";
        let once = twice.replacen("use gg::Wait;\n", "", 1);
        assert_eq!(classify(twice, &once), Edit::Rebuild(USED_OUTSIDE));
        // Only function bodies, including types in them and functions' signatures; `attach` too.
        let aim =
            "use gg::Vec2;\n\nfn aim() -> Vec2 {\n    let at: Vec2 = Vec2::ZERO;\n    at\n}\n";
        assert_eq!(changed(aim), patched(&[], &["Vec2"]));
        let attach = "use gg::spawn;\n\nimpl Layer for Game {\n    fn attach(&mut self) {\n        spawn();\n    \
             }\n}\n";
        assert_eq!(changed(attach), patched(&[], &["spawn"]));
    }

    /// Whether [`reached`] finds `Cell`, which a `use` of the first of `modules` brings in.
    fn takes_cell(modules: &[(&str, &str)]) -> bool {
        let modules: Vec<(&Path, &str)> = (modules.iter())
            .map(|&(path, text)| (Path::new(path), text))
            .collect();
        let edited = [("Cell".to_owned(), modules[0].0.to_owned())];
        let found = reached(&modules, Path::new("src"), &edited);
        assert!(
            found.is_none_or(|found| found == (0, USED_BELOW)),
            "{found:?}"
        );
        found.is_some()
    }

    #[test]
    fn a_changed_use_is_found_where_other_modules_take_its_name() {
        let main = (
            "src/main.rs",
            "mod board;\n\nuse gg::Cell;\n\nfn main() {}\n",
        );
        for board in [
            "struct Board([crate::Cell; 16]);",
            "use super::Cell;\n\nstruct Board([Cell; 16]);",
            "use crate::{Cell as Tile, Row};\n\nstruct Board([Tile; 16]);",
            "use super::*;\n\nstruct Board([Cell; 16]);",
            "use crate as game;\n\nstruct Board([game::Cell; 16]);",
            "mod rows {\n    struct Row(super::super::Cell);\n}",
            "fn clear() {\n    crate::Cell::clear();\n}",
            "fn clear() {\n    println!(\"{}\", super::Cell::NAME);\n}",
            "#[derive(Of)]\n#[of(crate::Cell)]\nstruct Board;",
            // It may be called in the edited module.
            "macro_rules! row {\n    () => { struct Row(Cell); };\n}",
        ] {
            assert!(takes_cell(&[main, ("src/board.rs", board)]), "{board}");
        }
        // Another `Cell`: another crate's, another module's or its own.
        for board in [
            "use gg::Cell;\n\nstruct Board([Cell; 16]);",
            "use ::gg::Cell;\n\nstruct Board([Cell; 16]);",
            "use gg::prelude::*;\n\nstruct Board([Cell; 16]);",
            "use crate::tiles::Cell;\n\nstruct Board([Cell; 16], crate::tiles::Cell);",
            "struct Cell;\n\nstruct Board([Cell; 16], self::Cell);",
            "/// As `crate::Cell`.\nstruct Board;",
            "#[cfg(test)]\nmod tests {\n    use super::super::*;\n    struct Board(Cell);\n}",
        ] {
            assert!(!takes_cell(&[main, ("src/board.rs", board)]), "{board}");
        }
    }

    #[test]
    fn a_changed_use_is_found_only_where_its_module_leads() {
        let main = ("src/main.rs", "mod board;\nmod ui;\n\nfn main() {}\n");
        let taken = "struct Row(super::Cell);";
        for board in ["src/board.rs", "src/board/mod.rs"] {
            let board = (board, "mod row;\n\nuse gg::Cell;\n");
            assert!(takes_cell(&[board, main, ("src/board/row.rs", taken)]));
            // `super` is the crate's root here.
            assert!(!takes_cell(&[board, main, ("src/ui.rs", taken)]));
            // Through names `use`s give the module and one above it, or not through them.
            for (ui, takes) in [
                ("use crate::board;\n\nstruct Hud(board::Cell);", true),
                ("use crate::board::{self as b, Row};\n\nuse b::Cell;", true),
                (
                    "use crate as game;\nuse game::board as b;\n\nstruct Hud(b::Cell);",
                    true,
                ),
                (
                    "use crate::board;\nuse gg::Cell;\n\nstruct Hud(Cell, board::Row);",
                    false,
                ),
            ] {
                assert_eq!(takes_cell(&[board, main, ("src/ui.rs", ui)]), takes, "{ui}");
            }
        }
        // A `use` in a module declared in the file's text.
        let board = (
            "src/board.rs",
            "mod row {\n    mod gap;\n    use gg::Cell;\n}\n",
        );
        assert!(takes_cell(&[board, main, ("src/board/row/gap.rs", taken)]));
        // Through a third module, which hands on all the edited one brings in.
        let main = ("src/main.rs", "mod board;\nmod ui;\n\nuse gg::Cell;\n");
        let ui = ("src/ui.rs", "use crate::board::Cell;\n\nstruct Hud(Cell);");
        assert!(!takes_cell(&[main, ui, ("src/board.rs", "use super::*;")]));
        assert!(takes_cell(&[
            main,
            ui,
            ("src/board.rs", "pub(crate) use super::*;")
        ]));
        // Where files may not be the modules their paths say, any mention counts.
        let ui = ("src/ui.rs", "struct Hud(Cell);");
        assert!(!takes_cell(&[main, ui]));
        for unsure in ["#[path = \"ui.rs\"]\nmod hud;", "include!(\"ui.rs\");"] {
            assert!(
                takes_cell(&[main, ui, ("src/board.rs", unsure)]),
                "{unsure}"
            );
        }
        assert!(takes_cell(&[("src/game.rs", main.1), ui]), "no root");
        // One that doesn't parse could hide a mention.
        let edited = [("Cell".to_owned(), PathBuf::from(main.0))];
        let broken = [
            (Path::new(main.0), main.1),
            (Path::new("src/ui.rs"), "fn {"),
        ];
        let found = reached(&broken, Path::new("src"), &edited);
        assert_eq!(found, Some((0, UNREAD_BESIDE)));
    }

    /// Adding, removing or swapping `use ... as _` rebuilds, because trait imports change method
    /// resolution anywhere in scope; keeping them unchanged still lets body-only edits patch.
    #[test]
    fn anonymous_trait_use_edits_need_a_rebuild() {
        let rebuild = || Edit::Rebuild(ANONYMOUS_USE);
        let base = "fn tick() {\n    step(1);\n}\n";
        let with_trait = "use foo::Trait as _;\n\nfn tick() {\n    step(1);\n}\n";
        let with_other = "use foo::Other as _;\n\nfn tick() {\n    step(1);\n}\n";
        assert_eq!(classify(base, with_trait), rebuild());
        assert_eq!(classify(with_trait, base), rebuild());
        assert_eq!(classify(with_trait, with_other), rebuild());
        // Inside a grouped `use` or a function body too.
        let grouped_old = "use foo::Bar;\n\nfn tick() {\n    Bar::run();\n}\n";
        let grouped_new = "use foo::{Bar, Trait as _};\n\nfn tick() {\n    Bar::run();\n}\n";
        assert_eq!(classify(grouped_old, grouped_new), rebuild());
        let in_body = "fn tick() {\n    use foo::Trait as _;\n    step(1);\n}\n";
        assert_eq!(classify(base, in_body), rebuild());
        // Unchanged `as _` with a body-only edit still patches as `Bodies`.
        let body_edited = with_trait.replace("step(1)", "step(2)");
        assert_eq!(classify(with_trait, &body_edited), bodies());
        // Adding a sibling named import beside an unchanged `as _` still patches.
        let sibling_old = "use foo::{Bar, Trait as _};\nfn tick() { Bar::run(); }\n";
        let sibling_new = "use foo::{Bar, Baz, Trait as _};\nfn tick() { Baz::run(); }\n";
        assert_eq!(classify(sibling_old, sibling_new), patched(&[], &["Baz"]));
        // Reordering identical `as _` imports beside a body edit still patches.
        let two_ab = "use foo::A as _;\nuse foo::B as _;\n\nfn tick() {\n    step(1);\n}\n";
        let two_ba = "use foo::B as _;\nuse foo::A as _;\n\nfn tick() {\n    step(2);\n}\n";
        assert_eq!(classify(two_ab, two_ba), bodies());
        // An anonymous trait import under `#[cfg(test)]` is still ignored.
        let test_only = format!("#[cfg(test)]\nuse foo::Trait as _;\n\n{base}");
        assert_eq!(classify(base, &test_only), Edit::Same);
    }

    #[test]
    fn edits_outside_function_bodies_need_a_rebuild() {
        for (from, to) in [
            ("    x: f32,", "    x: f32,\n    y: f32,"),
            ("    3\n", "    4\n"),
            ("static SPEED: f32 = 1.0;", "static SPEED: f32 = 2.0;"),
            // A type declared in a body: the running game may hold its values.
            (
                "        count: u32,",
                "        count: u32,\n        size: f32,",
            ),
            // Functions a patch can't add, remove or re-sign: `const`, of another ABI, given an
            // attribute that may add code or change a symbol, or declaring a type.
            ("fn steer(", "const fn steer("),
            ("fn steer(", "extern \"C\" fn steer("),
            ("fn steer(", "#[no_mangle]\nfn steer("),
            (
                "impl Turn for Ship {}",
                "impl Turn for Ship {}\n\n#[system]\nfn dock() {}",
            ),
            (
                "impl Turn for Ship {}",
                "impl Turn for Ship {}\n\nfn dock() {\n    struct Bay;\n}",
            ),
            ("impl Ship {", "#[methods]\nimpl Ship {"),
            // A method added to an impl of a trait, a `Layer`'s too.
            (
                "impl Turn for Ship {}",
                "impl Turn for Ship {\n    fn turn(&mut self) {}\n}",
            ),
            (
                "    fn ticks(&mut self",
                "    fn detach(&mut self, cx: &mut Context) {}\n\n    fn ticks(&mut self",
            ),
        ] {
            let edit = classify(MODULE, &edited(from, to));
            let outside = Edit::Rebuild("an edit outside function bodies");
            assert_eq!(edit, outside, "{from} -> {to}");
        }
    }

    /// An edit to a macro in a function body that may declare items rebuilds.
    ///
    /// Such macros include `thread_local!`, `bitflags!` and a game's own. They are compared, so
    /// editing or adding one rebuilds. A macro known to declare nothing, like tracing's `info!`,
    /// patches. One under `#[cfg(test)]` doesn't count.
    #[test]
    fn edits_to_a_macro_that_may_declare_items_in_a_body_need_a_rebuild() {
        let module = "fn steer(ship: &mut Ship) {\n    thread_local! {\n        static TURNS: u32 = \
                      1;\n    }\n    tracing::info!(\"steering\");\n    ship.x += 1.0;\n}\n";
        let declaring = || Edit::Rebuild(DECLARING);
        let added = |text: &str| module.replace("    ship.x", &format!("    {text}\n    ship.x"));
        for (to, edit) in [
            (
                module.replace("TURNS: u32 = 1", "TURNS: u32 = 2"),
                declaring(),
            ),
            (
                added("bitflags! { struct Lanes: u8 { const LEFT = 1; } }"),
                declaring(),
            ),
            (added("lanes!(ship);"), declaring()),
            (
                module.replace("\"steering\"", "\"steering left\""),
                bodies(),
            ),
            (added("#[cfg(test)]\n    lanes!(ship);"), Edit::Same),
        ] {
            assert_eq!(classify(module, &to), edit, "{to}");
        }
        // An edit to a macro known to declare nothing rebuilds in a `const fn`'s body, like any
        // edit there.
        let lanes = "const fn lanes() -> u32 {\n    3\n}\n";
        let checked = "const fn lanes() -> u32 {\n    assert!(true);\n    3\n}\n";
        let outside = Edit::Rebuild("an edit outside function bodies");
        assert_eq!(classify(lanes, checked), outside);
    }

    #[test]
    fn a_macro_can_hide_a_static_in_an_expression_or_inside_another_macro() {
        for expr in [
            "cached!(1)",
            "custom::format!(1)",
            "format!(\"{}\", cached!(1))",
            "tracing::info!(result = ?cached!(1))",
            "vec![{ static X: u32 = 1; X }; 3]",
        ] {
            let source = format!("fn steer() {{ let _ = {expr}; }}");
            assert_eq!(
                classify(&source, &source.replace('1', "2")),
                Edit::Rebuild(DECLARING),
                "{source}"
            );
        }
        let imported = "use left::cached; fn steer() { let _ = cached!(); }";
        assert_eq!(
            classify(imported, &imported.replace("left", "right")),
            Edit::Rebuild(USE_DECLARING)
        );
        let ordinary =
            r#"fn steer() { std::println!("1!"); tracing::info!(?x, "1"); let _ = vec![1; 4]; }"#;
        assert_eq!(classify(ordinary, &ordinary.replace('1', "2")), bodies());
    }

    #[test]
    fn edits_to_code_that_runs_as_the_game_starts_need_a_rebuild() {
        for (from, to) in [
            (
                "cx.add_texture(\"ship.png\");",
                "cx.add_texture(\"boat.png\");",
            ),
            (
                "cx.play_music(\"theme.ogg\");",
                "cx.play_music(\"calm.ogg\");",
            ),
            ("App::new(\"Ships\")", "App::new(\"Boats\")"),
            ("Sail { x: 0.5 }", "Sail { x: 1.5 }"),
        ] {
            let edit = classify(MODULE, &edited(from, to));
            assert!(
                matches!(edit, Edit::Rebuild(why) if why.contains("starts")),
                "{edit:?}"
            );
        }
        // Beside an edit inside `attach`.
        let both = edited("Ship { x: 0.0 }", "Ship { x: 5.0 }").replace("ship.png", "boat.png");
        let edit = classify(MODULE, &both);
        assert!(
            matches!(edit, Edit::Rebuild(why) if why.contains("starts")),
            "{edit:?}"
        );
    }

    #[test]
    fn text_that_doesnt_parse_is_patched_to_hear_rustc_unless_its_the_builds() {
        let broken = edited("ship.x += by * SPEED;", "ship.x += by *;");
        assert_eq!(classify(MODULE, &broken), Edit::Unreadable);
        // Build text in syntax syn doesn't know can't be compared with.
        for new in [MODULE, broken.as_str()] {
            assert!(matches!(classify("fn steer( {", new), Edit::Rebuild(_)));
        }
    }

    /// `#[cfg(test)]` and `#[cfg(all(test, ...))]` items are test-only, whereas `#[cfg(not(test))]`
    /// and `#[cfg(any(test, ...))]` compile into the game.
    #[test]
    fn compound_cfg_predicates_tell_test_only_code_from_game_code() {
        let base = "fn tick() {}\n";
        for test_only in [
            "#[cfg(test)]",
            "#[cfg(all(test, unix))]",
            "#[cfg(all(unix, all(test, target_pointer_width = \"64\")))]",
            "#[cfg(any(all(test, unix), all(test, windows)))]",
        ] {
            let added = format!("{base}{test_only}\nstruct Fixture(u32);\n");
            assert_eq!(classify(base, &added), Edit::Same, "{test_only}");
            let parent = format!("{test_only}\nmod tests;\n");
            assert!(declares_test(&parent, "tests"), "{test_only}");
        }
        for game_code in [
            "#[cfg(not(test))]",
            "#[cfg(all(not(test), unix))]",
            "#[cfg(any(test, unix))]",
            "#[cfg(any(test, feature = \"dev\"))]",
            "#[cfg(all())]",
        ] {
            let added = format!("{base}{game_code}\nstruct Live(u32);\n");
            assert!(
                matches!(classify(base, &added), Edit::Rebuild(_)),
                "{game_code}"
            );
            let parent = format!("{game_code}\nmod live;\n");
            assert!(!declares_test(&parent, "live"), "{game_code}");
        }
    }
}
