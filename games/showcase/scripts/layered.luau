-- Draws what moves over a `TileMap` nearest last: its height is `foot` and `step` more a tile down the map, as the
-- walls' and the furniture's are in `scenes/colony.ron`.
local Transform = gg.component("Transform")

local Layered = gg.declare("Layered", { foot = 0.1, step = 0.01 })

function Layered.tick(entity)
    local at = entity[Transform.translation]
    local z = entity[Layered.foot] - at.y * entity[Layered.step]
    if math.abs(at.z - z) > 0.0001 then
        entity[Transform.translation] = vector.create(at.x, at.y, z)
    end
end

return Layered
