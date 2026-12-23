-- `gg.diorama`: HD-2D's world, 3D blocks whose every edge lies on a grid of 24 pixels a metre, the grid its people are drawn
-- on. A wall isn't textured. Each patch of color a pixel artist would paint is a thin block of its own, standing out a
-- pixel or less, so a low sun catches its edge. The gg-art skill's `styles/hd2d.md` says when to use each.
--
--     local Q = gg.diorama
--     return Q.all(Q.stand(Q.stones(48, 40, 1), 0, 0, 0), Q.stand(Q.door(13, 22, 34), 0, 0, 0))
--
-- Everything is in pixels. A surface is a list of patches made flat: `u` to the right, `v` up, `n` out toward the viewer.
-- `Q.stand` stands it as a wall, `Q.lay` lays it as ground and `Q.lean` leans it as a roof.
local K = gg.toys
local Q = { a_metre = 24 }
local U = 1 / Q.a_metre

-- Shades, dark to light, each ramp's darks toward violet and its lights toward yellow.
Q.ramps = K.strict({
    stone = { "#3a3346", "#5a5164", "#716779", "#887d8a", "#aea2a4" },
    plaster = { "#a57a5c", "#c79c72", "#dcb788", "#e8caa0", "#f4dfb8" },
    timber = { "#2f1c22", "#4a2a26", "#653b2c", "#87543a", "#a8734c" },
    plank = { "#40262a", "#6b4231", "#87563b", "#9f6c48", "#bf8c5e" },
    clay = { "#5b2230", "#8a3430", "#aa4a35", "#c5653f", "#e08a52" },
    slate = { "#2a2c47", "#3d4468", "#4f5a82", "#65739b", "#8c9bb8" },
    grass = { "#24403a", "#35593a", "#4a7340", "#638c45", "#8fae55" },
    earth = { "#3a2a30", "#5a4038", "#785642", "#94704f", "#b59066" },
    cobble = { "#4a3f48", "#6d5d60", "#83726f", "#9a8880", "#bba893" },
    leaf = { "#1d3a38", "#2c573a", "#437a3f", "#6b9d46", "#a5c65a" },
    pine = { "#182f3a", "#204740", "#2f6246", "#4b814c", "#7aa65a" },
    autumn = { "#5a2430", "#93402f", "#c4662f", "#e2933a", "#f7c65a" },
    iron = { "#1f1d2a", "#35333f", "#4d4c58", "#6d6d77", "#9a9a9c" },
    red = { "#5a1a30", "#8c2836", "#b93b3c", "#d85a46", "#f0855a" },
    cream = { "#8a7674", "#b8a490", "#d9c6a6", "#eddfbf", "#fff3d6" },
    water = { "#14304a", "#1c4660", "#2a6278", "#4a8f98", "#a5d6cc" },
}, "gg.diorama.ramps")

-- `color`'s five, and what they're mixed toward, as the ramps above go.
local function five(foot, color, head)
    return { gg.mix(foot, "#00002a", 0.54), foot, color, head, gg.mix(head, "#ffffb6", 0.2) }
end

-- Adds ramp `name`, or replaces the kit's, from one color, or from a dark one through `color` to a light one.
function Q.color(name, color, dark, light)
    Q.ramps[name] = five(dark or gg.mix(color, "#00002e", 0.41), gg.mix(color, color, 0), light or gg.mix(color, "#ffffb1", 0.09))
end
-- The look's palette comes before the kit's own, as `gg.toys` has it.
for name, given in K.look do Q.color(name, given[2], given[1], given[3]) end

local function shades(name) return K.named(Q.ramps, name, "ramp") end

-- Numbers by chance, the same each time: `r()` is from 0 to 1, `r(n)` from 1 to n.
function Q.chance(seed)
    local state = seed * 7919 + 13
    return function(n)
        state = (state * 48271 + 11) % 2147483647
        local share = state / 2147483647
        return if n then math.floor(share * n) + 1 else share
    end
end

-- A block: its low corner, its size, its color. `glow` lights it by itself.
function Q.block(x, y, z, w, d, h, color, glow)
    local made = gg.box({ (x + w / 2) * U, (y + d / 2) * U, (z + h / 2) * U }, { w * U, d * U, h * U }, 0):paint(color)
    return if glow then made:surface{ glow = glow, glow_color = color } else made:surface{ rough = 0.95 }
end

-- A patch of a surface, out of it by `out` pixels. Its back is a pixel behind the surface.
local function patch(u, v, w, h, color, out, glow) return { u, v, w, h, color, out or 0.35, glow } end
Q.patch = patch

local function placed(list, make)
    local parts = {}
    for i, p in list do parts[i] = make(p) end
    return parts
end
-- A surface as a wall whose low left corner is at `x, y, z`: toward the viewer, or turned `yaw` degrees.
function Q.stand(list, x, y, z, yaw)
    return placed(list, function(p)
        local made = Q.block(p[1], -p[6], p[2], p[3], p[6] + 1, p[4], p[5], p[7])
        if yaw then made = made:turned("z", yaw, { 0, 0, 0 }) end
        return made:moved({ x * U, y * U, z * U })
    end)
end
-- A surface lying on the ground, `v` to the back.
function Q.lay(list, x, y, z)
    return placed(list, function(p) return Q.block(x + p[1], y + p[2], z - 1, p[3], p[4], p[6] + 1, p[5], p[7]) end)
end
-- A surface leaning back `degrees` from upright, its low edge at `x, y, z`.
function Q.lean(list, x, y, z, degrees, yaw)
    return placed(list, function(p)
        local made = Q.block(p[1], -p[6], p[2], p[3], p[6] + 1.5, p[4], p[5], p[7]):turned("x", -degrees, { 0, 0, 0 })
        if yaw then made = made:turned("z", yaw, { 0, 0, 0 }) end
        return made:moved({ x * U, y * U, z * U })
    end)
end
-- Lists into one.
function Q.all(...)
    local parts = {}
    for i = 1, select("#", ...) do
        local list = select(i, ...)
        if list == nil then error(`all's list {i} is nothing`) end
        if type(list) == "table" then
            for _, part in list do parts[#parts + 1] = part end
        else
            parts[#parts + 1] = list
        end
    end
    return parts
end

------------------------------------------------------------------------------------------------ Surfaces

-- Rubble: uneven courses of stones, each lit along its top and dark along its foot. Two in three show their light.
function Q.stones(w, h, seed, ramp, course)
    local r, c = Q.chance(seed), shades(ramp or "stone")
    local list = { patch(0, 0, w, h, c[1], 0) }
    local v = 0
    while v < h do
        local tall = math.min((course or 5) + r(3) - 1, h - v)
        if h - v - tall < 3 then tall = h - v end
        local u = -r(5)
        while u < w do
            local long = 5 + r(8)
            local from, to = math.max(u, 0), math.min(u + long, w)
            if to - from >= 2 and tall >= 3 then
                local shade, out = c[2 + r(3) - (if r() < 0.4 then 1 else 0)], 0.6 + 0.5 * r()
                shade = if shade == c[1] then c[2] else shade
                list[#list + 1] = patch(from, v, to - from - 1, tall - 1, shade, out)
                if to - from > 4 then
                    if r() < 0.66 then list[#list + 1] = patch(from + 1, v + tall - 2, to - from - 3, 1, c[5], out + 0.12) end
                    if r() < 0.5 then list[#list + 1] = patch(from, v, to - from - 2, 1, c[2], out + 0.12) end
                end
            end
            u += long
        end
        v += tall
    end
    return list
end

-- Plaster: one flat color, a stain along its foot and a few patches a shade off. Calm, since windows and people are not.
function Q.plaster(w, h, seed)
    local r, c = Q.chance(seed), Q.ramps.plaster
    local list = { patch(0, 0, w, h, c[3], 0) }
    local u = 0
    while u < w do
        local long = math.min(4 + r(9), w - u)
        list[#list + 1] = patch(u, 0, long, 1 + r(3), c[2], 0.1)
        u += long
    end
    for _ = 1, w * h / 260 do
        local a, b, long = r(w - 9), r(h - 6), 3 + r(5)
        local shade = if r() < 0.6 then c[4] else c[2]
        list[#list + 1] = patch(a, b, long, 2, shade, 0.12)
        list[#list + 1] = patch(a + 1 + r(2), b - 1, long - 2, 1, shade, 0.12)
    end
    return list
end

-- A beam, upright or level by its longer side: lit along its left or its top, with a line or two of grain.
function Q.beam(u, v, w, h, seed, out, ramp)
    local r, c = Q.chance(seed), shades(ramp or "timber")
    out = out or 1.5
    local list = { patch(u, v, w, h, c[3], out) }
    if h > w then
        list[#list + 1] = patch(u, v, 1, h, c[4], out + 0.1)
        for _ = 1, h / 22 do list[#list + 1] = patch(u + 2, v + r(math.max(h - 9, 1)), 1, 4 + r(5), c[2], out + 0.1) end
    else
        list[#list + 1] = patch(u, v + h - 1, w, 1, c[4], out + 0.1)
        for _ = 1, w / 26 do list[#list + 1] = patch(u + r(math.max(w - 12, 1)), v + 1, 5 + r(6), 1, c[2], out + 0.1) end
    end
    return list
end

-- Boards side by side, upright, or level with `level`.
function Q.boards(w, h, seed, ramp, wide, level)
    local r, c = Q.chance(seed), shades(ramp or "plank")
    local list = { patch(0, 0, w, h, c[1], 0) }
    local across, long = if level then h else w, if level then w else h
    local function lie(a, b, x, y, shade, out)
        list[#list + 1] = if level then patch(b, a, y, x, shade, out) else patch(a, b, x, y, shade, out)
    end
    local at = 0
    while at < across do
        local broad = math.min((wide or 5) + r(2) - 1, across - at)
        if broad >= 2 then
            local out = 0.5 + 0.4 * r()
            lie(at, 0, broad - 1, long, c[2 + r(2)], out)
            if level then lie(at + broad - 2, 0, 1, long, c[5 - r(2)], out + 0.1) else lie(at, 0, 1, long, c[5 - r(2)], out + 0.1) end
            for _ = 1, long / 24 do lie(at + r(math.max(broad - 3, 1)), r(math.max(long - 8, 1)), 1, 3 + r(6), c[2], out + 0.12) end
        end
        at += broad
    end
    return list
end

-- Shingles: rows of 5, each a little proud at its foot, a dark line under it and a light one along it here and there.
function Q.shingles(w, h, seed, ramp)
    local r, c = Q.chance(seed), shades(ramp or "clay")
    local list = { patch(0, 0, w, h, c[1], 0) }
    local row, v = 0, 0
    while v < h do
        local tall = math.min(5, h - v)
        local u = if row % 2 == 0 then 0 else -3
        while u < w do
            local long = 6
            local from, to = math.max(u, 0), math.min(u + long, w)
            local pick = r()
            local shade = if pick < 0.2 then c[2] elseif pick < 0.62 then c[3] elseif pick < 0.93 then c[4] else c[5]
            if to - from > 1 then
                list[#list + 1] = patch(from, v, to - from - 1, tall, shade, 0.7 + (row % 2) * 0.15)
                list[#list + 1] = patch(from, v, to - from - 1, 1, if pick < 0.62 then c[4] else c[5], 1.5)
            end
            u += long
        end
        row += 1
        v += tall
    end
    return list
end

-- Grass over `w` by `d`: one green, tufts of 3 to 5 strokes two shades off, and a few flowers. Tufts 1 to 4 tall catch light.
function Q.grass(w, d, seed, bare)
    local r, c = Q.chance(seed), Q.ramps.grass
    local list = { Q.patch(0, 0, w, d, c[3], 0) }
    for _ = 1, w * d / 78 do
        local u, v, pick = r(w - 6), r(d - 4), r()
        if bare and bare(u, v) then continue end
        local shade = if pick < 0.38 then c[2] elseif pick < 0.86 then c[4] else c[5]
        list[#list + 1] = Q.patch(u, v, 1, 2, shade, 0.4 + r(2))
        list[#list + 1] = Q.patch(u + 2, v, 1, 3, shade, 0.4 + r(3))
        if pick < 0.7 then list[#list + 1] = Q.patch(u + 1, v - 1, 3, 1, shade, 0.3) end
        if pick > 0.972 then
            local bloom = if r() < 0.5 then "#f6d06a" else "#e7e2f2"
            list[#list + 1] = Q.patch(u + 3, v + 1, 2, 1, bloom, 3)
            list[#list + 1] = Q.patch(u + 2, v + 3, 1, 1, bloom, 3)
        end
    end
    return list
end
-- Cobbles over `w` by `d`, worn to earth here and there. Along both its sides grass comes in by up to 7.
function Q.cobbles(w, d, seed)
    local r, c, e = Q.chance(seed), Q.ramps.cobble, Q.ramps.earth
    local list = { Q.patch(0, 0, w, d, e[2], 0) }
    local v = 0
    while v < d - 2 do
        local tall = 3 + r(2)
        local u = -r(4)
        while u < w do
            local long = 4 + r(5)
            local edge = math.min(v, d - v - tall)
            local worn = math.noise(u / 34, v / 15, seed + 0.5) > 0.24
            if u > 0 and u + long < w and not worn and (edge > 6 or r() < edge / 6) then
                local shade, out = c[1 + r(3)], 0.6 + 0.7 * r()
                list[#list + 1] = Q.patch(u, v, long - 1, tall - 1, shade, out)
                list[#list + 1] = Q.patch(u + 1, v + tall - 2, long - 3, 1, c[if r() < 0.4 then 5 else 4], out + 0.1)
            elseif r() < 0.3 then
                list[#list + 1] = Q.patch(u, v + 1, 2 + r(3), 1, e[2 + r(2)], 0.3)
            end
            u += long
        end
        v += tall
    end
    for _, side in { 0, d } do
        local u = 0
        while u < w do
            local long, deep = 3 + r(8), 1 + r(5)
            list[#list + 1] = Q.patch(u, if side == 0 then 0 else d - deep, long, deep, Q.ramps.grass[2 + r(2)], 1.3)
            u += long
        end
    end
    return list
end

-- A window's frame, its panes alight, and its sill. Panes are paler toward their middle, as a lamp behind them makes them.
function Q.window(u, v, w, h, how)
    how = K.settings(how, "across, up, glow, shutters, flowers", "a window")
    local c, glow = Q.ramps.timber, how.glow or 1.5
    local list = { patch(u - 2, v - 2, w + 4, h + 4, c[2], 1.2), patch(u - 2, v + h + 1, w + 4, 1, c[4], 1.5), patch(u - 3, v - 4, w + 6, 2, c[4], 3) }
    local across, up = how.across or 2, how.up or 2
    local pw, ph = (w + 1) / across, (h + 1) / up
    for i = 0, across - 1 do
        for j = 0, up - 1 do
            local x, z = math.floor(u + i * pw + 0.5), math.floor(v + j * ph + 0.5)
            local wide, tall = math.floor(pw - 0.5), math.floor(ph - 0.5)
            list[#list + 1] = patch(x, z, wide, tall, "#f0a02a", 1.4, glow)
            list[#list + 1] = patch(x + 1, z, wide - 2, math.max(tall - 2, 1), "#ffd05a", 1.45, glow * 1.25)
        end
    end
    if how.shutters then
        for _, x in { u - 9, u + w + 3 } do
            for i = 0, 2 do
                list[#list + 1] = patch(x + 2 * i, v - 1, 2, h + 2, shades(how.shutters)[3 + i % 2], 1.2 + 0.2 * (i % 2))
            end
            list[#list + 1] = patch(x, v + 2, 6, 1, shades(how.shutters)[2], 1.7)
            list[#list + 1] = patch(x, v + h - 3, 6, 1, shades(how.shutters)[2], 1.7)
        end
    end
    if how.flowers then
        local r = Q.chance(u + v)
        for x = u - 3, u + w + 1, 2 do
            list[#list + 1] = patch(x, v - 3 + r(2), 3, 3, Q.ramps.leaf[2 + r(3)], 3 + r())
            if r() < 0.6 then list[#list + 1] = patch(x, v + r(2) - 1, 2, 2, if r() < 0.5 then "#e8556a" else "#ffd07a", 4.2) end
        end
    end
    return list
end

-- A door of boards in a stout frame, `w` by `h`, its foot at `u`.
function Q.door(u, w, h, ramp)
    local list = {}
    for _, p in Q.beam(u - 3, 0, 3, h + 3, u, 2) do list[#list + 1] = p end
    for _, p in Q.beam(u + w, 0, 3, h + 3, u + 1, 2) do list[#list + 1] = p end
    for _, p in Q.beam(u - 4, h, w + 8, 4, u + 2, 2.4) do list[#list + 1] = p end
    for _, p in Q.boards(w, h, u + 5, ramp or "plank", 4) do list[#list + 1] = patch(p[1] + u, p[2], p[3], p[4], p[5], p[6] + 1.4) end
    for _, z in { 6, h - 9 } do list[#list + 1] = patch(u, z, w - 4, 2, Q.ramps.iron[2], 2.8) end
    list[#list + 1] = patch(u + w - 4, h / 2 - 2, 2, 3, "#e0b050", 3.4)
    return list
end

-- Leaves on a clump: small flat cards that face the viewer, so that from the front they read as clusters of pixels.
-- Light ones gather at the upper left. The clump's middle and half sizes are in pixels.
function Q.leaves(x, y, z, rx, ry, rz, count, seed, ramp)
    local r, c = Q.chance(seed), shades(ramp or "leaf")
    local list = { Q.block(x - rx * 0.62, y - ry * 0.5, z - rz * 0.62, rx * 1.24, ry, rz * 1.24, c[1]) }
    for i = 1, count do
        -- Over the ball by the golden angle, the back third left out.
        local up = 1 - 2 * (i - 0.5) / count
        local around = i * 2.39996
        local flat = math.sqrt(1 - up * up)
        local a, b = math.cos(around) * flat, math.sin(around) * flat
        if b < 0.45 then
            local light = 0.62 * up - 0.38 * a + 0.55 * (r() - 0.5)
            local shade = if light > 0.62 then 5 elseif light > 0.22 then 4 elseif light > -0.22 then 3 elseif light > -0.6 then 2 else 1
            local wide, tall = 2 + r(3), 1 + r(2)
            local px, py, pz = math.floor(x + a * rx - wide / 2 + 0.5), y + b * ry, math.floor(z + up * rz - tall / 2 + 0.5)
            list[#list + 1] = Q.block(px, py, pz, wide, 1.5, tall, c[shade])
            list[#list + 1] = Q.block(px + (if r() < 0.5 then -1 else 1), py + 0.3, pz - 1, wide - 1, 1.5, tall, c[math.max(shade - (if r() < 0.5 then 1 else 0), 1)])
        end
    end
    return list
end

local HOLDS = { list = "table", how = "table", color = "string", dark = "string", light = "string", name = "string", ramp = "string", bare = "boolean", level = "boolean" }
-- `make`, called `called`, which takes what `takes` lists. All are numbers but those `HOLDS` names, and one too many is told.
local function checked(called, takes, make)
    local all = {}
    for name, spare in string.gmatch(takes, "([%w_]+)(%??)") do table.insert(all, { name, HOLDS[name] or "number", spare == "" }) end
    return function(...)
        for i, about in all do
            local value = select(i, ...)
            if value == nil and about[3] then error(`{about[1]} is missing: it's {called}({takes})`) end
            if value ~= nil and type(value) ~= about[2] then error(`{about[1]} must be a {about[2]}, not a {type(value)}: it's {called}({takes})`) end
        end
        if select("#", ...) > #all then error(`{called} takes no more than {called}({takes})`) end
        return make(...)
    end
end

for name, takes in {
    color = "name, color, dark?, light?", block = "x, y, z, w, d, h, color, glow?", patch = "u, v, w, h, color, out?, glow?",
    stand = "list, x, y, z, yaw?", lay = "list, x, y, z", lean = "list, x, y, z, degrees, yaw?",
    stones = "w, h, seed, ramp?, course?", plaster = "w, h, seed", beam = "u, v, w, h, seed, out?, ramp?", boards = "w, h, seed, ramp?, wide?, level?",
    shingles = "w, h, seed, ramp?", grass = "w, d, seed, bare?", cobbles = "w, d, seed", window = "u, v, w, h, how?", door = "u, w, h, ramp?",
    leaves = "x, y, z, rx, ry, rz, count, seed, ramp?",
} do Q[name] = checked(name, takes, Q[name]) end

return K.strict(Q, "gg.diorama")
