//! Luau's hooks, reached only through mlua's raw API.
//!
//! - The interrupt holds each call into a script to its budget, and a mod's calls in a tick to
//!   their deadline. In development builds, it also stops the call on a pause. The engine's patch
//!   of Luau, in `vendor/luau0-src`, passes it the cost of work at a safepoint, and charges work
//!   inside an operation to [`charge`].
//! - In development builds: breakpoints, steps and the stack a stop reads.
//! - The power `^` computes ([`gg_luau_pow`]), a symbol the patched Luau links to.
//!
//! [`super`] decides what to do at each.
//!
//! This module also reads function upvalues, and where a function's code is, for [`super`]'s
//! check of what a chunk keeps. It checks the integers Luau's libraries read, and charges their
//! work to the call's budget ([`CHECKED`]). The engine's own functions pay for their arguments too
//! ([`CALLS`]), and for what they read of the world, at the rates here. They raise their errors as
//! Luau strings ([`function`]).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{CStr, c_int};
#[cfg(feature = "dev")]
use std::mem;
use std::sync::OnceLock;
use std::{panic, process, ptr};

use Cast::{Int, Long, LongNumber};
#[cfg(feature = "dev")]
use gg_api::StopReason;
use gg_core::math::libm;
use mlua::state::RawLua;
use mlua::{FromLuaMulti, Function, IntoLuaMulti, Lua, MultiValue, Table, Value, Variadic, ffi};

use super::Interrupt;
use super::patterns::{self, Failed, Matcher, POSITION, UNFINISHED};

/// How a library function makes an integer of a number.
///
/// It is a C cast (Luau's `luai_num2int` and `luai_num2unsigned`), undefined past the type's range.
/// There, x86-64 and ARM64 give different integers, and NaN gives others again.
#[derive(Clone, Copy)]
enum Cast {
    /// To `int`, like `luaL_checkinteger`. A string is converted to a number first.
    Int,
    /// To `long long`, like `luaL_checkunsigned` before it keeps the low 32 bits. A string is
    /// converted first.
    Long,
    /// To `long long`, like `string.pack`'s integer options. A string isn't converted.
    LongNumber,
}

impl Cast {
    /// Whether `n` casts alike everywhere: finite, and within the type's range once its fraction
    /// is cut.
    fn defined(self, n: f64) -> bool {
        match self {
            Self::Int => n > -2_147_483_649.0 && n < 2_147_483_648.0,
            Self::Long | Self::LongNumber => {
                (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&n)
            }
        }
    }
}

/// What of its arguments a [`Checked`] function reads as integers.
enum Reads {
    /// The arguments at `at` (positions from 1) and from `rest`'s position on, each with its cast.
    ///
    /// They are read only when there are at least `least` arguments. `table.insert`'s second
    /// argument is a value when there are two.
    Args {
        at: &'static [(c_int, Cast)],
        rest: Option<(c_int, Cast)>,
        least: c_int,
    },
    /// What `string.format`'s format string says ([`formatted`]).
    Format,
}

/// The arguments at `at` ([`Reads::Args`]).
const fn at(at: &'static [(c_int, Cast)]) -> Reads {
    Reads::Args {
        at,
        rest: None,
        least: 0,
    }
}

/// Every argument from `from` on, cast as `cast` ([`Reads::Args`]).
const fn from(from: c_int, cast: Cast) -> Reads {
    Reads::Args {
        at: &[],
        rest: Some((from, cast)),
        least: 0,
    }
}

/// A library function whose call is checked before it runs: its integer arguments, and its work,
/// which it pays for from the call's budget.
///
/// `library` is `None` for a global. `builtin` means the compiler may still call it as a builtin,
/// because its fast path casts nothing. `replaced` runs in place of Luau's function. `kept` is a C
/// function that `replaced` passes on, made a closure once a VM ([`check_library`]).
struct Checked {
    library: Option<&'static CStr>,
    name: &'static CStr,
    reads: Reads,
    costs: Costs,
    builtin: bool,
    replaced: Option<ffi::lua_CFunction>,
    kept: Option<ffi::lua_CFunction>,
}

/// A [`Checked`] function whose work costs no more than its call's interrupt.
const fn checked(library: Option<&'static CStr>, name: &'static CStr, reads: Reads) -> Checked {
    charged(library, name, reads, free)
}

/// A [`Checked`] function whose work `costs` charges.
const fn charged(
    library: Option<&'static CStr>,
    name: &'static CStr,
    reads: Reads,
    costs: Costs,
) -> Checked {
    Checked {
        library,
        name,
        reads,
        costs,
        builtin: false,
        replaced: None,
        kept: None,
    }
}

/// Pays for a [`Checked`] function's work before it runs, from its arguments alone, so every peer
/// pays alike ([`super::spend`]).
///
/// `None` past the budget, which it leaves empty. An argument the function refuses costs nothing,
/// because the function fails before its work.
///
/// # Safety
///
/// `state` runs the function, and these are its arguments.
type Costs = unsafe fn(*mut ffi::lua_State) -> Option<()>;

/// What a kind of library work costs: `interrupts` for each `units` of it.
///
/// Each rate is set so that a budget of its work lasts about as long as one of `while true do end`,
/// which interrupts at each turn: 2.1 to 2.4 ms on an M5 Max, in release, 2.2 ns an interrupt.
/// Each rate's doc gives how long a budget of its work lasted beside that, as
/// `charges_last_about_a_loop_s_budget` prints it. About right matters more than exact: a budget
/// of any work lasts milliseconds, and no call's work goes unpaid.
#[derive(Clone, Copy)]
struct Rate {
    units: u64,
    interrupts: u64,
}

impl Rate {
    /// The interrupts `units` of the work cost, rounded up.
    const fn cost(self, units: u64) -> u64 {
        units.saturating_mul(self.interrupts).div_ceil(self.units)
    }
}

/// Bytes set in memory held: `buffer.fill`, and `buffer.create`'s zeros. A budget of them lasted
/// 0.9 times a loop's, and 0.5.
const FILLED: Rate = Rate {
    units: 256,
    interrupts: 1,
};

/// Bytes copied within memory held: `buffer.copy` and `buffer.writestring`. A budget lasted 0.4
/// times a loop's for `buffer.copy`.
const COPIED: Rate = Rate {
    units: 64,
    interrupts: 1,
};

/// Bytes of a new string or buffer: `string.rep`, `string.sub`, `buffer.readstring`,
/// `buffer.fromstring`, `buffer.tostring`, what `string.unpack` reads, `string.format`'s strings,
/// and `table.concat`'s strings and separators. Most of their time is fresh memory's. A budget
/// lasted 1.1 to 1.4 times a loop's, of strings `string.unpack` read 1.1 to 1.3, and of a string
/// field's reads 1.4 ([`making`]).
const MADE: Rate = Rate {
    units: 16,
    interrupts: 1,
};

/// Bytes read one at a time: `string.lower`, `string.upper`, `string.reverse`, `utf8.len` and
/// `string.format`'s text. A budget lasted 0.5 to 1.9 times a loop's: `utf8.len` of two-byte
/// characters the most.
const READ: Rate = Rate {
    units: 2,
    interrupts: 1,
};

/// Bytes parsed one at a time: the formats of `string.pack` and `string.packsize`, and what
/// `string.pack` writes. `string.unpack`'s format costs twice. A budget lasted 0.5 to 1 times a
/// loop's.
const PARSED: Rate = Rate {
    units: 1,
    interrupts: 1,
};

/// Continuation bytes a `utf8.codes` iterator steps over. A budget lasted 0.8 to 0.9 times a
/// loop's.
const SKIPPED: Rate = Rate {
    units: 4,
    interrupts: 1,
};

/// Bytes of a string the engine converts to a number as Luau's libraries would read it: an argument
/// the integer checks read ([`number`]), one a function's cost reads ([`integer`]), and the place a
/// `utf8.codes` iterator is given ([`coded`]). Each pays, though the check refuses it, and the
/// library function converts it again, paying as the vendored Luau's ggcharge.h charges its own
/// conversions, at the same rate. A budget of the two of 64 KiB of digits as a `utf8.codes`
/// iterator's place lasted 1 to 1.2 times a loop's, and of `string.rep`'s count refused, with the
/// error `pcall` caught, 0.95 to 1.05.
const NUMERALS: Rate = Rate {
    units: 8,
    interrupts: 3,
};

/// Steps of a pattern's match, a plain find or `string.split`, as [`patterns`] counts them as they
/// go, and the bytes `utf8.offset` steps to and over. A budget lasted 0.7 to 1.3 times a loop's
/// for each kind of step: a plain find of a byte and of a needle with a period, a find's pattern
/// read for special characters, a set scanned for its end and its bytes against a text, items
/// and back-references stepped through, `%b`, a match to its end and its copy, `string.gsub`'s
/// copies, its replacement's `%`s, its calls of a function and reads of a table, lines by
/// `string.gmatch`, and `string.split`'s pieces and its search by a needle with a period.
/// `utf8.offset`'s lasted 0.5 to 0.8.
const STEPPED: Rate = Rate {
    units: 4,
    interrupts: 1,
};

/// Table values pushed, read, written or compared: by `table.unpack`, `string.byte` and
/// `utf8.codepoint`; twice for each value `table.move`, `table.insert` and `table.remove` move,
/// `table.concat` joins, and `table.find` steps past. And the values `select` is given, which the
/// VM copies into its call. A budget lasted 0.2 to 1.4 times a loop's: moves within a table's
/// array and `select("#", ...)` the least, and `table.find` the most. Moves into a table's hash
/// part, which Luau makes a value at a time, lasted 3 to 4 (docs/DEFECTS.md).
const ELEMENTS: Rate = Rate {
    units: 1,
    interrupts: 1,
};

/// Values a function is given and reads each of: those the integer check reads from its `rest`
/// on ([`Reads::Args`]), and those `table.pack` puts in its table. The VM copies each into the
/// call too. A budget lasted 0.8 to 1.2 times a loop's for `string.char`, `bit32.bxor` and
/// `table.pack`. `utf8.char`, which writes each as UTF-8, pays one more a value at [`ELEMENTS`]'
/// rate, and a budget of it lasted 1.2 times a loop's.
const ARGUMENTS: Rate = Rate {
    units: 1,
    interrupts: 2,
};

/// Slots `table.create` fills with its value. A budget lasted 0.8 times a loop's.
const SLOTS: Rate = Rate {
    units: 2,
    interrupts: 1,
};

/// Slots `table.create` makes without a value. A budget lasted 0.6 times a loop's.
const EMPTY_SLOTS: Rate = Rate {
    units: 4,
    interrupts: 1,
};

/// Numbers `table.concat` writes as text, each a string made, 36 ns each. A budget lasted 0.7
/// times a loop's.
const CONVERTED: Rate = Rate {
    units: 1,
    interrupts: 16,
};

/// Values a library function calls a function for: `table.foreachi`'s. A C function's call takes
/// 24 ns, and a Lua function's return also interrupts. A budget of C functions' calls lasted 1.1 to
/// 1.3 times a loop's.
const CALLED: Rate = Rate {
    units: 1,
    interrupts: 8,
};

/// Comparisons of Luau's `table.sort`, paid for before it sorts: n·⌈log2 n⌉ for n values, with a
/// comparator or of a list of no strings ([`sorting`]). A budget lasted 1.1 to 1.2 times a loop's
/// for random numbers.
const COMPARED: Rate = Rate {
    units: 1,
    interrupts: 2,
};

/// Comparisons the engine's sort of strings makes, each paid for as it's made ([`listed`]). A
/// budget of short strings in random order lasted 0.65 to 0.8 times a loop's, of strings in order
/// 0.65, and of strings alike 0.4. Of strings of up to 4 KiB that differ early, whose comparisons
/// miss the cache, it lasted 1.4 to 1.8.
const SORTED: Rate = Rate {
    units: 1,
    interrupts: 4,
};

/// Comparisons the engine's comparison makes for Luau's `table.sort` of a list that mixes strings
/// with other values ([`ordering`]): a call of a C function from Luau's sort, 25 ns. A budget of
/// short strings' comparisons, made before such a list fails, lasted 0.9 times a loop's, and of
/// strings alike 0.7.
const ORDERED: Rate = Rate {
    units: 1,
    interrupts: 14,
};

/// Bytes of strings `table.sort` compares without a comparator, those two strings share at their
/// start and the first that differs ([`listed`], [`ordering`]). A budget of 4 KiB strings sharing
/// all but their last bytes lasted 0.8 times a loop's, and of 400-byte ones 1.1.
const STRING_COMPARED: Rate = Rate {
    units: 64,
    interrupts: 1,
};

/// Bytes `string.format`'s `%q` quotes, writing up to four bytes for each. A budget of NUL bytes,
/// which it writes as four, lasted 0.8 to 0.9 times a loop's.
const QUOTED: Rate = Rate {
    units: 1,
    interrupts: 2,
};

/// The interrupts a `string.format` conversion costs. One took 40 to 160 ns: `%c` the least, `%x`
/// with a width the most. A budget of `%99x` lasted 1.1 times a loop's.
const ITEM: u64 = 32;

/// The interrupts a float conversion costs more for each power of ten of its value, of its
/// magnitude either way ([`tens`]). Luau's C library writes the value's digits exactly, so `%f` of
/// 1e300 took 11.9 µs, `%.99e` of it 4.7 µs, `%.99e` of 5e-324 3 µs, and `%5.1f` of 2.3 0.1 µs. A
/// budget of `%f` of 1e300 lasted 0.8 times a loop's, and of `%.99e` of 5e-324 0.3. `%f` of a value
/// under 1 writes only its precision's digits after the point, so it costs one power: a budget of
/// `%f` of 0 lasted 0.4 times a loop's, and of 1e-300 1.2.
const DIGIT: u64 = 16;

/// Bytes of the strings the engine's functions read, copy or name in an error: names, texts and
/// paths ([`Pays`]). A budget of `gg.hex` or `gg.component` of 1 MiB lasted 0.8 to 1.1 times a
/// loop's. Of the names a table of handles' error lists or counts, and of the world's types
/// `gg.component`'s error does, it lasted 0.5 ([`naming`]): a list copies a name's first 64 bytes
/// only. `gg.data`'s, which compares a name's first bytes only, lasted 0.12 to 0.15.
const TEXT: Rate = Rate {
    units: 8,
    interrupts: 1,
};

/// Bytes of a string a field's write copies into the world ([`Pays::Write`]). A budget of them
/// lasted 0.7 to 0.8 times a loop's.
const WRITTEN: Rate = Rate {
    units: 32,
    interrupts: 1,
};

/// Keys and values of the tables the engine's functions walk, each read and made into the
/// engine's ([`Pays::Tables`]). A budget of `gg.send`'s fields lasted 0.7 to 0.8 times a loop's,
/// and of `gg.spawn`'s 1.1 to 1.3.
const ENTRY: Rate = Rate {
    units: 1,
    interrupts: 32,
};

/// Slots of a table's room that a walk of it passes, empty or not, paid for once a call before it
/// walks: [`walked`]'s tables for each of [`WALKS`], a save's tables, and `gg.post_job`'s and
/// `gg.post_haul`'s options ([`roomed`]). The data stage's read counts it in values ([`super::data`]). A budget of `gg.send`
/// of an empty table lasted 0.8 to 0.9 times a loop's, and of `gg.save` of one, which walks it
/// once, 1.2 to 1.8.
const ROOM: Rate = Rate {
    units: 16,
    interrupts: 1,
};

/// The most times a call walks a table [`walked`] paid for: `gg.send` walks its event there, as it
/// counts its bytes, and as it copies it (events.rs).
const WALKS: u64 = 3;

/// The interrupts a walk of `table`'s room costs, at [`ROOM`]'s rate: a save's, and `gg.post_job`'s
/// and `gg.post_haul`'s of their options, which pay for it before they walk, and the data stage's
/// read, which counts it.
///
/// It allocates nothing: `lua_tableroom` raises no error, so it needs no protected call, which
/// `exec_raw` would make of two new closures. mlua hides `exec_raw_lua`, which the root manifest's
/// pin of mlua keeps.
pub(super) fn roomed(lua: &Lua, table: &Table) -> mlua::Result<u64> {
    lua.exec_raw_lua(|raw| {
        let state = raw.state();
        // SAFETY: `state` runs the Rust function that called this one. `lua_checkstack` makes room
        // for one value, as mlua's own calls do, `push` puts the table there, `lua_tableroom` reads
        // it, raising no error, and the pop leaves the stack as it was.
        unsafe {
            if ffi::lua_checkstack(state, 1) == 0 {
                return Err(mlua::Error::StackError);
            }
            raw.push(table)?;
            let room = lua_tableroom(state, -1);
            ffi::lua_pop(state, 1);
            Ok(ROOM.cost(units(i64::from(room))))
        }
    })
}

/// Values `print` is given, each made into text as `tostring` makes it ([`Pays::Printed`]). A
/// budget of numbers printed lasted 1.1 to 1.3 times a loop's.
const SHOWN: Rate = Rate {
    units: 1,
    interrupts: 32,
};

/// Handles of a type's fields `gg.component` and `gg.declare` make, each found among the VM's
/// handles of its type by name or made, and set in a table ([`handled`]). A budget of
/// `gg.component` of a type of 16 fields lasted 0.9 times a loop's.
const HANDLED: Rate = Rate {
    units: 1,
    interrupts: 96,
};

/// The interrupts a table of handles costs besides its handles: the table, and its metatable's
/// function for keys it lacks. A budget of `gg.component` of a type of one field lasted 0.7 times a
/// loop's.
const HANDLES: u64 = 384;

/// Tiles of a footprint `gg.fits` checks ([`Pays::Area`]): a map's symbol, or a tile world's
/// tile and level. A budget of a flat tile world's lasted 0.6 to 0.7 times a loop's. A tile world
/// that generates its tiles takes longer for each, unmeasured. Also the cells `gg.paint_sand` looks
/// at, and the tiles of tile worlds `gg.carve` does ([`carved`]): a budget of paints of 16 cells'
/// radius lasted 0.6.
const TILE: Rate = Rate {
    units: 1,
    interrupts: 2,
};

/// Bytes of a string given where an engine's function reads a number, which it converts once
/// ([`charging`]). A budget of `math.sin` of 64 KiB of digits lasted 0.6 times a loop's.
const DIGITS: Rate = Rate {
    units: 2,
    interrupts: 1,
};

/// Items a line holds, which `gg.belt_insert` and `gg.belt_take` walk to their place and shift
/// behind it ([`belted`]). A budget of both on a line of 100,000 items lasted 0.9 times a loop's.
const BELTED: Rate = Rate {
    units: 4,
    interrupts: 1,
};

/// Values the engine makes as Luau's from the world's, each with its table if it's one: a save's
/// for `gg.load`, an event's for `received`, a component's last fields for `removed`, and a
/// contact's table ([`made_values`]), and the fields of a component `gg.add` and `gg.spawn` make
/// at its default. As `gg.data`'s values cost: a budget of `gg.load` of 10,000 values lasted 0.5
/// to 0.7 times a loop's, and of `gg.add` of a type of 32 fields 1.6.
const VALUE: Rate = Rate {
    units: 1,
    interrupts: 32,
};

/// Events of the tick a mod's type with `received` passes over, looking for its entities', and
/// happenings one with `crafted`, `arrived` or `job_done` does ([`passed`]).
const PASSED: Rate = Rate {
    units: 4,
    interrupts: 1,
};

/// Fields an error's hint reads to find a field named as a type ([`sought`]). A budget of
/// `gg.has` of a type there isn't, among 50 of 1,000 fields, lasted 1.6 times a loop's.
const SOUGHT: Rate = Rate {
    units: 3,
    interrupts: 1,
};

/// Entities `gg.each` sets in its array ([`each_listed`]), each a light userdata set through
/// mlua. A budget of `gg.each` of 10,000 entities, sorted, lasted 0.7 times a loop's.
const SET: Rate = Rate {
    units: 1,
    interrupts: 20,
};

/// Named entities a `gg.find` checks its index against ([`name_found`]).
const CHECKED_ROWS: Rate = Rate {
    units: 1,
    interrupts: 1,
};

/// The interrupts a `gg.find` costs for each halving of the named entities it looks among, by
/// their names ([`name_found`]). A budget of finds among 10,000 lasted 1.1 times a loop's.
const HALVED: u64 = 4;

/// Comparisons of a sort of entities by ID, for `gg.each`, or by name, for `gg.find`: n·⌈log2 n⌉
/// for n entities ([`each_listed`], [`name_found`]). A budget of `gg.find` that sorted 10,000
/// named entities lasted 1.05 times a loop's, and of `gg.each` 0.7.
const RANKED: Rate = Rate {
    units: 1,
    interrupts: 2,
};

/// Bytes of names a sort by name or a search among names may compare: those two names share at
/// their start ([`names_sorted`], [`name_found`]). As `table.sort` pays for the strings it compares
/// ([`STRING_COMPARED`]): a budget of `gg.find` that sorted 100 names of 1 KiB alike but for their
/// last bytes, after a spawn, lasted 0.4 times a loop's, and 0.07 at [`TEXT`]'s rate.
const NAMES_COMPARED: Rate = STRING_COMPARED;

/// Steps of a path's search: polygons closed, portals tried and cells looked at for an end
/// ([`searched`]). A budget of searches that closed every polygon of a navmesh of a floor among
/// 144 pillars lasted 0.9 times a loop's.
const SEARCHED: Rate = Rate {
    units: 1,
    interrupts: 4,
};

/// Rows a call walks, as `gg.nearest_swarmer` walks the swarmers ([`walked_rows`]). A budget of
/// it among 20,000 swarmers lasted 0.9 to 1 times a loop's.
const ROWS: Rate = Rate {
    units: 1,
    interrupts: 1,
};

/// Bytes `gg.carve` steps over in a map's rows to the tiles in reach ([`carved`]). A budget of
/// carves 4,000 columns along a row lasted 0.6 times a loop's. Also the bytes `gg.tile`,
/// `gg.set_tile` and `gg.fits` step over to their column ([`walked_along`]), which they count
/// faster: a budget of `gg.tile` far along a row past ASCII lasted 0.06 times a loop's.
const STEPPED_OVER: Rate = Rate {
    units: 4,
    interrupts: 1,
};

/// Bytes of a map's rows `gg.set_tile` counts the characters of, past a row's end, to find the
/// widest ([`widest_counted`]). A budget of a game's `gg.set_tile` past the end of a row, among
/// 200 rows of 1,000 characters past ASCII, lasted 0.04 times a loop's at an interrupt for 4
/// bytes. A mod's counts twice.
const ROWS_COUNTED: Rate = Rate {
    units: 64,
    interrupts: 1,
};

/// Tweens and needs a call compares by name, and fields a `removed` hook's table reads its
/// handles by ([`made_fields`]). A budget of `gg.tween` among 1,000 tweens lasted 0.6 times a
/// loop's, and of `gg.need` among 10,000 needs 0.1 to 0.2.
const FIELD: Rate = Rate {
    units: 1,
    interrupts: 1,
};

/// Entities a call looks at among all those of their kind, each placed through its parents and
/// the call's point taken into its space: the maps, tile worlds and grids of `gg.tile`,
/// `gg.set_tile`, `gg.fits`, `gg.floor`, `gg.set_floor`, `gg.field_at`, `gg.add_field`,
/// `gg.room_field`, `gg.sand`, `gg.carve` and `gg.paint_sand` ([`placed`]). A budget of `gg.carve` among 1,000 empty maps lasted 1 to 1.1
/// times a loop's, of `gg.tile` 0.7 to 0.9, and of `gg.paint_sand` far from 1,000 grids 0.8 to 1.
const PLACED: Rate = Rate {
    units: 1,
    interrupts: 6,
};

/// Children of a map or tile world `gg.fits` reads for a footprint that stands there
/// ([`children_looked`]). A budget of `gg.fits` on a map of 1,000 children lasted 0.85 to 0.95
/// times a loop's.
const CHILD: Rate = Rate {
    units: 1,
    interrupts: 6,
};

/// `SwarmHit` events `gg.strike` sends ([`hits_sent`]), each made from its hit and queued: about
/// 60 ns in a release build. A budget of strikes of 500 swarmers with events lasted 0.6 times a
/// loop's, and 0.13 at 192 interrupts a hit, six of Luau's values' cost.
const HIT: Rate = Rate {
    units: 1,
    interrupts: 32,
};

/// Entries of a list a call looks a name or a character up in: a legend's tiles, as `gg.carve`
/// and `gg.fits` look their tiles up, and a grid's materials, as `gg.paint_sand` finds its names
/// and wakes the cells round each it changes ([`looked_up`]). A budget of carves of a tile past
/// ASCII, in a legend of 10,000 tiles, lasted 0.9 to 1 times a loop's, and of paints of a stepped
/// grid of 256 materials 1.25.
const LOOKED_UP: Rate = Rate {
    units: 2,
    interrupts: 1,
};

/// Words of a `TerrainGen`'s digest a call on a tile world reads as it finds the generator's maker
/// ([`digested`]): its numbers, its lists' and strings' lengths, and each byte of its strings. A
/// budget of `gg.tile`, `gg.set_tile`, `gg.fits` and `gg.carve` on a tile world whose generator
/// holds a string of 4 KiB lasted 0.7 to 0.9 times a loop's, and of 64 KiB 0.65 to 0.85.
const DIGESTED: Rate = Rate {
    units: 1,
    interrupts: 2,
};

/// The library functions scripts reach that cast a number to an integer, or whose work grows with
/// their arguments.
///
/// Each fails on an argument that wouldn't cast alike everywhere ([`Cast::defined`]). The other
/// casting functions are iterators, which [`super::Scripts`] lists.
///
/// Each takes ⌈units / rate⌉ interrupts for its work before it runs, failing past the budget as the
/// interrupt does. Units come from the arguments alone: bytes, slots, comparisons, and the
/// arguments themselves where the function reads every one. Luau's own interrupts come only at
/// calls, returns and loop turns, and the engine's patch of Luau charges only Luau's own work
/// beside them, so without the charge a library call of any size costs one.
///
/// Those whose work their arguments don't tell run as the engine's, which pay as they go, failing
/// where the budget runs out: `string.find`, `string.match`, `string.gmatch`, `string.gsub` and
/// `string.split` ([`patterns`]), `utf8.offset`, `table.find`, and a `utf8.codes` iterator.
/// `string.unpack` pays for what it read once it has run ([`unpacking`]). `table.sort` of strings
/// without a comparator sorts as the engine's, paying for each comparison ([`sorting`]).
///
/// The compiler calls none as a builtin, because a builtin's fast path would skip the check and
/// the charge. The exceptions are `table.insert` and `tonumber`: their fast paths take only calls
/// that cast nothing. `table.insert`'s appends; `tonumber`'s also converts a string, which the
/// engine's patch of Luau charges by its length, as it charges arithmetic on one.
static CHECKED: [Checked; 76] = [
    Checked {
        builtin: true,
        ..checked(None, c"tonumber", at(&[(2, Int)]))
    },
    checked(None, c"error", at(&[(2, Int)])),
    charged(None, c"select", at(&[(1, Int)]), values),
    charged(None, c"unpack", at(&[(2, Int), (3, Int)]), unpacked),
    checked(Some(c"math"), c"ldexp", at(&[(2, Int)])),
    charged(Some(c"string"), c"byte", at(&[(2, Int), (3, Int)]), bytes),
    checked(Some(c"string"), c"char", from(1, Int)),
    Checked {
        replaced: Some(seeking),
        ..checked(Some(c"string"), c"find", at(&[(3, Int)]))
    },
    charged(Some(c"string"), c"format", Reads::Format, formatting),
    Checked {
        replaced: Some(gmatching),
        ..checked(Some(c"string"), c"gmatch", at(&[]))
    },
    Checked {
        replaced: Some(substituting),
        ..checked(Some(c"string"), c"gsub", at(&[(4, Int)]))
    },
    charged(Some(c"string"), c"lower", at(&[]), read),
    Checked {
        replaced: Some(matching),
        ..checked(Some(c"string"), c"match", at(&[(3, Int)]))
    },
    charged(Some(c"string"), c"pack", from(2, LongNumber), packing),
    charged(Some(c"string"), c"packsize", at(&[]), sizing),
    charged(Some(c"string"), c"rep", at(&[(2, Int)]), repeated),
    charged(Some(c"string"), c"reverse", at(&[]), read),
    Checked {
        replaced: Some(splitting),
        ..checked(Some(c"string"), c"split", at(&[]))
    },
    charged(Some(c"string"), c"sub", at(&[(2, Int), (3, Int)]), sub),
    Checked {
        replaced: Some(unpacking),
        ..checked(Some(c"string"), c"unpack", at(&[(3, Int)]))
    },
    charged(Some(c"string"), c"upper", at(&[]), read),
    charged(Some(c"table"), c"concat", at(&[(3, Int), (4, Int)]), joined),
    charged(Some(c"table"), c"create", at(&[(1, Int)]), created),
    Checked {
        replaced: Some(finding),
        ..checked(Some(c"table"), c"find", at(&[(3, Int)]))
    },
    charged(Some(c"table"), c"foreachi", at(&[]), called),
    Checked {
        builtin: true,
        ..charged(
            Some(c"table"),
            c"insert",
            Reads::Args {
                at: &[(2, Int)],
                rest: None,
                least: 3,
            },
            inserted,
        )
    },
    charged(
        Some(c"table"),
        c"move",
        at(&[(2, Int), (3, Int), (4, Int)]),
        moved,
    ),
    charged(Some(c"table"), c"pack", at(&[]), arguments),
    charged(Some(c"table"), c"remove", at(&[(2, Int)]), removed),
    Checked {
        replaced: Some(sorting),
        kept: Some(ordering),
        ..checked(Some(c"table"), c"sort", at(&[]))
    },
    charged(
        Some(c"table"),
        c"unpack",
        at(&[(2, Int), (3, Int)]),
        unpacked,
    ),
    charged(Some(c"utf8"), c"char", from(1, Int), values),
    Checked {
        replaced: Some(coding),
        ..checked(Some(c"utf8"), c"codes", at(&[]))
    },
    charged(
        Some(c"utf8"),
        c"codepoint",
        at(&[(2, Int), (3, Int)]),
        codepoints,
    ),
    charged(Some(c"utf8"), c"len", at(&[(2, Int), (3, Int)]), counted),
    Checked {
        replaced: Some(stepping),
        ..checked(Some(c"utf8"), c"offset", at(&[(2, Int), (3, Int)]))
    },
    checked(Some(c"bit32"), c"arshift", at(&[(1, Long), (2, Int)])),
    checked(Some(c"bit32"), c"band", from(1, Long)),
    checked(Some(c"bit32"), c"bnot", at(&[(1, Long)])),
    checked(Some(c"bit32"), c"bor", from(1, Long)),
    checked(Some(c"bit32"), c"btest", from(1, Long)),
    checked(Some(c"bit32"), c"bxor", from(1, Long)),
    checked(Some(c"bit32"), c"byteswap", at(&[(1, Long)])),
    checked(Some(c"bit32"), c"countlz", at(&[(1, Long)])),
    checked(Some(c"bit32"), c"countrz", at(&[(1, Long)])),
    checked(
        Some(c"bit32"),
        c"extract",
        at(&[(1, Long), (2, Int), (3, Int)]),
    ),
    checked(Some(c"bit32"), c"lrotate", at(&[(1, Long), (2, Int)])),
    checked(Some(c"bit32"), c"lshift", at(&[(1, Long), (2, Int)])),
    checked(
        Some(c"bit32"),
        c"replace",
        at(&[(1, Long), (2, Long), (3, Int), (4, Int)]),
    ),
    checked(Some(c"bit32"), c"rrotate", at(&[(1, Long), (2, Int)])),
    checked(Some(c"bit32"), c"rshift", at(&[(1, Long), (2, Int)])),
    charged(
        Some(c"buffer"),
        c"copy",
        at(&[(2, Int), (4, Int), (5, Int)]),
        copied,
    ),
    charged(Some(c"buffer"), c"create", at(&[(1, Int)]), zeroed),
    charged(
        Some(c"buffer"),
        c"fill",
        at(&[(2, Int), (3, Long), (4, Int)]),
        filled,
    ),
    charged(Some(c"buffer"), c"fromstring", at(&[]), made),
    checked(Some(c"buffer"), c"readbits", at(&[(2, Long), (3, Int)])),
    checked(Some(c"buffer"), c"readf32", at(&[(2, Int)])),
    checked(Some(c"buffer"), c"readf64", at(&[(2, Int)])),
    checked(Some(c"buffer"), c"readi16", at(&[(2, Int)])),
    checked(Some(c"buffer"), c"readi32", at(&[(2, Int)])),
    checked(Some(c"buffer"), c"readi8", at(&[(2, Int)])),
    charged(
        Some(c"buffer"),
        c"readstring",
        at(&[(2, Int), (3, Int)]),
        read_string,
    ),
    checked(Some(c"buffer"), c"readu16", at(&[(2, Int)])),
    checked(Some(c"buffer"), c"readu32", at(&[(2, Int)])),
    checked(Some(c"buffer"), c"readu8", at(&[(2, Int)])),
    charged(Some(c"buffer"), c"tostring", at(&[]), made),
    checked(
        Some(c"buffer"),
        c"writebits",
        at(&[(2, Long), (3, Int), (4, Long)]),
    ),
    checked(Some(c"buffer"), c"writef32", at(&[(2, Int)])),
    checked(Some(c"buffer"), c"writef64", at(&[(2, Int)])),
    checked(Some(c"buffer"), c"writei16", at(&[(2, Int), (3, Long)])),
    checked(Some(c"buffer"), c"writei32", at(&[(2, Int), (3, Long)])),
    checked(Some(c"buffer"), c"writei8", at(&[(2, Int), (3, Long)])),
    charged(
        Some(c"buffer"),
        c"writestring",
        at(&[(2, Int), (4, Int)]),
        written,
    ),
    checked(Some(c"buffer"), c"writeu16", at(&[(2, Int), (3, Long)])),
    checked(Some(c"buffer"), c"writeu32", at(&[(2, Int), (3, Long)])),
    checked(Some(c"buffer"), c"writeu8", at(&[(2, Int), (3, Long)])),
];

/// The names (`library.name`, or a global's) of the [`CHECKED`] functions not to compile as
/// builtins.
pub(super) fn not_builtins() -> impl Iterator<Item = String> {
    CHECKED
        .iter()
        .filter(|checked| !checked.builtin)
        .map(|checked| {
            let name = checked.name.to_string_lossy();
            match checked.library {
                Some(library) => format!("{}.{name}", library.to_string_lossy()),
                None => name.into_owned(),
            }
        })
}

/// Replaces each [`CHECKED`] function in `lua`'s libraries with a C closure ([`refusing`]). The
/// closure checks the function's integer arguments, pays for its work, and then calls it, or the
/// engine's function in its place. A function's `kept` C function is made a closure here, once,
/// which the closure holds for the engine's function.
///
/// Fails if one isn't a C function in its library.
pub(super) fn check_library(lua: &Lua) -> mlua::Result<()> {
    // SAFETY: `exec_raw` runs the closure on a state of `lua`'s VM with an empty stack. The
    // closure keeps to six values: library table, function, number, kept closure, and what `learn`
    // pushes. `lua_rawcheckstack` makes room for them. The closure returns the index of a function
    // that isn't there, or nothing. Each C closure made holds two upvalues, the function and its
    // index in `CHECKED`, a static, and a third for a kept closure. It also holds a static name,
    // which Luau keeps.
    let missing = unsafe {
        lua.exec_raw::<Option<u32>>((), |state| {
            ffi::lua_rawcheckstack(state, 6);
            for (index, checked) in (0..).zip(&CHECKED) {
                match checked.library {
                    Some(library) => {
                        ffi::lua_rawgetfield(state, ffi::LUA_GLOBALSINDEX, library.as_ptr());
                    }
                    None => ffi::lua_pushvalue(state, ffi::LUA_GLOBALSINDEX),
                }
                if ffi::lua_type(state, -1) == ffi::LUA_TTABLE {
                    ffi::lua_rawgetfield(state, -1, checked.name.as_ptr());
                }
                if ffi::lua_iscfunction(state, -1) == 0 {
                    ffi::lua_settop(state, 0);
                    ffi::lua_pushnumber(state, f64::from(index));
                    return;
                }
                if let Some(replaced) = checked.replaced {
                    learn(state, checked.library, checked.name);
                    ffi::lua_pop(state, 1);
                    ffi::lua_pushcclosurek(state, replaced, checked.name.as_ptr(), 0, None);
                }
                ffi::lua_pushnumber(state, f64::from(index));
                let mut upvalues = 2;
                if let Some(kept) = checked.kept {
                    ffi::lua_pushcclosurek(state, kept, checked.name.as_ptr(), 0, None);
                    upvalues += 1;
                }
                ffi::lua_pushcclosurek(state, refusing, checked.name.as_ptr(), upvalues, None);
                ffi::lua_rawsetfield(state, -2, checked.name.as_ptr());
                ffi::lua_pop(state, 1);
            }
        })
    }?;
    match missing {
        Some(index) => Err(mlua::Error::runtime(format!(
            "the library function `{}` isn't Luau's",
            CHECKED[index as usize].name.to_string_lossy()
        ))),
        None => Ok(()),
    }
}

/// What one of the engine's Rust functions scripts call pays for its arguments, before mlua reads
/// them ([`CALLS`]).
///
/// Its call costs an interrupt, as any call does. This pays for the work its arguments make: the
/// engine reading, copying or naming them. Work that grows with the world instead, such as
/// `gg.find_path`'s search, the function pays for itself, from what of the world it reads
/// ([`super::charge`]). A string where the function reads a number pays for its digits
/// ([`NUMBERS`]).
#[derive(Clone, Copy)]
enum Pays {
    /// Nothing more: it reads numbers, vectors, handles or nothing, strings it bounds first, or it
    /// refuses a mod's call before it reads them.
    Nothing,
    /// The bytes of the strings among these arguments, at [`TEXT`]'s rate.
    Texts(&'static [c_int]),
    /// As [`Pays::Texts`], and each key and value of the tables among `tables`, at [`ENTRY`]'s
    /// rate, with their strings' bytes. The tables they hold count too, `levels` deep in all.
    Tables {
        texts: &'static [c_int],
        tables: &'static [c_int],
        levels: u8,
    },
    /// The tiles of a footprint of the columns and rows at these arguments, at [`TILE`]'s rate:
    /// `gg.fits`, which checks them until one doesn't fit. Each side is read as mlua reads it,
    /// once a string given is converted ([`NUMBERS`]), and clamped as the footprint clamps it.
    Area(c_int, c_int),
    /// An entity's field's write: its string's bytes at [`WRITTEN`]'s rate, which it copies into
    /// the world.
    Write,
    /// `print`: each value, at [`SHOWN`]'s rate, and each string's bytes, at most a printed line's,
    /// at [`TEXT`]'s.
    Printed,
}

/// Each Rust function the engine gives scripts, by its path in `gg`, or `print`, or an entity's
/// metamethod, and what it pays for its arguments ([`charge_calls`]).
///
/// Every function in `gg` and its tables is listed, so a VM with one unlisted doesn't start.
static CALLS: &[(&str, Pays)] = &[
    ("print", Pays::Printed),
    // An entity's read, the scripts' commonest call, is left as it is: its error names a string
    // key by its first bytes, and a string field's read pays for its bytes as it makes the string
    // ([`super::fields`]).
    ("entity.__index", Pays::Nothing),
    ("entity.__newindex", Pays::Write),
    ("entity.__tostring", Pays::Nothing),
    ("component", Pays::Texts(&[1])),
    (
        "declare",
        Pays::Tables {
            texts: &[1],
            tables: &[2, 3],
            levels: 2,
        },
    ),
    ("quat.from_rotation_x", Pays::Nothing),
    ("quat.from_rotation_y", Pays::Nothing),
    ("quat.from_rotation_z", Pays::Nothing),
    ("quat.from_axis_angle", Pays::Nothing),
    ("quat.mul", Pays::Nothing),
    ("quat.rotate", Pays::Nothing),
    ("cast_ray", Pays::Nothing),
    ("cast_sphere", Pays::Nothing),
    ("cast_box", Pays::Nothing),
    ("cast_capsule", Pays::Nothing),
    ("find_path", Pays::Nothing),
    ("carve", Pays::Texts(&[3])),
    ("tile", Pays::Nothing),
    ("tile_at", Pays::Nothing),
    ("tile_seen", Pays::Nothing),
    ("tile_middle", Pays::Nothing),
    ("set_tile", Pays::Texts(&[2])),
    ("floor", Pays::Nothing),
    ("set_floor", Pays::Texts(&[2])),
    ("fits", Pays::Area(2, 3)),
    ("room_at", Pays::Nothing),
    ("field_at", Pays::Texts(&[1])),
    ("add_field", Pays::Texts(&[1])),
    ("room_field", Pays::Texts(&[1])),
    ("sand", Pays::Nothing),
    ("paint_sand", Pays::Texts(&[3, 4])),
    (
        "tween",
        Pays::Tables {
            texts: &[],
            tables: &[5],
            levels: 1,
        },
    ),
    ("play", Pays::Texts(&[2])),
    ("set_param", Pays::Texts(&[2])),
    (
        "play_sound",
        Pays::Tables {
            texts: &[1],
            tables: &[3],
            levels: 1,
        },
    ),
    ("play_music", Pays::Texts(&[1])),
    ("set_volume", Pays::Texts(&[1])),
    ("rumble", Pays::Nothing),
    ("change_scene", Pays::Texts(&[1])),
    ("set_time_scale", Pays::Nothing),
    ("time_scale", Pays::Nothing),
    ("srgb", Pays::Nothing),
    ("hex", Pays::Texts(&[1])),
    ("strike", Pays::Nothing),
    ("nearest_swarmer", Pays::Nothing),
    ("contacts", Pays::Nothing),
    ("contact_events", Pays::Nothing),
    (
        "send",
        Pays::Tables {
            texts: &[2],
            tables: &[3, 4],
            levels: 1,
        },
    ),
    // Its table's walk pays nothing more here: it pays as it goes, its tables' room among it, in
    // saves.rs's `Reader`.
    ("save", Pays::Texts(&[1])),
    ("load", Pays::Texts(&[1])),
    ("quit", Pays::Nothing),
    ("open_level", Pays::Texts(&[1])),
    ("restart_level", Pays::Nothing),
    ("leave_level", Pays::Nothing),
    ("roll_credits", Pays::Nothing),
    ("unlock_level", Pays::Texts(&[1])),
    ("set_unsaved", Pays::Nothing),
    (
        "spawn",
        Pays::Tables {
            texts: &[],
            tables: &[1, 2],
            levels: 2,
        },
    ),
    ("despawn", Pays::Nothing),
    // A newtype's value may be given bare, a string among them.
    (
        "add",
        Pays::Tables {
            texts: &[2, 3],
            tables: &[3],
            levels: 1,
        },
    ),
    ("remove", Pays::Texts(&[2])),
    ("alive", Pays::Nothing),
    ("each", Pays::Texts(&[1])),
    ("has", Pays::Texts(&[2])),
    ("find", Pays::Texts(&[1])),
    (
        "ui.set",
        Pays::Tables {
            texts: &[1, 2, 3],
            tables: &[2],
            levels: 1,
        },
    ),
    (
        "ui.list",
        Pays::Tables {
            texts: &[1, 2],
            tables: &[3],
            levels: 2,
        },
    ),
    ("ui.focus", Pays::Texts(&[1, 2])),
    ("ui.show", Pays::Texts(&[1])),
    ("ui.pressed", Pays::Texts(&[1, 2])),
    ("ui.pressed_item", Pays::Texts(&[1, 2])),
    ("ui.changed", Pays::Texts(&[1, 2])),
    // The tables it makes hold `gg.ui`'s setters for one player, which a mod can't call.
    ("ui.of", Pays::Nothing),
    ("action.held", Pays::Texts(&[1])),
    ("action.axis", Pays::Texts(&[1])),
    ("action.axis2", Pays::Texts(&[1])),
    ("action.point", Pays::Texts(&[1])),
    ("action.pressed", Pays::Texts(&[1])),
    ("action.released", Pays::Texts(&[1])),
    ("clock", Pays::Nothing),
    ("set_clock", Pays::Nothing),
    ("belt_front", Pays::Nothing),
    ("belt_count", Pays::Nothing),
    ("belt_insert", Pays::Nothing),
    ("belt_take", Pays::Nothing),
    ("sleep", Pays::Nothing),
    ("wake", Pays::Nothing),
    // Their options stop at the first they don't know, and they read their names in place. They
    // pay for their room before they walk them ([`roomed`]).
    ("post_job", Pays::Nothing),
    ("post_haul", Pays::Nothing),
    ("cancel_job", Pays::Nothing),
    ("job_at", Pays::Nothing),
    ("need", Pays::Texts(&[2])),
    ("set_need", Pays::Texts(&[2])),
    // The prototypes it makes pay as they're made ([`super::data`]).
    ("data", Pays::Texts(&[1, 2])),
    ("item_kind", Pays::Texts(&[1])),
    // The name it makes pays as it's made ([`super::data`]).
    ("item_name", Pays::Nothing),
    // Luau's `math` functions the engine gives in place of Luau's, outside `gg`: each reads
    // numbers ([`NUMBERS`]).
    ("math.random", Pays::Nothing),
    ("math.sin", Pays::Nothing),
    ("math.cos", Pays::Nothing),
    ("math.tan", Pays::Nothing),
    ("math.asin", Pays::Nothing),
    ("math.acos", Pays::Nothing),
    ("math.atan", Pays::Nothing),
    ("math.sinh", Pays::Nothing),
    ("math.cosh", Pays::Nothing),
    ("math.tanh", Pays::Nothing),
    ("math.exp", Pays::Nothing),
    ("math.log10", Pays::Nothing),
    ("math.atan2", Pays::Nothing),
    ("math.pow", Pays::Nothing),
    ("math.log", Pays::Nothing),
];

/// The arguments, by place, that each of [`CALLS`] reads as a number, as mlua reads it: through
/// `f64`, an integer type or an option of one, which convert a numeric string. Those it reads as a
/// script's value, refusing a string, aren't listed.
///
/// A string at such a place pays for its bytes at [`DIGITS`]' rate, and is converted once, in
/// place, before mlua reads it ([`charging`]). So mlua converts nothing. A string that isn't a
/// number is put as an empty one, which mlua refuses as it refused the string.
static NUMBERS: &[(&str, &[c_int])] = &[
    ("quat.from_rotation_x", &[1]),
    ("quat.from_rotation_y", &[1]),
    ("quat.from_rotation_z", &[1]),
    ("quat.from_axis_angle", &[2]),
    ("cast_ray", &[3]),
    ("cast_sphere", &[1, 4]),
    ("cast_box", &[5]),
    ("cast_capsule", &[1, 2, 6]),
    ("carve", &[2]),
    ("fits", &[2, 3]),
    ("add_field", &[3]),
    ("paint_sand", &[2]),
    ("play", &[3]),
    ("strike", &[2, 3, 4]),
    ("nearest_swarmer", &[2]),
    ("item_name", &[1]),
    ("math.random", &[1, 2]),
    ("math.sin", &[1]),
    ("math.cos", &[1]),
    ("math.tan", &[1]),
    ("math.asin", &[1]),
    ("math.acos", &[1]),
    ("math.atan", &[1]),
    ("math.sinh", &[1]),
    ("math.cosh", &[1]),
    ("math.tanh", &[1]),
    ("math.exp", &[1]),
    ("math.log10", &[1]),
    ("math.atan2", &[1, 2]),
    ("math.pow", &[1, 2]),
    ("math.log", &[1, 2]),
];

/// The place in [`NUMBERS`] of the call at `path`, if it reads any number.
fn numbers_at(path: &str) -> Option<usize> {
    NUMBERS.iter().position(|(listed, _)| *listed == path)
}

/// The interrupts the engine's function pays for `bytes` of names its error lists or counts, at
/// [`TEXT`]'s rate: a table of handles' `__index`, which `gg.component` and `gg.declare` return
/// ([`super::fields`]), and which [`CALLS`] can't list, and `gg.component`'s list of the world's
/// types.
pub(super) fn naming(bytes: u64) -> u64 {
    TEXT.cost(bytes)
}

/// The interrupts the engine pays for `bytes` of a string it makes from one the world holds, at
/// [`MADE`]'s rate: a string field's read, and `gg.item_name`'s name.
pub(super) fn making(bytes: u64) -> u64 {
    MADE.cost(bytes)
}

/// The interrupts `gg.component` or `gg.declare` pays for a table of `handles`: [`HANDLES`], each
/// handle at [`HANDLED`]'s rate, and the `bytes` of the names it reads for them at [`TEXT`]'s: its
/// type's and its fields', which it compares with the list of names its type's tables share.
pub(super) fn handled(handles: u64, bytes: u64) -> u64 {
    (HANDLES.saturating_add(HANDLED.cost(handles))).saturating_add(TEXT.cost(bytes))
}

/// The interrupts `gg.belt_insert` or `gg.belt_take` pays for a line holding `items`, at
/// [`BELTED`]'s rate: the most it walks and shifts.
pub(super) fn belted(items: u64) -> u64 {
    BELTED.cost(items)
}

/// The interrupts the engine pays for `values` it makes as Luau's from the world's, at
/// [`VALUE`]'s rate, and the `bytes` of their strings, at [`MADE`]'s.
pub(super) fn made_values(values: u64, bytes: u64) -> u64 {
    VALUE.cost(values).saturating_add(MADE.cost(bytes))
}

/// The interrupts a mod's type pays for its walk of the tick's `events` or happenings, at
/// [`PASSED`]'s rate.
pub(super) fn passed(events: u64) -> u64 {
    PASSED.cost(events)
}

/// The interrupts an error pays before it walks `fields` for a field of the name it was given, at
/// [`SOUGHT`]'s rate, and `bytes` of names it lists or counts past, at [`TEXT`]'s.
pub(super) fn sought(fields: u64, bytes: u64) -> u64 {
    SOUGHT.cost(fields).saturating_add(TEXT.cost(bytes))
}

/// ⌈log2 n⌉, and 0 for n of 0 or 1.
pub(super) fn log2_up(n: u64) -> u64 {
    match n {
        0 | 1 => 0,
        n => u64::from(u64::BITS - (n - 1).leading_zeros()),
    }
}

/// The interrupts a sort of `rows` entities costs: rows·⌈log2 rows⌉ comparisons at [`RANKED`]'s
/// rate.
fn ranked(rows: u64) -> u64 {
    RANKED.cost(rows.saturating_mul(log2_up(rows)))
}

/// The interrupts `gg.each` pays for `rows` entities it sets in its array, at [`SET`]'s rate, and
/// with `sorting`, for a sort of them.
pub(super) fn each_listed(rows: u64, sorting: bool) -> u64 {
    let sort = if sorting { ranked(rows) } else { 0 };
    SET.cost(rows).saturating_add(sort)
}

/// The interrupts `gg.find` pays among `rows` named entities, for a name `sought` bytes long: with
/// `checked`, a search among them, [`HALVED`] for each halving; else a check of each, at
/// [`CHECKED_ROWS`]' rate, and a sort's comparisons. Either way, the bytes the search compares
/// ([`names_searched`]).
pub(super) fn name_found(rows: u64, checked: bool, sought: u64) -> u64 {
    let found = match checked {
        true => HALVED.saturating_mul(log2_up(rows)),
        false => CHECKED_ROWS.cost(rows).saturating_add(ranked(rows)),
    };
    found.saturating_add(names_searched(rows, sought))
}

/// The interrupts searches among `rows` names sorted pay for the bytes they compare, at
/// [`NAMES_COMPARED`]' rate, for names `bytes` long in all: each comparison compares at most the
/// name sought, and a search makes one for each halving and one more.
pub(super) fn names_searched(rows: u64, bytes: u64) -> u64 {
    NAMES_COMPARED.cost(bytes.saturating_mul(log2_up(rows).saturating_add(1)))
}

/// The interrupts a sort of `rows` entities by their names, `bytes` long in all, pays for the
/// bytes its comparisons compare, at [`NAMES_COMPARED`]' rate: at most `bytes` ⌈log2 rows⌉ times,
/// as [`merge_sorted`] compares them. `gg.find` pays it with [`name_found`]'s sort, and a
/// `removed` hook's table for its sort of a type's fields.
pub(super) fn names_sorted(rows: u64, bytes: u64) -> u64 {
    NAMES_COMPARED.cost(bytes.saturating_mul(log2_up(rows)))
}

/// The interrupts `gg.find_path` pays for `steps` of its search, at [`SEARCHED`]'s rate.
pub(super) fn searched(steps: u64) -> u64 {
    SEARCHED.cost(steps)
}

/// The most steps of a path's search a call pays for with `interrupts`, at [`SEARCHED`]'s rate.
pub(super) fn searches(interrupts: u64) -> u64 {
    interrupts.saturating_mul(SEARCHED.units) / SEARCHED.interrupts
}

/// The interrupts a call pays for `rows` it walks, at [`ROWS`]'s rate: `gg.nearest_swarmer`'s and
/// `gg.strike`'s swarmers.
pub(super) fn walked_rows(rows: u64) -> u64 {
    ROWS.cost(rows)
}

/// The interrupts `gg.carve` pays: `stepped` bytes of maps' rows it steps over, at
/// [`STEPPED_OVER`]'s rate; `shifted` bytes it may move, at [`COPIED`]'s; and `tiles` of tile
/// worlds, at [`TILE`]'s. `gg.paint_sand` pays its cells as `tiles`.
pub(super) fn carved(stepped: u64, shifted: u64, tiles: u64) -> u64 {
    let stepped = STEPPED_OVER
        .cost(stepped)
        .saturating_add(COPIED.cost(shifted));
    stepped.saturating_add(TILE.cost(tiles))
}

/// The interrupts `gg.room_at` pays for `tiles` its answer holds, at [`TILE`]'s rate: a room's, or
/// its grid's `room_most` for outdoors. Its flood goes over regions, many tiles each, so this bounds
/// it from above; unmeasured.
pub(super) fn flooded(tiles: u64) -> u64 {
    TILE.cost(tiles)
}

/// The interrupts a call pays for `entities` it places and looks at, at [`PLACED`]'s rate: every
/// map, tile world or grid of the world, which the tile and sand calls look among.
pub(super) fn placed(entities: u64) -> u64 {
    PLACED.cost(entities)
}

/// The interrupts a call pays for `bytes` of a map's rows it steps over to a column, at
/// [`STEPPED_OVER`]'s rate: `gg.tile`'s, `gg.set_tile`'s and `gg.fits`'.
pub(super) fn walked_along(bytes: u64) -> u64 {
    STEPPED_OVER.cost(bytes)
}

/// The interrupts `gg.set_tile` pays for `bytes` of a map's rows it counts the characters of, at
/// [`ROWS_COUNTED`]' rate: every row's, which it reads for the widest past a row's end.
pub(super) fn widest_counted(bytes: u64) -> u64 {
    ROWS_COUNTED.cost(bytes)
}

/// The interrupts `gg.fits` pays for `children` of the map or tile world it fits a footprint on,
/// at [`CHILD`]'s rate: each read for a footprint that stands there.
pub(super) fn children_looked(children: u64) -> u64 {
    CHILD.cost(children)
}

/// The most children [`children_looked`] pays for with `interrupts`.
pub(super) fn children_paid(interrupts: u64) -> usize {
    let children = interrupts.saturating_mul(CHILD.units) / CHILD.interrupts;
    usize::try_from(children).unwrap_or(usize::MAX)
}

/// The interrupts `gg.strike` pays for each `SwarmHit` it sends, `hits` of them, at [`HIT`]'s
/// rate: the event made from the hit and queued for the swarmer.
pub(super) fn hits_sent(hits: u64) -> u64 {
    HIT.cost(hits)
}

/// The interrupts a call pays for `entries` of legends or materials it reads or compares, at
/// [`LOOKED_UP`]'s rate.
pub(super) fn looked_up(entries: u64) -> u64 {
    LOOKED_UP.cost(entries)
}

/// The interrupts a call pays for `words` of generators' digests it reads as it finds their
/// makers, at [`DIGESTED`]'s rate: the tile world's for `gg.tile`, `gg.set_tile` and `gg.fits`,
/// and every tile world's for `gg.carve`.
pub(super) fn digested(words: u64) -> u64 {
    DIGESTED.cost(words)
}

/// The interrupts a call pays for `fields` it compares, at [`FIELD`]'s rate, and `bytes` of names
/// it copies or compares, at [`TEXT`]'s: `gg.tween`'s tweens, `gg.need`'s needs and a `removed`
/// hook's fields.
pub(super) fn made_fields(fields: u64, bytes: u64) -> u64 {
    FIELD.cost(fields).saturating_add(TEXT.cost(bytes))
}

/// mlua's C function for each Rust function it gives Luau, which [`raising`] calls in its place.
static CALLBACK: OnceLock<ffi::lua_CFunction> = OnceLock::new();

thread_local! {
    /// What the engine's function that just ran failed with, which [`raising`] raises once mlua's
    /// function returns ([`function`]).
    static FAILED: RefCell<Option<mlua::Error>> = const { RefCell::new(None) };
    /// The text [`raising`] raises, held here while Luau copies it. So a copy that fails for want
    /// of memory, which Luau throws past Rust's frames, leaves nothing of Rust's to drop.
    static RAISED: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The most bytes [`RAISED`] keeps room for between errors. A longer text's room goes once Luau
/// has copied it, or, where the copy failed, at the next error.
const RAISED_ROOM: usize = 4 << 10;

/// The room [`RAISED`] keeps on this thread.
#[cfg(test)]
pub(super) fn raised_room() -> usize {
    RAISED.with_borrow(String::capacity)
}

/// What `result` holds, or `None` with its error kept for [`raising`].
fn stashed<T>(result: mlua::Result<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            FAILED.with_borrow_mut(|failed| *failed = Some(error));
            None
        }
    }
}

/// An engine function's arguments as mlua reads them: `None` where they don't convert, the error
/// kept for [`raising`] ([`function`]).
struct Args<A>(Option<A>);

impl<A: FromLuaMulti> FromLuaMulti for Args<A> {
    fn from_lua_multi(values: MultiValue, lua: &Lua) -> mlua::Result<Self> {
        Ok(Self(stashed(A::from_lua_multi(values, lua))))
    }

    // mlua's `#[doc(hidden)]` conversion, which `Lua::create_function` calls, as of the 0.12.2 the
    // workspace pins. Passed on, the arguments convert as they would without `Args`: from the
    // stack, each named by its place, allocating nothing. mlua's default makes a list of them
    // first.
    unsafe fn from_stack_args(
        nargs: c_int,
        i: usize,
        to: Option<&str>,
        lua: &RawLua,
    ) -> mlua::Result<Self> {
        // SAFETY: mlua calls this as it calls `A`'s, with the arguments on the stack.
        Ok(Self(stashed(unsafe {
            A::from_stack_args(nargs, i, to, lua)
        })))
    }
}

/// What an engine function returns, `None` where it failed, as mlua pushes it: where the push
/// fails, the error is kept for [`raising`] ([`function`]).
struct Raised<R>(Option<R>);

impl<R: IntoLuaMulti> IntoLuaMulti for Raised<R> {
    fn into_lua_multi(self, lua: &Lua) -> mlua::Result<MultiValue> {
        let values = self
            .0
            .and_then(|values| stashed(values.into_lua_multi(lua)));
        Ok(values.unwrap_or_default())
    }

    // mlua's `#[doc(hidden)]` push, which `Lua::create_function` calls, as of 0.12.2. Passed on,
    // the values push as they would without `Raised`, allocating nothing.
    unsafe fn push_into_stack_multi(self, lua: &RawLua) -> mlua::Result<c_int> {
        let Some(values) = self.0 else {
            return Ok(0);
        };
        // SAFETY: mlua calls this as it calls `R`'s, with room on the stack as that needs.
        Ok(stashed(unsafe { values.push_into_stack_multi(lua) }).unwrap_or(0))
    }
}

/// A Luau function of the engine's Rust function `f`, made as `Lua::create_function` makes one,
/// whose errors a script gets as Luau strings ([`raising`]).
///
/// Every Rust function the engine gives scripts is made here, so none of its errors reaches a
/// script as mlua's error, which keeps its message and a traceback on the Rust heap, outside the
/// VM's memory limit, until the VM collects it. [`check_raising`] refuses a VM where one is
/// mlua's own.
///
/// mlua's errors are kept back: those reading the arguments, through mlua's `#[doc(hidden)]`
/// `FromLuaMulti::from_stack_args` ([`Args`]), those of `f`, and those pushing what it returns,
/// through `IntoLuaMulti::push_into_stack_multi` ([`Raised`]). So mlua's function returns, and
/// raises none.
pub(super) fn function<A, R>(
    lua: &Lua,
    f: impl Fn(&Lua, A) -> mlua::Result<R> + Send + 'static,
) -> mlua::Result<Function>
where
    A: FromLuaMulti,
    R: IntoLuaMulti,
{
    let function = lua.create_function(move |lua, Args(args): Args<A>| {
        Ok(Raised(args.and_then(|args| stashed(f(lua, args)))))
    })?;
    raised(lua, function)
}

/// A C closure of `function`, mlua's for a Rust function just made, that raises its errors as
/// Luau strings ([`raising`]).
fn raised(lua: &Lua, function: Function) -> mlua::Result<Function> {
    // SAFETY: `exec_raw` runs the closure with `function` alone on the stack. It returns what the
    // stack holds then: the closure made, with mlua's upvalue, or nothing. `lua_rawcheckstack`
    // makes room for the two values pushed. `function` was just made by `Lua::create_function`, so
    // its C function is mlua's for every Rust function.
    unsafe {
        lua.exec_raw::<Option<Function>>(function, |state| {
            ffi::lua_rawcheckstack(state, 2);
            let callback = ffi::lua_tocfunction(state, 1);
            let ours = callback.is_some_and(|callback| {
                std::ptr::fn_addr_eq(*CALLBACK.get_or_init(|| callback), callback)
            });
            let one = !ffi::lua_getupvalue(state, 1, 1).is_null();
            if !ours || !one || !ffi::lua_getupvalue(state, 1, 2).is_null() {
                ffi::lua_settop(state, 0);
                return;
            }
            ffi::lua_pushcclosurek(state, raising, ptr::null(), 1, None);
            ffi::lua_remove(state, 1);
        })?
    }
    .ok_or_else(|| mlua::Error::runtime("not one of mlua's Rust functions"))
}

/// An engine function scripts call, in place of mlua's ([`function`]): it runs mlua's, then
/// raises what that failed with as a Luau string.
///
/// The string is `path:line: [code] message`, as gg_core writes `[code] message`: the script and
/// line that called, and the engine's code. It holds no traceback. Its upvalue is mlua's function's
/// own, which mlua's C function reads, so that runs in this frame like in its own.
///
/// A mod's call past its deadline fails as it returns, if it's due a look at the clock
/// ([`super::late`]). One that failed on its own raises its own error, and looks at no clock.
unsafe extern "C-unwind" fn raising(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls the closure `raised` made, or `charging` calls it in its own frame, with
    // mlua's upvalue first. mlua's function reads only that upvalue and its arguments. Nothing of
    // Rust's that needs dropping is left in this frame as it raises.
    unsafe {
        let Some(&callback) = CALLBACK.get() else {
            // `raised` made the closure after learning mlua's.
            process::abort()
        };
        // An error kept by a panic that unwound past this frame goes before the call.
        guarded(|| FAILED.with_borrow_mut(Option::take));
        let returned = callback(state);
        let Some(error) = guarded(|| FAILED.with_borrow_mut(Option::take)) else {
            // mlua's function has returned, its borrows of the world with it, so an error may leave
            // this frame, as one does below.
            if super::looks() && guarded(super::late) {
                over(state)
            }
            return returned;
        };
        let (script, line) = position(state);
        let (text, len) = guarded(|| {
            RAISED.with_borrow_mut(|raised| {
                raised.clear();
                if raised.capacity() > RAISED_ROOM {
                    *raised = String::new();
                }
                let at = (!script.is_empty() || line > 0)
                    .then(|| format!("{}:{line}: ", crate::reflect::shown(&script)));
                super::script_error(&error, at.as_deref(), raised);
                (raised.as_ptr(), raised.len())
            })
        });
        drop((error, script));
        ffi::lua_rawcheckstack(state, 1);
        ffi::lua_pushlstring_(state, text.cast(), len);
        // A script's own error may be as long as its VM's largest string.
        guarded(|| {
            RAISED.with_borrow_mut(|raised| {
                raised.clear();
                if raised.capacity() > RAISED_ROOM {
                    *raised = String::new();
                }
            });
        });
        ffi::lua_error(state)
    }
}

/// Fails unless every Rust function a script reaches through `lua`'s globals, their tables, and
/// `entities`, an entity's metatable, raises its errors as Luau strings ([`function`]).
///
/// A function made otherwise is mlua's own, whose errors keep their messages outside the VM.
pub(super) fn check_raising(lua: &Lua, entities: &Table) -> mlua::Result<()> {
    let Some(&callback) = CALLBACK.get() else {
        return Ok(());
    };
    let mut seen = HashSet::new();
    let mut tables = vec![
        ("".to_owned(), lua.globals()),
        ("entity.".to_owned(), entities.clone()),
    ];
    while let Some((prefix, table)) = tables.pop() {
        if !seen.insert(table.to_pointer()) {
            continue;
        }
        for pair in table.pairs::<Value, Value>() {
            let (key, value) = pair?;
            let key = match key {
                Value::String(key) => key.to_string_lossy(),
                _ => continue,
            };
            match value {
                Value::Table(inner) => tables.push((format!("{prefix}{key}."), inner)),
                Value::Function(function) if mlua_s(lua, &function, callback)? => {
                    let message = format!(
                        "`{prefix}{key}` raises its errors as mlua's: make it with \
                         `hooks::function`"
                    );
                    return Err(mlua::Error::runtime(message));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Whether `function` is mlua's own for a Rust function, whose C function is `callback`.
fn mlua_s(lua: &Lua, function: &Function, callback: ffi::lua_CFunction) -> mlua::Result<bool> {
    let mut found = false;
    // SAFETY: `exec_raw` runs the closure with `function` alone on the stack, where
    // `lua_tocfunction` reads it without calling it.
    unsafe {
        lua.exec_raw::<()>(function, |state| {
            found = ffi::lua_tocfunction(state, 1)
                .is_some_and(|found| std::ptr::fn_addr_eq(found, callback));
        })?;
    }
    Ok(found)
}

/// Puts a C closure ([`charging`]) in place of each of [`CALLS`] that pays for its arguments, or
/// reads a number ([`NUMBERS`]): in `gg` and its tables, `print` and `math` in `lua`'s globals,
/// and `entities`, an entity's metatable.
///
/// Fails if a function in `gg` or its tables isn't listed, or one listed isn't one of the engine's
/// that raise their errors as strings ([`function`]).
pub(super) fn charge_calls(lua: &Lua, gg: &Table, entities: &Table) -> mlua::Result<()> {
    let globals = lua.globals();
    let table = |path: &str| -> mlua::Result<(Table, String)> {
        Ok(match path.split_once('.') {
            None if path == "print" => (globals.clone(), path.to_owned()),
            None => (gg.clone(), path.to_owned()),
            Some(("entity", key)) => (entities.clone(), key.to_owned()),
            Some(("math", key)) => (globals.raw_get::<Table>("math")?, key.to_owned()),
            Some((inner, key)) => (gg.raw_get::<Table>(inner)?, key.to_owned()),
        })
    };
    for (index, (path, pays)) in (0..).zip(CALLS) {
        let numbers = numbers_at(path);
        if matches!(pays, Pays::Nothing) && numbers.is_none() {
            continue;
        }
        let (table, key) = table(path)?;
        let function: Function = table.raw_get(&*key)?;
        let charged = paying(lua, index, numbers, function).map_err(|_| {
            mlua::Error::runtime(format!(
                "`{path}` isn't a Rust function that raises its errors as strings"
            ))
        })?;
        let readonly = table.is_readonly();
        table.set_readonly(false);
        table.raw_set(&*key, charged)?;
        table.set_readonly(readonly);
    }
    let listed = |path: &str| CALLS.iter().any(|(listed, _)| *listed == path);
    let mut tables = vec![(String::new(), gg.clone())];
    while let Some((prefix, table)) = tables.pop() {
        for pair in table.pairs::<String, Value>() {
            let (key, value) = pair?;
            let path = format!("{prefix}{key}");
            match value {
                Value::Table(inner) => tables.push((format!("{path}."), inner)),
                Value::Function(_) if !listed(&path) => {
                    let message = format!("`gg.{path}` doesn't say what it pays for its arguments");
                    return Err(mlua::Error::runtime(message));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Wraps `function`, one of [`raising`]'s, so it pays for its arguments as `path` in [`CALLS`]
/// and [`NUMBERS`] says ([`paying`]).
pub(super) fn charge_call(lua: &Lua, path: &str, function: Function) -> mlua::Result<Function> {
    let index = (CALLS.iter())
        .position(|(listed, _)| *listed == path)
        .ok_or_else(|| mlua::Error::runtime(format!("`gg.{path}` isn't in `CALLS`")))?;
    paying(lua, index as u32, numbers_at(path), function)
}

/// A C closure of `function`, one of [`raising`]'s, that pays for its arguments as entry `index`
/// of [`CALLS`] says, and converts those entry `numbers` of [`NUMBERS`] says, then calls it
/// ([`charging`]).
fn paying(
    lua: &Lua,
    index: u32,
    numbers: Option<usize>,
    function: Function,
) -> mlua::Result<Function> {
    // SAFETY: `exec_raw` runs the closure with `function` alone on the stack. It returns what the
    // stack holds then: the closure made, with two upvalues, mlua's for the function and the
    // index, and a third for `numbers`, or nothing. `lua_rawcheckstack` makes room for the four
    // values pushed.
    unsafe {
        lua.exec_raw::<Option<Function>>(function, |state| {
            ffi::lua_rawcheckstack(state, 4);
            let ours = ffi::lua_tocfunction(state, 1)
                .is_some_and(|found| std::ptr::fn_addr_eq(found, raising as ffi::lua_CFunction));
            let one = !ffi::lua_getupvalue(state, 1, 1).is_null();
            if !ours || !one || !ffi::lua_getupvalue(state, 1, 2).is_null() {
                ffi::lua_settop(state, 0);
                return;
            }
            ffi::lua_pushnumber(state, f64::from(index));
            let mut upvalues = 2;
            if let Some(numbers) = numbers {
                ffi::lua_pushnumber(state, numbers as f64);
                upvalues += 1;
            }
            ffi::lua_pushcclosurek(state, charging, ptr::null(), upvalues, None);
            ffi::lua_remove(state, 1);
        })?
    }
    .ok_or_else(|| mlua::Error::runtime("not one of the engine's functions that raise strings"))
}

/// An engine's function scripts call, in place of [`raising`]'s ([`paying`]): it pays for its
/// arguments, failing past the budget as an interrupt does, then runs that.
///
/// Its upvalues are mlua's function's own, which mlua's C function reads, its index in [`CALLS`],
/// and its index in [`NUMBERS`] if it reads a number.
unsafe extern "C-unwind" fn charging(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls the closure `paying` made, with its two or three upvalues. A third that
    // isn't there reads as nil. `raising` and mlua's C function read only the first upvalue,
    // mlua's, and the arguments, so they run in this frame like in their own. An error raised
    // leaves nothing of Rust's that needs dropping.
    unsafe {
        let index = ffi::lua_tonumberx(state, ffi::lua_upvalueindex(2), ptr::null_mut());
        let Some((_, pays)) = CALLS.get(index as usize) else {
            // `paying` made the closure with its place in `CALLS`.
            process::abort()
        };
        let top = ffi::lua_gettop(state);
        let mut listed = 0;
        let numbers = ffi::lua_tonumberx(state, ffi::lua_upvalueindex(3), &mut listed);
        if listed != 0 {
            let Some((_, numbers)) = NUMBERS.get(numbers as usize) else {
                // `paying` made the closure with its place in `NUMBERS`.
                process::abort()
            };
            converted(state, numbers);
        }
        let texts = |args: &[c_int]| {
            (args.iter())
                .filter(|&&arg| arg <= top && ffi::lua_type(state, arg) == ffi::LUA_TSTRING)
                .map(|&arg| length(state, arg))
                .fold(0, u64::saturating_add)
        };
        let paid = match *pays {
            Pays::Nothing => true,
            Pays::Texts(args) => super::spend(TEXT.cost(texts(args))),
            Pays::Tables {
                texts: args,
                tables,
                levels,
            } => {
                if !super::spend(TEXT.cost(texts(args))) {
                    over(state)
                }
                for &arg in tables.iter().filter(|&&arg| arg <= top) {
                    walked(state, arg, levels);
                }
                true
            }
            Pays::Area(columns, rows) => {
                // A side given as a string is a number by now, its bytes paid for. Each side
                // covers 1 to `MOST_ACROSS` tiles, as the footprint clamps it.
                let side = |arg| {
                    let mut is = 0;
                    let n = match arg <= top {
                        true => ffi::lua_tonumberx(state, arg, &mut is),
                        false => 0.0,
                    };
                    let most = f64::from(crate::MOST_ACROSS);
                    match is != 0 && n.is_finite() {
                        true => n.trunc().clamp(1.0, most) as u64,
                        false => 1,
                    }
                };
                super::spend(TILE.cost(side(columns) * side(rows)))
            }
            Pays::Write => super::spend(WRITTEN.cost(texts(&[3]))),
            Pays::Printed => {
                let mut bytes = 0u64;
                for arg in 1..=top {
                    if ffi::lua_type(state, arg) == ffi::LUA_TSTRING {
                        bytes = bytes.saturating_add(length(state, arg).min(PRINTED_BYTES));
                    }
                }
                let values = SHOWN.cost(units(i64::from(top)));
                super::spend(values.saturating_add(TEXT.cost(bytes)))
            }
        };
        if !paid {
            over(state)
        }
        raising(state)
    }
}

/// The most bytes of a string `print` reads: a printed line's, and one to tell it's cut.
const PRINTED_BYTES: u64 = super::api::PRINTED as u64 + 1;

/// Converts each string among the arguments at `numbers` to the number it is, in place, having
/// paid for its bytes at [`DIGITS`]' rate, failing past the budget as an interrupt does. One that
/// isn't a number becomes an empty string, which the function refuses as it would have refused
/// it: the error names the argument's type, not its text.
///
/// So mlua, which converts a string each time it reads it as a number, converts nothing.
///
/// # Safety
///
/// `state` runs a C function, whose arguments these are. Nothing of Rust's that needs dropping is
/// left in the caller's frame.
unsafe fn converted(state: *mut ffi::lua_State, numbers: &[c_int]) {
    // SAFETY: the caller promises it. Each place is an argument, below the top, which
    // `lua_replace` puts the value pushed in.
    unsafe {
        let top = ffi::lua_gettop(state);
        for &arg in numbers.iter().filter(|&&arg| arg <= top) {
            if ffi::lua_type(state, arg) != ffi::LUA_TSTRING {
                continue;
            }
            if !super::spend(DIGITS.cost(length(state, arg))) {
                over(state)
            }
            let mut is = 0;
            let n = ffi::lua_tonumberx(state, arg, &mut is);
            ffi::lua_rawcheckstack(state, 1);
            match is != 0 {
                true => ffi::lua_pushnumber(state, n),
                false => ffi::lua_pushstring_(state, c"".as_ptr()),
            }
            ffi::lua_replace(state, arg);
        }
    }
}

/// Pays for the table at `index`, if it's one: its room, for each of the call's walks of it
/// ([`WALKS`]), each key and value, at [`ENTRY`]'s rate, their strings' bytes at [`TEXT`]'s, and
/// the tables among its values the same way, `levels` deep in all. It pays for the room first, then
/// as it walks, in batches, failing past the budget as an interrupt does.
///
/// It walks with `lua_rawiter`, which calls no metamethod, so no script runs as it walks. A table
/// keyed by tables or functions goes in address order, which can differ between peers. So a batch
/// pays for whole interrupts of bytes and carries the rest: what a table pays is the same in any
/// order, and a call past the budget fails on every peer.
///
/// # Safety
///
/// `state` runs a C function, and `index` is a value on its stack: one of its arguments, or a
/// table this walk pushed. Nothing of Rust's that needs dropping is left in the caller's frame.
unsafe fn walked(state: *mut ffi::lua_State, index: c_int, levels: u8) {
    // SAFETY: the caller promises it. `lua_tableroom` reads a table, raising no error. Each level
    // pushes a key and a value, within the room `lua_rawcheckstack` makes, and pops both before it
    // walks on.
    unsafe {
        if levels == 0 || ffi::lua_type(state, index) != ffi::LUA_TTABLE {
            return;
        }
        ffi::lua_rawcheckstack(state, 2);
        let table = ffi::lua_absindex(state, index);
        let room = units(i64::from(lua_tableroom(state, table)));
        if !super::spend(ROOM.cost(room.saturating_mul(WALKS))) {
            over(state)
        }
        let (mut entries, mut bytes) = (0u64, 0u64);
        let mut next = 0;
        loop {
            next = ffi::lua_rawiter(state, table, next);
            if next < 0 {
                break;
            }
            entries += 2;
            for at in [-2, -1] {
                if ffi::lua_type(state, at) == ffi::LUA_TSTRING {
                    bytes = bytes.saturating_add(length(state, at));
                }
            }
            if ffi::lua_type(state, -1) == ffi::LUA_TTABLE {
                walked(state, -1, levels - 1);
            }
            ffi::lua_pop(state, 2);
            if entries >= patterns::BATCH {
                let whole = bytes - bytes % TEXT.units;
                bytes -= whole;
                let cost = ENTRY.cost(std::mem::take(&mut entries));
                if !super::spend(cost.saturating_add(TEXT.cost(whole))) {
                    over(state)
                }
            }
        }
        if !super::spend(ENTRY.cost(entries).saturating_add(TEXT.cost(bytes))) {
            over(state)
        }
    }
}

/// Luau's `string.unpack`, which the engine's calls in its place ([`unpacking`]). Each of these C
/// functions is the same in every VM.
static UNPACK: OnceLock<ffi::lua_CFunction> = OnceLock::new();

/// Luau's `table.sort`, which the engine's calls in its place ([`sorting`]).
static SORT: OnceLock<ffi::lua_CFunction> = OnceLock::new();

/// Luau's `utf8.codes` iterator's C function, which the engine's iterators call ([`coded`]).
static CODES: OnceLock<ffi::lua_CFunction> = OnceLock::new();

/// Keeps what the engine's function in place of Luau's `library.name`, at the top of the stack,
/// calls: Luau's C function, or for `utf8.codes` the C function of the iterator it returns. Calls
/// that one with an empty string, which leaves the stack as it was.
///
/// # Safety
///
/// `state`'s stack has room for four values more.
unsafe fn learn(state: *mut ffi::lua_State, library: Option<&CStr>, name: &CStr) {
    let (kept, results, at) = match (library.map(CStr::to_bytes), name.to_bytes()) {
        (Some(b"string"), b"unpack") => (&UNPACK, 0, -1),
        (Some(b"table"), b"sort") => (&SORT, 0, -1),
        (Some(b"utf8"), b"codes") => (&CODES, 3, -3),
        _ => return,
    };
    // SAFETY: the caller promises the room. The function is Luau's, which `lua_tocfunction` reads
    // without calling. `utf8.codes` takes a string and returns its iterator first.
    unsafe {
        if results == 0 {
            if let Some(function) = ffi::lua_tocfunction(state, -1) {
                kept.get_or_init(|| function);
            }
            return;
        }
        ffi::lua_pushvalue(state, -1);
        ffi::lua_pushstring_(state, c"".as_ptr());
        ffi::lua_pushstring_(state, c"".as_ptr());
        ffi::lua_call(state, 2, results);
        if let Some(iterator) = ffi::lua_tocfunction(state, at) {
            kept.get_or_init(|| iterator);
        }
        ffi::lua_pop(state, results);
    }
}

/// A [`CHECKED`] function's replacement.
///
/// It fails on an integer argument that wouldn't cast alike everywhere, and past the budget, as an
/// interrupt does, once it has paid for the function's work. Else it calls the function. A mod's
/// call past its deadline fails as the function returns, if it's due a look at the clock
/// ([`super::late`]).
///
/// Its upvalues are the function and its index in `CHECKED`, and the function's kept closure, if
/// any.
unsafe extern "C-unwind" fn refusing(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls the closure `check_library` made, with its upvalues. The second upvalue
    // is an index in `CHECKED`. The function the closure calls is a library's, or the engine's in
    // its place, and reads no upvalue of its own but the kept closure, the third, so it runs in
    // the closure's frame like in its own. An error raised leaves nothing of Rust's in this frame
    // that needs dropping.
    unsafe {
        let index = ffi::lua_tonumberx(state, ffi::lua_upvalueindex(2), ptr::null_mut());
        let Some(checked) = CHECKED.get(index as usize) else {
            // `check_library` made the closure with the function's place in `CHECKED`.
            process::abort()
        };
        let refused = match checked.reads {
            Reads::Args { at, rest, least } => {
                // The check reads every argument from `rest`'s place on, as the function does:
                // they're paid for first.
                let top = i64::from(ffi::lua_gettop(state));
                if rest.is_some() && !super::spend(ARGUMENTS.cost(units(top))) {
                    over(state)
                }
                args(state, at, rest, least)
            }
            Reads::Format => {
                // The check reads the format, which is paid for as its text first.
                if !super::spend(READ.cost(length(state, 1))) {
                    over(state)
                }
                formatted(state)
            }
        };
        if let Some((arg, what)) = refused {
            let name = checked.name.to_string_lossy();
            let message = format!("invalid argument #{arg} to '{name}' ({what})");
            drop((name, what));
            ffi::lua_rawcheckstack(state, 2);
            ffi::luaL_where(state, 1);
            ffi::lua_pushlstring_(state, message.as_ptr().cast(), message.len());
            drop(message);
            ffi::lua_concat(state, 2);
            ffi::lua_error(state);
        }
        if (checked.costs)(state).is_none() {
            over(state)
        }
        let Some(function) = ffi::lua_tocfunction(state, ffi::lua_upvalueindex(1)) else {
            // `check_library` made the closure of a C function.
            process::abort()
        };
        let returned = function(state);
        // The function has returned, and none listed yields, so an error may leave this frame.
        if super::looks() && guarded(super::late) {
            over(state)
        }
        returned
    }
}

/// Fails the running call past its budget, or a mod's past its deadline, as an interrupt does,
/// naming the line of the script it's at.
///
/// # Safety
///
/// `state` runs, in a hook or in a C function Luau called. Nothing of Rust's that needs dropping
/// is left in the caller's frame, which the error unwinds past to the call into the script.
unsafe fn over(state: *mut ffi::lua_State) -> ! {
    // SAFETY: as the caller promises. mlua catches the error at the call into the script.
    unsafe {
        let (script, line) = position(state);
        let message = guarded(|| super::over_budget(&script, line));
        drop(script);
        ffi::lua_rawcheckstack(state, 1);
        ffi::lua_pushlstring_(state, message.as_ptr().cast(), message.len());
        drop(message);
        ffi::lua_error(state)
    }
}

/// The largest string Luau makes (its `MAXSSIZE`). A call asking for longer fails before its work.
const MOST_STRING: u64 = 1 << 30;

/// The most values Luau's stack holds, as mlua builds it (`LUAI_MAXCSTACK`). A call asking to push
/// more fails before its work.
const MOST_PUSHED: i64 = 1_000_000;

/// The bytes a number takes as a string, at most (Luau's `LUAI_MAXNUM2STR`). A library function
/// takes a number where it reads a string.
const NUMBER_TEXT: u64 = 48;

/// Pays `interrupts` from the running call's budget: `None` past it.
fn pay(interrupts: u64) -> Option<()> {
    super::spend(interrupts).then_some(())
}

/// The bytes of the string at `arg`, converting a number to its string in place, as Luau's
/// libraries do. `None` for another kind, which the function refuses.
///
/// # Safety
///
/// `state` runs a C function, and `arg` is one of its arguments, which it reads as a string. The
/// bytes live while the argument is on the stack.
unsafe fn text<'a>(state: *mut ffi::lua_State, arg: c_int) -> Option<&'a [u8]> {
    // SAFETY: the caller promises it. `lua_tolstring` gives the string's bytes, or converts a
    // number in place and gives its string's.
    unsafe {
        if !matches!(
            ffi::lua_type(state, arg),
            ffi::LUA_TSTRING | ffi::LUA_TNUMBER
        ) {
            return None;
        }
        let mut len = 0;
        let bytes = ffi::lua_tolstring(state, arg, &mut len);
        (!bytes.is_null()).then(|| std::slice::from_raw_parts(bytes.cast::<u8>(), len))
    }
}

/// The length of the string or buffer at `arg`, without converting it: [`NUMBER_TEXT`] for a
/// number, and 0 for another kind or none, which the function refuses or reads as nil.
///
/// `arg` is an argument, or an upvalue's pseudo-index.
///
/// # Safety
///
/// `state` runs a C function.
unsafe fn length(state: *mut ffi::lua_State, arg: c_int) -> u64 {
    // SAFETY: the caller promises it. An argument past the last isn't read, so Luau's checks of an
    // index hold. Neither call converts anything.
    unsafe {
        if arg > ffi::lua_gettop(state) {
            return 0;
        }
        let mut len = 0;
        match ffi::lua_type(state, arg) {
            ffi::LUA_TSTRING => {
                ffi::lua_tolstring(state, arg, &mut len);
            }
            ffi::LUA_TBUFFER => {
                ffi::lua_tobuffer(state, arg, &mut len);
            }
            ffi::LUA_TNUMBER => return NUMBER_TEXT,
            _ => {}
        }
        len as u64
    }
}

/// Argument `arg` as the integer Luau's libraries read it as, cut toward zero: `default` if it's
/// none or nil. Another kind reads as `default` too, because the function refuses it.
///
/// The integer checks have refused a number past an `int`'s range, for each argument read here. A
/// string pays for its bytes at [`NUMERALS`]' rate before it's converted, failing past the budget
/// as an interrupt does.
///
/// # Safety
///
/// `state` runs a C function, as [`over`] says.
unsafe fn integer(state: *mut ffi::lua_State, arg: c_int, default: i64) -> i64 {
    // SAFETY: the caller promises it. `lua_tonumberx` converts nothing on the stack.
    unsafe {
        if ffi::lua_isnoneornil(state, arg) != 0 {
            return default;
        }
        numerals(state, arg);
        let mut is = 0;
        let n = ffi::lua_tonumberx(state, arg, &mut is);
        if is == 0 { default } else { n as i64 }
    }
}

/// The length of the table at `arg`, as `#` gives it, if it's a table.
///
/// # Safety
///
/// `state` runs a C function.
unsafe fn table_length(state: *mut ffi::lua_State, arg: c_int) -> Option<i64> {
    // SAFETY: the caller promises it. `lua_objlen` reads a table's border without calling
    // anything.
    unsafe {
        (ffi::lua_type(state, arg) == ffi::LUA_TTABLE)
            .then(|| i64::from(ffi::lua_objlen_(state, arg)))
    }
}

/// `pos`, a place in a string of `len` bytes, as Luau's `posrelat` reads it: from the end if
/// negative, and 0 before the start.
fn relative(pos: i64, len: u64) -> i64 {
    let pos = if pos < 0 {
        pos.saturating_add(len as i64 + 1)
    } else {
        pos
    };
    pos.max(0)
}

/// `count` as units, none if negative.
fn units(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

/// A function whose work is its call alone.
unsafe fn free(_: *mut ffi::lua_State) -> Option<()> {
    Some(())
}

/// `string.lower(s)`, `string.upper(s)` and `string.reverse(s)`: their bytes, at [`READ`]'s rate.
unsafe fn read(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as `Costs` says, `state` runs the function, and these are its arguments.
    pay(READ.cost(unsafe { length(state, 1) }))?;
    Some(())
}

/// `buffer.fromstring(s)` and `buffer.tostring(b)`: the bytes made, at [`MADE`]'s rate.
unsafe fn made(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    pay(MADE.cost(unsafe { length(state, 1) }))?;
    Some(())
}

/// `string.rep(s, n)`: the bytes made, at [`MADE`]'s rate. A string past Luau's largest is
/// refused before it's made.
unsafe fn repeated(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let (len, n) = unsafe { (length(state, 1), integer(state, 2, 0)) };
    let made = match u64::try_from(n) {
        Ok(n) if n > 0 && len <= MOST_STRING / n => len * n,
        _ => 0,
    };
    pay(MADE.cost(made))?;
    Some(())
}

/// `string.sub(s, i, j)`: the bytes made, at [`MADE`]'s rate.
unsafe fn sub(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let (len, i, j) = unsafe {
        (
            length(state, 1),
            integer(state, 2, 1),
            integer(state, 3, -1),
        )
    };
    let first = relative(i, len).max(1);
    let last = relative(j, len).min(len as i64);
    pay(MADE.cost(units(last - first + 1)))?;
    Some(())
}

/// `string.byte(s, i, j)`: the values it pushes, at [`ELEMENTS`]' rate.
unsafe fn bytes(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let (len, i) = unsafe { (length(state, 1), integer(state, 2, 1)) };
    let first = relative(i, len);
    // SAFETY: as for `read`.
    let last = relative(unsafe { integer(state, 3, first) }, len).min(len as i64);
    pay(ELEMENTS.cost(units(last - first.max(1) + 1)))?;
    Some(())
}

/// `string.format(format, ...)`: each conversion, [`ITEM`] interrupts, a float's more by its
/// digits ([`DIGIT`]), and the strings it copies, at [`MADE`]'s rate or `%q`'s [`QUOTED`]. The
/// format's text was paid for as it was checked ([`refusing`]).
///
/// It reads the format like [`formatted`] does.
unsafe fn formatting(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`. The format string's bytes live while it's on the stack, and
    // `lua_tolstring` converts nothing of a string.
    unsafe {
        if ffi::lua_type(state, 1) != ffi::LUA_TSTRING {
            return Some(());
        }
        let mut len = 0;
        let format = ffi::lua_tolstring(state, 1, &mut len);
        let format = std::slice::from_raw_parts(format.cast::<u8>(), len);
        let (mut cost, mut arg, mut i) = (0u64, 1, 0);
        while i < format.len() {
            if format[i] != b'%' {
                i += 1;
                continue;
            }
            i += 1;
            match format.get(i) {
                Some(b'%') => {
                    i += 1;
                    continue;
                }
                Some(b'*') => {
                    i += 1;
                    arg += 1;
                    cost = cost.saturating_add(ITEM + MADE.cost(length(state, arg)));
                    continue;
                }
                _ => {}
            }
            arg += 1;
            while format.get(i).is_some_and(|c| b"-+ #0".contains(c)) {
                i += 1;
            }
            let digits = |i: &mut usize| {
                let mut n = 0;
                for _ in 0..2 {
                    if let Some(&digit) = format.get(*i).filter(|c| c.is_ascii_digit()) {
                        n = n * 10 + u64::from(digit - b'0');
                        *i += 1;
                    }
                }
                n
            };
            digits(&mut i);
            let mut precision = 6;
            if format.get(i) == Some(&b'.') {
                i += 1;
                precision = digits(&mut i);
            }
            let Some(&conversion) = format.get(i) else {
                break;
            };
            i += 1;
            let more = match conversion {
                b'e' | b'E' | b'f' | b'g' | b'G' => {
                    let x = number(state, arg, Cast::Long).unwrap_or(0.0);
                    // `%f` writes one digit before the point of a value under 1.
                    let tens = match conversion {
                        b'f' if x.abs() < 1.0 => 1,
                        _ => tens(x),
                    };
                    DIGIT * tens + precision
                }
                b's' => MADE.cost(length(state, arg)),
                b'q' => QUOTED.cost(length(state, arg)),
                _ => 0,
            };
            cost = cost.saturating_add(ITEM + more);
        }
        pay(cost)?;
        Some(())
    }
}

/// The powers of ten of `x`'s magnitude, at least as many as there are, read from its exponent's
/// bits so alike everywhere: the digits `%f` writes before the point, or the scale `%e` and `%g`
/// work at.
fn tens(x: f64) -> u64 {
    // Zero's exponent bits read as a subnormal's, but it's one digit.
    if x == 0.0 {
        return 1;
    }
    let biased = (x.to_bits() >> 52) & 0x7ff;
    // A subnormal's exponent, -1074 at the least, is below its biased one's.
    let binary = if biased == 0 {
        1074
    } else {
        (biased as i64 - 1023).unsigned_abs()
    };
    // 1233 / 4096 is just under log10(2).
    (((binary + 1) * 1233) >> 12) + 1
}

/// `string.pack(format, ...)`: what it writes, at [`PARSED`]'s rate, and the strings it copies, at
/// [`MADE`]'s. Its format is read first, at [`PARSED`]'s rate.
///
/// It reads the format like Luau's `getoption`, counting an option of fixed size as 16 bytes, its
/// most with alignment, and `c` as its size. `X` takes its alignment from the option after it,
/// which packs nothing and reads no argument.
unsafe fn packing(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`. `string.pack` reads its format as a string.
    unsafe {
        let Some(format) = text(state, 1) else {
            return Some(());
        };
        pay(PARSED.cost(format.len() as u64))?;
        let (mut written, mut copied, mut arg, mut i) = (0u64, 0u64, 1, 0);
        let number = |i: &mut usize| {
            let mut n = 0u64;
            while let Some(&digit) = format.get(*i).filter(|c| c.is_ascii_digit()) {
                n = (n * 10 + u64::from(digit - b'0')).min(MOST_STRING);
                *i += 1;
            }
            n
        };
        while i < format.len() {
            let option = format[i];
            i += 1;
            match option {
                b'c' => {
                    arg += 1;
                    written += number(&mut i);
                }
                b's' | b'z' => {
                    number(&mut i);
                    arg += 1;
                    written += 16;
                    copied += length(state, arg);
                }
                b'i' | b'I' => {
                    number(&mut i);
                    arg += 1;
                    written += 16;
                }
                b'!' => {
                    number(&mut i);
                }
                b'b' | b'B' | b'h' | b'H' | b'l' | b'L' | b'j' | b'J' | b'T' | b'f' | b'd'
                | b'n' => {
                    arg += 1;
                    written += 16;
                }
                b'x' => written += 16,
                b'X' => {
                    written += 16;
                    if i < format.len() {
                        i += 1;
                        number(&mut i);
                    }
                }
                b' ' | b'<' | b'>' | b'=' => {}
                // Luau refuses the option.
                _ => break,
            }
        }
        pay(PARSED.cost(written) + MADE.cost(copied))?;
        Some(())
    }
}

/// `string.packsize(format)`: its format, read at [`PARSED`]'s rate.
unsafe fn sizing(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    pay(PARSED.cost(unsafe { length(state, 1) }))?;
    Some(())
}

/// `select(n, ...)`: the values it's given, at [`ELEMENTS`]' rate, which it returns from its `n`th
/// on. `utf8.char(...)` pays as much again for writing each.
unsafe fn values(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    pay(ELEMENTS.cost(units(i64::from(unsafe { ffi::lua_gettop(state) }))))?;
    Some(())
}

/// `table.pack(...)`: the values it puts in its table, at [`ARGUMENTS`]' rate.
unsafe fn arguments(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    pay(ARGUMENTS.cost(units(i64::from(unsafe { ffi::lua_gettop(state) }))))?;
    Some(())
}

/// `table.unpack(t, i, j)` and `unpack`: the values it pushes, at [`ELEMENTS`]' rate. More than
/// Luau's stack holds is refused before any work.
unsafe fn unpacked(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    unsafe {
        let Some(n) = table_length(state, 1) else {
            return Some(());
        };
        let count = integer(state, 3, n) - integer(state, 2, 1) + 1;
        if count <= MOST_PUSHED {
            pay(ELEMENTS.cost(units(count)))?;
        }
        Some(())
    }
}

/// `table.concat(t, separator, i, j)`: the values it reads, twice at [`ELEMENTS`]' rate, the
/// numbers among them, which it writes as text, at [`CONVERTED`]'s, and the bytes of its strings
/// and separators, at [`MADE`]'s. Telling them apart reads the values once more than Luau does,
/// after the first charge pays for it.
unsafe fn joined(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`. Each value read is pushed and popped.
    unsafe {
        let sep = match ffi::lua_type(state, 2) {
            ffi::LUA_TNONE | ffi::LUA_TNIL => 0,
            ffi::LUA_TSTRING | ffi::LUA_TNUMBER => length(state, 2),
            _ => return Some(()),
        };
        let Some(n) = table_length(state, 1) else {
            return Some(());
        };
        let (first, last) = (integer(state, 3, 1), integer(state, 4, n));
        pay(ELEMENTS.cost(units(last - first + 1).saturating_mul(2)))?;
        ffi::lua_rawcheckstack(state, 1);
        let (mut numbers, mut bytes) = (0u64, 0u64);
        for index in first..=last {
            let kind = ffi::lua_rawgeti_(state, 1, index as c_int);
            let item = if kind == ffi::LUA_TSTRING {
                length(state, -1)
            } else {
                0
            };
            ffi::lua_pop(state, 1);
            match kind {
                ffi::LUA_TNUMBER => numbers += 1,
                ffi::LUA_TSTRING => bytes = bytes.saturating_add(item),
                // Luau refuses the value, and works no further.
                _ => break,
            }
            if index < last {
                bytes = bytes.saturating_add(sep);
            }
        }
        pay(CONVERTED.cost(numbers).saturating_add(MADE.cost(bytes)))?;
        Some(())
    }
}

/// `table.create(n, value)`: the slots it makes, at [`SLOTS`]' rate with a value and
/// [`EMPTY_SLOTS`]' without.
unsafe fn created(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let (n, filled) = unsafe { (integer(state, 1, 0), ffi::lua_isnoneornil(state, 2) == 0) };
    let rate = if filled { SLOTS } else { EMPTY_SLOTS };
    pay(rate.cost(units(n)))?;
    Some(())
}

/// `table.foreachi(t, f)`: the calls it makes, at [`CALLED`]'s rate.
unsafe fn called(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let n = unsafe { table_length(state, 1) }.unwrap_or(0);
    pay(CALLED.cost(units(n)))?;
    Some(())
}

/// `table.insert(t, pos, value)`: the values it moves up, each read and written, at [`ELEMENTS`]'
/// rate. An append, with two arguments, moves none.
unsafe fn inserted(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    unsafe {
        let Some(n) = table_length(state, 1).filter(|_| ffi::lua_gettop(state) == 3) else {
            return Some(());
        };
        let pos = integer(state, 2, 0);
        if (1..=n).contains(&pos) {
            pay(ELEMENTS.cost(units(n - pos + 1) * 2))?;
        }
        Some(())
    }
}

/// `table.remove(t, pos)`: the values it moves down, each read and written, at [`ELEMENTS`]' rate.
unsafe fn removed(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    unsafe {
        let Some(n) = table_length(state, 1) else {
            return Some(());
        };
        let pos = integer(state, 2, n);
        if (1..=n).contains(&pos) {
            pay(ELEMENTS.cost(units(n - pos) * 2))?;
        }
        Some(())
    }
}

/// `table.move(a, f, e, t, b)`: the values it moves, each read and written, at [`ELEMENTS`]' rate.
unsafe fn moved(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let count = unsafe { integer(state, 3, 0) - integer(state, 2, 1) + 1 };
    pay(ELEMENTS.cost(units(count).saturating_mul(2)))?;
    Some(())
}

/// `table.sort(t, comparator)` in place of Luau's, which it calls, except for a list of strings
/// without a comparator, which it sorts itself ([`listed`]). Like Luau's, it sorts the list's `#t`
/// values from 1.
///
/// - With a comparator, Luau sorts once its comparisons are paid for: n·⌈log2 n⌉ of them for n
///   values, at [`COMPARED`]'s rate. The comparator's own code pays its interrupts.
/// - Without one, it first reads the values, at [`ELEMENTS`]' rate, to tell what they are. A list
///   of no strings sorts as with a comparator.
/// - A list that mixes strings with other values fails as Luau's fails it, comparing a string with
///   another kind in its first pass. Luau's sort runs with the engine's comparison in place of its
///   own ([`ordering`]), which pays as it goes for the strings it compares first.
///
/// For values in random order, Luau's sort makes about n·⌈log2 n⌉ comparisons: up to a tenth more
/// on average, and up to about a quarter more for a few orders in a thousand. Luau 0.740's, given a
/// comparator that counts, made 1.01 to 1.07 times as many on average over 500 to 5,000 shuffles
/// each of 500 to 8,192 values, and at most 1.18 to 1.26 times; 0.3 to 0.8% of the shuffles passed
/// 1.15 times. Its worst order, which falls back to a heap sort, takes a few times as many.
unsafe extern "C-unwind" fn sorting(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `table.sort`, through `refusing`, with the call's arguments and the
    // kept comparison as `refusing`'s third upvalue. Luau's `table.sort` reads no upvalue, so it
    // runs in this frame like in its own. `lua_rawcheckstack` makes room for what `listed` pushes.
    // An error raised leaves nothing of Rust's that needs dropping: `listed` gives its lists back
    // before it returns.
    unsafe {
        let Some(&sort) = SORT.get() else {
            // `check_library` learned it before making `table.sort`.
            process::abort()
        };
        // Luau's refuses another kind, or a read-only table, before any work.
        if ffi::lua_type(state, 1) != ffi::LUA_TTABLE || ffi::lua_getreadonly(state, 1) != 0 {
            return sort(state);
        }
        let n = units(i64::from(ffi::lua_objlen_(state, 1)));
        if n < 2 {
            return sort(state);
        }
        let comparisons = n.saturating_mul(u64::from(u64::BITS - (n - 1).leading_zeros()));
        if ffi::lua_isnoneornil(state, 2) == 0 {
            if !super::spend(COMPARED.cost(comparisons)) {
                over(state)
            }
            return sort(state);
        }
        if !super::spend(ELEMENTS.cost(n)) {
            over(state)
        }
        ffi::lua_rawcheckstack(state, 2);
        match listed(state, n as usize) {
            Listed::Sorted => 0,
            Listed::Over => over(state),
            Listed::Other => {
                if !super::spend(COMPARED.cost(comparisons)) {
                    over(state)
                }
                sort(state)
            }
            Listed::Mixed => {
                ffi::lua_settop(state, 1);
                ffi::lua_pushvalue(state, ffi::lua_upvalueindex(3));
                sort(state)
            }
        }
    }
}

/// What [`listed`] found the values of a list to be, and did.
enum Listed {
    /// Strings, which it sorted.
    Sorted,
    /// Strings, whose sort ran past the budget, leaving the list as it was.
    Over,
    /// No strings.
    Other,
    /// Strings and other values.
    Mixed,
}

/// A string of a list the engine sorts: where its bytes are, how many, and its place in the list,
/// from 1, or 0 once it's back in the list. Luau keeps one string of each text, so two strings
/// are alike only at one place.
#[derive(Clone, Copy)]
struct Text {
    bytes: *const u8,
    len: usize,
    at: c_int,
}

impl Text {
    /// The string's bytes.
    ///
    /// # Safety
    ///
    /// The string lives: the list holds it, and no script runs, so nothing collects it.
    unsafe fn bytes<'a>(self) -> &'a [u8] {
        // SAFETY: the caller promises it, and Luau gave `bytes` and `len` together.
        unsafe { std::slice::from_raw_parts(self.bytes, self.len) }
    }
}

thread_local! {
    /// The strings of the list the engine sorts and room to merge half of them, kept between
    /// sorts, so a sort allocates only as its list outgrows those before.
    static TEXTS: RefCell<(Vec<Text>, Vec<Text>)> =
        const { RefCell::new((Vec::new(), Vec::new())) };
}

/// The most strings [`TEXTS`] keeps room for between sorts: 1.5 MiB, and half as much to merge.
///
/// So a script that sorts a list of up to so many each tick allocates only for its first sort, as
/// a frame mustn't. A game's sort of more strings allocates each time. A mod's runs past its
/// budget, in any order: the merge sort isn't adaptive, and each merge compares at least as often
/// as its shorter half has strings, (n/2)·log2 n times in all for strings in order. With their
/// reads and writes back, a mod sorts at most about 31,000 strings.
const KEPT_TEXTS: usize = 1 << 16;

/// Reads the `n` values of the list at argument 1 and, if all are strings, sorts them as Luau's
/// sort without a comparator would, then puts them back in the list in order.
///
/// Luau keeps one string of each text, so strings alike are one value, and any sort gives Luau's
/// order. This one is a merge sort, which makes about n·log2 n − 1.25·n comparisons for strings in
/// random order, and n·log2 n at most. It pays for each comparison as it's made, alike on every
/// peer: [`SORTED`]'s rate, and the bytes it compares at [`STRING_COMPARED`]'s. Those are the bytes
/// two strings share at their start and the first that differs, at most the shorter's, as Luau
/// compares them. Two strings at one place are alike at once, as Luau's comparison finds them. Then
/// putting the strings back costs as much as reading them did. So a sort of long strings that
/// differ early, or are the same few, fits a budget, and one of 2,000 strings in random order that
/// share 4 KiB starts runs past it.
///
/// # Safety
///
/// `state` runs `table.sort`, whose argument 1 is a table that isn't read-only, with at least `n`
/// values in its array, and whose stack has room for two values more.
unsafe fn listed(state: *mut ffi::lua_State, n: usize) -> Listed {
    TEXTS.with(|texts| {
        // The sort calls nothing that sorts again, so the lists are never in use here.
        let Ok(mut texts) = texts.try_borrow_mut() else {
            return Listed::Mixed;
        };
        let (list, scratch) = &mut *texts;
        list.clear();
        // SAFETY: the caller promises the list and the room. Each value read is pushed and
        // popped. A string's bytes live while the list holds it.
        unsafe {
            for at in 1..=n as c_int {
                if ffi::lua_rawgeti_(state, 1, at) == ffi::LUA_TSTRING {
                    let mut len = 0;
                    let bytes = ffi::lua_tolstring(state, -1, &mut len).cast::<u8>();
                    list.push(Text { bytes, len, at });
                }
                ffi::lua_pop(state, 1);
            }
        }
        let listed = match list.len() {
            0 => Listed::Other,
            strings if strings < n => Listed::Mixed,
            // SAFETY: as the caller promises, and every value is a string, whose bytes live while
            // the list holds it.
            _ => match unsafe { sorted_back(state, list, scratch) } {
                true => Listed::Sorted,
                false => Listed::Over,
            },
        };
        list.clear();
        scratch.clear();
        list.shrink_to(KEPT_TEXTS);
        scratch.shrink_to(KEPT_TEXTS / 2);
        listed
    })
}

/// Sorts `list`, the strings of the list at argument 1, paying for each comparison as [`listed`]
/// says, and puts them back in the list in order. False past the budget, with the list as it was.
///
/// # Safety
///
/// As for [`listed`], and `list` holds each value of the list, a string, with its place.
unsafe fn sorted_back(
    state: *mut ffi::lua_State,
    list: &mut [Text],
    scratch: &mut Vec<Text>,
) -> bool {
    let (mut comparisons, mut bytes) = (0u64, 0u64);
    // Pays for the comparisons counted and the bytes they compared: all of them if `last`, else in
    // whole interrupts, carrying the rest.
    let settle = |comparisons: &mut u64, bytes: &mut u64, last: bool| {
        let paid = match last {
            true => *bytes,
            false => *bytes - *bytes % STRING_COMPARED.units,
        };
        *bytes -= paid;
        let cost = SORTED.cost(std::mem::take(comparisons));
        super::spend(cost.saturating_add(STRING_COMPARED.cost(paid)))
    };
    let mut less = |a: &Text, b: &Text| {
        comparisons += 1;
        let less = a.bytes != b.bytes && {
            // SAFETY: as the caller promises, both strings live.
            let (a, b) = unsafe { (a.bytes(), b.bytes()) };
            let same = prefix(a, b);
            bytes += same as u64 + 1;
            match (a.get(same), b.get(same)) {
                (Some(a), Some(b)) => a < b,
                (a, b) => a.is_none() && b.is_some(),
            }
        };
        let due =
            comparisons >= patterns::BATCH || bytes >= patterns::BATCH * STRING_COMPARED.units;
        match !due || settle(&mut comparisons, &mut bytes, false) {
            true => Ok(less),
            false => Err(()),
        }
    };
    scratch.clear();
    scratch.extend_from_slice(&list[..list.len() / 2]);
    if merge_sort(list, scratch, &mut less).is_err()
        || !settle(&mut comparisons, &mut bytes, true)
        || !super::spend(ELEMENTS.cost(list.len() as u64))
    {
        return false;
    }
    // Each string goes to its place along the cycles of places, the cycle's first held while its
    // place is written.
    // SAFETY: as the caller promises. At most two values are pushed, the cycle's first and the
    // string moving, and each is set in the list, which pops it. Setting a place of the array,
    // which holds a value, allocates nothing.
    unsafe {
        for start in 0..list.len() {
            let first = std::mem::replace(&mut list[start].at, 0);
            let place = start as c_int + 1;
            if first == 0 || first == place {
                continue;
            }
            ffi::lua_rawgeti_(state, 1, place);
            let (mut to, mut from) = (place, first);
            while from != place {
                ffi::lua_rawgeti_(state, 1, from);
                ffi::lua_rawseti_(state, 1, to);
                to = from;
                from = std::mem::replace(&mut list[from as usize - 1].at, 0);
            }
            ffi::lua_rawseti_(state, 1, to);
        }
    }
    true
}

/// Sorts `list` by `less`, keeping alike values in their order, with `scratch` for room: the
/// engine's own sorts of what scripts name, as [`merge_sort`] sorts them.
///
/// Each of its ⌈log2 n⌉ levels places each value once, by at most one comparison with another.
/// So where a comparison costs at most what the value it places costs, such as names' common
/// start, the sort costs at most ⌈log2 n⌉ times all the values' costs ([`names_sorted`]),
/// whatever their order. It allocates nothing once `scratch` has held half as many.
pub(super) fn merge_sorted<T: Copy>(
    list: &mut [T],
    scratch: &mut Vec<T>,
    mut less: impl FnMut(&T, &T) -> bool,
) {
    scratch.clear();
    scratch.extend_from_slice(&list[..list.len() / 2]);
    let sorted = merge_sort(list, scratch, &mut |a, b| {
        Ok::<_, std::convert::Infallible>(less(a, b))
    });
    match sorted {
        Ok(()) => {}
        Err(never) => match never {},
    }
}

/// Sorts `list` by `less` with `scratch`, at least half `list`'s length, to merge into: a merge
/// sort, which stops at the first comparison that fails.
fn merge_sort<T: Copy, E>(
    list: &mut [T],
    scratch: &mut [T],
    less: &mut impl FnMut(&T, &T) -> Result<bool, E>,
) -> Result<(), E> {
    let n = list.len();
    if n < 2 {
        return Ok(());
    }
    let half = n / 2;
    merge_sort(&mut list[..half], scratch, less)?;
    merge_sort(&mut list[half..], scratch, less)?;
    scratch[..half].copy_from_slice(&list[..half]);
    let (mut left, mut right, mut to) = (0, half, 0);
    while left < half && right < n {
        if less(&list[right], &scratch[left])? {
            list[to] = list[right];
            right += 1;
        } else {
            list[to] = scratch[left];
            left += 1;
        }
        to += 1;
    }
    list[to..to + half - left].copy_from_slice(&scratch[left..half]);
    Ok(())
}

/// `table.sort`'s comparison of two values `a < b`, in place of Luau's for a list that mixes
/// strings with other values ([`sorting`]). It answers as Luau's does, raising its errors, and
/// pays for each comparison: the call at [`ORDERED`]'s rate, and two strings' bytes it compares at
/// [`STRING_COMPARED`]'s, as [`listed`] counts them. A string compared with itself compares no
/// bytes, as Luau's comparison finds it alike at once.
unsafe extern "C-unwind" fn ordering(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau's sort calls it with two values. Strings' bytes live while they're on the
    // stack. `lua_lessthan` compares as Luau's sort does without a comparator, raising the same
    // errors. An error raised leaves nothing of Rust's that needs dropping.
    unsafe {
        let strings = ffi::lua_type(state, 1) == ffi::LUA_TSTRING
            && ffi::lua_type(state, 2) == ffi::LUA_TSTRING;
        let less = if strings {
            let (a, b) = (string_at(state, 1), string_at(state, 2));
            let same = (a.as_ptr() != b.as_ptr()).then(|| prefix(a, b));
            let bytes = same.map_or(0, |same| STRING_COMPARED.cost(same as u64 + 1));
            if !super::spend(ORDERED.cost(1).saturating_add(bytes)) {
                over(state)
            }
            match same.map(|same| (a.get(same), b.get(same))) {
                None => false,
                Some((Some(a), Some(b))) => a < b,
                Some((a, b)) => a.is_none() && b.is_some(),
            }
        } else {
            if !super::spend(ORDERED.cost(1)) {
                over(state)
            }
            ffi::lua_lessthan(state, 1, 2) != 0
        };
        ffi::lua_pushboolean(state, c_int::from(less));
        1
    }
}

/// How many bytes `a` and `b` share at their start.
fn prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let mut at = 0;
    for (x, y) in a.as_chunks::<16>().0.iter().zip(b.as_chunks::<16>().0) {
        if x != y {
            break;
        }
        at += 16;
    }
    while at < n && a[at] == b[at] {
        at += 1;
    }
    at
}

/// `buffer.create(n)`: its zeros, at [`FILLED`]'s rate.
unsafe fn zeroed(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    pay(FILLED.cost(units(unsafe { integer(state, 1, 0) })))?;
    Some(())
}

/// `buffer.fill(b, offset, value, count)`: the bytes it sets, at [`FILLED`]'s rate.
unsafe fn filled(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let count = unsafe {
        let len = length(state, 1);
        integer(state, 4, len as i64 - integer(state, 2, 0)).min(len as i64)
    };
    pay(FILLED.cost(units(count)))?;
    Some(())
}

/// `buffer.copy(target, offset, source, sourceOffset, count)`: the bytes it copies, at
/// [`COPIED`]'s rate.
unsafe fn copied(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let count = unsafe {
        let len = length(state, 3);
        integer(state, 5, len as i64 - integer(state, 4, 0)).min(len as i64)
    };
    pay(COPIED.cost(units(count)))?;
    Some(())
}

/// `buffer.writestring(b, offset, s, count)`: the bytes it copies, at [`COPIED`]'s rate.
unsafe fn written(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let count = unsafe {
        let len = length(state, 3);
        integer(state, 4, len as i64).min(len as i64)
    };
    pay(COPIED.cost(units(count)))?;
    Some(())
}

/// `buffer.readstring(b, offset, count)`: the bytes made, at [`MADE`]'s rate.
unsafe fn read_string(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let count = unsafe { integer(state, 3, 0).min(length(state, 1) as i64) };
    pay(MADE.cost(units(count)))?;
    Some(())
}

/// `utf8.len(s, i, j)`: the bytes it reads, at [`READ`]'s rate.
unsafe fn counted(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let (len, i, j) = unsafe {
        (
            length(state, 1),
            integer(state, 2, 1),
            integer(state, 3, -1),
        )
    };
    let read = (relative(j, len) - relative(i, len) + 1).min(len as i64);
    pay(READ.cost(units(read)))?;
    Some(())
}

/// `utf8.codepoint(s, i, j)`: the bytes it reads, each a value pushed at most, at [`ELEMENTS`]'
/// rate.
unsafe fn codepoints(state: *mut ffi::lua_State) -> Option<()> {
    // SAFETY: as for `read`.
    let (len, first) = unsafe { (length(state, 1), integer(state, 2, 1)) };
    let first = relative(first, len);
    // SAFETY: as for `read`.
    let last = relative(unsafe { integer(state, 3, first) }, len);
    pay(ELEMENTS.cost(units((last - first + 1).min(len as i64))))?;
    Some(())
}

/// The call's result at `at`, counting from 0, if it's a number. Its results are the top `returned`
/// values of the stack.
///
/// # Safety
///
/// `state` runs a C function, whose call returned `returned` values.
unsafe fn result(state: *mut ffi::lua_State, returned: c_int, at: c_int) -> Option<i64> {
    // SAFETY: the caller promises it. `lua_tonumberx` converts nothing on the stack.
    unsafe {
        let index = at - returned;
        (at < returned && ffi::lua_type(state, index) == ffi::LUA_TNUMBER)
            .then(|| ffi::lua_tonumberx(state, index, ptr::null_mut()) as i64)
    }
}

/// `string.unpack(format, data, init)` in place of Luau's, which it calls. Its format costs twice
/// its bytes at [`PARSED`]'s rate, before it runs. Then it pays for what it read, the bytes from
/// `init` to where its next read would start, at [`MADE`]'s rate.
///
/// Before it runs, it takes the data from `init` to its end from the budget, all the budget holds
/// if less, and gives back what it didn't read once it has run ([`super::take`]). So an unpack
/// that fails, past the data's end or at a `z` without its zero, pays for the rest of the data,
/// and a loop that catches such failures runs past its budget.
unsafe extern "C-unwind" fn unpacking(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `string.unpack`, through `refusing`, with the call's arguments.
    // Luau's `string.unpack` reads no upvalue, so it runs in this frame like in its own. It returns
    // the values it read, then the place its next read would start. An error raised leaves nothing
    // of Rust's that needs dropping.
    unsafe {
        let Some(&unpack) = UNPACK.get() else {
            // `check_library` learned it before making `string.unpack`.
            process::abort()
        };
        let (format, data) = (length(state, 1), length(state, 2));
        if !super::spend(PARSED.cost(format.saturating_mul(2))) {
            over(state)
        }
        // Where it reads from, from 1, as Luau's reads it.
        let init = relative(integer(state, 3, 1), data).max(1);
        let rest = data.saturating_sub(units(init - 1));
        let taken = super::take(MADE.cost(rest));
        let returned = unpack(state);
        let next = result(state, returned, returned - 1).unwrap_or(init);
        let read = MADE.cost(units(next - init));
        match read.checked_sub(taken) {
            None => super::refund(taken - read),
            Some(more) => {
                if !super::spend(more) {
                    over(state)
                }
            }
        }
        returned
    }
}

/// The bytes of the string at `index`, which live while it stays there: an argument Luau has
/// checked to be a string, or an upvalue that is one.
///
/// # Safety
///
/// `state` runs a C function, and the value at `index` is a string.
unsafe fn string_at<'a>(state: *mut ffi::lua_State, index: c_int) -> &'a [u8] {
    // SAFETY: the caller promises it. `lua_tolstring` converts nothing of a string.
    unsafe {
        let mut len = 0;
        let bytes = ffi::lua_tolstring(state, index, &mut len);
        match bytes.is_null() {
            true => &[],
            false => std::slice::from_raw_parts(bytes.cast::<u8>(), len),
        }
    }
}

/// Luau's `posrelat` for its string library: `pos`, a place in a string of `len` bytes, from the
/// end if negative, and 0 before the start.
fn string_place(pos: c_int, len: usize) -> c_int {
    let pos = if pos < 0 {
        pos.saturating_add(c_int::try_from(len).unwrap_or(c_int::MAX))
            .saturating_add(1)
    } else {
        pos
    };
    pos.max(0)
}

/// What `result` holds, or the running call failed as Luau's string library fails it ([`fail`]).
///
/// # Safety
///
/// As for [`fail`].
unsafe fn ok<T>(state: *mut ffi::lua_State, result: Result<T, Failed>) -> T {
    match result {
        Ok(value) => value,
        // SAFETY: the caller promises it.
        Err(failed) => unsafe { fail(state, failed) },
    }
}

/// Fails the running call as Luau's string library fails it for `failed`: past its budget as an
/// interrupt does, or with Luau's message for a malformed pattern.
///
/// # Safety
///
/// `state` runs a C function Luau called. Nothing of Rust's that needs dropping is left in the
/// caller's frame, which the error unwinds past to the call into the script.
unsafe fn fail(state: *mut ffi::lua_State, failed: Failed) -> ! {
    // SAFETY: the caller promises it.
    unsafe {
        match failed {
            Failed::Spent => over(state),
            Failed::Bad(message) => raise(state, message),
        }
    }
}

/// Raises `message` as Luau's `luaL_error` does, after the script and line that called the running
/// C function.
///
/// # Safety
///
/// As for [`fail`].
unsafe fn raise(state: *mut ffi::lua_State, message: Cow<'static, str>) -> ! {
    // SAFETY: the caller promises it. The message is copied into Luau's string, then dropped.
    unsafe {
        ffi::lua_rawcheckstack(state, 2);
        ffi::luaL_where(state, 1);
        ffi::lua_pushlstring_(state, message.as_ptr().cast(), message.len());
        drop(message);
        ffi::lua_concat(state, 2);
        ffi::lua_error(state)
    }
}

/// Pays for `steps` of a match or a plain find, at [`STEPPED`]'s rate: false past the budget.
fn stepped(steps: u64) -> bool {
    super::spend(STEPPED.cost(steps))
}

/// Raises `message` as [`raise`] does, once the steps `matcher` counted are paid for, so a loop of
/// searches that fail pays for each.
///
/// # Safety
///
/// As for [`fail`].
unsafe fn malformed(
    state: *mut ffi::lua_State,
    matcher: &mut Matcher<'_>,
    message: &'static str,
) -> ! {
    // SAFETY: the caller promises it.
    unsafe {
        ok(state, matcher.settle());
        raise(state, Cow::Borrowed(message))
    }
}

/// `string.find(s, pattern, init, plain)` in place of Luau's ([`found`]).
unsafe extern "C-unwind" fn seeking(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `string.find`, through `refusing`, with the call's arguments.
    unsafe { found(state, true) }
}

/// `string.match(s, pattern, init)` in place of Luau's ([`found`]).
unsafe extern "C-unwind" fn matching(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `string.match`, through `refusing`, with the call's arguments.
    unsafe { found(state, false) }
}

/// Luau's `str_find_aux` for `string.find` (`find`) or `string.match`, matching on [`patterns`] and
/// paying for each step as it goes ([`stepped`]).
///
/// A find of a pattern without special characters, or asked to be plain, searches plainly
/// ([`patterns::plain`]), in time that grows with the text alone. Telling that a pattern has none
/// reads all of it, which costs a step for 2 bytes.
///
/// # Safety
///
/// `state` runs the function, and these are its arguments.
unsafe fn found(state: *mut ffi::lua_State, find: bool) -> c_int {
    // SAFETY: the caller promises it. Both strings stay on the stack while the call runs. The
    // values pushed are within the room Luau gives a C function, and `captures` makes room for
    // its own. An error raised leaves nothing of Rust's that needs dropping.
    unsafe {
        ffi::luaL_checklstring(state, 1, ptr::null_mut());
        ffi::luaL_checklstring(state, 2, ptr::null_mut());
        let (s, p) = (string_at(state, 1), string_at(state, 2));
        let init = string_place(ffi::luaL_optinteger_(state, 3, 1), s.len()).max(1);
        if init as usize > s.len() + 1 {
            ffi::lua_pushnil(state);
            return 1;
        }
        let from = init as usize - 1;
        let mut pay = stepped;
        // Telling whether the pattern has special characters reads all of it, a step for 2 bytes.
        let plain = find
            && (ffi::lua_toboolean(state, 4) != 0 || {
                if !stepped((p.len() as u64).div_ceil(2)) {
                    over(state)
                }
                patterns::special_free(p)
            });
        if plain {
            if let Some(at) = ok(state, patterns::plain(&s[from..], p, &mut pay)) {
                let start = from + at;
                ffi::lua_pushinteger_(state, (start + 1) as c_int);
                ffi::lua_pushinteger_(state, (start + p.len()) as c_int);
                return 2;
            }
        } else {
            let anchor = p.first() == Some(&b'^');
            let pattern = if anchor { &p[1..] } else { p };
            let mut matcher = Matcher::new(s, pattern, &mut pay);
            let mut at = from;
            loop {
                if let Some(end) = ok(state, matcher.at(at)) {
                    let pushed = if find {
                        ffi::lua_pushinteger_(state, (at + 1) as c_int);
                        ffi::lua_pushinteger_(state, end as c_int);
                        captures(state, s, &mut matcher, None) + 2
                    } else {
                        captures(state, s, &mut matcher, Some((at, end)))
                    };
                    ok(state, matcher.settle());
                    return pushed;
                }
                if at >= s.len() || anchor {
                    break;
                }
                at += 1;
            }
            ok(state, matcher.settle());
        }
        ffi::lua_pushnil(state);
        1
    }
}

/// Luau's `push_captures`: pushes the captures `matcher` made in `s`, or the match from `whole` if
/// it made none and there's one. Returns how many it pushed. Counts the bytes it copies as steps.
///
/// # Safety
///
/// `state` runs a C function, and `s` is the text `matcher` matched, which lives on its stack.
unsafe fn captures(
    state: *mut ffi::lua_State,
    s: &[u8],
    matcher: &mut Matcher<'_>,
    whole: Option<(usize, usize)>,
) -> c_int {
    let levels = match matcher.level == 0 && whole.is_some() {
        true => 1,
        false => matcher.level,
    };
    // SAFETY: the caller promises it. At most 32 captures, for which `luaL_checkstack` makes room
    // or fails as Luau's does.
    unsafe {
        ffi::luaL_checkstack(state, levels as c_int, c"too many captures".as_ptr());
        for at in 0..levels {
            capture(state, s, matcher, at, whole);
        }
    }
    levels as c_int
}

/// Luau's `push_onecapture`: pushes capture `at`, or the match from `whole` for the first if
/// `matcher` made none. Counts the bytes it copies as steps.
///
/// # Safety
///
/// As for [`captures`], with room on the stack for one value.
unsafe fn capture(
    state: *mut ffi::lua_State,
    s: &[u8],
    matcher: &mut Matcher<'_>,
    at: usize,
    whole: Option<(usize, usize)>,
) {
    // SAFETY: the caller promises it.
    unsafe {
        let (start, len) = if at >= matcher.level {
            match (at, whole) {
                (0, Some((start, end))) => (start, end - start),
                _ => malformed(state, matcher, "invalid capture index"),
            }
        } else {
            let capture = matcher.captures[at];
            match capture.len {
                UNFINISHED => malformed(state, matcher, "unfinished capture"),
                POSITION => {
                    ffi::lua_pushinteger_(state, capture.start as c_int + 1);
                    return;
                }
                len => (capture.start, len as usize),
            }
        };
        ok(state, matcher.count(patterns::copied(len as u64)));
        ffi::lua_pushlstring_(state, s[start..].as_ptr().cast(), len);
    }
}

/// Luau's `u_posrelat`: `pos`, a place in a string of `len` bytes, from the end if negative, and 0
/// before the start.
fn utf8_place(pos: c_int, len: usize) -> c_int {
    if pos >= 0 {
        return pos;
    }
    match usize::try_from(pos.unsigned_abs()) {
        Ok(back) if back <= len => len as c_int + pos + 1,
        _ => 0,
    }
}

/// `utf8.offset(s, n, i)` in place of Luau's: Luau's `byteoffset`, paying for each byte it steps
/// to or over at [`STEPPED`]'s rate as it goes.
unsafe extern "C-unwind" fn stepping(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `utf8.offset`, through `refusing`, with the call's arguments. The
    // string stays on the stack while the call runs. An error raised leaves nothing of Rust's that
    // needs dropping.
    unsafe {
        ffi::luaL_checklstring(state, 1, ptr::null_mut());
        let s = string_at(state, 1);
        let mut n = ffi::luaL_checkinteger_(state, 2);
        let start = if n >= 0 { 1 } else { s.len() as c_int + 1 };
        let mut at = utf8_place(ffi::luaL_optinteger_(state, 3, start), s.len());
        if !(1 <= at && at - 1 <= s.len() as c_int) {
            ffi::luaL_argerror(state, 3, c"position out of range".as_ptr());
        }
        at -= 1;
        // The text's last byte is followed by Luau's terminator, which no character continues.
        let continues = |at: c_int| s.get(at as usize).is_some_and(|&c| c & 0xc0 == 0x80);
        let mut steps = 0;
        let step = |steps: &mut u64| {
            *steps += 1;
            if *steps >= patterns::BATCH && !super::spend(STEPPED.cost(std::mem::take(steps))) {
                over(state)
            }
        };
        if n == 0 {
            while at > 0 && continues(at) {
                at -= 1;
                step(&mut steps);
            }
        } else {
            if continues(at) {
                raise(
                    state,
                    Cow::Borrowed("initial position is a continuation byte"),
                );
            }
            if n < 0 {
                while n < 0 && at > 0 {
                    at -= 1;
                    step(&mut steps);
                    while at > 0 && continues(at) {
                        at -= 1;
                        step(&mut steps);
                    }
                    n += 1;
                }
            } else {
                n -= 1;
                while n > 0 && at < s.len() as c_int {
                    at += 1;
                    step(&mut steps);
                    while continues(at) {
                        at += 1;
                        step(&mut steps);
                    }
                    n -= 1;
                }
            }
        }
        if !super::spend(STEPPED.cost(steps)) {
            over(state)
        }
        match n {
            0 => ffi::lua_pushinteger_(state, at + 1),
            _ => ffi::lua_pushnil(state),
        }
        1
    }
}

/// `table.find(t, value, init)` in place of Luau's: the first index from `init`, before the first
/// nil, whose value equals `value`, or nil.
///
/// Luau's walks without an interrupt. This one pays for each step, a value read and compared, at
/// [`ELEMENTS`]' rate.
unsafe extern "C-unwind" fn finding(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `table.find`, through `refusing`, with the call's arguments. Each
    // value read is pushed, and popped unless returned. An error raised, by an argument, by an
    // `__eq` metamethod or past the budget, leaves nothing of Rust's that needs dropping.
    unsafe {
        ffi::luaL_checktype(state, 1, ffi::LUA_TTABLE);
        ffi::luaL_checkany(state, 2);
        let init = ffi::luaL_optinteger_(state, 3, 1);
        if init < 1 {
            ffi::luaL_argerror(state, 3, c"index out of range".as_ptr());
        }
        ffi::lua_rawcheckstack(state, 1);
        let mut index = init;
        loop {
            if !super::spend(ELEMENTS.cost(2)) {
                over(state)
            }
            if ffi::lua_rawgeti_(state, 1, index) == ffi::LUA_TNIL {
                return 1;
            }
            if ffi::lua_equal(state, 2, -1) != 0 {
                ffi::lua_pop(state, 1);
                ffi::lua_pushnumber(state, f64::from(index));
                return 1;
            }
            ffi::lua_pop(state, 1);
            let Some(next) = index.checked_add(1) else {
                ffi::lua_pushnil(state);
                return 1;
            };
            index = next;
        }
    }
}

/// `string.gmatch(s, pattern)` in place of Luau's: an iterator of one C closure, as Luau's
/// ([`gmatched`]).
unsafe extern "C-unwind" fn gmatching(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `string.gmatch`, through `refusing`, with the call's arguments.
    // `lua_settop` leaves the two strings, and the closure takes them and the number pushed,
    // within the room Luau gives a C function.
    unsafe {
        ffi::luaL_checklstring(state, 1, ptr::null_mut());
        ffi::luaL_checklstring(state, 2, ptr::null_mut());
        ffi::lua_settop(state, 2);
        ffi::lua_pushinteger_(state, 0);
        ffi::lua_pushcclosurek(state, gmatched, c"gmatch".as_ptr(), 3, None);
        1
    }
}

/// A `string.gmatch` iterator: Luau's `gmatch_aux`, matching on [`patterns`] from where its last
/// match ended, and paying for each step as it goes ([`stepped`]).
///
/// Its upvalues are Luau's iterator's: the text, the pattern, and where its next match starts,
/// from 0.
unsafe extern "C-unwind" fn gmatched(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls the closure `gmatching` made, whose first two upvalues are strings and
    // third a number. The strings live while the closure does. An error raised leaves nothing of
    // Rust's that needs dropping.
    unsafe {
        let s = string_at(state, ffi::lua_upvalueindex(1));
        let p = string_at(state, ffi::lua_upvalueindex(2));
        let from = ffi::lua_tointegerx_(state, ffi::lua_upvalueindex(3), ptr::null_mut());
        let mut pay = stepped;
        let mut matcher = Matcher::new(s, p, &mut pay);
        for at in usize::try_from(from).unwrap_or(0)..=s.len() {
            let Some(end) = ok(state, matcher.at(at)) else {
                continue;
            };
            // An empty match goes on from the next byte.
            let next = if end == at { end + 1 } else { end };
            ffi::lua_pushinteger_(state, next as c_int);
            ffi::lua_replace(state, ffi::lua_upvalueindex(3));
            let pushed = captures(state, s, &mut matcher, Some((at, end)));
            ok(state, matcher.settle());
            return pushed;
        }
        ok(state, matcher.settle());
        0
    }
}

/// `string.gsub(s, pattern, replacement, n)` in place of Luau's: Luau's `str_gsub`, matching on
/// [`patterns`] and paying for each step as it goes ([`stepped`]), the bytes it copies into what it
/// makes included.
///
/// A replacement costs what it adds for each match made, not for each place the match is tried.
unsafe extern "C-unwind" fn substituting(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `string.gsub`, through `refusing`, with the call's arguments. Both
    // strings stay on the stack while the call runs. The buffer stays in this frame, and keeps its
    // storage on the stack, as Luau's `luaL_Strbuf` does. Each value pushed is added to it or
    // popped. An error raised leaves nothing of Rust's that needs dropping: the buffer's storage
    // is Luau's.
    unsafe {
        ffi::luaL_checklstring(state, 1, ptr::null_mut());
        ffi::luaL_checklstring(state, 2, ptr::null_mut());
        let (s, p) = (string_at(state, 1), string_at(state, 2));
        let kind = ffi::lua_type(state, 3);
        let most = ffi::luaL_optinteger_(state, 4, s.len() as c_int + 1);
        let anchor = p.first() == Some(&b'^');
        if !matches!(
            kind,
            ffi::LUA_TNUMBER | ffi::LUA_TSTRING | ffi::LUA_TFUNCTION | ffi::LUA_TTABLE
        ) {
            ffi::luaL_typeerror(state, 3, c"string/function/table".as_ptr());
        }
        let mut made = std::mem::zeroed::<ffi::luaL_Strbuf>();
        ffi::luaL_buffinit(state, &mut made);
        let pattern = if anchor { &p[1..] } else { p };
        let mut pay = stepped;
        let mut matcher = Matcher::new(s, pattern, &mut pay);
        let (mut at, mut n) = (0, 0);
        while n < most {
            let end = ok(state, matcher.at(at));
            if let Some(end) = end {
                n += 1;
                replaced(state, &mut made, s, &mut matcher, (at, end), kind);
            }
            match end {
                Some(end) if end > at => at = end,
                _ if at < s.len() => {
                    ok(state, matcher.count(1));
                    ffi::luaL_addchar(&mut made, s[at] as std::ffi::c_char);
                    at += 1;
                }
                _ => break,
            }
            if anchor {
                break;
            }
        }
        let rest = &s[at..];
        ok(state, matcher.count(patterns::copied(rest.len() as u64)));
        ffi::luaL_addlstring(&mut made, rest.as_ptr().cast(), rest.len());
        ok(state, matcher.settle());
        ffi::luaL_pushresult(&mut made);
        ffi::lua_pushinteger_(state, n);
        2
    }
}

/// Luau's `add_value`: adds what replaces the match `matched` of `s` to `made`, by the
/// replacement's `kind`. Counts the bytes it adds as steps.
///
/// It pays for the steps counted before it calls a replacement function or reads a replacement
/// table, whose `__index` may run a script: their interrupts then come off what's left.
///
/// # Safety
///
/// `state` runs `string.gsub`, whose replacement is argument 3, and `made` keeps its storage at the
/// top of the stack. `s` is the text `matcher` matched, which lives on the stack.
unsafe fn replaced(
    state: *mut ffi::lua_State,
    made: &mut ffi::luaL_Strbuf,
    s: &[u8],
    matcher: &mut Matcher<'_>,
    (start, end): (usize, usize),
    kind: c_int,
) {
    // SAFETY: the caller promises it. The value a function returns, or a table gives, is pushed
    // above the buffer's storage, where `luaL_addvalue` takes it.
    unsafe {
        match kind {
            ffi::LUA_TFUNCTION => ok(state, matcher.count(patterns::CALL)),
            ffi::LUA_TTABLE => ok(state, matcher.count(patterns::CALL / 4)),
            _ => {}
        }
        match kind {
            ffi::LUA_TFUNCTION => {
                ok(state, matcher.settle());
                ffi::lua_pushvalue(state, 3);
                let n = captures(state, s, matcher, Some((start, end)));
                ffi::lua_call(state, n, 1);
            }
            ffi::LUA_TTABLE => {
                ok(state, matcher.settle());
                capture(state, s, matcher, 0, Some((start, end)));
                ffi::lua_gettable(state, 3);
            }
            _ => return substituted(state, made, s, matcher, (start, end)),
        }
        if ffi::lua_toboolean(state, -1) == 0 {
            ffi::lua_pop(state, 1);
            ffi::lua_pushlstring_(state, s[start..].as_ptr().cast(), end - start);
        } else if ffi::lua_isstring(state, -1) == 0 {
            ok(state, matcher.settle());
            let kind = CStr::from_ptr(ffi::luaL_typename(state, -1)).to_string_lossy();
            let message = format!("invalid replacement value (a {kind})");
            drop(kind);
            raise(state, Cow::Owned(message));
        }
        let mut len = 0;
        ffi::lua_tolstring(state, -1, &mut len);
        ok(state, matcher.count(patterns::copied(len as u64)));
        ffi::luaL_addvalue(made);
    }
}

/// Luau's `add_s`: adds the replacement string, argument 3, to `made`, each `%0` to `%9` in it as
/// the match `matched` of `s` or a capture, and `%%` as `%`.
///
/// # Safety
///
/// As for [`replaced`], with argument 3 a string or a number.
unsafe fn substituted(
    state: *mut ffi::lua_State,
    made: &mut ffi::luaL_Strbuf,
    s: &[u8],
    matcher: &mut Matcher<'_>,
    (start, end): (usize, usize),
) {
    // SAFETY: the caller promises it. `lua_tolstring` makes a number argument its string in place,
    // as Luau's does, which stays on the stack.
    unsafe {
        let mut len = 0;
        let replacement = ffi::lua_tolstring(state, 3, &mut len);
        let replacement = std::slice::from_raw_parts(replacement.cast::<u8>(), len);
        ffi::luaL_prepbuffsize(made, len);
        ok(state, matcher.count(patterns::copied(len as u64)));
        let mut i = 0;
        while i < replacement.len() {
            let c = replacement[i];
            i += 1;
            if c != b'%' {
                ffi::luaL_addchar(made, c as std::ffi::c_char);
                continue;
            }
            // Past the end, Luau reads its terminator.
            let escaped = replacement.get(i).copied().unwrap_or(0);
            i += 1;
            ok(state, matcher.count(patterns::PLACE));
            match escaped {
                b'0' => {
                    ok(state, matcher.count(patterns::copied((end - start) as u64)));
                    ffi::luaL_addlstring(made, s[start..].as_ptr().cast(), end - start);
                }
                b'1'..=b'9' => {
                    capture(
                        state,
                        s,
                        matcher,
                        usize::from(escaped - b'1'),
                        Some((start, end)),
                    );
                    ffi::luaL_addvalue(made);
                }
                b'%' => ffi::luaL_addchar(made, b'%' as std::ffi::c_char),
                _ => malformed(state, matcher, "invalid use of '%' in replacement string"),
            }
        }
    }
}

/// The steps a piece of `string.split` counts, besides its copy's: a string made, and set in the
/// list, after the search that found its end. A budget of pieces of 2 bytes lasted 0.7 times a
/// loop's.
const PIECE: u64 = 24;

/// `string.split(s, separator)` in place of Luau's: the pieces of `s` between each separator, `,`
/// if none is given, in a new list. An empty separator splits `s` into its bytes.
///
/// Luau's compares the separator at each place of `s`, which costs the separator's length at each
/// in the worst case. This finds each plainly ([`patterns::plain`]), in time that grows with `s`
/// alone, paying for each step as it goes ([`stepped`]). Each piece counts [`PIECE`] steps, and
/// its copy's.
unsafe extern "C-unwind" fn splitting(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `string.split`, through `refusing`, with the call's arguments. Both
    // strings stay on the stack while the call runs: `luaL_optlstring`'s default is a static
    // string. The list and each piece are pushed within the room `lua_rawcheckstack` makes, and
    // each piece is set in the list. An error raised leaves nothing of Rust's that needs dropping.
    unsafe {
        ffi::luaL_checklstring(state, 1, ptr::null_mut());
        let mut len = 0;
        let separator = ffi::luaL_optlstring(state, 2, c",".as_ptr(), &mut len);
        let separator = std::slice::from_raw_parts(separator.cast::<u8>(), len);
        let s = string_at(state, 1);
        ffi::lua_rawcheckstack(state, 2);
        ffi::lua_createtable(state, 0, 0);
        let (mut pieces, mut steps) = (0, 0);
        let mut piece = |piece: &[u8]| {
            steps += PIECE + patterns::copied(piece.len() as u64);
            if steps >= patterns::BATCH && !stepped(std::mem::take(&mut steps)) {
                over(state)
            }
            ffi::lua_pushlstring_(state, piece.as_ptr().cast(), piece.len());
            pieces += 1;
            ffi::lua_rawseti_(state, -2, pieces);
        };
        if separator.is_empty() {
            for at in 0..s.len() {
                piece(&s[at..at + 1]);
            }
        } else {
            let (mut start, mut pay) = (0, stepped);
            while let Some(at) = ok(state, patterns::plain(&s[start..], separator, &mut pay)) {
                piece(&s[start..start + at]);
                start += at + separator.len();
            }
            piece(&s[start..]);
        }
        if !stepped(steps) {
            over(state)
        }
        1
    }
}

/// `utf8.codes(s)` in place of Luau's: an iterator ([`coded`]), `s` and 0.
unsafe extern "C-unwind" fn coding(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls it as `utf8.codes`, through `refusing`, with the call's arguments.
    unsafe {
        ffi::luaL_checklstring(state, 1, ptr::null_mut());
        ffi::lua_rawcheckstack(state, 3);
        ffi::lua_pushcclosurek(state, coded, c"codes".as_ptr(), 0, None);
        ffi::lua_pushvalue(state, 1);
        ffi::lua_pushinteger_(state, 0);
        3
    }
}

/// A `utf8.codes` iterator, called as `f(s, at)`: Luau's, which first pays for the continuation
/// bytes it skips past `at`, at [`SKIPPED`]'s rate.
///
/// It looks for their end no further than the budget left pays for.
unsafe extern "C-unwind" fn coded(state: *mut ffi::lua_State) -> c_int {
    // SAFETY: Luau calls the closure `coding` made, with the call's arguments. Luau's iterator
    // reads no upvalue, so it runs in this closure's frame like in its own. `utf8.codes`' iterator
    // reads its first argument as a string. An error raised leaves nothing of Rust's that needs
    // dropping.
    unsafe {
        let Some(&iterator) = CODES.get() else {
            // `check_library` learned it before making `utf8.codes`.
            process::abort()
        };
        if let Some(s) = text(state, 1) {
            // Luau's iterator steps past the byte at `at`, and the continuation bytes after it. A
            // place given as a string pays for its conversion here, and again in Luau's iterator.
            let at = integer(state, 2, 0).saturating_sub(1);
            let rest = usize::try_from(at)
                .ok()
                .filter(|&at| at < s.len())
                .map_or(&[][..], |at| &s[at + 1..]);
            let most = super::left()
                .saturating_mul(SKIPPED.units)
                .saturating_add(1);
            let looked = &rest[..rest.len().min(usize::try_from(most).unwrap_or(usize::MAX))];
            let skipped = looked.iter().take_while(|&&c| c & 0xc0 == 0x80).count();
            if !super::spend(SKIPPED.cost(skipped as u64)) {
                over(state)
            }
        }
        iterator(state)
    }
}

/// The first argument of `at` and `rest` ([`Reads::Args`]) that wouldn't cast alike everywhere,
/// and why.
///
/// # Safety
///
/// `state` runs a C function, and these are its arguments.
unsafe fn args(
    state: *mut ffi::lua_State,
    at: &[(c_int, Cast)],
    rest: Option<(c_int, Cast)>,
    least: c_int,
) -> Option<(c_int, String)> {
    // SAFETY: the caller promises it.
    unsafe {
        let top = ffi::lua_gettop(state);
        if top < least {
            return None;
        }
        let rest = rest
            .into_iter()
            .flat_map(|(from, cast)| (from..=top).map(move |arg| (arg, cast)));
        for (arg, cast) in at.iter().copied().chain(rest) {
            if let Some(n) = number(state, arg, cast)
                && !cast.defined(n)
            {
                return Some((
                    arg,
                    format!("{n} has no integer that every platform casts it to"),
                ));
            }
        }
        None
    }
}

/// Argument `arg` as the number a library reads it as under `cast`, if it is one.
///
/// A string pays for its bytes at [`NUMERALS`]' rate before it's converted, failing past the budget
/// as an interrupt does, though the check then refuses it.
///
/// # Safety
///
/// `state` runs a C function, as [`over`] says.
unsafe fn number(state: *mut ffi::lua_State, arg: c_int, cast: Cast) -> Option<f64> {
    // SAFETY: the caller promises it. `arg` is one of the function's arguments, and
    // `lua_tonumberx` converts nothing on the stack.
    unsafe {
        if arg > ffi::lua_gettop(state)
            || (matches!(cast, Cast::LongNumber) && ffi::lua_type(state, arg) != ffi::LUA_TNUMBER)
        {
            return None;
        }
        numerals(state, arg);
        let mut is = 0;
        let n = ffi::lua_tonumberx(state, arg, &mut is);
        (is != 0).then_some(n)
    }
}

/// Pays for converting the string at `arg` to a number, by its bytes, at [`NUMERALS`]' rate, if
/// it's a string. Fails past the budget as an interrupt does.
///
/// It rounds down, as ggcharge.h does, so a short string such as `select`'s `"#"` rides on its
/// call's interrupt.
///
/// # Safety
///
/// `state` runs a C function, as [`over`] says.
unsafe fn numerals(state: *mut ffi::lua_State, arg: c_int) {
    // SAFETY: the caller promises it. `lua_objlen` reads a string's length without converting it.
    unsafe {
        if ffi::lua_type(state, arg) == ffi::LUA_TSTRING {
            let digits = units(i64::from(ffi::lua_objlen_(state, arg)));
            let cost = digits.saturating_mul(NUMERALS.interrupts) / NUMERALS.units;
            if !super::spend(cost) {
                over(state)
            }
        }
    }
}

/// The first `string.format` argument that would be written differently on another platform, and
/// why:
///
/// - an integer conversion's argument that doesn't cast alike everywhere. `%c` casts to `int`.
///   `%d` and `%i` cast to `long long`. `%o`, `%u`, `%x` and `%X` cast to `long long` if
///   negative, else to `unsigned long long`;
/// - a float conversion's (`%e`, `%E`, `%f`, `%g`, `%G`) argument that isn't finite, because C
///   libraries each write it their own way.
///
/// The format string is read like Luau's `str_format` reads it, skipping flags, width and
/// precision. A `%*` argument is first replaced by what the scripts' `tostring` writes
/// ([`named`]), because Luau's would write an address.
///
/// # Safety
///
/// `state` runs a C function.
unsafe fn formatted(state: *mut ffi::lua_State) -> Option<(c_int, String)> {
    // SAFETY: the caller promises it. The format string's bytes live while it's on the stack, and
    // `lua_tolstring` converts nothing of a string.
    unsafe {
        if ffi::lua_type(state, 1) != ffi::LUA_TSTRING {
            return None;
        }
        let mut len = 0;
        let format = ffi::lua_tolstring(state, 1, &mut len);
        let format = std::slice::from_raw_parts(format.cast::<u8>(), len);
        let mut arg = 1;
        let mut i = 0;
        while i < format.len() {
            if format[i] != b'%' {
                i += 1;
                continue;
            }
            i += 1;
            match format.get(i) {
                Some(b'%') => {
                    i += 1;
                    continue;
                }
                Some(b'*') => {
                    i += 1;
                    arg += 1;
                    named(state, arg);
                    continue;
                }
                _ => {}
            }
            arg += 1;
            while format.get(i).is_some_and(|c| b"-+ #0".contains(c)) {
                i += 1;
            }
            let digits = |i: &mut usize| {
                for _ in 0..2 {
                    if format.get(*i).is_some_and(u8::is_ascii_digit) {
                        *i += 1;
                    }
                }
            };
            digits(&mut i);
            if format.get(i) == Some(&b'.') {
                i += 1;
                digits(&mut i);
            }
            let &conversion = format.get(i)?;
            i += 1;
            // Only these read a number, converting a string, which `number` pays for first.
            if !b"cdiouxXeEfgG".contains(&conversion) {
                continue;
            }
            let Some(n) = number(state, arg, Cast::Long) else {
                continue;
            };
            let defined = match conversion {
                b'c' => Cast::Int.defined(n),
                b'd' | b'i' => Cast::Long.defined(n),
                b'o' | b'u' | b'x' | b'X' => {
                    Cast::Long.defined(n) || (0.0..18_446_744_073_709_551_616.0).contains(&n)
                }
                b'e' | b'E' | b'f' | b'g' | b'G' => {
                    if !n.is_finite() {
                        let what = format!("{n} isn't finite, which C libraries write otherwise");
                        return Some((arg, what));
                    }
                    true
                }
                _ => true,
            };
            if !defined {
                return Some((
                    arg,
                    format!("{n} has no integer that every platform casts it to"),
                ));
            }
        }
        None
    }
}

/// Replaces argument `arg` with what the scripts' `tostring` writes, if it's opaque.
///
/// Opaque is a table or userdata without `__tostring`, a function, a thread or a buffer. The
/// scripts' `tostring` writes userdata's metatable's `__type` if a string, else the type's name.
/// Luau's own `tostring`, which `%*` calls, writes the address. [`super`]'s `written` says why
/// that's replaced.
///
/// # Safety
///
/// `state` runs a C function.
unsafe fn named(state: *mut ffi::lua_State, arg: c_int) {
    // SAFETY: the caller promises it. `arg` is checked to be one of the function's arguments.
    // `lua_rawcheckstack` makes room for the metafield `luaL_getmetafield` pushes. The metafield
    // is popped, or, if a `__type` string, takes the argument's place. A type name, a static
    // string, takes the argument's place the same way.
    unsafe {
        if arg > ffi::lua_gettop(state) {
            return;
        }
        ffi::lua_rawcheckstack(state, 1);
        let ty = ffi::lua_type(state, arg);
        let has = |field: &CStr| {
            let found = ffi::luaL_getmetafield(state, arg, field.as_ptr());
            if found != ffi::LUA_TNIL {
                ffi::lua_pop(state, 1);
            }
            found != ffi::LUA_TNIL
        };
        let opaque = match ty {
            ffi::LUA_TTABLE | ffi::LUA_TUSERDATA => !has(c"__tostring"),
            ffi::LUA_TFUNCTION | ffi::LUA_TTHREAD | ffi::LUA_TBUFFER => true,
            _ => false,
        };
        if !opaque {
            return;
        }
        if ty == ffi::LUA_TUSERDATA
            && ffi::luaL_getmetafield(state, arg, c"__type".as_ptr()) != ffi::LUA_TNIL
        {
            if ffi::lua_type(state, -1) == ffi::LUA_TSTRING {
                ffi::lua_replace(state, arg);
                return;
            }
            ffi::lua_pop(state, 1);
        }
        ffi::lua_pushstring(state, ffi::lua_typename(state, ty));
        ffi::lua_replace(state, arg);
    }
}

// The engine's patch of Luau's C++, in crates/gg-engine/vendor/luau0-src, which its README lists.
// gg-engine's build script refuses a Luau without it, which would leave these unlinked.
unsafe extern "C-unwind" {
    /// Sets what Luau's work inside an operation is charged to: [`charge`].
    fn lua_setcharge(
        state: *mut ffi::lua_State,
        charge: Option<unsafe extern "C-unwind" fn(*mut ffi::lua_State, c_int)>,
    );
    /// The slots of the table at `index`, its array part's and its hash part's, in constant time.
    /// It raises no error.
    fn lua_tableroom(state: *mut ffi::lua_State, index: c_int) -> c_int;
}

/// Every power Luau computes: `^` and `^=` as the VM runs them, and a power its compiler folds.
///
/// The engine's patch of Luau calls it in place of the C library's `pow`, whose last bits are the
/// platform's (the vendored Luau's ggpow.h). It's the scripts' `math.pow` too, so a power has the
/// same bits however a script writes it.
///
/// It's a symbol Luau's C++ links to, not a hook the engine sets. So every VM and every compile has
/// it, whatever ran before, and an executable without it doesn't link.
// SAFETY: only the vendored Luau declares the symbol, with this signature, and nothing else defines
// it.
#[unsafe(no_mangle)]
pub(super) extern "C" fn gg_luau_pow(x: f64, y: f64) -> f64 {
    libm::pow(x, y)
}

/// Installs the hooks in `lua`'s VM.
pub(super) fn install(lua: &Lua) -> mlua::Result<()> {
    // SAFETY: `exec_raw` runs the closure on a state of `lua`'s VM. Every state of the VM shares
    // its callbacks and its charge. mlua sets only the interrupt, through `Lua::set_interrupt`, and
    // the engine never calls that.
    unsafe {
        lua.exec_raw::<()>((), |state| {
            let callbacks = ffi::lua_callbacks(state);
            (*callbacks).interrupt = Some(interrupt);
            #[cfg(feature = "dev")]
            {
                (*callbacks).debugbreak = Some(debugbreak);
                (*callbacks).debugstep = Some(debugstep);
                (*callbacks).preresume = Some(preresume);
                (*callbacks).postresume = Some(postresume);
            }
            lua_setcharge(state, Some(charge));
        })
    }
}

/// Luau's interrupt, at each call, return and loop turn.
///
/// It counts against the budget of the call into a script it comes in, and fails the call past the
/// budget, or a mod's past its deadline. It stops there if a pause is asked
/// ([`super::interrupted`]). A safepoint passes -1, or -1 - n where it pays for n interrupts more:
/// a callee's code, a loop's body, or values given as `...` (the vendored Luau's ggcharge.h). The
/// GC's interrupts, during collection, count for nothing.
unsafe extern "C-unwind" fn interrupt(state: *mut ffi::lua_State, gc: c_int) {
    if gc >= 0 {
        return;
    }
    match guarded(|| super::interrupted(gc.unsigned_abs())) {
        Interrupt::Go => {}
        #[cfg(feature = "dev")]
        // SAFETY: Luau calls the interrupt with the state that runs, between its instructions.
        Interrupt::Pause => unsafe { stop(state, StopReason::Pause) },
        // SAFETY: as above. Nothing of Rust's that needs dropping is left in this frame.
        Interrupt::Over => unsafe { over(state) },
    }
}

/// Luau's charge, for its own work inside an operation, such as `next`'s walk of empty slots, a
/// comparison of long strings or a caught error's throw, by the interrupts it costs (the vendored
/// Luau's ggcharge.h).
///
/// It takes them from the running call's budget, failing the call past it as the interrupt does.
/// Negative `interrupts` are owed, for work that an API function an embedder calls may reach, such
/// as a rehash or an `__index` chain: it takes them, all the budget holds if less, and raises no
/// error ([`super::take`]). 0 settles what was owed, as the VM's read or write of a table that owed
/// is done: it fails the call if the budget is spent, as the next safepoint's interrupt would. It
/// never stops for a pause: Luau calls it in the middle of an operation, where only an error may
/// leave. Outside any call into a script it takes nothing, as [`super::spend`] says.
unsafe extern "C-unwind" fn charge(state: *mut ffi::lua_State, interrupts: c_int) {
    if interrupts < 0 {
        guarded(|| super::take(u64::from(interrupts.unsigned_abs())));
        return;
    }
    if interrupts == 0 {
        if guarded(super::spent) {
            // SAFETY: as below. Luau settles with the running function's savedpc set.
            unsafe { over(state) }
        }
        return;
    }
    if !guarded(|| super::spend(u64::from(interrupts.unsigned_abs()))) {
        // SAFETY: Luau calls the charge with the state that runs, its function's savedpc set, where
        // it may raise an error. Nothing of Rust's that needs dropping is left in this frame.
        unsafe { over(state) }
    }
}

/// Luau's hook at a breakpoint's line: stops there.
#[cfg(feature = "dev")]
unsafe extern "C-unwind" fn debugbreak(state: *mut ffi::lua_State, _: *mut ffi::lua_Debug) {
    // SAFETY: Luau calls the hook with the state that runs, at the breakpoint's instruction.
    unsafe { stop(state, StopReason::Breakpoint) }
}

/// Luau's hook before each instruction while the state steps. Stops where the step ends
/// ([`super::stepped`]).
#[cfg(feature = "dev")]
unsafe extern "C-unwind" fn debugstep(state: *mut ffi::lua_State, ar: *mut ffi::lua_Debug) {
    // SAFETY: Luau calls the hook before an instruction, with the state that runs and with `ar`
    // holding its line.
    unsafe {
        let line = (*ar).currentline;
        let depth = ffi::lua_stackdepth(state);
        if let Some(why) = guarded(|| super::stepped(line, depth)) {
            stop(state, why);
        }
    }
}

/// Luau's hook before `lua_resume` enters a coroutine: counts the resume and sets the coroutine's
/// `singlestep` to whether the debugger is armed.
#[cfg(feature = "dev")]
unsafe extern "C-unwind" fn preresume(state: *mut ffi::lua_State) {
    let armed = guarded(|| super::resumed(true));
    // SAFETY: Luau calls `preresume` with the coroutine about to run, before `luau_execute` reads
    // `state->singlestep`.
    unsafe {
        ffi::lua_singlestep(state, c_int::from(armed));
    }
}

/// Luau's hook after `lua_resume` leaves a coroutine (yield, return or error).
#[cfg(feature = "dev")]
unsafe extern "C-unwind" fn postresume(_: *mut ffi::lua_State) {
    let _ = guarded(|| super::resumed(false));
}

/// Stops the script `state` runs here, for `why` ([`super::stopped`]).
///
/// # Safety
///
/// `state` runs, stopped between two instructions in a hook.
#[cfg(feature = "dev")]
unsafe fn stop(state: *mut ffi::lua_State, why: StopReason) {
    // SAFETY: as the caller promises. Both the active thread and the main thread take the new
    // stepping state before execution goes on.
    unsafe {
        let depth = ffi::lua_stackdepth(state);
        let frames = frames(state);
        let armed = guarded(|| super::stopped(why, depth, frames));
        ffi::lua_singlestep(state, c_int::from(armed));
        ffi::lua_singlestep(ffi::lua_mainthread(state), c_int::from(armed));
    }
}

/// The script and line the innermost Lua function running is at, the way a stop or an error names
/// them. A library function, which has neither, is passed over for the script that called it.
///
/// # Safety
///
/// `state` runs, stopped between two instructions in a hook, or in a C function Luau called.
unsafe fn position(state: *mut ffi::lua_State) -> (String, u32) {
    // SAFETY: the caller promises it. `ar` is Luau's to fill. Its strings live as long as the
    // function at its level.
    unsafe {
        for level in 0.. {
            let mut ar = std::mem::zeroed::<ffi::lua_Debug>();
            if ffi::lua_getinfo(state, level, c"sl".as_ptr(), &mut ar) == 0 {
                break;
            }
            if CStr::from_ptr(ar.what) == c"C" {
                continue;
            }
            let script = CStr::from_ptr(ar.short_src).to_string_lossy().into_owned();
            return (script, u32::try_from(ar.currentline).unwrap_or(0));
        }
        (String::new(), 0)
    }
}

/// A function of the stack where a script stopped ([`frames`]).
#[cfg(feature = "dev")]
pub(super) struct Frame {
    pub(super) function: String,
    pub(super) script: String,
    pub(super) line: u32,
    pub(super) locals: Vec<(String, Seen)>,
    pub(super) upvalues: Vec<(String, Seen)>,
}

/// A value a stop reads without calling into Luau, so without metamethods.
#[cfg(feature = "dev")]
pub(super) enum Seen {
    Nil,
    Bool(bool),
    Number(f64),
    Vector([f32; 4]),
    /// At most [`gg_api::MOST_SHOWN`] bytes of it.
    String(String),
    /// Light userdata's bits: an entity's, a field handle's or `gg.entity`'s.
    Handle(u64),
    /// Any other kind, by its name.
    Other(&'static str),
}

/// The stack of the script `state` runs, from the running function to the call into the script.
/// It holds only Luau functions, with their locals and upvalues.
///
/// # Safety
///
/// `state` runs, stopped between two instructions in a hook.
#[cfg(feature = "dev")]
unsafe fn frames(state: *mut ffi::lua_State) -> Vec<Frame> {
    let mut frames = Vec::new();
    // SAFETY: the caller promises it. Each value read is pushed, read and popped. A function whose
    // upvalues are read is popped after them. `ar`'s strings live as long as their function, which
    // is on the stack.
    unsafe {
        // At most the function and a value.
        ffi::lua_rawcheckstack(state, 2);
        for level in 0.. {
            let mut ar = mem::zeroed::<ffi::lua_Debug>();
            if ffi::lua_getinfo(state, level, c"sln".as_ptr(), &mut ar) == 0 {
                break;
            }
            let what = CStr::from_ptr(ar.what);
            if what == c"C" {
                continue;
            }
            let function = if !ar.name.is_null() {
                CStr::from_ptr(ar.name).to_string_lossy().into_owned()
            } else if what == c"main" {
                "(chunk)".to_owned()
            } else {
                "(anonymous)".to_owned()
            };
            let script = CStr::from_ptr(ar.short_src).to_string_lossy().into_owned();
            let line = u32::try_from(ar.currentline).unwrap_or(0);
            let mut locals = Vec::new();
            for n in 1.. {
                let name = ffi::lua_getlocal(state, level, n);
                if name.is_null() {
                    break;
                }
                locals.push((
                    CStr::from_ptr(name).to_string_lossy().into_owned(),
                    seen(state),
                ));
                ffi::lua_pop(state, 1);
            }
            let mut upvalues = Vec::new();
            if ffi::lua_getinfo(state, level, c"f".as_ptr(), &mut ar) != 0 {
                for n in 1.. {
                    let name = ffi::lua_getupvalue(state, -1, n);
                    if name.is_null() {
                        break;
                    }
                    let name = CStr::from_ptr(name).to_string_lossy().into_owned();
                    upvalues.push((name, seen(state)));
                    ffi::lua_pop(state, 1);
                }
                ffi::lua_pop(state, 1);
            }
            frames.push(Frame {
                function,
                script,
                line,
                locals,
                upvalues,
            });
        }
    }
    frames
}

/// The value at the top of the stack, read without calling into Luau.
///
/// # Safety
///
/// `state`'s stack holds a value.
#[cfg(feature = "dev")]
unsafe fn seen(state: *mut ffi::lua_State) -> Seen {
    // SAFETY: the caller promises it. Each read is of the type `lua_type` gives and converts
    // nothing. The string's bytes live while it's on the stack.
    unsafe {
        match ffi::lua_type(state, -1) {
            ffi::LUA_TNIL => Seen::Nil,
            ffi::LUA_TBOOLEAN => Seen::Bool(ffi::lua_toboolean(state, -1) != 0),
            ffi::LUA_TNUMBER => Seen::Number(ffi::lua_tonumber(state, -1)),
            ffi::LUA_TINTEGER => {
                let n = ffi::lua_tointeger64(state, -1, std::ptr::null_mut());
                Seen::Number(n as f64)
            }
            ffi::LUA_TVECTOR => {
                let v = ffi::lua_tovector(state, -1);
                Seen::Vector([*v, *v.add(1), *v.add(2), *v.add(3)])
            }
            ffi::LUA_TSTRING => {
                let mut len = 0;
                let bytes = ffi::lua_tolstring(state, -1, &mut len);
                let bytes = std::slice::from_raw_parts(bytes.cast::<u8>(), len);
                let shown = &bytes[..len.min(gg_api::MOST_SHOWN)];
                Seen::String(String::from_utf8_lossy(shown).into_owned())
            }
            ffi::LUA_TLIGHTUSERDATA => {
                Seen::Handle(ffi::lua_tolightuserdata(state, -1).addr() as u64)
            }
            ffi::LUA_TTABLE => Seen::Other("table"),
            ffi::LUA_TFUNCTION => Seen::Other("function"),
            ffi::LUA_TUSERDATA => Seen::Other("userdata"),
            ffi::LUA_TTHREAD => Seen::Other("thread"),
            ffi::LUA_TBUFFER => Seen::Other("buffer"),
            _ => Seen::Other("value"),
        }
    }
}

/// Sets, or clears if not `on`, a breakpoint at `line` of a script's `chunk`.
///
/// If `line` has no code, the breakpoint goes at the next line with code, in the chunk or its
/// functions. Returns the line it's at, or `None` if there's none.
#[cfg(feature = "dev")]
pub(super) fn breakpoint(lua: &Lua, chunk: &Function, line: u32, on: bool) -> Option<u32> {
    let line = c_int::try_from(line).ok()?;
    let mut placed = -1;
    // SAFETY: `exec_raw` runs the closure with `chunk`, a function Luau compiled, alone on the
    // stack, where `lua_breakpoint` reads it. Luau allows this inside a hook.
    let ran = unsafe {
        lua.exec_raw::<()>(chunk, |state| {
            placed = ffi::lua_breakpoint(state, 1, line, c_int::from(on));
        })
    };
    ran.ok()?;
    u32::try_from(placed).ok()
}

/// The values `function`'s upvalues hold, in order.
///
/// Of a C function's upvalues, only coroutines and buffers are kept; `coroutine.wrap` holds its
/// coroutine. mlua's functions hold values of mlua's own.
pub(super) fn upvalues(lua: &Lua, function: &Function) -> mlua::Result<Variadic<Value>> {
    // SAFETY: `exec_raw` runs the closure with `function` alone on the stack. It returns what the
    // stack holds after the function is removed: each upvalue `lua_getupvalue` pushed and kept.
    unsafe {
        lua.exec_raw(function, |state| {
            let c = ffi::lua_iscfunction(state, 1) != 0;
            for n in 1.. {
                ffi::lua_rawcheckstack(state, 1);
                if ffi::lua_getupvalue(state, 1, n).is_null() {
                    break;
                }
                let kind = ffi::lua_type(state, -1);
                if c && kind != ffi::LUA_TTHREAD && kind != ffi::LUA_TBUFFER {
                    ffi::lua_pop(state, 1);
                }
            }
            ffi::lua_remove(state, 1);
        })
    }
}

/// Where a function's code is.
#[derive(Debug, PartialEq)]
pub(super) enum Code {
    /// A Lua function: the path of the chunk it's of, and its function's index in the chunk's
    /// bytecode.
    Lua { chunk: String, at: usize },
    /// A C function, by its address.
    C(usize),
}

/// Where `function`'s code is, read without calling into Luau.
///
/// A chunk's path is its name as loaded, without the `=` that marks it as a name.
pub(super) fn code(lua: &Lua, function: &Function) -> mlua::Result<Code> {
    let mut code = None;
    // SAFETY: `exec_raw` runs the closure with `function` alone on the stack, where
    // `lua_tocfunction` and `lua_getinfo` read it. The source `lua_getinfo` points to is the
    // function's, which the stack holds while it's copied.
    unsafe {
        lua.exec_raw::<()>(function, |state| {
            if let Some(c) = ffi::lua_tocfunction(state, 1) {
                code = Some(Code::C(c as usize));
                return;
            }
            let mut ar = std::mem::zeroed::<ffi::lua_Debug>();
            if ffi::lua_getinfo(state, -1, c"sp".as_ptr(), &mut ar) == 0 || ar.source.is_null() {
                return;
            }
            let source = CStr::from_ptr(ar.source).to_string_lossy();
            code = usize::try_from(ar.bytecodeid).ok().map(|at| Code::Lua {
                chunk: source.strip_prefix('=').unwrap_or(&source).to_owned(),
                at,
            });
        })?;
    }
    code.ok_or_else(|| mlua::Error::runtime("Luau doesn't say where a function's code is"))
}

/// Sets whether `lua`'s state and the VM's main thread enter calls stepping.
///
/// Stepping calls [`debugstep`] before each instruction. Luau steps only in a call it entered
/// stepping.
#[cfg(feature = "dev")]
pub(super) fn singlestep(lua: &Lua, on: bool) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "it succeeds even at Luau's memory limit, so it fails only for a stack that can't \
                  grow; then the script's call it readies fails too, and warns"
    )]
    // SAFETY: `exec_raw` runs the closure on `lua`'s state, from which `lua_mainthread` finds the
    // main thread. Both are set so a coroutine state is armed or disarmed alongside the main
    // thread.
    let _ = unsafe {
        lua.exec_raw::<()>((), |state| {
            ffi::lua_singlestep(state, c_int::from(on));
            ffi::lua_singlestep(ffi::lua_mainthread(state), c_int::from(on));
        })
    };
}

/// Runs `f`, the engine's side of a hook, and aborts the process if `f` panics.
///
/// A panic is a broken invariant, and its message is printed. A panic would unwind into Luau's
/// C++, which doesn't expect one.
fn guarded<R>(f: impl FnOnce() -> R) -> R {
    panic::catch_unwind(panic::AssertUnwindSafe(f)).unwrap_or_else(|_| process::abort())
}
