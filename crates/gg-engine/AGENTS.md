# gg-engine

Rules for work in gg-engine, beside the workspace's [AGENTS.md](../../AGENTS.md).

## The world

The ECS, reflection and the world's state are [gg-world](../gg-world/src/lib.rs)'s. The crate's
root imports gg-world's modules, so `crate::ecs`, `crate::transform` and the rest name them here.

- gg-world names nothing of gg-engine, so code that needs a layer, the window, sound, physics or
  scripts stays here. So does a test of the world that needs them, in `src/world_tests`.
- What gg-engine's tests need of the world's internals is behind gg-world's `testing`, which
  gg-engine's dev-dependency and its `dev` turn on. The unit tests count allocations through
  gg-world's `Counting`, the global allocator gg-engine's root installs for them.

## Allocations

Steady-state frames don't allocate. Two tests check it:

- `ticks`: ticks on every thread, entities coming and going, animation and navigation stepping. Not
  physics, which allocates as contacts come and go.
- The GPU test `frames`: headless frames of an app without development UI (egui allocates), drawing
  a game's UI from its file.

After changing the windowed loop, run `cargo test -p gg-engine --test frames -- --windowed` without
`dev`, `tracy` or a gamepad, with the mouse over its window. gilrs allocates as it reads a pad,
winit for each key on Windows, and Tracy's client as it records.
