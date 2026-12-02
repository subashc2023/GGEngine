-- A shuttle: moves its entity back and forth along `way`, in its parent's space, as far as `way`
-- either side of where it starts, once every `period` seconds of the simulation's time. On a
-- kinematic body, it carries what stands on it. `time` keeps the seconds it has run.
local Transform = gg.component("Transform")

local Shuttle = gg.declare("Shuttle", { way = vector.create(0, 0, 0), period = 4, time = 0 })

-- How far along `way` `entity` is `time` seconds in, from where it started.
local function along(entity, time)
    local period = math.max(entity[Shuttle.period], 0.1)
    return math.sin(2 * math.pi * time / period)
end

function Shuttle.tick(entity, dt)
    local before = entity[Shuttle.time]
    local time = before + dt
    entity[Shuttle.time] = time
    local moved = entity[Shuttle.way] * (along(entity, time) - along(entity, before))
    entity[Transform.translation] = entity[Transform.translation] + moved
end

return Shuttle
