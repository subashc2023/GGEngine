-- A dam: `after` seconds in, carves a hole of `radius` round its entity out of the tile maps, once.
local Transform = gg.component("Transform")

local Dam = gg.declare("Dam", { after = 6, radius = 1.5, age = 0, broken = false })

function Dam.tick(entity, dt)
    if entity[Dam.broken] then
        return
    end
    local age = entity[Dam.age] + dt
    entity[Dam.age] = age
    if age >= entity[Dam.after] then
        gg.carve(entity[Transform.translation], entity[Dam.radius])
        entity[Dam.broken] = true
    end
end

return Dam
