-- What a colonist carries (`Worker.load`), drawn on its head as its kind's pile while it carries, from
-- a haul's pick-up to its drop. Its `carry` and `hold` clips have both hands up to it.
local Construction = require("./construction")

local Transform = gg.component("Transform")
local Worker = gg.component("Worker")

local Carrier = gg.declare("Carrier", {
    look = gg.entity,
    -- The kind the look shows.
    kind = 0,
}, { on = "Worker" })

-- Where the look stands on the colonist's hat, and its size.
-- (A cell of `textures/building_piles_baked` is 1.125 tiles by 1.36.)
local OVER = vector.create(0, 1.58, 0.2)
local SMALL = vector.create(0.84, 1.02, 1)

function Carrier.tick(entity)
    local kind = entity[Worker.load_kind]
    local material = if entity[Worker.load] > 0 then Construction.MATERIALS[kind] else nil
    local hidden = material ~= nil
        and gg.has(entity, "Transform")
        and Construction.room_hidden(entity[Transform.translation])
    local want = if hidden then nil else material
    local look = entity[Carrier.look]
    if gg.alive(look) and (want == nil or entity[Carrier.kind] ~= kind) then
        gg.despawn(look)
        entity[Carrier.look] = nil
    end
    if want and not gg.alive(entity[Carrier.look]) then
        local placed = { Transform = { translation = OVER, scale = SMALL } }
        local spawned = gg.spawn(placed, { prefab = want.look, parent = entity })
        -- Pile prefabs carry `Stands` for ground tiles; carried loads ride over the colonist.
        gg.remove(spawned, "Stands")
        entity[Carrier.look] = spawned
        entity[Carrier.kind] = kind
    end
end

return Carrier
