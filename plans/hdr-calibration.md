# HDR calibration

Status: approved and implemented (2026-12-13), uncommitted. Awaiting the user's eye on the focused,
fullscreen peak page.

## Progress and decisions

- Steps 1-5 done in one change. Open questions settled by my picks: option A; paper white's picture
  unchanged, help "Adjust until the white panel matches your desktop's white."; no HGIG note
  (player text explains no feature).
- Deviations from the interfaces below:
  - `DisplayLight` has no `full_frame`: nothing reads it.
  - `display_light()` returns `DisplayLight`, whose fields are each `Option`, not
    `Option<DisplayLight>`.
  - gg-gpu takes the display configuration from `windows` too, not `windows-sys`, which gg-gpu
    lacked.
  - macOS's `display_light` stays empty: `display_peak` already covers macOS.
  - The peak row shows only its nits. "450 nits (display 456)" wrapped the label onto two lines
    on the calibration page, and the slider already starts at the display's value.
  - The front end tells `Tells::Display` from a page's `Screen::shows_peak`, applied each frame in
    `surround`, so every way off the page tells `Peak` again.
- Found: DXGI says 390 nits for the PG32UCDM, not the EDID's 456; likely a Windows HDR Calibration
  profile (unverified). SDR white 240. A read takes 0.3 ms, 18 ms the first time.

## Goal

A first run's display calibration that gives the right peak on displays that tone-map by HDR
metadata, needs few manual steps, and sets the paper white from something better than "comfortable".

## What's wrong today

| Finding | Evidence |
|---|---|
| The peak logo never shows on the user's monitor (ASUS PG32UCDM) while the game is focused. It shows unfocused at 500 nits or less | The user's report |
| The display is told the slider's value as the content's peak: max luminance and MaxCLL = `peak` | `color_space.rs:57-69`, sent on every change (`swapchain.rs:192-199`, `frame.rs:1061-1065`) |
| A display that maps the declared peak onto its panel puts the logo, at that same value, on its clip point at every step. Unfocused, Windows composes the window and doesn't pass the game's metadata, which matches the report | Inference from the above. Which mapping this monitor uses is unverified |
| The slider started at 400 nits. The monitor's EDID declares 456 in its current mode (max frame average 265). So at most one step could show the logo even on a display that shows content 1:1 below its peak | `player_settings.rs:200`, the EDID read from the registry |
| The peak starts at 1,000 whatever the display | DEFECTS.md:138 |
| Paper white is "Adjust until the white panel is comfortable to look at" | `rows.rs:636` |
| The frame drop on the peak page doesn't reproduce: a fresh first run on the PG32UCDM holds 250 fps on every step at 1600x900, and 152 fps on every step at 4K fullscreen. Stepping the peak 30 times holds 153-157 fps | Release build, `gg status` frame counts. Not tested: focused fullscreen, where Windows passes the metadata to the monitor |

## Done before approval (small, no interface change)

- `PEAK` floor 400 → 200 nits, with a check that 300 now survives a read.
- The peak's help: "Raise until the logo just disappears." (HGIG's wording), apart from
  brightness's "barely visible".

User check: focused, fullscreen, the logo should show at 200-400 and go at about 450. If it never
shows, the monitor stretches whatever peak it's told onto its panel, and step 3 below is what fixes
it.

## Options for the display's own numbers on Windows

| Option | For | Against |
|---|---|---|
| A. DXGI `IDXGIOutput6::GetDesc1` (MaxLuminance, MaxFullFrameLuminance, MinLuminance) for the window's monitor, and `DisplayConfigGetDeviceInfo(DISPLAYCONFIG_SDR_WHITE_LEVEL)` | What Microsoft documents for HDR apps. Follows the EDID, and likely the Windows HDR Calibration app's profile (unverified) | COM through the `windows` crate in gg-gpu |
| B. Parse the EDID from the registry | No COM | Misses the calibration profile. Mapping a monitor to its registry key is fiddly |
| C. Read nothing; send 10,000 nits as metadata while the peak picture shows | No platform code | A display that tone-maps by metadata then compresses, and the logo never goes (DEFECTS.md:139) |

Pick: A. `windows` 0.62.2 is already in the build through cpal (`cargo tree -i windows@0.62.2`),
so gg-gpu adds it as a direct dependency at that version, with the `Win32_Graphics_Dxgi` and
`Win32_Graphics_Gdi` features. SDR white comes from `windows-sys`, already a dependency.

## The flow

| Step | Default | Picture | Help |
|---|---|---|---|
| HDR | Off, as now | As now | As now |
| Peak | The OS's MaxLuminance, else 1,000 | As now. While it shows, the display is told the OS's peak, not the slider's, so moving the slider doesn't move the display's mapping. Without an OS peak, as now | "Raise until the logo just disappears." The row shows the detected value: "450 nits (display 456)" |
| Paper white | Windows' SDR content brightness, else 203 | A menu card over the live scene: text, a button, a white panel | "Sets how bright menus and white areas look. Match your desktop's white." |
| Brightness | As now | As now | As now |

Reset to defaults returns the peak and paper white to the detected values.

Rejected:
- A full-frame peak step (HGIG's MaxFFTML): nothing uses it; the tonemapper rolls off to one peak.
- Paper white that follows Windows' slider live: needs a stored "follow" state. Seeding it is
  enough until someone asks.
- Skipping the peak step when the OS knows the peak: EDID values are often marketing numbers, so the
  player still confirms.

## Interfaces

```rust
// gg-gpu
/// What the OS says of the display a window is on, in nits. `None` where it says nothing.
pub struct DisplayLight {
    pub peak: Option<f32>,
    pub full_frame: Option<f32>,
    pub sdr_white: Option<f32>,
}
impl Swapchain { pub fn display_light(&self) -> Option<DisplayLight>; } // read in `check_display`
pub struct HdrLight { pub paper_white: f32, pub peak: f32, /** what the display is told */ pub told: f32 }

// gg-renderer
pub struct Hdr { pub paper_white: f32, pub peak: f32, pub tells: Tells }
/// What the display is told the frames' peak is.
pub enum Tells { /** `peak` */ Peak, /** its own, where the OS says, else `peak` */ Display }
impl Renderer { pub fn display_light(&self) -> Option<DisplayLight>; }

// gg-engine
impl Context { pub fn display_light(&self) -> Option<DisplayLight>; } // display_peak stays, macOS's
```

On macOS `display_light` comes from the EDR headroom gg-gpu reads today. Linux returns `None`.

## Tests

- gg-gpu unit: SDR white level to nits (`level / 1000 * 80`); `HdrLight::metadata` sends `told`.
- gg-renderer unit: `Tells::Display` tells the display light's peak, and `peak` without one.
- Front end bench (`front_end/screen/tests.rs`): with a faked display light, a first run seeds the
  peak and paper white from it; the peak step tells `Display` and leaving it tells `Peak`; Reset
  returns to the detected values.
- End to end: a windowed run logs the display light (`gpu.display_light`, peak 456 on the
  PG32UCDM). The user's eye on the focused, fullscreen peak page.

## Steps, each green

1. gg-gpu reads `DisplayLight` on Windows and logs it; nothing uses it yet.
2. `HdrLight::told` and `Tells`; everything tells `Peak`. No behavior change.
3. The peak step tells `Display`; the peak defaults to the OS's.
4. Paper white defaults to the SDR white level; its picture and help.
5. Docs: ARCHITECTURE's HDR section, DEFECTS.md rows 138-139 rewritten or removed.

## Risks and rollback

- Matching the Vulkan window's monitor to a DXGI output: by `MonitorFromWindow` against each output's
  `DXGI_OUTPUT_DESC1::Monitor`. A miss gives `None`, which is today's behavior.
- NVIDIA's handling of `vkSetHdrMetadataEXT` in independent flip is undocumented; the user's eye is
  the check.
- Rollback: revert the steps; settings files keep the same fields.

## Open questions

1. Approve option A (COM through `windows` in gg-gpu)?
2. The paper white's help text, and whether its picture should change at all.
3. A note on the peak page to turn on the display's game mode or HGIG?
