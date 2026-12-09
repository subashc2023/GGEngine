-- What a colonist carries (`Worker.load`), drawn small over its head as its kind's pile while it
-- carries, from a haul's pick-up to its drop.
local Construction = require("./construction")

local Worker = gg.component("Worker")

local Carrier = gg.declare("Carrier", {
    look = gg.entity,
    -- The kind the look shows.
    kind = 0,
}, { on = "Worker" })

-- Where the look stands over the colonist, and its size.
local OVER = vector.create(0, 0.45, 0.2)
local SMALL = vector.create(0.55, 0.55, 1)

function Carrier.tick(entity)
    local kind = entity[Worker.load_kind]
    local material = if entity[Worker.load] > 0 then Construction.MATERIALS[kind] else nil
    local look = entity[Carrier.look]
    if gg.alive(look) and (material == nil or entity[Carrier.kind] ~= kind) then
        gg.despawn(look)
        entity[Carrier.look] = nil
    end
    if material and not gg.alive(entity[Carrier.look]) then
        local placed = { Transform = { translation = OVER, scale = SMALL } }
        entity[Carrier.look] = gg.spawn(placed, { prefab = material.look, parent = entity })
        entity[Carrier.kind] = kind
    end
end

return Carrier
