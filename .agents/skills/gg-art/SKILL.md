---
name: gg-art
description: "Making a GGEngine game's art with `gg art`: a look that sets its style, models and rigs from Python in headless Blenders, sprites, clips, tiles and backdrops baked from them, SVG art, pixel art, and viewing it as a player will. Read before making or changing models, sprites, sheets or textures."
---

# Making art

`gg art` needs no running game. `gg help art` holds every option.

## Pick the tool

| Art | Make it with |
|---|---|
| Anything with volume: characters, foes, props, trees, tiles, hills | A Blender model from the kit, baked |
| Flat by nature: icons, UI marks, signs, simple effects | An SVG, exported by VectorCraft |
| Pixel art | Text, `art/NAME.px`, drawn by `gg art draw`: read the gg-pixel skill |
| A light, a glow, a spark, fire | The engine: `Light`, `Tile::glow`, particles |

Never write a painter of your own from shapes in numpy. It gives flat cutouts without light, and
every fix the kit and the baker already have must be found again.

## Order of work

1. **Set the look first.** `looks/NAME.ron` is the game's whole style: camera, scale, `studio` light,
   `ink` lines and `palette`. Start from `gg art look side` for a platformer, or `oblique` or `iso`.
   Every sheet bakes in it, so sheets made by different agents match.
2. **Make one piece**, the hero or the ground. View it, and fix the look until that piece is right.
3. **Then make the rest**, a recipe each, `art/NAME.art`. Several artists can work at once: give each
   its own recipes, the finished look, and that first piece to match.
4. **View everything** before calling it done, on a capture of the game.

## The loop

```sh
gg art run art/hero.py --args '{"assets":"."}'    # Python in a headless Blender, with `bpy` and `gg`
gg art build hero                                  # the recipe: script, lint, bake, stamp
gg art view textures/hero --over capture.png --scale 0.5   # as a player sees it, and what's wrong
gg art status --check                              # fails if any recipe isn't fresh
```

Read the PNG `view` names, every time. Its findings catch what's cut off, flat, faint, jumpy or
seamed. These are yours to judge:

- Is the silhouette clear at the game's size, filled in black?
- Does it have 3 tones or more, and one focal point, such as a face?
- Does it stand out from the backdrop, and does the backdrop stay behind?
- Does it stand on the ground, with nothing floating or cut?
- Does the clip have weight: a squash, a stretch, a pause?

After two rounds that don't help, change the shape or the look instead of details.

## Modeling

The kit's docs are in its files, `shape.py`, `rig.py` and `ledge.py`, in the folder
`gg art run --code 'result = gg.__path__[0]'` answers. Metres, +Z up, a model's front is -Y, its feet
on the origin.

```python
gg.empty()
wax = gg.Paint("#f6e2bc").fade(0.2, 0.5, "#c58f7e", flip=True).mottled(0.05)
body = gg.capsule((0, 0, 0.35), (0, 0, 0.65), 0.3, 0.27).blend(gg.torus((0, 0, 0.8), 0.22, 0.07), 0.1)
body = gg.solid("body", body, wax, gg.surface("wax", roughness=0.45))
eyes = gg.solid("eyes", gg.ellipsoid((0.1, -0.31, 0.56), (0.05, 0.03, 0.08)).mirrored(), "#21122b", step=0.006)
rig = gg.rig("hero", {"root": ((0, 0, 0), (0, 0, 0.8))})
for part in (body, eyes):
    gg.bind(part, rig, "root")
gg.clip(rig, "idle", 1.6, [(0, {}), (0.5, {"root": gg.pose(stretch=0.95)})])
gg.export_glb([rig, body, eyes], args["writes"][0])
```

- **Colors** are the `Paint`'s, by vertex: nothing needs a UV map or a bake. Layer `fade`, `mottled`,
  `patched`, `facing` and `where`, as one flat color looks unfinished.
- **Foliage** is `gg.leaves` over a darker solid. Grass is `gg.blades`.
- **A platformer's ground** is `gg.ledges`: 16 pieces for `Joins::Dual`, baked with `frame: Tile(1.0)`.
- **A backdrop's layer** is baked with `frame: Strip(METRES)`, which repeats across. Give its noise
  `period=METRES`. Haze far layers toward the sky (`hazed`), and leave out their ink.
- **A character** in a side view faces right with its face to the player at `front: Some(-60.0)`.
  Flip the sprite to face left.

## A recipe

```ron
(
    blender: Some((script: "hero.py", writes: ["art/.hero/hero.glb"])),
    bake: Some((models: ["art/.hero/hero.glb"], sheet: "textures/hero", look: "dusk",
                front: Some(-60.0), rate: Some(12.0))),
)
```

A game shows a clip by name: `world.baked(sheet, "run")` gives its transform, sprite, flipbook and
`SheetClip`, whose `play("jump")` changes it.

An SVG goes through VectorCraft, `craft: Some((app: "vectorcraft", steps: "star.json", writes:
["textures/star.png"], uses: ["star.svg"]))`, with these steps:

```json
[{"tool": "open_file", "args": {"path": "{art}/star.svg"}},
 {"tool": "export", "args": {"path": "{assets}/textures/star.png", "format": "png", "scale": 1}}]
```

## Rules

- Never drive the user's open Blender or Craft apps. Workers start from factory settings and an
  empty file, and run until `gg art down`. Stop those you start.
- Write to `args["writes"]` or under `args["assets"]` in Blender and `{assets}` in Craft. These
  paths belong to the build. Read original files through `args["source_assets"]` or
  `{source_assets}`. The look is `args["look"]`.
- Under `gg run`, a recipe builds as it or its sources change, and a sheet's playing clips go on.
- Check edited and unstamped outputs before using `--force`, which overwrites them. Restore a
  damaged stamp if possible. A concurrent edit still stops the build.
- The design: the engine's ARCHITECTURE.md, its Art section. Blender's traps that fail silently: the
  engine's `tools/blender/AGENTS.md`.
