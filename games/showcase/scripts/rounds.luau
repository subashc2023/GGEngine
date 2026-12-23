-- A walker's rounds over flat ground: from `a` to `b`, `c` and `d` and back the same way, standing
-- `pause` seconds at each end. `speed` is in metres a second. A `Gait` beside it has its character
-- walk and face the way it goes.
local Transform = gg.component("Transform")

local Rounds = gg.declare("Rounds", {
    a = vector.create(0, 0, 0),
    b = vector.create(0, 0, 0),
    c = vector.create(0, 0, 0),
    d = vector.create(0, 0, 0),
    speed = 0.8,
    pause = 2,
    next = 1,
    back = false,
    wait = 0,
})

local function stop(entity, index)
    if index == 0 then
        return entity[Rounds.a]
    elseif index == 1 then
        return entity[Rounds.b]
    elseif index == 2 then
        return entity[Rounds.c]
    end
    return entity[Rounds.d]
end

function Rounds.tick(entity, dt)
    local wait = entity[Rounds.wait]
    if wait > 0 then
        entity[Rounds.wait] = wait - dt
        return
    end
    local next = entity[Rounds.next]
    local at = entity[Transform.translation]
    local way = stop(entity, next) - at
    local left = vector.magnitude(way)
    local step = entity[Rounds.speed] * dt
    if left > step then
        entity[Transform.translation] = at + way * (step / left)
        return
    end
    entity[Transform.translation] = stop(entity, next)
    local back = entity[Rounds.back]
    if next == 0 or next == 3 then
        back = next == 3
        entity[Rounds.back] = back
        entity[Rounds.wait] = entity[Rounds.pause]
    end
    entity[Rounds.next] = if back then next - 1 else next + 1
end

return Rounds
