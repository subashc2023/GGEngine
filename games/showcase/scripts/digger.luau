-- A digger: while `Dig` is held, digs out a tile, leaving a `hole`, one every `every` ticks; as
-- `Place` is pressed, places a `torch` in the open. Either reaches only `reach` units from its
-- middle, and neither touches lava.
--
-- - By the pointer (`Point`), it digs the tile the pointer is on, and places the torch there.
-- - While `stick`, as the layer sets it for a pad's player, it aims by the right stick (`Aim`)
--   instead. It digs the first tile that's neither open nor a torch the way the stick points from
--   its middle, and places the torch in the last open tile before that one. The way stays as the
--   stick last pointed, `aim`. The entity named `marker`, a `Circle`, rings the tile it would dig,
--   and hides while there's none or the pointer aims.
--
-- The entity named `visual`, its character, turns to what it digs and swings its pick there: the clip `dig`.
local Circle = gg.component("Circle")
local Transform = gg.component("Transform")
local Gait = gg.component("Gait")
local SheetClip = gg.component("SheetClip")

local Digger = gg.declare("Digger", {
    reach = 5,
    every = 6,
    hole = ".",
    torch = "*",
    stick = false,
    aim = vector.create(1, 0, 0),
    marker = "Dig ring",
    visual = "Miner Visual",
    swings = 0,
    wait = 0,
    dug = 0,
    placed = 0,
})

-- The open tiles, where torches go: the sky, caves and holes. Neither they nor lava are dug.
local open = { [" "] = true, ["."] = true }

-- How far the stick goes, of 1, before it aims, so a stick coming to rest keeps its way.
local AIMS = 0.3

-- The first tile on the way `way`, of length 1, from `from`, within `reach`, that's neither open
-- nor a `torch`, and the last open tile before it: each a tile's middle, or nil. Lava met first
-- gives none to dig.
--
-- It steps from tile to tile where the way crosses their edges, as Amanatides and Woo's "A Fast
-- Voxel Traversal Algorithm for Ray Tracing" (1987) does. Tiles are a unit square, their edges on
-- whole numbers.
local function along(from, way, reach, torch)
    local x, y = math.floor(from.x), math.floor(from.y)
    local step_x = if way.x > 0 then 1 elseif way.x < 0 then -1 else 0
    local step_y = if way.y > 0 then 1 elseif way.y < 0 then -1 else 0
    -- How far along the way the next column's and row's edges are, and how far apart edges lie.
    local next_x, apart_x = math.huge, math.huge
    if step_x ~= 0 then
        apart_x = 1 / math.abs(way.x)
        next_x = (if step_x > 0 then x + 1 - from.x else from.x - x) * apart_x
    end
    local next_y, apart_y = math.huge, math.huge
    if step_y ~= 0 then
        apart_y = 1 / math.abs(way.y)
        next_y = (if step_y > 0 then y + 1 - from.y else from.y - y) * apart_y
    end
    local before = nil
    local gone = 0
    while gone <= reach do
        local middle = vector.create(x + 0.5, y + 0.5, 0)
        local tile = gg.tile(middle)
        if tile == "~" then
            return nil, before
        elseif open[tile] then
            before = middle
        elseif tile ~= nil and tile ~= torch then
            return middle, before
        end
        if next_x < next_y then
            gone, next_x, x = next_x, next_x + apart_x, x + step_x
        else
            gone, next_y, y = next_y, next_y + apart_y, y + step_y
        end
    end
    return nil, before
end

-- Rings the tile whose middle is `at` with the digger's marker, or hides the marker for nil.
local function mark(entity, at)
    local marker = gg.find(entity[Digger.marker])
    if marker == nil then
        return
    end
    local color = marker[Circle.color]
    if at then
        local z = marker[Transform.translation].z
        marker[Transform.translation] = vector.create(at.x, at.y, z)
    end
    marker[Circle.color] = vector.create(color.x, color.y, color.z, if at then 1 else 0)
end

-- How many ticks the pick swings on after a tile's dug, so that one tile shows a blow and many a rhythm.
local SWINGS = 24

-- Turns the digger's character to the tile it dug at `at`, or nil, and swings its pick until `SWINGS` ticks after.
local function swing(entity, at)
    local left = entity[Digger.swings]
    if at then
        entity[Digger.swings] = SWINGS
        local off = at.x - entity[Transform.translation].x
        if math.abs(off) > 0.5 then
            entity[Gait.facing] = vector.create(math.sign(off), 0, 0)
        end
    elseif left > 0 then
        entity[Digger.swings] = left - 1
    end
    local starts, ends = at ~= nil and left == 0, at == nil and left == 1
    local visual = gg.find(entity[Digger.visual])
    if visual and (starts or ends) then
        visual[SheetClip.name] = if starts then "dig" else "idle"
    end
end

function Digger.tick(entity)
    local from = entity[Transform.translation]
    -- Where the pointer is, within reach; or, by the stick, the tile it would dig and the open one
    -- before it.
    local at, dig, torch = nil, nil, nil
    if entity[Digger.stick] then
        local push = gg.action.axis2("Aim")
        if vector.magnitude(push) > AIMS then
            entity[Digger.aim] = vector.normalize(vector.create(push.x, push.y, 0))
        end
        dig, torch = along(from, entity[Digger.aim], entity[Digger.reach], entity[Digger.torch])
    else
        at = gg.action.point("Point")
        local off = at and vector.create(at.x - from.x, at.y - from.y, 0)
        if off and vector.magnitude(off) > entity[Digger.reach] then
            at = nil
        end
    end
    mark(entity, dig)
    local dug = nil
    if entity[Digger.wait] > 0 then
        entity[Digger.wait] -= 1
    elseif gg.action.held("Dig") then
        local tile = at and gg.tile(at)
        if tile ~= nil and not open[tile] and tile ~= "~" then
            dig = at
        end
        if dig and gg.set_tile(dig, entity[Digger.hole]) then
            entity[Digger.dug] += 1
            entity[Digger.wait] = entity[Digger.every]
            dug = dig
        end
    end
    swing(entity, dug)
    if gg.action.pressed("Place") ~= nil then
        -- The pointer's tile is read now, as a dig this tick may have opened it.
        if at and open[gg.tile(at) or "~"] then
            torch = at
        end
        if torch and gg.set_tile(torch, entity[Digger.torch]) then
            entity[Digger.placed] += 1
        end
    end
end

return Digger
