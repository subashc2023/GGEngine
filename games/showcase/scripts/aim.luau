-- An aim: points its entity's BulletEmitter2D at the nearest swarmer within `range` units, and
-- holds fire while none is (`gg.nearest_swarmer`).
local Emitter = gg.component("BulletEmitter2D")
local Transform = gg.component("Transform")

local Aim = gg.declare("Aim", {
    range = 14,
})

function Aim.tick(entity)
    local foe = gg.nearest_swarmer(entity[Transform.translation], entity[Aim.range])
    entity[Emitter.target] = foe
    entity[Emitter.firing] = foe ~= nil
end

return Aim
