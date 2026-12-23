//! Translates `GG_SKIP_GPU_TESTS` into a compile-time `cfg` flag so skipped integration tests report
//! as `ignored` in libtest instead of passing via early return.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=GG_SKIP_GPU_TESTS");
    println!("cargo::rustc-check-cfg=cfg(gg_skip_gpu_tests)");
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("cargo::rustc-cfg=gg_skip_gpu_tests");
    }
}
