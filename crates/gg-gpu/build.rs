//! Compiles VMA from the sources vendored in `vendor/`. VMA's Rust declarations are generated once
//! and checked in: see `src/vma/bindings.rs`. On macOS it also builds what has shaders trace by Metal's rays.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo::rerun-if-changed=src/metal.mm");
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .file("src/metal.mm")
            .compile("gg_metal");
        println!("cargo::rustc-link-lib=framework=Metal");
        println!("cargo::rustc-link-lib=framework=Foundation");
    }
    println!("cargo::rerun-if-changed=src/vma/vma.cpp");
    println!("cargo::rerun-if-changed=vendor");
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file("src/vma/vma.cpp")
        .include("vendor/VulkanMemoryAllocator/include")
        .include("vendor/Vulkan-Headers/include")
        // VMA's own warnings aren't ours to fix.
        .warnings(false)
        .compile("vma");
}
