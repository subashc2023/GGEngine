-- Trees of fat clumps, 1.3 to 2 m tall, each within a tile.
local kit = require("./kit")
local K = kit.K
local W = {}

-- A clump: a fat rounded block, wider than it's tall, light on its head.
local function clump(x, y, z, wide, tall, turn)
    return gg.box({ 0, 0, 0 }, { wide, wide * 0.92, tall }, tall * 0.44, { facets = 3 }):turned("z", turn or 0):moved({ x, y, z })
        :ramp("#2a9468", "#86d47c", { z - tall / 2, z + tall / 2 }):surface{ rough = 0.9 }
end
local function trunk(size, tall)
    return K.facets(6, { 0, 0, 0 }, 0.14 * size, 0.1 * size, tall):ramp("#7c5142", "#a56c52", { 0, tall }):surface{ rough = 0.9 }
end
-- A fir's tier: a short lip and then a cone, its foot dark on the head of the one below.
local function tier(z, wide, tip, high, turn)
    return gg.lathe({ 0, 0, z }, { { 0, 0 }, { wide, 0 }, { wide, 0.07 }, { tip, high }, { 0, high } }, { sides = 8, turn = turn })
        :ramp("#237f66", "#62c48c", { z, z + high }):surface{ rough = 0.9 }
end
local KINDS = {
    round = function(s)
        return trunk(s, 0.7 * s), gg.apart{ clump(0.01 * s, 0, 0.88 * s, 0.94 * s, 0.52 * s, 6), clump(-0.05 * s, 0.03, 1.26 * s, 0.7 * s, 0.46 * s, -14) }
    end,
    tall = function(s)
        return trunk(s, 0.8 * s), gg.apart{ clump(-0.15 * s, -0.02, 0.88 * s, 0.66 * s, 0.46 * s, 10),
            clump(0.17 * s, 0.02, 1.04 * s, 0.62 * s, 0.46 * s, -8), clump(-0.02 * s, 0.04, 1.4 * s, 0.66 * s, 0.5 * s, 20) }
    end,
    fir = function(s)
        return trunk(s, 0.5 * s), gg.apart{ tier(0.34 * s, 0.47 * s, 0.22 * s, 0.52 * s, 22.5), tier(0.76 * s, 0.38 * s, 0.16 * s, 0.5 * s, 40),
            tier(1.16 * s, 0.28 * s, 0.03 * s, 0.8 * s, 12) }
    end,
}

-- A tree of a `kind`, `size` times its usual, its foot at `x`, `y`, on the shade that stands it on the grass.
function W.tree(kind, size, x, y)
    local wood, crown = KINDS[kind](size)
    local shade = gg.cylinder({ 0.03, -0.02, 0 }, { 0.03, -0.02, 0.012 }, 0.33 * size, 0.31 * size, 0, { sides = 20 }):scaled({ 1, 0.7, 1 })
        :paint(kit.seen("#70af50")):surface{ rough = 0.9 }
    local parts = {}
    for _, part in { shade, wood, crown } do
        table.insert(parts, part:moved({ x, y, 0 }))
    end
    return parts
end

return W
