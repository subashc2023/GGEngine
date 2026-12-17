# Resize stutter

Status: approved 2026-12-16 with both open questions' picks; implemented 2026-12-17.
The goal's p99 isn't met: see Results.

## Goal

Dragging a window's edge stops costing a swapchain rebuild every frame.

- On the RTX 4090 in release with V-Sync, a resize every 8 ms takes frames from ~8 to ~12 ms on
  average, and p99 from ~14 to ~26 ms (DEFECTS.md, Performance).
- `vkCreateSwapchainKHR` takes most of it: ~6 ms under FIFO, ~1.5 ms under MAILBOX.
- Done when frames during a scripted resize keep p99 within ~2 ms of a still window's, in release
  on this PC.

## What the driver does

Measured 2026-12-16: RTX 4090, driver 621.47, Windows 11, the debug sandbox under validation. A
scratch patch rebuilt at most every 500 ms while SetWindowPos resized the window every 8 ms for
1.2 s.

| Swapchain | Presents after the size changed | Rebuilds |
|---|---|---|
| No scaling | Every one `VK_ERROR_OUT_OF_DATE_KHR`, so it rebuilt each frame anyway, as today | 31 |
| `STRETCH` present scaling | Every one `VK_SUBOPTIMAL_KHR`; acquires succeed; none out of date | 4 |

- vulkaninfo: the 4090's Win32 surface offers `ONE_TO_ONE`, `ASPECT_RATIO_STRETCH` and `STRETCH`,
  every gravity, and scaled extents from 1 to 2^32−2, in every present mode.
- Validation, synchronization included, reported nothing for the stretched presents.
- Scaling alone isn't enough. Frames are laid out at the window's size: the view renders at
  `window.inner_size()`, while the UI pass takes the target's size. So the frame has to reach the
  old image whole.
- Correction, 2026-12-17: a capture said to show the frame cropped was itself cropped. The probe
  wasn't DPI-aware, so at 125% PrintWindow returned the window's top-left 80%. Captures by a
  DPI-aware probe show whole frames, before and after the change.
- Debug frame times were noisy, because the screen was locked: p99 34.8 ms with scaling, 44.9 ms
  without.

## Options

| Option | For | Against |
|---|---|---|
| A. Rebuild at most every few frames, without scaling | Smallest | NVIDIA on Windows fails every present after a size change as out of date (above), so it still rebuilds each frame |
| B. Present scaling. While the swapchain lags, frames draw at the window's size into a stand-in image, and a blit scales it into the swapchain's image | Only gg-gpu changes. The renderer, the engine, input and the UI stay as they are, and the frame keeps the window's aspect | An extra image while a resize lasts, and a blit a frame. The frame shows softer until the rebuild: scaled down, then up by the display |
| C. Present scaling. The renderer scales its last passes into the lagging image | No extra image or blit | The tonemap reads its source at each pixel's position (tonemap.slang), so shaders change. It spans the view, tonemap and UI passes |
| D. Present scaling. Frames render at the swapchain's size while it lags | Sharpest, with no blit and no render targets remade during a drag | gg-engine maps input, egui's screen and the dock from the window's size to the swapchain's. The game's aspect is off while it lags. The widest change |
| E. A rebuild a frame, made cheaper: create under MAILBOX, then switch to FIFO by swapchain maintenance's present modes | Tiny | Not measured whether creation's cost follows the first mode; at least 1.5 ms a frame still |

My pick: B.

## Design

- A swapchain **lags** while the window's size differs from its own, where it can:
  - the surface offers `STRETCH` for its present mode;
  - its images can take `TRANSFER_DST`;
  - its format can be a blit's source and destination, and a color attachment.

  Elsewhere it rebuilds at each size change, as today.
- Where it can lag, it's made with `VkSwapchainPresentScalingCreateInfoEXT` (`STRETCH`, gravity
  `MIN`) and `TRANSFER_DST` usage. Present fences already enable both extensions it needs (swapchain
  and surface maintenance). No new dependency.
- Support is read at each rebuild from `vkGetPhysicalDeviceSurfaceCapabilities2KHR`, with
  `VkSurfacePresentModeEXT` and `VkSurfacePresentScalingCapabilitiesEXT`.
- While it lags, `Swapchain::image` gives frames a **stand-in**: a color image of the swapchain's
  format, which frames draw into at the window's size. `ready_presents` blits it (linear filter)
  into the acquired image, then moves that image to `PRESENT_SRC`. The display stretches the old
  size back over the window.
- The stand-in grows in steps of 256 pixels a side, so a lag makes it one to three times, not
  every frame. Frames draw into its top left. The rebuild drops it, and frames retire it.
- A pure function decides when a lagging swapchain rebuilds: once the window's size has held
  100 ms, or the lag has lasted 500 ms. These are starting values; the end-to-end check tunes them.
- `VK_ERROR_OUT_OF_DATE_KHR` still rebuilds at once. `VK_SUBOPTIMAL_KHR` waits for that function
  while lagging, and rebuilds at once otherwise. A window of no area, a format or HDR change, and a
  V-Sync change work as today.
- The acquire semaphore's wait must cover the blit's stage, because the blit is the frame's first
  write to the acquired image. Synchronization validation checks it.
- Picks and captures read the stand-in at the window's size, so their coordinates stay the
  window's.

## Interfaces

The public API is unchanged. `Swapchain::resize`'s doc and the module's doc change. The swapchain
rebuilds once the window's size settles where the surface can stretch, and before the next frame
elsewhere.

Private, in gg-gpu's swapchain.rs:

As built (the plan's `enum Lag` with a `ColorImage` became the shapes below; see Implementation
decisions):

```rust
/// A swapchain lagging behind its window's size. `Swapchain::lag: Option<Box<Lag>>`.
struct Lag { since: Instant, changed: Instant, stand_in: StandIn }

/// An image of the swapchain's format that frames draw into, retired on drop.
struct StandIn { device: Arc<Device>, raw: vk::Image, view: vk::ImageView, /* … */ hazard: Hazard }

/// Whether a swapchain lagging for `lagged`, behind a window size that has held `held`, rebuilds.
fn rebuild_due(lagged: Duration, held: Duration) -> bool;

/// The stand-in's size for a window of `size`: each side up to the next multiple of 256, at most
/// `most`; `None` at 0 or past `most`.
fn stand_in_size(size: vk::Extent2D, most: [u32; 2]) -> Option<vk::Extent2D>;

impl Swapchain {
    /// The `image`th image as frames draw into it, its view and their size: the stand-in at the
    /// window's size while the swapchain lags.
    pub(crate) fn image(&self, image: u32) -> (vk::Image, vk::ImageView, vk::Extent2D);

    /// The blit that presenting image `image` needs first, from the stand-in's drawn rectangle
    /// into the image; `None` while it doesn't lag.
    pub(crate) fn stretch(&self, image: u32) -> Option<Stretch>;

    /// What the first use of the image frames draw into waits for: `Hazard::ACQUIRED`, or the
    /// stand-in's uses in the frame before.
    pub(crate) fn first_hazard(&self) -> Hazard;

    /// Keeps what a frame's uses of the stand-in left, for the next frame.
    pub(crate) fn keep_stand_in(&mut self, hazard: Hazard);
}
```

## Tests

- Kept: a unit test of `rebuild_due` and `stand_in_size` in swapchain.rs, beside its two. Held 99
  and 100 ms; lagged 499 and 500 ms; sides of 1, 256, 257, 4097 and `u32::MAX`, which saturates.
- Not kept: the end-to-end check below. gg-gpu has no window on Windows to test with, because
  winit is gg-engine's and gg-gpu's windowed tests use AppKit. CI's jobs have no display.
- The check that fails on revert: the scripted resize's rebuild count, and its capture mid-resize.

## End-to-end check

1. The release sandbox, with `--vsync` and without: SetWindowPos every 8 ms for 1.2 s. Three runs
   each of the old and new builds, alternating. Report rebuilds and frame p50, p99 and max from
   `engine.perf`. Done when p99 during the resize is within ~2 ms of a still window's.
2. The debug sandbox, the same resize: no validation message, and captures mid-resize show the
   whole frame, its title centered and its buttons at the right.
3. A real drag of an edge, with the real cursor and the screen unlocked.
4. The editor: its window and a torn-off panel's window resized by script, captured mid-resize.
5. `cargo test -p gg-engine --test frames -- --windowed`, with the mouse over its window
   (gg-engine's AGENTS.md).
6. `cargo gg gates`.

## Steps

0. A fix found while checking: present fences made with the swapchain's images (Implementation
   decisions).
1. Structural, with rebuilds as today: read the surface's scaling, and make swapchains with
   `STRETCH` scaling and `TRANSFER_DST` usage where they can lag. Gates.
2. The lag: `Lag`, the stand-in, the blit in `ready_presents`, `rebuild_due`, and the unit test.
   Gates and the end-to-end check. DEFECTS.md's resize entry goes, or names what's left.

Each step is its own commit.

## Risks and rollback

- A driver that reports out of date despite scaling rebuilds each frame, as today. AMD, Intel, Mesa
  and the Macs' drivers are unchecked. This PC's AMD iGPU runs only with your approval. A laptop
  session can check macOS.
- For up to 500 ms of a drag, the window shows a softer frame, stretched from the last size.
- The stand-in takes GPU memory only while a resize lasts. A 4K window takes ~71 MB in HDR's
  RGBA16F (3840×2304×8 B) and ~35 MB in 8 bits.
- With HDR10, the blit filters PQ-encoded values: a small error, only while lagging.
- Phase 10's Linux hand check of swapchains rebuilt as windows resize still stands.
- Rollback: revert the commits, and swapchains rebuild each frame again.

## Observable changes

- During a resize, the window shows frames stretched from the swapchain's last size. That lasts
  until the size holds 100 ms, or for 500 ms at most.
- At most ~3 rebuilds a second during a drag, against one a frame.
- Swapchain images take `TRANSFER_DST` usage where the surface offers it.
- A suboptimal acquire or present on a swapchain that stretches lags as a resize does, rather than
  rebuilding at once.
- Present fences are made as the swapchain is, not at each image's first present.

## Decided

1. A softer, stretched frame for up to 500 ms of a drag is acceptable, with 100 ms to settle.
2. For the real drag (check 3), I move the real cursor once, with the screen unlocked, when you say.

## Implementation decisions

- The stand-in is a private image type in swapchain.rs, not a `ColorImage`. `ColorImage` fixes its
  formats, and the stand-in takes the swapchain's (B8G8R8A8_SRGB here), which pipelines are made
  for. It takes no bindless slot.
- The lag's state is boxed (`Option<Box<Lag>>`). Inline, it grew `Swapchain` until gg-renderer's
  `Output` enum failed clippy's `large_enum_variant` (416 bytes against 129). It's made once a lag
  begins or its stand-in grows, never in a steady frame.
- The blit records under a debug label, "swapchain stretch", and `StandIn::new` has a zone.
- The stand-in keeps its hazard from frame to frame, as an offscreen target does. The next
  frame's first draw then waits for the last frame's blit. The blit waits for the acquire by the
  barrier from `Hazard::ACQUIRED`, which chains from the semaphore's wait at color attachment
  output. So the wait's stage didn't change, and synchronization validation passed.
- `stand_in_size` also caps sides at the device's most, and gives `None` past it or at 0. The
  swapchain then rebuilds, rather than failing with `gpu.image_too_large`.
- Suboptimal results mark the swapchain mismatched, as a resize does, not stale. A drag's rebuilt
  frames all presented suboptimal, because the window grew before the engine heard of it. Marking
  them stale rebuilt the next frame, and the lag never began (29 rebuilds in 1.2 s).
- Present fences are made with the swapchain's images, not at each image's first present. With
  stretching, NVIDIA's driver handed out only two of three images for hundreds of frames, so the
  third's first present, and its fence's `format!`ted name, came mid-run. The windowed frames
  check then failed in `Swapchain::present_fence` in 2 of 3 runs. This lands as a commit of its
  own, before step 1.

## Results

Measured 2026-12-17, RTX 4090, release sandbox (100,000 sprites), V-Sync, the screen locked. A
resize every 8 ms for 4.8 s, growing and shrinking. Runs alternated; only runs where no other
process took more than 15% of the machine are kept (another session's Blender ran at times).

| Build | Rebuilds | Frame p50 | p99 | Mean |
|---|---|---|---|---|
| Before | 235 | 7.7 ms | 25.3 ms | 10.5 ms |
| After (500 ms cap) | 10 | 8.2 ms | 19.4 ms | 9.2 ms |
| Scratch: 1 s cap | 5 | 8.3 ms | 20.2 ms | 9.4 ms |
| Scratch: no cap, rebuilt once settled | 1 | 8.3 ms | 21.5 ms | 9.4 ms |
| Still window | 0 | 6.9-7.2 ms | 10.5-11.0 ms | 7.0-7.4 ms |

- The goal, p99 within ~2 ms of a still window's, isn't met. Even one rebuild in 4.8 s leaves p99
  ~9 ms above it, so the rest of a resize's cost isn't the swapchain's. DEFECTS.md says so.
- A longer cap doesn't help, so the cap stays 500 ms.
- A rebuild took 6-13 ms; making a stand-in took at most 0.24 ms.
- Without V-Sync, runs were too loaded to compare.
- Debug, under validation with synchronization: no messages. Captures 30 ms into a held size,
  while the swapchain lagged, show whole frames: the sandbox's window, a torn-off panel's, and the
  editor's.
- The windowed frames check: 7 of 8 runs passed after the fence fix. HEAD passed 7 of 10. The
  failures are elsewhere: once painting the game UI's text, and three times in HEAD's map stage.
- The real drag, by the real cursor, of the debug sandbox's corner with V-Sync: 300 by 150 pixels
  out and back twice in 5.1 s.
  - 10 rebuilds, against 136 in 8.6 s from a drag before the change: one each ~520 ms while the
    corner moved, one 100 ms into a 150 ms hold, one 100 ms after the release.
  - 14 stand-ins, one to three a lag. No validation message. Worst frame 32.7 ms, against 51 ms.
  - Captures mid-lag and just after a rebuild show whole frames.
- Not checked: drivers other than NVIDIA's on Windows.
