-- The maze's arena pieces, in `wall_high`'s manner, at the sizes of the scene's box colliders. Each
-- stands on z = 0, `w` across x, `d` across y and `h` tall, so a child of its collider's entity draws
-- it. Nothing rises over `h`: the navmesh's lines lie on the tops.
local K = gg.toys
local M = {}

-- A wall along its longer side: a stone footing, a body in ramp `color`, posts every 2 m or less and
-- a steel cap with a sunk dark top.
function M.wall(w, d, h, color)
    local across = d > w
    local long, thick = math.max(w, d), math.min(w, d)
    local function box(at, l, t, tall)
        return K.box(across and { 0, at[1], at[2] } or { at[1], 0, at[2] }, across and { t, l, tall } or { l, t, tall })
    end
    local footing = K.ramp(box({ 0, 0.09 }, long, thick, 0.18), "stone")
    local body = K.ramp(box({ 0, h / 2 }, long, thick * 0.8, h - 0.28), color)
    local bays = math.max(math.ceil(long / 2.2), 1)
    local posts = {}
    for i = 0, bays do
        local x = -long / 2 + 0.14 + (long - 0.28) * i / bays
        table.insert(posts, box({ x, h / 2 }, 0.28, thick * 0.94, h - 0.2))
    end
    local cap = box({ 0, h - 0.08 }, long, thick, 0.16) - box({ 0, h }, long - 0.14, thick * 0.55, 0.05)
    local lid = box({ 0, h - 0.035 }, long - 0.14, thick * 0.55, 0.02):paint(K.flat.stone)
    return {
        step = 0.02,
        parts = { footing, body, K.ramp(gg.join(posts, 0), "stone"), K.ramp(cap, "steel", h - 0.3, h), lid },
    }
end

-- A block to stand on, its top flat and quiet: a stone footing, a body in ramp `color` and a steel rim.
function M.stand(w, d, h, color)
    local parts = {}
    local foot = math.min(h * 0.25, 0.16)
    local rim = math.min(h * 0.3, 0.14)
    table.insert(parts, K.ramp(K.box({ 0, 0, foot / 2 }, { w, d, foot }), "stone"))
    if h - foot - rim > 0.02 then
        table.insert(parts, K.ramp(K.box({ 0, 0, (h - rim + foot) / 2 }, { w - 0.14, d - 0.14, h - rim - foot }), color))
        local posts = {}
        for _, p in { { 1, 1 }, { 1, -1 }, { -1, 1 }, { -1, -1 } } do
            table.insert(posts, K.box({ p[1] * (w / 2 - 0.11), p[2] * (d / 2 - 0.11), h / 2 }, { 0.2, 0.2, h - 0.04 }))
        end
        table.insert(parts, K.ramp(gg.join(posts, 0), "stone"))
    end
    local top = K.box({ 0, 0, h - rim / 2 }, { w, d, rim }) - K.box({ 0, 0, h }, { w - 0.28, d - 0.28, 0.04 })
    table.insert(parts, K.ramp(top, "steel", h - rim - 0.2, h))
    table.insert(parts, K.box({ 0, 0, h - 0.02 }, { w - 0.28, d - 0.28, 0.016 }):paint("#8990ab"))
    return { step = 0.02, parts = parts }
end

-- A crate: wooden planks in a steel frame, with a brace on each side.
function M.crate(w, d, h)
    local e = math.min(w, d, h) * 0.14
    local body = K.ramp(K.box({ 0, 0, h / 2 }, { w - e * 0.6, d - e * 0.6, h - e * 0.3 }), "copper")
    local frame = K.box({ 0, 0, h / 2 }, { w, d, h })
        - K.box({ 0, 0, h / 2 }, { w - 2 * e, d + 1, h - 2 * e })
        - K.box({ 0, 0, h / 2 }, { w + 1, d - 2 * e, h - 2 * e })
        - K.box({ 0, 0, h / 2 }, { w - 2 * e, d - 2 * e, h + 1 })
    local braces = {}
    local run, rise = w - 2 * e, h - 2 * e
    for _, side in { -1, 1 } do
        local slab = gg.slab({ 0, side * (d / 2 - e * 0.25), h / 2 }, {
            { -run / 2, -rise / 2 }, { -run / 2 + e, -rise / 2 }, { run / 2, rise / 2 }, { run / 2 - e, rise / 2 },
        }, e * 0.5)
        table.insert(braces, slab)
    end
    local lid = K.box({ 0, 0, h - e * 0.25 }, { w - 2 * e, d - 2 * e, e * 0.2 }):paint("#b9734f")
    return { step = 0.02, parts = { body, K.ramp(frame, "sand"), K.ramp(gg.join(braces, 0), "sand"), lid } }
end

-- The ramp: a slab tilted by its entity, with a paler way up it, crossed by treads.
function M.ramp(w, d, h)
    local side = K.ramp(K.box({ 0, 0, h / 2 }, { w, d, h }) - K.box({ 0, 0, h }, { w - 0.3, d, 0.04 }), "steel", -0.1, h)
    local parts = { side, K.box({ 0, 0, h - 0.02 }, { w - 0.3, d, 0.016 }):paint("#8990ab") }
    local treads = {}
    for i = 1, 6 do
        table.insert(treads, K.box({ 0, -d / 2 + d * (i - 0.5) / 6, h - 0.01 }, { w - 0.6, 0.12, 0.018 }))
    end
    table.insert(parts, gg.join(treads, 0):paint("#666d87"))
    return { step = 0.02, parts = parts }
end

-- The floor, `nx` by `ny` slabs of `tile` metres with dark joints, its top at z = 0.
function M.floor(nx, ny, tile)
    local joint = K.box({ 0, 0, -0.1 }, { nx * tile, ny * tile, 0.16 }):paint("#555b74")
    local shades = { "#747b96", "#747b96", "#7a819c", "#747b96", "#6f7691" }
    local slabs = {}
    for i = 0, nx - 1 do
        for j = 0, ny - 1 do
            local shade = shades[(i * 3 + j * 5 + (i * j) % 3) % #shades + 1]
            local at = { -nx * tile / 2 + tile * (i + 0.5), -ny * tile / 2 + tile * (j + 0.5), -0.03 }
            table.insert(slabs, K.box(at, { tile - 0.06, tile - 0.06, 0.06 }):paint(shade))
        end
    end
    table.insert(slabs, 1, joint)
    return { step = 0.03, parts = slabs }
end

-- The meadow round the maze: grass with a hole for the floor, and firs, rocks and tufts in clumps on
-- the far side and the ends, none tall on the near side, which the camera looks over.
function M.meadow()
    local grass = K.box({ 0, 3, -0.15 }, { 64, 40, 0.3 }) - K.box({ 0, 0, 0 }, { 16, 12, 2 })
    local parts = { grass:paint("#7dbb58") }
    local function clump(x, y, s, turn)
        table.insert(parts, K.fir(x, y, 0.35 * s, 3.6 * s, turn))
        table.insert(parts, K.fir(x + 0.9, y - 0.35, 0.22 * s, 2.5 * s, turn + 31))
    end
    for i, at in {
        { -10.2, 3.6, 0.8 }, { -10.6, -1.5, 1 }, { -9.6, 7.4, 1.1 }, { -5, 8.3, 0.8 }, { -3.2, 9.2, 1.05 },
        { 4.4, 8.1, 0.9 }, { 9.4, 7.2, 1.1 }, { 10.4, 2.2, 0.85 }, { 10, -3.4, 1 }, { -13.4, 5.5, 1.1 },
        { 13.2, 5, 1 }, { 13.6, -0.8, 0.9 }, { -13.8, 0.8, 0.9 }, { -15, 10, 1.1 }, { 14.6, 10, 1.1 },
        { 0.6, 10.6, 0.8 }, { -9, 12.5, 1 }, { 9, 12.6, 1 },
    } do
        clump(at[1], at[2], at[3], i * 47)
    end
    for i, at in {
        { -8.9, -5.2, 0.5 }, { -9.3, -4.6, 0.28 }, { 9.0, 5.6, 0.45 }, { 8.8, -6.6, 0.55 }, { 9.5, -6.3, 0.3 },
        { -6.8, 7.0, 0.4 }, { 1.8, 7.4, 0.55 }, { 2.5, 7.2, 0.3 }, { -11.6, -5, 0.6 },
    } do
        table.insert(parts, K.ramp(K.facets(8, { at[1], at[2], 0 }, at[3], at[3] * 0.55, at[3] * 0.8, i * 29), "steel"))
    end
    local tuft = {}
    for i, at in {
        { -7, -7 }, { -3.5, -6.8 }, { 2.6, -7.1 }, { 6.2, -6.9 }, { -9.4, -2.4 }, { 9.1, 0.4 }, { -5.8, 7.6 },
        { 6.8, 7.3 }, { -11.8, 2 }, { 11.7, -1.8 }, { -1, 7.8 }, { 11, -5.4 }, { -10.4, -7 },
    } do
        for j, o in { { -0.14, 0, 0.26 }, { 0.02, 0.08, 0.36 }, { 0.17, -0.04, 0.22 } } do
            table.insert(tuft, K.facets(4, { at[1] + o[1], at[2] + o[2], 0 }, 0.09, 0, o[3], i * 33 + j * 20))
        end
    end
    table.insert(parts, gg.join(tuft, 0):paint("#92cc69"))
    return { step = 0.05, parts = parts }
end

return M
