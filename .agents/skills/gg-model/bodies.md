# Ready bodies, dressed and moving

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

**Settings** go over `like`'s, so give only what differs. `height` alone is in metres (a serpent has `long`). It
goes to a quadruped's shoulder, and to a biped's or a blob's crown, over its `floats`. A flyer's or a crawler's
is its size, not its crown: a bird's crown is at 1.05 times it, a bee's or a spider's at 0.7 and a dragon's at
1.4. The rest are **times the usual, not metres**: `span = 1.2` is a wing a fifth longer, 0.7 is slight and 1.5
is a lot. A wrong name's error lists them all.

- Biped: `heads` tall (3 a cartoon, 5 a hero, 7.5 a person), `build` (how thick), `shoulders`, `waist`, `hips`,
  `belly` (from 0), `neck`, `arms`, `legs`, `hands`, `feet`, `eyes`, `nose` (0 for none), `ears` (`"round"`,
  `"pointed"`, `"none"`), `stern` (its brows: 1 usual, 0 calm, -1 gentle, 2 angry). `flesh = "bones"` is a
  skeleton: skull, ribs and limb bones. `carry` is how it holds things as it walks: `"down"` for a sword, `"up"`
  for a staff or a torch, `"ahead"` for a gun or a lantern.
- Quadruped: `long`, `build`, `front` (how heavy its chest is), `belly` (from 0), `legs`, `limbs` (how thick),
  `feet` (`"paw"`, `"hoof"`), `neck` (its length), `head`, `muzzle`, `snout` (how broad), `ears`, `tail`,
  `bush`. In degrees, `up` is how the neck rises and `lift` how the tail does.
- Flyer: `span`, `chord`, `wings` (`"feather"`, `"skin"`, `"insect"`), `mouth` (`"beak"`, `"muzzle"`, `"none"`),
  `ears` (`"none"`, `"pointed"`, `"horns"`), `long`, `build`, `neck`, `tail`, `fan` (its tail's end:
  `"feather"`, `"thin"`, `"spade"`, `"none"`), `legs` (0 for one that never lands), `stands` (on a `"bird"`'s
  legs or a `"beast"`'s, as a dragon does). `upright` is how it stands, in degrees.
- Crawler: `pairs` of legs, `reach`, `knees`, `abdomen`, `mouth` (`"fangs"`, `"jaws"`, `"none"`), and from 0
  `claws`, `sting`, `feelers`. Blob: `wide`, and from 0 `floats`, `arms`, `soft` (how far it squashes). Serpent:
  `thick`, `raised`, and from 0 `hood`.
- How it moves: a biped's `hunch`, `lean` and `spread` in degrees, the last to hang its arms clear of a wide coat,
  `blink`, the breaths of `idle` to a blink (0 for none), and its `stance`, `bounce`, `sway` and `swing`. `walk`,
  `run` and `fly` are the game's own speeds in metres a second. Give them, and its feet don't slide.

**Its shapes** are bare. Paint them, and they carry their bones.

- As a biped sleeps, and as it blinks with `blink` set or `like = "toy"`, its eyes shut: `b.eyes` and `b.pupils`
  go, and `b.lids` shows, once you paint it.
- `b.skin` is all of its body, melted together. `b.eyes`, `b.pupils`, `b.brows`, `b.hair` (short), `b.beard`,
  `b.beak`, `b.wing`, `b.fangs`, `b.hooves` and the like are apart. `b.mouth` is for `:spot`,
  as `b.skin:paint("bone"):spot(b.mouth, "ink", 0.004)`: a biped's lips, or a skeleton's sockets and teeth.
  Size eyes by the `eyes` setting. A pale belly is `b.skin:paint(back):facing({0, 0, -1}, belly)`.
- `b:cover({"trunk", "upper"}, 0.02)` is clothes: those parts, that much larger. A biped's parts are
  `head`, `neck`, `chest`, `belly`, `hips`, `upper` (arm), `fore`, `hand`, `thigh`, `shin`, `foot`. Its `trunk`,
  `arms` and `legs` are three each. Give an outer garment 0.015 more than what's under it.
  - Its sleeves and trouser legs are surfaces of their own, so they don't tear from what they touch as
    the body moves. For shapes of your own that touch at rest and part in a clip, `gg.apart({a, b})`.
  - Cut it level, by the body's places: boots are
    `b:cover({"foot", "shin"}, 0.02):below(b.at["knee.l"][3] - 0.05)`.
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
- **A tool shows only as it's used**: `b:on("held.r", pick, { only = "dig" })`, or
  `{ only = {"dig", "smash"} }`. What's taken off is `{ without = "sleep" }`, as a hat or a pack. `b:fit` takes
  them too, and so does a bone: a blanket's is `blanket = {{0, -0.2, 0}, {0, -0.2, 0.2}, only = "sleep"}`.
- `b.at.belt` is a place's `{x, y, z}`, and `b.radius.head` how wide the part there is. Bands go round those
  in bold. Those after "sides" take `.l` or `.r`, as `b.at["knee.l"]`.

  | | Places |
  |---|---|
  | Biped | `head` `crown` `brow` `face` `chin` **`neck`** **`chest`** `back` **`belt`** `tail`; sides `shoulder` `elbow` **`wrist`** `hand` `held` `shield` (outside the forearm) **`knee`** **`ankle`** `foot` |
  | Quadruped | `head` `crown` `brow` `nose` `mouth` **`neck`** `mane` `withers` `chest` **`girth`** `back` `rump` `root` `tail`; sides `tusk` `horn` `ear` `shoulder` **`wrist`** `hip` **`hock`** |
  | Flyer | `head` `crown` `brow` `mouth` **`neck`** `chest` `back` `belly` `root` `tail`; sides `foot` |
  | Crawler | `head` `crown` `mouth` `shell` `abdomen` `back` `sting`; sides `claw`, `knee1` on |
  | Blob, serpent | `crown` `face` `middle`; `head` `crown` `mouth` `middle` `tail` |

- **Its bones**, for `shape:bone(...)` and clips of your own. Biped: `hips` `chest` `head`, and sides `thigh`
  `shin` `foot` `upper` `fore` `hand` `held`. `gg art model` prints every body's.

- Make what's `held` standing up, its grip at the origin: a sword's blade goes up z, its edge toward y. A
  tusk or a horn curves up z from the origin too.

- What's apart, by kind. Quadruped: `eyes` `pupils` `nose` `hooves`. Flyer: `eyes` `pupils` `wing` `coverts`
  `beak` `jaw` `tail`, and with skin wings `fingers` `nose` `ears` (a dragon's horns, claws and teeth, or a
  bat's ears). Crawler: `eyes` `small_eyes` `pupils` `fangs` `feelers` `sting`. Blob: `eyes` `pupils` `mouth`.
  Serpent: `eyes` `pupils` `tongue`.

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

## Clips of your own on a body

A clip of a biped's own is a list of poses, each where its hips, hands and feet are.
`b:cells(rate, poses, loops?)` makes one of a pose a cell, `rate` a second, as a sheet shows it: a coil that
holds, a blow in one cell, a hold past it.

```lua
-- A guard who points the way, then waves it on.
local M = gg.motion
local b = gg.biped{ like = "hero" }
local stands = { hips = { 0, 0, -0.02 }, tilt = { 0, 0, -8 }, l = { y = -0.06, yaw = 8 }, r = { y = 0.05, yaw = 20 }, lh = { 0.16, -0.02, 0.44 }, rh = { 0.16, 0, 0.44 } }
local coil = M.with(stands, { hips = { 0, 0.02, -0.03 }, chest = { 0, 0, -12 }, rh = { 0.15, -0.08, 0.6 }, re = { 0.8, 1, 0 } })
local points = M.with(stands, { hips = { 0, -0.04, -0.02 }, chest = { 6, 0, 22 }, look = { 0, 0, 4 }, rh = { 0.02, -0.4, 0.78 }, r = { y = 0.05, yaw = 14, heel = 24 } })
return {
    body = b, parts = { b.skin:paint("#d8a27c"), b:cover({"trunk", "legs"}, 0.02):paint("#4a5a7c") },
    clips = { "idle", point = b:cells(12, { stands, coil, coil, points, points, M.mix(points, stands, 0.6), stands }) },
}
```

- **Places are in the body's heights**: x out to a side, y back, z up. So one pose fits every biped.
- `hips` is how far they moved from rest, and `l` and `r` each foot, `{ x, y, z, yaw, pitch }`. `heel = 24`
  lifts the heel and keeps the ball down. `lh` and `rh` are where the wrists are, from the ground's middle, and
  `le` and `re` the way elbows point. An arm without one hangs.
- `tilt`, `chest` and `look` are turns in degrees: x forward, y to a side, z round. `look` is the head's own,
  whatever is under it. `puff = 1.03` lengthens the chest. A wrong name's error lists them all.
- `b:pose(t, how)` is one pose at `t`, from 0 to 1, for a clip with times of its own:
  `{ seconds = 0.8, poses = { b:pose(0, a), b:pose(0.3, c) } }`.
- **To change a clip it has**, wrap it: `local made = b.clips.idle`, then `clips = { idle = function() local
  clip = made() ... return clip end }`. Its `poses` are tables of bones, as in the gg-model skill's Bones and
  clips.
- `b.measures` has a biped's own sizes in metres: `head`, `body` (the chin's height), `hip_z`, `waist_z`,
  `shoulder`, `upper`, `fore`, `ankle`, `ball`, `leg`.

`gg.motion` is for any body, and for bones of your own:

| | |
|---|---|
| `M.with(pose, more)`, `M.mix(a, b, share)` | A pose with some of it changed, and one between two. `mix` takes numbers too |
| `M.round(seconds, speed, count, function(t) return pose end)` | A loop of `count` poses, each made for its `t` |
| `M.reach(start, to, upper, lower, bend)` | The ways a limb's two bones point, for `aim`, to bring its end to `to` |
| `M.step(phase, { stride, planted, lifted, lands, leaves, heel, ball, ankle })` | A foot through a stride: how far back it is, how far up, and its pitch. What's planted doesn't slide |
| `M.way(forward, out)`, `M.turned(v, turn)` | The way a limb hangs once swung, and a place turned as a pose turns it |
| `M.smooth(from, to, t)`, `M.sin(degrees)`, `M.cos(degrees)` | |
