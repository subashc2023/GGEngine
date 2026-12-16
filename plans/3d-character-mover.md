# 3D characters' own mover

Status: approved and implemented 2026-12-16: step 1 in 464d300a, steps 2 to 4 in the three
commits after 63dbb3cc. Their messages hold the numbers.

Decided while building:

- A plane within 8 degrees of one the move hit replaces it, where Quake skips it. Skipped, a walk
  onto a 5-degree ramp lost 72% of a tick at the fold.
- A steep slope's own surface isn't a plane of the list: it's clipped after the list. In the list,
  an 85-degree slope's surface replaced its vertical plane, and a walk climbed 2 cm a second.

## Goal

3D characters move by the engine's own mover, as 2D's do, so no quirk of rapier's controller
decides where a character goes. Done when:

- the 3D character tests pass unchanged, except the reference hashes kept by hand;
- new tests of corners, steep slopes and ceilings pass;
- the networked 3D server test fails 0 of 150 runs;
- the gates pass, and CI matches hashes on every platform.

## What the engine does now

- **rapier3d-f64 0.36.1's `KinematicCharacterController`** moves a 3D character
  ([dim3/character.rs](../crates/gg-sim/src/physics/dim3/character.rs)'s `move_character`).
  - `max_slope` sets both the climb and the slide angle.
  - Steps go up to `step_height`, needing 0.1 of room past the edge, never onto dynamic bodies.
  - It snaps to the ground up to `snap`.
  - The gap is 1% of the height, and the nudge off a surface 1e-4.
- **Two workarounds sit around it:**
  - A falling move casts twice: the walk, then the fall. On ground whose normal rounds to
    straight up, rapier drops the walk (its issue 1019, unfixed in any release).
  - `hold_moving` holds velocity-driven kinematic bodies still while characters move, rising by
    the nudge's speed. rapier's controller takes a hit body's motion into a move, which holds a
    character still against a still body.
- **Carrying and pushing by kinematic bodies is already ours.** These moves go through rapier's
  controller without stepping or snapping.
- **Dynamic bodies are pushed** by rapier's `solve_character_collision_impulses`, from the hits.
  It doesn't measure slopes.
- **2D has the engine's own `Mover`**
  ([dim2/character.rs](../crates/gg-sim/src/physics/dim2/character.rs), about 350 lines). It
  casts, slides, steps, snaps, checks the ground and depenetrates as rapier does, with unsigned
  slopes and without the walk-dropping bug. It also handles one-way colliders.
- **Still exposed after the split**, both unverified:
  - A rise into a ceiling while walking: a normal straight down may degenerate the same way.
  - Carried and pushed moves that hit ground beside the body that moves them.

## Options

| Option | For | Against |
|---|---|---|
| A. A 3D `Mover` beside 2D's, with the same structure, in its own code | Readable; each mover holds only its dimension's cases | Fixes cross between the two by hand, as now |
| B. One mover, generic over a trait of each dimension's parry types | One source | A trait drawn from two cases, about 10 methods a dimension, plus hooks for 2D's one-way colliders and 3D's corners |
| C. One source through `macro_rules!` | One source | Errors, docs and debugging point into a macro |
| D. Patch rapier under `[patch.crates-io]` with issue 1019's fix | Keeps rapier's controller | Vendors about 30,000 lines; keeps its other quirks, such as `hold_moving`'s cause |
| E. Jolt's `CharacterVirtual` | Solid; no such bug | Rust bindings at 0.3, an early work in progress; C++ and CMake; 3D only, so two physics engines |

**Pick: A.** The movers differ where the dimensions do: 3D has corners between walls, and 2D has
one-way colliders. A shared trait would abstract two cases with different hooks.

## The 3D mover

- **`struct Mover { climbs, step, snap }`**, 2D's without `drop`. `move_shape` casts up to 20
  times. At each hit, a wall it walks into tries `step_up`, and otherwise it slides.
- **`slide`** works by projecting onto planes, `v − n(v·n)`, with no normal crossed with up:
  - A slope too steep to climb counts as a vertical wall, with normal `level(n)` normalized, as
    Jolt does. A walk into it slides along it level and doesn't climb.
  - Down a gentle slope, without meaning to go down, it keeps the level part's projection onto
    the slope (2D's rule).
  - Otherwise it takes the projection onto the hit's plane, nudged off it.
  - `level(n)` near zero (`max_slope` 0 on flat ground) isn't a wall.
- **Corners:** if a slide goes into the last hit's plane, it slides along the crease, the two
  normals' cross product. Nearly parallel normals are skipped. A third plane stops it, as Quake's
  `PM_SlideMove` does.
- **`step_up`, snapping, `grounded` and `depenetrate`** work as 2D's do, in 3D types.
- **Hits stay `CharacterCollision`s**, so `touching` and the pushing of dynamic bodies stay
  rapier's.
- **Carried and pushed moves use `Mover::carried`**, without stepping or snapping.
- **The falling split goes.** `hold_moving` goes too if the tests stay green without it: its cause
  is rapier's controller.

## Interfaces

None public. `CharacterController3D`'s fields stay. Its docs that name rapier's controller change.
Those are reflected, so the Inspector's text changes.

## Tests

- The 26 3D character tests pass unchanged, including the straight-up normal and the downhill
  jump.
- New, in dim3/character.rs:
  - A character walking into the corner of two walls stays still there for 16 ticks.
  - One walking at an angle into a steep slope slides along it, level.
  - One jumping into a ceiling while walking keeps its walk.
  - One with `max_slope` 0 walks on flat ground.
- Changed: the course's and navigation's reference hashes. The showcase, sandbox and Shards
  hashes are checked with `GG_UPDATE_REFERENCES`.
- End to end:
  - 150 runs of `a_server_s_clients_come_to_its_3d_world`;
  - the tps and fps tests;
  - the gates;
  - CI on all platforms.
- Cost: 100 characters walking the course in release, timed before and after.

## Steps

1. The falling split, committed on its own (uncommitted now).
2. The new tests that pass against rapier's controller now, so the mover must keep them green.
3. The mover. Both a character's own moves and its carried and pushed moves use it. The split
   goes, the hashes are rewritten, and new tests that fail on rapier's controller are added.
   ARCHITECTURE.md's Physics, the module docs and DEFECTS.md's row on 2D and 3D drifting apart
   change with it.
4. `hold_moving` removed, in its own commit, if the tests stay green.

## Risks and rollback

- **Feel:** slides, steps and snaps may move characters by millimeters. The tps and fps demos'
  tests and a hand check of each would catch a change players feel.
- **Determinism:** the arithmetic is parry's, libm's and plain `f64`s, as 2D's is. CI's hashes
  check it on every platform.
- **Rollback:** revert step 3's and step 4's commits. The split's commit stands alone.
- **Size:** about 400 lines of mover and 200 of tests. `controller()` and most of the
  `rapier3d::control` imports go.
