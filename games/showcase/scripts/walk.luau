-- A walker: walks its character, a CharacterController3D's, by the game's actions, which the layer
-- shares, and jumps as `Jump` is pressed, if it's standing.
--
-- `Walk` goes across and up: right and forward of where the camera named `view` looks, by its
-- `Look`'s yaw, which the mouse and a pad's right stick turn (`orbit.luau`). The walker turns to
-- face the way it walks, the shorter way round, at `turn_speed` radians a second. Without such a
-- view, it walks right and forward of where it faces, and keeps facing so.
--
-- `heading` is the walk as the last tick read it, across in x and forward as -z. `jump` is a press
-- not yet taken.
local Character = gg.component("CharacterController3D")
local Transform = gg.component("Transform")
-- The engine's `Look`, which only the game registers: none where nothing registers it, as in the
-- player (`orbit.luau`).
local registered, handles = pcall(gg.component, "Look")
local Look = if registered then handles else nil

local Walk = gg.declare("Walk", {
    heading = vector.create(0, 0, 0),
    jump = false,
    jump_speed = 5,
    speed = 4,
    turn_speed = 10,
    view = "",
})

local forward = vector.create(0, 0, -1)

-- `angle` as a turn between -π and π.
local function wrapped(angle)
    return (angle + math.pi) % (2 * math.pi) - math.pi
end

function Walk.tick(entity, dt)
    local walk = gg.action.axis2("Walk")
    local heading = vector.create(walk.x, 0, -walk.y)
    entity[Walk.heading] = heading
    if gg.action.pressed("Jump") then
        entity[Walk.jump] = true
    end
    local rotation = entity[Transform.rotation]
    local view = if entity[Walk.view] ~= "" then gg.find(entity[Walk.view]) else nil
    local looked = Look ~= nil and view ~= nil and gg.has(view, "Look")
    local frame = if looked then gg.quat.from_rotation_y(view[Look.yaw]) else rotation
    local way = gg.quat.rotate(frame, heading)
    if looked and vector.magnitude(way) > 1e-4 then
        -- Its yaw and the way's, each a turn to the left from facing -Z.
        local ahead = gg.quat.rotate(rotation, forward)
        local facing = math.atan2(-ahead.x, -ahead.z)
        local wants = math.atan2(-way.x, -way.z)
        local most = entity[Walk.turn_speed] * dt
        local turn = math.clamp(wrapped(wants - facing), -most, most)
        entity[Transform.rotation] = gg.quat.from_rotation_y(facing + turn)
    end
    local across = way * entity[Walk.speed]
    local velocity = entity[Character.velocity]
    local up = velocity.y
    if entity[Walk.jump] then
        entity[Walk.jump] = false
        if entity[Character.grounded] then
            up = entity[Walk.jump_speed]
        end
    end
    entity[Character.velocity] = vector.create(across.x, up, across.z)
end

return Walk
