-- Pickup: something the nearest hero that's up takes by walking over it, of `kind`: "heart" (a heart back), "coin",
-- "key" (opens a locked door) or "container" (a heart more). It bobs as it lies there.
local Things = require("./things")
local Tuning = require("./tuning")

local Sprite = gg.component("Sprite")

local Pickup = gg.declare("Pickup", {
    kind = "coin",
    -- Seconds it has lain, which bob it and keep the hero from taking it as it drops.
    age = 0,
})

local SOUNDS = { heart = "heart", container = "heart", coin = "coin", key = "key" }

function Pickup.tick(entity, dt)
    local age = entity[Pickup.age] + dt
    entity[Pickup.age] = age
    -- Fades in as it drops.
    entity[Sprite.color] = vector.create(1, 1, 1, math.min(age * 4, 1))
    if age < 0.25 then
        return
    end
    local hero, distance = Things.hero_near(entity)
    if hero and distance < Tuning.hero.near then
        local kind = entity[Pickup.kind]
        gg.send(hero, "Picked", { kind = kind })
        gg.play_sound(SOUNDS[kind] or "coin")
        gg.despawn(entity)
    end
end

return Pickup
