-- An orbit: puts its entity, a camera, round its `CameraFollow`'s target as its `Look` turns,
-- `distance` units from the follow's `aim`, behind the look's way. The mouse turns the look while
-- the cursor is grabbed, and so does a pad's right stick. The follow then places the camera there,
-- pulled in by walls, and turns it to the aim, so it looks the look's way.
--
-- The look turns nothing of its own (`turns: Nothing`), and the follow doesn't turn with its
-- target: the orbit's offset is in the world's axes.
local Follow = gg.component("CameraFollow")
local Look = gg.component("Look")

local Orbit = gg.declare("Orbit", {
    distance = 5,
})

local back = vector.create(0, 0, 1)

function Orbit.tick(entity)
    local yaw = gg.quat.from_rotation_y(entity[Look.yaw])
    local turn = gg.quat.mul(yaw, gg.quat.from_rotation_x(entity[Look.pitch]))
    entity[Follow.offset] = entity[Follow.aim] + gg.quat.rotate(turn, back) * entity[Orbit.distance]
end

return Orbit
