-- The toy world's ground: its colors, the edges its grounds share, and its walls' and rocks' materials. The ramps
-- are the low-poly kit's.
local K = gg.toys
local kit = { K = K }

-- Colors by the names `gg art`'s toy world gives them, as they show on level ground in the scene's daylight.
kit.colors = {
    grass = "#7dbb58", grass_light = "#92cc69", grass_dark = "#69a84a", grass_side = "#4f8f4a", shade = "#54994f",
    dirt = "#c8996a", dirt_light = "#dcb183", dirt_dark = "#b78556", dirt_side = "#a87350",
    paving = "#b4bbd2", paving_light = "#bdc4d9", paving_joint = "#99a1bc", paving_side = "#7d85a3",
    sand = "#efd8a1", sand_dark = "#e7ce95", sand_wet = "#d9bb84", foam = "#f4fbfb",
    shallow = "#74cfe9", shallow_light = "#88d8ed", deep = "#4aa9dc", deep_light = "#59b2e1",
    rock = "#a3abc6", rock_light = "#b3bad2", rock_dark = "#8a91ae", rock_side = "#6a7191",
    peak = "#7f86a2", peak_light = "#9097b2", peak_dark = "#6a7090", peak_side = "#4d5270",
    cave = "#5f5b78", cave_light = "#77738f", cave_dark = "#504c68", cave_side = "#3f3b56",
    board = "#d39d76", board_light = "#d9a680", board_joint = "#bd8561", board_side = "#94604a",
}

local function linear(byte)
    local c = byte / 255
    return if c <= 0.04045 then c / 12.92 else ((c + 0.055) / 1.055) ^ 2.4
end
local function encoded(c)
    c = math.clamp(c, 0, 1)
    local s = if c <= 0.0031308 then c * 12.92 else 1.055 * c ^ (1 / 2.4) - 0.055
    return math.round(s * 255)
end
-- How much brighter the look's light shows a level face than its paint, by channel, in linear light.
local LIFT = { 1.2, 1.136, 1.12 }

-- The paint that shows as `color`, a name of `kit.colors` or `"#rrggbb"`, where it lies level.
-- `front` is for a face toward the viewer instead, which the look's light shows darker than its paint.
function kit.seen(color, front)
    local hex = kit.colors[color] or color
    local out = "#"
    for channel = 1, 3 do
        local byte = tonumber(hex:sub(channel * 2, channel * 2 + 1), 16)
        out ..= string.format("%02x", encoded(linear(byte) / (if front then 0.74 else LIFT[channel])))
    end
    return out
end

-- A height as whole pixels of the look. Level ground at any other height leaves half a pixel of its front showing under
-- each tile, which draws lines across a wide map.
function kit.whole(height: number)
    return math.max(math.round(height * 64), 1) / 64
end

-- One edge for every natural ground and for the cliffs, so a cliff's walls stand where the ground under them ends.
-- It's rounded enough that a coast's steps read as curves from far away.
function kit.edge(height: number)
    return { height = kit.whole(height), edge = 0.03, rounded = 0.4, waves = 2, seed = 7 }
end

-- The edge of what people lay: straight, its corners barely round.
function kit.laid(height: number)
    return { height = kit.whole(height), edge = 0, rounded = 0.1, waves = 1, seed = 7 }
end

-- `ground` in one flat color, its sides darker, as a slab's.
function kit.top(ground, color, side)
    return ground:paint(kit.seen(color)):facing({ 0, 0, 1 }, side, 0.55, 0.3):surface{ rough = 0.9 }
end

-- A flat oval lying on the ground, `wide` by `deep`, for a crumb or a patch.
function kit.crumb(wide, deep, tall, color)
    return gg.cylinder({ 0, 0, 0 }, { 0, 0, tall }, 0.5, 0.42, 0, { sides = 8, turn = 22.5 }):scaled({ wide, deep, 1 })
        :paint(kit.seen(color)):surface{ rough = 0.9 }
end

return kit
