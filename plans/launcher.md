# Launcher

Status: approved and implemented (2026-12-13), uncommitted. Awaiting the user's look at it.

## Progress and decisions

The user said "go ahead" without answering the open questions, so my recommendations hold:

1. B: a page in the game's own window.
2. "Input device" is the button prompts: Auto, Xbox, PlayStation, Nintendo.
3. Exclusive fullscreen stays deferred.
4. Every start until "Show launcher" is turned off. Shift is dropped: event.rs drops winit's made-up
   presses of keys held as the window gains focus, and the Settings row brings it back.

How it's built:

- A stage of its own, `Stage::Launch`, before `Boot`. The world behind is veiled black, so the
  game's start scene never shows and the keep-or-revert question shows over black too.
- The page reuses the settings page's code (`Settings`) on a curated tab, `Tab::Launch`, with a
  file of its own (`launcher.ui`): the game's title, the rows, the panel, Play and Quit.
- Every new row is in Settings too, so the launcher is never the only way to a setting.
- Speakers are kept by cpal 0.18's device ID, which is stable across runs and tells two devices of
  one name apart. The rows show the name.
- GPU: kept by name, applied at the next start, read from the settings file before the renderer
  opens (`GpuChoice::Preferred`). Settings asks "Restart now?"; the launcher's Play restarts. The
  restart reuses the hang restart's `hang::Again` with `--restarted`, which also skips the launcher.
  A saved GPU that no longer qualifies falls back to the engine's pick (`gpu.missing`). `--gpu`
  wins and locks the row.
- The GPU row offers only GPUs of the best kind present (the user's answer: hide integrated GPUs
  beside a discrete one). A saved GPU outside that list falls back the same way. On this PC the
  row shows the RTX 4090 alone, locked.
- Sound off silences the main bus and keeps the volumes. Button prompts override the pad's kind in
  `Context::input_device`.
- Custom: `PlayerSettings::custom` keeps the player's own graphics as a preset is picked or reset
  over them. The presets became the public `Graphics` type that field holds.
- The world behind the launcher holds, so its sounds don't play under it, and its veil stays up
  until the boot's curtain is down.

Deviations from the plan:

- The rows' list isn't a new shared structure: the launcher wraps `Settings` on `Tab::Launch`.
- The launcher has no group headings, so its ten rows fit in a 900-pixel view without scrolling.
- `Context::speakers` and the GPUs aren't public: only the front end reads them.
- Shift at start, a render API and VR are deferred (PLAN.md).

Not verified: the restart on another GPU. This PC's only other GPU is the AMD iGPU, which isn't
offered and isn't to run without the user's approval. The unit tests cover the question and the
choice; the E2E covered the saved GPU's early read and its fallback.

## Goal

Before the game starts, a player picks: resolution and window mode, V-Sync, sound on or off, the
speakers, the input device, the GPU, and a graphics preset, with Custom as their own saved
configuration (the user's list, after War Thunder's launcher).

## What exists

| Want | Today |
|---|---|
| Window mode, monitor, resolution | Settings rows, applied live with a keep-or-revert question. Borderless only: exclusive fullscreen and its resolutions are deferred (PLAN.md:290). Fullscreen uses the monitor's size |
| V-Sync | Settings row, live |
| Sound on/off | Volumes only; no mute |
| Speakers | None. cpal opens the default device and follows it when it changes (`audio/output.rs:171-197`). cpal can list devices |
| Input device | None. gilrs pads are numbered by connection order; prompts follow the last device used |
| Render API | Vulkan only, by design: one backend, no abstraction layer (ARCHITECTURE.md:3328). macOS runs it on Metal through KosmicKrisp |
| VR | None: no OpenXR, no plan entry |
| GPU | Only `--gpu NAME`; fixed for the process |
| Preset with Custom | Four presets. "Custom" shows when values match none, and can't be picked back (`rows.rs:955-986`) |
| First-run questions | The First page, then Calibrate on HDR displays (`first.rs`) |

Every setting but the GPU applies live, so most of a launcher already exists as Settings rows.

## Options

| Option | For | Against |
|---|---|---|
| A. A separate launcher window before the game's, in its own process | Looks like War Thunder's; can pick the GPU before the device exists | A second UI for the same settings; a second start; launchers are widely disliked, and Steam and consoles skip them |
| B. A launcher page in the game's own window, before the logos, reusing the Settings rows. Play applies them and goes on. A GPU change restarts the process with it (the engine already restarts itself once, `lib.rs:1348`) | One UI and one settings file; works with a pad; no second window | Opens at the last window size, then goes fullscreen on Play |
| C. No launcher: add the missing rows to Settings and the First page | Least code | Not what was asked |

Pick: B, opt-in per game (`FrontEnd::launcher()`); the showcase opts in.

- It shows on every start until "Show at start" is turned off, and again while Shift is held at start.
- Render API: not offered, because there is one. VR: not offered until the engine has XR. A toggle
  that does nothing would mislead players.

## Rows

| Row | Shape | New | Applies |
|---|---|---|---|
| Window mode, Monitor, Resolution | as in Settings | no | live |
| V-Sync | toggle | no | live |
| Graphics preset | choice, with Custom | Custom becomes pickable | live |
| Sound | toggle | `sound: bool` | live; volumes kept |
| Speakers | choice: "System default", then each output device | `speakers: Option<String>` | live, on the sound thread |
| Controller | choice | open question 2 | live |
| GPU | choice of the Vulkan devices that qualify | `gpu: Option<String>` | restart; `--gpu` wins |
| Show at start | toggle | `launcher: bool` | next start |

Custom: picking a preset after changing a graphics value keeps those values as `custom`, so Custom
stays in the list and picks them back.

## Interfaces

```rust
impl FrontEnd { pub fn launcher(self) -> Self; }
// PlayerSettings: new fields, serde defaults, so older files read
pub sound: bool,               // true
pub speakers: Option<String>,  // None: the system's default
pub gpu: Option<String>,       // None: the engine's pick
pub custom: Option<Graphics>,  // the player's own graphics values
pub launcher: bool,            // true
impl Context {
    pub fn speakers(&self) -> &[String];  // listed on the sound thread as devices change
    pub fn gpus(&self) -> &[String];      // the devices that qualify, from gg-gpu's candidates
}
```

A missing named device (speakers unplugged, GPU removed) falls back to the default with a warning
code (`audio.speakers_missing`, `gpu.missing`), and the setting stays for when it's back.

## Tests

- Settings: an old file reads with the new defaults; the new fields round-trip.
- Speakers: picking by name, the fallback, and two devices of one name (pure function over names).
- GPU: the saved name picks as `--gpu` does; the flag wins.
- Front end bench: Play goes on to the logos; Show at start off skips the page; Custom survives
  picking a preset and picks back.
- End to end: the showcase built without `dev` shows the launcher, and a GPU change restarts it on
  the other GPU (its log's `GPU selected`). Not on the AMD iGPU without the user's approval.

## Steps, each green

1. Settings rows shared by a list both pages build from (structural).
2. Custom kept and pickable.
3. Sound toggle.
4. Speakers.
5. GPU, with the restart.
6. The launcher page, `FrontEnd::launcher`, the showcase opting in.
7. Docs: ARCHITECTURE's front end, PLAN.md.

## Risks and rollback

- Output devices by name: Windows renames them with drivers; the fallback covers it.
- A GPU that fails at start after a change: the next start ignores a saved GPU that failed, and says
  so.
- Rollback: revert; the new settings fields are ignored by older builds.

## Open questions

1. B (a page in the game's window), or a separate launcher window (A)?
2. "Input device": which pad is player 1 when several are connected, or which prompts to show
   (Keyboard, Xbox, PlayStation, Nintendo)? Recommendation: prompts, because the engine already
   tracks the pad's kind; leave pads as they are.
3. Exclusive fullscreen with its own resolutions, now or still deferred?
4. Every start, or first run only (and Shift)?
