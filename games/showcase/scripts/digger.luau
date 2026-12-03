-- A digger: while `Dig` is held, digs out the tile at `aim`, leaving a `hole`, one every `every`
-- ticks; as `Place` is pressed, places a `torch` there in the open. Either reaches only `reach`
-- units from its middle, and neither touches lava. The showcase's layer sets `aim` to where the
-- mouse points.
local Transform = gg.component("Transform")

local Digger = gg.declare("Digger", {
    aim = vector.create(0, 0, 0),
    reach = 5,
    every = 6,
    hole = ".",
    torch = "*",
    wait = 0,
    dug = 0,
    placed = 0,
})

-- The open tiles, where torches go: the sky, caves and holes. Neither they nor lava are dug.
local open = { [" "] = true, ["."] = true }

function Digger.tick(entity)
    local at = entity[Digger.aim]
    local from = entity[Transform.translation]
    local off = vector.create(at.x - from.x, at.y - from.y, 0)
    local near = vector.magnitude(off) <= entity[Digger.reach]
    if entity[Digger.wait] > 0 then
        entity[Digger.wait] -= 1
    elseif near and gg.action.held("Dig") then
        local tile = gg.tile(at)
        local dug = tile ~= nil and not open[tile] and tile ~= "~"
        if dug and gg.set_tile(at, entity[Digger.hole]) then
            entity[Digger.dug] += 1
            entity[Digger.wait] = entity[Digger.every]
        end
    end
    if near and gg.action.pressed("Place") ~= nil and open[gg.tile(at) or "~"] then
        if gg.set_tile(at, entity[Digger.torch]) then
            entity[Digger.placed] += 1
        end
    end
end

return Digger
