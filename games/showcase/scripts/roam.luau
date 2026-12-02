-- A rover seen from above: moves its entity's `CharacterController2D` across and up by the game's
-- `Walk` action, at `speed` units a second. Its character's gravity should be 0.
local Character = gg.component("CharacterController2D")

local Roam = gg.declare("Roam", {
    speed = 5,
})

function Roam.tick(entity, dt)
    local walk = gg.action.axis2("Walk")
    entity[Character.velocity] = vector.create(walk.x, walk.y, 0) * entity[Roam.speed]
end

return Roam
