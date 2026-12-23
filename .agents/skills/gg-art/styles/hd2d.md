# HD-2D: pixel people in a lit world of blocks

People are flat pixel drawings that face the view. The world round them is 3D blocks whose colors lie in patches of whole
pixels. Everything is on one grid of 24 pixels a metre. Real light and a lens do the rest, and they're half the picture.

| What | Made with |
|---|---|
| Buildings, ground, trees, props | `.model` files from `gg.diorama`, added to the scene as models |
| People and beasts | `.model` files from `gg.people.drawn`, baked in the look `hd2d`, then drawn by a `.px` file that `uses: ["gg:hd2d"]` |
| Flat things that move: fire, ripples, a bird | A `.px` file that `uses: ["gg:hd2d"]` |
| Sun, lanterns, haze, focus | The scene's `Light`s, `Camera` and `Environment`, as below |

## The six that matter most

1. **One pixel size, everywhere.** A person's pixel, a stone's and a leaf's are the same 1/24 m. Nothing is finer.
2. **The world has no textures.** Each patch a pixel artist would paint is a block of its own, 0.3 to 1.5 pixels proud, so a
   low sun catches its edge.
3. **Light tells the time.** A warm sun 12° high from the left front, and blue shade. Windows and lanterns glow.
4. **People are the smallest busy thing.** Walls and ground are calm: 3 near shades a surface, and one light.
5. **Light people from in front.** A flat person faces the view, so a lamp behind them leaves them black. Put its light 0.9 m
   nearer the viewer than the lamp's post.
6. **Blur the top and the bottom fifth**, never the street. The view is a miniature.

## People: 34 to 39 pixels tall

| Part | Size |
|---|---|
| Head | 13 to 15 tall, 12 to 14 wide: a little over a third |
| Eyes, front | 2 by 3 each, 4 apart, dark with one light pixel on the same side. Their foot is 2 over the chin |
| Eye, side | 1 by 3, 2 from the face's front edge |
| Body | 13 to 16 wide with its arms. Legs 7 to 9, a dark column between them |
| Line | 1 wide, round the outside alone, none under the feet |

- **Who it is comes from hat, hair, beard and the coat's color.** No mouth, no nose, no brows.
- A set differs by outline: a cape, a bun and gown, a kettle hat and spear, a straw brim, a child two thirds as tall.
- Dark cloth is lost at dusk. Give everyone one light or bright part a third of the figure big.
- Skin, hair, coat and legs each take a ramp of their own. No dither, no lines inside.

**Pose them in 3D, then draw on them.** `gg.people.drawn{...}` is a person of `gg.people`, leaner and without a face, dressed
as `people.md` says. `art/town/smith.model`:

```lua
-- The smith: bald, a ginger beard, a hide apron over a cream shirt.
local p = gg.people.drawn{ height = 1.56, build = 1.05, skin = "tan", marks = 0.45 }
p:beard("full", "ginger"):trousers("coal"):boots("hide", 0.22)
p:coat("cream", { hem = 0.36, sleeves = "short" }):hands():apron("rust", { hem = 0.28 })
return p:model()
```

One recipe bakes the whole cast from four sides at 8 times the grid, and one drawing cuts it to pixels. `art/town.art`:

```ron
(
    bake: Some((models: ["town/smith.model", "town/baker.model"], sheet: "art/.town/people", look: "hd2d",
        clips: ["idle:2", "walk:4"], fine: 8, shadow: false)),
    draw: [(file: "town/people.px", sheet: "textures/town/people")],
)
```

`art/town/people.px`, which never changes as the cast grows:

```ron
(
    look: "hd2d", size: (40, 46), base: "art/.town/people", uses: ["gg:hd2d"], outline: (key: 'k', open: Down),
    poses: [(part: "eyes", on: '!'), (part: "eye", on: '?')],
)
```

- **Eyes go on marks** that the model has at `marks` of its head, 0.32 unless given. Over a beard, a high collar or on a bowed
  head give 0.42 to 0.47.
- Four frames a walk: apart, passing, apart the other way, passing. Two of an idle.
- **Judge all four sides**, in `gg art draw art/town/people.px`. From behind, hair lies straight on the collar: silver hair on a cream
  shawl is one white lump, on a blue one it's a head.
- White hair is `silver`. `grey` falls between the kit's ramps and comes out striped. A long `scarlet` gown takes a brown
  stripe at its middle, where a belt goes.
- A frame is as tall as its tallest person: with a spear, `size: (40, 52)`.
- A frame that needs a hand has its own layers: `frames: {"smith/walk/2@3": [(base: "smith/walk/2@3"), (part: "soot", at: (18, 22))]}`,
  where 3 is the direction: 0 right, 1 away, 2 left, 3 toward you.

## Blocks

`local Q = gg.diorama`. A surface is a list of patches, in pixels. `Q.stand(list, x, y, z, yaw)` stands it as a
wall, `Q.lay(list, x, y, z)` lays it as ground and `Q.lean(list, x, y, z, degrees, yaw)` leans it as a roof.
`Q.block(x, y, z, w, d, h, color)` is one block by its low corner. Every surface below gives a list.
`Q.all(...)` joins lists, and a file returns one. -y is toward the viewer.

| Surface | How | `Q.` |
|---|---|---|
| Rubble | Courses 5 to 7 tall, stones 5 to 12 long, a dark gap of 1. Two in three have a light top row | `stones(w, h, seed)` |
| Plaster | One flat color, a stained foot, a two-row patch each 260 pixels | `plaster(w, h, seed)` |
| Beams | 4 or 5 wide, 1.5 proud, light on the left or top, a line of grain each 22 | `beam(u, v, w, h, seed)` |
| Boards | 5 or 6 wide, two mid shades, one light edge each | `boards(w, h, seed)` |
| Shingles | Rows of 5, 6 wide, every other row half a shingle on, four shades by chance, a bright lower edge | `shingles(w, h, seed, ramp)` |
| Cobbles | 4 to 8 by 3 or 4, worn to earth in patches, grass coming in by 1 to 5 at both sides | `cobbles(w, d, seed)` |
| Grass | One green. A tuft each 78 pixels, two shades off, 1 to 4 tall. A flower each thirtieth tuft | `grass(w, d, seed)` |
| Leaves | A dark mass under flat cards 3 to 5 by 1 to 3 that face the viewer, light at the upper left | `leaves(x, y, z, rx, ry, rz, count, seed, ramp)` |
| Windows | 13 to 20 wide, panes in two yellows, glow 1.5 and 1.9. An orange glow turns pink | `window(u, v, w, h, { flowers = true })` |
| Doors | Boards in a frame, two iron straps, a brass latch | `door(u, w, h)` |

- `Q.ramps` has the colors, 5 shades each, dark to light: `Q.ramps.timber[4]`. A game's own come from its look's
  `palette` by the same names, or from `Q.color("timber", "#6d5040")`. They shift hue: foot to violet, head to
  yellow. Never darken with black.
- A house is 74 to 114 wide, its storeys 42 to 48 tall, its door 34 to 38, its roof at 45° and out by 8 to 12.
- One warm roof and two cool ones. The stripe of an awning is the loudest thing, so it stands by the focus.
- Houses side by side differ in roof color and height, or they read as one.
- **What lies on rubble stands out by 1.3 or more**, as stones stand up to 1.2: a sign, a niche, the dark of an opening.
- **Put a dark block inside the walls**, a pixel in, so that no gap shows sky.
- A gable is plaster in rows, each narrower than the last. A spire is rows of shingles stood up, each in by 2 or 3 a side.
- Make only the sides the view sees. A house is 9,000 to 26,000 triangles, a tree 9,000 to 22,000.

A cottage, 3 m wide, whole. Its low left front corner is the origin:

```lua
local Q = gg.diorama
local w, d, low, high = 74, 60, 42, 24
local front = Q.all(Q.plaster(w, high, 5), Q.window(30, 7, 14, 11, { flowers = true }))
for i, b in { { 0, 0, w, 5 }, { 0, high - 4, w, 4 }, { 0, 0, 4, high }, { 22, 0, 4, high }, { 49, 0, 4, high }, { w - 4, 0, 4, high } } do
    front = Q.all(front, Q.beam(b[1], b[2], b[3], b[4], i))
end
-- The roof's low edge is 9 out from the wall. At 45 degrees its slope is 1.41 times what it covers.
local out, eave = 9, low + high - 6
local slope = 1.41 * (d / 2 + out)
return Q.all(
    Q.stand(Q.stones(w, low, 13), 0, 0, 0), Q.stand(Q.stones(d, low + high, 14), w, 0, 0, 90),
    Q.stand(Q.door(8, 18, 34), 0, 0, 0), Q.stand(Q.window(42, 14, 20, 16, { across = 3 }), 0, 0, 0),
    Q.stand(front, 0, -2, low),
    Q.block(1, 1, 0, w - 2, d - 2, low + high, Q.ramps.stone[1]), -- the dark inside
    Q.lean(Q.shingles(w + 16, slope, 8, "clay"), -8, -out, eave, 45),
    Q.lean(Q.beam(0, 0, 4, slope, 3, 2.5), -8, -out, eave, 45), Q.lean(Q.beam(w + 12, 0, 4, slope, 4, 2.5), -8, -out, eave, 45),
    Q.block(-9, d / 2 - 4, eave + slope * 0.7 - 1, w + 18, 8, 4, Q.ramps.clay[2]) -- the ridge
)
```

`gg art model FILE.model --look hd2d` shows its form and its faults. Only the scene shows its light.

## Light and lens

Set these before you judge any piece: under flat light the blocks look like toys and the people like stickers. The world is 3D,
y up, and the view looks along -z. Copy these into the scene, then change the hour, not the balance.

```ron
"…": (Name: ("Camera"), Camera: (projection: Perspective(fov: 0.5, near: 0.1), primary: true),
    Transform: (translation: (0.0, 7.5, 14.9), rotation: (-0.194234, 0.0, 0.0, 0.980955), scale: (1.0, 1.0, 1.0))),
"…": (Name: ("Sun"), Light: (kind: Directional, color: (1.0, 1.0, 1.0), intensity: 100000.0, shadows: true, shadow_distance: 40.0),
    Transform: (translation: (0.0, 6.0, 0.0), rotation: (-0.096124, -0.466681, -0.05111, 0.8777), scale: (1.0, 1.0, 1.0))),
"…": (Name: ("Lantern light"), Light: (kind: Point, color: (1.0, 0.56, 0.24), intensity: 6500.0, range: Some(5.5)),
    Transform: (translation: (-1.75, 1.6, -0.9), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.0, 1.0, 1.0))),
"…": (Name: ("Environment"), Environment: (exposure: 13.05, tonemapper: PbrNeutral, antialiasing: Taa, sky: Atmosphere(()),
    sky_luminance: 30000.0, bloom: 0.1, color_grading: (temperature: 0.05, contrast: 1.08, saturation: 1.15),
    ambient_occlusion: Some((radius: 0.5, strength: 1.0)), bounce_light: Some((spacing: 0.25)),
    fog: Some((density: 0.02, falloff: 0.25, start: 6.0, opacity: 0.9, color: (1.0, 0.93, 0.86), luminance: 10000.0, sun: 1.0,
        anisotropy: 0.55, volume: 40.0)),
    reflections: Some((distance: 30.0, thickness: 0.3, max_roughness: 0.4)),
    depth_of_field: Some((focus_distance: 15.5, f_number: 2.8, tilt_shift: Some((center: 0.56, band: 0.4, blur: 0.013)))),
    lens: (vignette: 0.45))),
```

| Setting | Why |
|---|---|
| Camera | 16 m off through a narrow lens, pitched 22°, so near and far are nearly one size. A pixel of the art is 3.7 of a 720-line screen's |
| Sun | 12.5° high, 56° from straight ahead: fronts catch it, and shadows run long across the ground. Higher, it's noon and flat |
| Sky | It lights the shade blue. Keep it, and let the lanterns be the only other warmth |
| Lanterns | Each by a door, a corner or a bridge, 3 to 5 in view. The post's own panes glow by `Q.block(..., "#ffb040", 2.6)` |
| Fog | It fades what's far and shows the sun's shafts |
| Tilt-shift | `center` is how far down the picture the street lies, `band` how much stays sharp. Move `center` with the street, never `blur` |
| Water | A smooth dark sheet that mirrors, `:surface{ rough = 0.12 }`, with cut dashes 1 or 2 tall drifting over it |

**Stand a person in the scene** as a cut, lit billboard with its feet on its origin. A cell of 40 by 46 pixels is 1.667 by 1.917 m:

```ron
"…": (Name: ("Smith"), Billboard: (pivot: (0.0, -0.5)), Gait: (facing: (0.0, -1.0), y_up: true), Flipbook: (),
    SheetClip: (name: "smith/idle", span: (1.666667, 1.916667), pivot: (0.0, -0.5)),
    Sprite: (texture: Some("SHEET'S ID"), sampler: NearestClamp, lit: true, cutoff: Some(0.5), snap: false),
    Transform: (translation: (0.6, 0.0, -1.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.666667, 1.916667, 1.0))),
```

Its `Gait` walks and turns it as anything moves it, and `y_up` says that the ground is x and z. One who only stands goes without, and faces by `SheetClip.direction`.

## Compose it

A street across the middle, houses behind it with two gaps to see through, a lawn in front with three low things in it.
One person in a red cape walks through the sun. No tree stands between the sun and the street.
