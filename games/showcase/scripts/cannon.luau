-- A cannon: fires a bouncing gear every `every` seconds from its entity, at `speed` units a second
-- along `angle` degrees from across, swung by `swing` degrees either way, until `most` are out. Its
-- barrel points the way of its last shot.
local Transform = gg.component("Transform")

local Cannon = gg.declare("Cannon", {
    every = 0.5,
    speed = 14,
    angle = 60,
    swing = 25,
    most = 30,
    fired = 0,
    wait = 0,
})

-- A gear (`prefabs/rewind_gear.prefab`) of one of four colors, taken in turn.
local GEAR = "prefabs/rewind_gear.prefab"

function Cannon.tick(entity, dt)
    local wait = entity[Cannon.wait] - dt
    if wait > 0 or entity[Cannon.fired] >= entity[Cannon.most] then
        entity[Cannon.wait] = wait
        return
    end
    entity[Cannon.wait] = wait + entity[Cannon.every]
    local fired = entity[Cannon.fired]
    entity[Cannon.fired] = fired + 1
    -- Sweeps back and forth, so the balls fan out.
    local sweep = math.sin(fired * 0.7)
    local radians = math.rad(entity[Cannon.angle] + sweep * entity[Cannon.swing])
    local speed = entity[Cannon.speed]
    local from = entity[Transform.translation]
    entity[Transform.rotation] = gg.quat.from_rotation_z(radians)
    -- The circle doesn't show: it's the ball the scene counts, and the gear is drawn over it.
    gg.spawn({
        Transform = {
            translation = vector.create(from.x, from.y, 0.1),
            scale = vector.create(0.8, 0.8, 1),
        },
        Circle = { color = vector.create(0, 0, 0, 0), thickness = 1, fade = 0.08 },
        Flipbook = { columns = 4, first = fired % 4, rate = 0 },
        RigidBody2D = {
            body_type = "Dynamic",
            velocity = vector.create(math.cos(radians) * speed, math.sin(radians) * speed, 0),
        },
        CircleCollider2D = { restitution = 0.75, friction = 0.2 },
    }, { prefab = GEAR })
end

return Cannon
