-- A mortar: lobs a shell every `every` seconds from its entity, at `speed` units a second along
-- `angle` degrees from across, swung by `swing` degrees either way, until `most` are out. Its barrel,
-- at `aim` degrees, turns toward the next shot.
local Transform = gg.component("Transform")

local Mortar = gg.declare("Mortar", {
    every = 1.2,
    speed = 12,
    angle = 55,
    swing = 12,
    most = 40,
    fired = 0,
    wait = 0,
    aim = 90,
})

local PUFF = "prefabs/artillery_puff.prefab"
-- Degrees a second the barrel turns, and how far from its breech its mouth is.
local TURN, MOUTH = 90, 1.45

-- The next shot's angle. It sweeps back and forth, so the craters spread.
local function next_angle(entity)
    local sweep = math.sin(entity[Mortar.fired] * 1.3)
    return entity[Mortar.angle] + sweep * entity[Mortar.swing]
end

function Mortar.tick(entity, dt)
    local spent = entity[Mortar.fired] >= entity[Mortar.most]
    local aim = entity[Mortar.aim]
    if not spent then
        aim += math.clamp(next_angle(entity) - aim, -TURN * dt, TURN * dt)
    end
    local wait = entity[Mortar.wait] - dt
    local fire = wait <= 0 and not spent
    if fire then
        aim = next_angle(entity)
        wait += entity[Mortar.every]
    end
    entity[Mortar.aim] = aim
    entity[Mortar.wait] = wait
    entity[Transform.rotation] = gg.quat.from_rotation_z(math.rad(aim))
    if not fire then
        return
    end
    entity[Mortar.fired] += 1
    local radians = math.rad(aim)
    local speed = entity[Mortar.speed]
    local from = entity[Transform.translation]
    local out = vector.create(math.cos(radians), math.sin(radians), 0)
    gg.spawn({
        Transform = {
            translation = vector.create(from.x, from.y, 0.1),
            scale = vector.create(0.35, 0.35, 1),
        },
        Circle = { color = vector.create(2.4, 2.0, 1.2, 1), thickness = 1, fade = 0.05 },
        RigidBody2D = {
            body_type = "Dynamic",
            continuous_collision = true,
            velocity = out * speed,
        },
        CircleCollider2D = {},
        Shell = {},
    })
    gg.spawn({
        Transform = { translation = vector.create(from.x + out.x * MOUTH, from.y + out.y * MOUTH, 0.35) },
    }, { prefab = PUFF })
end

return Mortar
