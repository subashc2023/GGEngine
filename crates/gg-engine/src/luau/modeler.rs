//! `.model` files: Luau that makes a model of shapes, bones and clips, or a set of pieces that join
//! (gg-model).
//!
//! A file is run once, in a VM of its own, and returns the model. It reaches no world: its `gg`
//! holds what makes shapes, and `require` gives it modules beside it. So the same text gives the
//! same model everywhere, and a mistake in it is an error that names its line.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gg_core::math::{Vec2, Vec3, Vec3Swizzles as _, Vec4, hex, linear_to_srgb};
use gg_model::{
    Axis, Blades, Clip, GIVEN, Joining, Key, Leaves, Lot, MOST_PIECES, Model, Named, Noise, On,
    Part, Pattern, Pieces, Pose, Rig, Set, Shape, Shows, Strewn, Surface, curve, outline_curve,
    toward,
};
use mlua::{
    AnyUserData, Lua, LuaOptions, MetaMethod, StdLib, Table, UserData, UserDataMethods,
    Value as Lua_, Variadic, VmState,
};

use super::host::{REMOVED, exact_math};
use super::{compile, hooks, modules};

/// What a file's text is read against.
#[derive(Clone, Debug, Default)]
pub(crate) struct Given {
    /// Colors a file names, linear RGB: a look's palette.
    pub(crate) palette: BTreeMap<String, Vec3>,
}

/// What a file returned.
pub(crate) enum Made {
    Model(Model),
    Set(Set),
}

/// A model as its file made it.
pub(crate) struct Ran {
    pub(crate) made: Made,
    /// The files it took, its own first.
    pub(crate) files: Vec<PathBuf>,
    /// What it printed, a line each.
    pub(crate) printed: Vec<String>,
}

impl Ran {
    /// The file and line that a shape's or a finding's `line` stands for.
    pub(crate) fn place(&self, line: u32) -> (&Path, u32) {
        let line = line & !GIVEN;
        let file = self.files.get((line >> LINES) as usize);
        (file.unwrap_or(&self.files[0]), line & ((1 << LINES) - 1))
    }
}

/// The bits of a shape's line below its file's number. [`GIVEN`] is above both.
const LINES: u32 = 20;

/// The most lines kept of what a file prints.
const MOST_PRINTED: usize = 60;

/// The most calls, returns and loop turns a file takes: far more than any model needs, a second or
/// so of them.
const MOST_TURNS: u64 = 20_000_000;

/// The most memory its VM holds.
const MEMORY: usize = 256 << 20;

/// The most shapes a repeat makes, or points an outline holds.
const MOST_MADE: u32 = 4096;

/// What went wrong, for the artist.
type Told<T> = Result<T, String>;

/// What the VM's functions share.
struct Room {
    palette: BTreeMap<String, Vec3>,
    /// The files run, by the number a line carries, and those running, innermost last.
    files: Vec<PathBuf>,
    running: Vec<usize>,
    /// What each module gave.
    modules: BTreeMap<PathBuf, Lua_>,
    /// The ground of the set's piece being made.
    lot: Option<Lot>,
    /// What it printed so far.
    printed: Vec<String>,
}

/// A [`Shape`] as a file holds it.
struct Form(Shape);

/// A [`Part`] as a file holds it: a shape with a step of its own, or what grows on one.
struct Piece(Part);

/// A [`Pattern`] as a file holds it.
struct Lay(Pattern);

/// A [`Set`] as a file holds it.
struct Several(Set);

/// Runs `text`, the model file at `path`, reading modules through `read_file`.
///
/// The error is the artist's to mend, and starts with a file and line where one is known.
pub(crate) fn run(
    path: &Path,
    text: &str,
    given: Given,
    read_file: impl Fn(&Path) -> io::Result<String> + Send + 'static,
) -> Result<Ran, String> {
    let vm = |error: mlua::Error| format!("Luau can't start: {error}");
    let lua = machine(read_file).map_err(vm)?;
    lua.set_app_data(Room {
        palette: given.palette,
        files: Vec::new(),
        running: Vec::new(),
        modules: BTreeMap::new(),
        lot: None,
        printed: Vec::new(),
    });
    let value = chunk(&lua, path, text).map_err(|error| said(&error))?;
    let set = match &value {
        Lua_::UserData(data) => data.borrow::<Several>().ok().map(|set| set.0.clone()),
        _ => None,
    };
    let made = match set {
        Some(set) => Made::Set(set),
        None => {
            let model = model(&lua, &value).map_err(|why| format!("{}: {why}", name_of(path)))?;
            Made::Model(model)
        }
    };
    let room = lua.remove_app_data::<Room>().expect("set above");
    Ok(Ran {
        made,
        files: room.files,
        printed: room.printed,
    })
}

/// A VM for one model file.
fn machine(read_file: impl Fn(&Path) -> io::Result<String> + Send + 'static) -> mlua::Result<Lua> {
    let libs =
        StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::BIT | StdLib::MATH | StdLib::VECTOR;
    let lua = Lua::new_with(libs, LuaOptions::default())?;
    lua.set_memory_limit(MEMORY)?;
    lua.set_compiler(compile::compiler());
    let globals = lua.globals();
    for name in REMOVED {
        globals.raw_remove(name)?;
    }
    let math: Table = globals.raw_get("math")?;
    exact_math(&lua, &math)?;
    math.raw_set(
        "pow",
        lua.create_function(|_, (x, y): (f64, f64)| Ok(hooks::gg_luau_pow(x, y)))?,
    )?;
    // Luau seeds it by the clock, and a model must come out the same.
    math.get::<mlua::Function>("randomseed")?.call::<()>(1)?;

    let gg = lua.create_table()?;
    for &(name, make) in MAKERS {
        let make = move |lua: &Lua, values: Variadic<Lua_>| {
            let mut args = Args::new(lua, name, values);
            let made = make(&mut args);
            told(lua, made.and_then(|shape| args.done(Form(shape))))
        };
        gg.raw_set(name, lua.create_function(make)?)?;
    }
    for &(name, make) in PATTERNS {
        let make = move |lua: &Lua, values: Variadic<Lua_>| {
            let mut args = Args::new(lua, name, values);
            let made = make(&mut args);
            told(lua, made.and_then(|pattern| args.done(Lay(pattern))))
        };
        gg.raw_set(name, lua.create_function(make)?)?;
    }
    let mix =
        |lua: &Lua, values: Variadic<Lua_>| told(lua, mixed(&mut Args::new(lua, "mix", values)));
    gg.raw_set("mix", lua.create_function(mix)?)?;
    for &(name, make) in SETS {
        gg.raw_set(
            name,
            lua.create_function(move |lua, values| make(lua, name, values))?,
        )?;
    }
    for &(name, _) in BODIES {
        gg.raw_set(
            name,
            lua.create_function(move |lua, given: Lua_| body(lua, name, given))?,
        )?;
    }
    let names = lua.create_table()?;
    let missing = |lua: &Lua, (_, name): (Table, Lua_)| {
        let known: Vec<&str> = (MAKERS.iter().map(|(name, _)| *name))
            .chain(PATTERNS.iter().map(|(name, _)| *name))
            .chain(SETS.iter().map(|(name, _)| *name))
            .chain(BODIES.iter().map(|(name, _)| *name))
            .chain(["mix"])
            .collect();
        let name = name.to_string()?;
        let why = format!("a model's gg has no `{name}`: it has {}", known.join(", "));
        told::<()>(lua, Err(why))
    };
    names.raw_set("__index", lua.create_function(missing)?)?;
    gg.set_metatable(Some(names))?;
    gg.set_readonly(true);
    globals.raw_set("gg", gg)?;
    // For its artist, who gets what's printed with the rest of what the file made.
    let print = |lua: &Lua, values: Variadic<Lua_>| {
        let mut room = lua.app_data_mut::<Room>().expect("set by `run`");
        if room.printed.len() < MOST_PRINTED {
            let words = values.iter().map(|value| value.to_string());
            let line = words.collect::<mlua::Result<Vec<_>>>()?.join(" ");
            room.printed.push(line.chars().take(400).collect());
        }
        Ok(())
    };
    globals.raw_set("print", lua.create_function(print)?)?;
    // A misspelt name is nothing in Luau, and a list ends at the first nothing in it.
    let unset = |lua: &Lua, (_, name): (Table, Lua_)| {
        let why = format!("`{}` isn't set here: is it misspelt?", name.to_string()?);
        told::<()>(lua, Err(why))
    };
    let strict = lua.create_table()?;
    strict.raw_set("__index", lua.create_function(unset)?)?;
    globals.set_metatable(Some(strict))?;
    let require = move |lua: &Lua, spec: String| {
        let module = told(lua, asked_module(lua, &spec, &read_file))?;
        match module {
            Module::Ran(value) => Ok(value),
            Module::New(path, text) => {
                // Its errors say its own place.
                let value =
                    chunk(lua, &path, &text).map_err(|error| mlua::Error::runtime(said(&error)))?;
                let mut room = lua.app_data_mut::<Room>().expect("set by `run`");
                room.modules.insert(path, value.clone());
                Ok(value)
            }
        }
    };
    globals.raw_set("require", lua.create_function(require)?)?;
    lua.sandbox(true)?;
    let turns = Cell::new(0_u64);
    lua.set_interrupt(move |lua| {
        turns.set(turns.get() + 1);
        if turns.get() > MOST_TURNS {
            let why = "the file runs too long: does a loop never end?";
            return told(lua, Err(why.to_owned()));
        }
        Ok(VmState::Continue)
    });
    Ok(lua)
}

/// The bodies `gg` makes, and the Luau that makes each: its shapes, bones and clips.
const BODIES: &[(&str, &str)] = &[
    ("biped", include_str!("bodies/biped.luau")),
    ("quadruped", include_str!("bodies/quadruped.luau")),
    ("flyer", include_str!("bodies/flyer.luau")),
    ("crawler", include_str!("bodies/crawler.luau")),
    ("blob", include_str!("bodies/blob.luau")),
    ("serpent", include_str!("bodies/serpent.luau")),
];

/// What the bodies share.
const KIT: &str = include_str!("bodies/kit.luau");

/// What the sources of the engine's own Luau are called, before their names.
const OWN: &str = "gg:";

/// Makes body `name` as the table `given` says.
fn body(lua: &Lua, name: &'static str, given: Lua_) -> mlua::Result<Lua_> {
    let held = lua.named_registry_value::<Lua_>(name)?;
    let make = match held {
        Lua_::Function(make) => make,
        _ => {
            let load = |name: &str, text: &'static str| {
                let chunk = lua.load(text).set_name(format!("={OWN}{name}"));
                chunk.into_function()
            };
            let kit = match lua.named_registry_value::<Lua_>("kit")? {
                Lua_::Nil => {
                    let fail = |lua: &Lua, why: String| told::<()>(lua, Err(why));
                    let kit: Lua_ = load("kit", KIT)?.call(lua.create_function(fail)?)?;
                    lua.set_named_registry_value("kit", &kit)?;
                    kit
                }
                kit => kit,
            };
            let text = BODIES.iter().find(|(known, _)| *known == name);
            let text = text.expect("one of the bodies").1;
            let make: mlua::Function = load(name, text)?.call(kit)?;
            lua.set_named_registry_value(name, &make)?;
            make
        }
    };
    make.call(given)
}

/// Runs the chunk `text` of the file at `path`, and gives what it returns.
fn chunk(lua: &Lua, path: &Path, text: &str) -> mlua::Result<Lua_> {
    let index = {
        let mut room = lua.app_data_mut::<Room>().expect("set by `run`");
        let known = room.files.iter().position(|file| file == path);
        let index = known.unwrap_or_else(|| {
            room.files.push(path.to_path_buf());
            room.files.len() - 1
        });
        room.running.push(index);
        index
    };
    // Luau takes `=NAME` as it is, not as the text itself.
    let ran = lua
        .load(text)
        .set_name(format!("={}", name_of(path)))
        .eval();
    let mut room = lua.app_data_mut::<Room>().expect("set by `run`");
    let left = room.running.pop();
    debug_assert_eq!(left, Some(index));
    ran
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// A module that a file requires: what it gave, or its text to run.
enum Module {
    Ran(Lua_),
    New(PathBuf, String),
}

/// The module that `spec` names, beside the file that asks.
fn asked_module(
    lua: &Lua,
    spec: &str,
    read_file: &impl Fn(&Path) -> io::Result<String>,
) -> Told<Module> {
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return Err(format!(
            "`require` takes a path from this file's folder, starting `./` or `../`, as \
             `./palette`, not `{spec}`"
        ));
    }
    let room = lua.app_data_ref::<Room>().expect("set by `run`");
    let from = &room.files[*room
        .running
        .last()
        .ok_or("`require` runs as a file loads")?];
    let path = modules::path_of(from, spec);
    if let Some(value) = room.modules.get(&path) {
        return Ok(Module::Ran(value.clone()));
    }
    if room.running.iter().any(|&at| room.files[at] == path) {
        return Err(format!("`{spec}` requires this file, which requires it"));
    }
    let text = read_file(&path);
    let text = text.map_err(|error| format!("can't read {}: {error}", path.display()))?;
    Ok(Module::New(path, text))
}

/// `result`, its error with the line that asked.
fn told<T>(lua: &Lua, result: Told<T>) -> mlua::Result<T> {
    result.map_err(|why| at_line(lua, &why))
}

fn at_line(lua: &Lua, why: &str) -> mlua::Error {
    match asked(lua) {
        Some((file, line, _)) => mlua::Error::runtime(format!("{file}:{line}: {why}")),
        None => mlua::Error::runtime(why),
    }
}

/// The file and line that called the function running, past mlua's own and the engine's, and whether
/// any of the engine's was passed.
fn asked(lua: &Lua) -> Option<(String, usize, bool)> {
    let mut own = false;
    (0..40).find_map(|level| {
        lua.inspect_stack(level, |debug| {
            let source = debug.source().short_src?.into_owned();
            let line = debug.current_line().filter(|&line| line > 0)?;
            if source.starts_with(OWN) {
                own = true;
                return None;
            }
            (!source.starts_with("__mlua")).then_some((source, line, own))
        })?
    })
}

/// What an error says, without Rust's and Luau's own traces.
fn said(error: &mlua::Error) -> String {
    let mut error = error;
    while let mlua::Error::CallbackError { cause, .. } = error {
        error = cause;
    }
    let text = match error {
        mlua::Error::RuntimeError(text) => text.clone(),
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        mlua::Error::MemoryError(_) => "the file takes too much memory".to_owned(),
        other => other.to_string(),
    };
    let first = text.split("\nstack traceback").next().unwrap_or(&text);
    first.trim().to_owned()
}

/// The number of the line that called the function running, with its file's. A shape that a body
/// made has [`GIVEN`] too.
fn line(lua: &Lua) -> u32 {
    let (source, line, own) = asked(lua).unwrap_or_default();
    let room = lua.app_data_ref::<Room>().expect("set by `run`");
    // A module's function runs after its file did.
    let file = room.files.iter().position(|file| name_of(file) == source);
    let file = file.or(room.running.last().copied()).unwrap_or(0) as u32;
    let line = file << LINES | (line as u32).min((1 << LINES) - 1);
    if own { line | GIVEN } else { line }
}

/// What a function was given, taken one at a time.
struct Args<'a> {
    lua: &'a Lua,
    /// The function's name, which its errors start with.
    called: &'a str,
    values: std::vec::IntoIter<Lua_>,
}

impl<'a> Args<'a> {
    fn new(lua: &'a Lua, called: &'a str, values: Variadic<Lua_>) -> Self {
        let values: Vec<Lua_> = values.into_iter().collect();
        Self {
            lua,
            called,
            values: values.into_iter(),
        }
    }

    fn take(&mut self) -> Lua_ {
        self.values.next().unwrap_or(Lua_::Nil)
    }

    fn told<T>(&self, what: &str, result: Told<T>) -> Told<T> {
        result.map_err(|why| format!("{}'s {what} {why}", self.called))
    }

    fn point(&mut self, what: &str) -> Told<Vec3> {
        let value = self.take();
        self.told(what, point(&value))
    }

    fn point_or(&mut self, what: &str, other: Vec3) -> Told<Vec3> {
        match self.take() {
            Lua_::Nil => Ok(other),
            value => self.told(what, point(&value)),
        }
    }

    fn number(&mut self, what: &str) -> Told<f32> {
        let value = self.take();
        self.told(what, number(&value))
    }

    fn number_or(&mut self, what: &str, other: f32) -> Told<f32> {
        match self.take() {
            Lua_::Nil => Ok(other),
            value => self.told(what, number(&value)),
        }
    }

    /// A length over 0.
    fn length(&mut self, what: &str) -> Told<f32> {
        let value = self.take();
        self.told(what, length(&value))
    }

    fn length_or(&mut self, what: &str, other: f32) -> Told<f32> {
        match self.take() {
            Lua_::Nil => Ok(other),
            value => self.told(what, length(&value)),
        }
    }

    fn count(&mut self, what: &str) -> Told<u32> {
        let value = self.take();
        self.told(what, count(&value))
    }

    fn color(&mut self, what: &str) -> Told<Vec3> {
        let value = self.take();
        let color = color(self.lua, &value);
        self.told(what, color)
    }

    fn axis_or(&mut self, other: Axis) -> Told<Axis> {
        match self.take() {
            Lua_::Nil => Ok(other),
            value => self.told("axis", axis(&value)),
        }
    }

    fn shape(&mut self, what: &str) -> Told<Shape> {
        let value = self.take();
        self.told(what, shape(&value))
    }

    fn pattern(&mut self) -> Told<Pattern> {
        let value = self.take();
        let found = match &value {
            Lua_::UserData(data) => data.borrow::<Lay>().ok().map(|lay| lay.0),
            _ => None,
        };
        found.ok_or_else(|| {
            let made = "is what gg.blocks, gg.cells or gg.bands makes";
            format!("{}'s pattern {made}, not {}", self.called, kind(&value))
        })
    }

    /// Its last table, whose names are among `known`.
    fn options(&mut self, known: &'static [&'static str]) -> Told<Options<'a>> {
        let value = self.take();
        let table = match value {
            Lua_::Nil => None,
            Lua_::Table(table) => Some(table),
            value => {
                let names = known.join(", ");
                let kind = kind(&value);
                return Err(format!(
                    "{}'s options are a table, with any of {names}, not {kind}",
                    self.called
                ));
            }
        };
        let options = Options {
            lua: self.lua,
            called: self.called.to_owned(),
            table,
        };
        options.only(known)?;
        Ok(options)
    }

    /// Noise of `scale` with a table's other settings.
    fn noise(&mut self, scale: f32) -> Told<Noise> {
        let options = self.options(&["seed", "octaves", "period", "drawn", "axis"])?;
        let drawn = options.number("drawn")?.map(|times| {
            let axis = options.get("axis", axis)?;
            if times <= 0.0 {
                return Err(format!("{}'s drawn is over 0", self.called));
            }
            Ok::<_, String>((axis.unwrap_or(Axis::Z), times))
        });
        Ok(Noise {
            scale,
            seed: options.get("seed", count)?.unwrap_or(0),
            octaves: options.get("octaves", count)?.unwrap_or(3).clamp(1, 8),
            period: options.get("period", length)?,
            drawn: drawn.transpose()?,
        })
    }

    /// Refuses what's left, which a wrong guess at the order leaves.
    fn done<T>(mut self, value: T) -> Told<T> {
        match self.values.next() {
            None | Some(Lua_::Nil) => Ok(value),
            Some(extra) => Err(format!(
                "{} takes nothing more after what it has, not {}",
                self.called,
                kind(&extra)
            )),
        }
    }
}

/// A table of named settings.
struct Options<'a> {
    lua: &'a Lua,
    called: String,
    table: Option<Table>,
}

impl Options<'_> {
    /// Refuses a name that isn't among `known`, as a misspelt one would do nothing.
    fn only(&self, known: &[&str]) -> Told<()> {
        let Some(table) = &self.table else {
            return Ok(());
        };
        for pair in table.pairs::<Lua_, Lua_>() {
            let name = pair.map_err(|error| said(&error))?.0;
            let named = match &name {
                Lua_::String(name) => known
                    .iter()
                    .any(|known| name.as_bytes() == known.as_bytes()),
                _ => false,
            };
            if !named {
                let name = name.to_string().unwrap_or_default();
                return Err(format!(
                    "{} has no `{name}`: it takes {}",
                    self.called,
                    known.join(", ")
                ));
            }
        }
        Ok(())
    }

    fn get<T>(&self, name: &str, read: impl Fn(&Lua_) -> Told<T>) -> Told<Option<T>> {
        let Some(table) = &self.table else {
            return Ok(None);
        };
        match table.raw_get::<Lua_>(name).map_err(|error| said(&error))? {
            Lua_::Nil => Ok(None),
            value => read(&value)
                .map(Some)
                .map_err(|why| format!("{}'s {name} {why}", self.called)),
        }
    }

    fn number(&self, name: &str) -> Told<Option<f32>> {
        self.get(name, number)
    }

    fn color(&self, name: &str) -> Told<Option<Vec3>> {
        self.get(name, |value| color(self.lua, value))
    }

    fn is(&self, name: &str) -> Told<Option<bool>> {
        self.get(name, |value| match value {
            Lua_::Boolean(is) => Ok(*is),
            other => Err(format!("is true or false, not {}", kind(other))),
        })
    }
}

/// What a value is, as an error names it.
fn kind(value: &Lua_) -> String {
    match value {
        Lua_::Nil => "nothing".to_owned(),
        Lua_::UserData(data) if data.is::<Form>() => "a shape".to_owned(),
        Lua_::UserData(data) if data.is::<Piece>() => "a part".to_owned(),
        Lua_::UserData(data) if data.is::<Lay>() => "a pattern".to_owned(),
        Lua_::UserData(data) if data.is::<Several>() => "a set".to_owned(),
        Lua_::String(text) => format!("\"{}\"", text.to_string_lossy()),
        Lua_::Integer(number) => number.to_string(),
        Lua_::Number(number) => number.to_string(),
        Lua_::Table(_) => "a table".to_owned(),
        other => format!("a {}", other.type_name()),
    }
}

fn number(value: &Lua_) -> Told<f32> {
    let number = match value {
        Lua_::Integer(number) => *number as f32,
        Lua_::Number(number) => *number as f32,
        other => return Err(format!("is a number, not {}", kind(other))),
    };
    if number.is_finite() {
        Ok(number)
    } else {
        Err(format!("is a finite number, not {number}"))
    }
}

fn length(value: &Lua_) -> Told<f32> {
    let length = number(value)?;
    if length > 0.0 {
        Ok(length)
    } else {
        Err(format!("is over 0, not {length}"))
    }
}

fn count(value: &Lua_) -> Told<u32> {
    let count = number(value)?;
    if count >= 0.0 && count == count.floor() && count < 4e9 {
        Ok(count as u32)
    } else {
        Err(format!("is a whole number, 0 or more, not {count}"))
    }
}

/// The numbers of a table, or of a Luau vector's first `count`.
fn numbers(value: &Lua_, least: usize, most: usize) -> Told<Vec<f32>> {
    let shown = match most {
        2 => "{x, y}",
        3 => "{x, y, z}",
        _ => "{x, y, z, radius}",
    };
    match value {
        Lua_::Vector(vector) => Ok([vector.x(), vector.y(), vector.z()][..most.min(3)].to_vec()),
        Lua_::Table(table) => {
            let held: Vec<Lua_> = (table.sequence_values().collect::<mlua::Result<_>>())
                .map_err(|error| said(&error))?;
            if held.len() < least || held.len() > most {
                return Err(format!("is {shown}, not {} numbers", held.len()));
            }
            held.iter()
                .map(|value| number(value).map_err(|why| format!("is {shown}: a part {why}")))
                .collect()
        }
        other => Err(format!("is {shown}, not {}", kind(other))),
    }
}

fn point(value: &Lua_) -> Told<Vec3> {
    let held = numbers(value, 3, 3)?;
    Ok(Vec3::new(held[0], held[1], held[2]))
}

fn flat(value: &Lua_) -> Told<Vec2> {
    let held = numbers(value, 2, 2)?;
    Ok(Vec2::new(held[0], held[1]))
}

fn axis(value: &Lua_) -> Told<Axis> {
    let text = match value {
        Lua_::String(text) => text.to_string_lossy(),
        _ => String::new(),
    };
    match text.as_str() {
        "x" => Ok(Axis::X),
        "y" => Ok(Axis::Y),
        "z" => Ok(Axis::Z),
        _ => Err(format!("is \"x\", \"y\" or \"z\", not {}", kind(value))),
    }
}

/// A color: `"#rrggbb"`, or a name in the look's palette.
fn color(lua: &Lua, value: &Lua_) -> Told<Vec3> {
    let Lua_::String(text) = value else {
        return Err(format!("is a color, as \"#c86432\", not {}", kind(value)));
    };
    let text = text.to_string_lossy();
    if text.starts_with('#') {
        let color = hex(&text).ok_or_else(|| format!("is \"#rrggbb\", not \"{text}\""))?;
        return Ok(color.truncate());
    }
    let room = lua.app_data_ref::<Room>().expect("set by `run`");
    room.palette.get(&text).copied().ok_or_else(|| {
        let known: Vec<&str> = room.palette.keys().map(String::as_str).collect();
        match known.is_empty() {
            true => format!("is \"#rrggbb\", not \"{text}\": no look gives this model names"),
            false => format!("isn't in the look's palette: it has {}", known.join(", ")),
        }
    })
}

fn shape(value: &Lua_) -> Told<Shape> {
    let form = match value {
        Lua_::UserData(data) => data.borrow::<Form>().ok(),
        _ => None,
    };
    let form = form.ok_or_else(|| format!("is a shape, not {}", kind(value)))?;
    Ok(form.0.clone())
}

/// A list of points that `read` reads, from `least` of them.
fn points<T>(value: &Lua_, least: usize, read: impl Fn(&Lua_) -> Told<T>) -> Told<Vec<T>> {
    let Lua_::Table(table) = value else {
        return Err(format!("are a list of points, not {}", kind(value)));
    };
    let held: Vec<Lua_> =
        (table.sequence_values().collect::<mlua::Result<_>>()).map_err(|error| said(&error))?;
    if held.len() < least || held.len() > MOST_MADE as usize {
        return Err(format!("are {least} or more, not {}", held.len()));
    }
    (held.iter().enumerate())
        .map(|(at, value)| {
            read(value).map_err(|why| format!("are points: number {} {why}", at + 1))
        })
        .collect()
}

/// `gg.mix(a, b, t)`: the color `t` of the way from `a` to `b`, as `"#rrggbb"`.
fn mixed(args: &mut Args<'_>) -> Told<String> {
    let (a, b) = (args.color("first color")?, args.color("second color")?);
    let t = args.number_or("share", 0.5)?.clamp(0.0, 1.0);
    let byte = |value: f32| (linear_to_srgb(value.clamp(0.0, 1.0)) * 255.0).round() as u8;
    let [r, g, b] = (a + (b - a) * t).to_array().map(byte);
    Ok(format!("#{r:02x}{g:02x}{b:02x}"))
}

type Make<T> = fn(&mut Args<'_>) -> Told<T>;

/// How a box's edges are rounded unless it says: a little, as real edges are.
fn eased(size: Vec3) -> f32 {
    (size.min_element() * 0.12).min(0.02)
}

/// What makes shapes.
const MAKERS: &[(&str, Make<Shape>)] = &[
    ("sphere", |args| {
        let (at, radius) = (args.point("place")?, args.length("radius")?);
        Ok(Shape::sphere(at, radius, line(args.lua)))
    }),
    ("ellipsoid", |args| {
        let (at, radii) = (args.point("place")?, args.point("radii")?);
        over(args, "radii", radii)?;
        Ok(Shape::ellipsoid(at, radii, line(args.lua)))
    }),
    ("box", |args| {
        let (at, size) = (args.point("place")?, args.point("size")?);
        over(args, "size", size)?;
        let rounded = args.number_or("rounding", eased(size))?;
        Ok(Shape::block(at, size, rounded, line(args.lua)))
    }),
    ("capsule", |args| {
        let (a, b) = (args.point("start")?, args.point("end")?);
        let radius = args.length("radius")?;
        let end = args.number_or("end's radius", radius)?.max(0.0);
        let limb = [a.extend(radius), b.extend(end)];
        Ok(Shape::tube(&limb, line(args.lua)))
    }),
    ("cylinder", |args| {
        let (a, b) = (args.point("start")?, args.point("end")?);
        if (b - a).length() < 1e-5 {
            return Err("cylinder's start and end are one place".to_owned());
        }
        let radius = args.length("radius")?;
        let end = args.number_or("end's radius", radius)?.max(0.0);
        let rounded = args.number_or("rounding", eased(Vec3::splat(radius.max(end))))?;
        let radii = Vec2::new(radius, end);
        Ok(Shape::cylinder(a, b, radii, rounded, line(args.lua)))
    }),
    ("tube", |args| {
        let value = args.take();
        let read = |value: &Lua_| {
            let held = numbers(value, 4, 4)?;
            if held[3] < 0.0 {
                return Err(format!("has a radius of 0 or more, not {}", held[3]));
            }
            Ok(Vec4::new(held[0], held[1], held[2], held[3]))
        };
        let points = args.told("points", points(&value, 2, read))?;
        let options = args.options(&["smooth"])?;
        let points = match options.is("smooth")?.unwrap_or(true) {
            true => curve(&points),
            false => points,
        };
        Ok(Shape::tube(&points, line(args.lua)))
    }),
    ("torus", |args| {
        let at = args.point("place")?;
        let (radius, thick) = (args.length("radius")?, args.length("thickness")?);
        let axis = args.axis_or(Axis::Z)?;
        Ok(Shape::torus(at, radius, thick, axis, line(args.lua)))
    }),
    ("lathe", |args| {
        let at = args.point("place")?;
        let value = args.take();
        let outline = args.told("outline", points(&value, 3, flat))?;
        let options = args.options(&["rounded", "smooth"])?;
        let outline = match options.is("smooth")?.unwrap_or(false) {
            true => outline_curve(&outline),
            false => outline,
        };
        if outline.iter().all(|point| point.x <= 0.0) {
            return Err("lathe's outline has no point with a radius over 0".to_owned());
        }
        let outline = outline.into_iter().map(|p| Vec2::new(p.x.max(0.0), p.y));
        let rounded = options.number("rounded")?.unwrap_or(0.0).max(0.0);
        Ok(Shape::lathe(at, outline.collect(), rounded, line(args.lua)))
    }),
    ("slab", |args| {
        let at = args.point("place")?;
        let value = args.take();
        let outline = args.told("outline", points(&value, 3, flat))?;
        let thick = args.length("thickness")?;
        let options = args.options(&["axis", "bevel", "rounded", "smooth"])?;
        let outline = match options.is("smooth")?.unwrap_or(false) {
            true => outline_curve(&outline),
            false => outline,
        };
        Ok(Shape::slab(
            at,
            outline,
            thick,
            options.number("bevel")?.unwrap_or(0.0).max(0.0),
            options.number("rounded")?.unwrap_or(0.0),
            options.get("axis", axis)?.unwrap_or(Axis::Y),
            line(args.lua),
        ))
    }),
    ("apart", |args| {
        let value = args.take();
        Ok(Shape::apart(args.told("shapes", points(&value, 1, shape))?))
    }),
    ("join", |args| {
        let value = args.take();
        let shapes = args.told("shapes", points(&value, 1, shape))?;
        let reach = args.number_or("reach", 0.0)?;
        if reach <= 0.0 {
            return Ok(Shape::any(shapes));
        }
        let mut shapes = shapes.into_iter();
        let first = shapes.next().expect("one or more");
        Ok(shapes.fold(first, |all, shape| all.blend(&shape, reach)))
    }),
    ("inside", |args| {
        let by = args.number("distance")?;
        Ok(lot(args)?.inside(by, line(args.lua)))
    }),
    ("top", |args| {
        let deep = args.length("depth")?;
        let ragged = args.number_or("raggedness", 0.5)?.clamp(0.0, 1.0);
        Ok(lot(args)?.top(deep, ragged, line(args.lua)))
    }),
];

/// The ground of the piece being made.
fn lot(args: &Args<'_>) -> Told<Lot> {
    let room = args.lua.app_data_ref::<Room>().expect("set by `run`");
    room.lot.ok_or_else(|| {
        format!(
            "{} is for the function that makes a piece of gg.ground, gg.cliff or gg.ledge",
            args.called
        )
    })
}

fn over(args: &Args<'_>, what: &str, size: Vec3) -> Told<()> {
    if size.min_element() > 0.0 {
        return Ok(());
    }
    Err(format!(
        "{}'s {what} are each over 0, not {size}",
        args.called
    ))
}

/// What makes patterns.
const PATTERNS: &[(&str, Make<Pattern>)] = &[
    ("blocks", |args| {
        let size = args.point("size")?;
        over(args, "size", size)?;
        let gap = args.length("gap")?;
        let seed = args.number_or("seed", 0.0)?.max(0.0) as u32;
        let up = match args.take() {
            Lua_::Nil => None,
            value => Some(args.told("axis", axis(&value))?),
        };
        Ok(Pattern::new(Pieces::Blocks { size, up }, gap, seed))
    }),
    ("cells", |args| {
        let (size, gap) = (args.length("size")?, args.length("gap")?);
        let seed = args.number_or("seed", 0.0)?.max(0.0) as u32;
        Ok(Pattern::new(Pieces::Cells(size), gap, seed))
    }),
    ("bands", |args| {
        let (width, gap) = (args.length("width")?, args.length("gap")?);
        let axis = args.axis_or(Axis::Z)?;
        let seed = args.number_or("seed", 0.0)?.max(0.0) as u32;
        Ok(Pattern::new(Pieces::Bands(axis, width), gap, seed))
    }),
];

type Change = fn(&Shape, &mut Args<'_>) -> Told<Shape>;

/// What a shape's methods give another of.
const METHODS: &[(&str, Change)] = &[
    ("blend", |shape, args| {
        let other = args.shape("other")?;
        Ok(shape.blend(&other, args.number_or("reach", 0.05)?))
    }),
    ("cut", |shape, args| {
        let other = args.shape("other")?;
        Ok(shape.cut(&other, args.number_or("reach", 0.0)?))
    }),
    ("meet", |shape, args| {
        let other = args.shape("other")?;
        Ok(shape.meet(&other, args.number_or("reach", 0.0)?))
    }),
    ("grown", |shape, args| {
        Ok(shape.grown(args.number("amount")?))
    }),
    ("hollow", |shape, args| {
        Ok(shape.hollow(args.length("thickness")?))
    }),
    ("above", |shape, args| {
        let (from, reach) = (args.number("height")?, args.number_or("reach", 0.0)?);
        Ok(level(shape, from, reach, false, line(args.lua)))
    }),
    ("below", |shape, args| {
        let (to, reach) = (args.number("height")?, args.number_or("reach", 0.0)?);
        Ok(level(shape, to, reach, true, line(args.lua)))
    }),
    ("moved", |shape, args| Ok(shape.moved(args.point("way")?))),
    ("turned", |shape, args| {
        let axis = args.axis_or(Axis::Z)?;
        let degrees = args.number("degrees")?;
        Ok(shape.turned(axis, degrees, args.point_or("middle", Vec3::ZERO)?))
    }),
    ("scaled", |shape, args| {
        let value = args.take();
        let by = match &value {
            Lua_::Table(_) | Lua_::Vector(_) => args.told("size", point(&value))?,
            value => Vec3::splat(args.told("size", length(value))?),
        };
        over(args, "size", by)?;
        let from = match args.take() {
            Lua_::Nil => None,
            value => Some(args.told("middle", point(&value))?),
        };
        // From the origin, what's elsewhere goes off as it grows, which is seldom meant.
        let (low, high) = shape.bounds();
        let away = |axis: usize| by[axis] != 1.0 && (low[axis] > 0.0 || high[axis] < 0.0);
        if from.is_none() && !shape.is_nothing() && (0..3).any(away) {
            let [x, y, z] = ((low + high) / 2.0).to_array();
            return Err(format!(
                "scaled sizes it from the origin, which moves this too: say from where, such as its \
                 middle, {{{x:.2}, {y:.2}, {z:.2}}}"
            ));
        }
        Ok(shape.scaled(by, from.unwrap_or(Vec3::ZERO)))
    }),
    ("mirrored", |shape, args| {
        let axis = args.axis_or(Axis::X)?;
        let about = args.point_or("about", Vec3::ZERO)?;
        Ok(shape.moved(-about).mirrored(axis).moved(about))
    }),
    ("repeated", |shape, args| {
        let (step, count) = (args.point("step")?, args.count("count")?);
        few(args, count)?;
        Ok(shape.repeated(step, count))
    }),
    ("around", |shape, args| {
        let count = args.count("count")?;
        few(args, count)?;
        let axis = args.axis_or(Axis::Z)?;
        Ok(shape.around(count, axis, args.point_or("middle", Vec3::ZERO)?))
    }),
    ("twisted", |shape, args| {
        let degrees = args.number("degrees a metre")?;
        Ok(shape.twisted(degrees, args.point_or("middle", Vec3::ZERO)?.xy()))
    }),
    ("bumpy", |shape, args| {
        let amount = args.number_or("amount", 0.02)?;
        let scale = args.length_or("scale", 6.0)?;
        Ok(shape.bumpy(args.noise(scale)?, amount))
    }),
    ("carved", |shape, args| {
        let pattern = args.pattern()?;
        Ok(shape.carved(pattern, args.length("depth")?))
    }),
    ("paint", |shape, args| Ok(shape.paint(args.color("color")?))),
    ("fade", |shape, args| {
        let (start, end) = (args.number("start")?, args.number("end")?);
        if start == end {
            return Err("fade's start and end are one place".to_owned());
        }
        let color = args.color("color")?;
        Ok(shape.fade(args.axis_or(Axis::Z)?, start, end, color))
    }),
    ("spot", |shape, args| {
        let (other, color) = (args.shape("place")?, args.color("color")?);
        Ok(shape.spot(&other, color, args.number_or("softness", 0.01)?))
    }),
    ("facing", |shape, args| {
        let (way, color) = (args.point("way")?, args.color("color")?);
        let (start, end) = (args.number_or("start", 0.3)?, args.number_or("end", 0.8)?);
        if start == end {
            return Err("facing's start and end are one".to_owned());
        }
        Ok(shape.facing(way, color, start, end))
    }),
    ("mottled", |shape, args| {
        let amount = args.number_or("amount", 0.12)?;
        let scale = args.length_or("scale", 6.0)?;
        Ok(shape.mottled(args.noise(scale)?, amount))
    }),
    ("patched", |shape, args| {
        let color = args.color("color")?;
        let cover = args.number_or("cover", 0.5)?;
        let scale = args.length_or("scale", 3.0)?;
        let soft = args.number_or("softness", 0.2)?;
        Ok(shape.patched(args.noise(scale)?, color, cover, soft))
    }),
    ("lined", |shape, args| {
        let pattern = args.pattern()?;
        Ok(shape.lined(pattern, args.color("color")?))
    }),
    ("varied", |shape, args| {
        let pattern = args.pattern()?;
        Ok(shape.varied(pattern, args.number_or("amount", 0.15)?))
    }),
    ("hazed", |shape, args| {
        let color = args.color("color")?;
        Ok(shape.hazed(color, args.number_or("amount", 0.5)?))
    }),
    ("surface", |shape, args| {
        let options = args.options(&["rough", "metal", "glow", "glow_color", "tint"])?;
        let glow = options.number("glow")?.unwrap_or(0.0).max(0.0);
        let color = options.color("glow_color")?.unwrap_or(Vec3::ONE);
        let share = |name: &str, other: f32| {
            Ok::<_, String>(options.number(name)?.unwrap_or(other).clamp(0.0, 1.0))
        };
        Ok(shape.surface(Surface {
            roughness: share("rough", 0.7)?,
            metallic: share("metal", 0.0)?,
            glow: color * glow,
            tint: options.is("tint")?.unwrap_or(false),
        }))
    }),
    ("bone", |shape, args| {
        let value = args.take();
        let name = |value: &Lua_| match value {
            Lua_::String(name) => Ok(Arc::<str>::from(name.to_string_lossy())),
            other => Err(format!("is a bone's name, not {}", kind(other))),
        };
        let names = match &value {
            Lua_::Table(_) => args.told("names", points(&value, 1, name))?,
            value => vec![args.told("name", name(value))?],
        };
        Ok(shape.bone(names, args.number_or("softness", 0.12)?))
    }),
    ("strewn", |shape, args| {
        let options = args.options(&["count", "at", "on", "vary", "turned", "inset", "seed"])?;
        let lot = lot(args)?;
        let seed = options.get("seed", count)?.unwrap_or(0);
        let places = options.get("at", |value| points(value, 1, flat))?;
        let places = match (places, options.get("count", count)?) {
            (Some(_), Some(_)) => {
                return Err("strewn takes a `count` or places `at`, not both".to_owned());
            }
            (Some(places), None) => places,
            (None, count) => {
                let count = count.unwrap_or(4);
                few(args, count)?;
                Strewn::by_chance(count, seed)
            }
        };
        let on = options.get("on", |value| {
            let name = match value {
                Lua_::String(name) => name.to_string_lossy(),
                _ => String::new(),
            };
            match name.as_str() {
                "top" => Ok(On::Top),
                "face" => Ok(On::Face),
                "rim" => Ok(On::Rim),
                "under" => Ok(On::Under),
                _ => {
                    let names = "\"top\", \"face\", \"rim\" or \"under\"";
                    Err(format!("is {names}, not {}", kind(value)))
                }
            }
        })?;
        let how = Strewn {
            places,
            on: on.unwrap_or_default(),
            vary: options.number("vary")?.unwrap_or(0.25).clamp(0.0, 0.9),
            turned: options.is("turned")?.unwrap_or(true),
            inset: options.number("inset")?,
            seed,
        };
        Ok(lot.strewn(shape, &how))
    }),
    ("toward", |shape, args| {
        let value = args.take();
        let Lua_::Table(joins) = &value else {
            return Err(format!(
                "toward takes the sides that gg.sides gives its function, not {}",
                kind(&value)
            ));
        };
        let mut sides = 0;
        for (bit, name) in SIDES.iter().enumerate() {
            if joins.raw_get::<bool>(*name).map_err(|error| said(&error))? {
                sides |= 1 << bit;
            }
        }
        Ok(toward(shape, sides))
    }),
];

/// `shape` cut level at `height`, what's `below` it kept or what's above.
fn level(shape: &Shape, height: f32, reach: f32, below: bool, line: u32) -> Shape {
    let (low, high) = shape.bounds();
    let (from, to) = match below {
        true => (height, high.z.max(height) + 1.0),
        false => (low.z.min(height) - 1.0, height),
    };
    let middle = ((low + high) / 2.0).truncate().extend((from + to) / 2.0);
    let size = (high - low + Vec3::splat(1.0 + 4.0 * reach)).truncate();
    let cutter = Shape::block(middle, size.extend(to - from), 0.0, line | GIVEN);
    shape.cut(&cutter, reach)
}

/// A tile's sides, by the bits of a piece that joins them.
const SIDES: [&str; 4] = ["up", "right", "down", "left"];

type Gather = fn(&Lua, &'static str, Variadic<Lua_>) -> mlua::Result<Several>;

/// What makes sets.
const SETS: &[(&str, Gather)] = &[
    ("ground", |lua, name, values| {
        grounds(lua, name, values, Joining::Ground)
    }),
    ("cliff", |lua, name, values| {
        grounds(lua, name, values, Joining::Cliff)
    }),
    ("ledge", |lua, name, values| {
        grounds(lua, name, values, Joining::Ledge)
    }),
    ("floor", |lua, name, values| {
        grounds(lua, name, values, Joining::Floor)
    }),
    ("wall", |lua, name, values| {
        grounds(lua, name, values, Joining::Wall)
    }),
    ("sides", |lua, name, values| {
        let mut args = Args::new(lua, name, values);
        let make = told(lua, function(&mut args))?;
        let pieces = (0..16_u8).map(|piece| {
            let joins = lua.create_table()?;
            for (bit, side) in SIDES.iter().enumerate() {
                joins.raw_set(*side, piece >> bit & 1 != 0)?;
            }
            joins.raw_set("count", piece.count_ones())?;
            made(lua, &make.call::<Lua_>(joins)?)
        });
        let pieces = pieces.collect::<mlua::Result<_>>()?;
        told(
            lua,
            args.done(Several(Set::new(Joining::Sides, None, pieces))),
        )
    }),
    ("several", |lua, name, values| {
        let mut args = Args::new(lua, name, values);
        let Lua_::Table(list) = args.take() else {
            let why = "several takes a list of models, each what a file may return";
            return told(lua, Err(why.to_owned()));
        };
        let mut pieces = Vec::new();
        for value in list.sequence_values::<Lua_>() {
            pieces.push(made(lua, &value?)?);
        }
        let least = pieces.len() as u32;
        let count = match args.take() {
            Lua_::Nil => least,
            value => told(lua, args.told("count", count(&value)))?,
        };
        if count < least || pieces.is_empty() || count as usize > MOST_PIECES {
            let why = format!(
                "several takes 1 to {MOST_PIECES} models, and a count no less than theirs to leave \
                 clear cells after them, not {least} and {count}"
            );
            return told(lua, Err(why));
        }
        pieces.resize_with(count as usize, || None);
        told(
            lua,
            args.done(Several(Set::new(Joining::Apart, None, pieces))),
        )
    }),
];

/// A set's last argument, which makes a piece.
fn function(args: &mut Args<'_>) -> Told<mlua::Function> {
    match args.take() {
        Lua_::Function(make) => Ok(make),
        other => Err(format!(
            "{} takes a function that makes a piece, not {}",
            args.called,
            kind(&other)
        )),
    }
}

/// `gg.ground`, `gg.cliff` or `gg.ledge`: settings, then a function that's given the ground of each
/// of 15 pieces and returns it finished. Piece 0 is clear. `gg.floor` and `gg.wall` give it a whole
/// tile's instead, and which of its `count` that is.
fn grounds(
    lua: &Lua,
    name: &'static str,
    values: Variadic<Lua_>,
    joining: Joining,
) -> mlua::Result<Several> {
    let mut values: Vec<Lua_> = values.into_iter().collect();
    if matches!(values.first(), Some(Lua_::Function(_))) {
        values.insert(0, Lua_::Nil);
    }
    let mut args = Args::new(lua, name, values.into_iter().collect());
    let upright = matches!(joining, Joining::Ledge | Joining::Wall);
    let whole = matches!(joining, Joining::Floor | Joining::Wall);
    let usual = Lot {
        corners: if whole { 15 } else { 0 },
        upright,
        thick: match joining {
            Joining::Cliff => 1.0,
            Joining::Ledge | Joining::Wall => 0.5,
            _ => 0.03,
        },
        rounded: 0.16,
        soft: match joining {
            Joining::Cliff => 0.05,
            Joining::Ledge => 0.08,
            _ => 0.01,
        },
        edge: 0.04,
        waves: 3.0,
        seed: 0,
    };
    let known: &[&str] = match (whole, upright) {
        (false, true) => &["depth", "rounded", "soft", "edge", "waves", "seed"],
        (false, false) => &["height", "rounded", "soft", "edge", "waves", "seed"],
        (true, true) => &["depth", "count"],
        (true, false) => &["height", "count"],
    };
    let read = |args: &mut Args<'_>| -> Told<(Lot, u32)> {
        let options = args.options(known)?;
        let many = match whole {
            true => options.get("count", count)?.unwrap_or(1),
            false => 1,
        };
        if !(1..=MOST_PIECES as u32).contains(&many) {
            return Err(format!("count is 1 to {MOST_PIECES} tiles, not {many}"));
        }
        let thick = options.get(known[0], length)?.unwrap_or(usual.thick);
        let positive = |name: &str, usual: f32| {
            Ok::<_, String>(options.number(name)?.unwrap_or(usual).max(0.0))
        };
        let lot = Lot {
            thick,
            rounded: positive("rounded", usual.rounded)?.min(0.5),
            soft: positive("soft", usual.soft)?.min(thick / 2.0),
            // Past this a piece's edge would reach its sides, where it must run straight on.
            edge: positive("edge", usual.edge)?.min(0.2),
            waves: options.get("waves", length)?.unwrap_or(usual.waves),
            seed: options.get("seed", count)?.unwrap_or(usual.seed),
            ..usual
        };
        Ok((lot, many))
    };
    let (lot, many) = told(lua, read(&mut args))?;
    let make = told(lua, function(&mut args))?;
    let own = line(lua);
    let mut pieces = Vec::new();
    let grounds: Vec<(u32, u8)> = match whole {
        true => (1..=many).map(|which| (which, 15)).collect(),
        false => (1..16)
            .map(|corners| (u32::from(corners), corners))
            .collect(),
    };
    if !whole {
        pieces.push(None);
    }
    for (which, corners) in grounds {
        let lot = Lot { corners, ..lot };
        lua.app_data_mut::<Room>().expect("set by `run`").lot = Some(lot);
        let ground = Form(lot.whole(own));
        let value = match whole {
            true => make.call::<Lua_>((ground, which)),
            false => make.call::<Lua_>(ground),
        };
        lua.app_data_mut::<Room>().expect("set by `run`").lot = None;
        pieces.push(made(lua, &value?)?);
    }
    told(
        lua,
        args.done(Several(Set::new(joining, Some(lot), pieces))),
    )
}

/// A set's piece that a file made as `value`, still, or `None` for nothing.
fn made(lua: &Lua, value: &Lua_) -> mlua::Result<Option<Model>> {
    if matches!(value, Lua_::Nil | Lua_::Boolean(false)) {
        return Ok(None);
    }
    let made = model(lua, value).and_then(|model| match model.clips.is_empty() {
        true => Ok(model),
        false => Err("a set's pieces stand still, and this one has clips".to_owned()),
    });
    told(lua, made).map(Some)
}

fn few(args: &Args<'_>, count: u32) -> Told<()> {
    if (1..=MOST_MADE).contains(&count) {
        return Ok(());
    }
    Err(format!(
        "{}'s count is 1 to {MOST_MADE}, not {count}",
        args.called
    ))
}

type Finish = fn(&Shape, &mut Args<'_>) -> Told<Part>;

/// What a shape's methods make a part of.
const PARTS: &[(&str, Finish)] = &[
    ("step", |shape, args| {
        Ok(Part::Solid {
            shape: shape.clone(),
            step: Some(args.length("length")?),
        })
    }),
    ("leaves", |shape, args| {
        let options = args.options(&["count", "size", "droop", "vary", "seed"])?;
        Ok(Part::Leaves(Leaves {
            over: shape.clone(),
            count: options.get("count", count)?.unwrap_or(400),
            size: options.get("size", length)?.unwrap_or(0.09),
            droop: options.number("droop")?.unwrap_or(0.35),
            vary: options.number("vary")?.unwrap_or(0.12),
            seed: options.get("seed", count)?.unwrap_or(0),
            lot: lot(args).ok(),
        }))
    }),
    ("blades", |shape, args| {
        let options = args.options(&["count", "height", "width", "lean", "tip", "seed"])?;
        Ok(Part::Blades(Blades {
            over: shape.clone(),
            count: options.get("count", count)?.unwrap_or(200),
            height: options.get("height", length)?.unwrap_or(0.15),
            width: options.get("width", length)?.unwrap_or(0.03),
            lean: options.number("lean")?.unwrap_or(0.3),
            tip: options.color("tip")?,
            seed: options.get("seed", count)?.unwrap_or(0),
            lot: lot(args).ok(),
        }))
    }),
];

impl UserData for Form {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        for &(name, change) in METHODS {
            methods.add_method(name, move |lua, this, values: Variadic<Lua_>| {
                let mut args = Args::new(lua, name, values);
                let changed = change(&this.0, &mut args);
                told(lua, changed.and_then(|shape| args.done(Self(shape))))
            });
        }
        for &(name, make) in PARTS {
            methods.add_method(name, move |lua, this, values: Variadic<Lua_>| {
                let mut args = Args::new(lua, name, values);
                let made = make(&this.0, &mut args);
                told(lua, made.and_then(|part| args.done(Piece(part))))
            });
        }
        methods.add_method("bounds", |lua, this, ()| {
            let (low, high) = this.0.bounds();
            let table = |at: Vec3| lua.create_sequence_from(at.to_array());
            Ok((table(low)?, table(high)?))
        });
        methods.add_method("touch", |lua, this, values: Variadic<Lua_>| {
            let mut args = Args::new(lua, "touch", values);
            let ends = args
                .point("start")
                .and_then(|from| Ok((from, args.point("way")?)));
            let (from, way) = told(lua, ends.and_then(|ends| args.done(ends)))?;
            let met = this
                .0
                .touched(from, way)
                .ok_or_else(|| format!("the line from {from} along {way} misses the shape"));
            lua.create_sequence_from(told(lua, met)?.to_array())
        });
        let both = |lua: &Lua, called: &str, (a, b): (Lua_, Lua_)| {
            let of =
                |value: &Lua_| shape(value).map_err(|why| format!("each side of {called} {why}"));
            told(lua, of(&a).and_then(|a| Ok((a, of(&b)?))))
        };
        methods.add_meta_function(MetaMethod::Add, move |lua, sides: (Lua_, Lua_)| {
            let (a, b) = both(lua, "`+`", sides)?;
            Ok(Self(a.with_also(&b)))
        });
        methods.add_meta_function(MetaMethod::Sub, move |lua, sides: (Lua_, Lua_)| {
            let (a, b) = both(lua, "`-`", sides)?;
            Ok(Self(a.cut(&b, 0.0)))
        });
        methods.add_meta_method(MetaMethod::Index, |lua, _, name: Lua_| {
            let known: Vec<&str> = (METHODS.iter().map(|(name, _)| *name))
                .chain(PARTS.iter().map(|(name, _)| *name))
                .chain(["bounds", "touch"])
                .collect();
            let name = name.to_string()?;
            let why = format!("a shape has no `{name}`: it has {}", known.join(", "));
            told::<()>(lua, Err(why))
        });
    }
}

impl UserData for Piece {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |lua, _, name: Lua_| {
            let name = name.to_string()?;
            let why = format!(
                "`step`, `leaves` and `blades` give a finished part, so they come last: call \
                 `{name}` before them"
            );
            told::<()>(lua, Err(why))
        });
    }
}

impl UserData for Lay {}

impl UserData for Several {}

/// The model that a file's `value` is: a shape, a part, a list of them, or a table of `parts`,
/// `step`, `body`, `bones` and `clips`.
fn model(lua: &Lua, value: &Lua_) -> Told<Model> {
    let returned = "a model file returns a shape, a list of them, or a table with `parts`";
    let table = match value {
        Lua_::Table(table) => table,
        Lua_::UserData(data) => {
            return Ok(Model {
                parts: vec![part(data).ok_or(returned)?],
                ..Model::default()
            });
        }
        other => return Err(format!("{returned}, not {}", kind(other))),
    };
    let list = |table: &Table| -> Told<Vec<Part>> {
        let held: Vec<Lua_> =
            (table.sequence_values().collect::<mlua::Result<_>>()).map_err(|error| said(&error))?;
        // A misspelt name gives nothing, and a list ends there.
        for pair in table.pairs::<Lua_, Lua_>() {
            let (at, _) = pair.map_err(|error| said(&error))?;
            if let Lua_::Integer(at) = at
                && at > held.len() as i64
            {
                let gap = held.len() + 1;
                return Err(format!(
                    "its parts have a gap: number {gap} is nothing, and more follow it"
                ));
            }
        }
        (held.iter().enumerate())
            .map(|(at, value)| {
                let made = match value {
                    Lua_::UserData(data) => part(data),
                    _ => None,
                };
                made.ok_or_else(|| {
                    format!(
                        "its parts are shapes, but number {} is {}",
                        at + 1,
                        kind(value)
                    )
                })
            })
            .collect()
    };
    if table.raw_len() > 0 {
        return Ok(Model {
            parts: list(table)?,
            ..Model::default()
        });
    }
    let options = Options {
        lua,
        called: "the model".to_owned(),
        table: Some(table.clone()),
    };
    options.only(&["parts", "step", "body", "bones", "clips"])?;
    let tables = |value: &Lua_| match value {
        Lua_::Table(table) => Ok(table.clone()),
        other => Err(format!("are a table, not {}", kind(other))),
    };
    let parts = options.get("parts", |value| match value {
        Lua_::UserData(data) => part(data).map(|part| vec![part]).ok_or(returned.to_owned()),
        value => list(&tables(value)?),
    })?;
    let mut bones = options.get("bones", |value| named(&tables(value)?, bone))?;
    let mut clips = Vec::new();
    // The names of its body's clips, though it takes only some.
    let mut spare: Vec<String> = Vec::new();
    // A body's clips that the file asks for by name, or all.
    let mut asks: Option<Vec<String>> = None;
    if let Some(table) = options.get("clips", tables)? {
        let listed = table.sequence_values::<Lua_>();
        for value in listed {
            let Lua_::String(name) = value.map_err(|error| said(&error))? else {
                let why = "the model's clips are by name, as `wave = {...}`, or names of its body's, \
                           as \"run\"";
                return Err(why.to_owned());
            };
            asks.get_or_insert_default().push(name.to_string_lossy());
        }
        let own = named(&table, |name, value| clip(lua, name, value));
        clips = own.map_err(|why| format!("the model's clips {why}"))?;
    }
    if let Some(body) = options.get("body", tables)? {
        let of = |name: &str| match body.raw_get::<Lua_>(name) {
            Ok(Lua_::Table(table)) => Ok(table),
            _ => Err(format!(
                "the model's body is what gg.biped and the like make, or a table with `bones` and \
                 `clips`: it has no table `{name}`"
            )),
        };
        let all = bones.get_or_insert_default();
        let given = named(&of("bones")?, bone).map_err(|why| format!("the body's bones {why}"))?;
        let own = |bone: &Named| all.iter().any(|own| own.name == bone.name);
        let given: Vec<Named> = given.into_iter().filter(|bone| !own(bone)).collect();
        all.extend(given);
        let held = of("clips")?;
        let known = named(&held, |name, _| Ok(name.to_owned()));
        let known = known.map_err(|why| format!("the body's clips {why}"))?;
        for name in asks.take().unwrap_or_else(|| known.clone()) {
            if !known.contains(&name) {
                let known = known.join(", ");
                return Err(format!(
                    "the model's body has no clip \"{name}\": it has {known}"
                ));
            }
            if clips.iter().any(|clip| clip.name == name) {
                continue;
            }
            let value: Lua_ = held.raw_get(name.as_str()).map_err(|error| said(&error))?;
            let made = clip(lua, &name, &value);
            clips.push(made.map_err(|why| format!("the body's clips {why}"))?);
        }
        spare = known;
    } else if let Some(asks) = asks {
        return Err(format!(
            "the model's clips name \"{}\", which takes a `body` that has it",
            asks[0]
        ));
    }
    for bone in bones.iter().flatten() {
        let (Shows::Only(names) | Shows::Without(names)) = &bone.shows else {
            continue;
        };
        let known = || {
            let own = clips.iter().map(|clip| &clip.name);
            own.chain(&spare)
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
        };
        if let Some(name) = names.iter().find(|name| !known().contains(&***name)) {
            let known = known().into_iter().collect::<Vec<_>>().join(", ");
            return Err(format!(
                "the model's \"{}\" shows by the clip \"{name}\", which isn't there: it has {known}",
                bone.name
            ));
        }
    }
    Ok(Model {
        parts: parts.ok_or(returned)?,
        step: options.get("step", length)?,
        rig: Rig {
            bones: bones.unwrap_or_default(),
        },
        clips,
    })
}

fn part(data: &AnyUserData) -> Option<Part> {
    if let Ok(form) = data.borrow::<Form>() {
        return Some(Part::Solid {
            shape: form.0.clone(),
            step: None,
        });
    }
    data.borrow::<Piece>().ok().map(|piece| piece.0.clone())
}

/// What `read` reads of each named value of `table`, by name, past any it lists.
fn named<T>(table: &Table, read: impl Fn(&str, &Lua_) -> Told<T>) -> Told<Vec<T>> {
    let mut held: Vec<(String, Lua_)> = Vec::new();
    for pair in table.pairs::<Lua_, Lua_>() {
        let (name, value) = pair.map_err(|error| said(&error))?;
        if let (Lua_::Integer(_), Lua_::String(_)) = (&name, &value) {
            continue;
        }
        let Lua_::String(name) = name else {
            return Err(format!(
                "are by name, as `run = {{...}}`, not {}",
                kind(&name)
            ));
        };
        held.push((name.to_string_lossy(), value));
    }
    held.sort_by(|a, b| a.0.cmp(&b.0));
    held.iter().map(|(name, value)| read(name, value)).collect()
}

/// Bone `name`: `{start, end}` or `{start, end, "parent"}`, how `loose` it is, and the clips it shows
/// in: `only` some, or all `without` some.
fn bone(name: &str, value: &Lua_) -> Told<Named> {
    let shown = || format!("has \"{name}\", which is {{start, end}} or {{start, end, \"parent\"}}");
    let Lua_::Table(table) = value else {
        return Err(format!("{}, not {}", shown(), kind(value)));
    };
    let loose = table
        .raw_get::<Lua_>("loose")
        .map_err(|error| said(&error))?;
    let loose = match &loose {
        Lua_::Nil => 0.0,
        value => match number(value) {
            Ok(loose) if (0.0..=1.0).contains(&loose) => loose,
            _ => {
                let kind = kind(value);
                return Err(format!(
                    "has \"{name}\", whose loose is from 0, stiff, to 1, limp, not {kind}"
                ));
            }
        },
    };
    let held: Vec<Lua_> =
        (table.sequence_values().collect::<mlua::Result<_>>()).map_err(|error| said(&error))?;
    let (ends, parent) = match &held[..] {
        [start, end] => ([start, end], None),
        [start, end, Lua_::String(parent)] => {
            ([start, end], Some(Arc::from(parent.to_string_lossy())))
        }
        _ => return Err(shown()),
    };
    let at = |value: &Lua_| point(value).map_err(|why| format!("{}: an end {why}", shown()));
    if loose > 0.0 && parent.is_none() {
        return Err(format!(
            "has \"{name}\", which is loose, so it takes a parent to hang from"
        ));
    }
    let clips = |key: &str| -> Told<Option<Vec<Arc<str>>>> {
        let why = || format!("has \"{name}\", whose {key} is a clip's name, or a list of them");
        let named = |value: &Lua_| match value {
            Lua_::String(clip) => Ok(Arc::from(clip.to_string_lossy())),
            _ => Err(why()),
        };
        match &table.raw_get::<Lua_>(key).map_err(|error| said(&error))? {
            Lua_::Nil => Ok(None),
            Lua_::Table(list) if list.raw_len() > 0 => {
                let held = list.sequence_values::<Lua_>();
                held.map(|value| named(&value.map_err(|error| said(&error))?))
                    .collect::<Told<_>>()
                    .map(Some)
            }
            value => Ok(Some(vec![named(value)?])),
        }
    };
    let shows = match (clips("only")?, clips("without")?) {
        (None, None) => Shows::Always,
        (Some(clips), None) => Shows::Only(clips),
        (None, Some(clips)) => Shows::Without(clips),
        (Some(_), Some(_)) => {
            return Err(format!(
                "has \"{name}\", which shows in the clips of `only`, or in all but those of \
                 `without`, not both"
            ));
        }
    };
    Ok(Named {
        name: name.into(),
        ends: [at(ends[0])?, at(ends[1])?],
        parent,
        loose,
        shows,
    })
}

/// Clip `name`: its seconds, how it goes, and its poses, each a time and bones by name. A function
/// gives such a table.
fn clip(lua: &Lua, name: &str, value: &Lua_) -> Told<Clip> {
    let made = match value {
        Lua_::Function(make) => Some(make.call::<Lua_>(()).map_err(|error| said(&error))?),
        _ => None,
    };
    let value = made.as_ref().unwrap_or(value);
    let Lua_::Table(table) = value else {
        return Err(format!(
            "has \"{name}\", which is a table, not {}",
            kind(value)
        ));
    };
    let options = Options {
        lua,
        called: format!("clip \"{name}\""),
        table: Some(table.clone()),
    };
    options.only(&[
        "seconds", "poses", "loops", "eases", "mirrored", "speed", "grounded",
    ])?;
    let keys = options.get("poses", |value| {
        let Lua_::Table(poses) = value else {
            return Err(format!("are a list, not {}", kind(value)));
        };
        let held: Vec<Lua_> =
            (poses.sequence_values().collect::<mlua::Result<_>>()).map_err(|error| said(&error))?;
        held.iter()
            .map(|value| key(lua, value))
            .collect::<Told<Vec<Key>>>()
    })?;
    let usual = Clip::default();
    Ok(Clip {
        name: name.to_owned(),
        seconds: options.get("seconds", length)?.unwrap_or(usual.seconds),
        keys: keys.unwrap_or_default(),
        loops: options.is("loops")?.unwrap_or(usual.loops),
        eases: options.is("eases")?.unwrap_or(usual.eases),
        mirrored: options.is("mirrored")?.unwrap_or(usual.mirrored),
        speed: options.number("speed")?.unwrap_or(usual.speed),
        grounded: options.is("grounded")?.unwrap_or(usual.grounded),
    })
}

/// A pose of a clip: `{0.25, body = {turn = {0, 0, 10}}, ["leg.l"] = {...}}`.
fn key(lua: &Lua, value: &Lua_) -> Told<Key> {
    let shown = "are each a time from 0 to 1, then bones: {0.5, body = {turn = {10, 0, 0}}}";
    let Lua_::Table(table) = value else {
        return Err(format!("{shown}, not {}", kind(value)));
    };
    let mut when = None;
    let mut poses = Vec::new();
    for pair in table.pairs::<Lua_, Lua_>() {
        let (name, value) = pair.map_err(|error| said(&error))?;
        match (&name, &value) {
            (Lua_::Integer(1), value) => when = Some(number(value).map_err(|_| shown)?),
            (Lua_::String(name), Lua_::Table(pose)) => {
                let name = name.to_string_lossy();
                poses.push((Arc::from(name.as_str()), posed(lua, &name, pose)?));
            }
            _ => return Err(format!("{shown}, not {} = {}", kind(&name), kind(&value))),
        }
    }
    poses.sort_by(|a: &(Arc<str>, Pose), b| a.0.cmp(&b.0));
    Ok(Key {
        when: when.ok_or(shown)?,
        poses,
    })
}

fn posed(lua: &Lua, name: &str, table: &Table) -> Told<Pose> {
    let options = Options {
        lua,
        called: format!("have \"{name}\", which"),
        table: Some(table.clone()),
    };
    options.only(&[
        "turn", "roll", "aim", "move", "stretch", "scale", "to", "bend",
    ])?;
    Ok(Pose {
        turn: options.get("turn", point)?.unwrap_or(Vec3::ZERO),
        roll: options.number("roll")?.unwrap_or(0.0),
        aim: options.get("aim", point)?,
        shift: options.get("move", point)?.unwrap_or(Vec3::ZERO),
        stretch: options.number("stretch")?.unwrap_or(1.0),
        scale: options.number("scale")?.unwrap_or(1.0),
        to: options.get("to", point)?,
        bend: options.get("bend", point)?,
    })
}

#[cfg(test)]
mod tests {
    use gg_core::math::Quat;
    use gg_model::Fineness;

    use super::*;

    fn ran(text: &str) -> Result<Ran, String> {
        let modules = |path: &Path| match path.to_str() {
            Some("art/kit.luau") => Ok("return { red = '#c83232', knob = function(at)\n\
                                        return gg.sphere(at, 0.1) end }"
                .to_owned()),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        };
        let mut given = Given::default();
        given
            .palette
            .insert("leaf".to_owned(), Vec3::new(0.1, 0.5, 0.1));
        run(Path::new("art/hero.model"), text, given, modules)
    }

    fn model_of(ran: Result<Ran, String>) -> Model {
        match ran.expect("a file").made {
            Made::Model(model) => model,
            Made::Set(_) => panic!("a set, not a model"),
        }
    }

    fn wrong(text: &str) -> String {
        match ran(text) {
            Ok(_) => panic!("{text} ran"),
            Err(why) => why,
        }
    }

    #[test]
    fn a_file_makes_shapes_bones_and_clips() {
        let ran = ran(r#"
            local kit = require("./kit")
            local arm = kit.knob({0.26, 0, 0.5}):paint(kit.red):bone("arm.l")
            local body = gg.capsule({0, 0, 0.2}, {0, 0, 0.8}, 0.2):paint("leaf")
            return {
                parts = { body:blend(arm:mirrored(), 0.1), body:leaves{ count = 10 } },
                step = 0.03,
                bones = {
                    body = { {0, 0, 0}, {0, 0, 1} },
                    ["arm.l"] = { {0.2, 0, 0.5}, {0.4, 0, 0.5}, "body" },
                    ["arm.r"] = { {-0.2, 0, 0.5}, {-0.4, 0, 0.5}, "body" },
                },
                clips = {
                    wave = { seconds = 0.5, mirrored = true, poses = {
                        { 0, ["arm.l"] = { turn = {0, 0, 30} } },
                    } },
                },
            }"#)
        .expect("a model");
        assert_eq!(
            ran.files,
            [Path::new("art/hero.model"), Path::new("art/kit.luau")]
        );
        let built = model_of(Ok(ran)).build(Fineness::Usual).expect("built");
        assert_eq!((built.bones.len(), built.clips.len()), (3, 1));
        assert_eq!(built.clips[0].times.len(), 16);
        assert!(
            built.meshes.len() == 2 && built.findings.is_empty(),
            "{:?}",
            built.findings
        );
    }

    /// An artist mends a file by its errors, so each says where it is and what would do.
    #[test]
    fn mistakes_say_their_line_and_what_would_do() {
        let cases = [
            (
                "\nreturn gg.sphere({0, 0}, 1)",
                "hero.model:2: sphere's place is {x, y, z}, not 2 numbers",
            ),
            (
                "return gg.ball({0, 0, 0}, 1)",
                "hero.model:1: a model's gg has no `ball`: it has sphere,",
            ),
            (
                "local s = gg.sphere({0,0,0}, 1)\nreturn s:color('#fff')",
                "hero.model:2: a shape has no `color`: it has blend,",
            ),
            (
                "return gg.sphere({0,0,0}, 1):paint('sky')",
                "hero.model:1: paint's color isn't in the look's palette: it has leaf",
            ),
            (
                "return gg.sphere({0,0,0}, 1):surface{ shiny = 1 }",
                "hero.model:1: surface has no `shiny`: it takes rough,",
            ),
            (
                "return gg.sphere({0,0,0}, 1, 2)",
                "hero.model:1: sphere takes nothing more after what it has, not 2",
            ),
            (
                "return gg.sphere({0,0,0}, 1):step(0.1):bone('a')",
                "hero.model:1: `step`, `leaves` and `blades` give a finished part",
            ),
            ("return 4", "hero.model: a model file returns a shape"),
            ("return {", "hero.model:1: Expected"),
            (
                "local a = nil\nreturn a.b",
                "hero.model:2: attempt to index nil",
            ),
            (
                "return { parts = gg.sphere({0,0,0},1), clips = { run = { poses = { { body = {} } } } } }",
                "hero.model: the model's clips clip \"run\"'s poses are each a time",
            ),
            (
                "local k = require('./gone')",
                "hero.model:1: can't read art/gone.luau",
            ),
            ("while true do end", "hero.model:1: the file runs too long"),
        ];
        for (text, says) in cases {
            let why = wrong(text);
            assert!(why.starts_with(says), "{text}\nsaid {why}\nnot  {says}");
        }
    }

    /// A file may make pieces that join, each by a function that's told what it joins.
    #[test]
    fn a_file_makes_sets() {
        let set = |text: &str| match ran(text).map(|ran| ran.made) {
            Ok(Made::Set(set)) => set,
            Ok(Made::Model(_)) => panic!("{text} made a model"),
            Err(why) => panic!("{text}: {why}"),
        };
        let shown = |set: &Set| {
            let built = set.build(Fineness::Step(0.05)).expect("built");
            assert_eq!(built.findings, []);
            let pieces = built.pieces.iter().enumerate();
            let shown = pieces.filter_map(|(at, piece)| piece.is_some().then_some(at));
            shown.collect::<Vec<_>>()
        };
        let ledge = set(
            r#"return gg.ledge({ depth = 0.4, edge = 0.02 }, function(ground)
                local stones = gg.sphere({0, 0, 0}, 0.05):strewn{ count = 3, on = "face" }
                local grass = ground:grown(0.02):meet(gg.top(0.1)):paint("leaf")
                return { ground:paint("leaf"):spot(gg.inside(0.2), "leaf") + stones, grass,
                    grass:blades{ count = 5 } }
            end)"#,
        );
        assert_eq!(ledge.joining, Joining::Ledge);
        assert_eq!(shown(&ledge), (1..16).collect::<Vec<_>>());
        // Its settings may be left out.
        let ground = set("return gg.ground(function(ground) return ground end)");
        assert_eq!(shown(&ground).len(), 15);
        // One with no joins gives nothing, a clear piece.
        let fence = set(r"return gg.sides(function(joins)
                if joins.count == 0 then return nil end
                return gg.box({0, 0.3, 0.2}, {0.1, 0.6, 0.4}):toward(joins)
            end)");
        assert_eq!(shown(&fence), (1..16).collect::<Vec<_>>());
        let rocks =
            set("return gg.several({ gg.sphere({0,0,1}, 1), { gg.sphere({0,0,2}, 2) } }, 4)");
        assert_eq!((rocks.pieces.len(), shown(&rocks)), (4, vec![0, 1]));

        // Whole tiles, told which they are. One that doesn't repeat is told by its line.
        let slabs = set("return gg.floor({ count = 3 }, function(ground, n)
            return ground:mottled(0.2) + gg.box({0, 0, 0.03 * n}, {0.2, 0.2, 0.1})
        end)");
        assert_eq!(
            (slabs.joining, shown(&slabs)),
            (Joining::Floor, vec![0, 1, 2])
        );
        let walls = set("return gg.wall(function(ground) return ground end)");
        assert_eq!((walls.joining, shown(&walls)), (Joining::Wall, vec![0]));
        let odd = set("return gg.floor(function(ground)
            return ground:paint('leaf'):fade(-0.5, 0.5, '#ff0000', 'x')
        end)");
        let built = odd.build(Fineness::Step(0.05)).expect("built");
        let kinds: Vec<_> = built
            .findings
            .iter()
            .map(|found| (found.kind, found.line))
            .collect();
        assert_eq!(kinds, [("seam", 1)]);

        let wrongs = [
            (
                "return gg.floor({ count = 0 }, function(g) return g end)",
                "hero.model:1: count is 1 to 256 tiles, not 0",
            ),
            (
                "return gg.sphere({0,0,0}, 1):meet(gg.inside(0.1))",
                "hero.model:1: inside is for the function that makes a piece",
            ),
            (
                "return gg.ground({ depth = 1 }, function(g) return g end)",
                "hero.model:1: ground has no `depth`: it takes height,",
            ),
            (
                "return gg.cliff({ height = 1 })",
                "hero.model:1: cliff takes a function that makes a piece, not nothing",
            ),
            (
                "return gg.ground(function(g)\nreturn g:strewn{ on = 'side' } end)",
                "hero.model:2: strewn's on is \"top\", \"face\", \"rim\" or \"under\", not \"side\"",
            ),
            (
                "return gg.ground(function(g)\nreturn 4 end)",
                "hero.model:1: a model file returns a shape",
            ),
            (
                "return gg.several({}, 4)",
                "hero.model:1: several takes 1 to 256 models",
            ),
        ];
        for (text, says) in wrongs {
            let why = wrong(text);
            assert!(why.starts_with(says), "{text}\nsaid {why}\nnot  {says}");
        }
    }

    /// The model of a body made by `text`, with all its clips.
    fn bodied(text: &str) -> Model {
        model_of(ran(&format!(
            "local body = {text}\nreturn {{ body = body, parts = body.skin }}"
        )))
    }

    /// How bone `at` is turned in the model in `track`'s frame `frame`.
    fn turned(bones: &[gg_model::Bone], track: &gg_model::Track, at: usize, frame: usize) -> Quat {
        let own = track.bones[at][frame].1;
        match bones[at].parent {
            Some(parent) => turned(bones, track, parent, frame) * own,
            None => own,
        }
    }

    /// Where each bone starts and ends in `track`'s frame `frame`.
    fn stands(bones: &[gg_model::Bone], track: &gg_model::Track, frame: usize) -> Vec<[Vec3; 2]> {
        use gg_core::math::Affine3A;
        let mut places: Vec<Affine3A> = Vec::with_capacity(bones.len());
        for (at, bone) in bones.iter().enumerate() {
            let (place, turn, size) = track.bones[at][frame];
            let own = Affine3A::from_scale_rotation_translation(size, turn, place);
            places.push(bone.parent.map_or(own, |parent| places[parent] * own));
        }
        let ends = places.iter().zip(bones).map(|(place, bone)| {
            let long = (bone.ends[1] - bone.ends[0]).length();
            [Vec3::ZERO, Vec3::Y * long].map(|at| place.transform_point3(at))
        });
        ends.collect()
    }

    /// Bodies unlike each other, from each kind's plainest to its farthest settings.
    const BODIED: [&str; 14] = [
        "gg.biped{}",
        "gg.biped{ like = 'chibi', walk = 2, run = 5 }",
        "gg.biped{ like = 'ogre', height = 6, legs = 0.6 }",
        "gg.biped{ like = 'goblin', heads = 9, arms = 1.6, hunch = 40 }",
        "gg.quadruped{}",
        "gg.quadruped{ like = 'mouse', legs = 0.4 }",
        "gg.quadruped{ like = 'horse', long = 1.6, walk = 2, run = 9 }",
        "gg.flyer{ like = 'dragon' }",
        "gg.flyer{ like = 'bee', legs = 0 }",
        "gg.crawler{ like = 'scorpion', pairs = 6 }",
        "gg.crawler{ like = 'crab', height = 3 }",
        "gg.blob{}",
        "gg.blob{ like = 'ghost' }",
        "gg.serpent{ like = 'cobra', long = 12 }",
    ];

    /// Whatever its proportions, a body's feet hold the ground as it goes, its loops close, and it
    /// stays on the ground.
    #[test]
    fn bodies_move_as_their_clips_say() {
        let mut wrong: Vec<String> = Vec::new();
        for text in BODIED {
            let model = bodied(text);
            let (bones, tracks) = model.poses().expect("poses");
            let (low, high) = match &model.parts[0] {
                Part::Solid { shape, .. } => shape.bounds(),
                _ => panic!("a solid"),
            };
            let size = (high - low).max_element();
            for track in &tracks {
                let name = format!("{text}'s {}", track.name);
                let frames: Vec<Vec<[Vec3; 2]>> = (0..track.times.len())
                    .map(|frame| stands(&bones, track, frame))
                    .collect();
                if !frames.iter().flatten().flatten().all(|at| at.is_finite()) {
                    wrong.push(format!("{name} isn't finite"));
                    continue;
                }
                let last = frames.len() - 1;
                let ends = frames[0].iter().zip(&frames[last]);
                let far = ends.map(|(a, b)| (a[0] - b[0]).length());
                let far = far.fold(0.0, f32::max);
                if track.loops && far > size * 0.01 {
                    wrong.push(format!("{name} ends {far:.3} m from where it starts"));
                }
                // What's in a hand is as long as its artist makes it.
                for (at, bone) in bones.iter().enumerate() {
                    let ends = frames.iter().flat_map(|frame| frame[at]);
                    let deep = ends.map(|at| at.z).fold(0.0, f32::min);
                    let swims = track.name == "swim";
                    if deep < -size * 0.06 && !bone.name.starts_with("held") && !swims {
                        let bone = &bone.name;
                        wrong.push(format!("{name}: {bone} is {:.3} m underground", -deep));
                    }
                }
                // The feet that step hold the ground: what's lowest of a sole goes back as fast as
                // the body goes forward.
                if !["walk", "run", "trot", "sneak"].contains(&track.name.as_str()) {
                    continue;
                }
                let legless =
                    |bone: &&str| !bones.iter().any(|known| known.name.starts_with(*bone));
                let hands = legless(&"held") && !legless(&"hand");
                let feet = bones.iter().enumerate().filter(|(_, bone)| {
                    bone.name.starts_with("foot")
                        || bone.name.starts_with("hand") && hands
                        || bone.name.starts_with("shin") && legless(&"foot")
                });
                for (at, bone) in feet {
                    let [ankle, toe] = bone.ends;
                    // The height of the joint its leg hangs from.
                    let above = |at: usize| bones[at].parent.expect("a leg");
                    let tip = bone.name.starts_with("shin");
                    let joint = if tip { above(at) } else { above(above(at)) };
                    let hip = bones[joint].ends[0].z;
                    let rest = if tip { toe.z } else { 0.0 };
                    let along = Vec3::new(toe.x - ankle.x, toe.y - ankle.y, 0.0);
                    let sole = [-0.43, 0.0, 0.2, 0.4, 0.6, 0.8, 0.97].map(|share| {
                        let under = (ankle + along * share).with_z(0.0);
                        bone.turn.inverse() * (if tip { toe } else { under } - ankle)
                    });
                    let place = |frame: usize, of: Vec3| {
                        let turn = turned(&bones, track, at, frame);
                        frames[frame][at][0] + turn * of
                    };
                    let (mut held, mut slid) = (0, 0);
                    for frame in 0..last {
                        let low = sole.map(|of| place(frame, of));
                        let least = (0..7).min_by(|&a, &b| low[a].z.total_cmp(&low[b].z));
                        let least = least.expect("seven places");
                        let next = place(frame + 1, sole[least]);
                        if low[least].z.max(next.z) - rest > hip * 0.01 {
                            continue;
                        }
                        held += 1;
                        let goes = (next.y - low[least].y) * gg_model::RATE;
                        slid += usize::from((goes / track.speed - 1.0).abs() > 0.2);
                    }
                    let name = format!("{name}: {}", bone.name);
                    // A sprint's foot is down for less than a frame or two.
                    if held == 0 && last < 10 {
                        continue;
                    }
                    if held == 0 {
                        wrong.push(format!("{name} never holds the ground"));
                    } else if slid * 4 > held {
                        wrong.push(format!("{name} slides in {slid} of {held} frames"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// One kind's bodies have the same bones and clips, so that what plays one plays any.
    #[test]
    fn bodies_of_a_kind_play_alike() {
        let names = |text: &str| {
            let model = bodied(text);
            let clips: Vec<String> = model.clips.iter().map(|clip| clip.name.clone()).collect();
            let mut bones: Vec<String> = Vec::new();
            bones.extend(model.rig.bones.iter().map(|bone| bone.name.to_string()));
            bones.sort();
            (clips, bones)
        };
        let hero = names("gg.biped{}");
        for like in ["child", "ogre", "skeleton"] {
            assert_eq!(
                names(&format!("gg.biped{{ like = '{like}' }}")),
                hero,
                "{like}"
            );
        }
        assert!(
            ["idle", "run", "slash", "die"]
                .iter()
                .all(|name| hero.0.iter().any(|has| has == name))
        );
        let wolf = names("gg.quadruped{ like = 'wolf' }");
        assert_eq!(names("gg.quadruped{ like = 'horse' }"), wolf);
    }

    /// A model takes a body's clips by name, its own over them, and puts things on it.
    #[test]
    fn a_model_dresses_a_body() {
        let model = model_of(ran("local b = gg.biped{ height = 2 }\n\
             local hat = b:fit('crown', gg.cylinder({0, 0, 0}, {0, 0, 1}, 1.2))\n\
             local sword = b:on('held.r', gg.box({0, 0, 0.5}, {0.1, 0.05, 1}))\n\
             return { body = b, parts = { b:cover({'trunk', 'upper'}, 0.02), hat, sword },\n\
             bones = { plume = {{0, 0, 2}, {0, 0.3, 2.2}, 'head', loose = 0.5} },\n\
             clips = { 'run', 'idle', run = { seconds = 3, poses = {{0, head = {}}} }, nod = { poses = {{0, head = {}}} } } }"));
        let clips: Vec<(&str, f32)> = (model.clips.iter())
            .map(|clip| (clip.name.as_str(), clip.seconds))
            .collect();
        assert_eq!(
            clips.iter().map(|clip| clip.0).collect::<Vec<_>>(),
            ["nod", "run", "idle"]
        );
        assert_eq!(clips[1].1, 3.0);
        assert!(
            model
                .rig
                .bones
                .iter()
                .any(|bone| &*bone.name == "plume" && bone.loose == 0.5)
        );
        let bounds = |at: usize| match &model.parts[at] {
            Part::Solid { shape, .. } => shape.bounds(),
            _ => panic!("a solid"),
        };
        let (low, high) = bounds(1);
        assert!(low.z > 1.9 && high.z > 2.1, "the hat is at {low} to {high}");
        // What stands at the origin points forward in the hand.
        let (low, high) = bounds(2);
        assert!(
            high.x < 0.0 && low.y < -0.9 && high.z - low.z < 0.2,
            "the sword is at {low} to {high}"
        );
    }

    /// What a body holds in some clips alone is there in those, too small to see in the rest and at
    /// rest, and covers nothing.
    #[test]
    fn a_tool_shows_in_its_clip_alone() {
        let made = |more: &str| {
            ran(&format!(
                "local b = gg.biped{{}}\n\
                 local pick = gg.box({{0, 0, 0}}, {{0.04, 0.04, 0.6}})\n\
                 return {{ body = b, clips = {{ 'dig', 'sleep' }}, parts = {{ b.skin,\n\
                 b:on('held.r', pick, {more}),\n\
                 b:fit('crown', gg.sphere({{0, 0, -0.5}}, 1.4), {{ without = 'sleep' }}) }} }}"
            ))
        };
        let model = model_of(made("{ only = 'dig' }"));
        let built = model.build(Fineness::Across(60.0)).expect("built");
        let size = |bone: &str, clip: &str| {
            let at = built.bones.iter().position(|of| &*of.name == bone);
            let track = built.clips.iter().find(|track| track.name == clip);
            track.expect("a clip").bones[at.expect("a bone")][3].2
        };
        assert_eq!(size("held.r+1", "dig"), Vec3::ONE);
        assert!(size("held.r+1", "sleep").max_element() < 0.01);
        assert_eq!(size("crown+1", "dig"), Vec3::ONE);
        assert!(size("crown+1", "sleep").max_element() < 0.01);
        assert!(size("eyes", "sleep").max_element() < 0.01, "shut");
        let rests = |bone: &str| {
            let mut bones = built.bones.iter();
            bones.find(|of| &*of.name == bone).expect("a bone").size()
        };
        assert!(rests("held.r+1") < 0.01 && rests("crown+1") == 1.0);
        // The hat goes as it sleeps, so the head under it is whole.
        let top = built.meshes[0].positions.iter().map(|at| at.z);
        assert!(top.fold(0.0, f32::max) > 1.69);
        assert!(built.findings.is_empty(), "{:?}", built.findings);

        for (shows, said) in [
            (
                "{ only = 'digs' }",
                "shows by the clip \"digs\", which isn't there",
            ),
            ("{ only = 'dig', without = 'sleep' }", "not both"),
            (
                "{ only = 3 }",
                "whose only is a clip's name, or a list of them",
            ),
            ("{ when = 'dig' }", "it has no when"),
        ] {
            let Err(why) = made(shows) else {
                panic!("{shows} ran");
            };
            assert!(why.contains(said), "{why}");
        }
    }

    /// Clothes have a surface for each limb, though a stout body's touch as it stands: a triangle from
    /// one to another would tear as they part.
    #[test]
    fn clothes_dont_join_limbs_that_part() {
        let model = model_of(ran("local b = gg.biped{ like = 'chibi', build = 1.3 }\n\
             return { body = b, clips = { 'walk' }, parts = {\n\
             b:cover({'hips', 'thigh', 'shin'}, 0.03), b:cover({'trunk', 'arms'}, 0.05) } }"));
        let built = model.build(Fineness::Usual).expect("built");
        let mut both = 0;
        for mesh in &built.meshes {
            let main = |vertex: u32| {
                let bone = mesh.joints[vertex as usize][0];
                &*built.bones[usize::from(bone)].name
            };
            for triangle in mesh.indices.as_chunks::<3>().0 {
                let has = |name: &str| triangle.iter().any(|&vertex| main(vertex) == name);
                both += usize::from(has("thigh.l"));
                assert!(!(has("thigh.l") && has("thigh.r")), "its legs join");
                assert!(
                    !(has("fore.l") && (has("hips") || has("chest"))),
                    "an arm joins"
                );
            }
        }
        assert!(both > 100, "{both} triangles of a thigh");
    }

    #[test]
    fn a_bodys_mistakes_name_the_line_and_what_would_do() {
        for (text, said) in [
            (
                "\nlocal b = gg.biped{ hight = 2 }",
                "hero.model:2: biped has no `hight`: it takes like, arms",
            ),
            (
                "\nlocal b = gg.biped{ like = 'elf' }",
                "hero.model:2: biped is like one of adult",
            ),
            (
                "\nlocal b = gg.biped{ heads = 40 }",
                "hero.model:2: biped's heads is from 2 to 9, not 40",
            ),
            (
                "local b = gg.biped{}\nb:on('tail2', gg.sphere({0, 0, 0}, 1))",
                "hero.model:2: the body has no place \"tail2\"",
            ),
            (
                "local b = gg.biped{}\nb:cover({'torso'})",
                "hero.model:2: the body has no part \"torso\"",
            ),
            (
                "local b = gg.biped{}\nreturn { parts = b.skins }",
                "hero.model:2: the body has no `skins`",
            ),
            (
                "local b = gg.biped{}\nreturn { parts = b.skin, body = b, clips = { 'fly' } }",
                "the model's body has no clip \"fly\": it has block",
            ),
            (
                "return { parts = gg.sphere({0, 0, 0}, 1), clips = { 'fly' } }",
                "which takes a `body` that has it",
            ),
            (
                "local a = gg.sphere({0, 0, 2}, 1)\nreturn a:scaled({1.5, 1, 1}) + a:scaled(2)",
                "hero.model:2: scaled sizes it from the origin, which moves this too: say from \
                 where, such as its middle, {0.00, 0.00, 2.00}",
            ),
            (
                "local b = gg.flyer{}\nreturn b.mouth",
                "hero.model:2: the body has no `mouth`: it has skin, its parts beak",
            ),
            (
                "local b = gg.blob{}\nb:spines(3, gg.sphere({0, 0, 0}, 1))",
                "hero.model:2: this body has no back for spines",
            ),
            (
                "local b = gg.biped{}\nb:band('face', 0.1)",
                "hero.model:2: a band goes round ankle.l",
            ),
            (
                "local a = gg.sphere({0, 0, 0}, 1)\nreturn { a, hair, a }",
                "hero.model:2: `hair` isn't set here: is it misspelt?",
            ),
            (
                "local a, hair = gg.sphere({0, 0, 0}, 1), nil\nreturn { a, hair, a }",
                "its parts have a gap: number 2 is nothing",
            ),
        ] {
            let why = wrong(text);
            assert!(why.contains(said), "{why}\n\nnot\n\n{said}");
        }
    }

    /// A shape a body made isn't its artist's to be told of, as clothes cover it.
    #[test]
    fn a_bodys_shapes_are_given() {
        let text = "local b = gg.biped{ height = 1 }\n\
                    return { body = b, parts = { b.skin, b:cover('head', 0.03) } }";
        let model = model_of(ran(text));
        let built = model.build(Fineness::Across(40.0)).expect("a model");
        assert_eq!(built.findings, []);
    }

    /// The same text gives the same model, chance included.
    #[test]
    fn chance_comes_out_the_same() {
        let text = "local all = {}\nfor i = 1, 5 do\n\
                    all[i] = gg.sphere({math.random(), math.random(), 0}, 0.2) end\nreturn all";
        let built = || model_of(ran(text)).build(Fineness::Usual).expect("built");
        assert_eq!(built().meshes[0].positions, built().meshes[0].positions);
    }
}
