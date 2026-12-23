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

1. Write the largest shape and its palette. Draw it and look.
2. Fix the silhouette first, then the shading, then the face. Then animate.
3. Read the view after every change. Trust what you see over what you meant.
4. Fix each finding, or know why it's right to leave it.

`art/hero.art` is `(draw: [(file: "hero.px", sheet: "textures/hero")])`. Under `gg run`, saving the
`.px` redraws it in the running game. The game shows a clip or frame by name:
`world.baked(texture, "run")`. A `Gait` on what moves plays `idle`, `walk`, `run`, `jump` and `fall` by
itself. Draw a character facing right, and it's mirrored to go left. Give a walk its `speed`, the metres
a second its feet go at, as `"walk": (rate: 10, speed: 1.5, frames: [...])`, or they slide.

## The file

```ron
(
    pixels_per_metre: 16,           // or `look: "NAME"`, whose palette names colors too
    size: (16, 16),                 // every frame's; leave a pixel clear round it for the outline
    palette: {
        'k': "#2a1636",
        'd': "#2f5d6b", 'm': "#4c9a6a", 'l': "#a5d66f",
        'r': "#a33b50",
        'W': "#fff8e0",
    },
    ramps: ["dml"],                 // shades of one material, dark to light
    accents: "W",                   // colors that may be a single pixel
    outline: (key: 'k'),            // drawn round every frame for you; don't draw it yourself
    parts: {
        "body": "
            . . l l l l . .
            . l l l m m m .
            l l l m m m m d
            l l m m m m d d
            m m m m m d d d
            . m d d d d d .
        ",
        "eye": "
            W k
            k k
        ",
        "foot": "r r r",
    },
    frames: {                       // the farthest back first; `at` is a part's top left
        "stand": [
            (part: "foot", at: (4, 13)), (part: "foot", at: (9, 13)),
            (part: "body", at: (4, 7)), (part: "eye", at: (8, 9)),
        ],
        "squash": [
            (part: "foot", at: (4, 13)), (part: "foot", at: (9, 13)),
            (part: "body", at: (4, 8)), (part: "eye", at: (8, 10)),
        ],
    },
    clips: {                        // a frame named twice is held twice as long
        "idle": (rate: 5, frames: ["stand", "stand", "squash", "squash"]),
    },
)
```

- `.` is clear. Spaces don't count, so put one between pixels: rows line up and are easy to count.
- Counting starts at 0, from the top left.
- `pair: true` draws a layer again, mirrored across the sprite's middle: wings, ears or eyes seen from
  the front.
- A layer also takes `flip: Across`, `swap: {'l': 'm'}` to recolor it, as for a far leg in shade, and
  `edge: 'd'` for a line where it covers what's behind, as for an arm across a body.
- A sheet of still things, such as items, has a frame each and no `clips`.
- The sprite stands on its bottom middle. `pivot: (X, Y)` moves that point.

## Drawing well

- **Size.** Pick one `pixels_per_metre` for the whole game, 16 to 32, and keep it. A hero is 16 to 32
  pixels tall. Work out each thing's pixels from its metres first: at 16, a knee-high flower is 8.
- **Silhouette.** Recognizable filled in black. Big simple masses, and nothing one pixel thick.
- **What makes it that thing.** Before drawing, name the 2 or 3 parts it's known by, such as a
  beetle's feelers, split shell and separate head. Give each its own part and its own ramp. One mass
  of one ramp reads as a blob.
- **Few colors.** Each material is a ramp of 3 or 4: shades turn toward blue or purple, lights toward
  yellow. Share ramps between things, and share the outline's color across the game.
- **One light,** from the upper left. Lights sit together at the upper left and shades at the lower
  right, in whole patches with a diagonal border. Shades that follow the outline all the way round
  look like a pillow.
- **Clusters.** Every patch of a color is 3 pixels or more. Never scatter single pixels for texture.
- **Curves** step evenly: runs of 1, 1, 2, 3, 5 pixels, never 3, 1, 3.
- **Faces** carry the character. An eye is 2×3 dark pixels with one light one. Keep contrast there and
  calm elsewhere.

## Animating

Move parts by a pixel or two, and draw a new part only where a shape changes.

| Clip | Frames |
|---|---|
| Idle | 2: the body and face 1 lower in the second, feet still. 3 to 5 a second, each held twice |
| Run | 4 at 8 to 12 a second: feet apart, feet passing with the body 1 higher, feet apart the other way, passing again. Arms swing against the legs |
| Jump | 1 rising, stretched: a body part 1 narrower and 1 taller. 1 falling, arms up |
| Hurt | 1 leaning back, eyes shut |
| Attack | 1 drawn back and held, 1 at full reach, 1 returning |

- **A stride shows only if it's wide.** Draw legs at least 4 pixels long below the body. In the apart
  frames, put the feet at least as far apart as the body is wide.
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

## Pictures made elsewhere

`gg art pixel PICTURE.png --colors 16` cuts a PNG to a palette with hard edges, in place, and
`gg art view PICTURE.png` checks it. Neither makes a blurry picture good.
