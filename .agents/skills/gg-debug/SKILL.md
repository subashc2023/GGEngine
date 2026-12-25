---
name: gg-debug
description: Finding why a GGEngine game misbehaves, and measuring it. Read before digging into its logs, frame times or memory, debug overlays, how a frame was drawn (captures, view modes, `pixel`), a desync, or a replay.
---

# Debugging and measuring a game

- **Logs.** Each run writes a JSON log and logs its path as it starts. Filter on `level`, `code` or
  `vuid`. While it runs: `gg logs --follow` and `gg status`. The apps' `--help` covers `RUST_LOG`.
- **A run's performance.** A run that doesn't end in an error logs `engine.perf`: frame times,
  where they went, and memory. To compare builds, run release builds headless for the same number
  of frames.
- **The machine.** Before blaming the game for slow or uneven frames, check `engine.system`, which
  each run logs as it starts and ends, or `gg system` while it runs: the CPUs' load, the busiest
  other processes, the battery and low-power mode, and heat. Compare only runs whose machine was
  alike.
- **Debug overlays** (`App::debug_overlays`). The key below Esc opens their bar, and
  `gg overlays --on colliders,velocities` turns them on. A capture shows world overlays, which
  draw lines. It doesn't show stats and panels, which are UI.
- **Live frame times.** `gg status` gives the last second's under `frame_times`: a frame's mean
  time, the GPU's, and the GPU's by stage (shadows, reflections, shading and so on). On screen, a
  game's FPS and Frame overlays, or the Performance panel; in the editor, the game's first.
- **A GPU that hangs.** The log's `gpu.slow_wait` comes 5 s into a wait, and then `gpu.hang` or
  `gpu.device_lost`. Each names the pass the GPU was in, or on a Mac the first and last of the few
  it may have been in.
- **Frame caps.** `--max-fps N` or `--vsync` caps frames; at 2 to 10 fps you can watch frame by
  frame. A drawn title bar's gear limits the frame rate. The editor's gear limits its own and the
  game's (the viewport's `max_fps`), and sets the game's render scale (the viewport's
  `render_scale`).
- **How a frame is made.** `gg capture --view-mode` shows one part of the shading or one image the
  frame makes; `gg help capture` says how each reads. `gg pixel` reads the numbers shading took
  and made at one pixel, and `gg pick` names the entity there. A capture to a `.pfm` holds the light
  as floats. Tracy and RenderDoc: the engine's
  `crates/gg-renderer/AGENTS.md`.
- **The simulation.** `--record`, `--replay`, `--dump` and `--sync-test`. For a slow link, `--link`.
- **Luau scripts.** `gg debug` sets a script's breakpoints by path and line, and reads the stack's
  locals. While a script has stopped, the game waits inside its tick.
