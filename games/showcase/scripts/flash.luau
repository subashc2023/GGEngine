-- A blast's flash: fades out over `seconds`, then is gone. A flash with a `light` of more than 0
-- candela fades its entity's Light from that too.
local Circle = gg.component("Circle")
local Light = gg.component("Light")

local Flash = gg.declare("Flash", { seconds = 0.35, age = 0, light = 0 })

function Flash.tick(entity, dt)
    local age = entity[Flash.age] + dt
    entity[Flash.age] = age
    local left = 1 - age / entity[Flash.seconds]
    if left <= 0 then
        gg.despawn(entity)
        return
    end
    local color = entity[Circle.color]
    entity[Circle.color] = vector.create(color.x, color.y, color.z, 0.9 * left)
    local light = entity[Flash.light]
    if light > 0 then
        entity[Light.intensity] = light * left
    end
end

return Flash
