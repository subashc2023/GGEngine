-- A rally: spawns `count` flowing agents in a block of `columns` from its entity, `spacing` units
-- apart, and sends every `NavAgent` to the entity named `flag`. It sends them again once the flag
-- is `slack` units from where they're going. So they share one flow field, marched again only then.
local NavAgent = gg.component("NavAgent")
local Transform = gg.component("Transform")

local Rally = gg.declare("Rally", {
    flag = "Flag",
    count = 400,
    columns = 20,
    spacing = 0.6,
    slack = 1,
    spawned = false,
})

-- The units' colors, taken in turn.
local COLORS = {
    vector.create(0.95, 0.45, 0.35, 1),
    vector.create(0.35, 0.75, 0.95, 1),
    vector.create(0.85, 0.4, 0.9, 1),
    vector.create(0.4, 0.9, 0.75, 1),
    vector.create(0.95, 0.85, 0.4, 1),
}

function Rally.tick(entity)
    local flag = gg.find(entity[Rally.flag])
    local goal = nil
    if flag ~= nil then
        local at = flag[Transform.translation]
        goal = vector.create(at.x, at.y, 0)
    end
    if not entity[Rally.spawned] then
        entity[Rally.spawned] = true
        local from = entity[Transform.translation]
        local columns = entity[Rally.columns]
        local spacing = entity[Rally.spacing]
        for i = 0, entity[Rally.count] - 1 do
            local x = from.x + (i % columns) * spacing
            local y = from.y - math.floor(i / columns) * spacing
            gg.spawn({
                Transform = {
                    translation = vector.create(x, y, from.z),
                    scale = vector.create(0.4, 0.4, 1),
                },
                Circle = { color = COLORS[i % #COLORS + 1], thickness = 1, fade = 0.1 },
                NavAgent = {
                    destination = goal,
                    speed = 4 + (i % 7) * 0.2,
                    radius = 0.2,
                    stopping_distance = 0.3,
                    flow = true,
                },
            })
        end
        return
    end
    if goal == nil then
        return
    end
    -- The agents all go where the first does, so it stands for them.
    local agents = gg.each("NavAgent")
    local first = agents[1]
    if first == nil then
        return
    end
    local heading = first[NavAgent.destination]
    if heading ~= nil and vector.magnitude(heading - goal) <= entity[Rally.slack] then
        return
    end
    for _, agent in agents do
        agent[NavAgent.destination] = goal
    end
end

return Rally
