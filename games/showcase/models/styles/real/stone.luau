-- Old grey stone and grey timber: what the courtyard's ruin, column, well, boulder and wheel share. Sizes are metres.
local stone = {}

stone.colors = { pale = "#a39c8c", grey = "#8b857a", dark = "#6d685f", lichen = "#a9a36b", moss = "#6d6d48", soot = "#4c4740", ochre = "#97825c" }
local colors = stone.colors

-- Weather over `shape`: a rough face, stains, specks, lichen in patches, moss where rain lies, dirt low down.
-- `rough` is how deep its bumps are and `from` its foot.
function stone.weathered(shape, seed: number, rough: number, from: number?)
    return shape:bumpy(rough, 5, { seed = seed, octaves = 5 }):patched(colors.pale, 0.35, 3, 0.7, { seed = seed + 1, octaves = 4 })
        :patched(colors.dark, 0.3, 7, 0.6, { seed = seed + 2, octaves = 4 }):patched(colors.ochre, 0.16, 5, 0.6, { seed = seed + 3, octaves = 4 })
        :patched(colors.lichen, 0.1, 14, 0.25, { seed = seed + 4, octaves = 3 }):mottled(0.42, 85, { seed = seed + 5, octaves = 2 }):mottled(0.3, 34, { seed = seed + 6, octaves = 3 })
        :facing({ 0, 0, 1 }, colors.moss, 0.8, 1):spot(gg.box({ 0, 0, (from or 0) - 0.4 }, { 20, 20, 0.92 }), "#57503f", 0.12):surface{ rough = 0.9 }
end

-- Timber grey with age, its grain along `axis`: long bumps, dark splits and pale ridges.
function stone.timber(shape, seed: number, axis: string)
    return shape:paint("#75685a"):bumpy(0.006, 16, { seed = seed, octaves = 3, drawn = 9, axis = axis }):patched("#4a3f35", 0.32, 26, 0.5, { seed = seed + 1, drawn = 12, axis = axis, octaves = 3 })
        :patched("#9a8d7b", 0.25, 18, 0.6, { seed = seed + 2, drawn = 10, axis = axis, octaves = 3 }):mottled(0.22, 70, { seed = seed + 3, octaves = 2 }):surface{ rough = 0.85 }
end

-- A number from `low` to `high` for each call, the same in every run.
function stone.chance(seed: number)
    local state = seed * 7919 + 17
    return function(low: number, high: number): number
        state = (state * 16807) % 2147483647
        return low + (high - low) * state / 2147483647
    end
end

-- `shape` with `count` corners broken off, `out` from its middle on average.
function stone.broken(shape, count: number, out: number, seed: number)
    local roll = stone.chance(seed)
    for _ = 1, count do
        shape = shape - gg.box({ 0, 0, out * roll(0.88, 1.12) + 1 }, { 6, 6, 2 }, 0):turned("x", 90 - roll(-45, 65)):turned("z", roll(0, 360))
    end
    return shape
end

return stone
