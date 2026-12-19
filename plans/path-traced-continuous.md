# Continuous Path-Traced Accumulation

Status: approved and implemented (2026-12-19).

## Goal

Keep the interactive path-traced render mode (`ViewMode::PathTraced`) accumulating samples frame
after frame until the camera, scene, lights, sky, exposure, or view size changes, instead of
stopping at 1,024 samples per pixel (`gg_api::PATH_SAMPLES`). Keep unbiased accuracy at high sample
counts (hundreds of thousands to millions of samples) so glass caustics and glossy plastic
fireflies converge away cleanly, while keeping `gg capture --view-mode path_traced` bounded and
fast.

## What happens now

- `crates/gg-api/src/viewport.rs` defines `pub const PATH_SAMPLES: u32 = 1_024`.
- `crates/gg-engine/src/api/mod.rs` (`ViewMode::renderer`) maps `api::ViewMode::PathTraced` to
  `gg_renderer::ViewMode::PathTraced { samples: gg_api::PATH_SAMPLES, bounces: gg_renderer::TRACED_BOUNCES }`.
- `crates/gg-renderer/src/trace.rs` (`TracePass::prepare`) computes
  `left = seen.samples.max(1).saturating_sub(self.taken)` and `self.taking = self.pace.next(seen.gpu_time, left)`.
- With `Pace` targeting 33 ms per frame, a desktop GPU reaches 1,024 samples in a few seconds.
  After that, `left == 0` and `self.taking == 0`: the shader skips the sample loop, GPU load drops,
  frame rate returns to the monitor's refresh rate, and the image freezes permanently with
  unconverged glass/plastic fireflies.
- `crates/gg-renderer/shaders/trace.slang` accumulates each pixel's radiance into one `float4`
  (`push.sums[index]`). At 1,024 samples `f32` precision is ample, but past ~500k–1M samples
  `sum ≈ 10⁶ × mean` has ULP `≈ 0.06 × mean`, dropping small samples to zero (darkening bias) and
  stalling around `2²⁴` (~16.7M) samples.
- `crates/gg-engine/src/api/server/view.rs` already checks `taken < gg_api::PATH_SAMPLES` (rather
  than `!=`) when deciding whether a `capture` is still waiting on path tracing.

## Assumptions

- `ViewMode::PathTraced` remains a strictly unbiased Cycles reference: no firefly clamping or
  reweighting is added.
- `Pace` continues to target `FRAME_TIME = 33 ms` (~30 FPS) while accumulating so the viewport
  stays responsive, and resets to `<= FIRST` (4) paths per frame on any camera or scene change.
- No editor sample-count HUD overlay or CLI `--samples` capture flag is included in this change.

## Options

### 1. Sample limit in `gg-renderer` and `gg-engine`

1. **Pick: `ViewMode::PathTraced { samples: Option<u32>, bounces: u32 }`; `api::ViewMode::PathTraced` passes `samples: None`.**
   - `Some(n)` stops at `n.max(1)` (used by GPU tests and callers needing an exact sample count).
   - `None` accumulates indefinitely (up to `u32::MAX` to prevent integer wrap).
   - Interactive views (editor Render toggle, `gg viewport {"view_mode":"path_traced"}`) keep
     refining until something changes.
   - `gg capture --view-mode path_traced` continues to wait until `taken >= gg_api::PATH_SAMPLES`
     (1,024) within `TRACE_WAIT` (25 s). A fresh capture overshoots 1,024 by at most one 33 ms
     frame; a capture taken after interactive accumulation uses all accumulated samples immediately.
   - Makes bounded vs unbounded explicit in the type system with no magic sentinel.
2. Keep `samples: u32` and treat `0` or `u32::MAX` as unbounded.
   - Rejected: magic sentinel in a public enum; `0` currently clamps to `1` (`samples.max(1)`),
     and `u32::MAX` obscures intent at call sites.
3. Raise `PATH_SAMPLES` to a larger fixed constant (e.g. `65_536`).
   - Rejected: still eventually stops on hard glass/caustic scenes, and causes `gg capture
     --view-mode path_traced` to time out past `TRACE_WAIT` (25 s) on slower GPUs or large scenes.

### 2. Long-run accumulation precision in `shaders/trace.slang`

1. **Pick: Two-level block summation (`SUM_BLOCK = 4096`) in `float4` pairs (`pixels * 32` B).**
   - Each pixel has two `float4`s in `path traced light`: `block` (`sums[2 * index]`) and `total`
     (`sums[2 * index + 1]`).
   - Each path adds to `block`; every 4,096 samples (`((n + 1u) & 4095u) == 0u`), `block` folds
     into `total` and clears to `0`. The displayed mean is `(total + block) / float(taken + samples)`.
   - Uses only ordinary `float` additions (no fast-math / `NoContraction` fragility like TwoSum or
     Kahan summation on SPIR-V; no `f64`, which Apple Silicon / KosmicKrisp lacks).
   - Preserves bit-exact invariance to how frames split samples (flushes depend only on global
     sample index `n`, never on per-frame `trace.samples`).
   - Preserves KosmicKrisp safety (no sum held in registers across `step_path`).
   - Bit-identical to today's sum for all `< 4096`-sample runs, and keeps `f32` precision well past
     16M samples (12 extra bits of effective mantissa).
   - Trade-off: +16 B/px while `PathTraced` is active (+14 MiB at 720p, +33 MiB at 1080p, +132 MiB
     at 4K), released as soon as `PathTraced` is turned off.
2. Leave single `float4` sum (`pixels * 16` B) unchanged.
   - Trade-off: zero extra VRAM, simple, accurate up to ~100k samples, but silently darkens/stalls
     if left open for several minutes on a fast GPU.

## Open questions (my pick first)

1. **Include two-level block summation (+16 B/px transient buffer while path tracing)?**
   - Pick: Yes — prevents `f32` precision drift during minutes-long interactive renders with a small
     shader change and no extra complexity.
   - Alternative: Skip it for now and keep single `float4` accumulation.
2. **Keep `gg capture --view-mode path_traced` waiting for at least `PATH_SAMPLES` (1,024) as today?**
   - Pick: Yes — keeps captures within the 25 s wait / 30 s RPC timeout while letting a capture
     from an already-converged interactive viewport reuse all its samples.
   - Alternative: Also add an optional sample count parameter to `capture` / `viewport` (separate
     protocol change).
3. **Should we keep the change focused on continuous accumulation (no editor sample-count HUD yet)?**
   - Pick: Yes — smallest complete fix for the reported issue; a sample counter in the editor
     overlay can be a clean follow-up if wanted.

## Interfaces

### `crates/gg-renderer/src/view_mode.rs`

```rust
pub enum ViewMode<'a> {
    Shading(Channel),
    Image(&'a str),
    /// The view's light as paths traced through its models find it: `samples` paths a pixel
    /// (`Some(n)` stops at `n.max(1)`; `None` accumulates until something the paths read changes,
    /// up to `u32::MAX`), each bouncing at most `bounces` times, shown like a light channel is.
    ///
    /// - It's light as it travels, the plain mean of its paths, as Cycles renders it: emitters
    ///   light what they face, and nothing is clamped or reweighted. `shaders/trace.slang` says
    ///   what it computes and leaves out.
    /// - `bounces` counts as Cycles' Max Bounces does: at 0, points are lit only straight from
    ///   emitters, lights and the sky. Each more adds the light that bounced once more.
    ///   [`TRACED_BOUNCES`] loses a closed room of albedo 0.8 under 3% of its light.
    /// - Changing `bounces` starts tracing over; changing `samples` does not.
    /// - [`Renderer::path_traced`](crate::Renderer::path_traced) says how far it's got. Black,
    ///   warning `renderer.no_tracing` once, if the renderer traces nothing
    ///   ([`Tracing::Off`](crate::Tracing::Off)).
    PathTraced { samples: Option<u32>, bounces: u32 },
}
```

### `crates/gg-renderer/src/frame/decide.rs`

- `Decided::samples` stays `Option<u32>` (when `path_traced == Some(true)`, `None` means unbounded
  and `Some(n)` caps at `n.max(1)`).
- `Decided::path_traced` becomes `Option<bool>` set directly from matching `ViewMode::PathTraced`
  when `renders` is true, rather than `samples.map(|_| facts.traces)`.

### `crates/gg-renderer/src/trace.rs` & `crates/gg-renderer/shaders/trace.slang`

- `Seen::samples: Option<u32>`.
- `TracePass::prepare`:
  ```rust
  let limit = seen.samples.map_or(u32::MAX, |n| n.max(1));
  let left = limit.saturating_sub(self.taken);
  self.taking = self.pace.next(seen.gpu_time, left);
  ```
- `TracePass::plan`: allocates `"path traced light"` as `pixels * 32` bytes (two `float4`s per
  pixel: current `SUM_BLOCK` block sum and accumulated total sum).
- `shaders/trace.slang`: `SUM_BLOCK = 4096u`, flushes `sums[2 * index]` into `sums[2 * index + 1]`
  when `((n + 1u) & (SUM_BLOCK - 1u)) == 0u`, outputs
  `(push.sums[base + 1u].rgb + push.sums[base].rgb) / float(trace.taken + trace.samples)`.

### `crates/gg-engine/src/api/mod.rs`

- `ViewMode::renderer(&self)` passes `samples: None` for `Self::PathTraced`.

### Docs updated in the same change

- `crates/gg-api/src/viewport.rs`: `ViewMode::PathTraced` and `PATH_SAMPLES` docs state that the
  view keeps accumulating frame by frame, and a capture waits for at least `PATH_SAMPLES` (1,024).
- `tools/gg/src/help.rs` & `tools/gg/src/mcp.rs`: update the `path_traced` view mode description to
  match (continuous accumulation in the viewport; captures wait for at least 1,024 paths, up to
  25 s).
- `ARCHITECTURE.md`: update line 3458 ("Light accumulates over frames until the samples asked for,
  or without a cap while the view stays still").

## Tests

1. **Unit tests (`gg-renderer`)**:
   - `frame::decide` tests updated for `samples: Option<u32>`, plus a case verifying
     `PathTraced { samples: None, bounces: 8 }` yields `path_traced == Some(true)` (or `Some(false)`
     when tracing is off) and `samples == None`.
   - `trace::tests`: verify `TracePass` / `Pace` limit calculation for `Some(n)`, `Some(0)`, `None`,
     and near `u32::MAX` (no overflow, stops at `u32::MAX`).
2. **Unit test (`gg-engine`)**:
   - In `api::server::tests::a_capture_of_paths_traced_waits_for_their_samples` (or a sibling
     assertion): verify `ViewMode::PathTraced.renderer()` produces `samples: None`, and a capture
     succeeds when `taken > gg_api::PATH_SAMPLES` as well as `taken == gg_api::PATH_SAMPLES`.
3. **GPU tests (`gg-renderer --test gpu`)**:
   - Update existing `ViewMode::PathTraced { samples: ..., bounces: ... }` call sites in
     `tests/gpu/support.rs`, `tests/gpu/path_tracing.rs`, and `tests/gpu/bounce_light.rs` to pass
     `Some(...)`.
   - Add a GPU regression check in `path_tracing.rs` verifying:
     - `samples: None` keeps accumulating past `PATH_SAMPLES` (or past a small threshold across
       frames) until the viewpoint changes, without stopping;
     - two-level block summation across a `SUM_BLOCK` (4,096) boundary matches a single-pass /
       differently split run bit-for-bit on a tiny (e.g. 4×4) viewport so it stays fast (~<1 s).
   - Run `paths_traced_through_the_cornell_box_match_cycles` (including glass and plastic boxes) to
     confirm Cycles reference agreement holds with block summation.
4. **End-to-end check**:
   - Full `cargo gg gates` (fmt, all clippy feature/no-default-features combos, rustdoc `-D warnings`,
     workspace tests including GPU tests).

## Steps

1. **Structural (green)**: Change `gg_renderer::ViewMode::PathTraced` `samples` from `u32` to
   `Option<u32>` across `gg-renderer` (`view_mode.rs`, `decide.rs`, `frame.rs`, `trace.rs`, GPU
   tests) while keeping `gg-engine` passing `Some(gg_api::PATH_SAMPLES)`. Verify `cargo test -p
   gg-renderer -p gg-engine` passes.
2. **Behavioral (green)**:
   - Implement two-level block summation in `trace.rs` and `shaders/trace.slang`.
   - Switch `gg-engine`'s `api::ViewMode::PathTraced::renderer()` to `samples: None`.
   - Update docs (`gg-api`, `tools/gg`, `ARCHITECTURE.md`).
   - Add unit and GPU regression tests; watch each new check fail before its behavioral fix (or on
     revert) and pass after.
3. **Verification**: Run targeted GPU tests (including Cornell box glass/plastic against Cycles)
   and full `cargo gg gates`.

## Risks and rollback

- **VRAM**: Two-level block summation adds 16 B/px while `PathTraced` is active (+33 MiB at 1080p,
  +132 MiB at 4K). Bounded to path-traced frames only and freed when exiting Render mode.
- **Continuous GPU load while Render mode is toggled on**: The GPU stays busy at ~33 ms/frame while
  Render mode is active (by design — turning Render off stops tracing). Moving the camera or
  editing immediately drops to `<= 4` paths/frame so interactivity stays smooth.
- **Capture sample overshoot**: A fresh `gg capture --view-mode path_traced` may complete with
  slightly more than 1,024 samples (at most one extra 33 ms frame's worth of paths) instead of
  stopping at exactly 1,024. Existing capture tests and `TRACE_WAIT` (25 s) tolerate this cleanly.
- **Rollback**: Revert the commits; no persistent file format, scene schema, or asset changes.

## Observable changes

- Interactive `PathTraced` render mode (editor Render toggle and `gg viewport`) no longer stops at
  1,024 samples; it keeps refining frame by frame until the view or scene changes.
- `gg_renderer::ViewMode::PathTraced`'s `samples` field changes from `u32` to `Option<u32>`.
- `"path traced light"` transient graph buffer doubles from 16 B/px to 32 B/px while path tracing.
- No new dependencies, flags, settings, diagnostic codes, or wire schema changes.
