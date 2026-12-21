//! Refuses a build whose C++ flags would let Luau fuse a script's multiplications into additions,
//! and one of Luau without the engine's patch.
//!
//! mlua builds Luau. The build is refused as gg-api's `build::check_cxx_contract` says. The
//! engine's `.cargo/config.toml` sets the flags, and a game's workspace sets them in its own. The
//! root manifest's `[patch.crates-io]` names the patched luau0-src in `vendor/`, as gg-api's
//! `build::check_luau_patched` says.

use std::env;
use std::path::Path;

/// What crates.io's luau0-src answers for `Build::GG_PATCHED`, which it lacks. The vendored crate's
/// own `Build::GG_PATCHED`, an inherent associated const, takes the place of this trait's, so the
/// script builds against either and tells them apart.
#[allow(dead_code, reason = "used only where luau0-src is crates.io's")]
trait Unpatched {
    const GG_PATCHED: bool = false;
}

impl<T> Unpatched for T {}

fn main() -> Result<(), gg_api::Failure> {
    // The script reads no file. Without this line, cargo reruns it on any change to the package.
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=GG_SKIP_GPU_TESTS");
    println!("cargo::rustc-check-cfg=cfg(gg_skip_gpu_tests)");
    if env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("cargo::rustc-cfg=gg_skip_gpu_tests");
    }
    let cargo = |name: &str| {
        env::var(name).map_err(|_| {
            let message = format!("cargo set no `{name}`, as it does for a build script");
            gg_api::Failure::new(gg_api::codes::BUILD_METADATA, message)
        })
    };
    let var = |name: &str| {
        println!("cargo::rerun-if-env-changed={name}");
        env::var_os(name).map(|value| value.to_string_lossy().into_owned())
    };
    let engine = cargo("CARGO_MANIFEST_DIR")?;
    gg_api::build::check_luau_patched(luau0_src::Build::GG_PATCHED, Path::new(&engine))?;
    gg_api::build::check_cxx_contract(&cargo("TARGET")?, &cargo("HOST")?, var)
}
