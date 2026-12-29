//! Luau's hooks, reached only through mlua's raw API.
//!
//! - The interrupt holds each call into a script to its budget, and a mod's calls in a tick to
//!   their deadline. In development builds, it also stops the call on a pause. The engine's patch
//!   of Luau, in `vendor/luau0-src`, passes it the cost of work at a safepoint, and charges work
//!   inside an operation to [`charge`](raw::charge).
//! - In development builds: breakpoints, steps and the stack a stop reads.
//! - The power `^` computes ([`gg_luau_pow`]), a symbol the patched Luau links to.
//!
//! [`super`] decides what to do at each.
//!
//! This module also reads function upvalues, and where a function's code is, for [`super`]'s
//! check of what a chunk keeps. It checks the integers Luau's libraries read, and charges their
//! work to the call's budget ([`CHECKED`](raw::CHECKED)). The engine's own functions pay for their arguments too
//! ([`CALLS`]), and for what they read of the world, at the rates here. They raise their errors as
//! Luau strings ([`function`]).

use std::cell::RefCell;
use std::ffi::c_int;
use std::{panic, process};

#[cfg(doc)]
use super::patterns;

// Only this module may use unsafe code. It holds Luau's interrupt, charge and debugger hooks, and
// the checked library wrappers, which mlua reaches only through its raw API.
#[allow(unsafe_code)]
mod raw;

#[cfg(feature = "dev")]
pub(super) use raw::{breakpoint, singlestep};
pub(super) use raw::{
    charge_call, charge_calls, check_library, check_raising, code, function, gg_luau_pow, install,
    not_builtins, roomed, upvalues,
};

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

/// What of its arguments a [`Checked`](raw::Checked) function reads as integers.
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
    /// What `string.format`'s format string says ([`formatted`](raw::formatted)).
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
/// the integer checks read ([`number`](raw::number)), one a function's cost reads ([`integer`](raw::integer)), and the place a
/// `utf8.codes` iterator is given ([`coded`](raw::coded)). Each pays, though the check refuses it, and the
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
/// comparator or of a list of no strings ([`sorting`](raw::sorting)). A budget lasted 1.1 to 1.2 times a loop's
/// for random numbers.
const COMPARED: Rate = Rate {
    units: 1,
    interrupts: 2,
};

/// Comparisons the engine's sort of strings makes, each paid for as it's made ([`listed`](raw::listed)). A
/// budget of short strings in random order lasted 0.65 to 0.8 times a loop's, of strings in order
/// 0.65, and of strings alike 0.4. Of strings of up to 4 KiB that differ early, whose comparisons
/// miss the cache, it lasted 1.4 to 1.8.
const SORTED: Rate = Rate {
    units: 1,
    interrupts: 4,
};

/// Comparisons the engine's comparison makes for Luau's `table.sort` of a list that mixes strings
/// with other values ([`ordering`](raw::ordering)): a call of a C function from Luau's sort, 25 ns. A budget of
/// short strings' comparisons, made before such a list fails, lasted 0.9 times a loop's, and of
/// strings alike 0.7.
const ORDERED: Rate = Rate {
    units: 1,
    interrupts: 14,
};

/// Bytes of strings `table.sort` compares without a comparator, those two strings share at their
/// start and the first that differs ([`listed`](raw::listed), [`ordering`](raw::ordering)). A budget of 4 KiB strings sharing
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
/// walks: [`walked`](raw::walked)'s tables for each of [`WALKS`], a save's tables, and `gg.post_job`'s and
/// `gg.post_haul`'s options ([`roomed`]). The data stage's read counts it in values ([`super::data`]). A budget of `gg.send`
/// of an empty table lasted 0.8 to 0.9 times a loop's, and of `gg.save` of one, which walks it
/// once, 1.2 to 1.8.
const ROOM: Rate = Rate {
    units: 16,
    interrupts: 1,
};

/// The most times a call walks a table [`walked`](raw::walked) paid for: `gg.send` walks its event there, as it
/// counts its bytes, and as it copies it (events.rs).
const WALKS: u64 = 3;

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
/// ([`charging`](raw::charging)). A budget of `math.sin` of 64 KiB of digits lasted 0.6 times a loop's.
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

/// The interrupts `math.pow` pays for libm's `pow`, beside the call's own interrupt. A budget of
/// `math.pow(x, y)` lasted 1.0 to 1.2 times a loop's.
pub(super) const POW: u64 = 16;

/// Base interrupts for building a `TerrainGen` maker ([`terrain_maker`]). Together with
/// [`MAKER_ENTRIES`], a budget of seed-churned makers without sites lasted 0.5 to 0.65 times a
/// loop's.
const MAKER_BASE: u64 = 256;

/// Linear entries of a `TerrainGen` processed while building a maker ([`terrain_maker`]).
const MAKER_ENTRIES: Rate = Rate {
    units: 1,
    interrupts: 8,
};

/// Pattern pairs compared while learning a `TerrainGen` site's WFC model ([`terrain_maker`]). A
/// budget of dense 16x16 WFC examples (~1,568 patterns) lasted about 0.7 times a loop's.
const SITE_PAIRS: Rate = Rate {
    units: 4,
    interrupts: 1,
};

/// Tiles a `TileGen` generates for a `TileMap` on the next tick's fill ([`tile_gen_fill`]). A
/// budget of 128x128 fills lasted about 0.5 times a loop's.
const TILE_GEN_FILL: Rate = Rate {
    units: 1,
    interrupts: 12,
};

/// Tiles a `TerrainGen` generates for a `TileMap` on the next tick's fill ([`terrain_gen_fill`]).
/// A budget of 32x32 fills lasted 0.35 to 0.6 times a loop's.
const TERRAIN_GEN_FILL: Rate = Rate {
    units: 1,
    interrupts: 128,
};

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
    ("cast_ray_2d", Pays::Nothing),
    ("cast_circle_2d", Pays::Nothing),
    ("cast_box_2d", Pays::Nothing),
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
    ("teleport", Pays::Nothing),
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
/// place, before mlua reads it ([`charging`](raw::charging)). So mlua converts nothing. A string that isn't a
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
    ("cast_ray_2d", &[3]),
    ("cast_circle_2d", &[1, 4]),
    ("cast_box_2d", &[5]),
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

/// The interrupts a 2D cast pays for the `tiles` of tile worlds it read on its way, at [`TILE`]'s
/// rate.
pub(super) fn cast_over(tiles: u64) -> u64 {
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
/// and every tile world's for `gg.carve` and the 2D casts.
pub(super) fn digested(words: u64) -> u64 {
    DIGESTED.cost(words)
}

/// The interrupts building a `TerrainGen` maker costs for `entries` and `site_pairs`.
pub(super) fn terrain_maker(entries: u64, site_pairs: u64) -> u64 {
    MAKER_BASE
        .saturating_add(MAKER_ENTRIES.cost(entries))
        .saturating_add(SITE_PAIRS.cost(site_pairs))
}

/// The interrupts a `TileGen` field write pays for regenerating `tiles` of its `TileMap`.
pub(super) fn tile_gen_fill(tiles: u64) -> u64 {
    TILE_GEN_FILL.cost(tiles)
}

/// The interrupts a `TerrainGen` field write pays for regenerating `tiles` of its `TileMap`.
pub(super) fn terrain_gen_fill(tiles: u64) -> u64 {
    TERRAIN_GEN_FILL.cost(tiles)
}

/// The interrupts a generator's field write pays for `bytes` of the tiles its `TileMap` holds, at
/// [`TEXT`]'s rate: the fill reads them to tell whether some were drawn.
pub(super) fn tiles_read(bytes: u64) -> u64 {
    TEXT.cost(bytes)
}

/// The interrupts a call pays for `fields` it compares, at [`FIELD`]'s rate, and `bytes` of names
/// it copies or compares, at [`TEXT`]'s: `gg.tween`'s tweens, `gg.need`'s needs and a `removed`
/// hook's fields.
pub(super) fn made_fields(fields: u64, bytes: u64) -> u64 {
    FIELD.cost(fields).saturating_add(TEXT.cost(bytes))
}

thread_local! {
    /// What the engine's function that just ran failed with, which [`raising`](raw::raising) raises once mlua's
    /// function returns ([`function`]).
    static FAILED: RefCell<Option<mlua::Error>> = const { RefCell::new(None) };
    /// The text [`raising`](raw::raising) raises, held here while Luau copies it. So a copy that fails for want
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

/// What `result` holds, or `None` with its error kept for [`raising`](raw::raising).
fn stashed<T>(result: mlua::Result<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            FAILED.with_borrow_mut(|failed| *failed = Some(error));
            None
        }
    }
}

/// The most bytes of a string `print` reads: a printed line's, and one to tell it's cut.
const PRINTED_BYTES: u64 = super::api::PRINTED as u64 + 1;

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

/// What [`listed`](raw::listed) found the values of a list to be, and did.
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

/// The most strings [`TEXTS`](raw::TEXTS) keeps room for between sorts: 1.5 MiB, and half as much to merge.
///
/// So a script that sorts a list of up to so many each tick allocates only for its first sort, as
/// a frame mustn't. A game's sort of more strings allocates each time. A mod's runs past its
/// budget, in any order: the merge sort isn't adaptive, and each merge compares at least as often
/// as its shorter half has strings, (n/2)·log2 n times in all for strings in order. With their
/// reads and writes back, a mod sorts at most about 31,000 strings.
const KEPT_TEXTS: usize = 1 << 16;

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

/// Pays for `steps` of a match or a plain find, at [`STEPPED`]'s rate: false past the budget.
fn stepped(steps: u64) -> bool {
    super::spend(STEPPED.cost(steps))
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

/// The steps a piece of `string.split` counts, besides its copy's: a string made, and set in the
/// list, after the search that found its end. A budget of pieces of 2 bytes lasted 0.7 times a
/// loop's.
const PIECE: u64 = 24;

/// A function of the stack where a script stopped ([`frames`](raw::frames)).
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

/// Where a function's code is.
#[derive(Debug, PartialEq)]
pub(super) enum Code {
    /// A Lua function: the path of the chunk it's of, and its function's index in the chunk's
    /// bytecode.
    Lua { chunk: String, at: usize },
    /// A C function, by its address.
    C(usize),
}

/// Runs `f`, the engine's side of a hook, and aborts the process if `f` panics.
///
/// A panic is a broken invariant, and its message is printed. A panic would unwind into Luau's
/// C++, which doesn't expect one.
fn guarded<R>(f: impl FnOnce() -> R) -> R {
    panic::catch_unwind(panic::AssertUnwindSafe(f)).unwrap_or_else(|_| process::abort())
}
