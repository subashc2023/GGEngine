-- Waves: raises its entity's SwarmSpawner2D's cap from `first` swarmers to `peak` over `seconds`,
-- faster as it goes, spawning a sixth of the cap a second, so kills are soon replaced.
local Spawner = gg.component("SwarmSpawner2D")

local Waves = gg.declare("Waves", {
    first = 100,
    peak = 30000,
    seconds = 120,
    time = 0,
})

function Waves.tick(entity, dt)
    local time = entity[Waves.time] + dt
    entity[Waves.time] = time
    local share = math.min(time / entity[Waves.seconds], 1)
    local first = entity[Waves.first]
    local most = math.floor(first + (entity[Waves.peak] - first) * share * share)
    entity[Spawner.most] = most
    entity[Spawner.rate] = 40 + most / 6
end

return Waves
