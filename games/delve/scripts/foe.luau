-- Foe: a monster of `kind`, one of `tuning.luau`'s foes. Each kind walks by its own brain below,
-- after the nearest hero that's up, hurts each hero it touches, and takes a hit from a hero's sword
-- (`Hit`), flashing and knocked back. At no health it dies in a puff of smoke and may leave a heart or a coin.
--
-- A new kind is a row in `tuning.luau`'s foes, a brain here, and a prefab like `prefabs/slime.prefab`.
local Things = require("./things")
local Tuning = require("./tuning")

local Transform = gg.component("Transform")
local Mover = gg.component("CharacterController2D")
local Flip = gg.component("Flipbook")
local Sprite = gg.component("Sprite")

local Foe = gg.declare("Foe", {
    kind = "slime",
    -- Hits left; the kind's at its first tick.
    health = 0,
    -- Seconds it flashes and can't be hit.
    hurt = 0,
    knock = vector.create(0, 0, 0),
    -- Seconds till its brain chooses again, and the way it chose.
    timer = 0,
    heading = vector.create(0, 0, 0),
})

local HERO_RADIUS = Tuning.hero.radius

-- A unit vector at a random angle.
local function any_way()
    local angle = math.random() * 2 * math.pi
    return vector.create(math.cos(angle), math.sin(angle), 0)
end

-- The flat way from `from` to `to`, of length 1, and the distance. With no `to`, no way and no end.
local function toward(from, to)
    if not to then
        return vector.create(0, 0, 0), math.huge
    end
    local d = vector.create(to.x - from.x, to.y - from.y, 0)
    local distance = vector.magnitude(d)
    if distance < 0.001 then
        return vector.create(0, 0, 0), distance
    end
    return d / distance, distance
end

-- Each kind's brain: given the foe, where it is and where the hero is (nil if none), it sets the
-- foe's heading, which its speed scales, and its timer.
local BRAINS = {
    -- Hops: a short hop toward the hero, or anywhere, then a rest.
    slime = function(entity, at, hero)
        if entity[Foe.timer] > 0 then
            return
        end
        if vector.magnitude(entity[Foe.heading]) > 0 then
            entity[Foe.heading] = vector.create(0, 0, 0)
            entity[Foe.timer] = 0.5 + math.random() * 0.5
            entity[Flip.rate] = 4
            return
        end
        local way, distance = toward(at, hero)
        entity[Foe.heading] = if distance < Tuning.sight then way else any_way()
        entity[Foe.timer] = 0.4
        entity[Flip.rate] = 12
    end,
    -- Flutters: toward the hero, never straight, choosing again a few times a second.
    bat = function(entity, at, hero)
        if entity[Foe.timer] > 0 then
            return
        end
        local way, distance = toward(at, hero)
        local chase = if distance < Tuning.sight then way else vector.create(0, 0, 0)
        local heading = chase + any_way() * 0.9
        entity[Foe.heading] = if vector.magnitude(heading) > 0.01 then vector.normalize(heading) else any_way()
        entity[Foe.timer] = 0.2 + math.random() * 0.3
    end,
    -- Marches at the hero it sees, and stands still otherwise.
    skeleton = function(entity, at, hero)
        local way, distance = toward(at, hero)
        if distance < Tuning.sight then
            entity[Foe.heading] = way
            entity[Flip.rate] = 6
        else
            entity[Foe.heading] = vector.create(0, 0, 0)
            entity[Flip.rate] = 0
        end
    end,
}

local function die(entity, at)
    local kind = Tuning.foes[entity[Foe.kind]]
    gg.play_sound("die", at)
    gg.spawn({ Transform = { translation = vector.create(at.x, at.y, 0.45) } }, { prefab = "prefabs/puff.prefab" })
    if kind and math.random() < kind.drop then
        local prefab = if math.random() < Tuning.drops.heart then "prefabs/heart.prefab" else "prefabs/coin.prefab"
        gg.spawn({ Transform = { translation = vector.create(at.x, at.y, 0.1) } }, { prefab = prefab })
    end
    gg.despawn(entity)
end

function Foe.added(entity)
    local kind = Tuning.foes[entity[Foe.kind]]
    if not kind then
        print(`Foe {entity} is of kind "{entity[Foe.kind]}", which tuning.luau's foes lack`)
        return
    end
    if entity[Foe.health] == 0 then
        entity[Foe.health] = kind.health
    end
    entity[Flip.first] = kind.row * 4
    entity[Foe.timer] = math.random() * 0.5
end

function Foe.tick(entity, dt)
    local kind = Tuning.foes[entity[Foe.kind]]
    if not kind then
        return
    end
    local at = entity[Transform.translation]
    local hero = Things.hero_near(entity)
    local hero_at = if hero then hero[Transform.translation] else nil

    entity[Foe.timer] = math.max(entity[Foe.timer] - dt, 0)
    local hurt = math.max(entity[Foe.hurt] - dt, 0)
    entity[Foe.hurt] = hurt
    entity[Sprite.color] = if hurt > 0 and (hurt * 24) % 2 < 1
        then vector.create(1, 0.35, 0.35, 1)
        else vector.create(1, 1, 1, 1)

    BRAINS[entity[Foe.kind]](entity, at, hero_at)
    local knock = entity[Foe.knock] * Tuning.hit.kept
    entity[Foe.knock] = knock
    local speed = if hurt > 0 then 0 else kind.speed
    entity[Mover.velocity] = entity[Foe.heading] * speed + knock

    for _, touched in gg.each("Hero") do
        local _, distance = toward(at, touched[Transform.translation])
        if distance < kind.radius + HERO_RADIUS + 0.08 then
            gg.send(touched, "Hurt", { from = at, damage = kind.damage })
        end
    end
end

function Foe.received(entity, name, event)
    if name ~= "Hit" or entity[Foe.hurt] > 0 then
        return
    end
    local at = entity[Transform.translation]
    local away = toward(event.from, at)
    entity[Foe.knock] = away * Tuning.hit.knock
    entity[Foe.hurt] = Tuning.hit.hurt
    entity[Foe.health] -= event.damage
    gg.play_sound("hit", at)
    if event.by and gg.alive(event.by) then
        Things.shake(event.by, 0.25)
    end
    if entity[Foe.health] <= 0 then
        die(entity, at)
    end
end

return Foe
