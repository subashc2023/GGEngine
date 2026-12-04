-- A survey: moves and scales its entity, a world under a still camera at the origin, so the view
-- pans and zooms over it. The `Walk` action pans at `speed` units a second, eight times as fast
-- while `Dash` is held. Each press of `Time` zooms in or out by half, about the view's middle,
-- the scale from `least` to `most`.
local Transform = gg.component("Transform")

local Survey = gg.declare("Survey", {
    speed = 24,
    least = 0.25,
    most = 4,
})

function Survey.tick(entity, dt)
    local walk = gg.action.axis2("Walk")
    local fast = if gg.action.held("Dash") then 8 else 1
    local step = vector.create(walk.x, walk.y, 0) * (entity[Survey.speed] * fast * dt)
    local at = entity[Transform.translation] - step
    local scale = entity[Transform.scale].x
    if gg.action.pressed("Time") ~= nil then
        local by = if gg.action.axis("Time") > 0 then 2 else 0.5
        local zoomed = math.clamp(scale * by, entity[Survey.least], entity[Survey.most])
        at = at * (zoomed / scale)
        entity[Transform.scale] = vector.create(zoomed, zoomed, 1)
    end
    entity[Transform.translation] = at
end

return Survey
