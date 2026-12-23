-- A clock's hand, or a wheel of its works: turns clockwise by `speed` degrees a second. Its angle is
-- in the world, so a rewind turns it back.
local Transform = gg.component("Transform")

local ClockHand = gg.declare("ClockHand", { speed = 36, angle = 0 })

function ClockHand.tick(entity, dt)
    local angle = (entity[ClockHand.angle] + entity[ClockHand.speed] * dt) % 360
    entity[ClockHand.angle] = angle
    entity[Transform.rotation] = gg.quat.from_rotation_z(math.rad(-angle))
end

return ClockHand
