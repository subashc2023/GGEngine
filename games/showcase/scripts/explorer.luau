-- An explorer: walks its character, a CharacterController2D's with no gravity, by the `Walk` action
-- at `speed` units a second, and puts the entity named `figure` where it stands. The figure is a
-- sprite standing on a tile world, under it, which a body can't be: physics moves no body with a
-- parent. So rock and cliffs' feet stop the body, and the figure draws raised to its ground and
-- lifts the roof it stands under.
--
-- It walks while the camera named `view` is primary, if there is one. While another view shows,
-- which may move the world under it, it holds `rest`, where it last stood, so nothing pushes it
-- into rock. `rested` is whether `rest` was taken.
local Camera = gg.component("Camera")
local Character = gg.component("CharacterController2D")
local Transform = gg.component("Transform")

local Explorer = gg.declare("Explorer", {
    speed = 5,
    figure = "Figure",
    view = "Explore",
    rest = vector.create(0, 0, 0),
    rested = false,
})

function Explorer.tick(entity)
    local view = gg.find(entity[Explorer.view])
    if not entity[Explorer.rested] then
        entity[Explorer.rest] = entity[Transform.translation]
        entity[Explorer.rested] = true
    end
    if view ~= nil and not view[Camera.primary] then
        entity[Character.velocity] = vector.zero
        entity[Transform.translation] = entity[Explorer.rest]
        return
    end
    entity[Explorer.rest] = entity[Transform.translation]
    local walk = gg.action.axis2("Walk")
    entity[Character.velocity] = vector.create(walk.x, walk.y, 0) * entity[Explorer.speed]
    local figure = gg.find(entity[Explorer.figure])
    if figure ~= nil then
        local at = entity[Transform.translation]
        local z = figure[Transform.translation].z
        figure[Transform.translation] = vector.create(at.x, at.y, z)
    end
end

return Explorer
