-- `gg.toys`: the toy style's shapes and colors, for `.model` files. Few fat parts with cut edges, each in one ramp, dark
-- at its foot and light at its head. The gg-art skill's `styles/toys.md` says when to use each.
--
--     local K = gg.toys
--     return { K.ramp(K.soft({0, 0, 0.5}, {1, 1, 1}, 0.1), "gold") }
--
-- `named` lists the colors of the look's palette. Each is a ramp too, in place of the kit's own of its name.
local named = ...
local K = {}

local function listed(all)
    local names = {}
    for known in pairs(all) do
        if string.sub(known, 1, 2) ~= "__" then table.insert(names, known) end
    end
    table.sort(names)
    return table.concat(names, ", ")
end
K.names = listed
-- `all[name]`, or an error that lists the names there are. `what` is what it is, as "ramp".
function K.named(all, name, what)
    return rawget(all, name) or error(`no {what} "{tostring(name)}": there is {listed(all)}`)
end
-- `kit`, called `called`, whose missing names are told.
function K.strict(kit, called)
    return setmetatable(kit, { __index = function(_, name) error(`{called} has no \`{name}\`: it has {listed(kit)}`) end })
end
-- What the things `class` makes read their methods from: a missing name is told. `made` is what one is called. A game's
-- module may keep `bones` and `clips` on one for its `model`, so those are nil until it does.
function K.methods(class, made)
    return function(_, name)
        if name == "bones" or name == "clips" then return nil end
        return class[name] or error(`{made} has no \`{name}\`: it has {listed(class)}`)
    end
end
-- `given`, a table of settings or none, or an error if one isn't in `names`, as "hem, flare". `what` takes them.
function K.settings(given, names, what)
    for name in given or {} do
        if not string.find(`, {names}, `, `, {name}, `, 1, true) then error(`{what} has no "{name}": it takes {names}`) end
    end
    return given or {}
end
local HOLDS = { shape = "userdata", at = "table", color = "string" }
-- `make`, called `called`, which takes what `takes` lists, as "at, size, cut?". What's left out or of another kind is told
-- with the whole list. A method's `self` isn't listed.
function K.takes(called, takes, make, method)
    local all = {}
    for name, spare in string.gmatch(takes, "([%w_]+)(%??)") do table.insert(all, { name, spare == "" }) end
    local how = `{called}({takes})`
    return function(...)
        for i, about in all do
            local value = select(if method then i + 1 else i, ...)
            local holds = HOLDS[about[1]]
            if value == nil and about[2] then error(`{about[1]} is missing: it's {how}`) end
            if value ~= nil and holds and type(value) ~= holds then
                error(`{about[1]} must be a {if holds == "userdata" then "shape" elseif holds == "table" then "list" else "name"}, not a {type(value)}: it's {how}`)
            end
        end
        return make(...)
    end
end

-- Every part takes one ramp, dark at its foot and light at its head. A few flat marks take `K.flat`. A game's own colors
-- come from its look's palette, or from `K.color`.
K.ramps = {
    skin = { "#f3c997", "#fde3c6" },
    green = { "#1a8368", "#5fc98a" },
    pine = { "#328260", "#399e73" },
    gold = { "#ff932d", "#ffd465" },
    orange = { "#ff7244", "#ff9d44" },
    red = { "#d0534f", "#fe6d40" },
    crimson = { "#d0313d", "#fe6c40" },
    blue = { "#5755bc", "#6793d8" },
    ice = { "#6995da", "#cee6fe" },
    violet = { "#5c39b8", "#a677e7" },
    pink = { "#a777e7", "#f178f0" },
    ink = { "#343438", "#474751" },
    stone = { "#565c74", "#858aa0" },
    slate = { "#3b3d49", "#545767" },
    steel = { "#767c94", "#c4cdf5" },
    white = { "#bcbcd4", "#fdfdfe" },
    copper = { "#b16142", "#ef966b" },
    bark = { "#835442", "#af6041" },
    sand = { "#c8825a", "#f1be98" },
    -- Skin, hair, cloth, leather and metal, for people.
    fair = { "#f0aa84", "#fbd2b2" },
    rosy = { "#ea9878", "#f7c3a6" },
    tan = { "#cc8a5e", "#e6b088" },
    brown = { "#965c3c", "#bb8058" },
    dark = { "#633c2c", "#8b5a42" },
    blond = { "#d3a26c", "#edcb98" },
    straw = { "#d29338", "#f4d077" },
    ginger = { "#a94220", "#e07c3a" },
    chestnut = { "#5c3324", "#8f5a3a" },
    raven = { "#2d2b38", "#4d4a5e" },
    grey = { "#8b91a2", "#c5cbd8" },
    silver = { "#bfc1d2", "#f5f5fa" },
    moss = { "#4a6a3c", "#8aa955" },
    leaf = { "#2f7d4f", "#6fbf62" },
    sky = { "#3c78ad", "#84c3e4" },
    navy = { "#2b3459", "#4d5f92" },
    cream = { "#d3bb98", "#f8ecd4" },
    rust = { "#8a4a37", "#c07650" },
    plum = { "#653062", "#aa5c90" },
    mustard = { "#bd761f", "#efbf52" },
    scarlet = { "#7d1d3e", "#f05a55" },
    hide = { "#6a3d2a", "#9d6644" },
    fur = { "#8a6a50", "#c9a882" },
    horn = { "#c9ad84", "#fbf0d6" },
    belt = { "#844432", "#ac6a4f" },
    cocoa = { "#4a3029", "#735043" },
    iron = { "#596064", "#99a5aa" },
    polish = { "#869196", "#c2ced4" },
    coal = { "#3a3f45", "#5a6169" },
    brass = { "#c98a2c", "#ffdc7a" },
    -- Hide, horn and hot colors, for beasts.
    marmalade = { "#c8622a", "#f7ab55" },
    bristle = { "#4a2c2c", "#8a5a48" },
    soot = { "#2b2436", "#4d3f5e" },
    tusk = { "#cdb58c", "#fff6e0" },
    ember = { "#a3223c", "#f2683f" },
    belly = { "#e39a45", "#ffdf94" },
    web = { "#5a1f4c", "#b2446a" },
    night = { "#2f2350", "#66509c" },
    venom = { "#9c2348", "#ff6a58" },
    goblin = { "#3f7f3c", "#a3cf58" },
    bone = { "#b7a588", "#f6eeda" },
    jelly = { "#2a78c4", "#8ff0ee" },
}
K.flat = {
    green = "#61cb8b", pine = "#328260", steel = "#a0a8c9", stone = "#868ba1", ink = "#38383d", gold = "#ffc044",
    white = "#ffffff", red = "#cf534f",
}
local function flat(name) return if string.sub(name, 1, 1) == "#" then name else K.named(K.flat, name, "flat color") end
-- `K.flat.green` is a color, and `K.flat(shape, "green")` the shape in it, or in a "#rrggbb".
setmetatable(K.flat, {
    __call = function(_, shape, name) return shape:paint(flat(name)) end,
    __index = function(_, name) return K.named(K.flat, name, "flat color") end,
})

-- What a color's dark foot and its light head are mixed toward, and how far: the middle of what the kit's own are.
local FOOT, HEAD = { "#000021", 0.36 }, { "#ffffdb", 0.065 }

-- Adds ramp `name`, or replaces the kit's, from `foot` to `head`. From one color, both are mixed. A flat mark of that name
-- is the color between. A color is a "#rrggbb" or a name in the look's palette.
function K.color(name, foot, head)
    local color = if head then gg.mix(foot, head) else gg.mix(foot, foot, 0)
    K.ramps[name] = if head then { gg.mix(foot, foot, 0), gg.mix(head, head, 0) } else { gg.mix(color, FOOT[1], FOOT[2]), gg.mix(color, HEAD[1], HEAD[2]) }
    K.flat[name] = color
end

-- The look's, by name: each one's foot, the color and its head. A palette's `NAME_shade` and `NAME_light` are the ends of
-- `NAME`, as they are in flat art, and what it leaves out is mixed.
K.look = {}
do
    local has = {}
    for _, name in named or {} do has[name] = true end
    for name in has do
        local base = string.match(name, "^(.+)_shade$") or string.match(name, "^(.+)_light$")
        local shade, light = `{base or name}_shade`, `{base or name}_light`
        if base and (has[base] or has[shade] and has[light]) then name = base else shade, light = `{name}_shade`, `{name}_light` end
        local color = if has[name] then name else gg.mix(shade, light)
        K.color(name, color)
        local mixed = K.ramps[name]
        K.ramps[name] = { if has[shade] then gg.mix(shade, shade, 0) else mixed[1], if has[light] then gg.mix(light, light, 0) else mixed[2] }
        K.look[name] = { K.ramps[name][1], K.flat[name], K.ramps[name][2] }
    end
end

-- The light end of ramp `color`, or its dark one, for what's painted plain or glows. A "#rrggbb" is itself.
function K.hue(color, dark)
    if string.sub(color, 1, 1) == "#" then return color end
    return K.named(K.ramps, color, "ramp")[if dark then 1 else 2]
end

-- `shape` in a ramp, dark at `low` and light at `high`: its own foot and head unless given. A `low` over `high`
-- turns it over, for legs, which are dark where they meet the body.
function K.ramp(shape, name, low, high)
    local r = K.named(K.ramps, name, "ramp")
    local foot, head = shape:bounds()
    low, high = low or foot[3], high or head[3]
    return shape:ramp(r[1], r[2], { low, high })
end

-- An outline of a `wide` by `tall` rectangle round `(x, z)`, its corners cut by `cut`, in `steps` facets: 1 is
-- a chamfer and 2 a rounded corner. `cut` may be four: top right, bottom right, bottom left, top left.
function K.outline(x, z, wide, tall, cut, steps)
    local cuts = type(cut) == "table" and cut or { cut, cut, cut, cut }
    local points = {}
    for corner, at in { { 1, 1 }, { 1, -1 }, { -1, -1 }, { -1, 1 } } do
        local r = cuts[corner]
        local cx, cz = x + at[1] * (wide / 2 - r), z + at[2] * (tall / 2 - r)
        for i = 0, steps or 1 do
            if r == 0 and i > 0 then
                break
            end
            local turn = math.rad(90 - 90 * (corner - 1) - 90 * i / (steps or 1))
            table.insert(points, { cx + r * math.cos(turn), cz + r * math.sin(turn) })
        end
    end
    return points
end

-- A plain box, its edges sharp: walls, tiles, posts and planks.
function K.box(at, size)
    return gg.box(at, size, 0)
end

-- A box whose twelve edges are cut flat by `cut`, in `steps` facets: hard goods, stone and metal.
function K.block(at, size, cut, steps)
    return gg.box(at, size, cut, { facets = steps or 1 })
end

-- A box with rounded edges: bodies, heads, bricks and toys. `radius` is a sixth of its least side for a body, a
-- quarter for a knob and a tenth for a brick.
function K.soft(at, size, radius)
    return gg.box(at, size, radius or math.min(size[1], size[2], size[3]) / 6, { facets = 2 })
end

-- A plate on a front: `wide` by `tall` round `(x, z)`, its back at `y`, standing out by `out`, its front edge cut.
function K.plate(x, y, z, wide, tall, out, corner, cut)
    local face = gg.slab({ 0, y - out / 2, 0 }, K.outline(x, z, wide, tall, corner, 2), out)
    return face:meet(K.block({ x, y, z }, { wide, out * 2, tall }, cut or out * 0.8))
end

-- A flat mark on a front that faces -y at `y`: eyes, a mouth, dark windows. `points` are its {x, z}.
function K.mark(y, points, name)
    return gg.slab({ 0, y, 0 }, points, 0.02):paint(flat(name or "ink"))
end

-- A cone or a post of `sides` flat faces standing on `at`: `foot` and `head` are its corners' distances from its
-- middle. Crowns, trunks, posts and pebbles. `turn` is in degrees.
function K.facets(sides, at, foot, head, tall, turn)
    local tip = { at[1], at[2], at[3] + tall }
    return gg.cylinder(at, tip, foot, head, 0, { sides = sides, turn = (turn or 0) + 180 / sides })
end

-- A flat ring or disc of `sides` lying square to an axis: wheels, coins, hubs, cuffs. A corner points along `z`.
function K.disc(sides, at, radius, thick, axis, turn)
    if axis and not table.find({ "x", "y", "z" }, axis) then error(`a disc's axis is "x", "y" or "z", not {tostring(axis)}`) end
    local a, b, along = { table.unpack(at) }, { table.unpack(at) }, ({ x = 1, y = 2, z = 3 })[axis or "y"]
    a[along] -= thick / 2
    b[along] += thick / 2
    return gg.cylinder(a, b, radius, nil, 0, { sides = sides, turn = turn })
end

-- Two tiers of a fir, eight-sided, on a square trunk. `trunk` is how high the crown starts.
function K.fir(x, y, trunk, size, turn, ramps)
    ramps = ramps or { "green", "copper" }
    local s = size or 1
    local wood = K.facets(4, { x, y, 0 }, 0.075 * s, 0.05 * s, trunk + 0.01, turn)
    -- A tier is a short upright lip and then a cone. Each has a whole ramp, so its foot is dark on the next's head.
    local function tier(z, wide, tip, tall, lip, turned)
        local side = { { 0, 0 }, { wide * s, 0 }, { wide * s, lip * s }, { tip * s, tall * s }, { 0, tall * s } }
        return K.ramp(gg.lathe({ x, y, z }, side, { sides = 8, turn = (turned or 0) + 22.5 }), ramps[1])
    end
    return gg.apart({
        K.ramp(wood, ramps[2], 0, trunk),
        tier(trunk, 0.167, 0.09, 0.15, 0.034, turn),
        tier(trunk + 0.134 * s, 0.138, 0.02, 0.275, 0.034, (turn or 0) + 14),
    })
end

for name, takes in {
    ramp = "shape, color, low?, high?", color = "name, foot, head?", hue = "color, dark?", box = "at, size", block = "at, size, cut, steps?", soft = "at, size, radius?",
    outline = "x, z, wide, tall, cut, steps?", plate = "x, y, z, wide, tall, out, corner, cut?", mark = "y, points, color?",
    facets = "sides, at, foot, head, tall, turn?", disc = "sides, at, radius, thick, axis?, turn?", fir = "x, y, trunk, size?, turn?, ramps?",
} do K[name] = K.takes(name, takes, K[name]) end

return K.strict(K, "gg.toys")
