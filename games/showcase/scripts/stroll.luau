-- A stroll: walks its entity along `way` and then along `turn`, in its parent's space, rests at the end for `rest` seconds, and
-- walks back. `along` is how far from its start it is, `back` whether it's walking back, and `rested` how long it still
-- stands. Its `Gait` steps and turns as it goes.
local Transform = gg.component("Transform")

local Stroll = gg.declare("Stroll", {
    way = vector.create(0, 0, 0),
    turn = vector.create(0, 0, 0),
    speed = 1,
    rest = 0,
    along = 0,
    back = false,
    rested = 0,
})

-- How far along `way` and `turn` the place `along` metres from the start is.
local function place(way, turn, first, second, along)
    local on = if first > 0 then way * math.min(along / first, 1) else vector.zero
    return if second > 0 and along > first then on + turn * ((along - first) / second) else on
end

function Stroll.tick(entity, dt)
    if entity[Stroll.rested] > 0 then
        entity[Stroll.rested] = math.max(entity[Stroll.rested] - dt, 0)
        return
    end
    local way, turn = entity[Stroll.way], entity[Stroll.turn]
    local first, second = vector.magnitude(way), vector.magnitude(turn)
    local whole = first + second
    if not (whole > 0 and whole < math.huge) then
        return
    end
    local before = entity[Stroll.along]
    local step = entity[Stroll.speed] * dt
    local after = math.clamp(if entity[Stroll.back] then before - step else before + step, 0, whole)
    if after == whole or after == 0 then
        entity[Stroll.back] = after == whole
        entity[Stroll.rested] = entity[Stroll.rest]
    end
    entity[Stroll.along] = after
    entity[Transform.translation] = entity[Transform.translation]
        + place(way, turn, first, second, after)
        - place(way, turn, first, second, before)
end

return Stroll
