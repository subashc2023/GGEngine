//! Translates `GG_SKIP_BLENDER_TESTS` and `GG_SKIP_CRAFT_TESTS` into compile-time `cfg` flags so
//! skipped integration tests report as `ignored` in libtest instead of passing via early return.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    for (var, cfg) in [
        ("GG_SKIP_BLENDER_TESTS", "gg_skip_blender_tests"),
        ("GG_SKIP_CRAFT_TESTS", "gg_skip_craft_tests"),
    ] {
        println!("cargo::rerun-if-env-changed={var}");
        println!("cargo::rustc-check-cfg=cfg({cfg})");
        if std::env::var_os(var).is_some_and(|value| !value.is_empty()) {
            println!("cargo::rustc-cfg={cfg}");
        }
    }
}
