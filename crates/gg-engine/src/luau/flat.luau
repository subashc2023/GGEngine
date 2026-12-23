-- `gg.flat`: flat 2D art, as a clean vector pack's. Shapes in plain colors, laid one before another and
-- shaded by rule, for a look seen straight on that has no studio and no ink, and is `lit: false`.
--
--     local flat = gg.flat                         -- a tile of 70 pixels, bands 2 wide
--     local flat = gg.flat{ tile = 64, band = 3 }  -- a game's own, which a module of its own keeps
--
-- - Places and sizes are pixels. A tile is a metre: x goes from its middle, z up from its foot.
-- - A shape goes right through from front to back, so `+`, `-` and `:meet` work on it as on a drawing.
-- - `flat.art()` is a drawing. Its methods lay shapes on it, each over the last, and give it back. A
--   file returns it, or lists it in `gg.several`.
-- - `flat.parts` has crates, posts, keyholes, earth and turf, in the colors of the look `flat`.
-- - A color is a name in the look's palette, or `"#rrggbb"`. Its light is the look's own `NAME_light` and
--   its shade `NAME_shade`. Without those, they're mixed from it.
--
-- `fail` stops with an error at the artist's own line, and `known` says whether the look has a color.
local fail, known = ...

-- What each kind of argument is called, and what holds it.
local KINDS = {
    number = { "a number", "number" },
    size = { "a number over 0", "number" },
    shape = { "a shape", "userdata" },
    color = { "a color's name, or \"#rrggbb\"", "string" },
    name = { "a name", "string" },
    points = { "a list of places, each `{x, z}`", "table" },
    line = { "a function of x that gives a height", "function" },
    art = { "an art, as `flat.art()` gives", "table" },
    list = { "a list", "table" },
    draw = { "a function that's given an art and its ground, and draws it", "function" },
    round = { "true or false", "boolean" },
}

-- `make`, its arguments checked, so that a mistake is told by its name. `takes` lists them, each as
-- `NAME` for a number, or `NAME:KIND`, with `?` last if it may be left out. A method's `self` isn't listed.
local function checked(called: string, takes, make, method: boolean?)
    local all = {}
    for at, about in takes do
        local name, kind, spare = string.match(about, "^(%w+):?(%w*)(%??)$")
        local words, holds = unpack(KINDS[if kind == "" then "number" else kind])
        all[at] = { name = name, words = words, holds = holds, size = kind == "size", spare = spare ~= "" }
    end
    local function check(...)
        for at, about in all do
            local value = select(at, ...)
            local fits = type(value) == about.holds and (not about.size or value > 0)
            if not fits and not (value == nil and about.spare) then
                local given = if type(value) == "number" then tostring(value) else type(value)
                fail(`{called}'s {about.name} is {about.words}, not {given}`)
            end
        end
        if select("#", ...) > #all then
            local names = {}
            for _, about in all do table.insert(names, about.name) end
            fail(`{called} takes {if #all == 0 then "nothing" else table.concat(names, ", ")}, and no more`)
        end
    end
    if method then
        return function(self, ...)
            if type(self) ~= "table" then fail(`{called} is an art's: write art:{called}(...)`) end
            check(...)
            return make(self, ...)
        end
    end
    return function(...)
        check(...)
        return make(...)
    end
end

-- A table of `all`, whose missing names are told. `called` is what it is.
local function strict(all, called: string)
    return function(_, name)
        local found = all[name]
        if found == nil then
            local names = {}
            for name in all do table.insert(names, name) end
            table.sort(names)
            fail(`{called} has no \`{name}\`: it has {table.concat(names, ", ")}`)
        end
        return found
    end
end

-- A color's `light` or `shade`.
local function tone(color: string, which: string): string
    if string.sub(color, 1, 1) ~= "#" and known(`{color}_{which}`) then return `{color}_{which}` end
    return gg.mix(color, if which == "light" then "#ffffff" else "#000000", 0.2)
end

local function make(given)
    if given ~= nil and type(given) ~= "table" then fail("flat takes a table, as gg.flat{ tile = 64 }") end
    for name, value in given or {} do
        if name ~= "tile" and name ~= "band" then fail(`flat has no \`{name}\`: it takes tile, band`) end
        if type(value) ~= "number" or value <= 0 then fail(`flat's {name} is pixels over 0, not {value}`) end
    end
    local TILE = given and given.tile or 70 -- pixels
    -- Pixels, how wide a light band or a shade is.
    local BAND = given and given.band or math.max(1, math.round(TILE / 35))
    local ROUND = math.round(TILE / 7) -- pixels, the corners of ground
    local THICK = 2.8 / TILE -- metres, how far a layer's front is before the last one's: over 2 steps
    local DEEP = 100 * THICK -- metres, from a shape's front to its back
    local MIDDLE = -40 * THICK -- metres, a shape's middle: most of it is before the first layer
    local HALF = TILE / 2
    local WIDE = 1024 -- metres, across and up, a layer is: wider than any backdrop

    local flat = { tile = TILE, band = BAND }

    local function px(n: number): number
        return n / TILE
    end

    -- `shape`, `x` pixels right and `z` up.
    flat.moved = checked("moved", { "shape:shape", "x", "z" }, function(shape, x, z)
        return shape:moved({ px(x), 0, px(z) })
    end)

    -- A rectangle from its lower left corner, its corners `round`.
    flat.rect = checked("rect", { "x", "z", "wide:size", "tall:size", "round?" }, function(x, z, wide, tall, round)
        return gg.box({ px(x + wide / 2), MIDDLE, px(z + tall / 2) }, { px(wide), DEEP, px(tall) }, px(round or 0))
    end)

    -- A rectangle whose upper corners alone are `round`, and whose foot is square, for what stands.
    flat.arch = checked("arch", { "x", "z", "wide:size", "tall:size", "round" }, function(x, z, wide, tall, round)
        return flat.rect(x, z, wide, tall, round) + flat.rect(x, z, wide, tall - round)
    end)

    flat.disc = checked("disc", { "x", "z", "radius:size" }, function(x, z, radius)
        return gg.cylinder({ px(x), MIDDLE - DEEP / 2, px(z) }, { px(x), MIDDLE + DEEP / 2, px(z) }, px(radius), px(radius), 0)
    end)

    flat.oval = checked("oval", { "x", "z", "rx:size", "rz:size" }, function(x, z, rx, rz)
        return flat.disc(0, 0, rx):scaled({ 1, 1, rz / rx }, { 0, 0, 0 }):moved({ px(x), 0, px(z) })
    end)

    -- A bar from one point to another, `wide` across. Its ends are square, or round with `round`.
    flat.bar = checked("bar", { "x0", "z0", "x1", "z1", "wide:size", "round:round?" }, function(x0, z0, x1, z1, wide, round)
        local long = math.sqrt((x1 - x0) ^ 2 + (z1 - z0) ^ 2)
        if long == 0 then fail("bar goes from one place to another, not to the same: a disc is flat.disc") end
        local bar = flat.rect(-long / 2, -wide / 2, long, wide)
        if round then
            bar = bar + flat.disc(-long / 2, 0, wide / 2) + flat.disc(long / 2, 0, wide / 2)
        end
        local up = math.deg(math.atan2(z1 - z0, x1 - x0))
        return flat.moved(bar:turned("y", -up), (x0 + x1) / 2, (z0 + z1) / 2)
    end)

    -- An outline through points, each a corner `{x, z}`, a corner with a round of a radius,
    -- `{x, z, round = 4}`, or a place a curve goes smoothly through, `{x, z, curve = true}`. A round and a
    -- curve can't be neighbors.
    flat.outline = checked("outline", { "points:points" }, function(points)
        local out = {}
        local count = #points
        if count < 3 then fail(`outline takes 3 places or more, not {count}`) end
        local function at(i)
            return points[(i - 1) % count + 1]
        end
        for i, point in points do
            if type(point) ~= "table" or type(point[1]) ~= "number" or type(point[2]) ~= "number" then
                fail(`outline's place {i} is \{x, z}, with round = 4 or curve = true if it's not a corner`)
            end
        end
        for i, point in points do
            if point.round and (point.curve or at(i - 1).curve or at(i + 1).curve) then
                fail(`outline's place {i} is round beside a curve: put a plain corner between them`)
            end
        end
        local function put(x, z)
            table.insert(out, { px(x), px(z) })
        end
        for i = 1, count do
            local a, b, c, d = at(i - 1), at(i), at(i + 1), at(i + 2)
            if b.round then
                local ax, az, cx, cz = a[1] - b[1], a[2] - b[2], c[1] - b[1], c[2] - b[2]
                local al, cl = math.sqrt(ax * ax + az * az), math.sqrt(cx * cx + cz * cz)
                ax, az, cx, cz = ax / al, az / al, cx / cl, cz / cl
                local half = math.acos(math.clamp(ax * cx + az * cz, -1, 1)) / 2
                local back = math.min(b.round / math.tan(half), al / 2, cl / 2)
                local round = back * math.tan(half)
                -- The round's middle is on the line that halves the corner.
                local mx, mz = ax + cx, az + cz
                local ml = math.sqrt(mx * mx + mz * mz)
                local far = round / math.sin(half)
                mx, mz = b[1] + mx / ml * far, b[2] + mz / ml * far
                local from = math.atan2(b[2] + az * back - mz, b[1] + ax * back - mx)
                local to = math.atan2(b[2] + cz * back - mz, b[1] + cx * back - mx)
                local turn = (to - from + math.pi) % (2 * math.pi) - math.pi
                for step = 0, 8 do
                    local angle = from + turn * step / 8
                    put(mx + math.cos(angle) * round, mz + math.sin(angle) * round)
                end
            else
                put(b[1], b[2])
            end
            if b.curve or c.curve then
                -- A corner has no slope of its own, so the curve leaves it straight for the next place.
                local function slope(p, q, r)
                    if q.curve then
                        return (r[1] - p[1]) / 2, (r[2] - p[2]) / 2
                    end
                    return nil, nil
                end
                local bx, bz = slope(a, b, c)
                local cx, cz = slope(b, c, d)
                bx, bz = bx or (c[1] - b[1]) * 1.5 - cx / 2, bz or (c[2] - b[2]) * 1.5 - cz / 2
                cx, cz = cx or (c[1] - b[1]) * 1.5 - bx / 2, cz or (c[2] - b[2]) * 1.5 - bz / 2
                for step = 1, 11 do
                    local t = step / 12
                    local t2, t3 = t * t, t * t * t
                    local p, q, r, s = 2 * t3 - 3 * t2 + 1, t3 - 2 * t2 + t, 3 * t2 - 2 * t3, t3 - t2
                    put(p * b[1] + q * bx + r * c[1] + s * cx, p * b[2] + q * bz + r * c[2] + s * cz)
                end
            end
        end
        return gg.slab({ 0, MIDDLE, 0 }, out, DEEP)
    end)

    -- What's under a line that goes on across a tile and past it. `line(x)` is its height at x, the same
    -- a tile further on, and it's drawn straight from each `step` pixels to the next.
    flat.under = checked("under", { "line:line", "step:size" }, function(line, step)
        local far = 1.5 * TILE
        local out = { { px(far), px(-2 * TILE) }, { px(-far), px(-2 * TILE) } }
        for at = 0, math.round(2 * far / step) do
            local x = at * step - far
            table.insert(out, { px(x), px(line(x)) })
        end
        return gg.slab({ 0, MIDDLE, 0 }, out, DEEP)
    end)

    -- What's under a zigzag of `teeth` points a tile, 3 if left out, its points up at `high` and its notches
    -- at `low`.
    flat.zigzag = checked("zigzag", { "low", "high", "teeth:size?" }, function(low, high, teeth)
        local half = TILE / (teeth or 3) / 2
        return flat.under(function(x)
            local share = math.abs((x + HALF) / half % 2 - 1)
            return high + (low - high) * share
        end, half)
    end)

    -- What's under a wave, one a tile, `tall` from its middle to its top.
    flat.wave = checked("wave", { "middle", "tall" }, function(middle, tall)
        return flat.under(function(x)
            return middle - tall * math.sin((x + HALF) / TILE * 2 * math.pi)
        end, TILE / 28)
    end)

    local Art = {}
    local meta = { __index = strict(Art, "an art") }

    -- What an art's ground is, for those that `flat.ground` and `flat.piece` make: whether its pieces join,
    -- whether it's a slope, and the tile that cuts it.
    local grounds = setmetatable({}, { __mode = "k" })

    -- A drawing, for shapes to be laid on. A `.model` file returns it.
    flat.art = checked("art", {}, function()
        return setmetatable({ parts = {} }, meta)
    end)

    -- Lays `shape` in one color.
    Art.plain = checked("plain", { "shape:shape", "color:color" }, function(self, shape, color)
        -- Each goes further back than the last too, so that one it covers lies inside it, and is told of.
        local under = #self.parts
        local most = if grounds[self] and grounds[self].joins then 48 else 88
        if under >= most then fail(`an art holds {most} layers, and raised, sunk and hole lay two each`) end
        local front, back = -under * THICK, (1 + under / 4) * THICK
        local layer = gg.box({ 0, (front + back) / 2, 0 }, { WIDE, back - front, WIDE }, 0)
        local tile = grounds[self] and grounds[self].tile
        table.insert(self.parts, (if tile then shape:meet(tile) else shape):meet(layer):paint(color))
        return self
    end, true)

    -- Lays `shape` in `name`'s color with a band of its light along its top, as what stands out has.
    Art.raised = checked("raised", { "shape:shape", "name:color" }, function(self, shape, name)
        return self:plain(shape, tone(name, "light")):plain(shape:meet(flat.moved(shape, 0, -BAND)), name)
    end, true)

    -- Lays `shape` in `name`'s color with a band of its shade along its top, as what's cut in has.
    Art.sunk = checked("sunk", { "shape:shape", "name:color" }, function(self, shape, name)
        return self:plain(shape, tone(name, "shade")):plain(shape:meet(flat.moved(shape, 0, -BAND)), name)
    end, true)

    -- A hole right through what's `name`: in `dark`, the look's own unless given, its lower lip lit.
    Art.hole = checked("hole", { "shape:shape", "name:color", "dark:color?" }, function(self, shape, name, dark)
        return self:plain(flat.moved(shape, 0, -BAND), tone(name, "light")):plain(shape, dark or "dark")
    end, true)

    -- Shades `under`, which is `name`, where `shape` hangs over it, `deep` pixels down. Lay `shape` next.
    Art.shaded = checked("shaded", { "under:shape", "shape:shape", "name:color", "deep?" }, function(self, under, shape, name, deep)
        return self:plain(under:meet(flat.moved(shape, 0, -(deep or BAND))), tone(name, "shade"))
    end, true)

    -- Trims the top of ground in `name`'s color, down to a line.
    --
    -- `line` is what's under it, as `flat.zigzag` or `flat.wave` gives, on a tile whose top is at the
    -- tile's size. `shade` colors the ground under the line, `deep` pixels of it. On a slope, the line is
    -- straight, as deep as it is where tiles meet.
    Art.trimmed = checked("trimmed", { "ground:shape", "name:color", "line:shape", "shade:color", "deep:size" }, function(self, ground, name, line, shade, deep)
        local about = grounds[self]
        if about and about.joins then
            ground, line = ground:meet(gg.top(0.49, 0)), flat.moved(line, HALF, -HALF)
        elseif about and about.slope then
            local high = line:touch({ px(-HALF), 0, 2 }, { 0, 0, -1 })[3] * TILE
            line = flat.moved(ground, 0, high - TILE)
        end
        return self:plain(ground - flat.moved(line, 0, -deep), shade):raised(ground - line, name)
    end, true)

    -- What's drawn on a tile, such as the bands in earth, where this art's ground has it: a piece that
    -- joins is the corners of four tiles. What reaches a tile's side goes on from the other side.
    Art.tiled = checked("tiled", { "shape:shape" }, function(self, shape)
        if not (grounds[self] and grounds[self].joins) then return shape end
        local row = flat.moved(shape, HALF, -HALF) + flat.moved(shape, -HALF, -HALF)
        return row + flat.moved(row, 0, TILE)
    end, true)

    -- The 16 pieces of a ground that joins, for a tile map's `Dual`. `draw(art, ground)` lays each on its
    -- `art`: what's drawn by a tile's places goes through `art:tiled`.
    flat.ground = checked("ground", { "draw:draw" }, function(draw)
        return gg.ledge({ depth = DEEP, rounded = px(ROUND), edge = 0, soft = 0 }, function(ground)
            local art = flat.art()
            grounds[art] = { joins = true }
            draw(art, ground)
            return art
        end)
    end)

    local function piece(shape, draw, name, slope)
        local art = flat.art()
        grounds[art] = { slope = slope, tile = flat.rect(-HALF, 0, TILE, TILE) }
        draw(art, shape)
        return { name = name, parts = art.parts }
    end

    -- A tile's piece of the same ground in any shape, cut at the tile. `name` is for one in `gg.several`.
    flat.piece = checked("piece", { "shape:shape", "draw:draw", "name:name?" }, function(shape, draw, name)
        return piece(shape, draw, name, false)
    end)

    -- The pieces that `flat.ground`'s 16 lack, a tile each, for a tile map's `Alone`. `draw` is the same.
    --
    -- - `slope_up` climbs to the right at 45°, and `slope_down` falls. Each lies on its underside,
    --   `slope_up_under` or `slope_down_under`, whose tile is the ground's in all but its cell.
    -- - `square` is ground whose corners don't round, for the tile that a slope climbs to.
    -- - `thin_left`, `thin_middle` and `thin_right` are a platform 4/7 of a tile high, `thin_alone` a tile
    --   of it, all along the top of their tiles.
    --
    -- With `slopes`, true, those of 1 in 2 and 2 in 1 follow:
    --
    -- - `gentle_up`, then `gentle_up2`, climbs a tile in two, over `gentle_up_under` and `gentle_up2_under`.
    --   `gentle_down`, then `gentle_down2`, falls so.
    -- - `steep_up`, with `steep_up2` over it, climbs two tiles in one, on `steep_up_under`. `steep_down`
    --   falls so.
    flat.extras = checked("extras", { "draw:draw", "slopes:round?" }, function(draw, slopes)
        local far = 2 * TILE
        local all = {}
        -- All under a line from `left` tiles over this one's foot at its left side to `right` at its right.
        local function slope(name, left, right)
            local up = (right - left) * (far - HALF)
            local hill = flat.outline({
                { -far, -4 * far }, { -far, left * TILE - up }, { far, right * TILE + up }, { far, -4 * far },
            })
            table.insert(all, piece(hill, draw, name, true))
        end
        slope("slope_up", 0, 1)
        slope("slope_down", 1, 0)
        slope("slope_up_under", 1, 2)
        slope("slope_down_under", 2, 1)
        table.insert(all, piece(flat.rect(-far, -far, 2 * far, far + TILE), draw, "square"))
        local tall = math.round(TILE * 4 / 7)
        for _, about in { { "thin_left", 0, far }, { "thin_middle", far, far }, { "thin_right", far, 0 }, { "thin_alone", 0, 0 } } do
            local name, left, right = unpack(about)
            local board = flat.rect(-HALF - left, TILE - tall, TILE + left + right, tall, ROUND)
            table.insert(all, piece(board, draw, name))
        end
        if slopes then
            for at, name in { "gentle_up", "gentle_up2", "gentle_up_under", "gentle_up2_under" } do
                slope(name, (at - 1) / 2, at / 2)
            end
            for at, name in { "gentle_down", "gentle_down2" } do
                slope(name, (3 - at) / 2, (2 - at) / 2)
                slope(name .. "_under", (5 - at) / 2, (4 - at) / 2)
            end
            for at, name in { "steep_up", "steep_up2", "steep_up_under" } do
                local low = if at == 3 then 1 else 1 - at
                slope(name, low, low + 2)
                slope(string.gsub(name, "up", "down"), low + 2, low)
            end
        end
        return gg.several(all)
    end)

    -- What many pieces of the look `flat` are made of, in its colors by name. Their sizes are for a tile of 70
    -- pixels, and go with the tile. `flat.parts` holds them.
    local parts, UNIT = {}, TILE / 70
    local function rect(x, z, wide, tall, round)
        return flat.rect(x * UNIT, z * UNIT, wide * UNIT, tall * UNIT, (round or 0) * UNIT)
    end
    local function zigzag(low, high)
        return flat.zigzag(low * UNIT, high * UNIT)
    end

    -- Lays ground in `name`'s color with zigzag bands of its `_band`. The upper reaches up under any trim.
    parts.earth = checked("earth", { "art:art", "ground:shape", "name:color" }, function(art, ground, name)
        local bands = (zigzag(52, 63) - zigzag(32, 43)) + (zigzag(17, 28) - zigzag(2, 13))
        return art:plain(ground, name):plain(ground:meet(art:tiled(bands)), `{name}_band`)
    end)

    -- Grass over earth, and snow over rock, for `flat.ground` and `flat.extras`.
    parts.grass = checked("grass", { "art:art", "ground:shape" }, function(art, ground)
        parts.earth(art, ground, "earth"):trimmed(ground, "grass", zigzag(47, 58), "earth_shade", 5 * UNIT)
    end)
    parts.snow = checked("snow", { "art:art", "ground:shape" }, function(art, ground)
        parts.earth(art, ground, "rock"):trimmed(ground, "snow", flat.wave(52 * UNIT, 4 * UNIT), "snow_shade", 4 * UNIT)
    end)

    -- Turf as deep on a slope as where it meets level ground's: `flat.piece` with this makes slopes of any
    -- steepness, where `flat.extras` has 45 degrees alone.
    parts.grass_slope = checked("grass_slope", { "art:art", "ground:shape" }, function(art, ground)
        local line = flat.moved(ground, 0, -23 * UNIT)
        parts.earth(art, ground, "earth"):trimmed(ground, "grass", line, "earth_shade", 5 * UNIT)
    end)

    -- A wooden box a tile wide, with what's inside its frame sunk in `name`'s color. Gives the inside.
    parts.crate = checked("crate", { "art:art", "name:color" }, function(art, name)
        local inside = rect(-27, 8, 54, 52, 3)
        art:raised(rect(-35, 0, 70, 70, 9), "wood"):sunk(inside, name)
        return inside
    end)

    -- Boards nailed across a crate's inside, one before another. Each is `1`, down to the left, or `-1`.
    parts.boards = checked("boards", { "art:art", "inside:shape", "ways:list" }, function(art, inside, ways)
        local last = inside
        for _, way in ways do
            local board = flat.bar(-40 * way * UNIT, -UNIT, 40 * way * UNIT, 69 * UNIT, 14.5 * UNIT):meet(inside)
            art:shaded(inside, board, "hollow", 3 * UNIT)
            if last ~= inside then
                art:plain(last:meet(flat.moved(board, 0, -3 * UNIT)), "wood")
            end
            art:plain(board, "wood_light")
            last = board
        end
        return art
    end)

    -- A post 12 wide from the ground to `top`, its left side at `x`, its head round.
    parts.post = checked("post", { "art:art", "x", "top:size" }, function(art, x, top)
        return art:raised(flat.arch(x, 0, 12 * UNIT, top, 5 * UNIT), "post")
    end)

    -- A keyhole, its middle at `x`, `z`, its round `size` across.
    parts.keyhole = checked("keyhole", { "x", "z", "size:size" }, function(x, z, size)
        local r = size / 2
        return flat.disc(x, z, r) + flat.outline({
            { x - r * 0.45, z - r * 0.6 }, { x + r * 0.45, z - r * 0.6 }, { x + r, z - r * 2.3 }, { x - r, z - r * 2.3 },
        })
    end)

    -- Faint speckles on what's natural or heavy, bunched as they lie: `{x, z, radius}` each, a little paler than
    -- `name`, or darker with `dark`. You find them only when you look.
    parts.speckled = checked("speckled", { "art:art", "on:shape", "name:color", "dots:list", "dark:round?" }, function(art, on, name, dots, dark)
        local all = nil
        for _, dot in dots do
            local disc = flat.disc(dot[1], dot[2], dot[3])
            all = if all then all + disc else disc
        end
        if not all then fail("speckled takes a dot or more, each `{x, z, radius}`") end
        return art:plain(all:meet(on), gg.mix(name, if dark then "#000000" else "#ffffff", if dark then 0.07 else 0.09))
    end)
    flat.parts = setmetatable({}, { __index = strict(table.freeze(parts), "gg.flat.parts") })

    table.freeze(Art)
    return setmetatable({}, {
        __index = strict(table.freeze(flat), "gg.flat"),
        __call = function(_, given)
            return make(given)
        end,
        __newindex = function()
            fail("gg.flat is the engine's: keep your own functions in a module, as ./mine")
        end,
    })
end

return make()
