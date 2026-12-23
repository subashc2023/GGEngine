-- Ground, plants and stones for a toy scene in 3D, by `lowpoly.md` and `world.md`: calm grass, firs, bushes, a fence,
-- hills and clouds. All flat faces, so a whole view of them costs a game little. Each gives painted shapes.
local K = gg.toys
local ramp = K.ramp
local L = { K = K }
K.ramps.grass = { "#69a84a", "#92cc69" }
K.ramps.wood = { "#8a5238", "#c07c50" }
K.ramps.far = { "#6fae6c", "#8fc98a" }
K.ramps.plaster = { "#d9bf97", "#fbf1da" }
L.lawn, L.dirt = "#7dbb58", "#c8996a"

-- A disc of the ground, `thick` deep, its top at `z`.
function L.disc(x, y, radius, z, color, sides, thick)
    return gg.cylinder({ x, y, z - (thick or 0.4) }, { x, y, z }, radius, radius, 0, { sides = sides or 24 }):paint(color)
end

-- A worn path through `{x, y, radius}`s: a low disc at each, near enough to join, on ground `z` high.
function L.path(points, z, color)
    local all = {}
    for i, p in points do
        table.insert(all, L.disc(p[1], p[2], p[3], z + 0.012 + 0.0015 * (i % 3), color or L.dirt, 9 + i % 3, 0.1))
    end
    return all
end

-- A tuft of four fat blades.
function L.tuft(x, y, size, turn, z)
    local all = {}
    for i, t in { { -0.09, 0, -24, 0.22 }, { 0, 0.03, -4, 0.31 }, { 0.09, 0, 20, 0.25 }, { 0.02, -0.06, 8, 0.19 } } do
        table.insert(all, gg.cylinder({ 0, 0, -0.03 }, { 0, 0, t[4] }, 0.06, 0, 0, { sides = 4 }):turned("y", t[3]):moved({ t[1], t[2], 0 }))
    end
    local whole = all[1] + all[2] + all[3] + all[4]
    return ramp(whole, "grass", -0.05, 0.3):turned("z", turn or 0):scaled(size or 1, { 0, 0, 0 }):moved({ x, y, z or 0 })
end

-- Three flowers on stalks, `color` on a gold eye.
function L.flowers(x, y, color, turn, z)
    local all
    for _, t in { { 0, 0, 0.26 }, { 0.17, 0.07, 0.2 }, { 0.05, -0.16, 0.17 } } do
        local one = gg.box({ t[1], t[2], t[3] / 2 }, { 0.03, 0.03, t[3] }, 0):paint("#69a84a")
            + gg.cylinder({ t[1], t[2], t[3] - 0.02 }, { t[1], t[2] - 0.02, t[3] + 0.03 }, 0.085, 0.07, 0, { sides = 6 }):paint(color)
            + gg.cylinder({ t[1], t[2], t[3] }, { t[1], t[2] - 0.02, t[3] + 0.055 }, 0.036, 0.03, 0, { sides = 6 }):paint("#ffc044")
        all = if all then all + one else one
    end
    return all:turned("z", turn or 0):moved({ x, y, z or 0 })
end

-- A fat clump of leaves, eight-sided and lit as round, `wide` and `tall`, its foot at `at`.
function L.clump(at, wide, tall, color, turn)
    local side = {}
    for i, p in { { 0, 0 }, { 0.62, 0 }, { 0.92, 0.2 }, { 1, 0.45 }, { 0.86, 0.72 }, { 0.5, 0.94 }, { 0, 1 } } do side[i] = { p[1] * wide / 2, p[2] * tall } end
    return ramp(gg.lathe(at, side, { sides = 9, turn = turn or 0, shading = "smooth" }), color or "green")
end

function L.bush(x, y, size, turn, color)
    local set = function(shape) return shape:turned("z", turn or 0):scaled(size or 1, { 0, 0, 0 }):moved({ x, y, -0.04 }) end
    return gg.apart({ set(L.clump({ 0, 0, 0 }, 1, 0.75, color, 10)), set(L.clump({ 0.5, 0.08, 0 }, 0.72, 0.52, color, 30)), set(L.clump({ -0.44, -0.05, 0 }, 0.62, 0.42, color, 0)) })
end

-- A fir of three tiers, 2.6 m at size 1.
function L.fir(x, y, size, turn, color)
    local set = function(shape) return shape:turned("z", turn or 0):scaled(size or 1, { 0, 0, 0 }):moved({ x, y, 0 }) end
    local tier = function(z, wide, tall, turned)
        return ramp(gg.lathe({ 0, 0, z }, { { 0, 0 }, { wide, 0 }, { wide, 0.09 }, { wide * 0.28, tall }, { 0, tall } }, { sides = 8, turn = turned }), color or "green")
    end
    return gg.apart({ set(ramp(K.facets(6, { 0, 0, -0.05 }, 0.16, 0.12, 0.6), "bark")), set(tier(0.45, 0.85, 0.95, 0)), set(tier(1.05, 0.68, 0.85, 16)), set(tier(1.62, 0.48, 0.95, 4)) })
end

function L.rock(x, y, size, turn, color)
    local set = function(shape) return shape:turned("z", turn or 0):scaled(size or 1, { 0, 0, 0 }):moved({ x, y, -0.05 }) end
    return set(ramp(gg.box({ 0, 0, 0.24 }, { 0.8, 0.6, 0.52 }, 0.15, { facets = 1 }):turned("y", 5), color or "stone") + ramp(gg.box({ 0.44, -0.14, 0.13 }, { 0.42, 0.36, 0.3 }, 0.09, { facets = 1 }):turned("z", 20), color or "stone"))
end

-- A fence of `count` bays from `a` to `b`, two rails on fat posts, each a little out of true.
function L.fence(a, b, count)
    local dx, dy = (b[1] - a[1]) / count, (b[2] - a[2]) / count
    local turn, long = math.deg(math.atan2(dy, dx)), math.sqrt(dx * dx + dy * dy)
    local all
    for i = 0, count do
        local x, y = a[1] + dx * i, a[2] + dy * i
        local post = ramp(K.block({ x, y, 0.4 }, { 0.15, 0.15, 0.92 }, 0.03):turned("y", (i % 3 - 1) * 2, { x, y, 0 }), "wood")
        all = if all then all + post else post
        if i < count then
            for j, z in { 0.36, 0.66 } do
                local rail = ramp(gg.box({ 0, 0, 0 }, { long, 0.07, 0.13 }, 0), "wood"):turned("y", ((i + j) % 3 - 1) * 2):turned("z", turn)
                all = all + rail:moved({ x + dx / 2, y + dy / 2, z })
            end
        end
    end
    return all
end

-- A hill far off, `wide` and `tall`.
function L.hill(x, y, wide, tall, color)
    return ramp(gg.lathe({ x, y, -0.5 }, { { 0, 0 }, { wide / 2, 0 }, { wide * 0.4, tall * 0.5 }, { wide * 0.22, tall * 0.88 }, { 0, tall } }, { sides = 14, shading = "smooth", turn = x * 7 }), color or "far")
end

function L.cloud(x, y, z, size)
    local puff = function(dx, wide, tall) return gg.box({ x + dx * size, y, z + tall * size / 2 }, { wide * size, size * 0.8, tall * size }, size * 0.18, { facets = 2 }) end
    return (puff(0, 1.5, 0.95) + puff(-1, 1.3, 0.6) + puff(1.05, 1.5, 0.66)):ramp("#dfe9f8", "#ffffff"):surface{ rough = 1 }
end

return L
