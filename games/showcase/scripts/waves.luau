-- Waves: raises the cap of the world's `SwarmSpawner2D`s from `first` swarmers to `peak` over
-- `seconds`, faster as it goes, spawning a sixth of the cap a second, so kills are soon replaced.
-- Each spawner has its own kind of foe. They spawn by turns, a tick each, so that no kind takes the
-- places of all the foes that fall.
local Spawner = gg.component("SwarmSpawner2D")

local Waves = gg.declare("Waves", {
    first = 100,
    peak = 30000,
    seconds = 120,
    time = 0,
    turn = 0,
})

function Waves.tick(entity, dt)
    local time = entity[Waves.time] + dt
    entity[Waves.time] = time
    local share = math.min(time / entity[Waves.seconds], 1)
    local first = entity[Waves.first]
    local most = math.floor(first + (entity[Waves.peak] - first) * share * share)
    local spawners = gg.each("SwarmSpawner2D")
    local turn = entity[Waves.turn] % #spawners + 1
    entity[Waves.turn] = turn
    for number, spawner in spawners do
        spawner[Spawner.most] = most
        spawner[Spawner.rate] = if number == turn then 40 + most / 6 else 0
    end
end

return Waves
