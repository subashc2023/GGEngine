# luau0-src, as GGEngine patches it

This is crates.io's luau0-src 0.22.0+luau740, Luau 740, with GGEngine's edits. They charge Luau's
own work to a script's budget by its size, and compute `^` alike on every platform.

- Luau interrupts only at calls, returns and loops' back-edges. Without the edits, work between them
  costs one interrupt at any size: `next` over a table's empty room, a long string's comparison, a
  function of 100,000 statements, a caught error. A mod's loop of it could hang the run, and a mod
  is a stranger, which mustn't (ARCHITECTURE.md's Trust).
- Luau computes a power with the C library's `pow`, whose last bits differ between platforms. A
  script's results must not. So the edits call libm's, the Rust crate's, through `gg_luau_pow`.
- The folder leaves out `luau/CodeGen` and `luau/Inliner`, Luau's JIT and JIT inliner. The engine
  runs scripts only in the VM, and nothing it compiles includes their sources.
- The engine's root `Cargo.toml` names this folder under `[patch.crates-io]`, and so does a game in a
  workspace of its own, as `gg new` writes it. gg-engine's build script refuses a build of crates.io's
  luau0-src (`build.unpatched`), which lacks `Build::GG_PATCHED`.
- A game's source digest reads the C++ sources and headers here, `src/` and `Cargo.toml`, as it
  reads each package a `[patch]` names by path (gg-api's `build`). So builds whose Luau differs
  don't join each other.
- The edits assume Luau's errors are C++ exceptions, as mlua builds Luau: only that
  `luaD_rawrunprotected` owes for an error's unwinding. A build with `LUA_USE_LONGJMP` fails.
- The version stays crates.io's, which mlua-sys reads for Luau's `_VERSION`.

## The edits

Each edit is marked `GG:`. Every rate is in `luau/VM/src/ggcharge.h`, beside how it was measured.

| Files | Edits |
|---|---|
| `luau/VM/src/ggcharge.h` (new) | The rates, and the helpers that charge and owe |
| `luau/VM/include/lua.h`, `lapi.cpp` | `lua_setcharge`, which sets the function charges go to; `lua_tableroom`, a table's slots in constant time |
| `lstate.h`, `lstate.cpp` | `global_State::ggcharge`, NULL until set; `lua_State::ggowed`, whether an operation owed |
| `lvmexecute.cpp` | Safepoints pass the interrupt `-1 - n` for n interrupts more: a call for its Lua callee's code and its `...`, a return for its `...`, a back-edge for the body it jumps back over. Charges inside operations: `pairs`' walk (FORGLOOP), `<` and `<=` of strings, `..`, `^` (POW and POWK), `...` (GETVARARGS), a table made of `...` or a call's results (SETLIST, also settling re-inserted hash nodes on array growth), a builtin's `...` (FASTCALL), a `__call`'s code, and `luau_precall`'s, for a Lua function entered from C, a metamethod or a coroutine's start. Reads and writes of a table settle what they owed (`VM_PROTECT_OWING`) |
| `lvmutils.cpp`, `lvm.h` | `luaV_ggstrcmp`, a comparison paid for in chunks; arithmetic on strings and `TM_POW`; a numeric `for`'s string bounds; a metamethod's code (`callTMluau`); what an `__index` or `__newindex` chain owes past its first metatable |
| `ltable.cpp`, `ltable.h`, `lapi.h` | `luaH_next`'s `charged`, which only `luaA_ggnext` asks for: `next` and `table.foreach`; what a rehash owes for the slots it scans and what `resize` owes for each live key it puts in again |
| `ldo.cpp` | What an error owes for the C calls it unwinds past, as `luaD_rawrunprotected` catches it; a build with `LUA_USE_LONGJMP` refused |
| `lbaselib.cpp` | `next`, `tonumber`, `error`'s and `assert`'s messages, and the errors `pcall` and `xpcall` catch |
| `lcorolib.cpp` | The errors a resume catches, and a wrapped coroutine's message |
| `ltablib.cpp` | `table.foreach`, `table.maxn`, `table.clear`, `table.clone`, and `table.move`'s destination array growth (charging its room and growth, and settling re-inserted hash nodes). `table.move`, `table.insert` and `table.remove` settle what each value they move owed |
| `lbuiltins.cpp`, `laux.cpp`, `lmathlib.cpp`, `lutf8lib.cpp` | Strings converted to numbers: the `tonumber` builtin, `luaL_checknumber`, `luaL_checkinteger`, `luaL_checkunsigned`, `math.noise` and a `utf8.codes` iterator's place; `luaL_addvalueany`'s `__tostring` strings; `math.pow` and the `math.pow` builtin. The `table.insert` and `rawset` builtins settle what their insert owed |
| `luau/Compiler/src/Builtins.cpp`, `Compiler.cpp` | `disabledBuiltins` disables matching builtins unconditionally; `--!optimize`, `--!native` and `@native` cannot override `optimizationLevel` |
| `luau/Common/include/Luau/ggpow.h` (new) | `gg_luau_pow`, which gg-engine's `luau/hooks/raw.rs` defines |
| `lnumutils.h`, `lvmexecute.cpp`, `lbuiltins.cpp`, `lmathlib.cpp` | The VM's powers through `gg_luau_pow`: `^` of numbers, of a constant exponent and of strings, and Luau's own `math.pow`, which the engine's replaces. POWK goes without its shortcuts for 2, 0.5 and 3 |
| `luau/Compiler/src/ConstantFolding.cpp`, `BuiltinFolding.cpp`, `luau/Bytecode/include/Luau/Sccp.h` | The powers the compiler and the bytecode's optimizer fold, through `gg_luau_pow` |
| `src/lib.rs` | `Build::GG_PATCHED`, and a rebuild of Luau when its C++ changes. `Build::enable_codegen`, which mlua-sys calls, refuses the JIT, and the code that built `CodeGen` and `Inliner` is gone |
| `Cargo.toml` | An empty `[workspace]`, so that cargo run on this crate, as the source digest's `cargo metadata` is, takes it as a workspace of its own |
| `README.md` | This text |

The edits keep these rules:

- No power calls the C library's `pow`, and none has a shortcut of its own. So a power has the same
  bits folded, of a constant exponent, of a variable one and by `math.pow`.
- `gg_luau_pow` is a symbol the C++ links to, not a hook to set. So it's there before any VM or
  compile, and an executable without it doesn't link.
- A charge comes before the work changes anything, with the running function's savedpc set, so an
  error past the budget names its line. Only a charge at a function's entry comes once its frame is
  set, so the error names the function's first line.
- An API function an embedder calls, whose caller expects no error from it, never charges: such as
  `lua_next`, `lua_rawiter`, `lua_tonumberx`, `lua_lessthan` and `lua_concat`. Those that raise
  errors anyway may: `luaL_checknumber` and its kind, and `luau_precall`.
- Work that such an API function may reach owes instead: a rehash (`lua_rawset`), an `__index`
  chain (`lua_gettable`), an error's unwinding (`lua_pcall`). An owed charge takes from the budget
  and raises no error. Where the VM's own read or write of a table, a builtin's insert, or an
  insert of a library function's loop owed, it fails the call past the budget once done
  (`gg_settle`), because straight-line code and a library call reach no safepoint. Elsewhere the
  next safepoint's interrupt fails the call past the budget.
- A charge never pauses or yields. Only a safepoint's interrupt may.
- Charges read sizes and code, never addresses or time. Only a table keyed by tables, functions or
  other objects places its keys by their addresses. A walk of one that stops early, such as
  `next(t) == nil` or a `pairs` loop that breaks, crosses the boundaries up to where its pairs lie,
  and the table's room grows as its keys collide. A rehash comes at a moment that follows a
  table's history, which a joiner's fresh VM doesn't share. So those charges can differ between
  peers, as docs/DEFECTS.md's row on `pairs`' order says.

## Carrying the edits to a new Luau

1. Copy the new luau0-src from crates.io over this folder, except this README, in a commit of its
   own. Keep its version, and name it in the root `Cargo.toml`'s pin.
2. Delete `luau/CodeGen` and `luau/Inliner`, and from `src/lib.rs` the code that builds them. The
   build fails if a source the engine compiles has come to include from them.
3. List the old edits: `git diff` between the commit that copied the old luau0-src and the
   repository's head, limited to this folder, or a search for `GG:`. Apply each to the new copy.
4. Read the code around each edit: an opcode, an iterator or a library function that walks, copies,
   compares or converts by a size Luau doesn't charge, or inserts in a loop, needs an edit of its
   own.
5. Search `luau/` for other calls of `pow`, and send each through `gg_luau_pow`:
   `grep -rnE '(^|[^_[:alnum:]])pow[fl]? *\(' luau`. An opcode or a fold that computes a power
   otherwise needs a way of its own in gg-engine's `luau/powers.rs`.
6. Build, and run gg-engine's `luau::` tests and its measure of the rates in release:
   `cargo test -p gg-engine --release --lib charges_last -- --ignored --nocapture`.

## Upstream

This crate contains the sources of [Luau] and logic to build them, for the [mlua-sys] crate. It is
licensed under the [MIT license](http://opensource.org/licenses/MIT), as is Luau.

[Luau]: https://github.com/luau-lang/luau
[mlua-sys]: https://crates.io/crates/mlua-sys
