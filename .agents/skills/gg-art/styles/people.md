# Toy people: the rules

A toy person is a big square head with a plain face on a small stout body, dressed in 4 or 5 fat pieces of clear
color. The head says who they are. From above it's half of what's seen.

Build from `gg.people` in a `.model` file, on the bones and clips of `gg.biped`, with the edges that `toys.md` explains. Start from
the [gardener](#a-worked-example-a-gardener-155-m) or the [fox](#a-worked-example-a-fox-05-m), to copy and change. Look at
a piece in the game's own look, then from the side:

```sh
gg art model FILE.model --look toy --clips idle,walk --out x.png
```

A recipe needs `clips`, and no `directions`: the look turns it to eight sides, so it walks diagonally too.

## The six that matter most

1. **The head is 38 to 50% of the height**, `heads` 2.6 to 2, as wide as it's tall, and flat in front. Never an
   egg.
2. **Eyes are two plain black ovals, low and wide apart.** No whites, no lashes. One white glint each.
3. **One big mark a person, on or by the head**: a brimmed hat, a beard, a bun, spikes of hair, a helmet.
4. **Every part is one ramp, dark at its foot and light at its head.** Parts that touch differ in lightness.
5. **Hands and feet are big blocks, arms hang well clear of the body.** No fingers but a thumb, no neck.
6. **What's over the face from above hides it.** A brim hides as much face as it sticks out.

## The kit

`local P, K = gg.people, gg.toys`. A person is `P.person{...}`, then a call for each thing worn. A color is a ramp's name. What
has `?` may be left out. A wrong name's error lists the right ones.

| Call | What it takes |
|---|---|
| `P.person{...}` | `height` in metres, `heads`, `build`, `belly`, `skin`, `brow`, `stern`, `smile`, `cheeks`, [the head and face](#another-head-another-face), `girth`, `limbs`, and `gg.biped`'s: `shoulders`, `hips`, `arms`, `legs`, `hands`, `feet`, `hunch`, `bounce`, `spread` (its arms, 30°), `carry`, `walk` |
| `p:hair(style, color)` | `crop` `tufts` `swept` `curls` `ring`, which is bald on top; `bob` `parted` `bun` `long` |
| `p:beard(style, color)` | `short` `full` `goatee` `moustache` |
| `p:hat(style, color, trim?)` | `straw` `rain` `wool` `flat` `puff` (a cook's) `scarf` `band` `hood` `pointed` (a wizard's) `hard` `miner` `kettle` `helm` `horned` |
| `p:doff(clip, function() p:hat(...) end)` | What's put on in there is off in that clip, or a list of them, and the hair whole: a hat in `"sleep"` |
| `p:trousers(color, short?)`, `p:boots(color, tall?, top?)` | `tall` is 0.12 for a shoe, 0.3 to the knee |
| `p:coat(color, {hem, flare, sleeves, cuffs, collar, trim}?)` | A shirt, a tunic, a gown. `sleeves` are `"long"`, `"short"`, `"wide"` or `"none"`, the last three colors |
| `p:hands(color?)` | Arms and hands, always. With a color they're gloves |
| After the coat | `p:vest(color, hem?)` `p:apron(color, {hem, low, ties, pocket}?)` `p:belt(color, buckle?)` `p:pouch(color)` `p:badge(color)` `p:shawl(color, trim?)` `p:mantle(color?)` `p:cape(color, {hem, torn, trim}?)` `p:pack(color, roll?)` `p:armor{chest, trim, shoulders, arms, knees, straps}` |
| `p:neckerchief(color)`, `p:scarf(color, under?)`, `p:glasses(color?)` | A scarf's ends fly behind |
| `p:hold("l" or "r", thing, ...)` | `sword` `dagger` `axe` `hammer` `pick` `spear` `fork` `hoe` `staff` `cane` `bow` `ladle` `basket` `shield`, then its colors |
| `p:tool(thing, clip)` | In hand as that clip plays, on the back otherwise: `p:tool("pick", "dig")` |
| `p:idle{breaths, blinks, change}` | Blinks at those shares of the clip. `change(pose, t)` poses it, by `P.turn`, `P.aim` and `P.pulse` |

**A shape of your own** goes on by one of these, in units that fit any person:

| Call | Its units and origin |
|---|---|
| `p:on_head(shape)` | The chin's middle is 0 and the crown z = 1. The face is at y = -0.39, `P.face(x, z)` exactly |
| `p:on_body(shape, "chest" or "hips")` | The ground is z = 0 and the chin z = 1 |
| `p:put(place, shape)` | Body units, made at the origin. A wrong place's error lists them |
| `p:hold("r", function() return shape end)` | Body units, the grip at 0, standing up z. `hair`, `beard` and `hat` take one too. A hat's fourth argument, `press`, is how high it comes down on the hair, 0.7: without it, hair shows through |

## Proportions and the face

The kit holds a person's proportions. You set `heads`: a child 2, a stooped old one 2.15, a farmer 2.3, a big smith 2.45, a tall
guard 2.6. Heights in metres: child 1, grandmother 1.25, farmer 1.5, smith 1.6, guard 1.7. At 64 pixels a metre from above, a
farmer is 130 tall, his hat with him.

- In shares of the head, up from the chin: mouth 0.17, cheeks 0.235, nose and ears 0.3, eyes 0.385 and 0.2 from the middle,
  hairline 0.77. A longer nose covers the mouth from above. Hair any lower darkens the face.
- **Brows carry the mood**: `stern = 1` drops their inner ends 5°, 2 is angry, -1 is kind or worried. `smile` is 1, 0 for a guard.
  A stern man has `cheeks = 0`. A child has `eyes = 1.15`. Under a big beard, set `mouth = false`.

## Another head, another face

A game's people needn't have this face, and rules 1 and 2 above are this face's alone. Settle one with the look,
keep it in a module, and hold everyone to it.

| Setting | Names | Its settings, times the usual but for `up`, in heads |
|---|---|---|
| `head` | `"toy"` `"round"` `"square"` `"long"` `"heart"` `"broad"` | `wide`, `deep`, `tall`, `jaw`, `square` (-1 a ball, 1 a block) |
| `eyes` | `"oval"` `"round"` `"dot"` `"almond"` `"narrow"` `"open"` (with whites) | `size`, `wide`, `tall`, `apart`, `up`, `tilt` in degrees, `color`, `white`, `glint`, `pointed` |
| `brows` | `"thick"` `"thin"` `"bushy"` `"short"` | `wide`, `thick`, `up` |
| `nose` | `"wedge"` `"long"` `"broad"` `"button"` | `size`, `wide`, `long`, `up` |
| `mouth` | `"line"` `"small"` `"broad"` `"open"` | `wide`, `up` |
| `ears` | `"round"` `"pointed"` | |

- Each takes a name, `"none"`, or a table that may be `like` a name:
  `eyes = { like = "almond", color = "moss", apart = 0.9 }`. `eyes = 1.15` and `nose = 1.4` are sizes alone.
- Each takes a function too. `head = function() return gg.ellipsoid({0, 0, 0.5}, {0.5, 0.4, 0.5}) end` gives the
  bare skull, its chin at 0 and its crown near 1, which the kit paints in the skin. In a list, the shapes after
  it are laid as you painted them. The others give a shape at the origin, painted, its front to -y.
- **Hair, hats, beards, ears and glasses fit whatever head it has.** They're made round `P.skull`, which is then
  this person's.
- **`heads` over 3 is taller and slimmer**, down to a usual body's limbs and hands at 6. `girth` and `limbs`
  thicken or thin its trunk and its arms and legs, and `hands` and `feet` are its own.

An elf, 2 m tall, in a look whose palette has an `elf`:

```lua
local P = gg.people
gg.toys.color("elf", "#7f9fc4")   -- or in the look's palette
return P.person{ height = 2, heads = 4.4, build = 0.7, skin = "elf", brow = "bone", cheeks = 0, carry = "up", head = "long", ears = "pointed",
        eyes = { like = "almond", color = "cocoa", apart = 0.9 }, brows = "thin", nose = { like = "long", size = 0.8 }, mouth = "small" }
    :trousers("cocoa"):boots("cocoa", 0.3, "plum"):coat("plum", { hem = 0.24, trim = "bone" }):belt("cocoa", "steel"):hands()
    :hair("long", "bone"):hold("r", "staff", "elf"):model()
```

## Color

[Toys](toys.md#color) says how a game's own colors come from its look. The kit's:

| For | Ramps |
|---|---|
| Skin | `fair` `rosy` `tan` `brown` `dark` |
| Hair | `blond` `straw` `ginger` `chestnut` `raven` `grey` `silver` |
| Cloth | `white` `cream` `mustard` `gold` `rust` `red` `crimson` `scarlet` `plum` `violet` `navy` `blue` `sky` `leaf` `moss` `coal` |
| Leather, metal | `belt` `cocoa` `hide` `fur`; `iron` `polish` `steel` `brass` |
| Beasts | `marmalade` `ginger` `bristle` `soot` `night` `web` `goblin` `jelly` `ember` `venom`; pale: `tusk` `horn` `bone` `belly` |

- 4 to 6 ramps a person, skin and hair among them. One is bright, and it takes a quarter to a third of the figure:
  the coat, or the overalls.
- **Skin, hair and hat differ in lightness**, because they meet at the face.
- Leather browns bind it: belt, boots, gloves, straps. Gloves darker than the skin, or they read as bare hands.
- One small bright accent far from the face: a buckle, a pocket, a hem's trim.
- On grass, no large part in a mid green. On stone, no large part in plain steel.
- **Nothing pale lies flat on the chest under a white-haired face**: it reads as a beard. Open it in front.

## Clothes

| Piece | Cut |
|---|---|
| Coat | `hem`, in body heights: 0.4 a shirt, 0.3 a tunic, 0.24 a surcoat, 0.06 a gown or a robe. `flare` 1.1 to 1.4 |
| Hem | Boots' tops end 0.06 under a short hem, or they come through it in a stride |
| Hat | It sits high and tilts back 10° to 20°, its brim's front edge over the brows. Its band is the accent |
| Hood | Its edge, `trim`, is of another ramp, so that it frames the face |
| Tool of your own | Half as fat again as life: a pole is 0.075 thick |

## What makes one person differ from the next

Change at least 4 of these, 2 of them in the outline. A figure recolored is the same person.

- **Height and `build`**: from 1 m and 0.9 to 1.7 m and 1.55. Two adults of a set differ by 0.1 m or more.
- **The top of the head**: brim, dome, bun, spikes, cap, hood.
- **The hem**: legs seen to the knee, a tunic, a gown to the ground.
- **What's in the hand**, and how it's carried: `"up"` for a pole, `"down"` for a hammer.
- **Arms**: bare, sleeved, gloved, plated. **Belly**: 0.35 is stout, 0.7 a barrel.
- **Posture**: `hunch = 18` is old. `bounce = 1.8` is a child, 0.6 is slow.

Test it: fill the set in black, from the front and the side. Each must have a name.

**A woman** has hair that frames the face, `"bob"`, `"parted"`, `"bun"` or `"long"`, thinner brows by `stern = -0.5`, and
`shoulders` 1.05 beside `hips` 2.0. The hem says more: 0.2 or lower, with `flare = 1.25`. No lashes, no lips, no waist cut in.
**Middle age** is `belly` 0.3 to 0.5, `heads` 2.3, a set hairline, `"parted"` or `"ring"`, and grey at one place: brows or beard.

**A sword** is a thin line from the front, its edge forward. `p:hold("r", "sword", "polish", "belt", 35)` turns its flat out.

**In a 3D game**, give `P.person{ step = 0.04 }`, a 40th of the height: 5,000 to 14,000 triangles, not 50,000. Strike with
`slash`, `cast` or `bow`: `smash` and `build` lift both hands through the head.

## Mistakes that give a newcomer away

- **Arms lost in a coat of their own color.** Leave `spread` alone, and give the coat `cuffs`, or bare hands and a belt.
- **Long hair with a wide hat**: they close round the face like a helmet. Under a brim, `crop`, `bun` or a beard.
- Hair of your own in one smooth shell. Give it 2 to 8 big pieces, never strands.
- All one value: mail, plate and gloves in one grey. Put dark cloth between two plates.

## A worked example: a gardener, 1.55 m

White meets navy meets skin, so each edge reads. The pipe is his own: a stem forward from the corner of the mouth, and a bowl on its end.

```lua
local P, K = gg.people, gg.toys
local p = P.person{ height = 1.55, heads = 2.4, build = 1.15, belly = 0.7, skin = "tan", brow = "chestnut" }
p:hair("crop", "chestnut"):hat("straw", "straw", "rust"):beard("moustache", "chestnut")
p:trousers("coal"):boots("cocoa", 0.14):coat("white", { hem = 0.34 }):hands()
p:vest("navy"):pouch("belt"):hold("r", "hoe")
p:on_head(K.ramp(gg.tube{ { 0.12, -0.38, 0.16, 0.03 }, { 0.22, -0.62, 0.12, 0.03 } }, "cocoa"))
p:on_head(K.ramp(K.facets(8, { 0.22, -0.64, 0.07 }, 0.065, 0.085, 0.18), "copper"))
return p:model()
```

## Beasts

A beast is a toy person's cousin: one big square head on a stout body, few plain blocks, one ramp each. `gg.beasts` puts
them on a ready body's bones and clips. Leave out the body's own skin: it's too lean and smooth.

- **The head is 35 to 45% of what's seen from the front**, as wide as the body or wider, a block with corners cut by a
  quarter. A muzzle is a second block, half as wide, low on the first. Set the body's `head` 1.2 to 1.6, `neck` 0.35 to 0.6.
- **Eyes say friend or foe.** Friends and proud beasts have a person's black ovals and glints, 1.25 to 1.5 times as big, under
  heavy brows if they're fierce. Vermin and the dead have lamps: `glow`, one hot color, small for a brute and big for a spider.
- **One mark a beast, seen in black**: a cat's ears, a boar's tusks, a goblin's ears, a slime's curl, a dragon's horns. Make it
  half as big again as you first think. A row of spikes down the back is a second one, for fierce ones only.
- **Legs are short and fat, dark where they meet the body, and end in blocks** wider than the leg by half: `legs` 0.8, `limbs`
  1.7. Feet in another ramp, hooves near black, paws white. Claws are 2 or 3 spikes, never more.
- **Color**: one main ramp over three quarters of it, a pale one for the belly, muzzle or horns, one hot accent. The main
  one stands off the ground it's met on: no green beast on grass, unless its clothes break it, as a goblin's do.
- **Pale parts are ivory, `tusk`**, never white. Bellies are plates that stand out, each a ramp of its own.
- **A mouth is two teeth.** Two tusks up from the jaw or two fangs down. No tongue, no row of teeth.
- **Goblins and skeletons are people**: `P.person` with a ramp for skin, `ears = "pointed"` or `"none"`, and
  their own sockets or bones.

| Call, in metres | What it does |
|---|---|
| `B.beast(body, step?)` | `gg.quadruped`, `flyer`, `crawler` or `blob`, which [the bodies' page](../../gg-model/bodies.md) lists. `step` is for a 3D game |
| `c:at(bone, along?)` | Where a bone is, as `{x, y, z}`, from 0 to 1 along it. `gg art model` prints a body's bones |
| `c:on(shape, bone, soft?)` | A block on a bone. `{"hips", "chest"}` bends it. `true` puts a left one on a left bone, and the right one |
| `c:legs(bones, {top, foot}, color, {wide, deep, tall}, shoe?)` | A pair of legs, and their feet's size |
| `c:tail(color, foot, tip, tipped?)` | Two thicknesses, and its end's color |
| `c:spikes(a, b, count, tall, color, bone)` | A row from place to place |
| `c:wings(color, {deep, edge, skin, out}?)` | A flyer's, open as it flies and shut on its sides as it stands (never, with `legs = 0`), `out` from its middle. `skin = true` for a bat's |
| `c:walkers(color, tips, thick)`, `c:claws(color, size)` | A crawler's legs, and its pincers if it has `claws` |
| `c:head(size, from?, bone?)` | How tall, and its chin's place if not the body's own. A crab's or a slime's is on `"body"` |
| `c:face(shape)` | On the head, in its units, as a person's. First the block that has the eyes: the head, or a crab's stalks |
| `c:eyes{x, y, z, size, glow, brow, stern}` | They lie on that block |
| `B.block(at, size, round?)`, `B.post(a, b, foot, head?, sides?)` | A head, a paw; a limb, or with a head of 0 a spike |

Heights: a cat 0.55, a slime or a spider 0.7, a boar 0.9 at the shoulder, a goblin 1.2, a dragon 2.6. In a 3D game they're 3,600
to 11,000 triangles. What bends is meshed on a grid, so bend only trunks, tails and legs.

## A worked example: a fox, 0.5 m

```lua
local B, K = gg.beasts, gg.toys
local c = B.beast(gg.quadruped{ like = "wolf", height = 0.5, long = 0.75, legs = 0.8, limbs = 1.7, neck = 0.4, up = 55, tail = 1.1, lift = 40 })
local hips, chest = c:at("hips"), c:at("chest", 1)
c:legs({ "upper.l", "fore.l", "hand.l" }, { 0.06, 0.05 }, "ginger", { 0.12, 0.14, 0.08 }, "cocoa")
c:legs({ "thigh.l", "shin.l", "foot.l" }, { 0.075, 0.05 }, "ginger", { 0.12, 0.14, 0.08 }, "cocoa")
c:on(K.ramp(K.soft({ 0, (hips[2] + chest[2]) / 2, 0.36 }, { 0.3, hips[2] - chest[2] + 0.24, 0.3 }, 0.1), "ginger"), { "hips", "chest" }, 0.08)
c:on(K.ramp(B.block({ 0, chest[2] - 0.07, 0.34 }, { 0.2, 0.1, 0.22 }), "white"), "chest")
c:tail("ginger", 0.05, 0.1, "white")
c:head(0.38)
c:face(K.ramp(B.block({ 0, 0, 0.45 }, { 1.05, 0.8, 0.8 }, 0.2), "ginger"))
c:face(K.ramp(B.block({ 0, -0.5, 0.2 }, { 0.46, 0.4, 0.28 }, 0.1), "white"))
c:face(K.flat(B.block({ 0, -0.7, 0.32 }, { 0.16, 0.1, 0.11 }, 0.03), "ink"))
local ear = gg.slab({ 0, 0, 0 }, { { -0.2, 0 }, { 0.2, 0 }, { 0.06, 0.5 } }, 0.16)
c:face(K.ramp(ear, "cocoa", 0.5, 0.2):turned("y", 10):moved({ 0.26, 0.05, 0.8 }):mirrored())
c:eyes{ x = 0.27, z = 0.45, size = 1.3 }
return c:model()
```
