-- A flyer: flies its character, a CharacterController2D's, by the `Walk` action at `speed` units
-- a second, and `boost` times as fast while `Jump` is held.
local Character = gg.component("CharacterController2D")

local Flyer = gg.declare("Flyer", {
    speed = 8,
    boost = 12,
})

function Flyer.tick(entity)
    local walk = gg.action.axis2("Walk")
    local speed = entity[Flyer.speed]
    if gg.action.held("Jump") then
        speed *= entity[Flyer.boost]
    end
    entity[Character.velocity] = vector.create(walk.x, walk.y, 0) * speed
end

return Flyer
