---
name: gg-model
description: "Making a GGEngine game's models as text: characters, animals and monsters on ready bodies that already walk, run and fight, props, buildings and plants, and ground that joins: platforms, grounds, cliffs, walls and bridges for tile maps. In `.model` files of Luau that the engine meshes itself, for 3D games and for sprites. Read before making or changing anything with volume."
---

# Models

A `.model` file is Luau that returns shapes. The engine meshes them, so nothing else runs, and nothing
is exported. A game loads the file as it loads a glTF model, and an edit shows in the running game in
about half a second. The baker draws the same file into sprites.

## The loop

```sh
gg art model art/hero.model --look dusk    # read the PNG it names as `view` (or --out), and the
                                           # `findings` in what it prints
gg art build hero                          # a 2D game: the recipe bakes the game's sheet
```

0. Pick a style in the gg-art skill, and read its rules: `gg.toys`, `gg.people`, `gg.beasts`, `gg.diorama` and `gg.flat` make its pieces.
1. Name the 3 to 5 parts the thing is known by: a bat's ears, two wings, fangs. Make those first.
2. For anything that lives or walks, start from [a body](#bodies): it has the bones and the clips.
3. Block out the rest in big shapes with flat paint. Look at the view: eight sides, then the clips.
4. Fix the proportions, then blend, detail and paint. Then add bones and clips of its own.
5. Read the view after every change. Trust what you see over what you meant.
6. Fix each finding, or know why it's right: `model.hidden` (inside another shape), `model.floats`,
   `model.thin` (too thin to mesh), `model.below` (under the ground), `model.heavy` (over 50,000
   triangles in a game, whose costliest lines `in_game` lists). Each names its line. A `view.jump` at a snap you meant, such as a bite, is right.

A 3D game keeps the file under its asset root and uses it as any model. A 2D game keeps it in `art/`,
beside its recipe, `art/hero.art`:
`(bake: Some((models: ["hero.model"], sheet: "textures/hero", look: "dusk", front: Some(-60.0))))`.

## Bodies

A body is made, rigged and animated: you set its proportions and dress it. Bodies of one kind have the
same bones and clips, so a game swaps one for another and keeps its code.

```lua
-- A goblin raider, 1.1 m tall.
local b = gg.biped{ like = "goblin", height = 1.1, build = 1.1 }
local skin = b.skin:paint("#7fae4d"):mottled(0.08, 9):spot(b.mouth, "#33401f", 0.004)
local vest = b:cover({"trunk"}, 0.02):paint("#7a4a2c"):mottled(0.12, 12)
local kilt = b:skirt(0.24, 1.25):paint("#5a3a4a")
local cap = b:cover("head", 0.025):above(b.at.brow[3]):paint("#8a3a2a")
local tuft = b:strand("crown", "tuft", {{0, 0, 0, 0.04}, {0, 0.1, 0.1, 0.05}, {0, 0.26, 0.02, 0.01}}, 0.5):paint("#d8a03a")
local club = gg.capsule({0, 0, -0.08}, {0, 0, 0.4}, 0.025, 0.06):paint("#6b4a30")
return {
    body = b,
    parts = { skin, b.eyes:paint("#fff3a8"), b.pupils:paint("#241a2e"), vest, kilt, cap, tuft, b:on("held.r", club) },
}
```

| Make | `like` | Clips |
|---|---|---|
| `gg.biped` | `hero` `child` `chibi` `toy` `adult` `dwarf` `goblin` `ogre` `skeleton` `robot` | `idle` `guard` `walk` `run` `sneak` `jump` `fall` `land` `roll` `slash` `stab` `smash` `punch` `bow` `shoot` `cast` `block` `hurt` `die` `cheer` `wave` `talk` `sit` `climb` `swim` `dig` `build` `tend` `carry` `hold` `eat` `sleep` |
| `gg.quadruped` | `wolf` `dog` `cat` `horse` `deer` `cow` `pig` `bear` `mouse` | `idle` `walk` `trot` `run` `sneak` `jump` `fall` `land` `bite` `stomp` `hurt` `die` `eat` `call` `sit` `sleep` |
| `gg.flyer` | `bird` `eagle` `duck` `bat` `bee` `dragon` | `idle` `walk` `rise` `fly` `hover` `glide` `dive` `attack` `hurt` `die` |
| `gg.crawler` | `spider` `beetle` `ant` `crab` `scorpion` | `idle` `walk` `run` `jump` `attack` `hurt` `die` |
| `gg.blob` | `slime` `ghost` | `idle` `walk` `jump` `fall` `land` `attack` `hurt` `die` |
| `gg.serpent` | `snake` `cobra` `worm` `eel` | `idle` `walk` `attack` `hurt` `die` |

**Settings** go over `like`'s, so give only what differs. `height` alone is in metres, to a quadruped's
shoulder and to any other's crown (a serpent has `long`). The rest are **times the usual, not metres**:
`span = 1.2` is a wing a fifth longer, 0.7 is slight and 1.5 is a lot. A wrong name's error lists them all.

- Biped: `heads` tall (3 a cartoon, 5 a hero, 7.5 a person), `build` (how thick), `shoulders`, `waist`,
  `hips`, `belly` (from 0), `neck`, `arms`, `legs`, `hands`, `feet`, `eyes`, `nose` (0 for none), `ears`
  (`"round"`, `"pointed"`, `"none"`), `stern` (its brows: 1 usual, 0 calm, -1 gentle, 2 angry). `flesh = "bones"` is a skeleton: skull, ribs and limb bones. `carry` is
  how it holds things as it walks: `"down"` for a sword, `"up"` for a staff or a torch, `"ahead"` for a gun or
  a lantern.
- Quadruped: `long`, `build`, `front` (how heavy its chest is), `belly` (from 0), `legs`, `limbs` (how thick),
  `feet` (`"paw"`, `"hoof"`), `neck` (its length), `head`, `muzzle`, `snout` (how broad), `ears`, `tail`,
  `bush`. In degrees, `up` is how the neck rises and `lift` how the tail does.
- Flyer: `span`, `chord`, `wings` (`"feather"`, `"skin"`, `"insect"`), `mouth` (`"beak"`, `"muzzle"`,
  `"none"`), `ears` (`"none"`, `"pointed"`, `"horns"`), `long`, `build`, `neck`, `tail`, `legs`. `upright` is how it
  stands, in degrees.
- Crawler: `pairs` of legs, `reach`, `knees`, `abdomen`, `mouth` (`"fangs"`, `"jaws"`, `"none"`), and from 0
  `claws`, `sting`, `feelers`. Blob: `wide`, and from 0 `floats`, `arms`. Serpent: `thick`, `raised`, and from
  0 `hood`.
- How it moves: a biped's `hunch`, `lean` and `spread` in degrees, the last to hang its arms clear of a wide coat,
  `blink`, the breaths of `idle` to a blink (0 for none), and its `stance`, `bounce`, `sway` and `swing`. `walk`,
  `run` and `fly` are the game's own speeds in metres a second. Give them, and its feet don't slide.

**Its shapes** are bare. Paint them, and they carry their bones.

- As a biped sleeps, and as it blinks with `blink` set or `like = "toy"`, its eyes shut: `b.eyes` and `b.pupils` go, and `b.lids` shows, once you paint it.
- `b.skin` is all of its body, melted together. `b.eyes`, `b.pupils`, `b.brows`, `b.hair` (short), `b.beard`,
  `b.beak`, `b.wing`, `b.fangs`, `b.hooves` and the like are apart. `b.mouth` is for `:spot`,
  as `b.skin:paint("bone"):spot(b.mouth, "ink", 0.004)`: a biped's lips, or a skeleton's sockets and teeth.
  Size eyes by the `eyes` setting. A pale belly is `b.skin:paint(back):facing({0, 0, -1}, belly)`.
- `b:cover({"trunk", "upper"}, 0.02)` is clothes: those parts, that much larger. A biped's parts are
  `head`, `neck`, `chest`, `belly`, `hips`, `upper` (arm), `fore`, `hand`, `thigh`, `shin`, `foot`. Its `trunk`,
  `arms` and `legs` are three each. Give an outer garment 0.015 more than what's under it.
  - Its sleeves and trouser legs are surfaces of their own, so they don't tear from what they touch as
    the body moves. For shapes of your own that touch at rest and part in a clip, `gg.apart({a, b})`.
  - Cut it level, by the body's places: boots are `b:cover({"foot", "shin"}, 0.02):below(b.at["knee.l"][3] - 0.05)`.
  - Trousers are `{"hips", "thigh", "shin"}`, and a shirt `{"trunk", "upper"}`, or skin shows between.
  - A hood is `b:cover({"head", "neck"}, 0.04)` less a big box before the face, as `- gg.box(...)`. Cut below the
    brow, or the face goes too.
  - Keep a piece of it with `:meet(gg.box(...))`: an apron is `b:cover({"trunk", "thigh"}, 0.04)` met with a
    box in front, a face plate the head's cover met with one over the brow.
- `b:band(place, wide, thick)` wraps the body there: a belt, a collar, a harness, a cuff.
- `b:skirt(hem_z, flare?)` and `b:cape(hem_z, width?)`, a biped's, swing as it moves. `hem_z` is how high over
  the ground they end: 0.1 reaches the ankles. For a torn hem, `:cut` notches into it.
- `b:strand(place, name, {{x, y, z, radius}, ...}, loose?)` hangs a plume, a braid, a tail of hair, a scarf or
  a chain from a place, its points from there. It swings by itself. A braid's radius is 0.03 to 0.05.
- `b:spines(count, shape, { from = 0.1, to = 0.9, small = 0.45 }?)` stands a row of a shape down the back, on
  the skin: a mane, a dragon's plates, crystals. 0 is the head and 1 the tail's end. `small` is the end
  ones' size. Make the shape standing up z at the origin, such as a cone.
- `b:on(place, shape)` puts a shape made round the origin there, on its bone. `b:fit(place, shape)` sizes it
  too: make it for a part 1 m from its middle to its side, and one hat fits every head.
- **A tool shows only as it's used**: `b:on("held.r", pick, { only = "dig" })`, or `{ only = {"dig", "smash"} }`. What's
  taken off is `{ without = "sleep" }`, as a hat or a pack. `b:fit` takes them too, and so does a bone: a blanket's is
  `blanket = {{0, -0.2, 0}, {0, -0.2, 0.2}, only = "sleep"}`.
- `b.at.belt` is a place's `{x, y, z}`, and `b.radius.head` how wide the part there is. Bands go round those
  in bold. Those after "sides" take `.l` or `.r`, as `b.at["knee.l"]`.

  | | Places |
  |---|---|
  | Biped | `head` `crown` `brow` `face` `chin` **`neck`** **`chest`** `back` **`belt`** `tail`; sides `shoulder` `elbow` **`wrist`** `hand` `held` `shield` (outside the forearm) **`knee`** **`ankle`** `foot` |
  | Quadruped | `head` `crown` `brow` `nose` `mouth` **`neck`** `mane` `withers` `chest` **`girth`** `back` `rump` `root` `tail`; sides `tusk` `horn` `ear` `shoulder` **`wrist`** `hip` **`hock`** |
  | Flyer | `head` `crown` `brow` `mouth` **`neck`** `chest` `back` `belly` `root` `tail`; sides `foot` |
  | Crawler | `head` `crown` `mouth` `shell` `abdomen` `back` `sting`; sides `claw`, `knee1` on |
  | Blob, serpent | `crown` `face` `middle`; `head` `crown` `mouth` `middle` `tail` |

- **Its bones**, for `shape:bone(...)` and clips of your own. Biped: `hips` `chest` `head`, and sides `thigh` `shin`
  `foot` `upper` `fore` `hand` `held`. `gg art model` prints every body's.

- Make what's `held` standing up, its grip at the origin: a sword's blade goes up z, its edge toward y. A
  tusk or a horn curves up z from the origin too.

- What's apart, by kind. Quadruped: `eyes` `pupils` `nose` `hooves`. Flyer: `eyes` `pupils` `wing` `coverts`
  `beak` `jaw` `tail`, and with skin wings `fingers` `nose` `ears` (a dragon's horns, claws and teeth, or a bat's ears). Crawler: `eyes` `small_eyes` `pupils`
  `fangs` `feelers` `sting`. Blob: `eyes` `pupils` `mouth`. Serpent: `eyes` `pupils` `tongue`.

**Its clips** all come unless you list some: `clips = { "idle", "run", spin = {...} }` takes two and adds one.
One of your own with a body's name goes over it. `gg art model` shows `idle`, `walk` and `run`. For the
rest, `--clips slash,die` or `--clips all`. A recipe bakes those its `clips: ["idle", "run"]` names, in
that order. Bake a few to a sheet: a clip costs its frames times its directions.

A biped's work, each a loop. Put each tool on for its own clip: `b:on("held.r", pick, { only = "dig" })`.

| Clip | What it does | In its hands |
|---|---|---|
| `dig` | Swings from over a shoulder to what's in front | Right: a pick, an axe or a hoe, in both |
| `build` | Taps at what's in front | Right: a hammer |
| `tend` | Busy at a bench or a stove, waist high | |
| `carry`, `hold` | Walks and stands under a load on its head, both hands up to it | |
| `eat` | Sits on a seat as high as its knees | Left: a bowl. Right: a spoon |
| `sleep` | Lies on its back on the ground, its middle over the origin, its head to the back | |

## Space

Metres. x is the model's **left**, y its **back**, z up. Its front faces **-Y**, its feet at z = 0. So a
nose is at a negative y, and an eye must reach further forward than the face it's on.

## A file

```lua
-- A wax candle, 0.9 m tall.
local wax = gg.capsule({0, 0, 0.3}, {0, 0, 0.6}, 0.28, 0.24):blend(gg.torus({0, 0, 0.72}, 0.19, 0.06), 0.08)
    :paint("#f6e2bc"):fade(0.45, 0.1, "#c58f7e"):mottled(0.05):surface{ rough = 0.45 }
local eyes = gg.ellipsoid({0.1, -0.27, 0.5}, {0.045, 0.03, 0.075}):paint("#21122b"):mirrored()
local flame = gg.tube({{0, 0, 0.82, 0.05}, {0, 0, 0.92, 0.09}, {0.02, 0, 1.12, 0.01}})
    :paint("#ffd25a"):surface{ glow = 3, glow_color = "#ffb03a" }:bone("flame")
return {
    parts = { (wax + eyes):bone("body"), flame },
    bones = { body = {{0, 0, 0.05}, {0, 0, 0.75}}, flame = {{0, 0, 0.8}, {0, 0, 1.1}, "body"} },
    clips = { idle = { seconds = 1.2, poses = {
        { 0, body = {} },
        { 0.5, body = { stretch = 0.94 }, flame = { turn = {0, 10, 0}, stretch = 1.15 } },
    } } },
}
```

A file may return one shape, a list of shapes, a table of `parts`, `step`, `body`, `bones` and `clips`,
[a flat drawing](#flat-art), or [a set](#ground-that-joins) of pieces for a tile map.
Everything chains, and each method gives a new shape, so keep the result. Anything in `?` may be left
out. A mistake is an error with its line and what would do. What a file prints comes back as `printed`.

### Shapes

| Make | |
|---|---|
| `gg.sphere(at, radius)`, `gg.ellipsoid(at, {rx, ry, rz})` | Heads, bodies, eyes |
| `gg.box(at, {wide, deep, tall}, rounding?)` | `at` is its middle. 0 for sharp edges |
| `gg.capsule(a, b, radius, end_radius?)` | A rounded limb |
| `gg.box(at, size, rounding, {facets, shading}?)` | Its edges cut in 1 to 4 flat `facets`: a low-poly toy's, few triangles. `{chamfer = c}` cuts them once, by `c` |
| `gg.cylinder(a, b, radius, end_radius?, rounding?)` | Flat ends. An end radius of 0 is a cone |
| `gg.cylinder(a, b, radius, end_radius, 0, {sides, turn, shading}?)` | 3 to 64 flat `sides`, corners at the radius, turned `turn` degrees. `gg.lathe` takes them too |
| `shading = "flat"` or `"smooth"` | How light crosses the edges of facets, sides and a slab. Without it, turns under 28° and rounds of 2 facets or more are smooth |
| `gg.tube({{x, y, z, radius}, ...})` | A curve through points: tails, horns, plumes, branches |
| `gg.torus(at, radius, thickness, axis?)` | Rings, belts, brims. Its hole is along `"z"` |
| `gg.lathe(at, {{radius, height}, ...}, {rounded, smooth}?)` | An outline turned round z, its points in order: skirts, bottles, hats |
| `gg.slab(at, {{x, z}, ...}, thickness, {axis, bevel, rounded, smooth}?)` | A flat outline: shields, wings, blades. Its points go from `at`. `bevel` thins its edge. `axis` is what it lies square to, `"y"`: for `"z"` they're `{x, y}`, for `"x"` `{y, z}` |

### Combining and placing

| Method | |
|---|---|
| `a + b`, `a - b`, `a:meet(b)` | Both, meeting in a crease; `a` without `b`; where both are |
| `a:blend(b, reach?)`, `a:cut(b, reach?)` | Melted together within `reach` metres (0.05); a cut with a soft edge |
| `gg.join({a, b, ...}, reach?)` | Many at once |
| `gg.apart({a, b, ...})` | Each a surface of its own, for what touches at rest and parts as it moves |
| `:moved({x, y, z})`, `:turned(axis, degrees, about?)`, `:scaled(n or {x, y, z}, about?)` | `about` is a place, the origin unless given. `scaled` asks for it where the shape is elsewhere |
| `:mirrored(axis?, about?)` | It and its image across x: make the left, `.l`, and its bones become `.r` on the right |
| `:around(count, axis?, about?)`, `:repeated(step, count)` | Rings of teeth, rows of planks |
| `:grown(by)`, `:hollow(thickness)`, `:twisted(degrees_a_metre)` | |
| `:above(z, reach?)`, `:below(z, reach?)` | Cut level: what's above that height, or below it |
| `shape:touch({x, y, z}, {dx, dy, dz})` | Not a shape: the place a line from there, going that way, meets it. For an eye on a face |
| `:bumpy(amount, scale?, {seed, octaves, drawn, axis, kind}?)` | Rough stone, bark (`drawn = 5`), fur |
| `:warped(amount, scale?, {...}?)` | Crooked edges, chipped corners. A pattern takes it too |
| `:carved(pattern, depth)` | A pattern's gaps cut into it |

Paint first, then cut: a cutter with its own `paint` colors what it cuts, as a dark mouth or an eye slit.
Noise is round unless its table says `kind = "ridged"`, for cracks, or `"cells"`, for gravel.

Patterns fill space: `gg.blocks({x, y, z}, gap, seed?)` are bricks, `gg.cells(size, gap, seed?)` cobbles,
scales or cracks, `gg.bands(width, gap, axis?, seed?)` planks and grooves, laid one after another along
`axis`: `"z"` for strata, `"x"` for upright planks and columns. Wide cells with a thin gap are cracks, and
small ones cobbles. `{ seed = 3, jitter = 0.1 }` for the seed makes pieces uneven, 0 to 1. `:warped` bends a
pattern's lines, once.

### Paint

Each goes over the last. `paint` starts afresh. A color, wherever one goes, is `"#rrggbb"` or a name in
the look's palette. Prefer the names, so that art made apart matches.

| Method | |
|---|---|
| `:paint(color)` | |
| `:ramp(foot, head, {from, to}?, axis?)` | An even gradient over the shape's own height, or between two heights. It splits no flat face |
| `:fade(from, to, color, axis?)` | Toward `color` from `from` metres to `to`. `from` above `to` fades down |
| `:mottled(amount?, scale?, {...}?)`, `:patched(color, cover?, scale?, softness?)` | Never leave a large surface flat |
| `:settled(color, reach, {strength, rough}?)`, `:worn(color, reach, {...}?)` | Dirt in hollows and joints within `reach` metres; wear on edges |
| `rough = 0.9` in the last table of `:patched`, `:spot`, `:lined`, `:facing` | How rough that paint is. In `:mottled`, how much rougher and smoother |
| `:varied(pattern, {"#a", "#b"})` | Each piece its own color among these |
| `:facing({0, 0, 1}, color, start?, end?)` | Snow, moss or dust on top; a dark underside |
| `:spot(shape, color, softness?)` | Cheeks, stripes, markings, where `shape` covers it |
| `:lined(pattern, color)`, `:varied(pattern, amount?)` | A pattern's gaps; each brick a little different |
| `:surface{rough, metal, glow, glow_color, tint}` | `metal = 1` for metal. `tint = true` where a game colors teams |

`gg.mix(a, b, share)` gives a color between. For a material used often, write a function that takes a
shape and returns it painted.

`:leaves{count, size, droop, vary, seed}` and `:blades{count, height, width, lean, tip, seed}` grow on a
shape and show in its colors. They're parts of their own: list them beside a darker solid.
`:step(metres)` meshes a part finer or coarser. These three come last, after paint and bones.

## Bones and clips

- A bone is `{start, end, parent?}`. It turns about its start. List both sides, `arm.l` and `arm.r`, even
  for a mirrored shape.
- `{start, end, "head", loose = 0.5}` swings by itself after what holds it, with no poses: tails, plumes,
  cloth, chains. 0 is stiff and 1 limp. Chain a few for a long one.
- `{start, end, "hand.r", only = "dig"}` and what it holds show in that clip alone, or in those of a list. With
  `without`, they show in all but those. What's `only` in clips doesn't show at rest.
- `shape:bone("head")` has one bone move a shape whole. `:bone({"tail1", "tail2"}, softness?)` bends it:
  each point follows the nearest, and others up to `softness` metres farther. Blended shapes with
  different bones bend at the blend. A shape without one follows the nearest that always shows.
- A pose is `{time, bone = {...}}`, time from 0 to 1 through the clip, each bone with any of:
  - `turn = {x, y, z}` in degrees and `move = {x, y, z}` in metres, along the model's axes. A negative x
    turn swings a leg to the front. A positive y turn lowers a left wing. A positive z turn opens a left
    jaw. The right side's y and z turns are the other way.
  - `aim = {x, y, z}`: the bone points that way in the model, whatever its parent does. Easier than `turn`
    for arms and what they hold. `roll` turns it about its own length.
  - `stretch`, which lengthens and thins, and `scale`.
  - `to = {x, y, z}`: the bone's end goes to that place in the model, and it and its parent bend like a knee. Give it to the
    shin, for a foot to stay planted. `bend = {0, 1, 0}` points an elbow back.
- A clip loops unless `loops = false`, which holds the last pose. Don't repeat a loop's first pose at 1.
- `speed` is the metres a second a walk goes at: its planted feet move back as fast, and loose bones trail
  by it. `grounded = true` raises the model wherever a bone would go under the ground, for falls and rolls.
- Motion eases into poses that turn back and flows through the rest. `eases = false` goes evenly.
- **`mirrored = true` for every walk and run.** Pose both sides through the first half, times under 0.5.
  The second half is the same with left and right changed over.

What keeps a clip from looking stiff. [motion.md](motion.md) has the times and the reasons: read it before writing a clip.

- **Contact, down, passing, up**, at about 0, 0.12, 0.25 and 0.38 of a mirrored walk. The hips drop at
  "down" and rise at "up". The planted foot's `to` moves straight back at an even speed.
- Chest and hips turn against each other, arms against legs. The body leans into a run.
- An attack coils fast and holds, strikes in a tenth of a second, goes past and holds again, then takes half the clip to settle.
- Squash on landing (`stretch = 0.85`), stretch in the air.

## Ground that joins

A tile map picks a piece by its neighbors. One file makes all 16, and you write only one function: it's
given a piece's ground and returns it finished. The engine cuts the pieces so that they meet.

```lua
-- A platformer's hill: earth with stones in it, grass on top.
return gg.ledge({ seed = 5 }, function(ground)
    local stones = gg.ellipsoid({0, 0, 0}, {0.07, 0.03, 0.05}):paint("#8d8577")
        :strewn{ count = 6, on = "face", seed = 2 }
    local earth = ground:paint("#7a5236"):mottled(0.14, 5):spot(gg.inside(0.29), "#3f2a25", 0.42)
        :bumpy(0.012, 9):blend(stones, 0.02)
    local grass = ground:grown(0.03):meet(gg.top(0.12)):paint("#5fa03c"):mottled(0.14, 6)
    return { earth, grass, grass:blades{ count = 90, height = 0.14, tip = "#a5d35a" } }
end)
```

| Make | For | Settings, and what they are unless given |
|---|---|---|
| `gg.ledge(settings?, make)` | A side view's ground, hills, platforms | `depth = 0.5`, front to back |
| `gg.ground(settings?, make)` | Flat ground seen from above: grass, sand, water, floors | `height = 0.03`: 0.01 for water, 0.05 for turf or stone |
| `gg.cliff(settings?, make)` | A raised step seen from above | `height = 1` |
| `gg.floor(settings?, make)` | Whole tiles seen from above, side by side in any order: slabs, gratings, belts. `make(ground, n)` is told which of `count` it makes | `count = 1`, `height = 0.03`. With `per_pixel = true` in its settings or `gg.ground`'s, and a look from straight above with no studio or ink, it's drawn from its shapes, with no mesh: detail as fine as a pixel, at up to 4,096 a metre. A look with `height: true` gives it a `.height.png` too |
| `gg.wall(settings?, make)` | The same seen from the front: a side view's back walls, lava, water | `count = 1`, `depth = 0.5` |
| `gg.sides(make)` | Walls, fences, pipes, bridges. `make` is told `joins.up`, `.right`, `.down`, `.left` and `.count` | |
| `gg.several({model, ...}, count?)` | Trees or rocks that don't join, a cell each, called `FILE_00` on, or `FILE_oak` for one with `name = "oak"` beside its `parts`. Clear cells fill up to `count` | |

`rounded = 0.16` rounds the outline's corners, `edge = 0.04` is how far it wanders, `waves = 3` how often,
`soft` rounds its rim, `seed` gives another. Grounds and cliffs that lie on each other take the same
ones: keep them in a module.

- **A piece is a metre square.** Seen from above, its ground lies on z = 0 round the origin. A ledge's
  piece stands on z = 0, its top at z = 0.5, its face at y = -depth / 2.
- **Everything repeats each metre by itself**: noise, patterns, leaves and blades. Pattern sizes are fitted
  to it. Never `:fade` along x or y, or up a ledge: that doesn't repeat. Fade from the edge instead.
- `gg.inside(0.3)` is what's 0.3 m or more in from the edges. Spot a darker color there, softly, and a mass
  gets depth. Below 0, it's that much past them.
- `gg.top(depth, raggedness?)` is what's near an open top, for `:meet`: grass, snow, a cliff's rim.
  `raggedness`, 0.5 unless given, is how unevenly it hangs. Grow the ground first, by 0.03 for grass or
  0.1 for snow, for it to stand out over the face.
- **A later part shows over an earlier one** where they lie on one plane. So list the rock, then its grass.
- **Put things on it with `:strewn`**, never by place: `shape:strewn{ count, at, apart, onto, colors, on,
  vary, turned, inset, seed }`. A shape put by hand is in every piece, even where there's no ground (`model.floats`).
  - It's copied to `count` places by chance in each metre, or to `at = {{x, y}, ...}` from each metre's
    middle, wherever the ground holds it. `inset` is how far in from the edge it stays.
  - `onto = SHAPE` drops each on that shape's bumps, on ground that lies. `apart = METRES` keeps their middles
    that far from each other, fewer where no more fit. `colors = {...}` gives each one, under its other paint.
  - Make it at the origin: standing on z = 0, or hanging down from there. Seen from above, it lies on
    the ground. On a ledge, `on` says where:

    | `on` | |
    |---|---|
    | `"top"` | It stands on the open tops: flowers, rocks, a sign |
    | `"face"` | It's set in the face, all over it, its middle at the origin: stones, bones, roots |
    | `"rim"` | It hangs from the front edge of the tops: snow's tongues, moss, drips |
    | `"under"` | It hangs from the undersides: icicles, vines, stalactites |

    Hanging things take `turned = false`. The rim is the ground's own: where grown snow stands out over
    it by 0.1, make its tongues at y = -0.1.
- `shape:toward(joins)`, in `gg.sides`, turns a shape made toward `up` (+y) to each side that joins. Reach
  past the side, to y = 0.9: it's cut at the tile.
- A cliff's top is where the ground on it is drawn, so nothing of it rises over its `height`.

`gg art model hill.model` lays the set out as a level. Look at it there: `model.seam` names the line that
doesn't meet its neighbor. Give it two, `lava.model basalt.model`, to see the second over the first. A
large ground shows its repeat, so keep spots few and contrast low. A cliff's pieces end at their tile's
front, where the next row covers them. What glows is drawn in its own color, and a game lights it from the
sheet's glow map. Its triangles are as fine as the look's pixels, so a million is usual, and none reach the
game.

The recipe bakes a set as tiles, 16 cells a file, in the order of the files:
`(bake: Some((models: ["hill.model"], sheet: "textures/hill", look: "dusk", frame: Tile(1.0), directions:
Some(1), gutter: 2, columns: 16, shadow: false)))`. A tile map's legend joins them by `Dual`, `Sides` for
`gg.sides`, or `Alone` for `gg.floor` and `gg.wall`. A ledge and a wall need a level look, and the rest one
from above.

## Flat art

`gg.flat` draws 2D art as a clean vector pack's: plain colors, no lines, light along the top. Its look has
`pitch: 0.0`, no `studio`, no `ink` and `lit: false`, which leaves out the maps that lights need. The
engine's own look `flat` suits it, and `gg.flat.parts` has crates, posts, keyholes, earth and turf in its colors.

```lua
-- A mailbox on a post, its red flag up.
local flat = gg.flat              -- or gg.flat{ tile = 64, band = 2 }, kept in a module
local post, box = flat.rect(-6, 0, 12, 40), flat.arch(-26, 28, 52, 32, 14)
local flag = flat.rect(8, 40, 3, 26) + flat.rect(8, 56, 15, 10, 1)
return flat.art():raised(post, "post"):shaded(post, box, "post"):raised(box, "metal")
    :sunk(flat.arch(-22, 32, 16, 24, 8), "stone"):shaded(box, flag, "metal"):raised(flag, "red")
```

- **Places are pixels of a tile**: x from its middle, z up from its foot. `tile` is the look's pixels a metre.
- **Shapes**: `rect(x, z, wide, tall, round?)` and `arch` (round at the top alone) go from the lower left
  corner. `disc(x, z, r)` and `oval(x, z, rx, rz)` go from the middle. `bar(x0, z0, x1, z1, wide, round?)` is a stick.
  `outline{ {x, z}, {x, z, round = 4}, {x, z, curve = true} }` is any other. `moved(shape, x, z)`, `+`, `-` and `:meet`
  work on all.
- **Lay them back to front, by the one rule of light**: it comes from straight above, so a band goes along
  tops alone.

  | | |
  |---|---|
  | `art:raised(shape, "wood")` | It stands out: `wood_light` along its top |
  | `art:sunk(shape, "wood")` | It's cut in: `wood_shade` along its top |
  | `art:shaded(under, over, "wood", deep?)` | Shade on `under`, below what's laid on it next |
  | `art:hole(shape, "wood")` | Right through: `dark`, its lower lip lit |
  | `art:plain(shape, "wood")` | One color, no band |

  A color without its `_light` or `_shade` in the look has them mixed.
- **Fat and few**: 3 to 7 shapes, none under 3 pixels, corners round by size, surfaces left empty. The
  world's colors are quiet, and what a player takes or presses is bright.
- **Ground** is one function, `draw(art, ground)`, for both sets:
  - `flat.ground(draw)` makes the 16 that join. In `draw`, `art:trimmed(ground, "grass", flat.zigzag(47, 58), "earth_shade", 5)`
    puts grass over the top, down to a line, and `art:tiled(shape)` is what's drawn by a tile's places. `flat.wave` is a
    softer line.
  - `flat.extras(draw)` makes `slope_up`, `slope_down`, `slope_up_under`, `slope_down_under`, `square`, `thin_left`,
    `thin_middle`, `thin_right` and `thin_alone`, in that order. Each is a character of its own in the map's
    legend, joined `Alone`. Put a slope's `_under` below it and `square` where it ends at the top, both
    with `under` the ground's character. The map gives a slope no collider.
  - `flat.extras(draw, true)` adds slopes of 1 in 2 and 2 in 1 after those: `gentle_up`, `gentle_up2`, `steep_up`,
    `steep_up2`, their `_down`s and their `_under`s.
  - `flat.piece(shape, draw)` is the same ground in any shape.

`gg art model` shows it from the front alone, at its size and enlarged.

## What makes it good

- **Read it as a black shape.** If its outline doesn't say what it is, details won't.
- Big, medium and small: one large mass, a few middling parts, a little detail. Heads and hands large.
- Two or three colors that differ in lightness, and one bright accent at the focal point.
- Give everything thickness and a slight taper or bend. Real edges are a little round.
- A look from straight above shows tops alone. Give parts that lie side by side their own colors, and put
  what matters on top.
- Keep a face clear: eyes apart from each other and from horns, jaws and hair, at the game's angle.
- Cut and carve instead of drawing lines with thin boxes.
- Meet the ground: flat soles, `:cut` below z = 0.

Shared colors, materials and body parts go in a module: `require("./kit")` reads `kit.luau` beside the
file, and an edit to it reaches every model that asks for it.
