-- A cannon: fires a bouncing ball every `every` seconds from its entity, at `speed` units a second
-- along `angle` degrees from across, swung by `swing` degrees either way, until `most` are out.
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

-- The balls' colors, taken in turn.
local COLORS = {
    vector.create(0.95, 0.45, 0.35, 1),
    vector.create(0.35, 0.75, 0.95, 1),
    vector.create(0.95, 0.85, 0.4, 1),
    vector.create(0.55, 0.9, 0.5, 1),
}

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
    gg.spawn({
        Transform = {
            translation = vector.create(from.x, from.y, 0.1),
            scale = vector.create(0.8, 0.8, 1),
        },
        Circle = { color = COLORS[fired % #COLORS + 1], thickness = 1, fade = 0.08 },
        RigidBody2D = {
            body_type = "Dynamic",
            velocity = vector.create(math.cos(radians) * speed, math.sin(radians) * speed, 0),
        },
        CircleCollider2D = { restitution = 0.75, friction = 0.2 },
    })
end

return Cannon
