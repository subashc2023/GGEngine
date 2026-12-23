-- What the market's props share: ramps of its own, planks, goods and stalls. Built from the low-poly kit.
local P = gg.people
local K = P.K
local M = { P = P, K = K }
for name, ramp in {
    -- Walls and roofs, their tops a step darker.
    plaster = { "#e0c89f", "#fff0d2" }, tile = { "#b9434a", "#f0683f" }, slateblue = { "#3f4b8f", "#6f9ad6" }, marble = { "#a9adc8", "#eef0fb" },
    inside = { "#f9e8c2", "#fffaf0" }, crust = { "#a85a26", "#eba952" }, melon = { "#2f7d4f", "#8fd07a" }, grape = { "#5a2f86", "#9a63c8" }, lemon = { "#e6a52a", "#ffe27a" }, water = { "#3f9fd4", "#9be4f5" },
} do
    K.color(name, ramp[1], ramp[2])
end
local ramp = K.ramp
M.ramp = ramp

-- What lies about by chance, the same each time: 0 to 1 for `n`.
function M.chance(n) local x = math.sin(n * 127.1) * 43758.5453 return x - math.floor(x) end

-- `count` balls of radius `r` heaped in a tray `wide` by `deep` round `at`, in ramps by turns.
function M.heap(at, wide, deep, r, ramps, across)
    local by = {}
    local rows = math.max(1, math.floor(deep / (r * 1.75)))
    across = across or math.max(1, math.floor(wide / (r * 1.95)))
    for row = 1, rows do
        for i = 1, across do
            local n = row * 7 + i
            local x = (i - (across + 1) / 2) * wide / across + (M.chance(n) - 0.5) * r * 0.3
            local y = (row - (rows + 1) / 2) * deep / rows
            local name = ramps[(row + i) % #ramps + 1]
            local ball = gg.sphere({ at[1] + x, at[2] + y, at[3] + r * 0.55 + 0.24 * (y + deep / 2) + r * 0.25 * M.chance(n + 3) }, r)
            by[name] = if by[name] then by[name] + ball else ball
        end
    end
    local out = {}
    for name, balls in by do table.insert(out, ramp(balls, name)) end
    return out
end

-- An open tray that leans to the buyer, its middle at `at`.
function M.tray(at, wide, deep, color)
    local rim = K.box({ at[1], at[2] - deep / 2, at[3] + 0.07 }, { wide, 0.05, 0.14 }) + K.box({ at[1], at[2] + deep / 2, at[3] + 0.13 }, { wide, 0.05, 0.26 })
        + K.box({ at[1] - wide / 2 + 0.025, at[2], at[3] + 0.09 }, { 0.05, deep, 0.2 }) + K.box({ at[1] + wide / 2 - 0.025, at[2], at[3] + 0.09 }, { 0.05, deep, 0.2 })
    return ramp(rim, color or "copper")
end

-- A flask of radius `r` standing at `at`, in `color`, its light its own.
function M.flask(at, r, color, tall)
    local glass = gg.sphere({ 0, 0, r }, r):blend(gg.cylinder({ 0, 0, r * 1.7 }, { 0, 0, r * (tall or 2.6) }, r * 0.42, r * 0.42), r * 0.25)
    local cork = gg.cylinder({ 0, 0, r * (tall or 2.6) }, { 0, 0, r * ((tall or 2.6) + 0.55) }, r * 0.46, r * 0.38, 0.01)
    local shine = gg.ellipsoid({ -r * 0.4, -r * 0.8, r * 1.3 }, { r * 0.2, r * 0.12, r * 0.28 }):paint("#ffffff")
    local hue = K.ramps[color]
    return gg.join({ glass:ramp(hue[1], hue[2]):surface{ glow = 0.6, glow_color = hue[2] }, ramp(cork, "tan"), shine }):moved(at)
end

-- A market stall, `wide`, its counter round the origin and its keeper behind it at y = 0.8. Its awning is in stripes of
-- `color` and cream, and `goods` stand on its counter, whose top is at 0.75.
function M.stall(wide, color, goods, sign)
    local half, parts = wide / 2, {}
    local function add(shape) table.insert(parts, shape) end
    -- The counter: upright planks, a pale top, and a cloth that hangs over its front.
    for i = 0, math.round(wide / 0.25) - 1 do
        add(ramp(K.block({ -half + 0.125 + i * 0.25, 0.02, 0.34 }, { 0.235, 0.52, 0.68 }, 0.02), if i % 2 == 0 then "copper" else "bark"))
    end
    add(ramp(K.block({ 0, 0, 0.71 }, { wide + 0.12, 0.72, 0.09 }, 0.025), "tan"))
    local cloth = {}
    for i = 0, 5 do
        local x, w = -half * 0.62 + (i + 0.5) * half * 1.24 / 6, half * 1.24 / 6
        table.insert(cloth, { x - w / 2, 0.35 }); table.insert(cloth, { x, 0.24 })
    end
    table.insert(cloth, { half * 0.62, 0.35 }); table.insert(cloth, { half * 0.62, 0.77 }); table.insert(cloth, { -half * 0.62, 0.77 })
    add(ramp(gg.slab({ 0, -0.375, 0 }, cloth, 0.05), color, 0.1, 0.85))
    -- Posts, and the awning over them: a stripe is a slab that slopes and a tongue that hangs.
    for _, x in { -half + 0.05, half - 0.05 } do
        add(ramp(K.box({ x, 0.02, 1.47 }, { 0.09, 0.09, 2.95 }), "bark"))
        add(ramp(K.box({ x, 0.85, 1.57 }, { 0.09, 0.09, 3.15 }), "bark"))
    end
    local count = math.round(wide / 0.3)
    if count % 2 == 0 then count += 1 end
    local w = (wide + 0.36) / count
    for i = 0, count - 1 do
        local x, name = -half - 0.18 + (i + 0.5) * w, if i % 2 == 0 then color else "cream"
        local roof = gg.slab({ x, 0, 0 }, { { -0.2, 2.87 }, { 0.95, 3.13 }, { 0.95, 3.21 }, { -0.2, 2.95 } }, w, { axis = "x" })
        local tongue = gg.slab({ x, -0.2, 0 }, { { -w / 2, 2.94 }, { w / 2, 2.94 }, { w / 2, 2.76 }, { w * 0.28, 2.68 }, { -w * 0.28, 2.68 }, { -w / 2, 2.76 } }, 0.05)
        add(roof:ramp(K.ramps[name][1], K.ramps[name][2], { 2.75, 3.2 }))
        add(ramp(tongue, name, 2.5, 3.05))
    end
    -- A board for the keeper's name, which the scene writes on it, in a frame.
    if sign then
        add(ramp(gg.slab({ 0, 0.1, 3.2 }, K.outline(0, 0, 1.62, 0.66, 0.16, 5), 0.1, { bevel = 0.02 }), "bark", 2.7, 3.6))
        add(ramp(gg.slab({ 0, 0.03, 3.2 }, K.outline(0, 0, 1.48, 0.52, 0.11, 5), 0.05, { bevel = 0.01 }), "inside", 2.85, 3.5))
    end
    for _, good in goods do add(good) end
    return parts
end

-- Clumps of a crown: fat balls, each a ramp of its own.
function M.crown(list, name)
    local out = {}
    for _, ball in list do table.insert(out, ramp(K.soft({ ball[1], ball[2], ball[3] }, { ball[4] * 2, ball[4] * 1.9, ball[4] * 1.75 }, ball[4] * 0.62):turned("z", ball[5] or 0, { ball[1], ball[2], ball[3] }), ball[6] or name or "green")) end
    return out
end

function M.flat(...)
    local out = {}
    for _, item in { ... } do
        if type(item) == "table" then for _, one in item do table.insert(out, one) end else table.insert(out, item) end
    end
    return out
end
return M
