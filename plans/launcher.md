# Launcher

Status: approved and implemented (2026-12-13), committed (81f3ced2). A launcher process of its
own, below, approved 2026-12-13 and in progress.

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

## A launcher process of its own (approved 2026-12-13)

The user: "It should never be fullscreen, it should be a small borderless custom decorated window."
Then: "I definitely want a separate launcher that is like minimal right? And then clicking play
there will launch the actual game executable", "that size looks good, Go ahead and continue". This
replaces pick B above: the launcher is no longer a page in the game's window.

| Option | For | Against |
|---|---|---|
| The game's executable runs as its own launcher. Play starts it again with `--launched` | One executable to ship. The launcher has the game's theme, name and settings code | The executable shows twice in Task Manager while the game runs |
| A second executable per game, as Skyrim's and Hitman's | A file of its own to hook other things into, such as anti-cheat | Links the engine twice: double the build and ship size. `gg ship`, `gg run` and the cooker learn a second binary |
| One process: the game's window opens small and grows into the game at Play | No second start | Not what the user asked for |

Pick: the same executable. A second executable could later be a thin `main` over the same code.

How it works:

- A start is a launcher's when all of these hold (`App::launches`), decided once as the run
  starts:
  - The game has a launcher (`FrontEnd::launcher`), and the player keeps it on. The settings file
    is read early for it, as for the GPU.
  - The run opens on its menus, as a plain windowed run: no tool flag, `--headless`, `--restarted`
    or `--launched`.
- The launcher's run attaches no layer, so no world, scene, sound or mod of the game loads. It
  doesn't take the record of mods in play, which the game's run takes.
- Its window opens 960 by 600 logical pixels, fitted, centered on the monitor the game will open
  on. It has no decorations, doesn't resize or maximize, and keeps the OS's shadow on Windows.
  Alt+Enter does nothing there, and its own placement isn't kept.
- launcher.ui draws a title bar: the game's name, then Minimize and Close. A left press on the bar,
  off its buttons, moves the window (winit's `drag_window`).
- The window rows choose the game's window: its mode, display and size. They start from the kept
  placement and ask nothing of the launcher's window, so they ask no "Keep these settings?". The
  GPU row asks no "Restart now?".
- Play keeps the settings and the chosen placement, ends the launcher's run, then starts the
  executable again with the same arguments and `--launched`.
  - The launcher waits for the game and exits with its exit code. So a terminal, a script or Steam
    sees one run, and a development build's game logs to the same console.
  - Close and Quit end the launcher without the game.
- The game's run opens as the kept placement says, and as it does today without a launcher.
- Development builds do the same.

Interfaces (crate-private):

```rust
// args.rs: a flag every app shares, in `--help`
//   --launched   For the game its launcher starts: opens past the launcher
// lib.rs
impl App {
    /// Whether the run `args` asks for is the game's launcher, where the player `keeps` it on.
    fn launches(&self, args: &Args, keeps: bool) -> bool;
}
// front_end/mod.rs, a field of `Front`
/// In a launcher's run, the game's window as the player chooses it, and whether they chose Play.
pub(crate) launch: Option<Launch>,
// launch.rs, new
/// Starts the game from its launcher, with `args` and `--launched`, and waits for it.
pub(crate) fn play(args: &[OsString]) -> ExitCode;
// layer/window.rs
impl Window {
    /// Moves the window with the pointer while the button that pressed stays down.
    pub(crate) fn drag(&self);
    pub(crate) fn minimize(&self);
}
```

Removed: `Front::restarted`, and the launcher page's restart on another GPU. The game's run reads
the GPU as it starts.

Tests:

- `App::launches`, each condition (unit). It replaces the screen test of a run started again.
- The chosen window to and from the kept placement: fullscreen on the monitor by name, the windowed
  size in logical pixels by the monitor's scale (unit).
- Front end bench, in a launcher's run:
  - The window rows change the choice, ask nothing of the window and ask no question.
  - Play keeps the placement and quits as it plays; Close and Quit quit without.
  - A press on the bar asks for a drag, and one on a button doesn't.
- `--launched` parses (unit).
- E2E, release showcase, fresh first run on this PC:
  - The launcher's window is 1200 by 750 pixels at 125%, centered, its rectangle its client area,
    neither sizable nor maximizable. Its log loads no scene.
  - Play: a second process opens fullscreen on the monitor. The launcher waits, and exits with the
    game's code once the game quits.
  - Windowed and 1600 by 900 chosen: the game opens windowed at that size.
  - `--launched` alone opens the game without the launcher.
- The user's check: the look, and dragging the bar by hand. Posted input can't drive the OS's move
  loop.

Steps, each green:

1. `--launched`, `App::launches`, and the launcher's run: no layers, its small borderless window,
   and Play starting the game. The page in the game's window goes.
2. The window rows choosing the game's window.
3. The title bar: drag, Minimize, Close.
4. Docs: ARCHITECTURE.md's launcher, `FrontEnd::launcher`'s doc, PLAN.md.

Progress (2026-12-13): steps 1 to 4 done, uncommitted.

- `PlayerSettings::kept_gpu` became `kept_early`, which both early reads use. It's read only once
  every other condition of `App::launches` holds.
- `run_logged` ends `Ended::Plays` or `Ended::Code`, so the launcher shows no box of its own for
  the game's failure: the game shows its own.
- winit keeps `WS_CAPTION`'s bits on a window without decorations and draws no frame. The E2E
  checks that the window's rectangle is its client area instead.
- Not verified: a build without `dev`, which no package was cooked for. Its first launcher offers
  Fullscreen, through the same `App::opens_fullscreen` the unit test covers.

Risks and rollback:

- Two engine starts: the game shows about a second later than from the page.
- `drag_window` needs the press still held as it's called, so it's called from the press's event.
- Wayland lets no app place its window, so the launcher isn't centered there.
- Rollback: revert. Settings and placement files keep the same fields.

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
