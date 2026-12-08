// GG: the one function every power of a script's goes through: `^` and `^=` as the VM runs them, a
// power the compiler folds, and Luau's own `math.pow`. The C library's `pow` differs between
// platforms in its last bits, and scripts must run alike on each.
#pragma once

// The Rust crate libm's `pow`, which gg-engine defines (crates/gg-engine/src/luau/hooks.rs). It's a
// symbol, not a hook to set: an executable without it doesn't link, and the compiler, which has no
// lua_State, reaches it too. It raises no error.
extern "C" double gg_luau_pow(double x, double y) noexcept;
