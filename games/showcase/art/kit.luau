-- What the showcase's scenes share: materials, then props that stand in more than one of them.
local laid = require("./terrain/kit")

local kit = { stones = laid.stones, masonry = laid.masonry }

-- Boards side by side along `across`, their grain along `grain`.
function kit.wood(shape, color: string?, grain: string?, across: string?, wide: number?)
    return laid.wood(shape, color or "#7d5a38", grain or "x", across or "y", wide or 0.12)
end

-- One piece of wood, such as a post or a rail.
function kit.beam(shape, color: string?, grain: string?)
    return shape:paint(color or "#553820"):mottled(0.2, 12, { drawn = 6, axis = grain or "z" }):surface{ rough = 0.8 }
end

function kit.iron(shape, color: string?)
    return shape:paint(color or "#42454e"):mottled(0.12, 14):surface{ rough = 0.45, metal = 0.4 }
end

function kit.brass(shape)
    return shape:paint("#d9a63e"):mottled(0.1, 14):surface{ rough = 0.35, metal = 0.4 }
end

function kit.cloth(shape, color: string)
    return shape:paint(color):mottled(0.09, 10):surface{ rough = 0.95 }
end

function kit.leather(shape, color: string?)
    return shape:paint(color or "#6b4226"):mottled(0.14, 10):surface{ rough = 0.7 }
end

-- Rounded, lying in a ring round `at`: hoops, collars, rims.
function kit.ring(at, radius: number, thick: number, tall: number?)
    return gg.torus(at, radius, thick):scaled({ 1, 1, (tall or thick) / thick }, at)
end

function kit.barrel(tall: number, wide: number)
    local r = wide / 2
    local staves = gg.lathe({0, 0, 0}, {{0, 0}, {r * 0.8, 0}, {r * 0.93, tall * 0.2}, {r, tall * 0.5}, {r * 0.93, tall * 0.8}, {r * 0.8, tall}, {r * 0.7, tall}, {r * 0.7, tall - 0.04}, {0, tall - 0.04}}, { rounded = 0.008 })
    local lid = gg.cylinder({0, 0, tall * 0.5}, {0, 0, tall - 0.03}, r * 0.72)
    local hoops = gg.join{ kit.ring({0, 0, tall * 0.2}, r * 0.95, 0.016, 0.026), kit.ring({0, 0, tall * 0.8}, r * 0.95, 0.016, 0.026) }
    return kit.wood(staves, "#7a5634", "z", "x", 0.07) + kit.wood(lid, "#a07a50", "x", "y", 0.1) + kit.iron(hoops)
end

-- A crate of boards, framed and braced.
function kit.crate(wide: number, deep: number, tall: number)
    local w, d = wide / 2, deep / 2
    local box = kit.wood(gg.box({0, 0, tall / 2}, {wide - 0.05, deep - 0.05, tall - 0.03}, 0.01), "#8a6642", "x", "z", 0.1)
    local lid = kit.wood(gg.box({0, 0, tall - 0.02}, {wide - 0.03, deep - 0.03, 0.04}, 0.008), "#94704a", "x", "y", 0.11)
    local posts = gg.box({w - 0.03, d - 0.03, tall / 2}, {0.06, 0.06, tall}, 0.008):mirrored():mirrored("y")
    local rails = gg.join{
        gg.box({0, -d + 0.02, 0.035}, {wide, 0.05, 0.07}, 0.008), gg.box({0, -d + 0.02, tall - 0.035}, {wide, 0.05, 0.07}, 0.008),
        gg.box({w - 0.02, 0, tall - 0.035}, {0.05, deep, 0.07}, 0.008):mirrored(), gg.box({0, d - 0.02, tall - 0.035}, {wide, 0.05, 0.07}, 0.008),
    }
    local lean = math.deg(math.atan2(tall - 0.1, wide - 0.1))
    local brace = gg.box({0, -d + 0.015, tall / 2}, {math.sqrt((wide - 0.1) ^ 2 + (tall - 0.1) ^ 2), 0.035, 0.06}, 0.006):turned("y", -lean, {0, -d, tall / 2})
    return box + lid + kit.beam(posts + rails + brace, "#6a4a2c", "x")
end

-- A bed along y, its pillow at the back: `wide` and `long` over all, its mattress `high` up.
function kit.bed(wide: number, long: number, high: number, quilt)
    local w, l = wide / 2, long / 2
    local function board(y, tall)
        local planks = kit.wood(gg.box({0, y, tall / 2 + 0.03}, {wide - 0.06, 0.05, tall - 0.06}, 0.01), "#6e4a2c", "x", "z", 0.09)
        local post = gg.box({w - 0.035, y, tall / 2}, {0.07, 0.07, tall}, 0.012) + gg.sphere({w - 0.035, y, tall + 0.015}, 0.04)
        return planks + kit.beam(post:mirrored(), "#573820")
    end
    local frame = kit.beam(gg.box({w - 0.03, 0, high - 0.06}, {0.05, long - 0.08, 0.1}, 0.01):mirrored(), "#5f3e24", "y")
    local mattress = kit.cloth(gg.box({0, 0, high}, {wide - 0.1, long - 0.1, 0.14}, 0.05), "#e9e1cf")
    local pillow = kit.cloth(gg.box({0, l - 0.05 - wide * 0.2, high + 0.09}, {wide * 0.72, wide * 0.32, 0.1}, 0.05), "#f6f0e2")
    return board(l - 0.035, high + 0.32) + board(-l + 0.035, high + 0.12) + frame + mattress + pillow
        + quilt(gg.box({0, -wide * 0.24, high + 0.02}, {wide - 0.04, long - 0.16 - wide * 0.48, 0.16}, 0.05), high)
end

-- A street lamp on a stone foot. Its lantern hangs from an arm on its left, or stands on top.
function kit.lamp(tall: number, arm: boolean?)
    local foot = kit.stones(gg.cylinder({0, 0, 0}, {0, 0, 0.13}, 0.16, 0.12, 0.03), 0.11, "#97928a", "#57534d")
    local post = gg.capsule({0, 0, 0.1}, {0, 0, tall}, 0.035, 0.025) + gg.cylinder({0, 0, 0.13}, {0, 0, 0.22}, 0.06, 0.045, 0.01)
        + kit.ring({0, 0, tall * 0.6}, 0.035, 0.014)
    local at = arm and {0.2, 0, tall - 0.2} or {0, 0, tall + 0.03}
    if arm then
        post += gg.tube{{0, 0, tall - 0.06, 0.022}, {0.09, 0, tall + 0.03, 0.02}, {0.2, 0, tall - 0.02, 0.016}} + gg.capsule({0.2, 0, tall - 0.02}, {0.2, 0, tall - 0.07}, 0.012)
    end
    local x, y, z = at[1], at[2], at[3]
    local cap = gg.cylinder({x, y, z + 0.115}, {x, y, z + 0.16}, 0.09, 0.02, 0.008) + gg.sphere({x, y, z + 0.17}, 0.018)
    local base = gg.cylinder({x, y, z - 0.1}, {x, y, z - 0.075}, 0.05, 0.075, 0.006)
    local bars = gg.capsule({x + 0.072, y, z - 0.08}, {x + 0.096, y, z + 0.115}, 0.009):around(4, "z", at)
    local glass = gg.cylinder({x, y, z - 0.09}, {x, y, z + 0.13}, 0.066, 0.094, 0.02):paint("#ffd987")
    return kit.iron(post + cap + base + bars:turned("z", 45, at)) + foot + glass
end

-- A slope of round-ended shingles `wide` along x, its eaves at y = 0 and `long` up +y, lying on z = 0.
function kit.shingles(wide: number, long: number, size: number)
    local tiles, across, rows = {}, math.ceil(wide / size) + 1, math.ceil(long / (size * 0.95))
    local tile = (gg.cylinder({0, size / 2, 0}, {0, size / 2, size * 0.14}, size * 0.53, size * 0.53, size * 0.04)
        + gg.box({0, size, size * 0.07}, {size * 1.06, size, size * 0.14}, size * 0.03)):turned("x", -5)
    for row = 0, rows - 1 do
        for at = 0, across do
            local x = (at - across / 2 + (row % 2) * 0.5 - 0.25) * size
            -- Darker up where the next row's edge lies over it.
            local color = gg.mix("#8f3d26", "#c4613c", math.random())
            local shaded = tile:paint(color):fade(size * 0.55, size * 1.02, gg.mix(color, "#35130b", 0.75), "y")
            table.insert(tiles, shaded:moved{x, row * size * 0.95, size * 0.1 + math.random() * size * 0.03})
        end
    end
    return gg.join(tiles):meet(gg.box({0, long / 2, 0}, {wide, long, 4})):mottled(0.1, 14):surface{ rough = 0.85 }
end

return kit
