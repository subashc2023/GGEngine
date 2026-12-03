-- A blast's flash: fades out over `seconds`, then is gone.
local Circle = gg.component("Circle")

local Flash = gg.declare("Flash", { seconds = 0.35, age = 0 })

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
end

return Flash
