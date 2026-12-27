//! Where a game's functions run from, found by following names from what the engine calls.
//!
//! A function runs from one or more of these:
//! - as the game's process starts (`main`);
//! - as the game starts: the function that builds its app, which `App::hot` names, and a layer's
//!   `load`, `restored` and `ticks`, which hands over its ticker;
//! - as a layer's `attach` builds the world;
//! - as the game runs.
//!
//! A patch reaches code only as the game runs, through a layer's and a ticker's methods. The engine
//! calls those methods through subsecond's `HotFn`. So `gg run` handles an edit by what reaches the code:
//! - code the game's start reaches: it restarts the game in place;
//! - code only `main` reaches: it rebuilds;
//! - code a saved callback may call or whose hidden layout may change: it restarts in place;
//! - code only `attach` reaches: it tells of the edit.
//!
//! Calls are followed by name, because rustc's resolution isn't at hand:
//! - `step` names a free function, through a `use`'s rename too;
//! - `Game::new`, and `Self::new` in `Game`'s impls, name the method;
//! - `ship::sail` names any free `sail`, and `x.fire()` every method `fire`;
//! - a known macro's arguments are read as expressions where possible. Other macros may keep
//!   any function their tokens name, even when a name looks like a direct call.
//!
//! A name can match too much. A possible call at runtime mustn't hide one at startup.
//! A function taken as a value can outlive a patch, as can a trait object's method table.
//! Neither goes through `HotFn`, so a change to code they call needs new layers too.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use syn::punctuated::Punctuated;
use syn::visit_mut::{self, VisitMut};
use syn::{
    Attribute, Expr, ExprCall, ExprMethodCall, ExprPath, Ident, ImplItemConst, ImplItemFn, Item,
    ItemConst, ItemFn, ItemImpl, ItemMacro, ItemTrait, ItemType, ItemUse, Macro, MetaList,
    Signature, Token, TraitItemConst, TraitItemFn, Type,
};

use crate::classify::{self, Binding};

/// Runs as the game starts: the function that builds the app, which `App::hot` names, and a
/// layer's `load`, `restored` and `ticks`. A restart in place runs these again.
const STARTUP: u8 = 1;
/// Runs as a layer's `attach` or `try_attach` builds the world. Only a start afresh builds it.
const ATTACH: u8 = 2;
/// Runs as the game runs. A patch reaches this code.
const RUNTIME: u8 = 4;
/// Runs as the game's process starts: `main`. Only a new process runs it.
const MAIN: u8 = 8;
/// A function pointer or a trait object's method table may keep the old code.
const INDIRECT: u8 = 16;
/// A closure, a future or an opaque return type may keep the old layout.
const HIDDEN: u8 = 32;

/// A function, by its module and name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Code {
    pub(crate) module: PathBuf,
    /// The name a path in its module uses: `step`, `Game::new`, `<Game as Layer>::attach`.
    /// Functions of one name in a module are one, for example two declared in bodies.
    pub(crate) name: String,
}

/// What a function holds, as a hash, and what reaches it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Print {
    /// A hash of:
    /// - its text, except doc comments;
    /// - the values of the constants it names, at any depth;
    /// - what its module's `use`s bring in under the names it holds, and any possible trait
    ///   imports for method calls.
    hash: u64,
    /// What reaches it, including [`INDIRECT`] and [`HIDDEN`] for code a patch can't safely replace.
    from: u8,
}

/// The game's functions' prints, as [`prints`] finds them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Prints(BTreeMap<Code, Print>);

impl Prints {
    /// The first function startup reaches whose print differs from `built`'s.
    ///
    /// Such a function is one an edit changed, and a patch would come too late for it. With it
    /// comes whether only `main` reaches it. A restart in place doesn't run `main` again, so
    /// functions only `main` reaches come first.
    pub(crate) fn started<'a>(&'a self, built: &'a Prints) -> Option<(&'a Code, bool)> {
        let main = |code: &&Code| self.0[*code].from & STARTUP == 0;
        let mut started = self.differ(STARTUP | MAIN, built);
        let first = started.next()?;
        if main(&first) {
            return Some((first, true));
        }
        Some(
            started
                .find(main)
                .map_or((first, false), |code| (code, true)),
        )
    }

    /// Edits to a callback or a hidden type need fresh layers even when a normal call reaches them.
    ///
    /// Check both trees. Removing a closure or replacing a callback can leave the old value live.
    pub(crate) fn retained<'a>(&'a self, built: &'a Prints) -> Option<(&'a Code, &'static str)> {
        for (now, old) in [(self, built), (built, self)] {
            for (code, print) in &now.0 {
                let flags = print.from & (INDIRECT | HIDDEN);
                if flags == 0
                    || old
                        .0
                        .get(code)
                        .is_some_and(|was| was.hash == print.hash && was.from & flags == flags)
                {
                    continue;
                }
                let why = if flags & HIDDEN != 0 {
                    "a closure, future or opaque return type may change layout"
                } else {
                    "a function pointer or trait object may keep calling the old code"
                };
                return Some((code, why));
            }
        }
        None
    }

    /// The functions only `attach` reaches, or only `attach` and startup, whose prints differ both
    /// from `world`'s and from `told`'s.
    ///
    /// `world` holds the prints of the build that built the world. The functions returned then
    /// join `told`.
    pub(crate) fn attached(&self, world: &Prints, told: &mut BTreeMap<Code, u64>) -> Vec<Code> {
        let new: Vec<Code> = (self.differ(ATTACH, world))
            .filter(|code| self.0[*code].from & RUNTIME == 0)
            .filter(|code| told.get(*code) != Some(&self.0[*code].hash))
            .cloned()
            .collect();
        for code in &new {
            told.insert(code.clone(), self.0[code].hash);
        }
        new
    }

    /// The layer and ticker types `built` has none of: types an edit added, renamed or moved. Each
    /// is given by its module and by its name as an impl of `Layer` or `Ticker` names it.
    ///
    /// The engine calls a ticker's methods through `HotFn` as it calls a layer's, so a new ticker
    /// type's methods are the restart's code alike.
    pub(crate) fn new_layers(&self, built: &Prints) -> Vec<(PathBuf, String)> {
        let layers = |prints: &Prints| -> BTreeSet<(PathBuf, String)> {
            let layers = prints.0.keys().filter_map(|code| {
                let name = code.name.strip_prefix('<')?;
                let (ty, _) = (name.split_once(" as Layer>::"))
                    .or_else(|| name.split_once(" as Ticker>::"))?;
                Some((code.module.clone(), ty.to_owned()))
            });
            layers.collect()
        };
        let built = layers(built);
        layers(self)
            .into_iter()
            .filter(|layer| !built.contains(layer))
            .collect()
    }

    /// The functions that `from` reaches whose prints differ from `other`'s.
    fn differ<'a>(&'a self, from: u8, other: &'a Prints) -> impl Iterator<Item = &'a Code> {
        self.0.iter().filter_map(move |(code, print)| {
            let differs = print.from & from != 0
                && other.0.get(code).map(|other| other.hash) != Some(print.hash);
            differs.then_some(code)
        })
    }
}

/// The prints of the functions of a game's `modules`.
///
/// Each module is its path and text. The modules are those of its binary, except its test code.
/// Returns `None` if a text doesn't parse, because it could hide a call.
pub(crate) fn prints(modules: &[(&Path, &str)]) -> Option<Prints> {
    let read: Option<Vec<Arc<Module>>> = (modules.iter())
        .map(|&(path, text)| read(path, text))
        .collect();
    Some(prints_of(&read?))
}

/// The modules as last read, each by its path.
///
/// `gg run` looks at the modules at each save, and reads again only those whose text changed.
/// Reading the showcase's five modules took 29 of a look's 53 ms in a debug build on an M3 Pro.
static READ: Mutex<BTreeMap<PathBuf, Kept>> = Mutex::new(BTreeMap::new());

/// A module as read: its text, and what it holds. What it holds is `None` if it doesn't parse.
struct Kept {
    text: String,
    module: Option<Arc<Module>>,
}

/// Module `path`, of text `text`, as read last if its text is the same, else read now.
fn read(path: &Path, text: &str) -> Option<Arc<Module>> {
    let read = || READ.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(kept) = read().get(path)
        && kept.text == text
    {
        return kept.module.clone();
    }
    let module = Collect::read(path, text).map(Arc::new);
    let kept = Kept {
        text: text.to_owned(),
        module: module.clone(),
    };
    read().insert(path.to_owned(), kept);
    module
}

/// What a module holds, as [`Collect`] finds it.
#[derive(Default)]
struct Module {
    defs: Vec<Def>,
    /// The names mentioned outside function bodies, for example in a static. They run as the game
    /// runs.
    elsewhere: Vec<Name>,
    /// Each constant's name, the hash of its value and the words its value holds.
    consts: Vec<(String, u64, Vec<String>)>,
    /// What its `use`s bring in, under each name.
    uses: BTreeMap<String, Vec<String>>,
    /// A method or associated function can use an imported trait without naming it.
    dispatch: u64,
    /// Paths brought in anonymously (`use ... as _`), sorted, which can affect method resolution
    /// in any function of the module.
    anonymous_uses: Vec<String>,
    /// The functions named as the app's own, `.hot(app)`. A restart in place calls them.
    hot: Vec<Name>,
    /// Paths used as values. If one names a function it can be kept across a patch.
    values: Vec<Name>,
    /// Type aliases and renames, with the last names of their targets.
    aliases: Vec<(String, String)>,
}

/// A function as [`Collect`] finds it.
struct Def {
    code: Code,
    callee: Callee,
    /// What reaches it, regardless of what names it: its role if the engine calls it, or
    /// [`RUNTIME`] if code may call it unnamed.
    from: u8,
    /// A hash of its text.
    hash: u64,
    /// The names its body mentions.
    names: Vec<Name>,
    /// The words it holds, its macros' and literals' included. These may name a constant or a
    /// `use`.
    words: BTreeSet<String>,
}

/// How calls name a function.
enum Callee {
    Free(String),
    /// A game's `macro_rules!` definition.
    Macro(String),
    /// A method, with its type's last name if gg can tell it.
    Method(Option<String>, String),
    /// An inline closure passed to `App::hot`.
    Closure,
}

/// A mention of a name that may be a function's.
#[derive(Clone)]
enum Name {
    /// `step`: a free function.
    Free(String),
    /// `step!`: a macro, in its own namespace.
    Macro(String),
    /// `Game::new`, `ship::sail`: a method of the type, or a free function in a module.
    Path(String, String),
    /// `x.fire()`, `<T as Fire>::fire`: any method.
    Method(String),
    /// A word of a macro's or an attribute's tokens: any function.
    Word(String),
}

/// Collects what the module it visits holds.
#[derive(Default)]
struct Collect {
    read: Module,
    /// The module being visited.
    module: PathBuf,
    /// The functions being visited, innermost last, by index in `defs`.
    open: Vec<usize>,
    /// The impl being visited: its type's last name, if gg can tell it, and its trait's.
    imp: Option<(Option<String>, Option<String>)>,
    /// The trait being visited.
    trait_name: Option<String>,
}

impl Collect {
    /// What module `path`, of text `text`, holds, except its test code. `None` if it doesn't
    /// parse.
    fn read(path: &Path, text: &str) -> Option<Module> {
        let mut file = syn::parse_file(text).ok()?;
        classify::untested(&mut file);
        Undoc.visit_file_mut(&mut file);
        let mut bindings = Uses(Vec::new());
        bindings.visit_file_mut(&mut file);
        let mut collect = Self {
            module: path.to_owned(),
            ..Self::default()
        };
        for binding in bindings.0 {
            let Some(name) = binding.name else {
                continue;
            };
            if name == "_" {
                collect.read.anonymous_uses.push(binding.path);
                continue;
            }
            let last = binding.path.rsplit("::").next().unwrap_or_default();
            if last != name && last != "self" {
                collect.read.aliases.push((name.clone(), last.to_owned()));
            }
            collect
                .read
                .uses
                .entry(name)
                .or_default()
                .push(binding.path);
        }
        collect.read.anonymous_uses.sort();
        for paths in collect.read.uses.values_mut() {
            paths.sort();
        }
        collect.read.dispatch = hash_of(&collect.read.uses);
        collect.visit_file_mut(&mut file);
        Some(collect.read)
    }

    /// Visits a function's body with `visit`, collecting what it names, then records the hash
    /// `visit` returns.
    fn def(
        &mut self,
        name: String,
        callee: Callee,
        from: u8,
        visit: impl FnOnce(&mut Self) -> u64,
    ) {
        let at = self.read.defs.len();
        self.read.defs.push(Def {
            code: Code {
                module: self.module.clone(),
                name,
            },
            callee,
            from,
            hash: 0,
            names: Vec::new(),
            words: BTreeSet::new(),
        });
        self.open.push(at);
        let hash = visit(self);
        self.open.pop();
        self.read.defs[at].hash = hash;
    }

    fn name(&mut self, name: Name) {
        match self.open.last() {
            Some(&def) => self.read.defs[def].names.push(name),
            None => self.read.elsewhere.push(name),
        }
    }

    fn value(&mut self, name: Name) {
        self.read.values.push(name.clone());
        self.name(name);
    }

    /// A direct call doesn't take the function as a value. Neither does `App::hot` for our
    /// purposes, since the engine looks that pointer up through `HotFn`.
    fn direct(&mut self, path: &mut ExprPath) {
        if let Some(name) = self.path_name(path) {
            self.name(name);
        }
        visit_mut::visit_expr_path_mut(self, path);
    }

    fn hidden(&mut self) {
        if let Some(&at) = self.open.last() {
            self.read.defs[at].from |= HIDDEN;
        }
    }

    /// An import can bring a game's macro into scope under a familiar name.
    fn shadowed(&self, mac: &Macro) -> bool {
        let Some(root) = mac.path.segments.first() else {
            return true;
        };
        let name = root.ident.to_string();
        self.read.uses.get(&name).into_iter().flatten().any(|path| {
            let path = path.trim_start_matches("::");
            !path
                .split_once("::")
                .is_some_and(|(root, item)| classify::known_root(root) && item == name)
        })
    }

    fn words(&mut self, words: impl IntoIterator<Item = String>) {
        if let Some(&def) = self.open.last() {
            self.read.defs[def].words.extend(words);
        }
    }

    fn constant(&mut self, name: &Ident, value: &mut Expr) {
        let hash = hash_of(&*value);
        let words = classify::words(value);
        self.read.consts.push((name.to_string(), hash, words));
    }

    fn path_name(&self, expr: &ExprPath) -> Option<Name> {
        let segments = expr.path.segments.iter();
        let path: Vec<String> = segments.map(|segment| segment.ident.to_string()).collect();
        match (&expr.qself, path.as_slice()) {
            (Some(_), [.., last]) => Some(Name::Method(last.clone())),
            (None, [one]) => Some(Name::Free(one.clone())),
            (None, [.., of, last]) => {
                let of = match (of.as_str(), &self.imp) {
                    ("Self", Some((Some(own), _))) => own.clone(),
                    _ => of.clone(),
                };
                Some(Name::Path(of, last.clone()))
            }
            _ => None,
        }
    }
}

/// The prints of `modules`' functions, from what reaches each.
fn prints_of(modules: &[Arc<Module>]) -> Prints {
    let defs: Vec<(&Module, &Def)> = (modules.iter())
        .flat_map(|module| module.defs.iter().map(move |def| (&**module, def)))
        .collect();
    let from = reach(modules, &defs);
    let constants: Vec<&(String, u64, Vec<String>)> =
        modules.iter().flat_map(|module| &module.consts).collect();
    let mut consts: HashMap<&str, Vec<usize>> = HashMap::new();
    for (at, (name, ..)) in constants.iter().enumerate() {
        consts.entry(name).or_default().push(at);
    }
    let mut prints: BTreeMap<Code, Print> = BTreeMap::new();
    for (&(module, def), from) in defs.iter().zip(from) {
        let mut hasher = DefaultHasher::new();
        def.hash.hash(&mut hasher);
        // The constants it names, and those their values name, at any depth.
        let mut named = BTreeSet::new();
        let mut words: Vec<&str> = def.words.iter().map(String::as_str).collect();
        while let Some(word) = words.pop() {
            for &at in consts.get(word).into_iter().flatten() {
                if named.insert(at) {
                    words.extend(constants[at].2.iter().map(String::as_str));
                }
            }
        }
        for at in named {
            (&constants[at].0, constants[at].1).hash(&mut hasher);
        }
        if def
            .names
            .iter()
            .any(|name| matches!(name, Name::Method(_) | Name::Path(..)))
        {
            module.dispatch.hash(&mut hasher);
        } else {
            for word in &def.words {
                if let Some(paths) = module.uses.get(word) {
                    (word, paths).hash(&mut hasher);
                }
            }
        }
        if !module.anonymous_uses.is_empty() {
            ("_", &module.anonymous_uses).hash(&mut hasher);
        }
        let print = Print {
            hash: hasher.finish(),
            from,
        };
        prints
            .entry(def.code.clone())
            .and_modify(|was| {
                was.hash = hash_of(&(was.hash, print.hash));
                was.from |= print.from;
            })
            .or_insert(print);
    }
    Prints(prints)
}

/// Either a call or its impl can use an alias, through renames in other modules too.
/// Give all the names linked by aliases one name to look up.
fn aliases(modules: &[Arc<Module>]) -> HashMap<&str, &str> {
    let mut links: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (alias, ty) in modules.iter().flat_map(|module| &module.aliases) {
        links.entry(alias).or_default().push(ty);
        links.entry(ty).or_default().push(alias);
    }
    let mut aliases = HashMap::new();
    for &name in links.keys() {
        if aliases.contains_key(name) {
            continue;
        }
        let mut todo = vec![name];
        while let Some(alias) = todo.pop() {
            if aliases.insert(alias, name).is_none() {
                todo.extend(&links[alias]);
            }
        }
    }
    aliases
}

fn resolve<'a>(aliases: &HashMap<&str, &'a str>, name: &'a str) -> &'a str {
    aliases.get(name).copied().unwrap_or(name)
}

/// What reaches each of `defs`, the functions of `modules`.
fn reach(modules: &[Arc<Module>], defs: &[(&Module, &Def)]) -> Vec<u8> {
    let aliases = aliases(modules);
    let mut free: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut macros: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut methods: HashMap<&str, Vec<(Option<&str>, usize)>> = HashMap::new();
    for (at, (_, def)) in defs.iter().enumerate() {
        match &def.callee {
            Callee::Free(name) => {
                free.entry(resolve(&aliases, name)).or_default().push(at);
            }
            Callee::Macro(name) => {
                macros.entry(resolve(&aliases, name)).or_default().push(at);
            }
            Callee::Method(of, name) => {
                let ty = of.as_deref().map(|ty| resolve(&aliases, ty));
                methods.entry(name).or_default().push((ty, at));
            }
            Callee::Closure => {}
        }
    }
    let frees = |name: &str| {
        free.get(resolve(&aliases, name))
            .into_iter()
            .flatten()
            .copied()
    };
    let methods = |name: &str| methods.get(name).into_iter().flatten().copied();
    let macros = |name: &str| {
        macros
            .get(resolve(&aliases, name))
            .into_iter()
            .flatten()
            .copied()
    };
    let named = |name: &Name, into: &mut Vec<usize>| match name {
        Name::Free(name) => into.extend(frees(name)),
        Name::Macro(name) => into.extend(macros(name)),
        Name::Path(ty, name) => {
            into.extend(frees(name));
            let ty = resolve(&aliases, ty);
            let of = methods(name).filter(|(of, _)| of.is_none_or(|of| of == ty));
            into.extend(of.map(|(_, at)| at));
        }
        Name::Method(name) => into.extend(methods(name).map(|(_, at)| at)),
        Name::Word(name) => {
            into.extend(frees(name));
            into.extend(macros(name));
            into.extend(methods(name).map(|(_, at)| at));
        }
    };
    let mut from: Vec<u8> = defs.iter().map(|(_, def)| def.from).collect();
    let calls: Vec<Vec<usize>> = (defs.iter())
        .zip(&mut from)
        .map(|((_, def), flags)| {
            let mut calls = Vec::new();
            for name in &def.names {
                named(name, &mut calls);
            }
            calls.sort_unstable();
            calls.dedup();
            // A local definition can shadow even a known name such as `debug!`.
            if calls
                .iter()
                .any(|&at| matches!(defs[at].1.callee, Callee::Macro(_)))
            {
                *flags |= HIDDEN;
            }
            calls
        })
        .collect();
    let mut found = Vec::new();
    for module in modules {
        for (names, flag) in [
            (&module.hot, STARTUP),
            (&module.elsewhere, RUNTIME),
            (&module.values, INDIRECT),
        ] {
            for name in names {
                named(name, &mut found);
            }
            for at in found.drain(..) {
                from[at] |= flag;
            }
        }
    }
    spread(&calls, &mut from);
    // A trait object, a function pointer or the engine may call what nothing reaches.
    for from in &mut from {
        if *from & (MAIN | STARTUP | ATTACH | RUNTIME) == 0 {
            *from |= RUNTIME;
        }
    }
    spread(&calls, &mut from);
    from
}

/// Spreads what reaches each function to those it names, `calls` by index, until nothing changes.
fn spread(calls: &[Vec<usize>], from: &mut [u8]) {
    loop {
        let mut changed = false;
        for (caller, callees) in calls.iter().enumerate() {
            let reach = from[caller];
            for &callee in callees {
                if from[callee] | reach != from[callee] {
                    from[callee] |= reach;
                    changed = true;
                }
            }
        }
        if !changed {
            return;
        }
    }
}

impl VisitMut for Collect {
    fn visit_item_mut(&mut self, item: &mut Item) {
        let first = self.read.defs.len();
        visit_mut::visit_item_mut(self, item);
        // An attribute on an impl, trait or inline module can rewrite the functions in it.
        let attrs = match item {
            Item::Impl(i) => &i.attrs,
            Item::Trait(i) => &i.attrs,
            Item::Mod(i) => &i.attrs,
            _ => return,
        };
        if !classify::plain(attrs) {
            for def in &mut self.read.defs[first..] {
                def.from |= HIDDEN;
            }
        }
    }

    fn visit_attributes_mut(&mut self, attrs: &mut Vec<Attribute>) {
        if !classify::plain(attrs) {
            self.hidden();
        }
        for attr in attrs {
            self.visit_attribute_mut(attr);
        }
    }

    fn visit_item_fn_mut(&mut self, item: &mut ItemFn) {
        let name = item.sig.ident.to_string();
        let from = match () {
            _ if name == "main" => MAIN,
            _ if unnamed(&item.attrs, &item.sig) => RUNTIME,
            _ => 0,
        };
        let callee = Callee::Free(name.clone());
        self.def(name, callee, from, |collect| {
            visit_mut::visit_item_fn_mut(collect, item);
            hash_of(&*item)
        });
    }

    fn visit_item_impl_mut(&mut self, item: &mut ItemImpl) {
        let of = type_name(&item.self_ty);
        let trait_name = classify::trait_name(item).map(ToString::to_string);
        let outer = self.imp.replace((of, trait_name));
        visit_mut::visit_item_impl_mut(self, item);
        self.imp = outer;
    }

    fn visit_impl_item_fn_mut(&mut self, item: &mut ImplItemFn) {
        let (of, trait_name) = self.imp.clone().unwrap_or_default();
        let method = item.sig.ident.to_string();
        let shown = of.as_deref().unwrap_or("_");
        let (name, from) = match trait_name.as_deref() {
            None => {
                let from = if unnamed(&item.attrs, &item.sig) {
                    RUNTIME
                } else {
                    0
                };
                (format!("{shown}::{method}"), from)
            }
            Some(trait_name) => {
                let from = match (trait_name, method.as_str()) {
                    ("Layer", "load" | "restored" | "ticks") => STARTUP,
                    ("Layer", "attach" | "try_attach") => ATTACH,
                    ("Layer" | "Ticker", _) => RUNTIME,
                    _ => RUNTIME | INDIRECT,
                };
                (format!("<{shown} as {trait_name}>::{method}"), from)
            }
        };
        self.def(name, Callee::Method(of, method), from, |collect| {
            visit_mut::visit_impl_item_fn_mut(collect, item);
            hash_of(&*item)
        });
    }

    fn visit_item_trait_mut(&mut self, item: &mut ItemTrait) {
        let outer = self.trait_name.replace(item.ident.to_string());
        visit_mut::visit_item_trait_mut(self, item);
        self.trait_name = outer;
    }

    fn visit_trait_item_fn_mut(&mut self, item: &mut TraitItemFn) {
        if item.default.is_none() {
            return visit_mut::visit_trait_item_fn_mut(self, item);
        }
        let trait_name = self.trait_name.clone().unwrap_or_default();
        let method = item.sig.ident.to_string();
        let name = format!("{trait_name}::{method}");
        self.def(
            name,
            Callee::Method(None, method),
            RUNTIME | INDIRECT,
            |collect| {
                visit_mut::visit_trait_item_fn_mut(collect, item);
                hash_of(&*item)
            },
        );
    }

    fn visit_item_const_mut(&mut self, item: &mut ItemConst) {
        self.constant(&item.ident, &mut item.expr);
        visit_mut::visit_item_const_mut(self, item);
    }

    fn visit_impl_item_const_mut(&mut self, item: &mut ImplItemConst) {
        self.constant(&item.ident, &mut item.expr);
        visit_mut::visit_impl_item_const_mut(self, item);
    }

    fn visit_trait_item_const_mut(&mut self, item: &mut TraitItemConst) {
        if let Some((_, value)) = &mut item.default {
            self.constant(&item.ident, value);
        }
        visit_mut::visit_trait_item_const_mut(self, item);
    }

    fn visit_item_type_mut(&mut self, item: &mut ItemType) {
        if let Some(ty) = type_name(&item.ty) {
            self.read.aliases.push((item.ident.to_string(), ty));
        }
        visit_mut::visit_item_type_mut(self, item);
    }

    fn visit_signature_mut(&mut self, sig: &mut Signature) {
        struct Opaque(bool);
        impl VisitMut for Opaque {
            fn visit_type_impl_trait_mut(&mut self, _: &mut syn::TypeImplTrait) {
                self.0 = true;
            }
        }
        let mut opaque = Opaque(false);
        opaque.visit_return_type_mut(&mut sig.output);
        if sig.asyncness.is_some() || opaque.0 {
            self.hidden();
        }
        visit_mut::visit_signature_mut(self, sig);
    }

    fn visit_expr_mut(&mut self, expr: &mut Expr) {
        if matches!(expr, Expr::Closure(_) | Expr::Async(_)) {
            self.hidden();
        }
        visit_mut::visit_expr_mut(self, expr);
    }

    fn visit_expr_call_mut(&mut self, call: &mut ExprCall) {
        if let Expr::Path(path) = peel_expr(&mut call.func) {
            self.visit_attributes_mut(&mut call.attrs);
            self.direct(path);
            for arg in &mut call.args {
                self.visit_expr_mut(arg);
            }
        } else {
            visit_mut::visit_expr_call_mut(self, call);
        }
    }

    fn visit_expr_path_mut(&mut self, expr: &mut ExprPath) {
        if let Some(name) = self.path_name(expr) {
            self.value(name);
        }
        visit_mut::visit_expr_path_mut(self, expr);
    }

    fn visit_expr_method_call_mut(&mut self, call: &mut ExprMethodCall) {
        self.name(Name::Method(call.method.to_string()));
        if call.method == "hot" && call.args.len() == 1 {
            for attr in &mut call.attrs {
                self.visit_attribute_mut(attr);
            }
            self.visit_expr_mut(&mut call.receiver);
            if let Some(turbofish) = &mut call.turbofish {
                self.visit_angle_bracketed_generic_arguments_mut(turbofish);
            }
            self.visit_ident_mut(&mut call.method);
            let arg = peel_expr(call.args.first_mut().expect("one argument"));
            match arg {
                Expr::Path(app) => {
                    self.read.hot.extend(self.path_name(app));
                    self.direct(app);
                }
                Expr::Closure(closure) => {
                    let enclosing =
                        (self.open.last()).map_or("_", |&at| self.read.defs[at].code.name.as_str());
                    let name = format!("{enclosing}::{{closure}}");
                    self.def(name, Callee::Closure, STARTUP, |collect| {
                        visit_mut::visit_expr_closure_mut(collect, closure);
                        hash_of(&*closure)
                    });
                    // Scrub the body so an edit inside the `.hot(|| ...)` closure changes only the
                    // closure's `STARTUP` print, not its enclosing `main`'s `MAIN` print.
                    *closure.body = Expr::Tuple(syn::ExprTuple {
                        attrs: Vec::new(),
                        paren_token: Default::default(),
                        elems: Punctuated::new(),
                    });
                }
                other => self.visit_expr_mut(other),
            }
            return;
        }
        visit_mut::visit_expr_method_call_mut(self, call);
    }

    fn visit_item_macro_mut(&mut self, item: &mut ItemMacro) {
        if let Some(name) = &item.ident
            && item.mac.path.is_ident("macro_rules")
        {
            let callee = Callee::Macro(name.to_string());
            self.def(format!("{name}!"), callee, HIDDEN, |collect| {
                visit_mut::visit_item_macro_mut(collect, item);
                hash_of(&*item)
            });
        } else {
            visit_mut::visit_item_macro_mut(self, item);
        }
    }

    fn visit_macro_mut(&mut self, mac: &mut Macro) {
        self.visit_path_mut(&mut mac.path);
        if let Some(name) = mac.path.segments.last() {
            self.name(Name::Macro(name.ident.to_string()));
        }
        let words = classify::tokens(&mac.tokens);
        let opaque = classify::may_declare(mac) || self.shadowed(mac);
        let args = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated);
        // A statement macro can make a closure that captures a local declared outside it.
        // Even a familiar macro can take a closure outside an expression list, as in vec![f; n].
        if opaque
            || (args.is_err()
                && (words.iter().any(|word| word == "async")
                    || mac.tokens.to_string().matches('|').count() >= 2))
        {
            self.hidden();
        }
        if opaque || args.is_err() || self.open.is_empty() {
            for word in &words {
                self.value(Name::Word(word.clone()));
            }
        }
        if let Ok(args) = args {
            for mut expr in args {
                self.visit_expr_mut(&mut expr);
            }
        }
        self.words(words);
    }

    fn visit_meta_list_mut(&mut self, list: &mut MetaList) {
        visit_mut::visit_meta_list_mut(self, list);
        let words = classify::tokens(&list.tokens);
        for word in &words {
            self.value(Name::Word(word.clone()));
        }
        self.words(words);
    }

    fn visit_ident_mut(&mut self, ident: &mut Ident) {
        self.words([ident.to_string()]);
    }
}

/// Peels parentheses and syntax groups around `expr`.
fn peel_expr(mut expr: &mut Expr) -> &mut Expr {
    loop {
        match expr {
            Expr::Paren(paren) => expr = &mut paren.expr,
            Expr::Group(group) => expr = &mut group.expr,
            _ => return expr,
        }
    }
}

/// Whether code outside the game may call the function by its symbol, or a macro's attribute may
/// add callers.
///
/// This holds for a function of another ABI, or one given an attribute that does more than
/// document, configure, hint or lint.
fn unnamed(attrs: &[Attribute], sig: &Signature) -> bool {
    sig.abi.is_some() || !classify::plain(attrs)
}

/// The last name of `ty`, through references and parentheses, if it's a path.
fn type_name(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(path) => (path.path.segments.last()).map(|last| last.ident.to_string()),
        Type::Reference(reference) => type_name(&reference.elem),
        Type::Paren(paren) => type_name(&paren.elem),
        Type::Group(group) => type_name(&group.elem),
        _ => None,
    }
}

/// Takes doc comments (`#[doc]` attributes) out of a tree.
struct Undoc;

impl VisitMut for Undoc {
    fn visit_attributes_mut(&mut self, attrs: &mut Vec<Attribute>) {
        attrs.retain(|attr| !attr.path().is_ident("doc"));
    }
}

/// Collects what a tree's `use`s bring in.
struct Uses(Vec<Binding>);

impl VisitMut for Uses {
    fn visit_item_use_mut(&mut self, item: &mut ItemUse) {
        classify::bindings(item, &mut self.0);
    }
}

fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game's main module. It holds `main` reaching `Game::new` through `app`, a layer and its
    /// ticker, functions only `attach`, `ticks` or the running game reaches, one both `attach` and
    /// the running game reach, and one nothing names.
    const GAME: &str = r#"
mod ship;

use ship::sail as go;
use ship::Lanes;

const SPEED: f32 = 2.0;
const NAME: &str = "Ships";

fn main() {
    ship::chart();
    wave();
    run(app());
}

fn app() -> App {
    let later = paint;
    println!("{}", greet());
    App::new(NAME).hot(app).layer(Game::new()).on_frame(later).on_end(spawned)
}

struct Game;

impl Game {
    /// A new game.
    fn new() -> Self {
        let walk = format!("walks at {SPEED}");
        describe(walk, Lanes::count());
        Self::bind();
        Game
    }

    fn bind() {}

    fn fire(&mut self) {
        go();
    }
}

impl Layer for Game {
    fn load(&mut self, cx: &mut Context) {
        cx.add_texture(NAME);
    }

    fn attach(&mut self, cx: &mut Context) {
        walls(cx);
        both();
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(rigged()))
    }
}

struct Sail;

impl Ticker for Sail {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        self.fire();
        steer(SPEED);
        both();
        println!("{}", helper());
        waves!(wave => 3);
    }
}

fn rigged() -> Sail {
    Sail
}

impl Default for Game {
    fn default() -> Self {
        Self::bind();
        Self
    }
}

static WAVE: fn() = spawned;

fn walls(cx: &mut Context) {
    cx.spawn(Wall);
}

fn both() {}

fn steer(by: f32) {}

fn helper() -> u32 {
    1
}

fn wave() {}

fn spawned() {}

fn paint() {}

fn greet() -> &'static str {
    "hello"
}

fn unnamed() {}

fn describe(text: String, lanes: u32) {}
"#;

    const SHIP: &str = "pub fn sail() {}\n\npub fn chart() {}\n";

    /// The prints of `game` beside `SHIP`.
    fn game(game: &str) -> Prints {
        let modules = [
            (Path::new("src/main.rs"), game),
            (Path::new("src/ship.rs"), SHIP),
        ];
        prints(&modules).expect("prints")
    }

    /// A module is read again only when its text changes. Each read gives what reading it afresh
    /// gives.
    #[test]
    fn a_module_is_read_again_only_as_its_text_changes() {
        // A path only this test uses, because the modules read are shared across tests.
        let path = Path::new("src/read_again.rs");
        let afresh = |text: &str| prints_of(&[Arc::new(Collect::read(path, text).expect("read"))]);
        let kept = || (READ.lock().expect("read")[path].module.clone()).expect("parsed");
        let (calling, not) = ("fn a() { b(); }\nfn b() {}\n", "fn a() {}\nfn b() {}\n");
        assert_eq!(prints(&[(path, calling)]), Some(afresh(calling)));
        let first = kept();
        assert_eq!(prints(&[(path, calling)]), Some(afresh(calling)));
        assert!(Arc::ptr_eq(&first, &kept()), "the same text, kept");
        assert_eq!(prints(&[(path, not)]), Some(afresh(not)));
        assert_ne!(afresh(calling), afresh(not), "b's reach differs");
        assert_eq!(prints(&[(path, "fn {")]), None);
        assert_eq!(prints(&[(path, calling)]), Some(afresh(calling)));
    }

    /// `GAME` with `from` replaced by `to`. `GAME` has `from` once.
    fn edited(from: &str, to: &str) -> Prints {
        assert_eq!(GAME.matches(from).count(), 1, "{from}");
        game(&GAME.replace(from, to))
    }

    fn code(module: &str, name: &str) -> Code {
        Code {
            module: PathBuf::from(module),
            name: name.to_owned(),
        }
    }

    #[test]
    fn functions_are_reached_by_name_from_what_the_engine_calls() {
        let prints = game(GAME);
        let from = |module: &str, name: &str| prints.0[&code(module, name)].from;
        for (name, reached) in [
            // `main`, and what it names at any depth: by path, by `Self::`, as a value and in a
            // macro read as expressions. The app's function that `hot` names, and what it names; a
            // restart in place runs them again. `load`.
            ("main", MAIN),
            ("app", MAIN | STARTUP),
            ("Game::new", MAIN | STARTUP),
            ("describe", MAIN | STARTUP),
            ("paint", MAIN | STARTUP | INDIRECT),
            ("greet", MAIN | STARTUP),
            ("<Game as Layer>::load", STARTUP),
            // `ticks`, which hands over the ticker, and what it names.
            ("<Game as Layer>::ticks", STARTUP),
            ("rigged", STARTUP),
            // `attach`, and what it names.
            ("<Game as Layer>::attach", ATTACH),
            ("walls", ATTACH),
            ("both", ATTACH | RUNTIME | HIDDEN),
            // The statement macro in tick can capture a value returned by any of its callees.
            ("<Sail as Ticker>::tick", RUNTIME | HIDDEN),
            ("Game::fire", RUNTIME | HIDDEN),
            ("steer", RUNTIME | HIDDEN),
            ("helper", RUNTIME | HIDDEN),
            ("wave", MAIN | RUNTIME | INDIRECT | HIDDEN),
            // Another trait's method, which may be called unnamed, and what it names. A static's
            // value. What nothing names.
            ("<Game as Default>::default", RUNTIME | INDIRECT),
            ("Game::bind", MAIN | STARTUP | RUNTIME | INDIRECT),
            ("spawned", MAIN | STARTUP | RUNTIME | INDIRECT),
            ("unnamed", RUNTIME),
        ] {
            assert_eq!(from("src/main.rs", name), reached, "{name}");
        }
        // Another module's functions, named by its module's path and through a `use`'s rename.
        assert_eq!(from("src/ship.rs", "chart"), MAIN);
        assert_eq!(from("src/ship.rs", "sail"), RUNTIME | HIDDEN);
        // Without `hot`, only a new process builds the app.
        let cold = game(&GAME.replace(".hot(app)", ""));
        assert_eq!(cold.0[&code("src/main.rs", "Game::new")].from, MAIN);
        // An app gg-engine's `game!` begins is built the same.
        let made = game(&GAME.replace("App::new(NAME)", "gg_engine::game!(NAME)"));
        let new = made.0[&code("src/main.rs", "Game::new")].from;
        assert_eq!(new, MAIN | STARTUP | HIDDEN);
    }

    #[test]
    fn an_edit_to_code_startup_reaches_is_found() {
        let built = game(GAME);
        let started = |prints: Prints| {
            let started = prints.started(&built);
            started.map(|(code, main)| (code.name.clone(), main))
        };
        for (from, to, name) in [
            // Its body, a constant it names in a format string.
            ("walks at", "runs at", "Game::new"),
            ("SPEED: f32 = 2.0", "SPEED: f32 = 2.5", "Game::new"),
            (
                "fn describe(text: String, lanes: u32) {}",
                "fn describe() {}",
                "describe",
            ),
            ("fn paint() {}", "fn paint() {\n    dab();\n}", "paint"),
            // A call from a trait impl doesn't rule out the call at startup.
            ("fn bind() {}", "fn bind() { tie(); }", "Game::bind"),
            // What only `ticks` reaches: a restart in place hands over a new ticker.
            ("    Sail\n}", "    Sail::default()\n}", "rigged"),
        ] {
            let found = Some((name.to_owned(), false));
            assert_eq!(started(edited(from, to)), found, "{from}");
        }
        // What only `main` reaches comes first. A restart in place doesn't run it again.
        let main = Some(("main".to_owned(), true));
        // The import changes Game::new, and could change dispatch in main's ship::chart too.
        let changed = edited("use ship::Lanes;", "use road::Lanes;");
        assert!(
            changed
                .differ(STARTUP, &built)
                .any(|code| code.name == "Game::new")
        );
        assert_eq!(started(changed), main);
        assert_eq!(started(edited("    wave();\n", "")), main);
        let both = GAME
            .replace("    wave();\n", "")
            .replace("walks at", "runs at");
        assert_eq!(started(game(&both)), main);
        // Not what only the running game or `attach` reaches, nor a doc comment.
        for (from, to) in [
            ("steer(SPEED);", "steer(SPEED * 2.0);"),
            ("cx.spawn(Wall);", "cx.spawn(Tower);"),
            ("/// A new game.", "/// A game, new."),
        ] {
            assert_eq!(started(edited(from, to)), None, "{from}");
        }
        // Another module's.
        let ship = SHIP.replace("chart() {}", "chart() {\n    plot();\n}");
        let modules = [
            (Path::new("src/main.rs"), GAME),
            (Path::new("src/ship.rs"), ship.as_str()),
        ];
        let prints = prints(&modules).expect("prints");
        let chart = code("src/ship.rs", "chart");
        assert_eq!(prints.started(&built), Some((&chart, true)));
    }

    #[test]
    fn a_runtime_call_by_the_same_name_doesnt_hide_startup_through_an_alias_or_trait() {
        let source = r#"
fn main() { run(app()); }
fn app() -> App { make().hot(app).layer(Alias::default()) }
type Alias = G;
type G = Renamed;
use crate::Game as Renamed;
impl Default for Game { fn default() -> Self { Self::new() } }
impl Game { fn new() -> Self { build(1) } }
impl Ticker for Play { fn tick(&mut self) { self.other.new(); } }
"#;
        let constructor = code("src/main.rs", "Game::new");
        for (source, main) in [
            (source.to_owned(), false),
            (source.replace(".hot(app)", ""), true),
        ] {
            let built = game(&source);
            let changed = game(&source.replace("build(1)", "build(2)"));
            assert_eq!(changed.started(&built), Some((&constructor, main)));
        }
    }

    #[test]
    fn edited_callbacks_and_their_helpers_need_new_layers_but_direct_calls_patch() {
        let source = r#"
use crate::pace as speed;
const RATE: u32 = 1;
fn pace() -> u32 { rate() }
fn rate() -> u32 { RATE }
impl Ticker for Play { fn tick(&mut self) { self.cached.get_or_insert(speed)(); } }
"#;
        let built = game(source);
        for (from, to, name) in [
            ("rate() }", "rate() * 2 }", "pace"),
            ("RATE }", "RATE + 1 }", "rate"),
            ("u32 = 1", "u32 = 2", "rate"),
        ] {
            let changed = game(&source.replace(from, to));
            let (found, why) = changed
                .retained(&built)
                .expect("the old pointer may be live");
            assert_eq!(found.name, name);
            assert!(why.contains("function pointer"));
        }
        let direct = source.replace("self.cached.get_or_insert(speed)()", "(speed)()");
        let calls = game(&direct);
        assert!(calls.retained(&built).is_some(), "the pointer went away");
        assert!(built.retained(&calls).is_some(), "the pointer was taken");
        let changed = game(&direct.replace("RATE }", "RATE + 1 }"));
        assert_eq!(changed.retained(&calls), None);
        assert_eq!(changed.started(&calls), None);
        let method = r#"
trait Speed { fn pace(&self) -> u32 { rate() } }
impl Speed for Game { fn pace(&self) -> u32 { rate() + 2 } }
fn rate() -> u32 { 1 }
impl Ticker for Play { fn tick(&mut self) { self.speed.pace(); } }
"#;
        let built = game(method);
        for (from, to) in [
            ("rate() + 2", "rate() + 3"),
            ("rate() }", "rate() + 1 }"),
            ("{ 1 }", "{ 4 }"),
        ] {
            let changed = game(&method.replace(from, to));
            assert!(changed.retained(&built).is_some(), "{from}");
        }
    }

    #[test]
    fn edits_to_code_only_main_reaches_through_macros_need_a_new_process() {
        let source = r#"
macro_rules! options { () => { setup(1) } }
macro_rules! start { () => { run(options!()) } }
fn main() { start!(); }
fn setup(n: u32) -> u32 { n * 2 }
"#;
        let built = game(source);
        for (from, to) in [("setup(1)", "setup(3)"), ("n * 2", "n + 3")] {
            let changed = game(&source.replace(from, to));
            assert!(matches!(changed.started(&built), Some((_, true))), "{from}");
        }
    }

    #[test]
    fn a_macro_can_keep_what_looks_like_a_direct_call() {
        for site in [
            "fn run() { remember!(pace()); }",
            "fn run() { let _ = custom::debug!(pace()); }",
            "fn run() { tracing::info!(?x, n = remember!(pace())); }",
            "static PACE: fn() = remember!(pace());",
            "use custom::remember as debug; fn run() { debug!(pace()); }",
            "macro_rules! debug { ($f:ident()) => { save($f) } } fn run() { debug!(pace()); }",
        ] {
            let source = format!("{site} fn pace() {{ rate(); }} fn rate() {{ step(1); }}");
            let changed = game(&source.replace("step(1)", "step(2)"));
            let built = game(&source);
            let (found, _) = changed.retained(&built).expect(site);
            assert_eq!(found.name, "rate", "{site}");
        }
        let direct = r#"fn run() { println!("{}", pace()); } fn pace() -> u32 { 1 }"#;
        let changed = game(&direct.replace('1', "2"));
        assert_eq!(changed.retained(&game(direct)), None);
    }

    #[test]
    fn edits_that_can_change_a_hidden_layout_need_new_layers() {
        for source in [
            "fn run() { let size = 1u8; store(move || size); }",
            "async fn run() { let size = 1u8; wait().await; use_size(size); }",
            "fn run() { store(async { let size = 1u8; wait().await; use_size(size); }); }",
            "fn run() -> impl Copy { 1u8 }",
            "fn run() -> Option<impl Copy> { Some(1u8) }",
            "fn run() { let _ = wrap!(1u8); }",
            "fn run() { let size = 1u8; keep!(size); }",
            "fn run() { let size = 1u8; dbg!(keep!(size)); }",
            "fn run() { let size = 1u8; let _ = vec![move || size; 1]; }",
            "#[keep] fn run() { let size = 1u8; }",
            "#[keep] impl Game { fn run() { let size = 1u8; } }",
            "fn run() { let size = get(); store(move || size); } fn get() -> u8 { 1u8 }",
        ] {
            let built = game(source);
            let changed = game(&source.replace("u8", "u64"));
            let (_, why) = changed.retained(&built).expect(source);
            assert!(why.contains("layout"));
        }
        let built = game("fn run() { store(move || 1); }");
        let removed = game("fn run() {}");
        assert!(removed.retained(&built).is_some());
    }

    /// A layer or ticker type added, renamed or moved is new; one edited isn't.
    #[test]
    fn new_layer_types_are_found() {
        let built = game(GAME);
        assert_eq!(built.new_layers(&built), Vec::new());
        let edited = edited("fn bind() {}", "fn bind() {\n        tie();\n    }");
        assert_eq!(edited.new_layers(&built), Vec::new());
        let renamed = game(&GAME.replace("Game", "Match"));
        let at = PathBuf::from("src/main.rs");
        assert_eq!(
            renamed.new_layers(&built),
            [(at.clone(), "Match".to_owned())]
        );
        let sails = game(&GAME.replace("Sail", "Sloop"));
        assert_eq!(sails.new_layers(&built), [(at, "Sloop".to_owned())]);
    }

    #[test]
    fn code_only_attach_reaches_is_told_once_against_the_world() {
        let world = game(GAME);
        let mut told = BTreeMap::new();
        let walls = vec![code("src/main.rs", "walls")];
        let towers = edited("cx.spawn(Wall);", "cx.spawn(Tower);");
        assert_eq!(towers.attached(&world, &mut told), walls);
        assert_eq!(towers.attached(&world, &mut told), Vec::new(), "told once");
        let gates = edited("cx.spawn(Wall);", "cx.spawn(Gate);");
        assert_eq!(gates.attached(&world, &mut told), walls, "edited again");
        // Nothing to tell for code as the world was built, or code the running game reaches too.
        assert_eq!(world.attached(&world, &mut told), Vec::new());
        let both = edited("fn both() {}", "fn both() {\n    log();\n}");
        assert_eq!(both.attached(&world, &mut told), Vec::new());
        let attach = edited("both();\n    }\n\n    fn ticks", "    }\n\n    fn ticks");
        let told_of = attach.attached(&world, &mut told);
        assert_eq!(told_of, [code("src/main.rs", "<Game as Layer>::attach")]);
    }

    /// `try_attach` builds the world like `attach`, so code only it reaches is told of the same
    /// way.
    #[test]
    fn code_only_try_attach_reaches_is_told_like_attachs() {
        let attach = "fn attach(&mut self, cx: &mut Context) {\n        walls(cx);";
        let tried =
            "fn try_attach(&mut self, cx: &mut Context) -> Result<()> {\n        walls(cx);";
        assert_eq!(GAME.matches(attach).count(), 1);
        let game_of =
            |text: &str| game(&GAME.replace(attach, tried).replace("cx.spawn(Wall);", text));
        let world = game_of("cx.spawn(Wall);");
        let from = |name: &str| world.0[&code("src/main.rs", name)].from;
        assert_eq!(from("<Game as Layer>::try_attach"), ATTACH);
        assert_eq!(from("walls"), ATTACH);
        assert_eq!(from("both"), ATTACH | RUNTIME | HIDDEN);
        let mut told = BTreeMap::new();
        let towers = game_of("cx.spawn(Tower);");
        let walls = vec![code("src/main.rs", "walls")];
        assert_eq!(towers.attached(&world, &mut told), walls);
        assert_eq!(towers.attached(&world, &mut told), Vec::new(), "told once");
    }

    #[test]
    fn a_module_that_doesnt_parse_has_no_prints() {
        let modules = [
            (Path::new("src/main.rs"), GAME),
            (Path::new("src/ship.rs"), "fn {"),
        ];
        assert_eq!(prints(&modules), None);
    }

    /// Associated functions (`Game::app`, `Self::make`) and inline closures passed to `.hot(...)`
    /// mark their targets as startup code rather than `main`-only code.
    #[test]
    fn associated_functions_and_closures_in_hot_reach_startup() {
        let associated = r#"
fn main() {
    only_main();
    run(Game::app());
}
struct Game;
impl Game {
    fn app() -> App {
        App::new("G").hot(Game::app).layer(Self::new())
    }
    fn new() -> Self {
        setup();
        Self
    }
}
impl Ticker for Game {
    fn tick(&mut self) {
        step();
    }
}
fn only_main() {}
fn setup() {}
fn step() {}
"#;
        let self_method = associated
            .replace("Game::app()", "Game::make()")
            .replace("fn app()", "fn make()")
            .replace(".hot(Game::app)", ".hot(Self::make)");
        let closure = r#"
const RATE: u32 = 1;
fn main() {
    only_main();
    run(build().hot(|| {
        let _ = RATE;
        build()
    }));
}
fn build() -> App {
    App::new("G").layer(Game::new())
}
struct Game;
impl Game {
    fn new() -> Self {
        setup();
        Self
    }
}
impl Ticker for Game {
    fn tick(&mut self) {
        step();
    }
}
fn only_main() {}
fn setup() {}
fn step() {}
"#;
        for source in [associated, &self_method, closure] {
            let built = game(source);
            let from = |name: &str| built.0[&code("src/main.rs", name)].from;
            assert_eq!(from("only_main"), MAIN);
            assert_eq!(from("Game::new"), MAIN | STARTUP);
            assert_eq!(from("setup"), MAIN | STARTUP);
            assert_eq!(from("step"), RUNTIME);
            let startup_edit = game(&source.replace("fn setup() {}", "fn setup() { init(); }"));
            assert_eq!(
                startup_edit.started(&built),
                Some((&code("src/main.rs", "setup"), false))
            );
            let main_edit =
                game(&source.replace("fn only_main() {}", "fn only_main() { boot(); }"));
            assert_eq!(
                main_edit.started(&built),
                Some((&code("src/main.rs", "only_main"), true))
            );
            let tick_edit = game(&source.replace("fn step() {}", "fn step() { go(); }"));
            assert_eq!(tick_edit.started(&built), None);
        }
        let closure_built = game(closure);
        let rate_edit = game(&closure.replace("RATE: u32 = 1", "RATE: u32 = 2"));
        assert_eq!(
            rate_edit.started(&closure_built),
            Some((&code("src/main.rs", "main::{closure}"), false))
        );
        let body_edit = game(&closure.replace("let _ = RATE;", "let _ = RATE + 1;"));
        assert_eq!(
            body_edit.started(&closure_built),
            Some((&code("src/main.rs", "main::{closure}"), false))
        );
    }

    #[test]
    fn a_named_trait_can_change_dispatch_without_appearing_in_the_body() {
        for call in ["1u8.speed()", "u8::speed(&1)"] {
            let source = format!(
                "use slow::Mode as Tuning; impl Layer for Game {{ fn load(&mut self) {{ let _ = {call}; }} }}"
            );
            let changed = game(&source.replace("slow", "fast"));
            let load = code("src/main.rs", "<Game as Layer>::load");
            assert_eq!(changed.started(&game(&source)), Some((&load, false)));
        }
    }

    /// Anonymous trait imports (`use ... as _`) affect method resolution without appearing as words
    /// in a function's body, so adding, removing or swapping one changes startup functions' prints.
    #[test]
    fn anonymous_trait_uses_affect_startup_prints() {
        let built = game(GAME);
        let with_trait = format!("use ship::Hull as _;\n{GAME}");
        let with_other = format!("use ship::Mast as _;\n{GAME}");
        let main = code("src/main.rs", "main");
        let main = Some((&main, true));
        let added = game(&with_trait);
        assert_eq!(added.started(&built), main);
        assert_eq!(built.started(&added), main);
        assert_eq!(game(&with_other).started(&added), main);
        // Unchanged `as _` beside a runtime-only edit leaves startup prints intact.
        let runtime_edit = with_trait.replace("steer(SPEED);", "steer(SPEED * 2.0);");
        assert_eq!(game(&runtime_edit).started(&added), None);
        // Reordering identical `as _` imports leaves prints intact.
        let ab = game(&format!("use ship::A as _;\nuse ship::B as _;\n{GAME}"));
        let ba = game(&format!("use ship::B as _;\nuse ship::A as _;\n{GAME}"));
        assert_eq!(ba.started(&ab), None);
        // In another module, a `main`-only callee changes too.
        let ship_with_trait = format!("use other::Trait as _;\n{SHIP}");
        let modules = [
            (Path::new("src/main.rs"), GAME),
            (Path::new("src/ship.rs"), ship_with_trait.as_str()),
        ];
        let prints = prints(&modules).expect("prints");
        let chart = code("src/ship.rs", "chart");
        assert_eq!(prints.started(&built), Some((&chart, true)));
    }
}
