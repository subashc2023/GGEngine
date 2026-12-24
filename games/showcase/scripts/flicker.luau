-- A flicker: has its entity's light waver as a fire's does, up to `depth` of its intensity either way.
-- Three waves of unlike periods add up, so it's smooth and seldom repeats. `time` keeps the seconds it
-- has run. Lights that start at different times waver out of step.
local Light = gg.component("Light")

local Flicker = gg.declare("Flicker", { depth = 0.05, time = 0 })

-- What the light shines at `time` seconds in, as a share of what it does undisturbed.
local function at(entity, time)
    local turn = 2 * math.pi * time
    local wave = 0.5 * math.sin(0.7 * turn) + 0.3 * math.sin(1.9 * turn) + 0.2 * math.sin(3.1 * turn)
    return 1 + entity[Flicker.depth] * wave
end

function Flicker.tick(entity, dt)
    local before = entity[Flicker.time]
    local time = before + dt
    entity[Flicker.time] = time
    entity[Light.intensity] *= at(entity, time) / at(entity, before)
end

return Flicker
