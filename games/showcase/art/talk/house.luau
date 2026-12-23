-- A house front for the edge of a square: plaster between beams, lit windows, a door and a tiled roof that slopes back.
-- Its front wall stands on y = 0 with the middle of its foot at the origin.
local M = require("./props")
local K, ramp = M.K, M.ramp

-- A window whose light is on, `x` and `z` its middle: a pane, a frame, a cross bar, shutters and a box of flowers.
local function window(x, z, shutter, flowers)
    local out = {
        gg.box({ x, -0.02, z }, { 0.66, 0.08, 0.74 }, 0):ramp("#ffb14a", "#ffe9a6"):surface{ glow = 1.5, glow_color = "#ffb851" },
        ramp(K.box({ x, -0.06, z + 0.41 }, { 0.86, 0.12, 0.09 }) + K.box({ x, -0.06, z - 0.41 }, { 0.92, 0.16, 0.09 }) + K.box({ x - 0.37, -0.06, z }, { 0.09, 0.12, 0.76 }) + K.box({ x + 0.37, -0.06, z }, { 0.09, 0.12, 0.76 }), "tan"),
        ramp(K.box({ x, -0.05, z }, { 0.055, 0.1, 0.74 }) + K.box({ x, -0.05, z + 0.06 }, { 0.66, 0.1, 0.055 }), "tan"),
        ramp(K.block({ x - 0.57, -0.05, z }, { 0.28, 0.08, 0.82 }, 0.02) + K.block({ x + 0.57, -0.05, z }, { 0.28, 0.08, 0.82 }, 0.02), shutter),
    }
    if flowers then
        table.insert(out, ramp(K.block({ x, -0.2, z - 0.52 }, { 0.96, 0.26, 0.2 }, 0.02), "copper"))
        for i = 0, 3 do
            table.insert(out, ramp(K.soft({ x - 0.33 + 0.22 * i, -0.2, z - 0.38 }, { 0.27, 0.26, 0.18 }, 0.07), "leaf"))
            table.insert(out, ramp(gg.sphere({ x - 0.33 + 0.22 * i, -0.28, z - 0.27 }, 0.075), if i % 2 == 0 then "red" else "white"))
        end
    end
    return out
end

-- `how`: `wide`, `deep`, `roof` and `shutter` ramps, `door` its place and ramp, `windows` a list of places, `flowers`.
return function(how)
    local half, deep = how.wide / 2, how.deep or 1.5
    local high, rise = 2.35, 1.15
    local parts = {}
    local function add(shape) table.insert(parts, shape) end
    add(ramp(K.box({ 0, deep / 2, high / 2 }, { how.wide, deep, high }), how.wall or "plaster", -0.3, high))
    add(ramp(K.block({ 0, 0.05, 0.14 }, { how.wide + 0.12, 0.34, 0.28 }, 0.03), "stone"))
    -- Beams: posts at the corners, a rail under the eaves and one at the sills.
    local beams = K.box({ half - 0.08, -0.03, high / 2 }, { 0.17, 0.1, high }):mirrored() + K.box({ 0, -0.03, high - 0.24 }, { how.wide, 0.1, 0.16 })
    for _, x in how.posts or {} do beams = beams + K.box({ x, -0.03, high / 2 }, { 0.15, 0.1, high }) end
    add(ramp(beams, "bark", -0.4, high))
    for _, x in how.windows do
        for _, shape in window(x, 1.32, how.shutter, how.flowers) do add(shape) end
    end
    if how.door then
        local x = how.door
        add(ramp(gg.slab({ x, -0.05, 0 }, K.outline(0, 0.98, 1.24, 1.96, { 0.4, 0, 0, 0.4 }, 4), 0.14), "tan"))
        add(ramp(gg.slab({ x, -0.09, 0 }, K.outline(0, 0.92, 1.0, 1.8, { 0.34, 0, 0, 0.34 }, 4), 0.12), how.paint))
        add(ramp(K.box({ x - 0.17, -0.16, 0.9 }, { 0.035, 0.04, 1.6 }) + K.box({ x + 0.17, -0.16, 0.9 }, { 0.035, 0.04, 1.6 }), "bark"))
        add(ramp(gg.sphere({ x + 0.33, -0.19, 0.86 }, 0.065), "gold"))
        add(ramp(K.block({ x, -0.3, 0.07 }, { 1.4, 0.5, 0.14 }, 0.03), "steel"))
        -- A small lamp over it.
        add(gg.box({ x + 0.86, -0.18, 1.72 }, { 0.17, 0.17, 0.24 }, 0.02):ramp("#ffb648", "#fff0b0"):surface{ glow = 2, glow_color = "#ffc05a" })
        add(ramp(K.block({ x + 0.86, -0.17, 1.87 }, { 0.25, 0.25, 0.07 }, 0.02) + K.block({ x + 0.86, -0.17, 1.58 }, { 0.21, 0.21, 0.05 }, 0.015), "slate"))
    end
    -- Rows of fat tiles, each dark at its foot, laid up the slope.
    local rows, run = 6, deep + 0.35
    local lean = math.deg(math.atan2(rise, run))
    local step = math.sqrt(rise * rise + run * run) / rows
    local count = math.round((how.wide + 0.5) / 0.34)
    local w = (how.wide + 0.5) / count
    for row = 0, rows - 1 do
        -- Every other row is shifted by half a tile, and all are cut at the gables.
        local shift = if row % 2 == 0 then 0 else w / 2
        local tile = gg.slab({ -how.wide / 2 - 0.25 + w / 2 - shift, 0, 0 }, K.outline(0, step * 0.5, w * 1.01, step * 1.25, { 0, 0.12, 0.12, 0 }, 2), 0.1, { axis = "z" })
        local line = tile:repeated({ w, 0, 0 }, count + (if row % 2 == 0 then 0 else 1)):meet(gg.box({ 0, 0, 0 }, { how.wide + 0.5, 4, 1 }))
        local z = row / rows * rise
        add(ramp(line:turned("x", lean):moved({ 0, -0.35 + row / rows * run, high - 0.02 + z + 0.02 * (row % 2) }), how.roof, high + z - 0.04, high + z + rise / rows * 1.15))
    end
    add(ramp(K.block({ 0, deep + 0.02, high + rise + 0.03 }, { how.wide + 0.54, 0.24, 0.2 }, 0.05), how.roof))
    return parts
end
