-- A ship: flies its character, a CharacterController2D's, by the `Walk` action at `speed` units a
-- second, and fires its BulletEmitter2D while `Jump` is held (Space, a pad's South). Its `hull`, a
-- Flipbook of `textures/bullets/ship`, banks to the side it flies to.
local Character = gg.component("CharacterController2D")
local Emitter = gg.component("BulletEmitter2D")
local Flipbook = gg.component("Flipbook")

-- The hull's cells.
local LEVEL, LEFT, RIGHT = 0, 1, 2

local Pilot = gg.declare("Pilot", {
    speed = 8,
    hull = gg.entity,
})

function Pilot.tick(entity)
    local walk = gg.action.axis2("Walk")
    entity[Character.velocity] = vector.create(walk.x, walk.y, 0) * entity[Pilot.speed]
    entity[Emitter.firing] = gg.action.held("Jump")
    local hull = entity[Pilot.hull]
    if gg.alive(hull) then
        local cell = if walk.x < -0.3 then LEFT elseif walk.x > 0.3 then RIGHT else LEVEL
        if hull[Flipbook.first] ~= cell then
            hull[Flipbook.first] = cell
        end
    end
end

return Pilot
