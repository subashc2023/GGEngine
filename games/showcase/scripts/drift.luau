-- A drift: sways its entity slowly round `home`, as far as `sway` either way along each axis,
-- facing `look` all the while, as a camera or a light does behind a title. In each `period` seconds
-- it sways once along Z, twice along X and three times along Y, so it seldom passes the same way,
-- and each period ends where the next begins. `time` keeps the seconds since the period began.
local Transform = gg.component("Transform")

local Drift = gg.declare("Drift", {
    home = vector.create(0, 0, 0),
    look = vector.create(0, 0, 0),
    period = 120,
    sway = vector.create(0, 0, 0),
    time = 0,
})

-- The turn, upright, that faces an entity's -Z along `way`.
local function facing(way)
    local yaw = math.atan2(-way.x, -way.z)
    local pitch = math.atan2(way.y, math.sqrt(way.x * way.x + way.z * way.z))
    return gg.quat.mul(gg.quat.from_rotation_y(yaw), gg.quat.from_rotation_x(pitch))
end

function Drift.tick(entity, dt)
    local period = math.max(entity[Drift.period], 1)
    local time = (entity[Drift.time] + dt) % period
    entity[Drift.time] = time
    local turn = 2 * math.pi * time / period
    local swayed = vector.create(math.sin(2 * turn), math.sin(3 * turn), math.sin(turn))
    local at = entity[Drift.home] + entity[Drift.sway] * swayed
    entity[Transform.translation] = at
    entity[Transform.rotation] = vector.normalize(facing(entity[Drift.look] - at))
end

return Drift
