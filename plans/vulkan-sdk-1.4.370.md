# Upgrade to Vulkan SDK 1.4.370.0

Status: completed on `vk-upgrade` (2026-12-20). Executed Option C (`Vulkan-Headers` `1.4.370.0`, `VMA` `v3.5.0`, `ship.yml` `1.4.370.0`, notices, `OLDEST_LOADER = [1, 4, 370]`, `slangc` `2026.24.2`, local Windows Vulkan SDK `1.4.370.0` verification with `loader=1.4.370` and validation layer `370`, and removal of the SDK `1.4.335` micromap index workaround via `vk::IndexType::NONE_KHR` / `docs/DEFECTS.md`).

## Goal

Update GGEngine's Vulkan SDK pin, vendored Vulkan C/C++ sources (`Vulkan-Headers` and `VulkanMemoryAllocator`), and macOS shipping bundle notices/floor from **Vulkan SDK 1.4.363.1** to **Vulkan SDK 1.4.370.0** (released 2026-12-15), keeping all gates, GPU tests, and `gg ship` / `gg setup` checks green.

## Verified state as of 2026-12-20

- **Vulkan core API:** still **1.4** (docs tags up to `v1.4.372`); **Vulkan 1.5 has not been released**.
- **LunarG Vulkan SDK latest:** **`1.4.370.0`** across Windows, Linux, and macOS (released 2026-12-15).
  - macOS archive: `https://sdk.lunarg.com/sdk/download/1.4.370.0/mac/vulkansdk-macos-1.4.370.0.zip`
  - Verified SHA-256 (from LunarG's `sdk/sha/1.4.370.0/mac/vulkansdk-macos-1.4.370.0.zip.json`): `9129b49478ec1712354b67b48bc862875cde6616eb8477a994c41b3d8aac8348`.
  - Bundled components (`config.json`): `Vulkan-Headers` `vulkan-sdk-1.4.370.0`, `Vulkan-Loader` `vulkan-sdk-1.4.370.0`, `KosmicKrisp` `vulkan-sdk-1.4.370.0` (now at `github.com/LunarG/KosmicKrisp`), `VMA` `v3.5.0`, `slang` `vulkan-sdk-1.4.370.0` (Dec 3 snapshot `2cce5d213f`).
- **`ash` crate (crates.io):** still `0.38.0+1.3.281` (no `0.39` / Vulkan 1.4 bindings release yet). `gg-gpu` continues to request 1.3 via `ash` + promoted 1.4 extensions while requiring Vulkan 1.4 devices (`REQUIRED_VERSION = 1.4.0`).
- **Slang (`slangc`):** `.github/actions/slangc/action.yml` pins `2026.20`; latest upstream is `v2026.24.2` (2026-12-18).
- **This Windows machine:** `C:\VulkanSDK\1.4.335.0` is currently installed (validation layer `1.4.335`; NVIDIA driver reports API `1.4.357`). CI Linux (`debian:trixie`) uses Mesa lavapipe + validation layer `1.4.309`.
- **Upstream licenses checked:**
  - `VulkanMemoryAllocator` `v3.5.0` `LICENSE.txt` SHA-256 = `52df2c03d6cfc9ffec13c9d3626c530fc9ce0cbe41d5ea3d10cd46edeb1aeb38` (unchanged from `about.toml`).
  - `Vulkan-Headers` `vulkan-sdk-1.4.370.0` `LICENSES/MIT.txt` SHA-256 = `1ca3502222d967f3be5751c55f6b7ee735b5383909c3b501495f54b216dbf227` (unchanged from `about.toml`).
  - `Vulkan-Loader` `vulkan-sdk-1.4.370.0` `LICENSE.txt` is byte-identical to `vulkan-sdk-1.4.363.0`.
  - `KosmicKrisp` `vulkan-sdk-1.4.370.0` remains Mesa MIT; `src/kosmickrisp/vulkan/kk_query_pool.c` also names Valve Corporation and Alyssa Rosenzweig alongside Collabora/Red Hat, LunarG, and Google.

## Assumptions

- `gg-gpu` continues using `ash = "0.38.0"` from crates.io (no git dependency on `ash` main).
- KosmicKrisp `1.4.370.0` requires Metal 4 and macOS 26+, matching GGEngine's existing macOS 26 minimum (`README.md`, `ARCHITECTURE.md`, `ship.yml`), and removes `VK_KHR_portability_subset`, which GGEngine already leaves off (`crates/gg-gpu/src/instance.rs`).
- KosmicKrisp runtime workarounds (`timestamps_need_render_pass` in `crates/gg-gpu/src/frame/timer.rs` and `ignores_anisotropic_bias` in `crates/gg-gpu/src/device/candidate.rs`) cannot be validated from Windows and must stay untouched until tested on Apple Silicon with SDK `1.4.370.0`.
- `ship.yml` and `tools/gg/src/setup.rs` expect the macOS SDK zip to unpack `vulkansdk-macOS-1.4.370.0.app` and install `lib/libvulkan.1.dylib`, `lib/libvulkan_kosmickrisp.dylib`, and `share/vulkan/icd.d/libkosmickrisp_icd.json` (verified on macOS / `ship.yml` run).

## Open questions

1. **Bundled macOS minimum loader (`OLDEST_LOADER` in `tools/gg/src/ship.rs`):**
   - **Recommendation:** Bump `OLDEST_LOADER` from `[1, 4, 363]` to `[1, 4, 370]` (and update `help.rs` and `notices/{kosmickrisp,vulkan-loader}.txt` to `1.4.370`), so shipped macOS bundles require the Metal 4 KosmicKrisp with the OOM kernel-panic fix and match the bundled license notices.
   - **Alternative:** Keep `OLDEST_LOADER = [1, 4, 363]` so developers who haven't re-run `cargo gg setup` can still run `gg ship` locally while CI and fresh `gg setup` installs use `1.4.370.0`.
2. **Windows SDK 1.4.335 micromap index workaround (`docs/DEFECTS.md` line 109):**
   - Dropping the 4-byte-per-triangle `Opacity` index buffer (`indexType = NONE_KHR` in `crates/gg-gpu/src/accel.rs`, `frame/builds.rs`, `crates/gg-renderer/src/traced.rs`, and `shaders/opacity.slang`) requires validation layer `>= 1.4.350`. Because this Windows machine currently has `C:\VulkanSDK\1.4.335.0` installed (upgrading requires admin rights), dropping it now would fail local Windows GPU validation tests until you install Vulkan SDK `1.4.370.0` on Windows.
   - **Recommendation:** Do the SDK/headers/VMA bump first (leaves this machine green immediately), then drop the micromap index workaround once `C:\VulkanSDK\1.4.370.0` is installed here (or in the same task if you want to install `1.4.370.0` on Windows first).
3. **Slang (`slangc`) pin in `.github/actions/slangc/action.yml`:**
   - **Recommendation:** Keep `slangc` pinned at `2026.20` in this change so SPIR-V and GPU reference images don't churn alongside the Vulkan SDK update. Bump Slang to `2026.24.2` separately if wanted.
4. **CI modification approval:**
   - Updating `.github/workflows/ship.yml` (`SDK` and `DIGEST`) modifies CI and requires your explicit approval.

## Options and trade-offs

### Option A (Pick): Full Vulkan SDK 1.4.370.0 sync (CI/setup pin + vendored headers & VMA 3.5.0 + notices/floor)

- **Scope:**
  - `.github/workflows/ship.yml` (`SDK: "1.4.370.0"`, `DIGEST: 9129b494...`) — automatically picked up by `tools/gg/src/setup.rs`.
  - `crates/gg-gpu/vendor/Vulkan-Headers` → tag `vulkan-sdk-1.4.370.0` (`VK_HEADER_VERSION 370`).
  - `crates/gg-gpu/vendor/VulkanMemoryAllocator` → tag `v3.5.0` + regenerate `crates/gg-gpu/src/vma/bindings.rs` with `bindgen`.
  - `tools/gg/notices/vulkan-loader.txt`, `tools/gg/notices/kosmickrisp.txt`, `tools/gg/src/ship.rs`, `tools/gg/src/help.rs` updated for `1.4.370` (pending Open Question 1).
- **Trade-offs:** Keeps every SDK artifact in the repo in lockstep with `1.4.370.0`, brings VMA 3.5.0 fixes and KosmicKrisp Metal 4 / OOM-panic / barrier-overlap improvements, zero shader/reference churn, zero `ash` breakage.

### Option B: Pin-only bump (`ship.yml` + notices only)

- **Scope:** Only bump `SDK` + `DIGEST` in `.github/workflows/ship.yml` and notices; leave `Vulkan-Headers` at `1.4.363` and `VMA` at `v3.4.0`.
- **Trade-offs:** Smaller diff, but leaves vendored headers and VMA lagging behind the SDK version the engine ships.

### Option C: Option A + drop `Opacity` micromap indices + bump `slangc` to `2026.24.2`

- **Scope:** Everything in Option A, plus removing `Opacity::indices_at` (`NONE_KHR`) and updating `.github/actions/slangc/action.yml` across all 5 platform digests.
- **Trade-offs:** Requires installing Vulkan SDK `1.4.370.0` on this Windows machine first and potentially regenerating GPU reference images if `slangc 2026.24.2` changes SPIR-V output.

## Dependency updates (provenance and pinning)

No new dependencies are added; existing pinned/vendored upstream sources advance to their official `1.4.370.0` SDK releases:

| Dependency | Current | Target | Upstream source & verification |
|---|---|---|---|
| macOS Vulkan SDK (`.github/workflows/ship.yml`, `gg setup`) | `1.4.363.1` | `1.4.370.0` | Official LunarG download `https://sdk.lunarg.com/sdk/download/1.4.370.0/mac/vulkansdk-macos-1.4.370.0.zip`, pinned to SHA-256 `9129b49478ec1712354b67b48bc862875cde6616eb8477a994c41b3d8aac8348` |
| `crates/gg-gpu/vendor/Vulkan-Headers` | `vulkan-sdk-1.4.363.0` (`VK_HEADER_VERSION 363`) | `vulkan-sdk-1.4.370.0` (`VK_HEADER_VERSION 370`) | `https://github.com/KhronosGroup/Vulkan-Headers` tag `vulkan-sdk-1.4.370.0`; `LICENSES/MIT.txt` SHA-256 matches `about.toml` |
| `crates/gg-gpu/vendor/VulkanMemoryAllocator` | `v3.4.0` | `v3.5.0` | `https://github.com/GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator` tag `v3.5.0` (SDK `1.4.370.0`'s VMA); `LICENSE.txt` SHA-256 matches `about.toml` |

## Interfaces

- **Public Rust APIs (`gg-gpu`, `gg-renderer`, `gg-engine`):** No breaking changes in Option A.
- **`crates/gg-gpu/src/vma/bindings.rs` (private FFI):** Regenerated from VMA `v3.5.0` + `Vulkan-Headers` `1.4.370.0` using the exact `bindgen` command documented at the top of `bindings.rs` (adds `VMA_ALLOCATOR_CREATE_KHR_EXTENDED_FLAGS_BIT`; no existing signatures change).
- **`tools/gg/src/ship.rs` (if Open Question 1 picks `[1, 4, 370]`):**
  - `OLDEST_LOADER: [u32; 3] = [1, 4, 370];`
  - Error message in `sdk()` and help text in `tools/gg/src/help.rs` update from `1.4.363.0` to `1.4.370.0`.
  - Unit tests in `tools/gg/src/ship.rs` verify `1.4.363` is rejected as below `OLDEST_LOADER` and `1.4.370` is accepted.
- **If micromap index removal is approved (Open Question 2, after local Windows SDK upgrade):**
  - `gg_gpu::Opacity`: drop `indices_at()`, update `bytes()` to `Self::triangles_at(triangles, level) + triangles as u64 * 8`, switch `frame/builds.rs` to `vk::IndexType::NONE_KHR` with null `index_buffer` and `index_stride(0)`, update `crates/gg-renderer/src/traced.rs` + `shaders/opacity.slang` + `crates/gg-gpu/tests/gpu.rs`, and remove the row from `docs/DEFECTS.md`.

## Steps (each leaves the workspace green)

1. **Update vendored `Vulkan-Headers` (`1.4.370.0`) and `VulkanMemoryAllocator` (`v3.5.0`) + regenerate `vma/bindings.rs`:**
   - Replace `crates/gg-gpu/vendor/Vulkan-Headers/{include,LICENSES,LICENSE.md}` from tag `vulkan-sdk-1.4.370.0` and `crates/gg-gpu/vendor/VulkanMemoryAllocator/{include,LICENSE.txt}` from tag `v3.5.0`.
   - Re-run `bindgen` for `crates/gg-gpu/src/vma/bindings.rs` and preserve the top regeneration comment (updated to VMA `3.5.0`).
   - Verify `about.toml` license checksums still match and run `cargo test -p gg-gpu`.
2. **Update macOS Vulkan SDK pin, notices, and loader floor (`ship.yml`, `tools/gg`):**
   - Update `.github/workflows/ship.yml` `SDK` to `"1.4.370.0"` and `DIGEST` to `9129b49478ec1712354b67b48bc862875cde6616eb8477a994c41b3d8aac8348`.
   - Update `tools/gg/notices/vulkan-loader.txt` and `tools/gg/notices/kosmickrisp.txt` (updating SDK tag references and adding any new copyright holders verified from `Vulkan-Loader` and `KosmicKrisp` at `vulkan-sdk-1.4.370.0`).
   - Update `OLDEST_LOADER`, error text, `help.rs`, and `ship.rs` unit tests per Open Question 1.
   - Run `cargo test -p gg`.
3. **(Optional, gated on Open Question 2 + Windows SDK `1.4.370.0` installed locally):** Drop the 4-byte-per-triangle `Opacity` micromap index workaround and remove `docs/DEFECTS.md:109`.
4. **Full verification:**
   - Run `cargo gg gates` (all 7 gates: fmt, 4 clippies, rustdoc, workspace tests including GPU tests on RTX GPU).
   - Run `cargo deny --locked check bans licenses sources` (if installed) and `cargo about` / `gg ship` check on `about.toml`.
   - Inspect `git diff` across all modified files.

## Tests and end-to-end checks

- **Unit & integration tests:**
  - `cargo test -p gg-gpu` (compiles VMA 3.5.0 against Vulkan-Headers 1.4.370.0, exercises VMA allocator + GPU tests under Vulkan validation).
  - `cargo test -p gg` (verifies `setup::tests::the_sdk_and_dx_pins_read_their_homes`, `setup::tests::workflow_tool_pins_stay_in_lockstep`, and `ship::tests` loader version checks — including a failing-on-revert check on `OLDEST_LOADER` if bumped).
- **Full gate & E2E check:**
  - `cargo gg gates` (all 7 gates green).
  - `cargo run -p sandbox -- --headless --frames 60` (clean exit 0 under VMA 3.5.0).
- **Mac-only check (cannot run from Windows):**
  - On an Apple Silicon Mac (or `ship.yml` manual dispatch): `cargo gg setup` installs SDK `1.4.370.0`, verifies `vulkansdk-macOS-1.4.370.0.app` and `libkosmickrisp_icd.json` paths, and `cargo gg ship shards` builds & signs a bundle.

## Risks, rollback, and observable changes

- **Risks:**
  - **macOS SDK installer/ICD filename drift:** If LunarG renamed the macOS installer `.app` or `libkosmickrisp_icd.json` inside `vulkansdk-macos-1.4.370.0.zip`, `ship.yml` and `gg setup` on macOS would fail until adjusted. (Mitigation: verify zip contents or test on macOS / `ship.yml` workflow.)
  - **KosmicKrisp 1.4.370.0 behavior on Apple Silicon:** Now mandates Metal 4 (already macOS 26+) and changes barriers/timestamps; we keep existing KosmicKrisp workarounds intact until measured on a Mac.
  - **VMA 3.5.0 compilation across toolchains:** Checked locally on MSVC; Linux GCC 10 (`ship.yml` sniper container) and macOS clang checked in CI.
- **Observable changes:**
  - `cargo gg setup` on macOS downloads and configures Vulkan SDK `1.4.370.0`.
  - `cargo gg ship` on macOS bundles SDK `1.4.370.0` notices (and enforces `>= 1.4.370` if Open Question 1 bumps `OLDEST_LOADER`).
  - `gg-gpu` compiles VMA `3.5.0` against Vulkan `1.4.370` headers.
- **Rollback:** Revert the commit(s); no on-disk scene, save, package, or wire formats change.

## Follow-ups (deferred to Mac / future tasks)

- Verify on Apple Silicon with SDK `1.4.370.0` whether KosmicKrisp's Metal 4 counter-heap timestamps (`kk_query_pool.c`) allow dropping `timestamps_need_render_pass` (`crates/gg-gpu/src/frame/timer.rs`), and whether M5 (`gpu_apple_family >= 10`) native sampler LOD bias (`kk_sampler.c`) lets M5 skip `ignores_anisotropic_bias` while keeping it on M1–M4.
- Re-measure macOS Bistro frame times under KosmicKrisp `1.4.370.0`'s reworked barriers (`docs/DEFECTS.md` line 15).
- Move `gg-gpu` to Vulkan 1.4 headers in `ash` (and `VK_KHR_pipeline_binary`, `LayerSettingEXT::values`) once `ash` publishes a `0.39+` release on crates.io.
