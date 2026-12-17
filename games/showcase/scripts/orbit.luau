-- An orbit: puts its entity, a camera, round its `CameraFollow`'s target as its `Look` turns,
-- `distance` units from the follow's `aim`, behind the look's way. The mouse turns the look while
-- the cursor is grabbed, and so does a pad's right stick. The follow then places the camera there,
-- pulled in by walls, and turns it to the aim, so it looks the look's way.
--
-- The look turns nothing of its own (`turns: Nothing`), and the follow doesn't turn with its
-- target: the orbit's offset is in the world's axes.
local Follow = gg.component("CameraFollow")
-- The engine's `Look`, which only the game registers: none where nothing registers it, as in the
-- player, which runs the package's scripts without the game. No orbit's scene loads there.
local registered, handles = pcall(gg.component, "Look")
local Look = if registered then handles else nil

local Orbit = gg.declare("Orbit", {
    distance = 5,
})

local back = vector.create(0, 0, 1)

function Orbit.tick(entity)
    if Look == nil then
        return
    end
    local yaw = gg.quat.from_rotation_y(entity[Look.yaw])
    local turn = gg.quat.mul(yaw, gg.quat.from_rotation_x(entity[Look.pitch]))
    entity[Follow.offset] = entity[Follow.aim] + gg.quat.rotate(turn, back) * entity[Orbit.distance]
end

return Orbit
