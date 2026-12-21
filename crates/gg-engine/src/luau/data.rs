//! The data stage: mods' data scripts declaring prototypes, in load order, in one VM ([`stage`]);
//! and `gg.data`, `gg.item_kind` and `gg.item_name`, which read what it froze.

use std::collections::BTreeMap;
use std::ffi::c_void;

use gg_core::math::Vec3;
use gg_core::{Error, Result};
use mlua::chunk::ChunkMode;
use mlua::{Lua, LuaString, Table, Value as Lua_};

use super::compile::Compiles;
use super::host::{bad, calling, environment, lent};
use super::{BUDGET, Held, Host, Loading, shared};
use crate::World;
use crate::codes;
use crate::data::{Data, DataValue, Prototype};
use crate::grant::Grant;

/// The most memory the data stage's VM holds, as a mod's does.
const MEMORY: usize = 64 << 20;

/// The deepest a prototype's tables nest. Deeper is `data.bad`, as a table holding itself is.
const DEPTH: usize = 16;

/// The most values reading `data.raw` makes, a table reached twice counted twice.
const MOST_VALUES: usize = 1_000_000;

/// The most bytes of strings, keys included, that reading `data.raw` copies, a string reached twice
/// counted twice.
const MOST_TEXT: usize = 64 << 20;

/// The full reads of `data.raw`, each of [`MOST_VALUES`] and [`MOST_TEXT`], that one load's reads
/// share ([`Pool`]).
pub(super) const READS: usize = 16;

#[cfg(test)]
thread_local! {
    /// How many values this thread's reads of `data.raw` made, for the tests that count them.
    pub(super) static READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The values a load's reads share in place of [`READS`] full reads', for the tests that
    /// pass them at a small scale.
    pub(super) static POOLED: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// What the reads of `data.raw` after each mod may still make, together, in one load of the mods:
/// values, and bytes of strings.
///
/// A read after each mod walks all the data, so a load of many mods after one that left much would
/// read it again for each, unbounded, and so again in each rerun.
pub(super) struct Pool {
    values: usize,
    text: usize,
}

impl Pool {
    /// A load's: [`READS`] full reads.
    pub(super) const LOAD: Self = Self {
        values: READS * MOST_VALUES,
        text: READS * MOST_TEXT,
    };

    /// A load's: [`LOAD`](Self::LOAD), or in a test the values `POOLED` gives.
    pub(super) fn load() -> Self {
        #[cfg(test)]
        if let Some(values) = POOLED.get() {
            return Self {
                values,
                ..Self::LOAD
            };
        }
        Self::LOAD
    }
}

/// A mod's part in the data stage: its name and its data scripts (path in its folder, text).
pub(super) struct Staged<'m> {
    pub(super) name: &'m str,
    pub(super) files: &'m [(String, String)],
}

/// Why a stage of the mods' load stopped short of its last mod.
#[derive(Debug)]
pub(super) enum Short {
    /// The mod failed, for this.
    Failed(Error),
    /// The load's reruns spent their interrupts, so the mod's stage can't run whole.
    Spent,
    /// The load's reads of the data passed their [`Pool`], so the data after the mod can't be read.
    Read,
}

/// Runs the data stage: each mod's data scripts, in `mods`' order, in one VM. Returns the data they
/// left, frozen.
///
/// - Each chunk sees the global `data`: `data.raw[kind][name]` is a prototype, and
///   `data.extend(list)` adds each prototype of `list` by its `type` and `name`. A later mod reads
///   and changes what earlier ones left.
/// - Chunks are held like a mod's: the sandbox, 64 MiB, and a budget of a million interrupts,
///   which a mod's chunks share. They change no world: `gg`'s calls that would fail with
///   `script.loading`, and those that need a capability fail with `mod.ungranted`.
/// - `reruns`, in a rerun of the load, is what its reruns have left of their interrupts. Each
///   mod's budget is that at most, and its spending comes off it.
/// - After each mod with data scripts, what `data.raw` holds is read and checked, so a failure
///   names the mod that made it. Each read makes no more than `pool` has left, and what it makes
///   comes off it. A mod without data scripts leaves the data as it was, unread.
/// - Each script is compiled once in `compiles`, however often the load runs it.
///
/// Stops with the index of the mod it stopped at, and why:
///
/// - `data.bad`: a chunk failed, declared a component, or left a value that isn't data, more than
///   [`read`] makes, or a prototype of the engine's kinds that doesn't read ([`check`]).
/// - The chunk's own refusal, such as `script.header` or `script.loading`.
/// - [`Short::Spent`]: the mod's chunks ran past what the reruns had left.
/// - [`Short::Read`]: the read after the mod passed what `pool` had left.
pub(super) fn stage(
    mods: &[Staged<'_>],
    compiles: &Compiles,
    mut reruns: Option<&mut u64>,
    pool: &mut Pool,
) -> std::result::Result<Data, (usize, Short)> {
    let _zone = gg_core::zone!();
    if !super::mods::spend_rerun(reruns.as_deref_mut(), super::mods::RERUN_VM_START) {
        return Err((0, Short::Spent));
    }
    let held = Held::new("data".to_owned(), Grant::default());
    let mut host = Host::new(Some((held, MEMORY))).map_err(|error| (0, Short::Failed(error)))?;
    let lua = host.lua.clone();
    let made = || -> mlua::Result<Table> {
        let (data, raw) = (lua.create_table()?, lua.create_table()?);
        data.raw_set("raw", &raw)?;
        let extend = super::hooks::function(&lua, move |lua, list| extend(lua, &raw, list))?;
        data.raw_set("extend", extend)?;
        // `data.raw` stays the table `extend` fills.
        data.set_readonly(true);
        Ok(data)
    };
    let data = made().map_err(|error| (0, Short::Failed(bad("the data stage", &error))))?;
    let mut world = World::default();
    let mut kinds = BTreeMap::new();
    for (index, staged) in mods.iter().enumerate() {
        let failed = |error: Error| (index, Short::Failed(error));
        if staged.files.is_empty() {
            continue;
        }
        // One budget for the mod's data scripts, however many it lists.
        let mut mod_left = BUDGET;
        for (path, text) in staged.files {
            let compiled = compiles.get(staged.name, path, text).map_err(failed)?;
            let load_cost = super::mods::rerun_bytecode(compiled.bytecode.len());
            if !super::mods::spend_rerun(reruns.as_deref_mut(), load_cost) {
                return Err((index, Short::Spent));
            }
            let cap = match reruns.as_deref() {
                Some(&rem) => u32::try_from(rem).map_or(mod_left, |rem| rem.min(mod_left)),
                None => mod_left,
            };
            if cap == 0 && reruns.is_some() && mod_left > 0 {
                return Err((index, Short::Spent));
            }
            host.shared.budget.set(cap);
            let path = format!("{}/{path}", staged.name);
            let ran = run(&mut host, &mut world, &data, &path, &compiled.bytecode);
            let left = host.shared.budget.get();
            let used = cap - left;
            let before_mod = mod_left;
            mod_left -= used;
            if let Some(reruns) = reruns.as_deref_mut() {
                *reruns = reruns.saturating_sub(u64::from(used));
            }
            if let Err(error) = ran {
                // Past less than its own budget left, it ran past what the reruns had left.
                let spent = left == 0 && cap < before_mod;
                return Err(if spent {
                    (index, Short::Spent)
                } else {
                    failed(error)
                });
            }
        }
        let raw: Table = data
            .raw_get("raw")
            .map_err(|error| failed(bad("data", &error)))?;
        kinds = read(&lua, staged.name, &raw, pool).map_err(|short| (index, short))?;
        check(staged.name, &kinds).map_err(failed)?;
    }
    Ok(Data::freeze(kinds))
}

/// Runs the data script at `path`, compiled to `bytecode`, with `data` in its globals, from what's
/// left of its mod's budget.
fn run(
    host: &mut Host,
    world: &mut World,
    data: &Table,
    path: &str,
    bytecode: &[u8],
) -> Result<()> {
    let env = environment(&host.lua).map_err(|error| bad(path, &error))?;
    env.raw_set("data", data.clone())
        .map_err(|error| bad(path, &error))?;
    *host.shared.loading.borrow_mut() = Some(Loading::new(path, None));
    let (lua, shared) = (&host.lua, &host.shared);
    let ran = lent(shared, world, || {
        let chunk = lua.load(bytecode).set_name(format!("={path}"));
        let chunk = chunk.set_mode(ChunkMode::Binary).set_environment(env);
        calling(shared);
        chunk.into_function()?.call::<()>(())
    });
    let loading = host.shared.loading.borrow_mut().take();
    let loading = loading.expect("the data script's loading is kept until it's run");
    if let Err(error) = ran {
        let refused = loading.refused;
        return Err(refused.unwrap_or_else(|| data_bad(format!("{path}: {error}"))));
    }
    if let Some(declared) = loading.declared {
        let what = format!(
            "{path} declares `{}`, but a data script declares prototypes, not components",
            declared.component
        );
        return Err(data_bad(what));
    }
    Ok(())
}

/// What `data.extend` costs for each prototype it puts in `data.raw`, in interrupts: it reads the
/// prototype's `type` and `name`, and sets it in its kind's table. A budget of them lasted 1.1 to
/// 1.3 times a loop's, in release.
const EXTENDED: u64 = 160;

/// What `gg.data` costs for each value it makes of the frozen data, in interrupts, besides a text's
/// bytes at [`TEXT_MADE`]'s rate. A budget of them lasted 0.8 times a loop's, in release.
const VALUE_MADE: u64 = 32;

/// The bytes of a text `gg.data` makes that cost an interrupt.
const TEXT_MADE: u64 = 16;

/// `data.extend(prototypes)`: puts each prototype of the list in `data.raw`, by its `type` and
/// `name`, replacing one of the same.
///
/// Each prototype costs [`EXTENDED`] interrupts of the stage's budget, so a loop of calls on a long
/// list fails past it, as one that never ends does.
fn extend(lua: &Lua, raw: &Table, list: Table) -> mlua::Result<()> {
    for (at, prototype) in list.sequence_values::<Lua_>().enumerate() {
        super::charge(lua, EXTENDED)?;
        let Lua_::Table(prototype) = prototype? else {
            let message = format!("`data.extend`'s item {} isn't a prototype's table", at + 1);
            return Err(mlua::Error::external(data_bad(message)));
        };
        let field = |key: &str| match prototype.raw_get::<Lua_>(key) {
            Ok(Lua_::String(text)) => Ok(text),
            _ => {
                let message = format!(
                    "`data.extend`'s item {} has no `{key}`, a string, which every prototype has",
                    at + 1
                );
                Err(mlua::Error::external(data_bad(message)))
            }
        };
        let (kind, name) = (field("type")?, field("name")?);
        let kinds = match raw.raw_get::<Lua_>(&kind)? {
            Lua_::Table(kinds) => kinds,
            _ => {
                let kinds = lua.create_table()?;
                raw.raw_set(&kind, &kinds)?;
                kinds
            }
        };
        kinds.raw_set(name, prototype)?;
    }
    Ok(())
}

/// The `data.bad` error saying `what`.
fn data_bad(what: String) -> Error {
    Error::new(codes::DATA_BAD, what)
}

/// Kinds of prototypes, each by name, as [`read`] makes them.
type Kinds = BTreeMap<String, BTreeMap<String, Prototype>>;

/// Reads `raw`, `data.raw` in `lua` after mod `name`'s scripts, as kinds of prototypes, making no
/// more than `pool` has left. What it makes comes off `pool`.
///
/// Fails with:
///
/// - [`Short::Failed`] of `data.bad`, naming the mod and the key, where a key isn't a string, a
///   value isn't a bool, a finite number, a string, a vector or a table of them, a table is both
///   list and keyed, tables nest past [`DEPTH`], the values pass [`MOST_VALUES`] or their strings
///   [`MOST_TEXT`] bytes, or a prototype's `type` or `name` isn't where it is;
/// - [`Short::Read`] where they pass what `pool` has left, below those.
fn read(lua: &Lua, name: &str, raw: &Table, pool: &mut Pool) -> std::result::Result<Kinds, Short> {
    let mut reader = Reader {
        lua: lua.clone(),
        left: Left {
            values: MOST_VALUES.min(pool.values),
            text: MOST_TEXT.min(pool.text),
            pooled: (pool.values < MOST_VALUES, pool.text < MOST_TEXT),
            drained: false,
        },
        roomed: 0,
        tables: BTreeMap::new(),
        kinds: BTreeMap::new(),
        nodes: Vec::new(),
    };
    let start = (reader.left.values, reader.left.text);
    let read = reader.read(raw);
    let Left {
        values,
        text,
        drained,
        ..
    } = reader.left;
    pool.values -= start.0 - values;
    pool.text -= start.1 - text;
    #[cfg(test)]
    READ.with(|read| read.set(read.get() + (start.0 - values)));
    match read {
        Ok(kinds) => Ok(kinds),
        Err(_) if drained => Err(Short::Read),
        Err(what) => Err(Short::Failed(data_bad(format!("mod `{name}`: {what}")))),
    }
}

/// Reads `data.raw`: walks each of its tables once, and copies a table reached again from what the
/// walk made.
///
/// - A table's walk costs its capacity, which its values don't show. So walking it once for each
///   place that holds it could hang the load. Each walk counts the table's room in `left` first
///   ([`Reader::room`]).
/// - A node holds the tables in it by place, not as copies. Keeping a copy of each table would
///   cost up to [`DEPTH`] times what `left` counts.
/// - A pointer names one table for a whole read, because every table read is reachable from
///   `data.raw` and no Luau runs while reading.
struct Reader {
    /// The data stage's VM, which holds the tables.
    lua: Lua,
    left: Left,
    /// The values `left` counted for tables' room so far ([`Reader::room`]), which a node's copy
    /// doesn't count.
    roomed: usize,
    /// Each table walked as data, by its pointer, as its place in `nodes`.
    tables: BTreeMap<*const c_void, usize>,
    /// Each table of prototypes walked, by its pointer: its prototypes' names and places in
    /// `nodes`.
    kinds: BTreeMap<*const c_void, Vec<(String, usize)>>,
    nodes: Vec<Node>,
}

/// A table walked once, and what a copy of it costs.
struct Node {
    held: Holds,
    /// Values in a copy, itself included.
    values: usize,
    /// Bytes of strings in a copy, keys included.
    text: usize,
    /// Levels of tables in it, itself included: 1 if it holds no table.
    height: usize,
}

/// What a walked table holds.
enum Holds {
    /// Its values for keys 1 to its length.
    List(Vec<Item>),
    /// Its values by string key, in the order the walk met them.
    Keyed(Vec<(String, Item)>),
}

/// A value in a walked table.
enum Item {
    /// A value that isn't a table.
    Value(DataValue),
    /// A table, by its place in [`Reader::nodes`].
    Table(usize),
}

impl Reader {
    /// The kinds of prototypes in `raw`, `data.raw`. Returns what's wrong otherwise.
    fn read(&mut self, raw: &Table) -> std::result::Result<Kinds, String> {
        let mut kinds = BTreeMap::new();
        self.room(raw, &At::Raw)?;
        for pair in raw.pairs::<Lua_, Lua_>() {
            let (kind, prototypes) = pair.map_err(|error| error.to_string())?;
            let kind = key_of(&kind, &At::Raw, &mut self.left)?
                .ok_or_else(|| "`data.raw` has a key that isn't a string".to_owned())?;
            let at = At::Key(&At::Raw, &kind);
            let Lua_::Table(prototypes) = prototypes else {
                return Err(format!("`{at}` isn't a table of prototypes"));
            };
            let named = self.prototypes(&prototypes, &kind, &at)?;
            kinds.insert(kind, named);
        }
        Ok(kinds)
    }

    /// Counts the room of `table`, at `at`, in `left` before it's walked: a value for each 16
    /// slots, empty or not, as an engine call's walk pays an interrupt for them
    /// ([`hooks::roomed`](super::hooks::roomed)). Fails past [`MOST_VALUES`].
    fn room(&mut self, table: &Table, at: &At<'_>) -> std::result::Result<(), String> {
        let room = super::hooks::roomed(&self.lua, table).map_err(|error| error.to_string())?;
        let room = usize::try_from(room).unwrap_or(usize::MAX);
        self.left.copy(room, 0, at)?;
        self.roomed += room;
        Ok(())
    }

    /// The prototypes of `kind` in `prototypes`, the table at `at`.
    ///
    /// Fails, saying what's wrong, where a key isn't a string, a prototype doesn't read
    /// ([`Self::table`]), or its `type` or `name` isn't where it is.
    fn prototypes(
        &mut self,
        prototypes: &Table,
        kind: &str,
        at: &At<'_>,
    ) -> std::result::Result<BTreeMap<String, Prototype>, String> {
        let pointer = prototypes.to_pointer();
        let mut named = BTreeMap::new();
        if let Some(walked) = self.kinds.get(&pointer) {
            // Another kind holds this table too: count and copy what it held then.
            for (key, node) in walked {
                self.left.copy(0, key.len(), at)?;
                let at = At::Named(at, key);
                let Node { values, text, .. } = self.nodes[*node];
                self.left.copy(values, text, &at)?;
                named.insert(key.clone(), self.prototype(*node, kind, key, &at)?);
            }
            return Ok(named);
        }
        let mut walked = Vec::new();
        self.room(prototypes, at)?;
        for pair in prototypes.pairs::<Lua_, Lua_>() {
            let (key, prototype) = pair.map_err(|error| error.to_string())?;
            let key = key_of(&key, at, &mut self.left)?
                .ok_or_else(|| format!("`{at}` has a key that isn't a string"))?;
            let at = At::Named(at, &key);
            let Lua_::Table(prototype) = prototype else {
                return Err(format!("`{at}` isn't a prototype's table"));
            };
            let node = self.table(&prototype, &at, 0)?;
            named.insert(key.clone(), self.prototype(node, kind, &key, &at)?);
            walked.push((key, node));
        }
        self.kinds.insert(pointer, walked);
        Ok(named)
    }

    /// A copy of the prototype `node`, named `name` of `kind` at `at`, without its `type` and
    /// `name`.
    ///
    /// Fails where it's a list, or its `type` or `name` isn't where it is.
    fn prototype(
        &self,
        node: usize,
        kind: &str,
        name: &str,
        at: &At<'_>,
    ) -> std::result::Result<Prototype, String> {
        let DataValue::Table(mut values) = self.copy(node) else {
            return Err(format!("`{at}` is a list, not a prototype's table"));
        };
        for (field, wanted) in [("type", kind), ("name", name)] {
            match values.remove(field) {
                None => {}
                Some(DataValue::Text(text)) if text == wanted => {}
                Some(_) => return Err(format!("`{at}.{field}` isn't `{wanted}`, where it's kept")),
            }
        }
        Ok(values)
    }

    /// `value`, at `at`, `depth` tables in, counted in `left`. Returns what's wrong otherwise.
    fn value(
        &mut self,
        value: &Lua_,
        at: &At<'_>,
        depth: usize,
    ) -> std::result::Result<Item, String> {
        if let Lua_::Table(table) = value {
            return self.table(table, at, depth).map(Item::Table);
        }
        self.left.value(at)?;
        Ok(Item::Value(match value {
            Lua_::Boolean(b) => DataValue::Bool(*b),
            Lua_::Integer(n) => DataValue::Number(*n as f64),
            Lua_::Number(x) if x.is_finite() => DataValue::Number(*x),
            Lua_::Number(_) => return Err(format!("`{at}` isn't a finite number")),
            Lua_::Vector(v) => DataValue::Vector(Vec3::new(v.x(), v.y(), v.z())),
            Lua_::String(text) => match self.left.text(text, at)? {
                Some(text) => DataValue::Text(text),
                None => return Err(format!("`{at}` isn't UTF-8")),
            },
            other => {
                return Err(format!(
                    "`{at}` is a {}, where data is a bool, a number, a string, a vector or a table",
                    other.type_name()
                ));
            }
        }))
    }

    /// The node of `table`, at `at`, `depth` tables in, counted in `left` as a copy. Returns what's
    /// wrong otherwise.
    ///
    /// A table walked before isn't walked again, unless it nests too deep here. Then walking it
    /// fails where its tables pass [`DEPTH`], as it would at its first reach.
    fn table(
        &mut self,
        table: &Table,
        at: &At<'_>,
        depth: usize,
    ) -> std::result::Result<usize, String> {
        let pointer = table.to_pointer();
        if let Some(&node) = self.tables.get(&pointer) {
            let Node {
                values,
                text,
                height,
                ..
            } = self.nodes[node];
            if depth + height <= DEPTH {
                self.left.copy(values, text, at)?;
                return Ok(node);
            }
        }
        let (before, roomed) = ((self.left.values, self.left.text), self.roomed);
        self.left.value(at)?;
        if depth >= DEPTH {
            return Err(format!(
                "`{at}` nests tables more than {DEPTH} deep, or holds itself"
            ));
        }
        self.room(table, at)?;
        let len = table.raw_len();
        let mut keyed = Vec::new();
        let (mut count, mut below) = (0, 0);
        for pair in table.pairs::<Lua_, Lua_>() {
            let (key, value) = pair.map_err(|error| format!("`{at}`: {error}"))?;
            count += 1;
            match &key {
                Lua_::String(_) => {
                    let key = key_of(&key, at, &mut self.left)?
                        .ok_or_else(|| format!("`{at}` has a key that isn't UTF-8"))?;
                    let item = self.value(&value, &At::Key(at, &key), depth + 1)?;
                    below = below.max(self.height(&item));
                    keyed.push((key, item));
                }
                Lua_::Integer(_) | Lua_::Number(_) => {}
                other => {
                    return Err(format!("`{at}` has a key that's a {}", other.type_name()));
                }
            }
        }
        let held = if keyed.is_empty() {
            if count != len {
                return Err(format!(
                    "`{at}` has number keys other than 1 to its length, as a list's are"
                ));
            }
            let mut listed = Vec::with_capacity(len);
            for index in 1..=len {
                let value: Lua_ = table.raw_get(index).map_err(|error| error.to_string())?;
                let item = self.value(&value, &At::Index(at, index), depth + 1)?;
                below = below.max(self.height(&item));
                listed.push(item);
            }
            Holds::List(listed)
        } else if count != keyed.len() {
            return Err(format!("`{at}` has both string and number keys"));
        } else {
            Holds::Keyed(keyed)
        };
        self.nodes.push(Node {
            held,
            // A copy walks nothing, so it counts no room.
            values: before.0 - self.left.values - (self.roomed - roomed),
            text: before.1 - self.left.text,
            height: 1 + below,
        });
        let node = self.nodes.len() - 1;
        self.tables.insert(pointer, node);
        Ok(node)
    }

    /// Levels of tables in `item`: 0 if it isn't one.
    fn height(&self, item: &Item) -> usize {
        match item {
            Item::Value(_) => 0,
            Item::Table(node) => self.nodes[*node].height,
        }
    }

    /// A copy of `node` as data. Its cost was counted as it was reached.
    fn copy(&self, node: usize) -> DataValue {
        let item = |item: &Item| match item {
            Item::Value(value) => value.clone(),
            Item::Table(node) => self.copy(*node),
        };
        match &self.nodes[node].held {
            Holds::List(items) => DataValue::List(items.iter().map(item).collect()),
            Holds::Keyed(items) => DataValue::Table(
                (items.iter())
                    .map(|(key, value)| (key.clone(), item(value)))
                    .collect(),
            ),
        }
    }
}

/// Where a value is in `data.raw`. It's written out only for an error, because a long key above
/// many values would cost its length for each. It names each key by its first bytes.
enum At<'a> {
    /// `data.raw`.
    Raw,
    /// A string key's value in a table: `{at}.{key}`.
    Key(&'a At<'a>, &'a str),
    /// A prototype in its kind: `{at}["{name}"]`.
    Named(&'a At<'a>, &'a str),
    /// A list's value, from 1: `{at}[{index}]`.
    Index(&'a At<'a>, usize),
}

impl std::fmt::Display for At<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Raw => f.write_str("data.raw"),
            Self::Key(at, key) => write!(f, "{at}.{}", super::shown(key.as_bytes())),
            Self::Named(at, name) => write!(f, "{at}[\"{}\"]", super::shown(name.as_bytes())),
            Self::Index(at, index) => write!(f, "{at}[{index}]"),
        }
    }
}

/// What reading `data.raw` may still make: values, and bytes of strings.
///
/// The VM's memory limit doesn't bound the read, because tables and strings may be reached from
/// many places. 15 tables, each holding the next 10 times, reach the first 10^14 times.
///
/// `pooled` says whether the load's [`Pool`] bounds the values and the text below their most, and
/// `drained` whether the read passed such a bound.
struct Left {
    values: usize,
    text: usize,
    pooled: (bool, bool),
    drained: bool,
}

impl Left {
    /// Counts the value at `at`. Fails past [`MOST_VALUES`].
    fn value(&mut self, at: &At<'_>) -> std::result::Result<(), String> {
        self.copy(1, 0, at)
    }

    /// `text` copied, or None if it isn't UTF-8, its bytes counted before. Fails past
    /// [`MOST_TEXT`], naming `at`.
    fn text(
        &mut self,
        text: &LuaString,
        at: &At<'_>,
    ) -> std::result::Result<Option<String>, String> {
        self.copy(0, text.as_bytes().len(), at)?;
        Ok(text.to_str().ok().map(|text| text.to_owned()))
    }

    /// Counts `values` values and `text` bytes of strings at `at`. Fails past [`MOST_VALUES`] or
    /// [`MOST_TEXT`], or past what the load's [`Pool`] has left.
    fn copy(&mut self, values: usize, text: usize, at: &At<'_>) -> std::result::Result<(), String> {
        let Some(values) = self.values.checked_sub(values) else {
            self.drained |= self.pooled.0;
            return Err(format!(
                "`{at}` is past the most values data may hold, {MOST_VALUES}; a table reached \
                 twice counts twice"
            ));
        };
        let Some(text) = self.text.checked_sub(text) else {
            self.drained |= self.pooled.1;
            return Err(format!(
                "`{at}` is past the most bytes of strings data may hold, {MOST_TEXT}, keys \
                 included; a string reached twice counts twice"
            ));
        };
        (self.values, self.text) = (values, text);
        Ok(())
    }
}

/// The text of `key` in the table at `at`, if it's a UTF-8 string, counted in `left`.
fn key_of(key: &Lua_, at: &At<'_>, left: &mut Left) -> std::result::Result<Option<String>, String> {
    match key {
        Lua_::String(text) => left.text(text, at),
        _ => Ok(None),
    }
}

/// Checks the prototypes of the kinds the engine reads, as docs/LUAU.md says,
/// after mod `name`.
///
/// Fails with `data.bad`, naming the mod, the prototype and its key.
fn check(name: &str, kinds: &BTreeMap<String, BTreeMap<String, Prototype>>) -> Result<()> {
    let bad = |what: String| Err(data_bad(format!("mod `{name}`: {what}")));
    let empty = BTreeMap::new();
    let items = kinds.get("item").unwrap_or(&empty);
    let recipes = kinds.get("recipe").unwrap_or(&empty);
    for (item, values) in items {
        if let Some(color) = values.get("color")
            && color.vector().is_none()
        {
            return bad(format!("item `{item}`'s `color` isn't a vector"));
        }
    }
    for (recipe, values) in recipes {
        match values.get("time").and_then(DataValue::number) {
            Some(time) if time > 0.0 => {}
            _ => return bad(format!("recipe `{recipe}`'s `time` isn't seconds above 0")),
        }
        for side in ["inputs", "outputs"] {
            let Some(listed) = values.get(side) else {
                continue;
            };
            let Some(listed) = listed.table() else {
                return bad(format!(
                    "recipe `{recipe}`'s `{side}` isn't a table of items' counts"
                ));
            };
            if listed.len() > crate::MACHINE_SLOTS {
                return bad(format!(
                    "recipe `{recipe}`'s `{side}` names more than {} items",
                    crate::MACHINE_SLOTS
                ));
            }
            for (item, count) in listed {
                if !items.contains_key(item) {
                    return bad(format!(
                        "recipe `{recipe}`'s `{side}` names `{item}`, which isn't an item"
                    ));
                }
                if !count.number().is_some_and(|count| {
                    count >= 1.0 && count.fract() == 0.0 && count <= f64::from(u16::MAX)
                }) {
                    return bad(format!(
                        "recipe `{recipe}`'s `{side}.{item}` isn't a whole count from 1 to {}",
                        u16::MAX
                    ));
                }
            }
        }
    }
    for (machine, values) in kinds.get("machine").unwrap_or(&empty) {
        if let Some(power) = values.get("power")
            && !power.number().is_some_and(|power| {
                power >= 0.0 && power.fract() == 0.0 && power <= f64::from(u32::MAX)
            })
        {
            return bad(format!(
                "machine `{machine}`'s `power` isn't a whole number from 0"
            ));
        }
        if let Some(speed) = values.get("speed")
            && !speed.number().is_some_and(|speed| speed > 0.0)
        {
            return bad(format!("machine `{machine}`'s `speed` isn't above 0"));
        }
        if let Some(listed) = values.get("recipes") {
            let Some(listed) = listed.list() else {
                return bad(format!(
                    "machine `{machine}`'s `recipes` isn't a list of recipes' names"
                ));
            };
            for recipe in listed {
                if !recipe
                    .text()
                    .is_some_and(|recipe| recipes.contains_key(recipe))
                {
                    return bad(format!(
                        "machine `{machine}`'s `recipes` names {recipe:?}, which isn't a recipe"
                    ));
                }
            }
        }
        if let Some(fields) = values.get("fields")
            && let Err(why) = trades(fields)
        {
            return bad(format!("machine `{machine}`'s `fields` {why}"));
        }
    }
    Ok(())
}

/// Checks a machine's `fields`: each of `temperature`, `gas` and `liquid` to a number, or to a
/// table of numbers `rate` and `floor`, as [`FieldSource::of_machine`](crate::FieldSource) reads
/// them. Says why not.
fn trades(fields: &DataValue) -> std::result::Result<(), String> {
    let Some(fields) = fields.table() else {
        return Err("isn't a table of fields' trades".to_owned());
    };
    for (field, trade) in fields {
        if !matches!(field.as_str(), "temperature" | "gas" | "liquid") {
            return Err(format!(
                "names `{field}`, which isn't \"temperature\", \"gas\" or \"liquid\""
            ));
        }
        let numbers = match trade {
            DataValue::Number(_) => true,
            DataValue::Table(trade) => trade.iter().all(|(key, value)| {
                matches!(key.as_str(), "rate" | "floor") && value.number().is_some()
            }),
            _ => false,
        };
        if !numbers {
            return Err(format!(
                "`{field}` isn't a second's rate, or a table of numbers `rate` and `floor`"
            ));
        }
    }
    Ok(())
}

/// Installs `gg.data`, `gg.item_kind` and `gg.item_name` in `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    gg.raw_set("data", super::hooks::function(lua, data)?)?;
    gg.raw_set("item_kind", super::hooks::function(lua, item_kind)?)?;
    gg.raw_set("item_name", super::hooks::function(lua, item_name)?)?;
    Ok(())
}

/// `gg.data(kind, name)`: prototype `name` of `kind` as a new read-only table, or nil. Without a
/// name, every prototype of `kind`, by name.
///
/// It needs no capability: data is every mod's to read. It may be called in a chunk, which keeps
/// what it returns.
fn data(lua: &Lua, (kind, name): (LuaString, Option<LuaString>)) -> mlua::Result<Lua_> {
    shared(|shared| {
        let data = shared.data.borrow().borrow().clone();
        let kind = kind.to_str()?;
        let Some(name) = name else {
            let prototypes = data.of(&kind);
            let table = lua.create_table()?;
            for (name, prototype) in prototypes {
                table.raw_set(name, table_of(lua, prototype)?)?;
            }
            table.set_readonly(true);
            return Ok(Lua_::Table(table));
        };
        let Some(prototype) = data.get(&kind, &name.to_str()?) else {
            return Ok(Lua_::Nil);
        };
        Ok(Lua_::Table(table_of(lua, prototype)?))
    })
}

/// `values` as a new read-only Luau table.
fn table_of(lua: &Lua, values: &BTreeMap<String, DataValue>) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    for (key, value) in values {
        super::charge(lua, (key.len() as u64).div_ceil(TEXT_MADE))?;
        table.raw_set(key.as_str(), lua_of(lua, value)?)?;
    }
    table.set_readonly(true);
    Ok(table)
}

/// `value` as a Luau value, paying for it from the call's budget: [`VALUE_MADE`] interrupts, and a
/// text's bytes.
fn lua_of(lua: &Lua, value: &DataValue) -> mlua::Result<Lua_> {
    let text = match value {
        DataValue::Text(text) => (text.len() as u64).div_ceil(TEXT_MADE),
        _ => 0,
    };
    super::charge(lua, VALUE_MADE + text)?;
    Ok(match value {
        DataValue::Bool(b) => Lua_::Boolean(*b),
        DataValue::Number(x) => Lua_::Number(*x),
        DataValue::Text(text) => Lua_::String(lua.create_string(text)?),
        DataValue::Vector(v) => Lua_::Vector(mlua::Vector::new(v.x, v.y, v.z, 0.0)),
        DataValue::List(list) => {
            let table = lua.create_table_with_capacity(list.len(), 0)?;
            for value in list {
                table.raw_push(lua_of(lua, value)?)?;
            }
            table.set_readonly(true);
            Lua_::Table(table)
        }
        DataValue::Table(values) => Lua_::Table(table_of(lua, values)?),
    })
}

/// `gg.item_kind(name)`: the kind number of item `name` on a belt, or nil.
fn item_kind(_: &Lua, name: LuaString) -> mlua::Result<Option<u32>> {
    shared(|shared| Ok(shared.data.borrow().borrow().item_kind(&name.to_str()?)))
}

/// `gg.item_name(kind)`: the name of the item of kind number `kind`, or nil.
///
/// It pays for the name's bytes before it makes the string, because a mod's data may have made
/// the name long ([`hooks::making`](super::hooks::making)).
fn item_name(lua: &Lua, kind: f64) -> mlua::Result<Option<LuaString>> {
    shared(|shared| {
        let data = shared.data.borrow();
        let data = data.borrow();
        let name = (kind >= 0.0 && kind.fract() == 0.0 && kind <= f64::from(u32::MAX))
            .then(|| data.item_name(kind as u32))
            .flatten();
        let Some(name) = name else {
            return Ok(None);
        };
        super::charge(lua, super::hooks::making(name.len() as u64))?;
        lua.create_string(name).map(Some)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the data stage over mods named `a`, `b`… holding one data script each.
    fn staged(scripts: &[&str]) -> std::result::Result<Data, (usize, Error)> {
        let names = ["a", "b", "c", "d"];
        let files: Vec<Vec<(String, String)>> = scripts
            .iter()
            .map(|text| vec![("data.luau".to_owned(), (*text).to_owned())])
            .collect();
        let mods: Vec<Staged<'_>> = (files.iter().zip(names))
            .map(|(files, name)| Staged { name, files })
            .collect();
        first(&mods)
    }

    /// Runs the data stage over `mods`, as a load's first run does.
    fn first(mods: &[Staged<'_>]) -> std::result::Result<Data, (usize, Error)> {
        let mut pool = Pool::LOAD;
        stage(mods, &Compiles::default(), None, &mut pool).map_err(|(at, short)| match short {
            Short::Failed(error) => (at, error),
            Short::Spent => unreachable!("a load's first run has no reruns' interrupts to spend"),
            Short::Read => unreachable!("a stage of a few mods reads within the pool"),
        })
    }

    /// A data script's `pcall` gets `data.extend`'s error as a string with its code, as it gets
    /// any engine function's.
    ///
    /// Where the engine raised mlua's errors, it got userdata.
    #[test]
    fn data_extend_raises_its_errors_as_strings() {
        let extended = "local ok, error = pcall(data.extend, { 5 })\n\
                        assert(not ok and type(error) == \"string\", type(error))\n\
                        assert(string.find(error, \"[data.bad]\", 1, true), error)";
        let staged = staged(&[extended]);
        assert!(staged.is_ok(), "{:?}", staged.err());
    }

    /// Data that doesn't read fails with `data.bad`, naming the mod that left it and the key.
    #[test]
    fn bad_data_names_its_mod_and_key() {
        let item = "data.extend({{type = \"item\", name = \"ore\"}})";
        let cases = [
            (
                "data.extend({{type = \"recipe\", name = \"r\", time = 0}})",
                "recipe `r`'s `time`",
            ),
            (
                "data.extend({{type = \"recipe\", name = \"r\", time = 1, inputs = {gold = 1}}})",
                "recipe `r`'s `inputs` names `gold`",
            ),
            (
                "data.extend({{type = \"recipe\", name = \"r\", time = 1, outputs = {ore = 0.5}}})",
                "recipe `r`'s `outputs.ore`",
            ),
            (
                "data.extend({{type = \"machine\", name = \"m\", power = -1}})",
                "machine `m`'s `power`",
            ),
            (
                "data.extend({{type = \"machine\", name = \"m\", recipes = {\"none\"}}})",
                "machine `m`'s `recipes`",
            ),
            (
                "data.extend({{type = \"machine\", name = \"m\", fields = {fire = 1}}})",
                "machine `m`'s `fields` names `fire`",
            ),
            (
                "data.extend({{type = \"machine\", name = \"m\",\n\
                    fields = {gas = {rate = -1, least = 0}}}})",
                "machine `m`'s `fields` `gas` isn't",
            ),
            (
                "data.extend({{type = \"recipe\", name = \"r\", time = 1,\n\
                    inputs = {a = 1, b = 1, c = 1, d = 1, e = 1}}})",
                "names more than 4 items",
            ),
            ("data.raw.item.ore.color = 3", "item `ore`'s `color`"),
            ("data.raw.item.ore.f = function() end", "].f` is a function"),
            ("data.extend({{type = \"item\"}})", "has no `name`"),
            ("error(\"no\")", "no"),
            ("gg.declare(\"Mine\", {})", "declares `Mine`"),
        ];
        for (script, says) in cases {
            let (at, error) = staged(&[item, script]).expect_err(script);
            let message = error.to_string();
            assert_eq!(
                (at, error.code().as_str()),
                (1, "data.bad"),
                "{script}: {message}"
            );
            assert!(message.contains(says), "{script}: {message}");
        }
        assert_eq!(staged(&[item]).expect("data").items(), 1);
        let (_, error) = staged(&["--!native\nlocal a = 1"]).expect_err("a header");
        assert_eq!(error.code(), "script.header");
    }

    /// Data is counted each time it's reached, so what many places hold can't make more than the
    /// most values or bytes of strings. Past them, the mod fails with `data.bad`. A table's walk
    /// also counts its room.
    ///
    /// Within the most, shared data reads as copies do, and a long key above many values costs
    /// its length once.
    #[test]
    fn data_is_counted_each_time_it_s_reached() {
        let extend = "\ndata.extend({{ type = \"item\", name = \"x\", v = v }})";
        let refused = [
            // 11 tables, each holding the next 4 times: 2,446,677 values.
            (
                "local v = { 1 }\nfor _ = 1, 10 do v = { v, v, v, v } end",
                "most values",
            ),
            // A string of 1 MiB, 65 times.
            (
                "local v = table.create(65, string.rep(\"x\", 1048576))",
                "most bytes of strings",
            ),
            // A key of 1 MiB, in 65 tables.
            (
                "local k = string.rep(\"k\", 1048576)\nlocal v = {}\n\
                 for i = 1, 65 do v[i] = { [k] = 1 } end",
                "most bytes of strings",
            ),
            // 15 tables, each holding the next 10 times: the first reached 10^14 times.
            (
                "local v = { 1 }\nfor _ = 1, 14 do v = { v, v, v, v, v, v, v, v, v, v } end",
                "most values",
            ),
        ];
        for (script, says) in refused {
            let script = format!("{script}{extend}");
            let (at, error) = staged(&[script.as_str()]).expect_err(&script);
            let message = error.to_string();
            assert_eq!(
                (at, error.code().as_str()),
                (0, "data.bad"),
                "{script}: {message}"
            );
            assert!(message.contains(says), "{script}: {message}");
        }
        // The prototype, its `type`, `name` and `v`, and `v`'s numbers, with each table's room: a
        // value for each 16 slots of `data.raw`'s, the kind's and the prototype's, 1, 1 and 4
        // slots, and of `v`'s, as many as its numbers. A million values at most: 941,169 numbers
        // count 941,169 + 7 + 58,824. Where the room counted nothing, 999,996 fit.
        let listing = |count: usize| format!("local v = table.create({count}, 0){extend}");
        assert!(staged(&[listing(941_169).as_str()]).is_ok());
        for count in [941_170, 999_996] {
            let (_, error) = staged(&[listing(count).as_str()]).expect_err("past the most");
            assert!(
                error.to_string().contains("most values"),
                "{count}: {error}"
            );
        }
        // Recipes holding `inputs` as given, one with a key of 1 MiB above 100,000 numbers.
        let recipes = |a: &str, b: &str| {
            let long = "{ [string.rep(\"k\", 1048576)] = table.create(100000, 1) }";
            format!(
                "local inputs = {{ ore = 1 }}\n\
                 data.extend({{\n\
                     {{ type = \"item\", name = \"ore\" }},\n\
                     {{ type = \"recipe\", name = \"a\", time = 1, inputs = {a}, long = {long} }},\n\
                     {{ type = \"recipe\", name = \"b\", time = 1, inputs = {b} }},\n\
                 }})"
            )
        };
        let shared = staged(&[recipes("inputs", "inputs").as_str()]).expect("shared");
        let copied = staged(&[recipes("{ ore = 1 }", "{ ore = 1 }").as_str()]).expect("copied");
        assert_eq!(shared.digest(), copied.digest());
        let inputs = |name: &str| (shared.get("recipe", name)?.get("inputs")).cloned();
        assert_eq!(inputs("a"), inputs("b"));
        assert!(inputs("a").is_some());
    }

    /// A table is walked once however many places hold it, so its capacity, which its values
    /// don't show, can't hang the load. Shared tables still read as copies do, at any depth, and
    /// fail where copies would.
    #[test]
    fn a_table_is_walked_once_however_many_places_hold_it() {
        // Empty tables with room for millions of values, held 100,000 times. Walking them each
        // time took about a minute.
        let held = [
            (
                "local e = table.create(2500000)\nlocal v = table.create(100000, e)\n\
                 data.extend({ { type = \"item\", name = \"x\", v = v } })",
                1,
            ),
            (
                "local e = table.create(1000000)\n\
                 for i = 1, 60000 do data.raw[\"k\" .. i] = e end",
                60_000,
            ),
        ];
        for (script, kinds) in held {
            let start = std::time::Instant::now();
            let data = staged(&[script]).expect(script);
            let took = start.elapsed();
            assert_eq!(data.kinds().count(), kinds, "{script}");
            assert!(
                took < std::time::Duration::from_secs(10),
                "{script}: {took:?}"
            );
        }
        // `deep(n)` makes tables `n` deep, which a prototype's `v` holds 1 or 2 tables below.
        let deep = "local function deep(n)\n\
                        local d = { 1 }\n\
                        for _ = 2, n do d = { d } end\n\
                        return d\n\
                    end\n";
        let item = "data.extend({ { type = \"item\", name = \"x\", v = v } })";
        let script = |v: &str| format!("{deep}{v}\n{item}");
        // 14 deep fits 1 table below `v`, then fails 2 below, at its 16th table.
        let v = "local d = deep(14)\nlocal v = { d, { d } }";
        let (_, error) = staged(&[script(v).as_str()]).expect_err("too deep the second time");
        let at = format!("data.raw.item[\"x\"].v[2]{}", "[1]".repeat(14));
        let says = format!("`{at}` nests tables more than {DEPTH} deep, or holds itself");
        assert!(error.to_string().ends_with(&says), "{error}");
        let (_, error) = staged(&[script("local v = {}\nv[1] = v").as_str()]).expect_err("itself");
        assert!(error.to_string().contains("holds itself"), "{error}");
        // 13 deep fits 2 tables below `v`, then 1.
        let digest = |v: &str| staged(&[script(v).as_str()]).expect(v).digest();
        assert_eq!(
            digest("local d = deep(13)\nlocal v = { { d }, d }"),
            digest("local v = { { deep(13) }, deep(13) }")
        );
        // Two kinds holding one table of prototypes read as two kinds holding copies.
        let kinds = |b: &str| format!("data.raw.a = {{ x = {{ n = 1 }} }}\ndata.raw.b = {b}");
        let shared = staged(&[kinds("data.raw.a").as_str()]).expect("shared");
        let copied = staged(&[kinds("{ x = { n = 1 } }").as_str()]).expect("copied");
        assert_eq!(shared.digest(), copied.digest());
        assert_eq!(shared.get("a", "x"), shared.get("b", "x"));
        assert!(shared.get("b", "x").is_some());
    }

    /// A mod's data scripts share one budget, however many it lists: one script under two names,
    /// as links or a name's case on macOS and Windows give, runs past it, and the mod fails with
    /// `data.bad`, naming its load. Listed once, it runs.
    #[test]
    fn a_mod_s_data_scripts_share_one_budget() {
        let spending = "local n = 0\nfor i = 1, 600000 do n += 1 end".to_owned();
        let staging = |names: &[&str]| {
            let files: Vec<(String, String)> = (names.iter())
                .map(|name| ((*name).to_owned(), spending.clone()))
                .collect();
            first(&[Staged {
                name: "a",
                files: &files,
            }])
        };
        assert!(staging(&["data.luau"]).is_ok());
        let (at, error) = staging(&["data.luau", "DATA.luau"]).expect_err("past the budget");
        let message = error.to_string();
        assert_eq!((at, error.code().as_str()), (0, "data.bad"), "{message}");
        assert!(
            message.contains("a/DATA.luau:2: the mod's load ran past its budget"),
            "{message}"
        );
    }

    /// A rerun's data stage gives each mod what the reruns have left, at most a budget, and stops
    /// as `Spent` where a mod runs past it. Each script compiles once, however often it runs.
    #[test]
    fn a_rerun_s_data_stage_stops_where_its_interrupts_run_out() {
        let spending = |name: &str| {
            let text = format!(
                "local n = 0\nfor i = 1, 600000 do n += 1 end\n\
                 data.extend({{ {{ type = \"item\", name = \"{name}\" }} }})"
            );
            vec![("data.luau".to_owned(), text)]
        };
        let files = [spending("x"), spending("y"), spending("z")];
        let mods: Vec<Staged<'_>> = (files.iter().zip(["a", "b", "c"]))
            .map(|(files, name)| Staged { name, files })
            .collect();
        let compiles = Compiles::default();
        let compiled = || super::super::compile::COMPILED.with(std::cell::Cell::get);
        let before = compiled();
        let mut left = 2_000_000;
        let mut pool = Pool::LOAD;
        let data = stage(&mods, &compiles, Some(&mut left), &mut pool);
        let data = data.expect("within the reruns' interrupts");
        assert_eq!(data.items(), 3);
        let expected_hi = 200_000u64.saturating_sub(super::super::mods::RERUN_VM_START);
        let expected_lo = expected_hi.saturating_sub(15_000);
        assert!(
            (expected_lo..=expected_hi).contains(&left),
            "{left} left (expected {expected_lo}..={expected_hi})"
        );
        let mut left = 1_000_000;
        let stopped = stage(&mods, &compiles, Some(&mut left), &mut pool).map(drop);
        assert!(matches!(stopped, Err((1, Short::Spent))));
        assert_eq!((left, compiled() - before), (0, 3));
        // A rerun pool smaller than VM startup stops at mod 0 before starting the data VM.
        let mut left = super::super::mods::RERUN_VM_START - 1;
        let stopped = stage(&mods, &compiles, Some(&mut left), &mut pool).map(drop);
        assert!(matches!(stopped, Err((0, Short::Spent))));
        assert_eq!(left, 0);
    }

    /// `data.extend` pays for each prototype from its mod's budget, so a data script extending by a
    /// long list over and over fails past it with `data.bad`, naming its load and line, as a loop
    /// that never ends does. Once, it loads.
    ///
    /// Where `data.extend` cost one interrupt at any length, the loop's 128,000 prototypes loaded.
    #[test]
    fn data_extend_pays_for_each_prototype() {
        let list = "local list = {}\n\
             for i = 1, 2000 do list[i] = { type = \"thing\", name = \"t\" .. i } end\n";
        let once = format!("{list}data.extend(list)");
        assert_eq!(staged(&[&once]).map(|data| data.items()).ok(), Some(0));
        let looped = format!("{list}for i = 1, 64 do data.extend(list) end");
        let (at, error) = staged(&[&looped]).expect_err("past the budget");
        let message = error.to_string();
        assert_eq!((at, error.code().as_str()), (0, "data.bad"), "{message}");
        assert!(
            message.contains("a/data.luau:3: the mod's load ran past its budget"),
            "{message}"
        );
    }

    /// `gg.data` pays for each value it makes, so a loop reading a big prototype over and over
    /// fails past its budget, as one that never ends does. Once, it reads.
    ///
    /// Where a read cost one interrupt at any size, the loop's 320,000 values loaded.
    #[test]
    fn gg_data_pays_for_each_value_it_makes() {
        let script = "local values = {}\n\
             for i = 1, 5000 do values[i] = i end\n\
             data.extend({ { type = \"thing\", name = \"big\", values = values } })";
        let data = staged(&[script]).expect("staged");
        let mut host = Host::new(None).expect("Luau starts");
        host.limit_budget();
        *host.shared.data.borrow_mut() = crate::luau::Common::new(data);
        let mut world = World::default();
        let reading = |reads: u32| {
            format!(
                "local n = 0\n\
                 for i = 1, {reads} do n += #gg.data(\"thing\", \"big\").values end\n\
                 return gg.declare(\"Read{reads}\", {{ n = n }})"
            )
        };
        host.load(&mut world, "scripts/once.luau", reading(1))
            .expect("one read fits");
        let error = (host.load(&mut world, "scripts/many.luau", reading(64)))
            .expect_err("64 reads run past the budget");
        let message = error.to_string();
        assert!(
            message.contains("scripts/many.luau:2: the call into the script ran past its budget"),
            "{message}"
        );
    }

    /// `gg.item_name` pays for the name it makes, so a loop reading a long name over and over fails
    /// past its budget, as one that never ends does. Once, it reads.
    ///
    /// Where a read cost one interrupt at any length, the loop's 64 MiB loaded.
    #[test]
    fn gg_item_name_pays_for_the_name_it_makes() {
        let script = "data.extend({ { type = \"item\", name = string.rep(\"i\", 1048576) } })";
        let data = staged(&[script]).expect("staged");
        let mut host = Host::new(None).expect("Luau starts");
        host.limit_budget();
        *host.shared.data.borrow_mut() = crate::luau::Common::new(data);
        let mut world = World::default();
        let reading = |reads: u32| {
            format!(
                "local n = 0\n\
                 for i = 1, {reads} do n += #gg.item_name(0) end\n\
                 return gg.declare(\"Named{reads}\", {{ n = n }})"
            )
        };
        host.load(&mut world, "scripts/once.luau", reading(1))
            .expect("one read fits");
        let error = (host.load(&mut world, "scripts/many.luau", reading(64)))
            .expect_err("64 reads run past the budget");
        let message = error.to_string();
        assert!(
            message.contains("scripts/many.luau:2: the call into the script ran past its budget"),
            "{message}"
        );
    }

    /// Prints how long a budget of `data.extend`'s prototypes, and of `gg.data`'s values, lasts
    /// beside one of `while true do end`. [`EXTENDED`] and [`VALUE_MADE`] are set from it, in
    /// release:
    /// `cargo test -p gg-engine --release --lib data_charges_last -- --ignored --nocapture`.
    ///
    /// Each time is the least of three, because others' work on the machine only slows a run.
    #[test]
    #[ignore = "a measure, for release builds"]
    fn data_charges_last_about_a_loop_s_budget() {
        use std::time::Instant;
        let least = |run: &dyn Fn() -> f64| (0..3).map(|_| run()).fold(f64::MAX, f64::min);
        let staging = |script: &str| {
            let start = Instant::now();
            staged(&[script]).expect_err("past the budget");
            start.elapsed().as_secs_f64()
        };
        let looped = least(&|| staging("while true do end"));
        let extended = least(&|| {
            staging(
                "local list = {}\n\
                 for i = 1, 4096 do list[i] = { type = \"thing\", name = \"t\" .. i } end\n\
                 while true do data.extend(list) end",
            )
        });
        let script = "local values = {}\n\
             for i = 1, 4096 do values[i] = i end\n\
             data.extend({ { type = \"thing\", name = \"big\", values = values } })";
        let data = crate::luau::Common::new(staged(&[script]).expect("staged"));
        let made = least(&|| {
            let mut host = Host::new(None).expect("Luau starts");
            host.limit_budget();
            *host.shared.data.borrow_mut() = data.clone();
            let mut world = World::default();
            let text = "while true do local d = gg.data(\"thing\", \"big\") end".to_owned();
            let start = Instant::now();
            host.load(&mut world, "made.luau", text)
                .expect_err("past the budget");
            start.elapsed().as_secs_f64()
        });
        for (name, took) in [("data.extend", extended), ("gg.data", made)] {
            let times = took / looped;
            eprintln!(
                "{name:12} {:8.3} ms  {times:5.2} times a loop's",
                took * 1e3
            );
        }
    }

    /// A data script reaches no world: calls that change one fail as a loading chunk's do, and
    /// those needing a capability fail as ungranted.
    #[test]
    fn a_data_script_reaches_no_world() {
        let (_, error) = staged(&["gg.spawn()"]).expect_err("a spawn");
        assert_eq!(error.code(), "script.loading");
        let (_, error) = staged(&["gg.component(\"Transform\")"]).expect_err("a type");
        assert_eq!(error.code(), "mod.ungranted");
    }
}
