-- A ship: flies its character, a CharacterController2D's, by the `Walk` action at `speed` units a
-- second, and fires its BulletEmitter2D while `Jump` is held (Space, a pad's South).
local Character = gg.component("CharacterController2D")
local Emitter = gg.component("BulletEmitter2D")

local Pilot = gg.declare("Pilot", {
    speed = 8,
})

function Pilot.tick(entity)
    local walk = gg.action.axis2("Walk")
    entity[Character.velocity] = vector.create(walk.x, walk.y, 0) * entity[Pilot.speed]
    entity[Emitter.firing] = gg.action.held("Jump")
end

return Pilot
