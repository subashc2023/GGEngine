//! `gg api`: the engine's Rust API as text, read from its source.
//!
//! It parses the crates of the engine the project builds against. So it needs no build and no
//! running game, and it answers while the code doesn't compile. It names each item by the path a
//! game uses, which it finds by following `pub use`s from gg-engine's root.
//!
//! It sees source, not what rustc makes of it:
//! - an item a macro makes is missing;
//! - an item under `#[cfg(test)]` or `#[cfg(not(feature = "dev"))]` is left out, because games
//!   build with `dev` while they're worked on;
//! - an item of another library, such as glam's `Vec2`, is only named.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use gg_api::Failure;
use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use quote::ToTokens;
use syn::{
    Attribute, Expr, Fields, ImplItem, Item, ItemImpl, Lit, Meta, Stmt, TraitItem, Type, UseTree,
    Visibility,
};

use crate::{build, codes};

/// The crate whose public items are what games use.
const GAMES: &str = "gg_engine";
/// The most items a search lists.
const MOST_LISTED: usize = 40;
/// The most items of one name that are printed whole. More are listed.
const MOST_WHOLE: usize = 3;
/// The most of the engine's own items that an answer about games' items names.
const MOST_ALSO: usize = 5;
/// A field's default longer than this is left to the source, in bytes.
const MOST_DEFAULT: usize = 60;
/// Traits that say nothing about how a type is used.
const PLAIN: [&str; 8] = [
    "Clone",
    "Debug",
    "Display",
    "Drop",
    "Eq",
    "Hash",
    "PartialEq",
    "StructuralPartialEq",
];

/// What `gg api` was asked for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    /// Items, members or words. With none, the answer lists the API's names.
    pub(crate) names: Vec<String>,
    pub(crate) project: Option<PathBuf>,
}

/// What `gg api` found: the text, and the names it found nothing for.
pub(crate) struct Answer {
    pub(crate) text: String,
    pub(crate) missing: Vec<String>,
}

/// Answers `asked` from the source of the engine its project builds against.
///
/// # Errors
///
/// - `gg.cargo`: as [`build::metadata`].
/// - `gg.api`: the workspace builds against no engine, or the engine's source can't be read.
pub(crate) fn api(asked: &Asked) -> Result<Answer, Failure> {
    let source = Source::read(&engine(asked.project.as_deref())?)?;
    for (path, message) in &source.unread {
        crate::warn(codes::GG_API, message, path);
    }
    Ok(source.answer(&asked.names))
}

/// The directory of the engine that the workspace at `dir` builds against, or is.
pub(crate) fn engine(dir: Option<&Path>) -> Result<PathBuf, Failure> {
    let metadata = build::metadata(true, dir)?;
    (metadata["packages"].as_array().into_iter().flatten())
        .find(|package| package["name"] == "gg-engine")
        .and_then(|package| package["manifest_path"].as_str())
        .and_then(|manifest| Path::new(manifest).ancestors().nth(3))
        .map(Path::to_owned)
        .ok_or_else(|| failed("this workspace builds against no gg-engine".to_owned()))
}

/// The failure for `name`, which nothing in the engine has.
pub(crate) fn missing(name: &str) -> Failure {
    failed(format!(
        "nothing in the engine's API is named `{name}` or tells of it; `gg api` lists the names"
    ))
}

fn failed(message: String) -> Failure {
    Failure::new(codes::GG_API, message)
}

/// Who can use an item or a member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    Public,
    /// `pub(crate)`, `pub(super)` or `pub(in ..)`, or public but `#[doc(hidden)]`.
    Engine,
    Private,
}

/// A field, variant, method or constant.
#[derive(Clone, Debug)]
struct Member {
    /// The module and line of one an `impl` declares, which may be far from its type. A type's own
    /// is found from the type's line.
    at: Option<(usize, usize)>,
    name: String,
    /// Its declaration, less its visibility: `size: Vec2`, `fn load(&self) -> bool`.
    head: String,
    docs: String,
    reach: Reach,
}

/// An item, or a module, whose `kind` is `mod`.
#[derive(Debug)]
struct Def {
    kind: &'static str,
    name: String,
    /// Its declaration, less its visibility and body: `struct Sprite`.
    head: String,
    docs: String,
    reach: Reach,
    /// Whether it needs the `dev` feature, which shipped games lack.
    dev: bool,
    members: Vec<Member>,
    /// Whether it has fields that `members` leaves out.
    closed: bool,
    traits: Vec<String>,
    module: usize,
    line: usize,
    /// The path a game names it by, if it can.
    path: Option<String>,
    prelude: bool,
}

/// A `use`, one name of it.
#[derive(Debug)]
struct Use {
    path: Vec<String>,
    /// The name it brings in: `*` for all.
    name: String,
    public: bool,
    dev: bool,
}

/// An `impl` block.
#[derive(Debug)]
struct Impl {
    on: Vec<String>,
    /// The trait's name with its arguments.
    of: Option<String>,
    members: Vec<Member>,
    /// `Default`'s fields and their values.
    defaults: Vec<(String, String)>,
}

/// A `mod`, whose items are in its braces or in a file of its own.
struct Mod {
    name: String,
    docs: String,
    reach: Reach,
    dev: bool,
    /// Its `#[path]`.
    path: Option<String>,
    inline: Option<Parsed>,
}

/// A module's items, before they're linked to other modules.
///
/// It holds no syntax tree, because one can't leave the thread that parsed it.
#[derive(Default)]
struct Parsed {
    /// The module's own `//!`.
    docs: String,
    defs: Vec<Def>,
    /// `#[macro_export]`ed macros, which belong to the crate's root.
    exported: Vec<Def>,
    uses: Vec<Use>,
    impls: Vec<Impl>,
    mods: Vec<Mod>,
}

#[derive(Debug)]
struct Module {
    /// `["gg_world", "ecs"]`.
    path: Vec<String>,
    parent: Option<usize>,
    file: PathBuf,
    /// Its own entry in [`Source::defs`].
    def: usize,
    defs: Vec<usize>,
    uses: Vec<Use>,
    children: Vec<(String, usize)>,
}

/// What a path leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Def(usize),
    Module(usize),
    /// Another library's item, by its path.
    Outside(String),
}

/// A module's file to read.
struct Unit {
    /// Its module's entry in [`Source::modules`].
    module: usize,
    file: PathBuf,
    /// Where its own modules' files are.
    dir: PathBuf,
}

/// The engine's crates, parsed and linked.
#[derive(Default)]
struct Source {
    modules: Vec<Module>,
    defs: Vec<Def>,
    /// The crates' root modules, by name.
    roots: BTreeMap<String, usize>,
    /// Other libraries' items that games reach through gg-engine: the path a game uses and theirs.
    outside: Vec<(String, String)>,
    /// Items a macro makes, by the path a game uses, with the module that makes each.
    made: Vec<(String, usize)>,
    /// Files that don't read or parse, and why.
    unread: Vec<(PathBuf, String)>,
}

impl Source {
    /// Reads the crates in `engine`'s `crates`.
    fn read(engine: &Path) -> Result<Self, Failure> {
        let crates = engine.join("crates");
        let mut roots: Vec<(String, PathBuf)> = fs::read_dir(&crates)
            .map_err(|error| failed(format!("can't read {}: {error}", crates.display())))?
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name().to_str()?.replace('-', "_");
                Some((name, entry.path().join("src")))
            })
            .filter(|(_, src)| src.join("lib.rs").is_file())
            .collect();
        roots.sort();
        let mut source = Self::default();
        let mut impls = Vec::new();
        let mut units = Vec::new();
        for (name, dir) in roots {
            let file = dir.join("lib.rs");
            let module = source.module(None, &name, Reach::Public, false, file.clone());
            source.roots.insert(name, module);
            units.push(Unit { module, file, dir });
        }
        // Each round reads the files of the modules the last round declared.
        while !units.is_empty() {
            let mut next = Vec::new();
            for (unit, parsed) in units.iter().zip(parsed(&units)) {
                match parsed {
                    Ok(parsed) => {
                        source.link(unit.module, parsed, &unit.dir, &mut impls, &mut next);
                    }
                    Err(message) => source.unread.push((unit.file.clone(), message)),
                }
            }
            units = next;
        }
        for (module, block) in impls {
            source.implement(module, block);
        }
        source.publish();
        Ok(source)
    }

    /// Adds an empty module and its entry.
    fn module(
        &mut self,
        parent: Option<usize>,
        name: &str,
        reach: Reach,
        dev: bool,
        file: PathBuf,
    ) -> usize {
        let module = self.modules.len();
        let mut path = parent.map_or(Vec::new(), |parent| self.modules[parent].path.clone());
        path.push(name.to_owned());
        self.modules.push(Module {
            path,
            parent,
            file,
            def: self.defs.len(),
            defs: Vec::new(),
            uses: Vec::new(),
            children: Vec::new(),
        });
        self.defs.push(Def {
            dev,
            module,
            line: 1,
            ..def("mod", name, format!("mod {name}"), reach)
        });
        if let Some(parent) = parent {
            self.modules[parent]
                .children
                .push((name.to_owned(), module));
        }
        module
    }

    /// Puts `parsed` into `module`, whose modules' files are in `dir`, and those files in `next`.
    fn link(
        &mut self,
        module: usize,
        parsed: Parsed,
        dir: &Path,
        impls: &mut Vec<(usize, Impl)>,
        next: &mut Vec<Unit>,
    ) {
        let own = self.modules[module].def;
        self.defs[own].docs += &parsed.docs;
        let mut root = module;
        while let Some(parent) = self.modules[root].parent {
            root = parent;
        }
        for (home, defs) in [(module, parsed.defs), (root, parsed.exported)] {
            for def in defs {
                self.modules[home].defs.push(self.defs.len());
                self.defs.push(Def { module, ..def });
            }
        }
        self.modules[module].uses = parsed.uses;
        impls.extend(parsed.impls.into_iter().map(|block| (module, block)));
        for child in parsed.mods {
            let here = self.modules[module].file.clone();
            let below = dir.join(&child.name);
            let (file, dir) = match (&child.inline, &child.path) {
                (Some(_), _) => (here, below),
                // As rustc has it, a `#[path]` is from the declaring file's directory.
                (None, Some(path)) => {
                    let file = here.with_file_name(path);
                    let dir = file.parent().unwrap_or(dir).to_owned();
                    (file, dir)
                }
                (None, None) => {
                    let nested = below.join("mod.rs");
                    let beside = below.with_extension("rs");
                    (if nested.is_file() { nested } else { beside }, below)
                }
            };
            let added = self.module(
                Some(module),
                &child.name,
                child.reach,
                child.dev,
                file.clone(),
            );
            let own = self.modules[added].def;
            self.defs[own].docs = child.docs;
            match child.inline {
                Some(parsed) => self.link(added, parsed, &dir, impls, next),
                None => next.push(Unit {
                    module: added,
                    file,
                    dir,
                }),
            }
        }
    }

    /// Adds `block`, written in `module`, to the type it's on.
    fn implement(&mut self, module: usize, block: Impl) {
        let on = self.resolve(module, &block.on, &mut Vec::new());
        let Some(on) = on.iter().find_map(|target| match target {
            Target::Def(def) => {
                matches!(self.defs[*def].kind, "struct" | "enum" | "union" | "trait")
                    .then_some(*def)
            }
            Target::Module(_) | Target::Outside(_) => None,
        }) else {
            return;
        };
        let def = &mut self.defs[on];
        for (field, value) in block.defaults {
            let named = def.members.iter_mut().find(|member| member.name == field);
            if let Some(member) = named {
                member.head += &format!(" = {value}");
            }
        }
        let line = |member: &Member| member.at.map_or(1, |(_, line)| line);
        def.members
            .extend(block.members.into_iter().map(|member| Member {
                at: Some((module, line(&member))),
                ..member
            }));
        if let Some(of) = block.of
            && !def.traits.contains(&of)
        {
            def.traits.push(of);
        }
    }

    /// What `path` leads to from `module`.
    ///
    /// `seen` holds the names being looked up, so that a `use` of its own name ends.
    fn resolve(
        &self,
        module: usize,
        path: &[String],
        seen: &mut Vec<(usize, String)>,
    ) -> Vec<Target> {
        let Some((first, rest)) = path.split_first() else {
            return Vec::new();
        };
        let mut found = match first.as_str() {
            "crate" => {
                let root = self.roots.get(&self.modules[module].path[0]);
                root.map(|&root| Target::Module(root)).into_iter().collect()
            }
            "self" => vec![Target::Module(module)],
            "super" => {
                let parent = self.modules[module].parent;
                parent.map(Target::Module).into_iter().collect()
            }
            name => {
                let mut found = self.find(module, name, module, seen);
                if found.is_empty() {
                    found.push(match self.roots.get(name) {
                        Some(&root) => Target::Module(root),
                        None => Target::Outside(name.to_owned()),
                    });
                }
                found
            }
        };
        for name in rest {
            found = (found.into_iter())
                .flat_map(|target| match target {
                    Target::Module(module) if name == "super" => {
                        let parent = self.modules[module].parent;
                        parent.map(Target::Module).into_iter().collect()
                    }
                    Target::Module(of) => self.find(of, name, module, seen),
                    Target::Outside(path) => vec![Target::Outside(format!("{path}::{name}"))],
                    // An enum's variant.
                    Target::Def(_) => Vec::new(),
                })
                .collect();
        }
        found
    }

    /// What `name` is in `module`, as `from` sees it: `module`'s items and `use`s, else what its
    /// globs bring in.
    fn find(
        &self,
        module: usize,
        name: &str,
        from: usize,
        seen: &mut Vec<(usize, String)>,
    ) -> Vec<Target> {
        let home = &self.modules[module];
        let inside = self.modules[from].path.starts_with(&home.path);
        let visible = |def: usize| inside || self.defs[def].reach != Reach::Private;
        let mut found: Vec<Target> = (home.defs.iter())
            .filter(|&&def| self.defs[def].name == name && visible(def))
            .map(|&def| Target::Def(def))
            .collect();
        let children = (home.children.iter())
            .filter(|(child, module)| child == name && visible(self.modules[*module].def));
        found.extend(children.map(|&(_, child)| Target::Module(child)));
        let key = (module, name.to_owned());
        if seen.contains(&key) {
            return found;
        }
        seen.push(key);
        for import in home.uses.iter().filter(|import| import.name == name) {
            for target in self.resolve(module, &import.path, seen) {
                if !found.contains(&target) {
                    found.push(target);
                }
            }
        }
        if found.is_empty() {
            let globs = home.uses.iter().filter(|import| import.name == "*");
            for glob in globs.filter(|glob| glob.path.first().is_none_or(|first| first != name)) {
                for target in self.resolve(module, &glob.path, seen) {
                    match target {
                        Target::Module(of) => found.extend(self.find(of, name, module, seen)),
                        Target::Outside(path) => {
                            found.push(Target::Outside(format!("{path}::{name}")));
                        }
                        Target::Def(_) => {}
                    }
                }
            }
        }
        seen.pop();
        found
    }

    /// Names what games can reach from gg-engine's root, each by its shortest path.
    fn publish(&mut self) {
        let Some(&root) = self.roots.get(GAMES) else {
            return;
        };
        let mut queue = VecDeque::from([(root, GAMES.to_owned(), false)]);
        let mut seen = HashSet::new();
        while let Some((module, path, dev)) = queue.pop_front() {
            if !seen.insert((module, path.clone())) {
                continue;
            }
            let own = self.modules[module].def;
            self.name(own, &path, dev);
            let mut found: Vec<(String, Target, bool)> = Vec::new();
            let home = &self.modules[module];
            let defs = home.defs.iter().map(|&def| (def, Target::Def(def)));
            let children = home.children.iter();
            let children =
                children.map(|&(_, child)| (self.modules[child].def, Target::Module(child)));
            for (def, target) in defs.chain(children) {
                let def = &self.defs[def];
                if def.reach == Reach::Public {
                    found.push((def.name.clone(), target, dev || def.dev));
                }
            }
            for import in home.uses.iter().filter(|import| import.public) {
                let targets = self.resolve(module, &import.path, &mut Vec::new());
                if targets.is_empty()
                    && let Some((_, holder)) = import.path.split_last()
                    && let Some(Target::Module(holder)) =
                        self.resolve(module, holder, &mut Vec::new()).first()
                {
                    self.made
                        .push((format!("{path}::{}", import.name), *holder));
                }
                found.extend(
                    (targets.into_iter())
                        .map(|target| (import.name.clone(), target, dev || import.dev)),
                );
            }
            for (name, target, dev) in found {
                let named = if name == "*" {
                    path.clone()
                } else {
                    format!("{path}::{name}")
                };
                match target {
                    // `#[doc(hidden)]` holds wherever a `pub use` takes an item.
                    Target::Def(def) => {
                        if self.defs[def].reach == Reach::Public {
                            self.name(def, &named, dev);
                        }
                    }
                    Target::Module(module) => {
                        let own = &self.defs[self.modules[module].def];
                        if name == "*" || own.reach == Reach::Public && own.path.is_none() {
                            queue.push_back((module, named, dev));
                        }
                    }
                    Target::Outside(from) => {
                        let from = if name == "*" { from + "::*" } else { from };
                        self.outside.push((named, from));
                    }
                }
            }
        }
    }

    /// Names `def` by `path`, unless a path found first does.
    fn name(&mut self, def: usize, path: &str, dev: bool) {
        let def = &mut self.defs[def];
        def.prelude |= path.starts_with("gg_engine::prelude::");
        // A trait the prelude brings in unnamed has a path elsewhere.
        if def.path.is_none() && !path.ends_with("::_") {
            def.path = Some(path.to_owned());
            def.dev |= dev;
        }
    }
}

/// Whether a search takes an item or a member, by its name and docs.
type Matches<'a> = &'a dyn Fn(&str, &str) -> bool;

/// Reads and parses `units`' files on every core, in their order.
fn parsed(units: &[Unit]) -> Vec<Result<Parsed, String>> {
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, Result<Parsed, String>)> = std::thread::scope(|scope| {
        let work = || {
            let mut done = Vec::new();
            loop {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(unit) = units.get(at) else {
                    return done;
                };
                done.push((at, parse(&unit.file)));
            }
        };
        let workers: Vec<_> = (0..threads.min(units.len()))
            .map(|_| scope.spawn(work))
            .collect();
        (workers.into_iter())
            .flat_map(|worker| worker.join().expect("parsing doesn't panic"))
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, parsed)| parsed).collect()
}

fn parse(path: &Path) -> Result<Parsed, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("can't read {}: {error}", path.display()))?;
    let file = syn::parse_file(&text)
        .map_err(|error| format!("can't parse {}: {error}", path.display()))?;
    let lines: Vec<&str> = text.lines().collect();
    let mut parsed = lower(file.items, &lines);
    parsed.docs = Notes::of(&file.attrs).docs;
    Ok(parsed)
}

/// What an item's attributes say.
#[derive(Default)]
struct Notes {
    docs: String,
    hidden: bool,
    dev: bool,
    /// Whether it's compiled only for tests or without `dev`.
    off: bool,
    exported: bool,
    /// Whether it's the variant that an enum's derived `Default` gives.
    default: bool,
    derives: Vec<String>,
    path: Option<String>,
    /// The derive or macro that a function of gg-macros is.
    makes: Option<String>,
}

impl Notes {
    fn of(attrs: &[Attribute]) -> Self {
        let mut notes = Self::default();
        for attr in attrs {
            let name = attr.path().get_ident().map(ToString::to_string);
            match (name.as_deref(), &attr.meta) {
                (Some("doc"), Meta::NameValue(doc)) => {
                    if let Some(line) = string(&doc.value) {
                        notes.docs += line.strip_prefix(' ').unwrap_or(&line);
                        notes.docs.push('\n');
                    }
                }
                (Some("doc"), Meta::List(list)) => {
                    notes.hidden |= list.tokens.to_string() == "hidden";
                }
                (Some("path"), Meta::NameValue(path)) => notes.path = string(&path.value),
                (Some("cfg"), Meta::List(list)) => {
                    let when = text(&list.tokens);
                    notes.off |= when == "test"
                        || when.starts_with("all(test")
                        || when.contains("feature = \"testing\"")
                        || when.contains("not(feature = \"dev\")");
                    notes.dev |= when.contains("feature = \"dev\"");
                }
                (Some("derive"), Meta::List(list)) => {
                    let derives = text(&list.tokens);
                    let last = |path: &str| path.rsplit("::").next().unwrap_or(path).to_owned();
                    notes
                        .derives
                        .extend(derives.split(", ").map(|path| last(path.trim())));
                }
                (Some("macro_export"), _) => notes.exported = true,
                (Some("default"), Meta::Path(_)) => notes.default = true,
                (Some("proc_macro_derive"), Meta::List(list)) => {
                    let made = text(&list.tokens);
                    notes.makes = made.split(',').next().map(str::to_owned);
                }
                _ => {}
            }
        }
        notes
    }

    /// A member's docs, after what its attributes say of it.
    fn member_docs(&self) -> String {
        let mut docs = String::new();
        if self.default {
            docs += "The default. ";
        }
        if self.dev {
            docs += "Needs the `dev` feature. ";
        }
        docs + &self.docs
    }

    fn reach(&self, visibility: &Visibility) -> Reach {
        match visibility {
            Visibility::Public(_) if !self.hidden => Reach::Public,
            Visibility::Public(_) | Visibility::Restricted(_) => Reach::Engine,
            Visibility::Inherited => Reach::Private,
        }
    }
}

fn string(value: &Expr) -> Option<String> {
    match value {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Str(text) => Some(text.value()),
            _ => None,
        },
        _ => None,
    }
}

fn def(kind: &'static str, name: &str, head: String, reach: Reach) -> Def {
    Def {
        kind,
        name: name.to_owned(),
        head,
        docs: String::new(),
        reach,
        dev: false,
        members: Vec::new(),
        closed: false,
        traits: Vec::new(),
        module: 0,
        line: 0,
        path: None,
        prelude: false,
    }
}

/// The items of a module whose file's lines are `source`.
fn lower(items: Vec<Item>, source: &[&str]) -> Parsed {
    let mut parsed = Parsed::default();
    // The line after the last `impl`, as they come in order.
    let mut below = 0;
    for item in items {
        let (Item::Const(syn::ItemConst { attrs, .. })
        | Item::Enum(syn::ItemEnum { attrs, .. })
        | Item::Fn(syn::ItemFn { attrs, .. })
        | Item::Impl(syn::ItemImpl { attrs, .. })
        | Item::Macro(syn::ItemMacro { attrs, .. })
        | Item::Mod(syn::ItemMod { attrs, .. })
        | Item::Static(syn::ItemStatic { attrs, .. })
        | Item::Struct(syn::ItemStruct { attrs, .. })
        | Item::Trait(syn::ItemTrait { attrs, .. })
        | Item::Type(syn::ItemType { attrs, .. })
        | Item::Union(syn::ItemUnion { attrs, .. })
        | Item::Use(syn::ItemUse { attrs, .. })) = &item
        else {
            continue;
        };
        let notes = Notes::of(attrs);
        if let Item::Impl(item) = &item {
            below = implemented(source, below, item);
        }
        if notes.off {
            continue;
        }
        let mut made = match item {
            Item::Mod(item) => {
                parsed.mods.push(Mod {
                    name: item.ident.to_string(),
                    reach: notes.reach(&item.vis),
                    dev: notes.dev,
                    inline: item.content.map(|(_, items)| lower(items, source)),
                    path: notes.path,
                    docs: notes.docs,
                });
                continue;
            }
            Item::Use(item) => {
                let public = matches!(item.vis, Visibility::Public(_)) && !notes.hidden;
                let uses = &mut parsed.uses;
                flatten(&item.tree, &mut Vec::new(), &mut |path, name| {
                    uses.push(Use {
                        path,
                        name,
                        public,
                        dev: notes.dev,
                    });
                });
                continue;
            }
            Item::Impl(item) => {
                parsed.impls.extend(implementation(item, source, below));
                continue;
            }
            Item::Const(item) => {
                let value = text(&item.expr);
                let value = if value.len() > MOST_DEFAULT {
                    String::new()
                } else {
                    format!(" = {value}")
                };
                let name = item.ident.to_string();
                let head = format!("const {name}: {}{value}", text(&item.ty));
                def("const", &name, head, notes.reach(&item.vis))
            }
            Item::Static(item) => {
                let name = item.ident.to_string();
                let head = format!("static {name}: {}", text(&item.ty));
                def("static", &name, head, notes.reach(&item.vis))
            }
            Item::Type(item) => {
                let name = item.ident.to_string();
                let head = format!("type {name}{} = {}", text(&item.generics), text(&item.ty));
                def("type", &name, head, notes.reach(&item.vis))
            }
            Item::Fn(item) => match &notes.makes {
                Some(name) => {
                    let head = format!("#[derive({name})]");
                    def("derive", name, head, notes.reach(&item.vis))
                }
                None => {
                    let name = item.sig.ident.to_string();
                    def("fn", &name, text(&item.sig), notes.reach(&item.vis))
                }
            },
            Item::Macro(item) => {
                let Some(name) = item.ident else {
                    continue;
                };
                let reach = if notes.exported && !notes.hidden {
                    Reach::Public
                } else {
                    Reach::Engine
                };
                def("macro", &name.to_string(), format!("{name}!"), reach)
            }
            Item::Struct(item) => {
                let name = item.ident.to_string();
                let head = format!("struct {name}{}", generics(&item.generics));
                let (members, closed) = fields(&item.fields);
                Def {
                    members,
                    closed,
                    ..def("struct", &name, head, notes.reach(&item.vis))
                }
            }
            Item::Union(item) => {
                let name = item.ident.to_string();
                let head = format!("union {name}{}", generics(&item.generics));
                let (members, closed) = fields(&Fields::Named(item.fields));
                Def {
                    members,
                    closed,
                    ..def("union", &name, head, notes.reach(&item.vis))
                }
            }
            Item::Enum(item) => {
                let name = item.ident.to_string();
                let head = format!("enum {name}{}", generics(&item.generics));
                let members = item.variants.iter().flat_map(variant).collect();
                Def {
                    members,
                    ..def("enum", &name, head, notes.reach(&item.vis))
                }
            }
            Item::Trait(item) => {
                let name = item.ident.to_string();
                let above = if item.supertraits.is_empty() {
                    String::new()
                } else {
                    format!(": {}", text(&item.supertraits))
                };
                let head = format!("trait {name}{}{above}", generics(&item.generics));
                let members = item.items.iter().filter_map(required).collect();
                Def {
                    members,
                    ..def("trait", &name, head, notes.reach(&item.vis))
                }
            }
            _ => continue,
        };
        made.line = line(source, made.kind, &made.name);
        made.docs = notes.docs;
        made.dev = notes.dev;
        made.traits = notes.derives;
        if notes.exported {
            parsed.exported.push(made);
        } else {
            parsed.defs.push(made);
        }
    }
    parsed
}

/// Calls `add` with the path and the name of each item `tree` brings in.
fn flatten(tree: &UseTree, path: &mut Vec<String>, add: &mut impl FnMut(Vec<String>, String)) {
    match tree {
        UseTree::Path(at) => {
            path.push(at.ident.to_string());
            flatten(&at.tree, path, add);
            path.pop();
        }
        UseTree::Name(at) if at.ident == "self" => {
            add(path.clone(), path.last().cloned().unwrap_or_default());
        }
        UseTree::Name(at) => {
            let name = at.ident.to_string();
            add(
                [path.as_slice(), std::slice::from_ref(&name)].concat(),
                name,
            );
        }
        UseTree::Rename(at) => {
            let mut from = path.clone();
            if at.ident != "self" {
                from.push(at.ident.to_string());
            }
            add(from, at.rename.to_string());
        }
        UseTree::Glob(_) => add(path.clone(), "*".to_owned()),
        UseTree::Group(group) => {
            for tree in &group.items {
                flatten(tree, path, add);
            }
        }
    }
}

/// `generics` with its `where`, which `Generics`' own tokens leave out.
fn generics(generics: &syn::Generics) -> String {
    let bounds = generics.where_clause.as_ref();
    let bounds = bounds.map_or(String::new(), |bounds| format!(" {}", text(bounds)));
    text(generics) + &bounds
}

/// A struct's fields, and whether some are private.
fn fields(fields: &Fields) -> (Vec<Member>, bool) {
    let members: Vec<Member> = (fields.iter().enumerate())
        .filter_map(|(at, field)| {
            let notes = Notes::of(&field.attrs);
            let name = (field.ident.as_ref()).map_or(at.to_string(), ToString::to_string);
            (!notes.off).then(|| Member {
                at: None,
                head: format!("{name}: {}", text(&field.ty)),
                name,
                reach: notes.reach(&field.vis),
                docs: notes.member_docs(),
            })
        })
        .collect();
    let closed = members.iter().any(|field| field.reach != Reach::Public);
    (members, closed)
}

/// A variant, then those of its fields that have docs.
fn variant(variant: &syn::Variant) -> Vec<Member> {
    let name = variant.ident.to_string();
    let types: Vec<String> = (variant.fields.iter())
        .map(|field| match &field.ident {
            Some(name) => format!("{name}: {}", text(&field.ty)),
            None => text(&field.ty),
        })
        .collect();
    let types = types.join(", ");
    let head = match &variant.fields {
        Fields::Named(_) => format!("{name} {{ {types} }}"),
        Fields::Unnamed(_) => format!("{name}({types})"),
        Fields::Unit => name.clone(),
    };
    let public = |name: String, head, docs| Member {
        at: None,
        name,
        head,
        docs,
        reach: Reach::Public,
    };
    let mut members = vec![public(name, head, Notes::of(&variant.attrs).member_docs())];
    for field in &variant.fields {
        let docs = Notes::of(&field.attrs).docs;
        if let Some(name) = &field.ident
            && !docs.is_empty()
        {
            members.push(public(name.to_string(), format!("  .{name}"), docs));
        }
    }
    members
}

/// A trait's item. One with a body ends in `{ .. }`, because an `impl` may leave it out.
fn required(item: &TraitItem) -> Option<Member> {
    let (attrs, name, head, provided) = match item {
        TraitItem::Fn(item) => (
            &item.attrs,
            &item.sig.ident,
            text(&item.sig),
            item.default.is_some(),
        ),
        TraitItem::Const(item) => (
            &item.attrs,
            &item.ident,
            format!("const {}: {}", item.ident, text(&item.ty)),
            item.default.is_some(),
        ),
        TraitItem::Type(item) => {
            let bounds = text(&item.bounds);
            let bounds = if bounds.is_empty() {
                bounds
            } else {
                format!(": {bounds}")
            };
            let head = format!("type {}{}{bounds}", item.ident, text(&item.generics));
            (&item.attrs, &item.ident, head, item.default.is_some())
        }
        _ => return None,
    };
    let notes = Notes::of(attrs);
    (!notes.off).then(|| Member {
        at: None,
        name: name.to_string(),
        head: head + if provided { " { .. }" } else { "" },
        reach: if notes.hidden {
            Reach::Engine
        } else {
            Reach::Public
        },
        docs: notes.member_docs(),
    })
}

/// The path of the type `item` is on, or `None` if the type has none.
fn on(item: &ItemImpl) -> Option<Vec<String>> {
    let mut on = &*item.self_ty;
    while let Type::Reference(to) = on {
        on = &to.elem;
    }
    let Type::Path(on) = on else {
        return None;
    };
    let segments = on.path.segments.iter();
    Some(segments.map(|segment| segment.ident.to_string()).collect())
}

/// The place in `source` after the line that opens `item`, the next `impl` of its type after
/// `below`.
fn implemented(source: &[&str], below: usize, item: &ItemImpl) -> usize {
    let Some(name) = on(item).and_then(|on| on.last().cloned()) else {
        return below;
    };
    let opens = |line: &&str| {
        let line = line.trim_start();
        let line = line.strip_prefix("unsafe ").unwrap_or(line);
        line.starts_with("impl") && holds(line, &name)
    };
    let next = source[below..].iter().position(opens);
    next.map_or(below, |next| below + next + 1)
}

/// What `item` adds to its type, or `None` for an `impl` on no named type. Its body starts at
/// `body` in `source`.
fn implementation(item: ItemImpl, source: &[&str], body: usize) -> Option<Impl> {
    let on = on(&item)?;
    // `implement` knows the module.
    let at = |declared: String| {
        let line = declaration(&source[body..], &declared);
        line.map(|line| (0, body + line))
    };
    let of = item
        .trait_
        .as_ref()
        .map(|of| of.0.segments.last().map(text).unwrap_or_default());
    let mut members = Vec::new();
    let mut defaults = Vec::new();
    for inner in &item.items {
        match inner {
            ImplItem::Fn(method) if of.as_deref() == Some("Default") => {
                defaults = values(&method.block);
            }
            ImplItem::Fn(method) if of.is_none() => {
                let notes = Notes::of(&method.attrs);
                if !notes.off {
                    members.push(Member {
                        at: at(format!("fn {}", method.sig.ident)),
                        name: method.sig.ident.to_string(),
                        head: text(&method.sig),
                        reach: notes.reach(&method.vis),
                        docs: notes.member_docs(),
                    });
                }
            }
            ImplItem::Const(constant) if of.is_none() => {
                let notes = Notes::of(&constant.attrs);
                if !notes.off {
                    members.push(Member {
                        at: at(format!("const {}", constant.ident)),
                        name: constant.ident.to_string(),
                        head: format!("const {}: {}", constant.ident, text(&constant.ty)),
                        reach: notes.reach(&constant.vis),
                        docs: notes.member_docs(),
                    });
                }
            }
            _ => {}
        }
    }
    Some(Impl {
        on,
        of,
        members,
        defaults,
    })
}

/// The fields and values of the struct that `default`'s body ends in.
fn values(body: &syn::Block) -> Vec<(String, String)> {
    let Some(Stmt::Expr(Expr::Struct(made), None)) = body.stmts.last() else {
        return Vec::new();
    };
    (made.fields.iter())
        .map(|field| (text(&field.member), text(&field.expr)))
        .filter(|(_, value)| value.len() <= MOST_DEFAULT)
        .collect()
}

/// The line that declares `kind` `name` in `source`, counted from 1.
///
/// It's found by the text, because spans with lines would cost every parse gg does.
fn line(source: &[&str], kind: &str, name: &str) -> usize {
    let declared = match kind {
        "macro" => format!("macro_rules! {name}"),
        "derive" => format!("proc_macro_derive({name}"),
        kind => format!("{kind} {name}"),
    };
    declaration(source, &declared).unwrap_or(1)
}

/// The first line of `source`, counted from 1, that holds `declared` outside comments.
fn declaration(source: &[&str], declared: &str) -> Option<usize> {
    let declares = |line: &&str| !line.trim_start().starts_with("//") && holds(line, declared);
    Some(source.iter().position(declares)? + 1)
}

/// Whether `line` holds `words` as whole words.
fn holds(line: &str, words: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(words)
        .any(|(at, _)| !line[..at].ends_with(part) && !line[at + words.len()..].starts_with(part))
}

/// `tokens` as rustfmt spaces them, on one line.
fn text(tokens: &impl ToTokens) -> String {
    let mut out = String::new();
    write_tokens(tokens.to_token_stream(), &mut out);
    out
}

fn write_tokens(tokens: TokenStream, out: &mut String) {
    // Whether the last token was an operator with nothing on its left, as `&` in `&T`.
    let mut unary = false;
    let mut start = true;
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        let (word, group) = match token {
            TokenTree::Punct(first) => {
                let mut word = first.as_char().to_string();
                let mut joint = first.spacing() == Spacing::Joint && first.as_char() != '\'';
                while joint && let Some(TokenTree::Punct(next)) = tokens.peek() {
                    if next.as_char() == '\'' {
                        break;
                    }
                    word.push(next.as_char());
                    joint = next.spacing() == Spacing::Joint;
                    tokens.next();
                }
                (word, None)
            }
            TokenTree::Group(group) => {
                let open = match group.delimiter() {
                    Delimiter::Parenthesis => "(",
                    Delimiter::Bracket => "[",
                    Delimiter::Brace => "{",
                    Delimiter::None => "",
                };
                (open.to_owned(), Some(group))
            }
            token => (token.to_string(), None),
        };
        let closes = word.starts_with(['>', ',', ';', '.', ':']) && word != ">=";
        if closes && word.starts_with('>') && out.ends_with(',') {
            out.pop();
        }
        // `fn load(`, `Vec<`, `vec![`, but `-> (`, `= [` and `: [`.
        let after_name = out.ends_with(|c: char| c.is_alphanumeric() || "_>!".contains(c))
            && !out.ends_with("->")
            && !out.ends_with("=>");
        // `&'static [T]`, `dyn (Fn())`.
        let last = out
            .rsplit(|c: char| !c.is_alphanumeric() && !"_'".contains(c))
            .next();
        let apart = word != "<"
            && last.is_some_and(|last| {
                last.starts_with('\'') || matches!(last, "as" | "dyn" | "impl" | "in" | "mut")
            });
        let calls = matches!(word.as_str(), "(" | "[" | "<") && after_name && !apart;
        let tight = start || unary || closes || calls || out.ends_with(['<', '.', '\'', '#']);
        let path = out.ends_with("::") || out.ends_with("..=") || (word == "!" && after_name);
        if !tight && !path {
            out.push(' ');
        }
        let left = !start
            && out
                .trim_end()
                .ends_with(|c: char| c.is_alphanumeric() || ")]>_\"".contains(c))
            && !out.trim_end().ends_with("->");
        unary = matches!(word.as_str(), "&" | "&&" | "*" | "-" | "!" | "?" | "'") && !left
            || word == "'";
        *out += &word;
        if let Some(group) = group {
            let mut inner = String::new();
            write_tokens(group.stream(), &mut inner);
            // rustfmt's last comma, but not a tuple of one's.
            let commas = inner.matches(',').count();
            if inner.ends_with(',') && (commas > 1 || calls || word == "[") {
                inner.pop();
            }
            match (word.as_str(), inner.is_empty()) {
                ("{", false) => *out += &format!(" {inner} }}"),
                ("{", true) => out.push('}'),
                ("(", _) => *out += &(inner + ")"),
                ("[", _) => *out += &(inner + "]"),
                _ => *out += &inner,
            }
        }
        start = false;
    }
}

/// `docs` without their links' targets: `[`Sprite`](crate::Sprite)` as `` `Sprite` ``.
fn unlinked(docs: &str) -> String {
    let mut out = String::new();
    let mut fenced = false;
    for line in docs.lines() {
        fenced ^= line.trim_start().starts_with("```");
        if fenced {
            out += line;
            out.push('\n');
            continue;
        }
        // A link's target, on a line of its own.
        if line.starts_with('[') && line.contains("]: ") {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find(['[', '`']) {
            out += &rest[..at];
            rest = &rest[at..];
            if let Some(code) = rest.strip_prefix('`') {
                let end = code.find('`').map_or(rest.len(), |end| end + 2);
                out += &rest[..end];
                rest = &rest[end..];
                continue;
            }
            let Some(end) = rest.find(']') else {
                break;
            };
            let (inner, after) = (&rest[1..end], &rest[end + 1..]);
            let target = after.strip_prefix('(').and_then(|target| target.find(')'));
            if let Some(target) = target {
                out += inner;
                rest = &after[target + 2..];
            } else if inner.starts_with('`') && inner.ends_with('`') {
                out += inner;
                rest = after;
            } else {
                out += &rest[..=end];
                rest = after;
            }
        }
        out += rest;
        out.push('\n');
    }
    out.trim_end().to_owned()
}

/// `docs`' first paragraph on one line, ending in ` [..]` where there's more.
fn brief(docs: &str) -> String {
    let docs = unlinked(docs);
    let mut paragraphs = docs.trim().splitn(2, "\n\n");
    let first = paragraphs.next().unwrap_or_default();
    let first = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if paragraphs.next().is_some() {
        first + " [..]"
    } else {
        first
    }
}

/// `head`, then `docs`' first paragraph as a comment.
fn noted(head: &str, docs: &str) -> String {
    let docs = brief(docs);
    if docs.is_empty() {
        head.to_owned()
    } else {
        format!("{head}  // {docs}")
    }
}

/// A line for what a list of `most` leaves out of `count`, if anything.
fn more(count: usize, most: usize) -> String {
    match count.saturating_sub(most) {
        0 => String::new(),
        left => format!("\nand {left} more"),
    }
}

/// `file` and `line` as an editor opens them, from the working directory when `file` is in it.
fn shown_place(file: &Path, line: usize) -> String {
    let here = std::env::current_dir().ok();
    let file = here
        .and_then(|here| file.strip_prefix(here).ok())
        .unwrap_or(file);
    format!("{}:{line}", file.display())
}

/// Whether `segments` are among `path`'s in their order, the last the same: `gg_gpu::Texture` names
/// `gg_gpu::texture::Texture`.
fn within(segments: &[&str], path: &[&str]) -> bool {
    let mut path = path.iter().rev();
    let mut segments = segments.iter().rev();
    let last = segments.next();
    last.is_some() && last == path.next() && segments.all(|segment| path.any(|at| at == segment))
}

/// `text` in lower case without `_`, so that `cast_ray`, `CastRay` and `castray` are one.
fn plain(text: &str) -> String {
    text.to_lowercase().replace('_', "")
}

/// `text` in lower case, a space between words, so that `one-way`, `one_way` and `one way` are one.
fn spaced(text: &str) -> String {
    let words = text.split(|c: char| c.is_whitespace() || "-_".contains(c));
    let words: Vec<String> = words
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    words.join(" ")
}

impl Source {
    fn answer(&self, names: &[String]) -> Answer {
        if names.is_empty() {
            return Answer {
                text: self.index().trim_end().to_owned(),
                missing: Vec::new(),
            };
        }
        let mut texts = Vec::new();
        let mut missing = Vec::new();
        for name in names {
            match self.about(name) {
                Some(text) => texts.push(text.trim_end().to_owned()),
                None => missing.push(name.clone()),
            }
        }
        Answer {
            text: texts.join("\n\n"),
            missing,
        }
    }

    /// The names of what games can use, by the module that holds them.
    fn index(&self) -> String {
        let mut by_module: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for def in self.defs.iter().filter(|def| def.path.is_some()) {
            if def.kind != "mod" {
                let path = self.modules[def.module].path.join("::");
                by_module.entry(path).or_default().push(&def.name);
            }
        }
        let mut text = "What games use from gg_engine, by the module that holds it. `gg api NAME` \
                        prints one, and `gg api WORDS` searches.\n"
            .to_owned();
        for (module, mut names) in by_module {
            names.sort_unstable();
            names.dedup();
            text += &format!("{module}: {}\n", names.join(", "));
        }
        text
    }

    /// What `asked` names, else what its words find, else `None`.
    ///
    /// What games can use comes before the engine's own of the same name.
    fn about(&self, asked: &str) -> Option<String> {
        let path = asked.trim_end_matches("()").trim_end_matches('!');
        let segments: Vec<&str> = path
            .split("::")
            .flat_map(|part| part.split('.'))
            .filter(|segment| !segment.is_empty())
            .collect();
        let (last, above) = segments.split_last()?;
        let (games, engine) = self.named(&segments);
        // `UiKey` is `Key` in its own crate, so a path games use wins over an item's own.
        let ends = |path: &str| within(&segments, &path.split("::").collect::<Vec<_>>());
        let exact: Vec<usize> = (games.iter().copied())
            .filter(|&def| self.defs[def].path.as_deref().is_some_and(ends))
            .collect();
        if !exact.is_empty() {
            return Some(self.shown(&exact, &engine));
        }
        if let Some((path, from)) = self.outside.iter().find(|(path, _)| ends(path)) {
            return Some(format!("{path} is another library's: {from}"));
        }
        if let Some((path, module)) = self.made.iter().find(|(path, _)| ends(path)) {
            return Some(self.shown_made(path, *module));
        }
        if !games.is_empty() {
            return Some(self.shown(&games, &engine));
        }
        let owners: Vec<usize> = if above.is_empty() {
            (0..self.defs.len()).collect()
        } else {
            let (games, engine) = self.named(above);
            [games, engine].concat()
        };
        let mut members = self.members(last, &owners);
        // `World::play_sound` is `WorldAudio`'s.
        if members.is_empty() && !owners.is_empty() {
            let traits: Vec<usize> = (0..self.defs.len())
                .filter(|&def| self.defs[def].kind == "trait")
                .collect();
            members = self.members(last, &traits);
        }
        let for_games = |&(owner, at): &(usize, usize)| self.for_games(owner, at);
        if members.first().is_some_and(for_games) || engine.is_empty() && !members.is_empty() {
            return Some(self.shown_members(&members, &engine));
        }
        if !engine.is_empty() {
            return Some(self.shown(&engine, &[]));
        }
        self.search(asked)
    }

    /// The items `segments` name, those games can use and the engine's own.
    fn named(&self, segments: &[&str]) -> (Vec<usize>, Vec<usize>) {
        let mut seen = HashSet::new();
        (0..self.defs.len())
            .filter(|&at| {
                let def = &self.defs[at];
                let (home, path) = (self.home(def), def.path.as_deref().unwrap_or_default());
                let named = [path, &home]
                    .iter()
                    .any(|path| within(segments, &path.split("::").collect::<Vec<_>>()));
                // Each platform or feature may have its own of one declaration.
                named && seen.insert((def.kind, home, &def.head))
            })
            .partition(|&def| self.defs[def].path.is_some())
    }

    /// The members called `name` of `owners`, with those games can use first, as an owner and its
    /// member's place.
    fn members(&self, name: &str, owners: &[usize]) -> Vec<(usize, usize)> {
        let found = owners.iter().flat_map(|&owner| {
            let members = self.defs[owner].members.iter().enumerate();
            members
                .filter(move |(_, member)| member.name == name)
                .map(move |(at, _)| (owner, at))
        });
        let (mut games, engine): (Vec<_>, Vec<_>) =
            found.partition(|&(owner, at)| self.for_games(owner, at));
        games.extend(engine);
        games
    }

    fn for_games(&self, owner: usize, member: usize) -> bool {
        let owner = &self.defs[owner];
        owner.path.is_some() && owner.members[member].reach == Reach::Public
    }

    /// An item's path in its own crate.
    fn home(&self, def: &Def) -> String {
        let module = self.modules[def.module].path.join("::");
        if def.kind == "mod" {
            module
        } else {
            format!("{module}::{}", def.name)
        }
    }

    /// The path a game uses, else the item's own.
    fn path(&self, def: &Def) -> String {
        def.path.clone().unwrap_or_else(|| self.home(def))
    }

    /// `defs`, whole if there are few, then a line for each of `also`.
    fn shown(&self, defs: &[usize], also: &[usize]) -> String {
        let whole = defs.len() <= MOST_WHOLE;
        let shown = defs.iter().take(MOST_LISTED);
        let texts: Vec<String> = shown
            .map(|&def| {
                if whole {
                    self.whole(def)
                } else {
                    self.listed(def)
                }
            })
            .collect();
        let texts = texts.join(if whole { "\n\n" } else { "\n" });
        texts + &more(defs.len(), MOST_LISTED) + &self.also(also)
    }

    /// The engine's own items of a name that games' items have too.
    fn also(&self, defs: &[usize]) -> String {
        if defs.is_empty() {
            return String::new();
        }
        let listed = defs.iter().take(MOST_ALSO).map(|&def| {
            let def = &self.defs[def];
            format!("{} ({})", self.home(def), def.kind)
        });
        let listed = listed.collect::<Vec<_>>().join(", ");
        let more = more(defs.len(), MOST_ALSO).replace('\n', ", ");
        format!("\n\nAlso in the engine: {listed}{more}")
    }

    /// Where the macro that makes `path`, in `module`, declares it: its members are in the source.
    fn shown_made(&self, path: &str, module: usize) -> String {
        let file = &self.modules[module].file;
        let source = fs::read_to_string(file).unwrap_or_default();
        let lines: Vec<&str> = source.lines().collect();
        let name = path.rsplit("::").next().unwrap_or(path);
        let line = (["enum", "struct", "trait", "fn", "const", "type"].iter())
            .find_map(|kind| declaration(&lines, &format!("{kind} {name}")));
        let place = shown_place(file, line.unwrap_or(1));
        format!(
            "{path}\n{place}\n\nA macro makes it, which `gg api` doesn't expand: read it there."
        )
    }

    fn listed(&self, def: usize) -> String {
        let def = &self.defs[def];
        let head = format!("{} ({}, {})", self.path(def), def.kind, self.place(def));
        noted(&head, &def.docs)
    }

    /// Where `def` is declared, as an editor opens it.
    fn place(&self, def: &Def) -> String {
        shown_place(&self.modules[def.module].file, def.line)
    }

    /// An item with its docs, its members and what it implements.
    fn whole(&self, at: usize) -> String {
        let def = &self.defs[at];
        let mut text = self.path(def);
        let notes = [
            (def.prelude, "in the prelude"),
            (def.path.is_none(), "not in the games' API"),
            (def.dev, "needs the `dev` feature"),
        ];
        for (_, note) in notes.iter().filter(|(on, _)| *on) {
            text += &format!(", {note}");
        }
        text += &format!("\n{}\n", self.place(def));
        if !def.docs.trim().is_empty() {
            text += &format!("\n{}\n", unlinked(def.docs.trim()));
        }
        if def.kind == "mod" {
            text += &self.held(def.module);
            return text.trim_end().to_owned();
        }
        text += &format!("\n{}\n", def.head);
        let games = def.path.is_some();
        for member in &def.members {
            let shown = if games {
                member.reach == Reach::Public
            } else {
                member.reach != Reach::Private
            };
            if shown {
                text += &format!("  {}\n", noted(&member.head, &member.docs));
            }
        }
        if def.closed {
            text += "  and private fields\n";
        }
        let traits: Vec<&str> = (def.traits.iter())
            .map(String::as_str)
            .filter(|of| !PLAIN.contains(of))
            .collect();
        if !traits.is_empty() {
            text += &format!("implements {}\n", traits.join(", "));
        }
        text.trim_end().to_owned()
    }

    /// What `module` holds that isn't private to it, a line each.
    fn held(&self, module: usize) -> String {
        let home = &self.modules[module];
        let children = home
            .children
            .iter()
            .map(|&(_, child)| self.modules[child].def);
        let defs = home.defs.iter().copied().chain(children);
        let mut text = String::new();
        for def in defs.map(|def| &self.defs[def]) {
            if def.reach != Reach::Private {
                let head = match def.path {
                    Some(_) => def.head.clone(),
                    None => format!("{} (engine)", def.head),
                };
                text += &format!("\n  {}", noted(&head, &def.docs));
            }
        }
        text
    }

    /// `members`, whole if there are few.
    fn shown_members(&self, members: &[(usize, usize)], also: &[usize]) -> String {
        let games = (members.iter())
            .take_while(|&&(owner, at)| self.for_games(owner, at))
            .count();
        let shown = if games == 0 {
            members
        } else {
            &members[..games]
        };
        if shown.len() > MOST_WHOLE {
            let lines: Vec<String> = (shown.iter().take(MOST_LISTED))
                .map(|&(owner, at)| self.member_line(owner, at))
                .collect();
            return lines.join("\n") + &more(shown.len(), MOST_LISTED) + &self.also(also);
        }
        let whole = shown.iter().map(|&(owner, at)| {
            let def = &self.defs[owner];
            let member = &def.members[at];
            let mut text = format!("{}::{}\n{}\n", self.path(def), member.name, {
                self.member_place(def, member)
            });
            if !member.docs.trim().is_empty() {
                text += &format!("\n{}\n", unlinked(member.docs.trim()));
            }
            text + &format!("\n{}", member.head.trim())
        });
        whole.collect::<Vec<_>>().join("\n\n") + &self.also(also)
    }

    fn member_line(&self, owner: usize, at: usize) -> String {
        let def = &self.defs[owner];
        let member = &def.members[at];
        let head = format!("{}: {}", self.path(def), member.head.trim());
        noted(&head, &member.docs)
    }

    /// Where `member` of `def` is declared.
    fn member_place(&self, def: &Def, member: &Member) -> String {
        if let Some((module, line)) = member.at {
            return shown_place(&self.modules[module].file, line);
        }
        let file = &self.modules[def.module].file;
        let source = fs::read_to_string(file).unwrap_or_default();
        let lines: Vec<&str> = source.lines().collect();
        // The type's own line may hold the name too, as `struct Shake { shake: f32 }` doesn't.
        let from = def.line.min(lines.len());
        let line = declaration(&lines[from..], &member.name).map_or(def.line, |line| from + line);
        shown_place(file, line)
    }

    /// What games can use that matches `asked`, by the first of these to find any:
    /// - its name holds `asked`;
    /// - its docs hold `asked`;
    /// - its name and docs have a word starting with each of `asked`'s;
    /// - its name holds a long word of `asked`.
    fn search(&self, asked: &str) -> Option<String> {
        let name = plain(asked);
        let phrase = spaced(asked);
        let words: Vec<&str> = phrase.split(' ').collect();
        let ways: [Matches<'_>; 4] = [
            &|name_of, _| plain(name_of).contains(&name),
            &|name_of, docs| spaced(name_of).contains(&phrase) || spaced(docs).contains(&phrase),
            &|name_of, docs| {
                let text = spaced(name_of) + " " + &spaced(docs);
                let held: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).collect();
                (words.iter()).all(|word| held.iter().any(|has| has.starts_with(word)))
            },
            &|name_of, _| {
                let name = plain(name_of);
                words
                    .iter()
                    .any(|word| word.len() > 3 && name.contains(word))
            },
        ];
        let mut found = (ways.into_iter())
            .map(|way| self.matching(way))
            .find(|found| !found.is_empty())
            .unwrap_or_default();
        if found.is_empty() {
            return None;
        }
        let more = more(found.len(), MOST_LISTED);
        found.truncate(MOST_LISTED);
        let found = found.join("\n");
        Some(format!(
            "Nothing is named `{asked}`. These match it:\n{found}{more}"
        ))
    }

    /// A line for each item and member of the games' API that `matches`, by its name and docs.
    fn matching(&self, matches: Matches<'_>) -> Vec<String> {
        let mut lines = Vec::new();
        for (at, def) in self.defs.iter().enumerate() {
            if def.path.is_none() {
                continue;
            }
            if matches(&def.name, &def.docs) {
                let head = format!("{} ({})", self.path(def), def.kind);
                lines.push(noted(&head, &def.docs));
            }
            for (place, member) in def.members.iter().enumerate() {
                if member.reach == Reach::Public && matches(&member.name, &member.docs) {
                    lines.push(self.member_line(at, place));
                }
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An engine of two crates, whose items reach games as gg-engine's do.
    fn small(test: &str) -> (PathBuf, Source) {
        let root = std::env::temp_dir().join(format!("gg-api-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (path, text) in [
            (
                "gg-engine/src/lib.rs",
                r#"
                mod ship;
                mod events { made! { pub enum Key { A } } }
                pub use events::Key;
                pub use gg_world::crew::{self, Crew, Hidden, WorldCrew};
                pub use ship::{Ship, Sail as Canvas};
                pub use glam::Vec2;
                #[cfg(feature = "dev")]
                pub use ship::Chart;
                #[cfg(not(feature = "dev"))]
                pub struct Shipped;
                #[cfg(test)]
                mod tests { pub struct Tested; }
                pub mod prelude { pub use crate::{Ship, WorldCrew as _}; }
                "#,
            ),
            (
                "gg-engine/src/ship/mod.rs",
                r#"
                //! What sails.
                mod rig;
                pub use rig::Sail;
                /// A ship, which a [`Crew`](crate::Crew) sails.
                ///
                /// It floats.
                #[derive(Clone, Debug, Default2, Component)]
                pub struct Ship {
                    /// Knots.
                    ///
                    /// Never negative.
                    pub speed: f32,
                    pub names: &'static [&'static str],
                    hull: u32,
                }
                impl Default for Ship {
                    fn default() -> Self {
                        Self { speed: 4.0, names: &[], hull: 1 }
                    }
                }
                impl Ship {
                    /// Sails to a one-way port.
                    pub fn sail<'a, T: Into<Vec2>>(
                        &'a mut self,
                        to: impl FnOnce(&mut [u8], Option<Vec2>) -> T + 'a,
                    ) -> Option<&'a T> { None }
                    fn leak(&self) {}
                    pub(crate) fn bail(&self) {}
                }
                /// The sea's map.
                pub struct Chart;
                "#,
            ),
            (
                "gg-engine/src/ship/rig.rs",
                "/// Catches wind.\npub enum Sail { Square, Lateen { yard: f32 }, Jib(u8, u8) }",
            ),
            (
                "gg-world/src/lib.rs",
                "pub mod crew;\nmod pay;\n#[derive(Default)]\npub enum Rank { #[default] Hand }",
            ),
            (
                "gg-world/src/pay.rs",
                "use crate::crew::Crew;\nstruct Other;\nimpl Other {\n    fn pay(&self) {}\n}\n\
                 impl Crew {\n    /// Pays all.\n    #[cfg(feature = \"dev\")]\n    \
                 pub fn pay(&self) {}\n}",
            ),
            (
                "gg-world/src/crew.rs",
                r#"
                /// Who sails.
                pub struct Crew(pub u32);
                #[doc(hidden)]
                pub struct Hidden;
                pub trait WorldCrew: Sized {
                    /// Takes one on.
                    fn hire(&mut self);
                    fn fire(&mut self) {}
                }
                impl WorldCrew for Crew { fn hire(&mut self) {} }
                "#,
            ),
        ] {
            let path = root.join("crates").join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
            fs::write(path, text).expect("a file");
        }
        let source = Source::read(&root).expect("a source");
        (root, source)
    }

    #[test]
    fn an_item_is_named_as_games_name_it_with_what_they_can_use() {
        let (root, source) = small("items");
        let about = |name: &str| source.about(name).unwrap_or_default();

        let ship = about("Ship");
        let expected = "\
A ship, which a `Crew` sails.

It floats.

struct Ship
  speed: f32 = 4.0  // Knots. [..]
  names: &'static [&'static str] = &[]
  fn sail<'a, T: Into<Vec2>>(&'a mut self, to: impl FnOnce(&mut [u8], Option<Vec2>) -> T + 'a) \
-> Option<&'a T>  // Sails to a one-way port.
  and private fields
implements Default2, Component, Default";
        assert!(
            ship.starts_with("gg_engine::Ship, in the prelude\n"),
            "{ship}"
        );
        assert!(ship.ends_with(expected), "{ship}");
        assert!(ship.contains("mod.rs:9\n"), "{ship}");

        let sail = about("Canvas");
        assert!(sail.starts_with("gg_engine::Canvas\n"), "{sail}");
        for line in ["  Square\n", "  Lateen { yard: f32 }\n", "  Jib(u8, u8)"] {
            assert!(sail.contains(line), "{sail}");
        }
        assert!(about("Chart").contains("needs the `dev` feature"));
        assert!(about("Hidden").contains("not in the games' API"));
        assert_eq!(
            about("Vec2"),
            "gg_engine::Vec2 is another library's: glam::Vec2"
        );
        assert!(
            about("Key").contains("A macro makes it"),
            "{}",
            about("Key")
        );
        for gone in ["Shipped", "Tested"] {
            assert_eq!(source.about(gone), None, "{gone}");
        }

        fs::remove_dir_all(root).expect("removed");
    }

    #[test]
    fn a_member_is_found_by_its_type_its_trait_or_its_name() {
        let (root, source) = small("members");
        for name in [
            "Ship::sail",
            "Ship.sail()",
            "gg_engine::ship::Ship::sail",
            "sail",
        ] {
            let sail = source.about(name).unwrap_or_default();
            assert!(
                sail.starts_with("gg_engine::Ship::sail\n"),
                "{name}: {sail}"
            );
        }
        for name in ["Crew::hire", "WorldCrew::hire", "hire"] {
            let hire = source.about(name).unwrap_or_default();
            assert!(
                hire.starts_with("gg_engine::WorldCrew::hire\n"),
                "{name}: {hire}"
            );
            assert!(
                hire.ends_with("Takes one on.\n\nfn hire(&mut self)"),
                "{hire}"
            );
        }
        // Its `impl` is in another file than its type, below another type's method of its name.
        let pay = source.about("Crew::pay").unwrap_or_default();
        assert!(pay.contains("pay.rs:9\n"), "{pay}");
        assert!(pay.contains("Needs the `dev` feature. Pays all."), "{pay}");
        let rank = source.about("Rank").unwrap_or_default();
        assert!(rank.contains("  Hand  // The default."), "{rank}");
        let found = source.about("one way").unwrap_or_default();
        assert!(found.contains("\ngg_engine::Ship: fn sail"), "{found}");
        let answer = source.answer(&["Ship".to_owned(), "submarine".to_owned()]);
        assert_eq!(answer.missing, ["submarine"]);
        let index = source.answer(&[]).text;
        assert!(
            index.contains("\ngg_world::crew: Crew, WorldCrew"),
            "{index}"
        );
        fs::remove_dir_all(root).expect("removed");
    }

    #[test]
    fn declarations_are_spaced_as_rustfmt_spaces_them() {
        for line in [
            "fn a<T: ?Sized + 'static>(&mut self, x: &'a [T; 2]) -> impl Iterator<Item = &T> + '_",
            "fn b(f: &mut dyn FnMut(&str, (u8, i8)) -> bool, c: fn(u8) -> !) -> Box<dyn Any>",
            "fn c<F>(f: F) where F: for<'a> Fn(&'a mut [u8]) -> Option<Vec<&'a u8>>",
            "unsafe fn d(at: *const u8, of: <T as Trait>::Kind)",
        ] {
            let parsed: syn::Signature = syn::parse_str(line).expect("a signature");
            assert_eq!(text(&parsed), line);
        }
        for line in [
            "Vec3::new(-1.0, 0.0, 2.0 * PI)",
            "Some(\"a b\".to_owned())",
            "0.0..=1.0",
            "vec![Self::A, !B]",
            "&[]",
            "(1,)",
        ] {
            let parsed: Expr = syn::parse_str(line).expect("an expression");
            assert_eq!(text(&parsed), line);
        }
    }

    /// A `pub use` the reader can't follow would leave an item out in silence.
    #[test]
    fn every_name_gg_engine_exports_is_found() {
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let source = Source::read(&engine).expect("the engine's source");
        assert_eq!(source.unread, []);
        let made: Vec<&str> = source.made.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(made, ["gg_engine::Key", "gg_engine::prelude::Key"]);
        let theirs: HashSet<&str> = (source.outside.iter())
            .filter_map(|(_, from)| from.split("::").next())
            .collect();
        assert_eq!(theirs, HashSet::from(["egui", "glam", "libm", "tracing"]));
    }
}
