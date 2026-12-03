-- A stroll: walks its entity to and fro along `way`, in its parent's space, from where it starts to
-- `way` past it and back, `speed` units a second, and mirrors its X scale to face the way it walks,
-- as a sprite drawn facing right turns. `along` is how far from its start it is, and `back` whether
-- it's walking back.
local Transform = gg.component("Transform")

local Stroll = gg.declare("Stroll", {
    way = vector.create(0, 0, 0),
    speed = 1,
    along = 0,
    back = false,
})

function Stroll.tick(entity, dt)
    local way = entity[Stroll.way]
    local length = vector.magnitude(way)
    if not (length > 0 and length < math.huge) then
        return
    end
    local before = entity[Stroll.along]
    local back = entity[Stroll.back]
    local step = entity[Stroll.speed] * dt
    local after = if back then before - step else before + step
    if after >= length then
        after = length
        back = true
    elseif after <= 0 then
        after = 0
        back = false
    end
    entity[Stroll.along] = after
    entity[Stroll.back] = back
    entity[Transform.translation] = entity[Transform.translation] + way * ((after - before) / length)
    local scale = entity[Transform.scale]
    local facing = if back then -1 else 1
    entity[Transform.scale] = vector.create(math.abs(scale.x) * facing, scale.y, scale.z)
end

return Stroll
