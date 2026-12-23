# Realistic ground

A realistic ground is a `gg.floor` baked straight down in the look `real`: color, normal and surface maps
of 1,024 pixels, which repeat. `per_pixel = true` in its settings asks the shapes at each pixel, with no mesh, so detail ends at the
pixel and a bake takes 1 to 12 s. The scene lights it, so no light is painted in. The numbers
come from photographed pavers and mown grass. Pixels below are the texture's: 0.001 in a model.

```sh
gg art bake art/NAME.model --sheet OUT --look real --tile 1 --directions 1 --gutter 0 --columns 1 --no-shadow
```

## The numbers to meet

Contrast by size is how much the spread of lightness (L*, 0 to 100) drops when each 2×2 pixels are averaged,
again and again. Smooth noise alone gives the opposite of a photograph: its contrast is in large clouds.

| | Pavers | Grass | Aim for | Noise alone |
|---|---|---|---|---|
| Lightness: mean, spread | 60, 7 | 43, 9 | spread 5 to 9 | 63, 2.5 |
| Contrast at 2, 4, 8 px | 3.1, 2.9, 2.7 | 4.5, 5.1, 4.6 | 2 to 5 each | 0.2, 0.4, 0.6 |
| at 16, 32, 64 px | 2.9, 2.7, 2.5 | 3.4, 2.3, 1.2 | what's there: a paver, a stone | 0.8, 1.0, 1.2 |
| at 128, 256, 512 px | 0.8, 0.4, 0.3 | 0.7, 0.4, 0.2 | under 1, 0.5, 0.3 | 1.2, 0.8, 0.5 |
| Hue, middle 90% | 91° to 125° | 98° to 127° | 10° wide for earth, 30° for plants | 4° |
| Tilt of normals: mean, steepest 5% | 14°, 43° | 21°, 41° | 12° to 20°, 25° to 45° | 5°, 10° |
| Relief, lowest to highest 5% | 5 px | 2.5 px | 2 to 5 px | 4 px |

## Rules

1. **Say what the tile stands for**, in the file's first line: 1 to 2 m, so a pixel is 1 to 2 mm. Then size
   everything from life: a paver is 20 cm, so 105 pixels of a 1.9 m tile.
2. **Build from the bottom up**: the ground between, the big things, the small things, then grit over all.
   Each layer is a part of its own.
3. **Put the finest contrast in as fine noise**: `:mottled(0.3, 420, { octaves = 1 })` changes about every 2
   pixels, up to 30% lighter or darker. Lay a second at a scale of 100 to 200 for what's 5 to 10 pixels.
   Leaves and blades are for what is a leaf or a blade.
4. **Add specks in other colors** the same way: `:patched("#c6c6c2", 0.04, 440, 0.8, { octaves = 1 })`, 4% pale and
   8% dark, 10 to 17 L* from the ground. More, or at a scale under 300, they look like terrazzo.
5. **Lay what's laid with a pattern**, not by hand: `gg.blocks` with `jitter`, `:warped` for lines that wander,
   `:carved` for its joints and `:varied(pattern, { colors })` for each piece's own color. The same pattern
   bent three times as far and cut half as deep chips the edges.
6. **Keep large things quiet, as they show the repeat.** Noise under a scale of 12 changes lightness by 9% at
   most, or patches toward a color within 4 L*. Averaged to 8×8 cells, the tile's lightness spreads under 0.7.
   No thing is odder than the rest: no pale big stone, no single weed.
7. **One noise for relief and color.** Give `bumpy` and `patched` the same scale and settings table. With a
   negative amount the painted color lies on the rises, with a positive one in the hollows.
8. **Hollows are darker and dirtier.** The lowest third is 7 to 12 L* darker than the tops. Its color
   is dirt's or moss's. `:settled(dark, 0.005)` on all of it together puts dirt in joints and round each stone,
   and `:worn(pale, 0.003)` on the stones shows their edges.
9. **Two depths of roughness**: worn stone 0.6, pebbles 0.55, leaves 0.55, earth 0.9, moss 0.85. High and worn is
   smoother, low and dirty rougher. Under 0.4 a ground glitters as if wet: the photographed grass, at 0.26, does.
10. **Flat things are flat, and what's between is rough.** A paver's top tilts under 5°, with bumps of 0.0004 at a scale
    of 260. Its edge is a bevel 5 to 7 pixels wide at 45°. The joint is bumps of 0.0024 at a scale of 140.
11. **Vary each piece a little**: its place by 1% of its size, its size by 3%, its turn by 0.8°, its tilt by
    0.5°, its color between two grays 3 L* apart, and its chips by a seed of its own.
12. **Colors are dull and close.** Chroma (0 is gray) is 4 for stone, 15 for earth, 35 for grass. Lime moss
    and dry straw are the only bright ones, on about a tenth of the ground.
13. **Plants are layers of blades**, dark at the bottom and lighter up, over half of them in the lowest two. Lay
    75,000 in seven colors: three greens, then yellow, bright green, gray-green and brown. Give them `lean = 1.5`,
    17 to 22 pixels tall and 6 wide.
14. **Stones come in three sizes**, 32, 17 and 8 pixels, each 5 times as many as the next larger, in the same
    five colors.
15. **Drop things on what's there**: `:strewn{ onto = ground, apart = 0.02, colors = {...} }` lays each on the bumps, or on
    larger stones, no two in one place. Go from the largest to the smallest, each onto all before.
16. **Shape stones with `:bumpy`, not `:warped`**: a warp is asked at every point near a stone, and a bump on
    its surface alone. 3,500 bumpy stones take 12 s, and warped ones 73 s.

## Look at it three ways

- Flat beside a photograph, a 200-pixel square enlarged 4 times. Is there something at every size?
- Repeated 3×3, shrunk. Can you find the same spot nine times? Then quiet it.
- Lit low from one side, in a scene, from standing height. Does it look wet, or like clay? Then raise the
  roughness, or make the bumps finer.

## An example: pebbles on sand

```lua
-- Pebbles on sand. The tile stands for 1 m, a pixel 1 mm.
return gg.floor({ height = 0.03, per_pixel = true }, function(ground)
    local all = ground:bumpy(-0.002, 6, { seed = 2, octaves = 2 }):bumpy(0.0016, 150, { seed = 6, octaves = 2 })
        :paint("#83755f"):mottled(0.4, 400, { seed = 9, octaves = 2 }):surface{ rough = 0.9 }
    local colors = { "#8f8a80", "#7a756d", "#9d8f79", "#6b6965", "#85735f", "#a09a8d" }
    for index, each in { { 0.042, 150 }, { 0.026, 500 }, { 0.013, 1500 } } do
        local wide, count = unpack(each)
        local pebble = gg.ellipsoid({ 0, 0, 0.14 }, { 0.5, 0.36, 0.26 }):bumpy(0.03, 4, { seed = index, octaves = 2 })
            :mottled(0.35, 7, { seed = index, octaves = 3 }):surface{ rough = 0.55 }
        all += pebble:scaled(wide):strewn{
            count = count, apart = wide * 1.05, vary = 0.3, seed = index, onto = all, colors = colors,
        }
    end
    return all:settled("#4f4433", 0.005)
end)
```
