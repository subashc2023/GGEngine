-- A fighter of `hitboxes.ron`: its flipbook plays one move at a time from `textures/fighter.png`,
-- and its Hitboxes strike and are struck as each cell has them.
--
-- As the `player`, it walks by `Walk`, punches as `Jump` is pressed and kicks as `Talk` is.
-- Otherwise it walks at its `foe` and swings on its own clock. An attack commits it until the
-- move ends. A `Hit` takes the damage from `health` and throws it back, and at 0 it goes down,
-- getting up whole after a few seconds. It stands still while its Hitboxes are in hit-stop. Its
-- `bar` is a sprite `width` wide at full health, shrinking toward `anchor` along x, and its
-- `label` shows `title` and its health.
local Flipbook = gg.component("Flipbook")
local Hitboxes = gg.component("Hitboxes")
local Transform = gg.component("Transform")
local Text = gg.component("Text")

-- Each move's cells, rate and playback, and the ticks it commits the fighter for.
local MOVES = {
    idle = { first = 0, frames = 2, rate = 3, playback = "PingPong", ticks = 0 },
    walk = { first = 2, frames = 2, rate = 6, playback = "Loop", ticks = 0 },
    reel = { first = 4, frames = 1, rate = 1, playback = "Once", ticks = 20 },
    down = { first = 5, frames = 1, rate = 1, playback = "Once", ticks = 192 },
    punch = { first = 8, frames = 3, rate = 8, playback = "Once", ticks = 26 },
    kick = { first = 11, frames = 4, rate = 8, playback = "Once", ticks = 36 },
}
-- How near the two may stand, and the stage's ends.
local SPACE = 1.3
local STAGE = 7.5
-- How far a hit throws the struck fighter back over its reel, in units a tick.
local THROWN = 0.04

local Fighter = gg.declare("Fighter", {
    player = false,
    foe = gg.entity,
    title = "P1",
    health = 100,
    move = "idle",
    ticks = 0,
    clock = 0,
    speed = 3.5,
    bar = gg.entity,
    label = gg.entity,
    anchor = 0,
    width = 6,
})

local function play(entity, move)
    local spec = MOVES[move]
    entity[Fighter.move] = move
    entity[Fighter.ticks] = 0
    entity[Flipbook.first] = spec.first
    entity[Flipbook.frames] = spec.frames
    entity[Flipbook.rate] = spec.rate
    entity[Flipbook.playback] = spec.playback
    entity[Flipbook.time] = 0
end

-- Moves the fighter `by` along x, kept on the stage and apart from its foe.
local function step(entity, by)
    local at = entity[Transform.translation]
    local x = math.clamp(at.x + by, -STAGE, STAGE)
    local foe = entity[Fighter.foe]
    if gg.alive(foe) then
        local other = foe[Transform.translation].x
        if other > at.x then
            x = math.min(x, other - SPACE)
        else
            x = math.max(x, other + SPACE)
        end
    end
    if x ~= at.x then
        entity[Transform.translation] = vector.create(x, at.y, at.z)
    end
end

-- The way to the foe along x: 1 or -1.
local function facing(entity)
    local foe = entity[Fighter.foe]
    if not gg.alive(foe) then
        return 1
    end
    return if foe[Transform.translation].x >= entity[Transform.translation].x then 1 else -1
end

-- What the player asks for: a move, and how far to walk.
local function asked()
    if gg.action.pressed("Jump") ~= nil then
        return "punch", 0
    elseif gg.action.pressed("Talk") ~= nil then
        return "kick", 0
    end
    local walk = gg.action.axis2("Walk").x
    if math.abs(walk) > 0.2 then
        return "walk", walk
    end
    return "idle", 0
end

-- What the other fighter does: closes in, then swings every 40 ticks, a kick each third swing.
local function decided(entity)
    local clock = entity[Fighter.clock] + 1
    entity[Fighter.clock] = clock
    local foe = entity[Fighter.foe]
    if not gg.alive(foe) then
        return "idle", 0
    end
    local apart = math.abs(foe[Transform.translation].x - entity[Transform.translation].x)
    if apart > 1.9 then
        return "walk", 0.6 * facing(entity)
    elseif clock % 40 == 0 then
        return if (clock // 40) % 3 == 2 then "kick" else "punch", 0
    end
    return "idle", 0
end

local function show(entity)
    local health = entity[Fighter.health]
    local bar = entity[Fighter.bar]
    if gg.alive(bar) then
        local full = entity[Fighter.width]
        local width = full * health / 100
        local anchor = entity[Fighter.anchor]
        -- The far end of a full bar is on the anchor's other side.
        local toward = if anchor < 0 then 1 else -1
        local at = bar[Transform.translation]
        local x = anchor + toward * width / 2
        if at.x ~= x then
            bar[Transform.translation] = vector.create(x, at.y, at.z)
            local scale = bar[Transform.scale]
            bar[Transform.scale] = vector.create(math.max(width, 0.001), scale.y, scale.z)
        end
    end
    local label = entity[Fighter.label]
    if gg.alive(label) then
        local text = `{entity[Fighter.title]}  {health}`
        if label[Text.text] ~= text then
            label[Text.text] = text
        end
    end
end

function Fighter.received(entity, name, event)
    if name == "Hit" then
        local health = math.max(0, entity[Fighter.health] - event.damage)
        entity[Fighter.health] = health
        play(entity, if health == 0 then "down" else "reel")
    end
end

function Fighter.tick(entity, dt)
    show(entity)
    if entity[Hitboxes.stop] > 0 then
        return
    end
    local move = entity[Fighter.move]
    local ticks = entity[Fighter.ticks] + 1
    entity[Fighter.ticks] = ticks
    if move == "reel" and ticks <= 10 then
        step(entity, -THROWN * facing(entity))
    end
    if ticks < MOVES[move].ticks then
        return
    end
    if move == "down" then
        entity[Fighter.health] = 100
    end
    local want, walk
    if entity[Fighter.player] then
        want, walk = asked()
    else
        want, walk = decided(entity)
    end
    -- An attack starts afresh even as the same attack ends.
    if want ~= move or MOVES[want].ticks > 0 then
        play(entity, want)
    end
    step(entity, walk * entity[Fighter.speed] * dt)
end

return Fighter
