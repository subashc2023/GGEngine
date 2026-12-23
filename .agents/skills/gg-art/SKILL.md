---
name: gg-art
description: "Making a GGEngine game's art with `gg art`: a look that sets its style, recipes that bake models into sprites, clips, tiles and backdrops, ground sets, SVG art, and viewing it as a player will. Read before making or changing sprites, sheets or textures."
---

# Making art

`gg art` needs no running game. `gg help art` holds every option.

## Pick the tool

| Art | Make it with |
|---|---|
| Anything with volume: characters, foes, props, buildings, trees, and ground that joins | A `.model` file, shapes in Luau: read the gg-model skill |
| Someone else's model | Its glTF file, in a recipe's `models` as it is. `gg art lint` says what the engine would read wrongly |
| Flat by nature: icons, UI marks, signs, simple effects | An SVG, exported by VectorCraft |
| Pixel art | Text, `art/NAME.px`, drawn by `gg art draw`: read the gg-pixel skill |
| A light, a glow, a spark, fire | The engine: `Light`, `Tile::glow`, particles |

Never write a painter of your own from shapes in numpy. It gives flat cutouts without light, and
every fix the modeler and the baker already have must be found again.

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
gg art model art/hero.model --look dusk             # the model from all round, its clips, its faults
gg art build hero                                  # the recipe: bake it into the game's sheet, stamp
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

## A recipe

`art/hero.art` bakes `art/hero.model`:

```ron
(bake: Some((models: ["hero.model"], sheet: "textures/hero", look: "dusk", front: Some(-60.0))))
```

- `front` is where a character faces: `Some(-60.0)` faces right with its face to the player, for a side
  view. Flip the sprite to face left. A look with several `directions` turns it round instead.
- `rate: Some(12.0)` is the frames a second drawn of its clips. Several `models` share one sheet.
- `clips: ["idle@6", "walk", "run"]` bakes those alone, in that order. `idle@6` is drawn at 6 frames a
  second: a slow breath looks the same in a third of the cells. A body has over 20 clips, so always
  name those the game plays.
- `still: true` bakes a cell a model, its clips left out: a character on a sheet of props.
- `frame: Tile(1.0)` is for a ground's pieces, of `gg.ledge`, `gg.ground` and the like.
- `frame: Strip(METRES)` is a backdrop's layer, which repeats across. Give its noise `period = METRES`, and
  haze far layers toward the sky (`:hazed`). A model for it is a little wider than the strip, its parts
  apart in a list, as `games/showcase/art/climb/sky.model`.
- A 3D scene's ground texture is a `gg.floor` baked straight down at many pixels a metre, as
  `games/showcase/art/world_ground.art`. A text glTF beside the sheet names its PNGs.

A game shows a clip by name: `world.baked(sheet, "run")` gives its transform, sprite, flipbook and
`SheetClip`, whose `play("jump")` changes it.

**Put a `Gait` on what moves, and its character walks.** The character is the entity's own sprite or
a child's. It stands, walks, runs, jumps, falls and lands by the clips' names and faces the way it goes,
whatever moves it. `gg api Gait` has the names and rules.

- Its feet don't slide up to one and a half times the clip's own speed. For a game that goes faster, set
  the body's `walk` or `run`, or slow the game down.
- A view from above takes a look with 4 or 8 `directions`, and a side view one direction, which `Gait`
  mirrors to go left.
- A clip the game plays, such as `play("slash")`, goes on to its end, and then it walks on.
- A colonist's `Worker` shows its work: put a `JobClip` naming a clip, such as `dig`, on the job. With a load,
  it plays `carry` and `hold`.
- A recipe for characters is apart from one for props: their clips and directions differ.
  `games/showcase/art/villagers.art` and `climb_actor.art` are examples.

An SVG goes through VectorCraft, `craft: Some((app: "vectorcraft", steps: "star.json", writes:
["textures/star.png"], uses: ["star.svg"]))`, with these steps:

```json
[{"tool": "open_file", "args": {"path": "{art}/star.svg"}},
 {"tool": "export", "args": {"path": "{assets}/textures/star.png", "format": "png", "scale": 1}}]
```

## Rules

- Never drive the user's open Craft apps: `gg art craft` starts a headless one.
- Craft steps write under `{assets}`, which belongs to the build. They read original files through
  `{source_assets}`.
- Under `gg run`, a recipe builds as it or its sources change, and a sheet's playing clips go on.
- Check edited and unstamped outputs before using `--force`, which overwrites them. Restore a
  damaged stamp if possible. A concurrent edit still stops the build.
- The design: the engine's ARCHITECTURE.md, its Art section.
