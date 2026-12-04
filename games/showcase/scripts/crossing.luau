-- A crossing: raises its entity as it crosses a bridge whose ends climb to a raised run. The bridge
-- spans `from` to `to` along x, in its parent's space; its ends climb `rise` over `ramp` each, so
-- its run is `rise` up. In the oblique look, height draws as that much further up the screen.
-- `height` keeps how far it has raised its entity, so moving it, or another script's moving it,
-- still holds.
local Transform = gg.component("Transform")

local Crossing = gg.declare("Crossing", { from = 0, to = 0, ramp = 1, rise = 0, height = 0 })

-- How high the bridge stands at `x`: 0 off it, climbing up each end, `rise` along its run.
local function standing(entity, x)
    local from, to = entity[Crossing.from], entity[Crossing.to]
    local ramp = math.max(entity[Crossing.ramp], 0.01)
    local climbed = math.clamp(math.min(x - from, to - x) / ramp, 0, 1)
    return climbed * entity[Crossing.rise]
end

function Crossing.tick(entity, dt)
    local at = entity[Transform.translation]
    local height = standing(entity, at.x)
    local raised = height - entity[Crossing.height]
    entity[Crossing.height] = height
    entity[Transform.translation] = at + vector.create(0, raised, 0)
end

return Crossing
