-- A survey: moves and scales its entity, a world under a still camera at the origin, so the view
-- pans and zooms over it. The `Walk` action pans at `speed` units a second, eight times as fast
-- while `Dash` is held. `Increase` and `Decrease` zoom about the view's middle,
-- the scale from `least` to `most`. It does so while the camera named `view` is primary; while
-- another view shows, the world rests at the origin, unscaled, where others walk it.
local Camera = gg.component("Camera")
local Transform = gg.component("Transform")

local Survey = gg.declare("Survey", {
    speed = 24,
    least = 0.25,
    most = 4,
    view = "Survey",
})

function Survey.tick(entity, dt)
    local view = gg.find(entity[Survey.view])
    if view ~= nil and not view[Camera.primary] then
        entity[Transform.translation] = vector.zero
        entity[Transform.scale] = vector.one
        return
    end
    local walk = gg.action.axis2("Walk")
    local fast = if gg.action.held("Dash") then 8 else 1
    local step = vector.create(walk.x, walk.y, 0) * (entity[Survey.speed] * fast * dt)
    local at = entity[Transform.translation] - step
    local scale = entity[Transform.scale].x
    local closer = gg.action.pressed("Increase") ~= nil
    local farther = gg.action.pressed("Decrease") ~= nil
    if closer ~= farther then
        local by = if closer then 2 else 0.5
        local zoomed = math.clamp(scale * by, entity[Survey.least], entity[Survey.most])
        at = at * (zoomed / scale)
        entity[Transform.scale] = vector.create(zoomed, zoomed, 1)
    end
    entity[Transform.translation] = at
end

return Survey
