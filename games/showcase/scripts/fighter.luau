-- A fighter of `hitboxes.ron`: its flipbook plays one move at a time from its own sheet, and its Hitboxes
-- strike and are struck as each cell has them.
--
-- As the `player`, it steps by `Walk`, punches as `Jump` is pressed and kicks as `Talk` is. A punch while
-- stepping at its foe is its heavy blow. `Walk` up jumps, and held down blocks. Otherwise it walks at its
-- `foe`, swings on its own clock and blocks a heavy blow it sees coming. A move commits it until it ends.
--
-- A `Hit` takes the damage from `health` and throws it back, or an eighth if it blocks. At 0 it goes down,
-- its foe cheers, and it gets up whole. It stands still while its Hitboxes are in hit-stop, and flashes. Its
-- `bar` is a sprite `width` wide at full health, shrinking toward `anchor` along x. Its `drain` follows the
-- bar late, to show what a blow took. Its `label` shows `title` and its health, and `shade` stays on the
-- ground at `floor` as it jumps.
local Flipbook = gg.component("Flipbook")
local Hitboxes = gg.component("Hitboxes")
local Transform = gg.component("Transform")
local Text = gg.component("Text")

local Sprite = gg.component("Sprite")

-- Each move's cells, rate and playback, and the ticks it commits the fighter for. Both sheets have the same
-- clips, from `art/hitboxes/fight.luau`, so one table plays both.
local MOVES = {
    guard = { first = 0, frames = 8, rate = 8, playback = "Loop", ticks = 0 },
    advance = { first = 8, frames = 6, rate = 10, playback = "Loop", ticks = 0 },
    retreat = { first = 14, frames = 6, rate = 10, playback = "Loop", ticks = 0 },
    jump = { first = 20, frames = 9, rate = 12, playback = "Once", ticks = 45 },
    punch = { first = 29, frames = 9, rate = 15, playback = "Once", ticks = 36 },
    kick = { first = 38, frames = 10, rate = 15, playback = "Once", ticks = 40 },
    heavy = { first = 48, frames = 14, rate = 15, playback = "Once", ticks = 56 },
    block = { first = 62, frames = 4, rate = 15, playback = "Once", ticks = 16 },
    hurt = { first = 66, frames = 6, rate = 15, playback = "Once", ticks = 24 },
    die = { first = 72, frames = 10, rate = 12, playback = "Once", ticks = 180 },
    rise = { first = 82, frames = 9, rate = 12, playback = "Once", ticks = 45 },
    win = { first = 91, frames = 8, rate = 8, playback = "Loop", ticks = 0 },
}
-- How near the two may stand, how near the rival comes, and the yard's ends.
local SPACE = 1.7
local NEAR = 1.9
local STAGE = 8.4
-- How far the rival backs off from a foe that's down.
local ROOM = 3.6
-- How far a hit throws the struck fighter back over the first ticks of its reel, in units a tick, for each
-- point of its damage, and over how many.
local THROWN = 0.004
local THROW = 10
-- A jump's height, and the ticks it leaves the ground and lands at.
local HIGH = 1.7
local LEAVES, LANDS = 6, 35
-- What the sprite's color is times as a hit holds it.
local FLASH = vector.create(3, 2.6, 2.2)
local PLAIN = vector.create(1, 1, 1)
local SPARK = "prefabs/fighter_spark.prefab"

local Fighter = gg.declare("Fighter", {
    player = false,
    foe = gg.entity,
    title = "P1",
    health = 100,
    move = "guard",
    ticks = 0,
    clock = 0,
    speed = 3.5,
    bar = gg.entity,
    drain = gg.entity,
    label = gg.entity,
    shade = gg.entity,
    floor = 0,
    -- How far a tick the hit it reels from throws it, and the way it jumped.
    thrown = 0,
    drift = 0,
    flashed = false,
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

-- Whether the foe is on the ground, or getting up.
local function beaten(entity)
    local foe = entity[Fighter.foe]
    if not gg.alive(foe) then
        return false
    end
    local move = foe[Fighter.move]
    return move == "die" or move == "rise"
end

-- What the player asks for: a move, and how far to walk.
local function asked(entity)
    local walk = gg.action.axis2("Walk")
    local ahead = walk.x * facing(entity)
    if gg.action.pressed("Jump") ~= nil then
        return if ahead > 0.5 then "heavy" else "punch", 0
    elseif gg.action.pressed("Talk") ~= nil then
        return "kick", 0
    elseif walk.y > 0.5 then
        return "jump", walk.x
    elseif walk.y < -0.5 then
        return "block", 0
    elseif math.abs(walk.x) > 0.2 then
        return if ahead > 0 then "advance" else "retreat", walk.x
    end
    return if beaten(entity) then "win" else "guard", 0
end

-- What the other fighter does: closes in, then swings every 40 ticks, a kick each third swing and a heavy blow
-- each fifth. It cheers over a foe that's down.
local function decided(entity)
    local clock = entity[Fighter.clock] + 1
    entity[Fighter.clock] = clock
    local foe = entity[Fighter.foe]
    if not gg.alive(foe) then
        return "guard", 0
    end
    local apart = math.abs(foe[Transform.translation].x - entity[Transform.translation].x)
    if beaten(entity) then
        -- It gives its foe room to get up in.
        if apart < ROOM then
            return "retreat", -0.7 * facing(entity)
        end
        return "win", 0
    elseif foe[Fighter.move] == "heavy" and apart < 3 then
        return "block", 0
    elseif apart > NEAR then
        return "advance", 0.6 * facing(entity)
    elseif clock % 40 == 0 then
        local swing = clock // 40
        return if swing % 5 == 4 then "heavy" elseif swing % 3 == 2 then "kick" else "punch", 0
    end
    return "guard", 0
end

-- Draws `bar` `width` wide, its outer end at the anchor.
local function fill(entity, bar, width)
    if not gg.alive(bar) then
        return
    end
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

local function show(entity)
    local health = entity[Fighter.health]
    local width = entity[Fighter.width] * health / 100
    fill(entity, entity[Fighter.bar], width)
    local drain = entity[Fighter.drain]
    if gg.alive(drain) and entity[Hitboxes.stop] == 0 then
        local was = drain[Transform.scale].x
        fill(entity, drain, if was > width then math.max(width, was - 0.03) else width)
    end
    local label = entity[Fighter.label]
    if gg.alive(label) then
        local text = `{entity[Fighter.title]}  {health}`
        if label[Text.text] ~= text then
            label[Text.text] = text
        end
    end
end

-- Raises the fighter off its floor, its shade staying there and shrinking.
local function lift(entity, up)
    local at = entity[Transform.translation]
    local y = entity[Fighter.floor] + up
    if at.y ~= y then
        entity[Transform.translation] = vector.create(at.x, y, at.z)
    end
    local shade = entity[Fighter.shade]
    if gg.alive(shade) then
        local on = shade[Transform.translation]
        shade[Transform.translation] = vector.create(at.x, on.y, on.z)
    end
end

function Fighter.received(entity, name, event)
    if name ~= "Hit" then
        return
    end
    local blocks = entity[Fighter.move] == "block"
    local damage = if blocks then math.max(1, event.damage // 8) else event.damage
    local health = math.max(0, entity[Fighter.health] - damage)
    entity[Fighter.health] = health
    entity[Fighter.thrown] = THROWN * event.damage
    play(entity, if health == 0 then "die" elseif blocks then "block" else "hurt")
    -- Before both fighters, as big as the blow.
    local size = (0.5 + event.damage * 0.03) * if blocks then 0.6 else 1
    gg.spawn({
        Transform = { translation = vector.create(event.point.x, event.point.y, 0.5), scale = vector.create(size, size, 1) },
    }, { prefab = SPARK })
end

function Fighter.tick(entity, dt)
    show(entity)
    local held = entity[Hitboxes.stop] > 0
    local move = entity[Fighter.move]
    -- What's struck shines as it's held.
    local flashes = held and (move == "hurt" or move == "die")
    if flashes ~= entity[Fighter.flashed] then
        entity[Fighter.flashed] = flashes
        local color = if flashes then FLASH else PLAIN
        entity[Sprite.color] = vector.create(color.x, color.y, color.z, 1)
    end
    if held then
        return
    end
    local ticks = entity[Fighter.ticks] + 1
    entity[Fighter.ticks] = ticks
    if (move == "hurt" or move == "die" or move == "block") and ticks <= THROW then
        step(entity, -entity[Fighter.thrown] * facing(entity))
    elseif move == "jump" and ticks > LEAVES and ticks < LANDS then
        step(entity, entity[Fighter.drift] * entity[Fighter.speed] * dt)
    end
    local risen = 0
    if move == "jump" then
        local through = math.clamp((ticks - LEAVES) / (LANDS - LEAVES), 0, 1)
        risen = HIGH * 4 * through * (1 - through)
    end
    lift(entity, risen)
    if ticks < MOVES[move].ticks then
        return
    end
    if move == "die" then
        entity[Fighter.health] = 100
        play(entity, "rise")
        return
    end
    local want, walk
    if entity[Fighter.player] then
        want, walk = asked(entity)
    else
        want, walk = decided(entity)
    end
    -- An attack starts afresh even as the same attack ends. A block goes on.
    if want ~= move or (MOVES[want].ticks > 0 and want ~= "block") then
        play(entity, want)
        entity[Fighter.thrown] = 0
        entity[Fighter.drift] = walk
    end
    if want ~= "jump" then
        step(entity, walk * entity[Fighter.speed] * dt)
    end
end

return Fighter
