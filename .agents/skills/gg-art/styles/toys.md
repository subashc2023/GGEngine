# Toys: chunky things in smooth ramps

Every piece is a chunky toy: a few fat blocks with cut edges, each in one smooth color ramp, dark at its foot
and light at its head. There's no texture and no noise. The look inks a thin line round the whole, never inside
it. Shape and ramp do all the work.

Build from `gg.toys` in a `.model` file: `local K = gg.toys`. Start from the [mailbox](#a-worked-example-a-mailbox-1-m-tall), a whole file
to copy and change. See it with `gg art model FILE.model --look toy --out x.png`.

Bake it in the look `toy` from above, `toy_side` for a side view, and `toy_ground` for floors and what joins. **A prop is seen from
its front alone**, so its recipe says so. Without `directions`, `toy` draws each piece from eight sides:

```ron
(bake: Some((models: ["mailbox.model"], sheet: "textures/mailbox", look: "toy", directions: Some(1), front: Some(-90.0))))
```

## The five that matter most

1. **One ramp a part, over that part's own height**: `K.ramp(shape, "violet")`. Never flat paint on a big
   part, and never one ramp across a whole model.
2. **Few, fat parts.** A prop has 3 to 6, a character 7, a house about 15. Nothing is thinner than a
   25th of the piece's longest side.
3. **Every edge that a hand would touch is cut.** The cut is a sixth of the part for a body, a tenth or
   less for hard goods.
4. **Two parts that touch differ in color or in lightness.** The light foot of one never meets the
   light head of another.
5. **What stands out, stands out by a clear step**, 0.025 to 0.1 on a metre piece. Nothing lies flush.

## Sizes, in metres

| Piece | Size |
|---|---|
| Character | 1.1 tall, 0.6 wide and deep, 1.2 across its arms held out |
| Block to stand on or hit | 1 × 1 × 1 |
| Coin | 0.42 across, 0.17 thick: as thick as two fifths of its width |
| Platform | 2, 3 or 5 wide, 0.5 thick |
| Tuft of grass | 0.5 wide, 0.3 tall, 4 blades |
| City tile | 1 × 1, its ground 0.05 thick. A storey is 0.4 and a house 0.8 wide |
| Tree on a city tile | 0.45 to 0.7 tall, 0.33 wide. 5 to a tile |
| Car | 2.8 long, 1.5 wide, 1.3 tall. Its wheels are 0.6 across and 0.3 wide |
| Thing held close, as a blaster | 1.6 long, 0.7 wide: fatter than life by half |

Everything is shorter and wider than life. Wheels are nearly half a car's height, and a house's door
nearly three quarters of its storey.

## Edges

| Edge | Cut | Make |
|---|---|---|
| A body, a head, a big toy block | A sixth of its side, rounded in 2 facets. A tenth on a 1 m block | `K.soft(at, size, r)` |
| A knob, a ball | A quarter of its side. A "ball" is a rounded cube | `K.soft` |
| A brick, a stone | 0.05 on a 0.475 brick, a tenth, in one facet | `K.soft(at, size, 0.05)` |
| Metal, stone trim | 0.025 to 0.03 on 0.1, flat at 45° | `K.block(at, size, cut)` |
| Corners seen from above: platforms, roofs, bumpers | 0.1 to 0.2 in 2 or 3 facets, the top edge sharp | `K.outline(...)` in a slab with `axis = "z"` |
| Walls, ground tiles, posts, planks | None. Sharp | `K.box(at, size)`. `gg.box` rounds its edges a little |

A rounded thing has few sides: 4 for trunks and posts, 6 for bolts, 8 for wheels, crowns, cuffs and
pebbles, 12 for a coin, 16 for a platform 5 m across. The outline shows its corners on purpose.

A sharp crease needs more than 28° between two faces. Under it, the light runs smoothly round.

## The kit

What has `?` may be left out. An `at` or a `size` is `{x, y, z}`: x to the piece's left, y to its back, z up. Its front faces -y.

| Call | What it makes |
|---|---|
| `K.ramp(shape, "gold", low?, high?)` | The shape in a ramp, from its own foot to its head, or from `low` to `high` |
| `K.flat(shape, "green")` | It in one color: `green` `pine` `steel` `stone` `ink` `gold` `white` `red`, or `"#rrggbb"` |
| `K.hue("gold", dark?)` | A ramp's light end, or its dark one, as `"#rrggbb"`: for `:paint`, `:spot` and what glows |
| `K.box(at, size)`, `K.block(at, size, cut)`, `K.soft(at, size, r?)` | A box round `at`: sharp, cut, rounded |
| `K.facets(sides, at, foot, head, tall, turn?)` | A post, a cone or a crown that stands on `at`. `foot` and `head` are its radii |
| `K.disc(sides, at, radius, thick, axis?)` | A wheel or a coin round `at`, facing the front. With `"z"` it lies flat, with `"x"` it faces the side |
| `K.outline(x, z, wide, tall, cut, steps?)` | A rectangle's points for a slab. `cut` may be four: top right, bottom right, bottom left, top left |
| `K.plate(x, y, z, wide, tall, out, corner)` | A face or a panel that stands `out` from a front at `y` |
| `K.mark(y, points, color?)` | A flat mark on a front at `y`, `ink` unless told |
| `K.fir(x, y, trunk, size?)` | A fir of two tiers, painted |
| `gg.slab(at, points, thick, {axis = "z"}?)` | Any outline, `thick` through, its points from `at`. They're `{x, z}` seen from the front, `{x, y}` from above with `axis = "z"`, and `{y, z}` from the side with `"x"` |

- `a + b` joins two shapes of one ramp and `a - b` cuts. `:mirrored()` adds the other side, and `:moved{x, y, z}` and
  `:turned("z", degrees)` place one. The gg-model skill has the rest.
- A file returns a list of painted shapes.

## Color

**A game's own colors come from its look's `palette`, by name.** `"red": "#a04848"` there turns every kit's
`red`, and `"moor": "#5d6b50"` adds a ramp. Its foot and head are mixed from it, or give them as `"moor_shade"`
and `"moor_light"`. A game with its own look and no palette wears the colors below, which are every game's.
Change the ones it uses most, and skin and hair with them. One file adds a ramp by
`K.color("moor", "#3f4a3a", "#7d8f68")`, or from one color.

Ramps, foot and head. A piece takes 2 or 3 of them, and ink or white for its marks.

| Name | Foot → head | For |
|---|---|---|
| `violet` | `#5c39b8` → `#a677e7` | The hero, rock under grass |
| `gold` | `#ff932d` → `#ffd465` | What a player wants: coins, faces, platforms, a tool's grip |
| `red` | `#d0534f` → `#fe6d40` | Cars, upper walls, danger. It turns to orange as it lightens |
| `crimson` | `#d0313d` → `#fe6c40` | Low walls and marks in a darker, war-like set |
| `green` | `#1a8368` → `#5fc98a` | Plants, ground, walls. It turns to teal as it darkens |
| `pine` | `#328260` → `#399e73` | Forests in the distance, almost flat |
| `blue`, `ice` | `#5755bc` → `#6793d8`, `#6995da` → `#cee6fe` | Cool toys, glass, water |
| `orange`, `pink` | `#ff7244` → `#ff9d44`, `#a777e7` → `#f178f0` | Accents, one small part |
| `copper` | `#b16142` → `#ef966b` | Wood, brick, trunks, studs |
| `bark`, `sand`, `skin` | `#835442` → `#af6041`, `#c8825a` → `#f1be98`, `#f3c997` → `#fde3c6` | Darker wood, sand, skin |
| `steel` | `#767c94` → `#c4cdf5` | Trim, frames, bumpers, pipes, lamps: a pale blue, never grey |
| `stone` | `#565c74` → `#858aa0` | Pavement, footings, gun metal, bolts |
| `slate`, `ink` | `#3b3d49` → `#545767`, `#343438` → `#474751` | Tyres, stalks, floors |
| `white` | `#bcbcd4` → `#fdfdfe` | Shells, cuffs, glass. Its foot is lilac |

- A ramp shifts hue as well as lightness: its foot leans to violet, teal or red. Never darken with black.
- Flat color is for large level tops and small marks alone: grass on a platform, a dark floor,
  road lines, eyes, window holes.
- **Legs take their ramp upside down**, `K.ramp(leg, "violet", 0.3, 0.12)`: dark where they meet the body and
  light at the foot. Otherwise they vanish under it.
- A face plate takes only the light half of its ramp, so give a `low` well under its foot.
- Stacked parts of one color each take a whole ramp, so a dark foot meets a light head at every joint:
  storeys, a tree's tiers.
- A lit top face is the ramp's lightest color. So a rim or a roof reads as a bright band from above.

## Detail

- Big, middling, small: one mass of half the piece or more, 2 to 4 parts of a quarter to a third of it,
  then 2 to 8 small ones of a twentieth to a tenth.
- Small ones are real things standing out: bolts, sills, mirrors, a pipe with two clamps, pebbles. They
  gather on the front and the top. Backs and sides stay almost bare, with one thing on each at most.
- Break symmetry once or twice: a pipe on one corner, two vents on a roof, planks tilted 2.5°, trees
  turned and of two heights, three pebbles by one corner and one by the other.
- A hole is a dark flat shape in a raised frame.
- What floats or lies on the ground draws in at its foot: a platform's lowest 0.2 slopes in by 0.1.

Left out: text, wood grain, brick lines on walls, leaves, panel seams, dirt, scratches, door handles,
window glass on houses, fingers but one thumb, noses, necks, ears.

## A character

- A cube is head and body in one, 0.6 a side, 0.2 off the ground, with no neck. Its lower half is the main color and its
  upper half white, a hard line between them.
- The face is a gold plate, 0.44 square, its corners rounded by 0.1, in the middle of the front.
- The eyes are two ink squares of 0.075, their middles 0.21 apart and a little over the plate's middle. The mouth is one
  flat bar with turned-up ends, 0.2 wide and 0.04 tall, 0.11 under them. Nothing else is on it.
- Arms are blocks 0.125 thick and 0.25 long, one thumb each, out of white eight-sided cuffs of 0.25. Legs
  are blocks 0.15 wide and 0.2 long, a foot 0.075 further forward.
- One silly thing goes on top: a knob of 0.2 on a stalk 0.07 thick. It trails by 10° to 15° as the body moves.
- It moves fast and stiff: a walk's cycle is 0.45 s, its legs swing 43° each way, and its body bobs 0.1 twice.

## A worked example: a mailbox, 1 m tall

1. **Big**: the box, over half the piece, `blue` over its own height.
2. **Middling**: a lid 0.03 larger all round, `steel`, so the front has a pale rim. A post fatter than life, `copper`. An
   eight-sided footing, `stone`, narrower upward.
3. **Small**: an ink slot, a stone knob, and a flag in `red`, the one warm bright part, on one side only.
4. **Check**: blue meets steel, copper meets blue's dark foot, stone meets copper. The back is bare. No part is under 0.05.

```lua
local K = gg.toys
local round = K.outline(0, 0.72, 0.44, 0.52, { 0.2, 0.05, 0.05, 0.2 }, 4)
local lid = K.outline(0, 0.72, 0.5, 0.58, { 0.23, 0.07, 0.07, 0.23 }, 4)
return {
    K.ramp(gg.slab({ 0, 0, 0 }, round, 0.68), "blue"),
    K.ramp(gg.slab({ 0, -0.34, 0 }, lid, 0.07), "steel"),
    K.mark(-0.375, K.outline(0, 0.82, 0.24, 0.05, 0.02), "ink"),
    K.ramp(K.disc(8, { 0, -0.39, 0.6 }, 0.05, 0.06), "stone"),
    K.ramp(K.box({ 0, 0, 0.27 }, { 0.16, 0.16, 0.42 }), "copper"),
    K.ramp(K.facets(8, { 0, 0, 0 }, 0.24, 0.17, 0.1), "stone"),
    K.ramp(K.block({ 0.25, 0.08, 0.86 }, { 0.05, 0.07, 0.4 }, 0.01) + K.block({ 0.25, -0.02, 0.99 }, { 0.05, 0.26, 0.15 }, 0.01), "red"),
}
```

# Scenes in this style

These hold for people and beasts too, and make pieces by different hands look like one game.

## Color: calm ground, clear things

| What | Color |
|---|---|
| Grass | `#7dbb58`, its tufts `#92cc69` and `#69a84a`. Never saturated, never dark |
| Dirt, paths, fields | `#c8996a`, crumbs `#b78556` and `#dcb183` |
| Paving, stone floors | `#b4bbd2`, joints `#99a1bc`, one slab in eight a shade lighter |
| Floorboards | `#d39d76`, joints `#bd8561`, boards 0.25 m wide. The `copper` ramp is too loud over a whole floor |
| Sand; shallow, open water | `#efd8a1`; `#74cfe9`, `#4aa9dc`, foam nearly white |
| Bare rock underfoot; a mountain's mass; a cave's floor | `#a3abc6`; `#7f86a2`; `#5f5b78` |
| A wood's floor | `#54994f`, so that its trees read as one mass |
| Rock, cliffs, ruins | `stone` ramp, tops grassed or `steel` |
| House walls | Cream plaster `#f2e3c6` with `bark` beams, or `copper` brick. Their tops a step darker |
| Roofs | `red` ramp, tiles 0.25 m wide in rows, each row dark at its foot. `blue` for a shop or a hall |
| Trees | Crown in 2 or 3 fat clumps of `green`, trunk `bark`, 2 to 2.6 m tall. A fir has 3 tiers |
| Metal, machines | `steel` and `stone`, with `gold` for what moves or warns, and one color for what a machine does |

- **Contrast says what matters.** Ground varies by 0.03 in lightness, props by 0.15, people and what a player uses by
  the whole range. If the ground catches your eye, calm it.
- A ground tile has at most 3 motifs a metre, large and soft-edged. No noise on any surface.
- One warm accent a view, at the focal point.

## Size

People are 1.0 to 1.7 m. A door is 1.1 m wide and 1.9 tall, a wall 1.5 seen from above with its top cut flat, a table 0.75
high, a bed 1.0 by 2.0, a lamp post 2.4, a stall 2 wide, a well 1.4 across, a barrel 0.7 by 0.9, a crate 0.8.

## Light

By day, `Environment`'s light is near white and warm, and colors show as they're
painted. At dusk or night, keep the darkest ground at a third of its day color, tint it blue, and let lamps bring the
true colors back in wide, soft pools. Bloom stays low. Shadows are soft, blue and never black.

## Composition

A clear focal point, a path that leads to it, and a frame: trees, a wall or a roof cropped by the view's edge. Group
props in threes of unlike height. Leave quiet ground round people. Text stands on calm ground or a plate.
