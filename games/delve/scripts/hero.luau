-- Hero: walks by its player's `Move` action, swings its sword by `Attack`, and keeps that player's
-- state: health in half hearts, coins and keys. Each player's run shows its own hero on the HUD
-- (`ui/hud.ui`), through `gg.ui.of`.
--
-- Player 0's hero is the floor's. In a session, player 1 joins by pressing `Attack`: its hero
-- comes in beside player 0's, with a camera of its own (`Owner.player` 1), which player 1's run
-- sees through. A hero whose health runs out is downed (`downed.luau`) until its partner brings it
-- back (`Revived`). Once every hero is down, the run starts over at floor 1.
--
-- Other scripts tell a hero what happened by events, because only this script reaches its fields:
-- `Hurt` from a foe's touch, `Picked` from a pickup, `AtDoor` from a locked door, and `Descend` from
-- the stairs. A floor's stairs carry each hero's health, coins and keys to the next floor, as the
-- save `hero<player>`, which that player's hero of that `floor` takes.
local Things = require("./things")
local Tuning = require("./tuning")

local Transform = gg.component("Transform")
local Mover = gg.component("CharacterController2D")
local Flip = gg.component("Flipbook")
local Sprite = gg.component("Sprite")
local Follow = gg.component("CameraFollow")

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
    -- Set once it has left the floor, so it leaves once.
    leaving = false,
})

-- How many players a session has: the host, 0, and the joiner, 1.
local PLAYERS = 2

-- Each player's hero's color, so the two tell apart.
local TINTS = {
    [0] = vector.create(1, 1, 1, 1),
    [1] = vector.create(0.65, 0.85, 1, 1),
}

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

-- Shows `entity`'s state on its own player's HUD.
local function hud(entity)
    local ui = gg.ui.of(Things.player_of(entity))
    local health, most = entity[Hero.health], entity[Hero.most]
    for i, node in HEARTS do
        ui.set_visible("hud", node, most >= i * 2)
        local left = health - (i - 1) * 2
        local image = if left >= 2
            then "textures/hud/heart_full.png"
            elseif left == 1 then "textures/hud/heart_half.png"
            else "textures/hud/heart_empty.png"
        ui.set_image("hud", node, image)
    end
    ui.set_visible("hud", "status", true)
    ui.set_visible("hud", "join", false)
    ui.set_text("hud", "keys", `{entity[Hero.keys]}`)
    ui.set_text("hud", "coins", `{entity[Hero.coins]}`)
    ui.set_text("hud", "floor", `FLOOR {entity[Hero.floor]}`)
    local anyone_up = Things.any_up()
    ui.set_visible("hud", "down", not Things.up(entity) and anyone_up)
    ui.set_visible("hud", "over", not anyone_up)
end

-- What a floor's stairs carry of `entity` to floor `floor`.
local function carried(entity, floor)
    return {
        floor = floor,
        most = entity[Hero.most],
        health = if Things.up(entity) then entity[Hero.health] else Tuning.revive.health,
        coins = entity[Hero.coins],
        keys = entity[Hero.keys],
    }
end

-- Brings in player `player`'s hero beside `leader`, on its floor, with a camera that follows it
-- and that player's run sees through.
local function join(leader, player)
    local at = leader[Transform.translation]
    local hero = gg.spawn({
        Transform = { translation = vector.create(at.x + 0.6, at.y, at.z) },
        Owner = { player = player },
        Hero = { floor = leader[Hero.floor] },
    }, { prefab = "prefabs/hero.prefab" })
    local camera = gg.spawn({
        Transform = { translation = vector.create(at.x + 0.6, at.y, 10) },
        Owner = { player = player },
    }, { prefab = "prefabs/camera.prefab" })
    camera[Follow.target] = hero
    return hero
end

-- Player 0's hero shows the players without a hero how to join, and brings in those who press
-- `Attack`.
local function joining(leader)
    for player = 1, PLAYERS - 1 do
        if not Things.hero_of(player) then
            if gg.action.pressed("Attack", player) then
                join(leader, player)
                gg.play_sound("key", leader)
            else
                local ui = gg.ui.of(player)
                ui.set_visible("hud", "status", false)
                ui.set_visible("hud", "join", true)
            end
        end
    end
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
            gg.send(foe, "Hit", { from = at, damage = 1, by = entity })
        end
    end
end

function Hero.added(entity)
    local player = Things.player_of(entity)
    local saved = gg.load(`hero{player}`)
    if saved and saved.floor == entity[Hero.floor] then
        entity[Hero.most] = saved.most
        entity[Hero.health] = saved.health
        entity[Hero.coins] = saved.coins
        entity[Hero.keys] = saved.keys
    end
    if player ~= 0 then
        return
    end
    gg.play_music("dungeon", 1)
    -- The players who came down the stairs with player 0 come in again.
    for other = 1, PLAYERS - 1 do
        local theirs = gg.load(`hero{other}`)
        if theirs and theirs.floor == entity[Hero.floor] and not Things.hero_of(other) then
            join(entity, other)
        end
    end
end

function Hero.tick(entity, dt)
    local player = Things.player_of(entity)
    if player == 0 then
        joining(entity)
    end
    hud(entity)
    entity[Hero.safe] = math.max(entity[Hero.safe] - dt, 0)
    entity[Hero.swing] = math.max(entity[Hero.swing] - dt, 0)
    entity[Hero.cooldown] = math.max(entity[Hero.cooldown] - dt, 0)
    local tint = TINTS[player] or TINTS[0]
    -- Flickers while it can't be hurt, and greys while it's down.
    local flicker = entity[Hero.safe] > 0 and (entity[Hero.safe] * 16) % 2 < 1
    local up = Things.up(entity)
    entity[Sprite.color] = if not up
        then vector.create(0.45, 0.45, 0.55, 0.85)
        else vector.create(tint.x, tint.y, tint.z, if flicker then 0.35 else 1)

    local knock = entity[Hero.knock] * Tuning.hit.kept
    entity[Hero.knock] = knock
    if not up then
        entity[Mover.velocity] = knock
        entity[Flip.rate] = 0
        return
    end

    local steer = gg.action.axis2("Move", player)
    local facing = if entity[Hero.swing] > 0 then entity[Hero.facing] else facing_of(steer, entity[Hero.facing])
    entity[Hero.facing] = facing
    if gg.action.pressed("Attack", player) and entity[Hero.cooldown] == 0 then
        swing(entity)
    end
    local speed = Tuning.hero.speed * (if entity[Hero.swing] > 0 then Tuning.hero.swinging else 1)
    entity[Mover.velocity] = steer * speed + knock

    local moving = vector.magnitude(steer) > 0.1
    show(entity, if entity[Hero.swing] > 0 then "swing" elseif moving then "walk" else "stand", facing)
end

function Hero.received(entity, name, event)
    if name == "Hurt" then
        if entity[Hero.safe] > 0 or not Things.up(entity) then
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
        Things.shake(entity, 0.6)
        gg.set_time_scale(Tuning.stop.scale)
        gg.send(entity, "Resume", nil, { after = Tuning.stop.length })
        if entity[Hero.health] == 0 then
            gg.add(entity, "Downed")
            if not Things.any_up() then
                gg.play_music(nil, 1)
                gg.send(entity, "Restart", nil, { after = 2.5 })
            end
        end
    elseif name == "Revived" then
        entity[Hero.health] = Tuning.revive.health
        entity[Hero.safe] = Tuning.hero.safe
        gg.play_sound("heart", entity)
    elseif name == "Resume" then
        gg.set_time_scale(1)
    elseif name == "Restart" then
        -- Every player starts over on floor 1, and those who had joined come in again.
        for _, hero in gg.each("Hero") do
            gg.save(`hero{Things.player_of(hero)}`, {
                floor = 1,
                most = Tuning.hero.health,
                health = Tuning.hero.health,
                coins = 0,
                keys = 0,
            })
        end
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
        -- Every hero goes down together, the downed back on their feet.
        local heroes = gg.each("Hero")
        for _, hero in heroes do
            if hero[Hero.leaving] then
                return
            end
        end
        local floor = entity[Hero.floor] + 1
        for _, hero in heroes do
            hero[Hero.leaving] = true
            gg.save(`hero{Things.player_of(hero)}`, carried(hero, floor))
        end
        gg.play_sound("stairs")
        gg.change_scene(event.to)
    end
end

return Hero
