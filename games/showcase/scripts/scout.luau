-- A scout: walks its route's stops in turn, the entities named `route` then 1 to `stops`, and
-- round again. Its `NavAgent` finds the way, and its `Sight` explores the fog as it goes.
local NavAgent = gg.component("NavAgent")
local Transform = gg.component("Transform")

local Scout = gg.declare("Scout", {
    route = "North",
    stops = 4,
    next = 1,
})

-- How near a stop counts as reached, in world units.
local REACHED = 0.8

function Scout.tick(entity)
    local stop = gg.find(entity[Scout.route] .. tostring(entity[Scout.next]))
    if stop == nil then
        return
    end
    local at = stop[Transform.translation]
    local goal = vector.create(at.x, at.y, 0)
    local here = entity[Transform.translation]
    if vector.magnitude(vector.create(here.x, here.y, 0) - goal) <= REACHED then
        entity[Scout.next] = entity[Scout.next] % entity[Scout.stops] + 1
        return
    end
    local heading = entity[NavAgent.destination]
    if heading == nil or vector.magnitude(heading - goal) > 0.01 then
        entity[NavAgent.destination] = goal
    end
end

return Scout
