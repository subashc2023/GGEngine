-- A mortar: lobs a shell every `every` seconds from its entity, at `speed` units a second along
-- `angle` degrees from across, swung by `swing` degrees either way, until `most` are out.
local Transform = gg.component("Transform")

local Mortar = gg.declare("Mortar", {
    every = 1.2,
    speed = 12,
    angle = 55,
    swing = 12,
    most = 40,
    fired = 0,
    wait = 0,
})

function Mortar.tick(entity, dt)
    local wait = entity[Mortar.wait] - dt
    if wait > 0 or entity[Mortar.fired] >= entity[Mortar.most] then
        entity[Mortar.wait] = wait
        return
    end
    entity[Mortar.wait] = wait + entity[Mortar.every]
    local fired = entity[Mortar.fired]
    entity[Mortar.fired] = fired + 1
    -- Sweeps back and forth, so the craters spread.
    local sweep = math.sin(fired * 1.3)
    local radians = math.rad(entity[Mortar.angle] + sweep * entity[Mortar.swing])
    local speed = entity[Mortar.speed]
    local from = entity[Transform.translation]
    gg.spawn({
        Transform = {
            translation = vector.create(from.x, from.y, 0.1),
            scale = vector.create(0.35, 0.35, 1),
        },
        Circle = { color = vector.create(0.95, 0.9, 0.75, 1), thickness = 1, fade = 0.05 },
        RigidBody2D = {
            body_type = "Dynamic",
            continuous_collision = true,
            velocity = vector.create(math.cos(radians) * speed, math.sin(radians) * speed, 0),
        },
        CircleCollider2D = {},
        Shell = {},
    })
end

return Mortar
