---
name: gg-art
description: "Making a GGEngine game's art with `gg art`: a look that sets its style, recipes that bake models into sprites, clips, tiles and backdrops, ground sets, SVG art, fonts, names and signs, and viewing it as a player will. Read before making or changing sprites, sheets, textures or words in the world."
---

# Making art

`gg art` needs no running game. `gg help art` holds every option.

## Pick a style

Choose one before drawing anything, and keep to it. Each has a look, a kit in the engine that needs no copying, and rules.
**Read a style's rules whole before making a piece in it.**

| Style | Looks like | Choose it for | Look | Kit | Rules |
|---|---|---|---|---|---|
| 1-bit | White 16×16 shapes on dark, read by their holes | Tiny games, roguelikes, jam games | None: `.px` | `uses: ["gg:onebit"]` | [onebit](styles/onebit.md) |
| Tiny | 16×16 pixel art in a thick dark line | Top-down adventures, hordes, towns | None: `.px` | `uses: ["gg:tiny"]` | [tiny](styles/tiny.md) |
| Flat | Clean 2D shapes, a light band on top | Platformers, puzzles, icons, UI | `flat` | `gg.flat`, `gg.flat.parts` | [flat](styles/flat.md) |
| Toys | Chunky 3D props in smooth ramps | Any 3D or baked 2D game, bright and friendly | `toy`, `toy_ground`, `toy_side` | `gg.toys` | [toys](styles/toys.md) |
| People | Big-headed toy people, and beasts | Who lives in the toys' world | `toy`, `toy_side` | `gg.people`, `gg.beasts` | [people](styles/people.md) |
| HD-2D | Pixel people in a lit 3D world of small blocks, as a miniature | Story games, villages, a mood of dusk or dawn | `hd2d` | `gg.diorama`, `gg.people.drawn`, `uses: ["gg:hd2d"]` | [hd2d](styles/hd2d.md) |
| Real | Ground as in a photograph | A 3D scene's ground textures | `real` | `gg.floor` | [real](styles/real.md) |

**A style of the game's own is a look, a module and a page**, and stands beside these:

1. The look, `looks/NAME.ron`: copy the nearest style's from `gg art look NAME`. Change the camera, the light,
   the `ink` and the `palette`. The palette's names are the kits' colors too, so `"red"`, `"skin"` or `"leaf"`
   there repaints toys, people, beasts and dioramas.
2. The module, `art/kit.luau`: functions that give this game's pieces, over a kit or `gg` alone.
   `require("./kit")` reads it. People keep the kit with another head, face and proportions:
   [people](styles/people.md#another-head-another-face) says how.
3. The page, `art/STYLE.md`: what each piece is measured by, in 5 to 10 rules with numbers, and one whole file
   to copy. Then every artist gets the look's name and that page.

Make one piece by all three, and hold it to a style's own as below, before the rest.

**Names, signs and any word in the world** have rules and fonts of their own, whatever the style:
[labels](styles/labels.md). Read them before placing a `Text`.

Hold each new piece to the style, by measure and beside pieces that are right:

```sh
gg art style NEW... --like DIR             # 4 or more: where they differ from theirs by more than chance
gg art compare NEW.png --to DIR            # beside the piece of its name: outline, color, what differs
gg art lineup NEW... --among DIR --out L.png   # unnamed pairs: ask a fresh agent which are new
```

## Pick the tool

| Art | Make it with |
|---|---|
| Anything with volume: characters, foes, props, buildings, trees, and ground that joins | A `.model` file, shapes in Luau: read the gg-model skill |
| Someone else's model | Its glTF file, in a recipe's `models` as it is. `gg art lint` says what the engine would read wrongly |
| Flat by nature: icons, UI marks, signs, tiles | A `.model` file drawn by `gg.flat`, in the look `flat` |
| Pixel art | Text, `art/NAME.px`, drawn by `gg art draw`: read the gg-pixel skill |
| Letters | A cut of the engine's own fonts, `fonts/NAME.font`: `(from: "gg:round")`. Read [labels](styles/labels.md). `gg art font` shows it. To draw a font of your own, `gg api gg_type::drawn` tells how: strokes of a pen, which the engine spaces and kerns |
| A pixel font of your own | Text, `fonts/NAME.font`: `(ascent: 5, descent: 1, gap: 1, spacing: 1, space: 2, glyphs: [(letters: "Hi", rows: ["#.# #", "#.# .", "### #"])])`, letters side by side a space apart, rows from the top |
| A light, a glow, a spark, fire | The engine: `Light`, `Tile::glow`, particles |

Never write a painter of your own from shapes in numpy. It gives flat cutouts without light, and
every fix the modeler and the baker already have must be found again.

## Order of work

1. **Set the look first**: the style's own, by name, or `looks/NAME.ron`, copied from `gg art look NAME` and changed. It's the
   game's camera, scale, `studio` light, `ink` lines and `palette`, and every sheet bakes in it.
2. **Make one piece**, the hero or the ground. View it, and fix the look until that piece is right.
3. **Then make the rest**, a recipe each, `art/NAME.art`. Several artists can work at once: give each
   its own recipes, the style, the finished look, and that first piece to match.
4. **View everything** before calling it done, on a capture of the game.

## The loop

```sh
gg art model art/hero.model --look dusk             # the model from all round, its clips, its faults
gg art build hero                                  # the recipe: bake it into the game's sheet, stamp
gg art view textures/hero --over capture.png --scale 0.5   # as a player sees it, and what's wrong
gg art status --check                              # fails if a recipe isn't fresh, or has a broken outline
```

A finished sheet's own PNGs may be trimmed to what shows, its poses packed side by side. Look at it
through `view`, and change it by its source or `gg art pixel`, which unpack it.

Read the PNG `view` names, every time. `bands` says what each part of it shows, and which way a clip faces
there. Its findings catch what's cut off, flat, jumpy, seamed, or lost against the capture. `gg art status`
tells a recipe's standing findings again, in `found`. Renaming a recipe's sheet keeps its asset IDs and removes
the old files. Ground baked straight down, or a PNG with `--repeats`, shows 3×3 and under a low sun, and its
findings say if it lacks fine contrast or relief, or if its repeat shows. These are yours to judge:

- Is the silhouette clear at the game's size, filled in black?
- Does it have 3 tones or more, where its style isn't fewer (1-bit has one, flat two), and one focal point, such
  as a face?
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
- **A prop is drawn once, from its front**: in a look with several directions, as `toy`, add
  `directions: Some(1), front: Some(-90.0)`.
- `rate: Some(12.0)` is the frames a second drawn of its clips. Several `models` share one sheet.
- `clips: ["idle", "walk", "run"]` bakes those alone, in that order, at `rate`. `idle@12` is drawn at 12
  frames a second, and `walk:4` as 4 frames in all. A body has over 20 clips, so always name those the game plays.
- **Draw what moves at 20 to 24 frames a second, idles too.** Under that, players see it step. A shaken flask, a
  lick or a glance needs all of them. Only a plain breath or a held pose may take 12, to save cells.
- A clip of your own needs as many poses a second as it's drawn at, or its quick parts are lost between them.
- `still: true` bakes a cell a model, its clips left out: a character on a sheet of props.
- `frame: Tile(1.0)` is for a ground's pieces, of `gg.ledge`, `gg.ground` and the like.
- `frame: Strip(METRES)` is a backdrop's layer, which repeats across. Give its noise `period = METRES`, and
  haze far layers toward the sky (`:hazed`). A model for it is a list, a little wider than the strip: a box of
  air at the back, faded to the horizon, then each ridge before the last, darker or lighter by a clear step.
- A 3D scene's ground texture is a `gg.floor` baked straight down at many pixels a metre, as in the look `real`, by
  `frame: Tile(1.0), directions: Some(1), shadow: false`. A text glTF beside the sheet names its PNGs. `height: true` in
  the look adds `NAME.height.png` for ground that's `per_pixel`.

A game shows a clip by name: `world.baked(sheet, "run")` gives its transform, sprite, flipbook and
`SheetClip`, whose `play("jump")` changes it.

**Name what a scene shows, by a `SheetClip`.** A cell's number shows other art once its sheet is laid out anew.
Still props, tiles and bullets have numbers all the same, so a build tells `sheet.moved` for each entry of a scene
or prefab it moved art from under, and where that art is now. Follow all of them before you go on: `gg art status
--check` fails until then. Numbers in scripts and code aren't checked, so search those for the sheet yourself.

**Put a `Gait` on what moves, and its character walks.** The character is the entity's own sprite or
a child's. It stands, walks, runs, jumps, falls and lands by the clips' names and faces the way it goes,
whatever moves it. `gg api Gait` has the names and rules.

- What flies plays `fly` as it goes and `hover` as it stays. A sheet without `walk` does by itself. A bat's or a
  dragon's has both, so set the gait's `flies`, and unset it as it lands.
- Its feet don't slide up to one and a half times the clip's own speed. For a game that goes faster, set
  the body's `walk` or `run`, or slow the game down.
- A view from above takes a look with 4 or 8 `directions`, and a side view one direction, which `Gait`
  mirrors to go left. In a 3D scene, set the gait's `y_up`.
- A clip the game plays, such as `play("slash")`, goes on to its end, and then it walks on.
- A colonist's `Worker` shows its work: put a `JobClip` naming a clip, such as `dig`, on the job. With a load,
  it plays `carry` and `hold`.
- A recipe for characters is apart from one for props: their clips and directions differ. From above, a village's has
  `look: "toy", clips: ["idle@12", "walk"], rate: Some(20.0)`. From the side, a hero's has `look: "toy_side", front:
  Some(-50.0), clips: ["idle@12", "walk", "run", "jump", "fall", "land"], rate: Some(20.0)`.

An SVG someone else made goes through VectorCraft, by a recipe's `craft`: `gg help art` has its steps.

## Rules

- Never drive the user's open Craft apps: `gg art craft` starts a headless one.
- Craft steps write under `{assets}`, which belongs to the build. They read original files through
  `{source_assets}`.
- Under `gg run`, a recipe builds as it or its sources change, and a sheet's playing clips go on.
- Check edited and unstamped outputs before using `--force`, which overwrites them. Restore a
  damaged stamp if possible. A concurrent edit still stops the build.
- The design: the engine's ARCHITECTURE.md, its Art section.
