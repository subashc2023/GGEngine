---
name: gg-art
description: "Making a GGEngine game's art with `gg art`: Python in headless Blenders, models baked into sprite sheets in a look, recipes, headless Craft apps, and pixel art. Read before making or changing models, sprites, sheets or textures."
---

# Making art

`gg art` needs no running game. `gg help art` holds every subcommand's options.

```sh
gg art run make.py --args '{"out":"rock.glb"}'   # Python in a headless Blender, with `bpy` and `gg`
gg art bake rock.glb --sheet rock --look oblique  # a model's sheets drawn in a look, and rock.sheet
gg art lint rock.glb                              # what in a model the engine or baker reads wrongly
gg art build                                      # rebuilds a game's stale recipes, art/*.art
gg art status --check                             # fails if any recipe isn't fresh
gg art craft photocraft run steps.json            # steps in a headless PhotoCraft, in the project
gg art pixel --sheet rock --colors 16             # a baked sheet made pixel art, kept exact
cargo run -p cook -- bake MODEL.glb target/prop   # in the engine's workspace: a sprite's sheets
```

- Never drive the user's open Blender or Craft apps. Workers start from factory settings and an
  empty file, and run until `gg art down`.
- A recipe, `art/NAME.art`, runs a script, bakes sheets, runs Craft steps and makes pixel art.
  `gg art status` says which are stale, and `gg art build` remakes them; under `gg run`, a recipe
  builds as it or its sources change. A save during a bake queues another check.
- Write to `args["writes"]` or under `args["assets"]` in Blender and `{assets}` in Craft. These
  paths belong to the build. Read original files through `args["source_assets"]` or `{source_assets}`.
- Check edited and unstamped outputs before using `--force`, which overwrites them. Restore a
  damaged stamp if possible. A concurrent edit still stops the build.
- Look at a bake's PNGs before using them: a sheet's colors, `.normal`, `.surface`, `.shadow`,
  `.glow` and `.tint` images. To check many, hand them to a subagent that reports what it saw.
- The design: the engine's ARCHITECTURE.md, its Art section. The Python a worker runs, and
  Blender's traps that fail silently: the engine's `tools/blender/AGENTS.md`.
