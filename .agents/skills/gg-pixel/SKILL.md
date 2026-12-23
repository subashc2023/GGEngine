---
name: gg-pixel
description: "Making a GGEngine game's pixel art as text: characters, foes, items, effects, tiles and their animations in `.px` files, drawn and checked by `gg art draw`. Read before making or changing pixel art."
---

# Pixel art

You draw pixel art by writing it: a `.px` file holds a palette, small pictures in rows of letters,
and frames that place them. `gg art draw` draws it, enlarges it with rulers, and says which of pixel
art's rules it breaks, by part, row and column. It takes under a second.

## The loop

```sh
gg art draw art/hero.px --over capture.png    # read the PNG it names as `view`, and its `findings`
gg art build hero                             # once it's good: the recipe writes the game's sheet
```

1. **Pick a style first**, by the gg-art skill: `uses: ["gg:tiny"]`, `["gg:onebit"]` or `["gg:hd2d"]` gives its colors, and tiny's a person's parts.
   Read its rules, and follow them over this page.
2. Write the largest shape and its palette. Draw it and look.
3. Fix the silhouette first, then the shading, then the face. Then animate.
4. Read the view after every change. Trust what you see over what you meant.
5. Fix each finding, or know why it's right to leave it. `px.unlined`, an outline cut off at the
   frame's edge, and `px.corners` are never right to leave: `gg art status --check` fails for them.

`art/hero.art` is `(draw: [(file: "hero.px", sheet: "textures/hero")])`. Under `gg run`, saving the
`.px` redraws it in the running game. The game shows a clip or frame by name:
`world.baked(texture, "run")`. A `Gait` on what moves plays `idle`, `walk`, `run`, `jump` and `fall` by
itself. Draw a character facing right, and it's mirrored to go left. Give a walk its `speed`, the metres
a second its feet go at, as `"walk": (rate: 10, speed: 1.5, frames: [...])`, or they slide.

## The file

```ron
(
    pixels_per_metre: 16,           // or `look: "NAME"`, whose palette names colors too
    size: (16, 16),                 // every frame's
    palette: {
        'k': "#2a1636",
        'd': "#4c9a6a", 'l': "#a5d66f",
        'r': "#a33b50",
        'W': "#fff8e0",
    },
    ramps: ["dl"],                  // shades of one material, dark to light
    accents: "W",                   // colors that may be a single pixel
    outline: (key: 'k'),            // drawn round every frame for you; don't draw it yourself
    parts: {
        "body": "
            . d l l l l d .
            d l l l l l l d
            l l l l l l l l
            l l l l l l l l
            d d d d d d d d
            . d d d d d d .
        ",
        "face": "k . k\nk . k\n. W .",
    },
    frames: {                       // the farthest back first; `at` is a part's top left
        "stand": [
            (fill: 'r', at: (3, 13), size: (3, 1), pair: true),
            (part: "body", at: (4, 7)), (part: "face", at: (7, 9)),
        ],
        "squash": [
            (fill: 'r', at: (3, 13), size: (3, 1), pair: true),
            (part: "body", at: (4, 8)), (part: "face", at: (7, 10)),
        ],
    },
    clips: {                        // a frame named twice is held twice as long
        "idle": (rate: 5, frames: ["stand", "stand", "squash", "squash"]),
    },
)
```

- `.` is clear. Spaces don't count, so put one between pixels: rows line up and are easy to count.
- Counting starts at 0, from the top left.
- `(fill: 't')` is a layer that covers the frame. With `at` and `size` it's a box, and it takes the
  [areas and copies](#patterns-and-large-pictures) below.
- `(frame: "villager")` lays a frame from above it in the file, without its outline. Lay a new hat and
  chest over it for the next villager.
- A layer also takes `swap: {'l': 'm'}` to recolor it, `flip: Across`, and `pair: true` to draw it again
  mirrored across the middle. `edge: 'd'` lines it where it covers what's behind, as an arm on a body.
- `lined: true` draws the frame's own outline round a layer inside a shape: a door or a window in a
  wall. Never build that line from fills, whose corners come out uneven.
- `(clear: "eyes", at: (5, 4))` cuts a part's shape out of what's below, so one body takes many faces.
- `outline: (key: 'k', wide: 2, open: Down)` is 2 wide, with none under what stands on the frame's
  bottom. Leave the line's width clear at the other sides. `own: {"boulder": 's'}` in it gives a frame
  a line of its own color, and `hangs: ["stairs"]` one with none above it, under a wall's foot.
- `uses: ["kit.px"]` takes the palette, ramps, accents and parts of a file beside this one, under its
  own. Keep a game's few colors and shared ramps in one.
- A frame that no clip plays is a still of the sheet, by its name. A sheet of items has a frame each and
  no `clips`.
- The sprite stands on its bottom middle. `pivot: (X, Y)` moves that point.
- The sheet has a gutter of 1 pixel round each frame. In a scene, a still's `rect` leaves it out, from
  `(left + 1) / sheet` to `(left + 1 + frame) / sheet`, and its `scale` is the frame's pixels over
  `pixels_per_metre`. A `SheetClip` does both by itself. A `Flipbook` alone shows the gutter, so its
  scale takes in 2 pixels more. The gutter is clear round what has an `outline`, and repeats the edge
  of what hasn't.

## Patterns and large pictures

A wall, a roof or a whole backdrop is a few parts repeated, never a list of hundreds of fills. A part
can be a list of layers, and one `size` covers an area with copies of it:

```ron
(
    pixels_per_metre: 16, size: (64, 40),
    palette: {
        '0': "#191829", '2': "#34344f", '3': "#4b4a78", 'n': "#262b44", 'i': "#5f8fb0",
        'k': "#3f2631", 'b': "#763b36", 'w': "#bd6c4a",
    },
    parts: {
        "brick": [(fill: '0', size: (12, 6)), (fill: '2', size: (11, 5)), (fill: '3', size: (11, 1))],
        "long": [(fill: '0', size: (16, 6)), (fill: '2', size: (15, 5)), (fill: '3', size: (15, 1))],
        "window": [
            (fill: 'n', size: (18, 18), round: true),
            (fill: 'i', at: (2, 2), size: (14, 14), round: true),
            (fill: 'n', points: [(8, 0), (8, 17)], wide: 2), (fill: 'n', points: [(0, 8), (17, 8)], wide: 2),
        ],
        "plank": "w\nb\nb",                                      // a slice of it, to repeat
    },
    frames: {
        "wall": [
            (part: ["brick", "brick", "long"], size: (64, 40), shift: 5, seed: 1),
            (part: "window", at: (7, 9), times: (2, 1), step: (32, 0), edge: '0'),
            (part: "plank", at: (4, 32), size: (56, 3), edge: 'k'),
        ],
    },
)
```

- **An area** is a `size`, a `size` with `round: true` for its ellipse, or `points`: a shape's corners,
  or with `wide` a line through them. A `fill` colors it, and `(fill: '.')` cuts it out. A part
  repeats over it, cut at its edge.
- **Copies** are `times: (ACROSS, DOWN)`, a `step` apart. `shift` moves every other row, as bricks lie.
- **A list of parts** gives each copy one of them by chance. Name one twice to see it twice as often.
  `jitter: (3, 2)` strays each by up to 3 across and 2 down. Try a few `seed`s and keep the best.
- **Lay a big picture** the farthest thing first, under a comment for each group. Cut a wall's
  openings out with `'.'`, over what's seen through them.

`games/showcase/art/sand/cave.px` in the engine is a cave of 512×256 made so.

## Drawing well

- **Size.** Pick one `pixels_per_metre` for the whole game, 16 to 32, and keep it. Work out each
  thing's pixels from its metres first: at 16, a knee-high flower is 8.
- **Silhouette.** Recognizable filled in black. Big simple masses, and nothing one pixel thick.
- **What makes it that thing.** Before drawing, name the 2 or 3 parts it's known by, such as a
  beetle's feelers, split shell and separate head. Give each its own part and its own ramp. One mass
  of one ramp reads as a blob.
- **Clusters.** Shades lie in patches with a clean border. Never scatter single pixels for texture.
- **Curves** step evenly: runs of 1, 1, 2, 3, 5 pixels, never 4, 1, 4, 5.

The rest depends on size. Unless the style says otherwise:

| | 16 pixels tall | 24 and up |
|---|---|---|
| Shades of a material | 2, rarely 3 | 3 or 4, darks toward blue or purple, lights toward yellow |
| Light | From above: light top, darker front, level borders | From the upper left, with a diagonal border |
| Rounding | A light top's two ends one shade darker | Patches of 3 or more, not a rim all round |
| Single pixels | 2 to 5: corners, eyes, a knot, a leaf | A glint |
| Eye | 1×2, dark | 2×3, dark with a light pixel |
| Head | Half the height | A third |

At 16 pixels, with a line 2 wide:

- **An item** is one object, upright and centered, 4 to 8 colored pixels wide and 6 to 12 tall, with the
  line all round. It has 2 or 3 parts, each its own material. A key is a ring 6 wide round a dark
  hole, a shaft 2 wide and two teeth.
- **A prop** shows its top and its front, and stands on row 15. A chest is a fill of 12×5 in the light
  shade over one of 12×7 a shade darker, its bottom row darkest. Then what names it: a dark row under
  the lid and a lock of 2×3.
- **A tree** is a crown 12 wide, half drawn and `pair`ed, over a trunk 2 wide. It's the light green, with
  the dark one on its lowest 2 to 4 rows, climbing a pixel at the sides. Add a 2×2 of dark in the
  light, a pair of light in the dark, and 2 or 3 single leaves.

## Animating

Move parts by a pixel or two, and draw a new part only where a shape changes.

| Clip | Frames |
|---|---|
| Idle | 2: the body and face 1 lower in the second, feet still. 3 to 5 a second, each held twice |
| Run | 4 at 8 to 12 a second: feet apart, feet passing with the body 1 higher, feet apart the other way, passing again. Arms swing against the legs |
| Jump | 1 rising, stretched: a body part 1 narrower and 1 taller. 1 falling, arms up |
| Hurt | 1 leaning back, eyes shut |
| Attack | 1 drawn back and held, 1 at full reach, 1 returning |

- **A stride shows only if it's wide.** Draw legs 4 pixels long or more below the body, 2 at 16 tall.
  In the apart frames, put the feet at least as far apart as the body is wide.
- **Compare silhouettes.** If two frames of a run or an attack look alike filled in black, move the
  limbs further.
- **Everything loose follows late.** A plume, a cape or an ear moves the opposite way for a frame.

The feet of a standing sprite stay on one row in every frame. A squashed shape gets wider as it gets
lower.

## Ground tiles

Name a `tile` in metres and a `ground` made of parts half a tile a side. The 16 joining pieces are
made for you, for a `TileMap` whose kind has `joins: Dual`:

```ron
    size: (16, 16), tile: 1.0,      // at 16 pixels a metre
    parts: {"dirt": "...", "grass": "...", "wall": "..."},
    grounds: {"hill": (fill: "dirt", top: "grass", side: "wall")},
```

- `fill` is inside, `top` below open air, `side` beside it at its right, and `under` above it. Also
  `top_corner`, `under_corner` and `notch`.
- Parts are 8×8 here. `fill` and `top` may be 16 wide, to repeat less. Rows of `top` past the 8th
  stand above the ground, as blades of grass do.
- Keep `fill` calm and darker than the characters: two close shades in large clusters. It repeats
  everywhere, so anything bright in it, such as a stone, becomes a grid of dots. Make those frames.
- Parts meet. The left column of `fill` and `top` continues their right column. The bottom row of
  `top` and the left column of `side` are plain `fill`, or a line shows inside the ground.
- Other tiles, such as planks or spikes, are `frames` in the same file. They follow the ground's 16.
- With a `tile`, a layer past one side comes in at the other, so a pattern can cross the seam. Most
  tiles are one `fill` and 3 to 6 small motifs.

## Walls

A wall seen from above and in front shows its top and its face. Never draw its tops, ends and corners
as tiles, or place them in a map: one is always missing or a row off. Give the tool a top and a face,
and it draws the 16 pieces, lined on every side:

```ron
    size: (16, 32), tile: 1.0,      // the tile, and a wall 16 pixels high over it
    outline: (key: 'k', wide: 2, open: Down),
    walls: {"wall": (top: "stone", face: "bricks", rim: 'l')},
    frames: {"banner": [(part: "banner", at: (4, 19))]},
```

- `top` and `face` are parts that repeat into a tile, as `"s"` or a course of bricks does. `rim` is the
  light row inside the top's line.
- The map's legend has one character for it, `joins: Walls`. Type it where the wall **stands**: its top
  shows a row above by itself. Put it in a `TileMap` over the ground's, a little nearer.
- What hangs on a wall is a frame of the same file, in the cell's lowest rows. Its character is
  `under: "#"`, so the wall goes on behind it. `own: {"moss": '.'}` in the outline draws one without a line.
- A map draws nothing past its own edges, so a wall that runs off the screen goes a tile further.

## Poses from a 3D model

For a character with many frames or directions, dress a body plainly by the gg-model skill,
without a face. Bake it in the recipe with `fine: 8`, and lay its frames under hand-drawn parts:

```ron
(
    bake: Some((models: ["fox.model"], clips: ["idle", "run"], sheet: "art/.fox/base", look: "NAME", fine: 8,
        rate: Some(8.0))),
    draw: [(file: "fox.px", sheet: "textures/fox")],
)
```

In `fox.px`, name `look: "NAME"` and `base: "art/.fox/base"`, and lay `(base: "run/0")` under the
face: `(part: "face", at: (12, 6))`. Give each material a ramp near the model's own color.

**For every clip, model and direction at once**, give `poses` in place of `frames` and `clips`: the layers over each frame.
Paint a small spot on the model in a color of its own, and a part finds it: `poses: [(part: "face", on: '!')]`, with
`'!'` that color in the palette. Where the spot is out of sight, so is the part. The clips are `fox/run`, which a `Gait` plays
and turns. The HD-2D style's people are made so.

## Pictures made elsewhere

`gg art pixel PICTURE.png --colors 16` cuts a PNG to a palette with hard edges, in place, and
`gg art view PICTURE.png` checks it. Neither makes a blurry picture good.
