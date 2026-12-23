-- What a building looks like before it's done, over `columns` by `rows` tiles from its front-left tile's middle: a plan
-- staked out in chalk and string, then a scaffold round what rises.
local W = require("../colony/wares")
local K, ramp = W.K, W.ramp
local S = {}

function S.plan(columns, rows)
    local x0, x1, y0, y1 = -0.44, columns - 0.56, -0.44, rows - 0.56
    local cx, cy, wide, deep = (x0 + x1) / 2, (y0 + y1) / 2, x1 - x0, y1 - y0
    local paint = function(at, size) return gg.box(at, size):paint("#e9f3ff") end
    local parts = { gg.box({ cx, cy, 0.01 }, { wide, deep, 0.02 }):paint("#5d93e0") }
    for _, y in { y0, y1 } do table.insert(parts, paint({ cx, y, 0.025 }, { wide + 0.07, 0.07, 0.03 })) end
    for _, x in { x0, x1 } do table.insert(parts, paint({ x, cy, 0.025 }, { 0.07, deep + 0.07, 0.03 })) end
    for i = 1, columns * 2 - 1 do table.insert(parts, gg.box({ x0 + wide * i / (columns * 2), cy, 0.015 }, { 0.025, deep, 0.03 }):paint("#8db6f0")) end
    for i = 1, rows * 2 - 1 do table.insert(parts, gg.box({ cx, y0 + deep * i / (rows * 2), 0.015 }, { wide, 0.025, 0.03 }):paint("#8db6f0")) end
    for _, x in { x0, x1 } do for _, y in { y0, y1 } do
        table.insert(parts, ramp(K.facets(4, { x, y, 0 }, 0.07, 0.06, 0.42), "copper"))
        table.insert(parts, ramp(gg.box({ x, y, 0.36 }, { 0.13, 0.13, 0.1 }, 0.02), "red"))
    end end
    return gg.apart(parts)
end

function S.scaffold(columns, rows, tall)
    local x0, x1, y0, y1 = -0.46, columns - 0.54, -0.46, rows - 0.54
    local cx, cy, wide, deep = (x0 + x1) / 2, (y0 + y1) / 2, x1 - x0, y1 - y0
    local parts = {}
    local post = function(x, y) table.insert(parts, ramp(K.facets(4, { x, y, 0 }, 0.075, 0.065, tall + 0.18), "copper")) end
    for _, x in { x0, x1 } do for _, y in { y0, y1 } do post(x, y) end end
    local levels = math.max(1, math.floor(tall / 0.95 + 0.3))
    for n = 1, levels do
        local z = tall * n / levels
        for _, y in { y0, y1 } do table.insert(parts, ramp(K.block({ cx, y - 0.02, z }, { wide + 0.22, 0.2, 0.08 }, 0.015), "sand")) end
        for _, x in { x0, x1 } do table.insert(parts, ramp(K.block({ x, cy, z - 0.07 }, { 0.1, deep + 0.2, 0.08 }, 0.015), "copper")) end
        local low, long = tall * (n - 1) / levels + 0.08, math.sqrt(wide ^ 2 + (tall / levels) ^ 2)
        local lean = math.deg(math.atan2(tall / levels - 0.16, wide))
        table.insert(parts, ramp(gg.box({ cx, y0 - 0.06, (low + z) / 2 - 0.03 }, { long * 0.92, 0.05, 0.08 }):turned("y", if n % 2 == 0 then lean else -lean, { cx, y0 - 0.06, (low + z) / 2 - 0.03 }), "bark"))
    end
    -- A ladder up the front, and a tarpaulin over a corner, once there's room.
    if columns > 1 then
        for _, x in { x1 - 0.42, x1 - 0.12 } do table.insert(parts, ramp(gg.cylinder({ x, y0 - 0.34, 0 }, { x, y0 - 0.1, tall + 0.1 }, 0.035, 0.035, 0, { sides = 6 }), "gold")) end
        for i = 1, math.floor(tall / 0.24) do local t = i * 0.24 / (tall + 0.1) table.insert(parts, ramp(gg.box({ x1 - 0.27, y0 - 0.34 + 0.24 * t, i * 0.24 }, { 0.3, 0.05, 0.05 }), "gold")) end
    end
    return gg.apart(parts)
end

return S
