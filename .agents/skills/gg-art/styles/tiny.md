# Tiny: 16×16 pieces with a thick dark line

Every piece is one 16×16 frame, 16 pixels a metre. Columns and rows count from 0 at the top left. Shapes
are chunky, colors flat, and a dark line two pixels thick holds each thing. It reads by shape first.

## Palette: these colors and no others

| Shades, dark to light | For |
|---|---|
| `k` #3f2631 | The line, and every gap, mouth, slot and hole |
| `n` #262b44 | People's eyes. The line instead of `k` for what is all stone or iron: a gravestone, a statue, a grate. Tools and blades keep `k` |
| `b` #763b36, `w` #bd6c4a, `t` #eaa56c | Wood, hair, leather. `w` is most of it |
| `y` #cf8254, `t`, `e` #fec99c | Sand and floors. `t` is the ground, `y` and `e` its crumbs |
| `c` #e19a65, `f` #f7c282 | Skin |
| `i` #52607c, `s` #8b9bb4, `l` #c0cbdc | Metal, stone, glass, white cloth. #e4edf9 for one glint |
| `o` #5a6988, `s`, `l` | Town stone, slate roofs |
| `r` #e84537, `p` #ff706d | Red cloth, red liquid |
| `q` #c34b35, `x` #f28462, `X` #fcbc8f | Clay roofs |
| `G` #479f4a, `g` #84c669 | Leaves |
| `M` #65a556, `g`, `L` #8bd87d | Grass. `g` is the ground |
| `a` #e38628, `A` #fdbe53 | Gold, petals, autumn leaves, honey |
| `W` #ffffff | 2 to 7 pixels where something must pop: a beast's or a one-eyed face's eyes, a mushroom's spots, a target's rings, teeth. Never `l` there |
| `v` #9b4ca3, `V` #d176d0; `u` #0099db, `U` #75e3ff; `j` #25956a, `J` #43e1b3 | Violet cloth; water; teal liquid |

A material takes two shades, three at most. An item has 3 to 7 colors with its line, a character 5 to 9, a
ground tile 1 to 3, 5 with flowers.

## Line, light and shading

- **The line is the colored shape grown by two pixels, its corners cut**: every place within 2 across and 2
  down of a colored pixel, except exactly 2 and 2. It fills gaps of up to 4, so an arm stands off a body by
  one column of `k`. It's half of a small thing's pixels.
- **What stands on the ground has no line under it.** Its lowest colored row is 15, or 14 for a post or an
  anvil. An item floats, with the line all round.
- **Light falls from straight above**, the same left and right. Tops are light, fronts the next shade, and a
  row of the darkest lies beneath. No side is lit and no side is shaded.
- **Corners darken.** The end pixels of a light block's top row, often of its bottom row, take the next darker
  shade: `s` on `l`, `w` on `t`, `c` on `f`, `b` on `w`. That alone rounds a form.
- **Flat inside.** Shades meet in one straight, level step: no dither, gradient or soft edge. Single pixels
  are for corners, a knot, a nick or a leaf, 2 to 5 a piece.
- **Mirror it, then break it once.** A person's body, a chest and a tree mirror across the middle, between columns 7
  and 8. Then one thing doesn't: a bent hat tip, a curl of hair, a strap, a chipped corner, a speck. A piece
  that's perfectly even looks made by a machine.

## A character: 12 wide, 13 tall, half of it head

| Rows | Columns | What |
|---|---|---|
| 3, 4 | 5–10, 4–11 | Hair: `w`, with `b` at both rows' ends |
| 5 to 9 | 4–11, last 5–10 | Face. Two eyes of `n` at columns 6 and 10, rows 7 and 8, no white. `c` between them on row 8 |
| 10 to 12 | 4–11, 3–12, 4–11 | Shoulders, sleeves, chest. One `s` parts chest from arm |
| 12, 13 | 2–3 and 12–13 | Hands 2×2: `f`, or `i` for gloves. Columns 4 and 11 of row 13 stay `k` |
| 13 | 5–10 | Belt, one color |
| 14, 15 | 5–6 and 9–10 | Legs `b`, feet `w`. A gown or an apron fills 5–10 instead |

- Everyone faces you and looks a pixel right: the eyes at 6 and 10 do that, and nothing else turns.
- A role is one hat or hairdo, one chest and one color. Keep the line, hands and legs. Long hair falls to row
  11. A beard fills rows 8 to 10. A helmet is `s` with an `l` dome and `k` slots at 6, 8 and 10.
- A hat may start at row 2 and be 10 wide, and its line grows with it. Skin under a brim is `c`.
- A beard hangs from row 8 and keeps the eyes clear: its top row meets them only at the sides. Horns and ears stand
  out 2 wide at rows 3 to 5, in `w` or `t`, and never touch the face. One eye is 2 of `W` beside 2 of `n`.
- A hooded or ghostly figure keeps this size: a `k` face in the hood, sleeves 2 wide hanging at the sides.
- **Beasts** are seen from above or in front, one mass of two shades 5 to 8 wide, with its parts round it. Vary
  their eyes: `W` for most, 2×2 of `k` for the dead, `r` for one kind only. Wings are `w` hung from the body's top,
  their lower edge in 2 or 3 points. Legs may be 1 wide, in the light shade, with a column of `k` between each.

## Items, props and trees

- **An item** is one object, upright, centered: 4 to 8 colored pixels wide, 6 to 12 tall, a tool's head up to 12
  wide. It has two or three parts, each of its own material. A key is a ring 6 wide round a dark hole, a shaft 2
  wide and two teeth.
- **A long thing** may lie on the diagonal, 2 wide, as an arrow does. A string or a wire may be 1 wide.
- **Handles** are `w`, columns 7 and 8, bound by rows of `t t` at uneven steps, more toward the grip. A guard is 4 of `l`. A blade is 4 wide, half `s`
  and half `l`, its tip slanted. An axe has an `l` edge, an `s` body, and `i` where it meets the wood.
- **A flask** is a cork `w t t w` 2 tall, a neck `s s` over `l l`, then a belly 6 by 5 whose top two rows hold 4
  of the light shade.
- **Furniture** fills columns 2 to 13 and shows its top and its front: 7 or 8 rows of `t`, corners `w`, then 2
  to 7 rows of `w`. A chest is 5 rows over 7, a dark row under its lid and a lock of 2×3. Openings are `b` with
  `k` slots over a row of `t`. A board is `w`, its top two rows `t`.
- **A tree** is a crown up to 12 wide of `g`. Its lowest 3 to 5 rows are `G`, a row or two higher at the sides. Add
  one 2×2 of `G` in the light, one of `g` in the dark, and 2 to 4 specks. A trunk is 2 wide, up to 4 tall, `w`
  then `t`. A pine is a stepped cone, all `g`, with 4 specks of `G`.

## Tiles

- **No line or shade at a tile's sides.** Most ground is the flat color alone, `t` or `g`. Its variants add 3 to 6
  motifs, a pixel off the edge: blades `M . M` over `. M .`, a crumb of `y`, a slab of `l` over a row of `y`.
- **Bricks** are courses of 4 rows, 1 of mortar `i` and 3 of `s`. Mortar stands at columns 6 and 13, then 3 and
  10. Every other brick has 4 to 6 of `l` on its top row.
- **A wall** is a `walls` set by the gg-pixel skill, never tiles of its own: a top of `s` with one `l` and one `i`
  speck, a face of two courses of bricks, `rim: 'l'`. So its top has the thick line on every side, over the face too.
- **House walls** are flat `w` or `s`, with a light band on rows 11 and 12 and one cluster of chips. **Roofs** are
  `q` with rows of 4×4 scallops of `x`, rims `X`, some broken into a checker.
- **An eave, a door or a window** takes the thick `k`: 2 rows for an eave, and `lined: true` on the door or window, which rings it with cut corners.
- **Where grounds meet**, the edge is straight, 3 pixels in, with two breaks of 1 pixel. Grass has a row of `M`
  where it ends above sand. At its sides `M` shows only at the breaks.

## Five mistakes that give a newcomer away

1. A line one pixel thick, with a gap in it, or in a lighter color.
2. Light from the upper left, or a third and fourth shade to round a form.
3. Busy faces: a person's eyes with whites or glints, a mouth line. Two dark ticks are the whole face.
4. Thin parts: a colored stick 1 wide, fingers, straps, folds. Make them 2 wide or drop them.
5. Colors off the palette, pure black or grey, or more than one bright color a piece.

## A person, as a `.px` file

`uses: ["gg:tiny"]` gives the palette, the ramps and a person's parts:

| Part | Size | At | Its letters |
|---|---|---|---|
| `face` | 8×5 | (4, 5) | `f` `c`, eyes `n` |
| `hair`, `hair_long` | 8×4, 10×8 | (4, 3), (3, 3) | `b` `w`; `b` `w` `t` `f` |
| `helm` | 8×7 | (4, 3) | `i` `s` `l`, slots `k` |
| `shirt`, `mail` | 10×3 | (3, 10) | `l` `s` `w`; `l` `s` `i` |
| `apron` | 10×3 | (3, 10) | `l` `s` `w` `b` |
| `gown` | 12×5 | (2, 11) | `v` `V` `f` `c` `w` `b`. It takes the place of belt and legs |
| `belt` | 6×1 | (5, 13) | `w` |
| `leg` | 2×2 | (5, 14), `pair: true` | `b`, foot `w` |
| `hand` | 2×2 | (2, 12), `pair: true` | `f` |

- `swap: {'w': 'i'}` recolors a part. A letter that the part doesn't hold is a finding, which lists those it does.
- The line is the tool's: `outline: (key: 'k', wide: 2, open: Down)` for what stands, without `open` for what floats.
- A new role is a hat, a chest or a color of your own over them.

```ron
(
    pixels_per_metre: 16, size: (16, 16), uses: ["gg:tiny"], outline: (key: 'k', wide: 2, open: Down),
    parts: {
        "cap": "
            . . i i i i . .
            . i i i i i i .
            i i i a a i i i
        ",
    },
    frames: {
        "villager": [(part: "shirt", at: (3, 10)), (part: "belt", at: (5, 13)),
            (part: "leg", at: (5, 14), pair: true), (part: "hand", at: (2, 12), pair: true),
            (part: "face", at: (4, 5)), (part: "hair", at: (4, 3))],
        "porter": [(frame: "villager"), (part: "cap", at: (4, 2)),
            (part: "leg", at: (5, 14), pair: true, swap: {'b': 'i', 'w': 'b'})],
    },
)
```
