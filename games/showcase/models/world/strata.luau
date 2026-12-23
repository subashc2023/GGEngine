-- Red desert rock, laid down in beds: what the mesa, the arch and the boulders share. Sizes are in the
-- model's metres, where a cliff is about 1 m tall, so a bed of 0.02 is a metre or so in the game.
local strata = {}

-- A number from `low` to `high` for each call, the same in every run.
function strata.chance(seed: number)
    local state = seed * 7919 + 17
    return function(low: number, high: number): number
        state = (state * 16807) % 2147483647
        return low + (high - low) * state / 2147483647
    end
end

strata.colors = { shale = "#7d4231", clay = "#96533a", cliff = "#b06f4a", pale = "#cd9c74", cap = "#92502f", sand = "#c2976a", varnish = "#54302a" }
local colors = strata.colors

-- An uneven outline round the origin, for `gg.slab`: a cliff seen from above.
function strata.outline(wide: number, deep: number, corners: number, rough: number, seed: number)
    local roll, points = strata.chance(seed), {}
    for corner = 1, corners do
        local turn = (corner + roll(-0.28, 0.28)) / corners * 2 * math.pi
        local out = 1 + roll(-rough, rough)
        table.insert(points, { math.cos(turn) * wide * out, math.sin(turn) * deep * out })
    end
    return points
end

-- A cliff of one thick bed: split by upright joints, fluted by rain and stained down its face. `wide` is
-- how far apart the joints are, and `fine` how small the smallest marks. Each bump or cut asks what's under
-- it many times over, so there are three, and paint does the rest.
function strata.cliff(shape, seed: number, wide: number, fine: number)
    -- Cells pressed flat and drawn out again are columns, no two alike.
    local tall = 4.5
    local columns, splits = gg.cells(wide, wide * 0.07, seed), gg.cells(wide * 0.4, wide * 0.03, seed + 3)
    local jointed = shape:scaled({ 1, 1, 1 / tall }, { 0, 0, 0 }):carved(columns, wide * 0.1):paint(colors.cliff):varied(columns, 0.14)
        :varied(splits, 0.12):patched(colors.pale, 0.36, 5, 0.8, { seed = seed + 4, octaves = 3 }):lined(splits, "#8f5236"):lined(columns, "#5a3325")
        :scaled({ 1, 1, tall }, { 0, 0, 0 })
    return jointed:bumpy(wide * 0.17, 0.6 / wide, { seed = seed + 1, drawn = 2, axis = "z", octaves = 4 })
        :patched(colors.varnish, 0.26, 1.4 / wide, 0.8, { seed = seed + 2, drawn = 9, axis = "z", octaves = 3 })
        :mottled(0.24, fine, { seed = seed + 6, octaves = 3 }):facing({ 0, 0, 1 }, colors.sand, 0.55, 0.95):surface{ rough = 0.9 }
end

-- The marks on bedded rock, over its own colors: thin beds, cracks, pale and stained patches, dust on top.
function strata.marked(shape, thick: number, seed: number, fine: number?)
    local thin, cracks = gg.bands(thick * 0.27, thick * 0.06, "z", seed + 1), gg.cells(thick * 2.4, thick * 0.06, seed + 3)
    return shape:varied(cracks, 0.12):varied(thin, 0.14):lined(thin, "#7f4a33"):lined(cracks, "#6a3b29")
        :patched(colors.pale, 0.3, 0.35 / thick, 0.8, { seed = seed + 4, octaves = 3 })
        :patched(colors.varnish, 0.24, 0.7 / thick, 0.8, { seed = seed + 2, drawn = 7, axis = "z", octaves = 3 })
        :mottled(0.24, fine or 2 / thick, { seed = seed + 6, octaves = 3 }):facing({ 0, 0, 1 }, colors.sand, 0.6, 0.98):surface{ rough = 0.9 }
end

-- What makes a shape slow to mesh is a bump under a bump, as each asks for all that's under it many times
-- over. So give these plain shapes: their own bumps are large ones and small.

-- Beds from `low` up to `high`, about `thick` each: hard ones stand out as ledges and soft ones are worn back
-- between, by `out` of a bed's thickness. `fine` is how small the smallest marks are.
function strata.beds(shape, low: number, high: number, thick: number, out: number, seed: number, fine: number?)
    local roll, parts, z, at = strata.chance(seed), {}, low, 0
    local paints = { colors.clay, colors.shale, colors.cap, colors.cliff, colors.cliff }
    while z < high do
        at += 1
        local hard = at % 2 == 0
        local top = math.min(z + thick * (if hard then roll(0.7, 2) else roll(0.3, 1)), high)
        local slab = gg.box({ 0, 0, (z + top) / 2 }, { 6, 6, top - z + 0.0006 }, 0)
        local bed = shape:grown(thick * out * (if hard then roll(0.2, 1) else -roll(0.3, 1))):meet(slab)
        table.insert(parts, bed:paint(gg.mix(paints[math.floor(roll(1, 5.99))], colors.pale, if hard then roll(0.1, 0.5) else roll(0, 0.15))))
        z = top
    end
    return strata.marked(gg.join(parts):bumpy(thick * 0.5, 0.3 / thick, { seed = seed + 1, octaves = 4 }), thick, seed, fine)
end

-- How high `shape` lies over a place, or 0 where it doesn't.
function strata.over(shape, x: number, y: number): number
    local found, place = pcall(function() return shape:touch({ x, y, 1 }, { 0, 0, -1 }) end)
    return if found then math.max(place[3], 0) else 0
end

-- A fallen block about 1 across, its corners broken off, a bed or two showing in it. Seeds give others.
function strata.block(seed: number)
    local roll = strata.chance(seed)
    local size = { roll(0.75, 1), roll(0.6, 0.85), roll(0.5, 0.75) }
    local shape = gg.box({ 0, 0, 0 }, size, 0.03)
    for _ = 1, 7 do
        local way, up, out = roll(0, 360), roll(-50, 60), roll(0.36, 0.47)
        shape = shape - gg.box({ 0, 0, out + 0.5 }, { 3, 3, 1 }, 0):turned("x", 90 - up):turned("z", way)
    end
    return shape
end

return strata
