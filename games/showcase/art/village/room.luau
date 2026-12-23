-- A house of the village, its roof and its front wall cut away to show who lives there, and what stands in one. The
-- middle of the front wall's foot is the origin, and the floor runs back from it to `deep`.
local M = require("../talk/props")
local K, ramp = M.K, M.ramp
local R = { M = M, K = K, ramp = ramp }
R.high = 1.6
for name, pair in { inside = { "#efe0c2", "#fff8ea" }, floor = { "#d39d76", "#d39d76" }, eaves = { "#c39a6f", "#dcb68c" }, straw = { "#c98a3c", "#f4d077" } } do K.color(name, pair[1], pair[2]) end

-- The floor, the back wall with a row of roof left on it, and the side walls. `how`: `wide`, `deep`, `roof` a ramp, and
-- `windows`, a list of { x, curtain }. `things` stand in it.
function R.back(how, things)
    local half, deep, high = how.wide / 2, how.deep, R.high
    local parts = { K.box({ 0, deep / 2, -0.03 }, { how.wide, deep, 0.06 }):paint("#d39d76") }
    local function add(...) for _, shape in { ... } do table.insert(parts, shape) end end
    -- Boards run from side to side, a few lighter, their ends apart.
    local joints = K.box({ 0, 0.01, 0.001 }, { how.wide, 0.022, 0.006 })
    for i = 0, math.floor(deep / 0.32) do
        local y = i * 0.32
        if i > 0 then joints += K.box({ 0, y, 0.001 }, { how.wide, 0.022, 0.006 }) end
        for n = 0, math.floor(how.wide / 2.2) do
            local x = -half + (n + M.chance(i * 5 + n) * 0.8) * 2.2 + 0.4
            if x < half - 0.1 and y + 0.32 <= deep then joints += K.box({ x, y + 0.16, 0.001 }, { 0.022, 0.32, 0.006 }) end
        end
        if i % 3 == 1 and y + 0.3 < deep then add(K.box({ -half + how.wide * (0.2 + 0.6 * M.chance(i)), y + 0.16, 0 }, { 1.7, 0.29, 0.006 }):paint("#daa884")) end
    end
    add(joints:paint("#bd8561"))
    -- Walls: plaster inside, beams at the corners and along the foot, and a dark cut top.
    add(ramp(K.box({ 0, deep + 0.14, high / 2 }, { how.wide + 0.56, 0.28, high }), "inside", -0.2, high))
    add(ramp(K.box({ 0, deep - 0.03, 0.09 }, { how.wide, 0.07, 0.18 }), "bark"), ramp(K.box({ 0, deep - 0.03, high - 0.07 }, { how.wide, 0.08, 0.14 }), "bark"))
    add(ramp(K.box({ half + 0.14, deep / 2 - 0.02, high / 2 }, { 0.28, deep + 0.32, high }):mirrored(), "plaster", -0.4, high + 0.3))
    add(ramp(K.block({ half + 0.14, -0.05, high / 2 }, { 0.3, 0.3, high }, 0.02):mirrored(), "bark", -0.3, high))
    add(ramp(K.block({ half + 0.14, deep / 2, high + 0.03 }, { 0.34, deep + 0.62, 0.07 }, 0.02):mirrored(), "eaves", high - 0.1, high + 0.07))
    -- What's left of the roof: two rows of fat tiles over the back wall.
    local count = math.round((how.wide + 0.9) / 0.36)
    local w = (how.wide + 0.9) / count
    for row = 0, 1 do
        local line
        for i = 0, count - 1 + row do
            local x = -half - 0.45 + (i + 0.5 - row / 2) * w
            local tile = K.block({ x, 0.16, 0 }, { w * 0.97, 0.5, 0.11 }, 0.035)
            line = if line then line + tile else tile
        end
        line = line:meet(gg.box({ 0, 0, 0 }, { how.wide + 0.9, 3, 3 })):turned("x", 32):moved({ 0, deep + 0.36 * row, high + 0.1 + 0.24 * row })
        add(ramp(line, how.roof, high - 0.05 + 0.24 * row, high + 0.36 + 0.24 * row))
    end
    for _, one in how.windows or {} do
        local x, z = one[1], 0.98
        add(K.box({ x, deep - 0.02, z }, { 0.62, 0.06, 0.62 }):ramp("#8fd3ee", "#d8f3fb"))
        add(ramp(K.box({ x, deep - 0.06, z + 0.35 }, { 0.8, 0.1, 0.08 }) + K.box({ x - 0.35, deep - 0.05, z }, { 0.08, 0.09, 0.66 }) + K.box({ x + 0.35, deep - 0.05, z }, { 0.08, 0.09, 0.66 }) + K.box({ x, deep - 0.05, z }, { 0.05, 0.08, 0.62 }) + K.box({ x, deep - 0.05, z + 0.04 }, { 0.62, 0.08, 0.05 }), "tan"))
        add(ramp(K.block({ x, deep - 0.1, z - 0.36 }, { 0.86, 0.2, 0.08 }, 0.02), "tan"))
        add(ramp(K.soft({ x - 0.3, deep - 0.12, z + 0.05 }, { 0.2, 0.08, 0.66 }, 0.03) + K.soft({ x + 0.3, deep - 0.12, z + 0.05 }, { 0.2, 0.08, 0.66 }, 0.03), one[2]))
    end
    for _, list in things do for _, shape in list do add(shape) end end
    return parts
end

-- The front wall, cut low, with a gap for the door at `door` and a mat of `mat` before it.
function R.front(how)
    local half, x, gap = how.wide / 2, how.door, 0.75
    local parts = {}
    for _, run in { { -half, x - gap }, { x + gap, half } } do
        local wide, middle = run[2] - run[1], (run[1] + run[2]) / 2
        table.insert(parts, ramp(K.box({ middle, 0, 0.2 }, { wide, 0.26, 0.4 }), "plaster", -0.3, 0.45))
        table.insert(parts, ramp(K.block({ middle, 0, 0.43 }, { wide, 0.32, 0.08 }, 0.02), "eaves", 0.36, 0.47))
        table.insert(parts, ramp(K.box({ middle, -0.03, 0.06 }, { wide, 0.28, 0.12 }), "stone"))
    end
    for _, side in { -1, 1 } do table.insert(parts, ramp(K.block({ x + side * (gap + 0.02), 0, 0.42 }, { 0.2, 0.36, 0.84 }, 0.03), "bark")) end
    table.insert(parts, ramp(K.block({ x, -0.36, 0.02 }, { 1.2, 0.5, 0.04 }, 0.015), how.mat))
    return parts
end

-- A rug `wide` by `deep`, round at the corners by `round`, its border of another ramp.
function R.rug(x, y, wide, deep, color, trim, round)
    local function flat(by, z) return gg.slab({ x, y, z }, K.outline(0, 0, wide - by, deep - by, math.max((round or 0.12) - by / 2, 0.02), if round then 6 else 2), 0.03, { axis = "z" }) end
    local a, b = K.ramps[color], K.ramps[trim]
    return { flat(0, 0.015):paint(gg.mix(b[1], b[2], 0.6)), flat(0.22, 0.022):paint(gg.mix(a[1], a[2], 0.55)), flat(0.62, 0.028):paint(gg.mix(a[1], a[2], 0.85)), flat(0.8, 0.034):paint(gg.mix(a[1], a[2], 0.55)) }
end

-- A bed made up, 1 m by 2, its head to the back at `y`. Whoever sleeps in it lies in the middle of it, 0.42 up.
function R.bed(x, y, quilt, trim, long)
    long = long or 2
    local at = y - long / 2
    local a, b = K.ramps[quilt], K.ramps[trim]
    return {
        ramp(K.block({ x, y - 0.07, 0.48 }, { 1.12, 0.14, 0.96 }, 0.04), "copper"), ramp(K.block({ x, y - long + 0.05, 0.27 }, { 1.12, 0.12, 0.54 }, 0.04), "copper"),
        ramp(K.box({ x, at, 0.18 }, { 1.02, long - 0.1, 0.2 }), "bark"), ramp(K.soft({ x, at, 0.33 }, { 0.98, long - 0.2, 0.18 }, 0.06), "cream"),
        ramp(K.soft({ x, y - 0.4, 0.46 }, { 0.72, 0.42, 0.18 }, 0.08), "white"),
        K.soft({ x, at - 0.27, 0.38 }, { 1.04, long - 0.74, 0.2 }, 0.07):ramp(a[1], a[2], { 0.1, 0.46 }), K.soft({ x, y - 0.74, 0.41 }, { 1.06, 0.2, 0.18 }, 0.06):paint(b[2]),
    }
end

-- A stone hearth against the back wall at `y`, its fire lit, `pot` hung over it.
function R.hearth(x, y, pot)
    local parts = {
        ramp(K.block({ x, y - 0.22, 0.62 }, { 1.3, 0.44, 1.24 }, 0.04), "stone"), ramp(K.block({ x, y - 0.26, 1.28 }, { 1.5, 0.58, 0.12 }, 0.03), "copper"),
        ramp(K.block({ x, y - 0.12, 1.75 }, { 0.86, 0.34, 0.86 }, 0.04), "stone", 0.9, 2.2), ramp(K.block({ x, y - 0.12, 2.2 }, { 1.0, 0.46, 0.1 }, 0.03), "steel"),
        gg.slab({ x, y - 0.45, 0 }, K.outline(0, 0.46, 0.8, 0.84, { 0.3, 0, 0, 0.3 }, 3), 0.04):paint("#2f2433"),
        ramp(K.block({ x, y - 0.62, 0.04 }, { 1.2, 0.42, 0.08 }, 0.02), "steel"),
        ramp(gg.cylinder({ x - 0.26, y - 0.52, 0.13 }, { x + 0.26, y - 0.48, 0.13 }, 0.065), "bark"),
    }
    for i, one in { { -0.13, 0.3 }, { 0.02, 0.46 }, { 0.16, 0.26 } } do
        table.insert(parts, gg.tube({ { x + one[1], y - 0.52, 0.16, 0.05 }, { x + one[1] * 0.9, y - 0.53, 0.18 + one[2] * 0.35, 0.1 }, { x + one[1] * 0.7, y - 0.52, 0.18 + one[2], 0.012 } }):ramp("#ff7a2a", "#ffe07a"):surface{ glow = 2.2, glow_color = "#ff9d3c" })
    end
    if pot then table.insert(parts, ramp(gg.lathe({ x, y - 0.56, 0.46 }, { { 0, 0 }, { 0.17, 0.02 }, { 0.23, 0.14 }, { 0.19, 0.26 }, { 0.23, 0.29 }, { 0, 0.27 } }, { sides = 10 }), "slate")) end
    return parts
end

-- Shelves on the back wall at `y`, `wide`, a board at each of `heights`, with `goods` a list of { kind, ramp } along each.
function R.shelf(x, y, wide, heights, goods)
    local parts, n = {}, 0
    local low, high = heights[1], heights[#heights]
    table.insert(parts, ramp(K.box({ x, y - 0.03, (low + high) / 2 + 0.2 }, { wide, 0.06, high - low + 0.5 }), "bark"))
    table.insert(parts, ramp(K.block({ x - wide / 2, y - 0.15, (low + high) / 2 + 0.16 }, { 0.08, 0.32, high - low + 0.62 }, 0.02) + K.block({ x + wide / 2, y - 0.15, (low + high) / 2 + 0.16 }, { 0.08, 0.32, high - low + 0.62 }, 0.02), "copper"))
    for _, z in heights do
        table.insert(parts, ramp(K.block({ x, y - 0.17, z }, { wide, 0.34, 0.07 }, 0.015), "copper", z - 0.1, z + 0.04))
        local across = math.floor((wide - 0.1) / 0.27)
        for i = 1, across do
            local at = x + (i - (across + 1) / 2) * (wide - 0.14) / across
            n += 1
            local good = goods[(n - 1) % #goods + 1]
            for _, shape in R.good(good[1], good[2], { at, y - 0.19, z + 0.035 }) do table.insert(parts, shape) end
        end
    end
    return parts
end

-- One of the goods, 0.24 m across, standing at `at`.
function R.good(kind, color, at)
    local function here(shape) return shape:moved(at) end
    if kind == "jar" then
        return { here(ramp(gg.lathe({ 0, 0, 0 }, { { 0, 0 }, { 0.09, 0 }, { 0.115, 0.05 }, { 0.115, 0.17 }, { 0.08, 0.21 }, { 0, 0.21 } }, { sides = 10 }), color)), here(ramp(K.disc(10, { 0, 0, 0.235 }, 0.09, 0.05, "z"), "tan")) }
    elseif kind == "flask" then return { M.flask(at, 0.095, color) }
    elseif kind == "cloth" then return { here(ramp(K.soft({ 0, 0, 0.055 }, { 0.24, 0.24, 0.1 }, 0.035), color)), here(ramp(K.soft({ 0, 0, 0.155 }, { 0.22, 0.24, 0.09 }, 0.035), "cream")) }
    elseif kind == "books" then return { here(ramp(K.box({ -0.08, 0, 0.13 }, { 0.07, 0.2, 0.26 }), color)), here(ramp(K.box({ 0, 0, 0.115 }, { 0.07, 0.2, 0.23 }), "cream")), here(ramp(K.box({ 0.09, 0, 0.13 }, { 0.08, 0.2, 0.26 }), "gold")) }
    elseif kind == "fruit" then return { here(ramp(gg.sphere({ -0.065, -0.05, 0.07 }, 0.07) + gg.sphere({ 0.07, -0.05, 0.07 }, 0.07) + gg.sphere({ 0, -0.02, 0.17 }, 0.07), color)) }
    elseif kind == "cheese" then return { here(ramp(K.disc(12, { 0, 0, 0.06 }, 0.125, 0.12, "z"), "gold")), here(ramp(K.disc(12, { 0, 0, 0.17 }, 0.1, 0.1, "z"), color)) }
    elseif kind == "loaf" then return { here(ramp(gg.ellipsoid({ 0, 0, 0.07 }, { 0.125, 0.1, 0.09 }), "crust")) }
    elseif kind == "pot" then
        return { here(ramp(gg.lathe({ 0, 0, 0 }, { { 0, 0 }, { 0.07, 0 }, { 0.1, 0.12 }, { 0, 0.12 } }, { sides = 8 }), "copper")), here(ramp(K.soft({ 0, 0, 0.2 }, { 0.22, 0.2, 0.18 }, 0.07), color)) }
    end
    return {}
end

-- A chest, a stool, a sack and a chair whose back is to the wall.
function R.chest(x, y, color)
    return { ramp(K.block({ x, y, 0.2 }, { 0.84, 0.5, 0.4 }, 0.03), color or "copper"), ramp(K.soft({ x, y, 0.46 }, { 0.88, 0.54, 0.2 }, 0.07), "bark"),
        ramp(K.box({ x - 0.27, y, 0.3 }, { 0.08, 0.56, 0.56 }) + K.box({ x + 0.27, y, 0.3 }, { 0.08, 0.56, 0.56 }), "slate"), ramp(K.block({ x, y - 0.27, 0.36 }, { 0.14, 0.05, 0.16 }, 0.015), "gold") }
end
function R.sack(x, y, s)
    return { ramp(gg.lathe({ 0, 0, 0 }, { { 0, 0 }, { 0.22, 0 }, { 0.28, 0.12 }, { 0.24, 0.32 }, { 0.09, 0.42 }, { 0.15, 0.52 }, { 0, 0.5 } }, { rounded = 0.04, smooth = true }):scaled(s, { 0, 0, 0 }):moved({ x, y, 0 }), "cream"), ramp(gg.torus({ x, y, 0.41 * s }, 0.085 * s, 0.032 * s), "belt") }
end
function R.chair(x, y, color)
    return { ramp(K.block({ x, y, 0.3 }, { 0.6, 0.5, 0.08 }, 0.02), color), ramp(K.box({ x - 0.24, y, 0.14 }, { 0.08, 0.4, 0.28 }) + K.box({ x + 0.24, y, 0.14 }, { 0.08, 0.4, 0.28 }), "bark"), ramp(K.block({ x, y + 0.24, 0.6 }, { 0.62, 0.09, 0.56 }, 0.03), color) }
end
function R.crate(x, y, s, color)
    local h = s
    return { ramp(K.block({ x, y, h / 2 }, { s, s * 0.9, h }, 0.02), color or "tan"), ramp(K.box({ x, y - s * 0.45, h * 0.12 }, { s * 1.04, 0.05, h * 0.2 }) + K.box({ x, y - s * 0.45, h * 0.88 }, { s * 1.04, 0.05, h * 0.2 }), "copper") }
end
function R.barrel(x, y)
    return { ramp(gg.lathe({ x, y, 0 }, { { 0, 0 }, { 0.25, 0 }, { 0.33, 0.28 }, { 0.33, 0.5 }, { 0.26, 0.8 }, { 0, 0.8 } }, { sides = 10 }), "copper"),
        ramp(gg.lathe({ x, y, 0 }, { { 0.2, 0.14 }, { 0.31, 0.14 }, { 0.34, 0.24 }, { 0.2, 0.24 } }, { sides = 10 }) + gg.lathe({ x, y, 0 }, { { 0.2, 0.55 }, { 0.34, 0.55 }, { 0.31, 0.65 }, { 0.2, 0.65 } }, { sides = 10 }), "slate") }
end
-- A table, its middle at the origin and `wide` across, with a cloth of `color` down its middle and `things` on its top, 0.62 up.
function R.table(wide, color, things)
    local parts = { ramp(K.box({ wide / 2 - 0.12, -0.24, 0.28 }, { 0.11, 0.11, 0.56 }):mirrored() + K.box({ wide / 2 - 0.12, 0.24, 0.28 }, { 0.11, 0.11, 0.56 }):mirrored(), "bark"), ramp(K.block({ 0, 0, 0.58 }, { wide, 0.72, 0.09 }, 0.025), "tan"),
        ramp(K.box({ 0, 0, 0.63 }, { wide * 0.42, 0.74, 0.02 }) + K.box({ 0, -0.375, 0.53 }, { wide * 0.42, 0.03, 0.22 }), color) }
    for _, list in things do for _, shape in list do table.insert(parts, shape) end end
    return parts
end
return R
