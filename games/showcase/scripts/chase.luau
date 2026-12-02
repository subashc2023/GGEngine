-- A chaser: sends its entity's agent after the entity named `target`, by its `NavAgent`'s
-- destination. It sets the destination to where the target stands once the target is `slack` units
-- from it, so the agent plans again as the target moves, not every tick. With no such entity, the
-- agent stands.
local NavAgent = gg.component("NavAgent")
local Transform = gg.component("Transform")

local Chase = gg.declare("Chase", {
    target = "Hero",
    slack = 0.5,
})

function Chase.tick(entity, dt)
    local target = gg.find(entity[Chase.target])
    if target == nil then
        entity[NavAgent.destination] = nil
        return
    end
    local at = target[Transform.translation]
    local goal = vector.create(at.x, at.y, 0)
    local heading = entity[NavAgent.destination]
    if heading == nil or vector.magnitude(heading - goal) > entity[Chase.slack] then
        entity[NavAgent.destination] = goal
    end
end

return Chase
