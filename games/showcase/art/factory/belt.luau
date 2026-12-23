-- A conveyor's pieces, each in 16 frames of its chevrons moving half a metre. At 64 frames a second they go 2 m a
-- second, as fast as the goods.
--
-- Each piece is a metre's tile. What crosses its sides and its front goes on past it, for the baker to cut. What
-- crosses its back is cut here, as a cell is as tall as what rises over it. `looks/toy_ground.ron` draws no line, which
-- would cross the belt at every joint, so each piece has its own along its rails.
local P = require("./parts")
local K = P.K
local B = { frames = 16, step = 0.5 }

local WIDE, RAIL, BED = P.belt.wide, P.belt.rail, P.belt.bed
local LINE, EDGE = 1 / 64, 6 / 64 -- how wide its line and a rail are
local BACK = gg.box({ 0, -0.5, 0 }, { 4, 2, 4 }, 0)

local function bed(shape)
    return shape:paint("#474a5c")
end
local function rail(shape)
    return shape:ramp("#737a98", "#bfc7ec", { 0, RAIL })
end
local function line(shape)
    return shape:paint("#2a2233")
end

-- A chevron that points along +x, its middle at the origin, lying on the bed.
local function chevron(size)
    local h, t = 0.21 * size, 0.13 * size
    local points = { { -0.8 * h, h }, { -0.8 * h + t, h }, { 0.25 * h + t, 0 }, { -0.8 * h + t, -h }, { -0.8 * h, -h }, { 0.25 * h, 0 } }
    return gg.slab({ 0, 0, BED }, points, 0.02, { axis = "z" }):paint("#e9b44c")
end

-- `parts` turned `turn` degrees and cut at the tile's back.
local function piece(parts, turn)
    local kept = {}
    for _, part in parts do
        part = part:turned("z", turn)
        local low, high = part:bounds()
        if low[2] < 0.499 then
            table.insert(kept, if high[2] > 0.5 then part:meet(BACK) else part)
        end
    end
    return { parts = kept }
end

-- A box from `x0` to `x1` and `y0` to `y1`, `tall` from the ground.
local function slab(x0, x1, y0, y1, tall)
    return gg.box({ (x0 + x1) / 2, (y0 + y1) / 2, tall / 2 }, { x1 - x0, y1 - y0, tall }, 0)
end
local HALF, IN = WIDE / 2, WIDE / 2 - EDGE

-- A metre along +x, turned `turn` degrees: 0 right, 90 up, 180 left, -90 down.
function B.straight(turn, frame)
    local parts = {
        bed(slab(-0.8, 0.8, -IN, IN, BED)), rail(slab(-0.8, 0.8, IN, HALF, RAIL)), rail(slab(-0.8, 0.8, -HALF, -IN, RAIL)),
        -- The line behind it stands as tall as the rail, to show over it, and the one in front lies on the ground.
        line(slab(-0.8, 0.8, HALF, HALF + LINE, if turn == 180 then 0.012 else RAIL)),
        line(slab(-0.8, 0.8, -HALF - LINE, -HALF, if turn == 0 then 0.012 else RAIL)),
    }
    for i = -2, 2 do
        table.insert(parts, chevron(1):moved({ (i + frame / B.frames) * B.step - 0.25, 0, 0 }))
    end
    return piece(parts, turn)
end

-- A corner: in from the left and out at the bottom, turned `turn` degrees. It bends round its lower left corner.
function B.corner(turn, frame)
    local function ring(outer, inner, tall)
        return gg.cylinder({ -0.5, -0.5, 0 }, { -0.5, -0.5, tall }, outer, nil, 0, { sides = 48 }) - gg.cylinder({ -0.5, -0.5, -1 }, { -0.5, -0.5, 1 }, inner, nil, 0, { sides = 32 })
    end
    local quarter = gg.box({ 0.5, 0.5, 0 }, { 2, 2, 2 }, 0)
    -- Past the tile, the belts it joins go on straight.
    local function reach(from, to, tall)
        return slab(-0.8, -0.5, from, to, tall) + slab(from, to, -0.8, -0.5, tall)
    end
    local parts = {
        bed(ring(0.5 + IN, 0.5 - IN, BED):meet(quarter) + reach(-IN, IN, BED)),
        rail(ring(0.5 + HALF, 0.5 + IN, RAIL):meet(quarter) + reach(IN, HALF, RAIL)), rail(ring(0.5 - IN, 0.5 - HALF, RAIL):meet(quarter) + reach(-HALF, -IN, RAIL)),
        line(ring(0.5 + HALF + LINE, 0.5 + HALF, if turn == 0 then RAIL else 0.012):meet(quarter)),
        line(ring(0.5 - HALF, 0.5 - HALF - LINE, if turn == 0 then 0.012 else RAIL):meet(quarter)),
    }
    for i = -1, 2 do
        local degrees = (i + 0.5 + frame / B.frames) * 45
        table.insert(parts, chevron(0.9):moved({ -0.5, 0, 0 }):turned("z", -degrees, { -0.5, -0.5, 0 }))
    end
    return piece(parts, turn)
end

-- Where a belt from below comes in at the side of one that runs to the left.
function B.merge(frame)
    local lip = slab(IN, 0.8, -HALF, -IN, RAIL)
    local parts = {
        bed(slab(-0.8, 0.8, -IN, IN, BED)), bed(slab(-IN, IN, -0.8, -IN, BED)), rail(slab(-0.8, 0.8, IN, HALF, RAIL)), rail(lip:mirrored()),
        rail(slab(IN, HALF, -0.8, -IN, RAIL):mirrored()), line(slab(-0.8, 0.8, HALF, HALF + LINE, RAIL)),
        line((slab(HALF, HALF + LINE, -0.8, -HALF, RAIL) + slab(HALF, 0.8, -HALF - LINE, -HALF, 0.012)):mirrored()),
    }
    for i = -2, 2 do
        table.insert(parts, chevron(1):turned("z", 180):moved({ -((i + frame / B.frames) * B.step - 0.25), 0, 0 }))
    end
    return piece(parts, 0)
end

return B
