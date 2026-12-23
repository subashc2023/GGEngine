# Flat: clean shapes, plain colors, light along the top

A side view drawn straight on. A tile is 70 pixels, and a metre. Every form is one plain color with a
2-pixel light band along its top. No lines round shapes, no gradients, no texture, no shadow on the ground.

Write `.model` files in the look `flat` with the engine's `gg.flat`, which draws and shades. Its `flat.parts` has crates, posts,
keyholes, earth and turf. They hold the widths of bands, shades and trims, so lay shapes with them and never draw a band by hand.

## The one rule of light

Light comes from straight above. So only tops and what hangs over something get a second tone:

| What | Its band | Function |
|---|---|---|
| Stands out: a frame, a post, a coin | 2 px of `_light` along its top | `art:raised(shape, "wood")` |
| Cut in: a panel, a dish, a door in its frame | 2 px of `_shade` along its top | `art:sunk(shape, "hollow")` |
| A hole right through | Dark `#333333`, with 2 px of `_light` under it | `art:hole(shape, "stone")` |
| Lies under something: a post under its board | 2 px of `_shade` below what covers it, 3 on a slope | `art:shaded(under, over, "post")` |
| Everything else | None | `art:plain(shape, "wood_light")` |

- **The band is the shape less the same shape moved 2 px down.** So it's widest on level tops, thins round a
  corner to nothing at the sides, and follows a curve. Sides and undersides never have a band.
- A form has 2 tones: its own and its band. 3 is the most, as a button's paler dome inside the dome.
- What lies between two uprights is shaded 3 px wide at both ends, as a fence's rails are.
- Cut gems and crystals have flat faces instead: palest on top, middle on the left, darkest on the right.
  The faces are cut from one outline, and the band goes along its top.

## Palette

Names in the look. A color with a `_light` and a `_shade` takes `raised`, `sunk` and `shaded` by its own name.

| Name | Color | `_light` | `_shade` | For |
|---|---|---|---|---|
| `wood` | #ae7640 | #bb844d | #99652f | Boards, frames, crates. A board nailed on a panel is all `wood_light` |
| `hollow` | #a06d3d | #bd8853 | #946538 | Wood inside a frame, doors, a brown cap |
| `post` | #c99869 | #d3ad89 | #b98046 | Posts and poles, paler than what they hold |
| `rail` | #c18c57 | #d3ad89 | #b98046 | Rails and rungs between posts |
| `earth` | #c99869 | `earth_band` #c58f5c | #bb8044 | Ground. A torch's stick is `earth_band` |
| `grass` | #80be1f | #93db24 | | Turf |
| `stone` | #bbcbcc | #cfdada | #a5b6b7 | Arches, straps. Snow's ground is `rock` #c1d1d2 with `rock_band` #bbcbcc |
| `metal` | #acc0c1 | #c5d2d3 | #96aaab | Poles, plates, jambs: a step darker than `stone`. `iron` #869595 is behind them |
| `snow` | #defbff | #ffffff | #bae4e9 | Snow |
| `water` | #8be1eb | `foam` #ffffff | | Water, with `water_band` #a2e7ee |
| `cream` | #efebdc | | #e1d7bf | Stems, bone, paper |
| `gold` | #ffcc00 | #ffe57f | #daae03 | Coins, keys, locks. In a coin's dish `gold_hollow` #e3b602, its shade #c09a06 |
| `red` | #e86a17 | #ef975c | #c9570c | What's pressed, and an accent. `red_shine` #f37828 inside a dome |
| `green` | #73cd4b | #b8e5a4 | #5cb236 | Flags. Bluer than grass, so it stands off it |
| `blue` | #1ea7e1 | #a2dbf3 | | Gems: `blue_pale` #69c5eb, `blue_mid` #2fb2e9 |
| `violet` | #9c73ae | #c098d2 | | Crystals, with `violet_pale` #a980bb |
| `dark` | #333333 | | | Holes, keyholes, the dark past a doorway. Never pure black, and nothing else is dark |
| `red_deep` | #e0503a, as a hex | | | A heart, a gem or a cross that must be red and not orange |

More, as hexes, for what the names lack: plants that aren't turf #7ab71e with a band #8dd323, fire #ff9900 over
`red`, bronze #bf8851 on `wood`, heavy iron #869595 with a band #aec1c2, a log's end #cfa67c on `earth_band`.

- **Two groups.** What the world is made of is quiet: browns and grey-blues. What a player takes, presses or
  heads for is bright: gold, red, green, blue. Grass is the only bright part of the world.
- A thing has one material and at most one more, plus one bright accent. That's 4 to 9
  colors with the bands.
- A color that isn't here is given as `"#rrggbb"`, and `raised` and `sunk` mix its tones. Keep it as light as
  the others: OKLab lightness 0.6 to 0.85. It goes on one part only.
- For tones of your own: a band is 0.04 to 0.09 lighter, and a bright color's is paler too, a third to a half
  of the way to white. A shade is 0.03 to 0.08 darker, 0.1 on gold. Keep the hue.

## Shapes

- Build from rectangles, discs, ovals and a few long curves. Mirror a thing across its middle unless it
  points somewhere. 3 to 7 shapes make a piece.
- **Fat and few.** Nothing is thinner than 3 px. Posts are 12 wide, poles 9, rails 14 high, frames 8.
- **Corners are round, by size**: a block a tile wide 9 px (1/8 of a tile), a board 8, a plate 6, a post's top
  5, a panel in a frame 3, a rail or a point 0 to 1. What joins a neighbor or stands on the ground has square
  corners there: `flat.arch`.
- What stands on the ground ends flat at z = 0, with nothing under it.
- **Leave made things empty.** A sign is one bare board. A lock has four rivets and its keyhole. No grain, no
  scratches.
- **Speckle natural and heavy things**, faintly: a plant, a rock, a cap, an iron weight gets 3 to 6 discs of 2 to 4
  px, bunched off to one side, 0.03 lighter or darker than what they're on. You find them only when you look.
- **Don't be too tidy.** A rock is an uneven outline of 7 to 9 corners. A bush's humps differ. A lever leans, a
  plank snaps ragged, a flame bends one way. Mirror only what a carpenter or a smith would.
- **Letters** are cut by hand: fat strokes of 4 or 5 px, each letter tilted or sized a little otherwise, in the
  board's `_light` tone and not in `dark`.
- **Bricks** in a wall are 3 to 5 blocks a tile of three sizes, 0.04 darker, rounded by 2, none in line.

| Thing | Size in pixels |
|---|---|
| Block, crate, box | 70 × 70, to its tile's edges |
| Board on a post | 60 to 70 × 32 to 40, its post to 70 high |
| Low thing on the ground: a plant, a mushroom, a button | 36 to 64 × 28 to 42 |
| Pickup | 32 to 42 across, in the middle of its tile, z 32 |

**Pickups stand out by color, not by an effect.** They're the smallest things and the most saturated, half
a tile with clear air all round. Their band is nearly white: gold goes from #ffcc00 to #ffe57f. No glow.

## Ground

`flat.ground(draw)` makes the 16 pieces that join, and `flat.extras(draw)` the slopes and thin platforms:
`return flat.ground(flat.parts.grass)` is a whole file, and `flat.parts.snow` another.

- For ground of your own, one function serves both: `draw(art, ground)`.
  `art:trimmed(ground, "grass", flat.zigzag(47, 58), "earth_shade", 5)` puts grass over the top, down to a line,
  and `art:tiled(shape)` is what's drawn by a tile's places. `flat.piece(shape, draw)` is it in any shape.
- `flat.extras` makes `slope_up`, `slope_down`, `slope_up_under`, `slope_down_under`, `square`, `thin_left`,
  `thin_middle`, `thin_right` and `thin_alone`, in that order. Each is a character of its own in the map's
  legend, joined `Alone`. Put a slope's `_under` below it and `square` where it ends at the top, both with
  `under` the ground's character. The map gives a slope no collider. `flat.extras(draw, true)` adds slopes of 1
  in 2 and 2 in 1: `gentle_up`, `gentle_up2`, `steep_up`, `steep_up2`, their `_down`s and their `_under`s.
- Its body is `parts.earth(art, ground, "earth")`: that color with zigzag bands of its `_band`, only 0.02
  darker. A tile has 3 teeth, 11 px high, and bands 15 to 20 px thick. You see it as a pattern close up, and
  as one color in a level.
- **The trim goes over the top edge**: 2 px of light, then its color down to a line that repeats each tile,
  then the body's `_shade` 4 or 5 px deep along that line. The trim is 12 to 23 px deep, a sixth to a third of
  the tile.
- The line says what the ground is. Grass has teeth: `flat.zigzag(47, 58)`. What's soft, as snow, has one wave
  a tile: `flat.wave(52, 4)`.
- Corners are 10 px round, over and under. A thin platform is 40 px high with the same trim.
- Water has no trim: 4 px of foam on `flat.wave(41, 4)`, then flat bands of two blues 0.03 apart, 7 and 14 px
  thick, along the same wave.
- For another ground, change the trim's color and line and the body's two tones, and nothing else.

## A hero

- A head a third of a tile in radius, over a small tunic. `dark` is for the eyes alone.
- Both legs are behind the tunic. The far arm and leg are a shade darker than the near ones.
- **Bones**: lay a limb's shapes together, then give that group of `art.parts` its bone, `art.parts[n]:bone("arm.l")`. Start each bone
  at its layers' depth, or they slide before others as it turns: layer `n` is at y = -2.8 `n` / 70 metres, counted from 0.
- Pose a tail or a scarf by hand. `loose` swings toward the viewer, and `:mirrored()` mirrors across the view.

## A backdrop

- Two tones a layer, each layer nearer the sky's color than the one before it.
- Deep green is the foreground's alone. A far wood is a pale blue-green, so that what a player stands on stays the clearest.

## Drawing

Places are pixels, `x` from the tile's middle, `z` up from its foot. Later shapes cover earlier ones. A game
with tiles of another size keeps `gg.flat{ tile = 64, band = 2 }` in a module, `tile` its look's pixels a metre.
A look of its own has `pitch: 0.0`, no `studio`, no `ink` and `lit: false`. A color without its `_light` or
`_shade` in the look has them mixed.

| Shape | |
|---|---|
| `flat.rect(x, z, wide, tall, round?)`, `flat.arch(...)` | From the lower left corner. `arch` is round at the top alone |
| `flat.disc(x, z, r)`, `flat.oval(x, z, rx, rz)` | From the middle |
| `flat.bar(x0, z0, x1, z1, wide, round?)` | A board or a stick from one point to another |
| `flat.outline{ {x, z}, {x, z, round = 4}, {x, z, curve = true} }` | Corners, rounded corners, and places a curve goes through. Put a plain corner between a round and a curve |
| `flat.moved(shape, x, z)`, `a + b`, `a - b`, `a:meet(b)` | |
| `parts.post(art, x, top)`, `parts.crate(art, name)`, `parts.keyhole(x, z, size)` | `crate` gives its inside |

## Worked example: a mailbox

Its parts: a post, a round-topped box, a door in it, a red flag. Back to front, each with its rule:

```lua
local flat, parts = gg.flat, gg.flat.parts
local art = flat.art()
local post, box = flat.rect(-6, 0, 12, 40), flat.arch(-26, 28, 52, 32, 14)
local flag = flat.rect(8, 40, 3, 26) + flat.rect(8, 56, 15, 10, 1)
parts.post(art, -6, 40):shaded(post, box, "post"):raised(box, "metal") -- the box shades its post
art:sunk(flat.arch(-22, 32, 16, 24, 8), "stone") -- a door cut in, one tone paler
return art:shaded(box, flag, "metal"):raised(flag, "red") -- the one accent, last and small
```

```sh
gg art bake art/mailbox.model --sheet OUT --look flat --tile 1 --no-shadow   # 70 × 70, 0.3 s
```

## Before you call it done

Look at it 8 times enlarged and at its own size, beside the game's other pieces.

- Filled in black, is it still plain what it is?
- Is there a light band on every top, and on nothing else? Is each shape that lies under another shaded?
- Could a shape or a color go? If so, take it out.
- Is anything thinner than 3 px, or nearly but not quite level, upright or centered?
