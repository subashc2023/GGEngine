-- A walker: walks its character, a CharacterController3D's, by the game's actions, which the layer
-- shares: forward along -Z as `Walk` goes up, turning about Y as it goes across; and jumps as `Jump`
-- is pressed, if it's standing. `heading` is the walk as the last tick read it, across in x and
-- forward as -z. `jump` is a press not yet taken.
local Transform = gg.component("Transform")
local Character = gg.component("CharacterController3D")

local Walk = gg.declare("Walk", {
    heading = vector.create(0, 0, 0),
    jump = false,
    jump_speed = 5,
    speed = 4,
    turn_speed = 2.5,
})

local forward = vector.create(0, 0, -1)

function Walk.tick(entity, dt)
    local walk = gg.action.axis2("Walk")
    local heading = vector.create(walk.x, 0, -walk.y)
    entity[Walk.heading] = heading
    if gg.action.pressed("Jump") then
        entity[Walk.jump] = true
    end
    local turn = gg.quat.from_rotation_y(-heading.x * entity[Walk.turn_speed] * dt)
    -- A unit again, as each product of two rounds a little off one.
    local turned = vector.normalize(gg.quat.mul(turn, entity[Transform.rotation]))
    entity[Transform.rotation] = turned
    local across = gg.quat.rotate(turned, forward) * (-heading.z * entity[Walk.speed])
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
