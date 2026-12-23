-- What the colony's rooms and its yard are built from: planks, posts, logs, beds and fires, by the low-poly kit's ramps.
local K = gg.toys
local W = { K = K, ramp = K.ramp }
local ramp = K.ramp

-- A shape in a color that isn't one of the kit's, lit along its top.
function W.tone(shape, foot, head)
    local low, high = shape:bounds()
    return shape:ramp(foot, head, { low[3], high[3] })
end

-- A fire on three logs, `s` times the size of a hearth's, its middle on `x`, `y`.
function W.fire(x, y, z, s)
    local logs = gg.cylinder({ -0.26, 0, 0.06 }, { 0.26, 0, 0.06 }, 0.065, 0.065, 0, { sides = 6 })
    logs = logs + logs:turned("z", 60) + logs:turned("z", 120)
    local function tongue(x1, high, r, color, glow)
        return gg.tube({ { x1, 0, 0.1, r }, { x1 * 1.1, 0, high * 0.45, r * 0.85 }, { x1 * 0.7, 0, high, 0.012 } }):paint(color):surface{ glow = glow, glow_color = color }
    end
    local all = { ramp(logs, "bark"), tongue(0, 0.62, 0.17, "#ff7a2c", 1.5), tongue(0.17, 0.4, 0.1, "#ff7a2c", 1.5), tongue(-0.17, 0.44, 0.11, "#ff7a2c", 1.5) }
    table.insert(all, tongue(0.01, 0.4, 0.11, "#ffd45e", 2):moved({ 0, -0.1, 0 }))
    for i, shape in all do all[i] = shape:scaled(s or 1, { 0, 0, 0 }):moved({ x, y, z }) end
    return gg.apart(all)
end

-- A bed 1 m by 2, its head to the back and its middle at the origin, its mattress 0.36 up. `cover` is its blanket's ramp,
-- folded at the foot if `folded`, else drawn up.
function W.bed(cover, folded, wood)
    wood = wood or "copper"
    local parts = {
        ramp(K.block({ 0, 0, 0.2 }, { 0.94, 1.96, 0.2 }, 0.03), wood),
        ramp(K.block({ 0, 0.95, 0.42 }, { 1.0, 0.12, 0.84 }, 0.04), wood),
        ramp(K.block({ 0, -0.95, 0.26 }, { 1.0, 0.12, 0.52 }, 0.04), wood),
        ramp(K.soft({ 0, 0, 0.32 }, { 0.84, 1.78, 0.18 }, 0.05), "white", 0.1, 0.42),
        ramp(K.soft({ 0, 0.66, 0.45 }, { 0.66, 0.36, 0.16 }, 0.06), "white"),
    }
    for _, x in { -0.45, 0.45 } do
        table.insert(parts, ramp(K.block({ x, 0.95, 0.46 }, { 0.15, 0.16, 0.92 }, 0.03), "bark"))
        table.insert(parts, ramp(K.block({ x, -0.95, 0.3 }, { 0.15, 0.16, 0.6 }, 0.03), "bark"))
    end
    if folded then
        table.insert(parts, ramp(K.soft({ 0, -0.6, 0.45 }, { 0.92, 0.46, 0.16 }, 0.05), cover, 0.2, 0.55))
        table.insert(parts, ramp(K.soft({ 0, -0.6, 0.55 }, { 0.93, 0.4, 0.1 }, 0.04), cover, 0.4, 0.62))
    else
        table.insert(parts, ramp(K.soft({ 0, -0.26, 0.4 }, { 0.93, 1.2, 0.2 }, 0.06), cover, 0.12, 0.52))
        table.insert(parts, ramp(K.soft({ 0, 0.36, 0.47 }, { 0.94, 0.2, 0.12 }, 0.04), "white"))
        for _, y in { -0.62, -0.3, 0.02 } do table.insert(parts, ramp(gg.box({ 0, y, 0.41 }, { 0.945, 0.1, 0.195 }, 0.03), "gold", 0, 0.7)) end
    end
    return parts
end

-- A barrel, a crate `s` a side, a log lying along x or y.
function W.barrel(x, y)
    local hoop = function(z, a, b) return gg.lathe({ 0, 0, 0 }, { { 0.2, z }, { a, z }, { b, z + 0.1 }, { 0.2, z + 0.1 } }, { sides = 10 }) end
    return gg.apart({
        ramp(gg.lathe({ 0, 0, 0 }, { { 0, 0 }, { 0.27, 0 }, { 0.36, 0.3 }, { 0.36, 0.56 }, { 0.28, 0.88 }, { 0, 0.88 } }, { sides = 10 }), "copper"),
        ramp(hoop(0.14, 0.33, 0.365) + hoop(0.62, 0.372, 0.345), "stone"), ramp(gg.cylinder({ 0, 0, 0.86 }, { 0, 0, 0.9 }, 0.23, 0.23, 0, { sides = 10 }), "sand"),
    }):moved({ x, y, 0 })
end
function W.crate(x, y, z, s)
    local slats, posts = {}, {}
    for _, high in { 0.14, 0.4, 0.66 } do table.insert(slats, ramp(K.block({ 0, 0, high }, { 0.74, 0.74, 0.23 }, 0.02), "copper")) end
    for _, at in { { -1, -1 }, { 1, -1 }, { -1, 1 }, { 1, 1 } } do table.insert(posts, ramp(K.block({ 0.35 * at[1], 0.35 * at[2], 0.4 }, { 0.13, 0.13, 0.82 }, 0.02), "bark")) end
    table.insert(posts, ramp(K.block({ 0, 0, 0.8 }, { 0.82, 0.82, 0.08 }, 0.02), "sand"))
    return gg.apart({ gg.apart(slats), gg.apart(posts) }):scaled(s or 1, { 0, 0, 0 }):moved({ x, y, z or 0 })
end
function W.log(x, y, z, long, r, axis)
    local a, b = { x, y - long / 2, z }, { x, y + long / 2, z }
    if axis == "x" then a, b = { x - long / 2, y, z }, { x + long / 2, y, z } end
    local bark = gg.cylinder(a, b, r, r, 0, { sides = 8 })
    local cut = 0.02
    local c, d = table.clone(a), table.clone(b)
    local k = if axis == "x" then 1 else 2
    c[k] -= cut d[k] += cut
    return gg.apart({ ramp(bark, "bark"), ramp(gg.cylinder(c, d, r * 0.78, r * 0.78, 0, { sides = 8 }), "sand") })
end
-- Lumps of rock, their ore in `name`'s ramp, heaped `wide` by `deep`.
function W.rocks(x, y, z, wide, deep, name)
    local all = {}
    for i, at in { { -0.3, 0.2, 0.2 }, { 0.25, 0.25, 0.22 }, { 0, -0.05, 0.27 }, { -0.33, -0.28, 0.18 }, { 0.32, -0.25, 0.2 }, { 0, 0.32, 0.17 } } do
        local lump = gg.box({ 0, 0, 0 }, { at[3] * 1.7, at[3] * 1.5, at[3] * 1.5 }, at[3] * 0.4, { facets = 1 }):turned("z", 31 * i):turned("x", 17 * i)
        table.insert(all, ramp(lump:moved({ x + at[1] * wide, y + at[2] * deep, z + at[3] * 0.5 }), if i % 2 == 1 then name else "steel"))
    end
    return gg.apart(all)
end

return W
