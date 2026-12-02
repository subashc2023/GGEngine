-- Hero: walks by the `Move` action, swings its sword by `Attack`, and keeps the run's state: health
-- in half hearts, coins and keys. It shows them on the HUD (`ui/hud.ui`).
--
-- Other scripts tell it what happened by events, because only this script reaches its fields:
-- `Hurt` from a foe's touch, `Picked` from a pickup, `AtDoor` from a locked door, and `Descend` from
-- the stairs. A floor's stairs carry its health, coins and keys to the next floor, as the save
-- `hero`, which a hero of that `floor` takes.
local Tuning = require("./tuning")

local Transform = gg.component("Transform")
local Mover = gg.component("CharacterController2D")
local Flip = gg.component("Flipbook")
local Sprite = gg.component("Sprite")
local Shake = gg.component("CameraShake")

local Hero = gg.declare("Hero", {
    -- The floor it's on, which takes the save the floor above left for it.
    floor = 1,
    facing = "down",
    -- What the flipbook shows: "stand", "walk" or "swing".
    pose = "stand",
    health = Tuning.hero.health,
    most = Tuning.hero.health,
    coins = 0,
    keys = 0,
    -- Seconds of the swing left, and before the next.
    swing = 0,
    cooldown = 0,
    -- Seconds it can't be hurt.
    safe = 0,
    knock = vector.create(0, 0, 0),
    dead = false,
    -- Set once it has left the floor, so it leaves once.
    leaving = false,
})

-- Each facing's way, its row of the hero's sheet, and the turn of a slash, whose art points right.
local FACINGS = {
    down = { way = vector.create(0, -1, 0), row = 0, turn = -math.pi / 2 },
    up = { way = vector.create(0, 1, 0), row = 1, turn = math.pi / 2 },
    right = { way = vector.create(1, 0, 0), row = 2, turn = 0 },
    left = { way = vector.create(-1, 0, 0), row = 3, turn = math.pi },
}

local HEARTS = { "heart1", "heart2", "heart3", "heart4", "heart5" }

local function facing_of(steer, was)
    if math.abs(steer.x) < 0.2 and math.abs(steer.y) < 0.2 then
        return was
    end
    if math.abs(steer.x) > math.abs(steer.y) then
        return if steer.x > 0 then "right" else "left"
    end
    return if steer.y > 0 then "up" else "down"
end

-- Sets the flipbook to `pose` facing `facing`, from its first frame if either changed.
local function show(entity, pose, facing)
    local row = FACINGS[facing].row
    local first = row * 6 + (if pose == "swing" then 4 else 0)
    if entity[Flip.first] ~= first or entity[Hero.pose] ~= pose then
        entity[Flip.first] = first
        entity[Flip.time] = 0
        entity[Hero.pose] = pose
    end
    entity[Flip.frames] = if pose == "swing" then 2 else 4
    entity[Flip.rate] = if pose == "swing" then 2 / Tuning.hero.swing elseif pose == "walk" then 8 else 0
end

local function hud(entity)
    local health, most = entity[Hero.health], entity[Hero.most]
    for i, node in HEARTS do
        gg.ui.set_visible("hud", node, most >= i * 2)
        local left = health - (i - 1) * 2
        local image = if left >= 2
            then "textures/hud/heart_full.png"
            elseif left == 1 then "textures/hud/heart_half.png"
            else "textures/hud/heart_empty.png"
        gg.ui.set_image("hud", node, image)
    end
    gg.ui.set_text("hud", "keys", `{entity[Hero.keys]}`)
    gg.ui.set_text("hud", "coins", `{entity[Hero.coins]}`)
    gg.ui.set_text("hud", "floor", `FLOOR {entity[Hero.floor]}`)
    gg.ui.set_visible("hud", "over", entity[Hero.dead])
end

local function swing(entity)
    local facing = FACINGS[entity[Hero.facing]]
    local at = entity[Transform.translation]
    local middle = at + facing.way * Tuning.hero.reach
    entity[Hero.swing] = Tuning.hero.swing
    entity[Hero.cooldown] = Tuning.hero.cooldown
    gg.play_sound("swing", entity)
    gg.spawn({
        Transform = {
            translation = vector.create(middle.x, middle.y, 0.4),
            rotation = gg.quat.from_rotation_z(facing.turn),
        },
    }, { prefab = "prefabs/slash.prefab" })
    for _, foe in gg.each("Foe") do
        local d = foe[Transform.translation] - middle
        if vector.magnitude(vector.create(d.x, d.y, 0)) < Tuning.hero.width then
            gg.send(foe, "Hit", { from = at, damage = 1 })
        end
    end
end

function Hero.added(entity)
    local saved = gg.load("hero")
    if saved and saved.floor == entity[Hero.floor] then
        entity[Hero.most] = saved.most
        entity[Hero.health] = saved.health
        entity[Hero.coins] = saved.coins
        entity[Hero.keys] = saved.keys
    end
    gg.play_music("dungeon", 1)
end

function Hero.tick(entity, dt)
    hud(entity)
    entity[Hero.safe] = math.max(entity[Hero.safe] - dt, 0)
    entity[Hero.swing] = math.max(entity[Hero.swing] - dt, 0)
    entity[Hero.cooldown] = math.max(entity[Hero.cooldown] - dt, 0)
    -- Flickers while it can't be hurt.
    local flicker = entity[Hero.safe] > 0 and (entity[Hero.safe] * 16) % 2 < 1
    entity[Sprite.color] = vector.create(1, 1, 1, if flicker then 0.35 else 1)

    local knock = entity[Hero.knock] * Tuning.hit.kept
    entity[Hero.knock] = knock
    if entity[Hero.dead] then
        entity[Mover.velocity] = knock
        entity[Flip.rate] = 0
        return
    end

    local steer = gg.action.axis2("Move")
    local facing = if entity[Hero.swing] > 0 then entity[Hero.facing] else facing_of(steer, entity[Hero.facing])
    entity[Hero.facing] = facing
    if gg.action.pressed("Attack") and entity[Hero.cooldown] == 0 then
        swing(entity)
    end
    local speed = Tuning.hero.speed * (if entity[Hero.swing] > 0 then Tuning.hero.swinging else 1)
    entity[Mover.velocity] = steer * speed + knock

    local moving = vector.magnitude(steer) > 0.1
    show(entity, if entity[Hero.swing] > 0 then "swing" elseif moving then "walk" else "stand", facing)
end

function Hero.received(entity, name, event)
    if name == "Hurt" then
        if entity[Hero.safe] > 0 or entity[Hero.dead] then
            return
        end
        local at = entity[Transform.translation]
        local away = at - event.from
        away = vector.create(away.x, away.y, 0)
        if vector.magnitude(away) > 0.001 then
            entity[Hero.knock] = vector.normalize(away) * Tuning.hero.knock
        end
        entity[Hero.health] = math.max(entity[Hero.health] - event.damage, 0)
        entity[Hero.safe] = Tuning.hero.safe
        gg.play_sound("hurt", entity)
        local camera = gg.find("Camera")
        if camera then
            camera[Shake.trauma] = 0.6
        end
        gg.set_time_scale(Tuning.stop.scale)
        gg.send(entity, "Resume", nil, { after = Tuning.stop.length })
        if entity[Hero.health] == 0 then
            entity[Hero.dead] = true
            gg.play_music(nil, 1)
            gg.send(entity, "Restart", nil, { after = 2.5 })
        end
    elseif name == "Resume" then
        gg.set_time_scale(1)
    elseif name == "Restart" then
        gg.save("hero", {})
        gg.change_scene("scenes/floor1.ron")
    elseif name == "Picked" then
        local kind = event.kind
        if kind == "heart" then
            entity[Hero.health] = math.min(entity[Hero.health] + 2, entity[Hero.most])
        elseif kind == "container" then
            entity[Hero.most] = math.min(entity[Hero.most] + 2, Tuning.hero.most)
            entity[Hero.health] = entity[Hero.most]
        elseif kind == "coin" then
            entity[Hero.coins] += 1
        elseif kind == "key" then
            entity[Hero.keys] += 1
        end
    elseif name == "AtDoor" then
        if entity[Hero.keys] > 0 and gg.alive(event.door) then
            entity[Hero.keys] -= 1
            gg.send(event.door, "Open")
        end
    elseif name == "Descend" then
        if entity[Hero.leaving] or entity[Hero.dead] then
            return
        end
        entity[Hero.leaving] = true
        gg.save("hero", {
            floor = entity[Hero.floor] + 1,
            most = entity[Hero.most],
            health = entity[Hero.health],
            coins = entity[Hero.coins],
            keys = entity[Hero.keys],
        })
        gg.play_sound("stairs")
        gg.change_scene(event.to)
    end
end

return Hero
