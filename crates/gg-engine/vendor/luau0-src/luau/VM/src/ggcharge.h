// GG: GGEngine's charges for Luau's own work, against the budget of interrupts the engine holds each
// call into a script to. Every rate is here. The README.md at the crate's root lists the edits that
// charge, each marked `GG:`.
//
// Luau interrupts only at calls, returns and loops' back-edges, one interrupt each. Work between
// them goes unpaid unless it's charged:
// - at a safepoint, by passing the interrupt -1 - n for n interrupts more (gg_safepoint);
// - inside an operation, by calling the function lua_setcharge set (gg_charge), which can't pause
//   or yield, and may raise an error past the budget;
// - inside work that an API function an embedder calls may reach, by owing it (gg_owe): the same
//   function takes it from the budget without raising an error. The VM's own reads and writes of a
//   table, and each insert of `table.move`, `table.insert` and `table.remove`, settle what they
//   owed once done (gg_settle), failing past the budget there, because straight-line code and a
//   library call reach no safepoint. Elsewhere the next safepoint fails past the budget.
// A charge comes before the work changes anything, with the running Lua function's savedpc set, so
// an error names the line. Charges read sizes and code, never addresses or time. Only a table keyed
// by tables, functions or other objects places its keys by their addresses: a walk of it that stops
// early, and its room as collisions grow it, can differ between peers (docs/DEFECTS.md's row on
// `pairs`' order). So can a rehash's moment, which follows a table's history. No charge is made
// inside the API functions an embedder calls that raise no error otherwise, such as lua_next,
// lua_rawiter and lua_tonumberx: they only owe.
#pragma once

#include "lstate.h"
#include "ltable.h"

#include <limits.h>
#include <stdint.h>

// A rate is GG_<KIND>_INTERRUPTS interrupts for each 2^GG_<KIND>_SHIFT units of work, rounded down,
// so work under that granule rides on the interrupt or call that comes with it. Each is set so that
// a budget of its work lasts about as long as one of `while true do end`, which interrupts at each
// turn: 2.1 to 2.4 ms on an M5 Max, in release, 2.8 to 3.3 on a busy one. Each rate's comment gives
// how long a budget of its work lasted beside that, over three runs on the busy one, as
// gg-engine's `charges_last_about_a_loop_s_budget` (luau/tests.rs) prints it.

// Instructions of a Lua function, paid for whole as a call enters it, and of a loop's body, paid for
// as a back-edge jumps over it, though the loop may end there. So straight-line code pays, which
// interrupts only at its calls and loops. A budget of calls of 4,000 assignments lasted 1 to 1.4
// times a loop's, and of a loop of them 1 to 1.6.
#define GG_CODE_INTERRUPTS 3
#define GG_CODE_SHIFT 3

// The 16-slot boundaries a table's walk crosses: `pairs`' loop (FORGLOOP) and `next`, which skip
// empty slots. Counting boundaries, not slots, makes a whole walk cost the same wherever its pairs
// lie. A budget of `next` over an empty table lasted 1.1 to 1.5 times a loop's, and of `pairs`' loop
// 1.2 to 1.9.
#define GG_SLOT_SHIFT 4
#define GG_SLOT_INTERRUPTS 1

// Slots of a table's room `table.maxn` scans. A budget lasted 0.8 to 1 times a loop's.
#define GG_SCANNED_INTERRUPTS 3
#define GG_SCANNED_SHIFT 4

// Slots of a table's room `table.clear` empties. A budget lasted 0.9 to 1.1 times a loop's.
#define GG_CLEARED_INTERRUPTS 3
#define GG_CLEARED_SHIFT 5

// Slots of a table's room `table.clone` copies into new memory. A budget lasted 0.6 to 0.8 times a
// loop's.
#define GG_CLONED_INTERRUPTS 1
#define GG_CLONED_SHIFT 2

// A call `table.foreach` makes for a pair, as the engine's `table.foreachi` pays (hooks.rs's
// CALLED). A budget of calls of a function that returns nothing, which also interrupts as it
// returns, lasted 0.8 to 1 times a loop's.
#define GG_FOREACH_INTERRUPTS 8

// Bytes two strings compare, in chunks that double from GG_COMPARED_FIRST to GG_COMPARED_MOST
// bytes, each paid for before it's compared but the first. A budget of `<` of 1 MiB strings alike
// but for their last byte lasted 0.8 to 1 times a loop's.
#define GG_COMPARED_INTERRUPTS 3
#define GG_COMPARED_SHIFT 8
#define GG_COMPARED_FIRST 64
#define GG_COMPARED_MOST 4096

// Bytes of a string converted to a number: arithmetic on it, `tonumber`, a numeric `for`'s bounds,
// and a library function's number or integer argument. A budget of `tonumber` of 64 KiB of digits
// lasted 0.7 to 0.9 times a loop's, and of arithmetic on them 0.8 to 0.9.
#define GG_CONVERTED_INTERRUPTS 3
#define GG_CONVERTED_SHIFT 3

// Bytes of the strings `..` joins, the length of what it makes, and of an error's message that
// `error`, `assert` or a wrapped coroutine's error copies with where it was raised. A budget of
// `..` of two 64 KiB strings lasted 1.1 to 1.3 times a loop's.
#define GG_JOINED_INTERRUPTS 1
#define GG_JOINED_SHIFT 4

// Values copied past a call's fixed ones: `...` given again (GETVARARGS), a call's arguments and a
// return's values given as `...` or another call's results (MULTRET), a builtin's arguments so
// given, which `math.max` and its kind loop over, and a table's made so (SETLIST), as `{...}` makes
// it. A budget of `g(...)` of 100,000 values lasted 0.7 to 0.9 times a loop's, of `math.max(...)`
// 1 to 1.5, and of `{...}`, which makes a new table each time, 1.5.
#define GG_VALUES_INTERRUPTS 3
#define GG_VALUES_SHIFT 4

// An error a script catches: `pcall`, `xpcall` or a coroutine's resume, after Luau throws and
// catches it as a C++ exception, some 4 us, besides GG_UNWOUND's for the calls it unwinds. A budget
// of `pcall(error, "x")`, which unwinds one, lasted 1.1 times a loop's. An engine call's error
// takes longer, as mlua makes it: a budget of `pcall(gg.hex, "#")` lasted 2 to 2.1.
#define GG_CAUGHT_INTERRUPTS 1400

// Each C call an error unwinds past as Luau's catch takes it (luaD_rawrunprotected): a metamethod's,
// a C function's call of a Lua one, each a nesting of the VM, which the exception leaves frame by
// frame. Owed, as API functions such as lua_pcall catch too. A budget of `pcall` of an error raised
// through 100 `__index` functions lasted 1 to 1.1 times a loop's; at 1,800 for an error caught
// however deep, 20 times.
#define GG_UNWOUND_INTERRUPTS 400

// The slots a rehash scans as an insert finds no free slot in a table's hash part: its array part's
// and hash part's for an integer key, the hash part's for another. Owed, as API functions such as
// lua_rawset insert too, and settled as the VM's write, or a library function's insert, is done. A
// budget of an integer key's write and erasure in a table of 65,536 slots, most of which rehash it,
// lasted 1.2 to 1.4 times a loop's.
#define GG_REHASHED_INTERRUPTS 1
#define GG_REHASHED_SHIFT 4

// Each live key put into a resized table again (ltable.cpp's resize): from a shrinking array slice
// or the old hash part. Owed, and settled by the VM's writes and `table.move`'s resize. A budget
// of nils written to new keys of a 4,095-key hash table lasted 0.7 to 0.8 times a loop's, and
// `table.move` growing an array with 4,095 hash keys 0.5 to 0.75.
#define GG_REINSERTED_INTERRUPTS 4

// Each power computed through libm's `pow`: `^` of numbers, of a constant exponent, or of strings
// converted to numbers, and `math.pow` (whose engine wrapper pays hooks::POW). A budget of `x ^ y`
// lasted 0.9 to 1.1 times a loop's, and of 4,000 `^=` powers in a loop 1.1 to 1.3.
#define GG_POW_INTERRUPTS 16

// Each table an `__index` or `__newindex` chain passes through past the first metatable's, up to
// Luau's 100. Owed, as API functions such as lua_gettable read too, and settled as the VM's read or
// write is done. A budget of a read or a write through 99 tables lasted 1.1 to 1.2 times a loop's.
#define GG_CHAINED_INTERRUPTS 2

// The interrupts `units` of work cost at rate KIND.
#define GG_COST(units, KIND) ((uint64_t(units) * GG_##KIND##_INTERRUPTS) >> GG_##KIND##_SHIFT)

// Takes `interrupts` from the running call's budget, for work inside an operation, through the
// function lua_setcharge set, if any. It may raise an error, past the budget.
inline void gg_charge(lua_State* L, uint64_t interrupts)
{
    void (*charge)(lua_State*, int) = L->global->ggcharge;
    if (interrupts != 0 && charge)
    {
        // as lstrlib's interrupt in match(): the charge mustn't yield
        L->nCcalls++;
        charge(L, interrupts > uint64_t(INT_MAX) ? INT_MAX : int(interrupts));
        L->nCcalls--;
    }
}

// Takes `interrupts` from the running call's budget, for work an API function an embedder calls may
// reach, through the function lua_setcharge set, if any, as -interrupts. It never raises an error:
// past the budget, gg_settle or the next safepoint's interrupt fails the call.
inline void gg_owe(lua_State* L, uint64_t interrupts)
{
    void (*charge)(lua_State*, int) = L->global->ggcharge;
    if (interrupts != 0 && charge)
    {
        charge(L, interrupts > uint64_t(INT_MAX) ? -INT_MAX : -int(interrupts));
        L->ggowed = true;
    }
}

// Fails the running call if what was owed since L->ggowed was cleared spent its budget, through the
// function lua_setcharge set, given 0. The VM clears it as a read or write of a table begins, and
// settles once it's done, with savedpc set: so straight-line code, which reaches no safepoint, runs
// at most one such operation past its budget. A library function's loop of inserts settles at
// each, so it runs at most one insert past. Only the VM and those library functions, which may
// raise errors, call it, never an API function.
inline void gg_settle(lua_State* L)
{
    if (L->ggowed)
    {
        L->ggowed = false;
        if (void (*charge)(lua_State*, int) = L->global->ggcharge)
            charge(L, 0);
    }
}

// What a safepoint passes the interrupt for its own interrupt and `extra` more: -1 - extra.
inline int gg_safepoint(uint64_t extra)
{
    return extra >= uint64_t(INT_MAX) ? -INT_MAX : -1 - int(extra);
}

// The interrupts a table's walk pays for the 16-slot boundaries it crosses, from slot `from` up to
// slot `to`, which is where the next step starts or the table's room.
inline uint64_t gg_crossed(int from, int to)
{
    return uint64_t((to >> GG_SLOT_SHIFT) - (from >> GG_SLOT_SHIFT)) * GG_SLOT_INTERRUPTS;
}

// A table's room: the slots of its array part and of its hash part, which an empty one lacks.
inline int gg_room(const LuaTable* t)
{
    return t->sizearray + (t->node == &luaH_dummynode ? 0 : sizenode(t));
}

// Pays for converting `o` to a number, by its length, if it's a string.
inline void gg_chargeconversion(lua_State* L, const TValue* o)
{
    if (ttisstring(o))
        gg_charge(L, GG_COST(tsvalue(o)->len, CONVERTED));
}

// The bytes of the string at stack index `idx`, or 0 for another kind or none.
inline size_t gg_stringat(lua_State* L, int idx)
{
    return lua_type(L, idx) == LUA_TSTRING ? size_t(lua_objlen(L, idx)) : 0;
}
