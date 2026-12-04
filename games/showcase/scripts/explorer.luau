-- An explorer: walks its character, a CharacterController2D's with no gravity, by the `Walk` action
-- at `speed` units a second, and puts the entity named `figure` where it stands. The figure is a
-- sprite standing on a tile world, under it, which a body can't be: physics moves no body with a
-- parent. So rock and cliffs' feet stop the body, and the figure draws raised to its ground and
-- lifts the roof it stands under.
local Character = gg.component("CharacterController2D")
local Transform = gg.component("Transform")

local Explorer = gg.declare("Explorer", {
    speed = 5,
    figure = "Figure",
})

function Explorer.tick(entity)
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
