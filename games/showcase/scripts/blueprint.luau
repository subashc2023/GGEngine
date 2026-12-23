-- A blueprint the builder placed (`builder.luau`): a wall, door, floor or building that colonists
-- build. Its `Stock` holds what was brought to it.
--
-- - **Planned.** It's staked out in chalk and string (`site`), under a ghost of a building.
-- - **Supplied.** It asks for its materials a haul at a time, each from the nearest pile with
--   items no other haul has asked for, ties to the pile of least ID.
-- - **A frame.** Once everything is brought, it posts a job, and a colonist builds it over `work`
--   ticks. A scaffold stands round it, and it shows more solid as the work goes on.
-- - **Built.** The tile, floor or building it plans goes in, as the builder once placed it at
--   once, and what it replaced comes back as its materials, piled on its tile.
--
-- It cancels a haul that's done or can't go on: one whose pile is gone or empty before it's picked
-- up. Taking it down is the builder's.
local Construction = require("./construction")

local Transform = gg.component("Transform")
local Sprite = gg.component("Sprite")
local Stock = gg.component("Stock")
local Job = gg.component("Job")
local Haul = gg.component("Haul")
local Worker = gg.component("Worker")
local SheetClip = gg.component("SheetClip")
local Footprint = gg.component("Footprint")

local Blueprint = gg.declare("Blueprint", {
    -- What it plans: `"tile"` a wall or door, `"floor"` or `"building"`.
    layer = "",
    -- A tile's or floor's character, or a building's prefab.
    symbol = "",
    prefab = "",
    -- The items it takes, of its stock's kind, and the ticks a colonist takes to build it.
    need = 0,
    work = 0,
    -- The haul bringing its items, and the job building it, once it's a frame.
    haul = gg.entity,
    job = gg.entity,
    -- The progress its look shows, in hundredths: -1 before it's a frame.
    shown = -2,
    -- What's drawn on its tiles until it's built: the plan staked out, then the scaffold.
    site = gg.entity,
})

-- A blueprint's look: a planned tile's or floor's square, a frame's, and a planned building's tint.
local PLANNED = vector.create(0.45, 0.7, 1, 0)
local FRAME = vector.create(0.72, 0.42, 0.26, 1)
local PLANNED_BUILDING = vector.create(0.6, 0.82, 1, 0.5)
local BUILDING = vector.create(1, 1, 1, 1)

-- Ticks a colonist takes to put a load down.
local PUT_DOWN = 8

-- The tile `entity` stands on, in its parent's space.
local function tile_of(entity)
    return gg.tile_at(entity[Transform.translation])
end

-- Draws the plan or the scaffold that fits `entity`'s tiles: a plan behind its building's ghost, a scaffold before it.
local function stake(entity, framed)
    local columns, rows = 1, 1
    if gg.has(entity, "Footprint") then
        columns, rows = entity[Footprint.columns], entity[Footprint.rows]
    end
    local name = `{if framed then "scaffold" else "plan"}_{columns}x{rows}`
    local at = entity[Transform.translation]
    local where = vector.create(at.x, at.y + (if framed then -0.002 else 0.002), 0)
    if not gg.alive(entity[Blueprint.site]) then
        local placed = { Transform = { translation = where } }
        entity[Blueprint.site] = gg.spawn(placed, { prefab = "prefabs/building_site.prefab", parent = gg.find("Ground") })
    end
    local site = entity[Blueprint.site]
    site[Transform.translation] = where
    site[SheetClip.name] = name
end

-- Shows `entity` planned, for a `progress` of -1, else as a frame `progress` hundredths built.
local function show(entity, progress)
    if entity[Blueprint.shown] == progress then
        return
    end
    entity[Blueprint.shown] = progress
    local building = entity[Blueprint.layer] == "building"
    local color = if building then PLANNED_BUILDING else PLANNED
    if progress >= 0 then
        color = if building then BUILDING else FRAME
        color = vector.create(color.x, color.y, color.z, 0.3 + 0.65 * progress / 100)
    end
    entity[Sprite.color] = color
    -- A floor has no scaffold: its boards show more solid on the plan.
    stake(entity, progress >= 0 and entity[Blueprint.layer] ~= "floor")
end

function Blueprint.removed(_, last)
    if gg.alive(last[Blueprint.site]) then
        gg.despawn(last[Blueprint.site])
    end
end

-- The hundredths of `job`'s work done, or nil when `work` isn't positive.
local function progress(job, work)
    if work <= 0 then
        return nil
    end
    return math.floor(math.min(job[Job.worked], work) * 100 / work)
end

-- Whether `haul` can go on: its colonist carries its load, or its pile is there with items.
local function going(haul)
    local worker = haul[Job.claimant]
    if worker ~= nil and gg.alive(worker) and worker[Worker.job] == haul and worker[Worker.load] > 0 then
        return true
    end
    local from = haul[Haul.from]
    return from ~= nil and gg.alive(from) and from[Stock.count] > 0
end

-- The items each pile has that hauls not yet picked up have asked for, by pile.
local function asked()
    local asking = {}
    for _, haul in gg.each("Haul") do
        local from, worker = haul[Haul.from], haul[Job.claimant]
        local carrying = worker ~= nil
            and gg.alive(worker)
            and worker[Worker.job] == haul
            and worker[Worker.load] > 0
        if from ~= nil and not haul[Job.done] and not carrying then
            asking[from] = (asking[from] or 0) + haul[Haul.count]
        end
    end
    return asking
end

-- The nearest pile of `kind` to the tile at `column`, `row` with items no haul has asked for, and
-- how many: of two as near, the first by ID.
local function nearest(kind, column, row)
    local asking = asked()
    local best, spare, far = nil, 0, math.huge
    for _, pile in gg.each("Stock") do
        local left = pile[Stock.count] - (asking[pile] or 0)
        if pile[Stock.kind] == kind and left > 0 and Construction.is_pile(pile) then
            local x, y = tile_of(pile)
            local away = (x - column) * (x - column) + (y - row) * (y - row)
            if away < far then
                best, spare, far = pile, left, away
            end
        end
    end
    return best, spare
end

-- Asks for the next load `entity` needs, once its last haul is done or can't go on.
local function supply(entity, column, row)
    local haul = entity[Blueprint.haul]
    if gg.alive(haul) then
        if not haul[Job.done] and going(haul) then
            return
        end
        gg.cancel_job(haul)
        entity[Blueprint.haul] = nil
    end
    local wanted = entity[Blueprint.need] - entity[Stock.count]
    local pile, spare = nearest(entity[Stock.kind], column, row)
    if pile then
        local count = math.min(wanted, spare, Construction.CARRY)
        local options = { touch = true, work = PUT_DOWN }
        entity[Blueprint.haul] = gg.post_haul(pile, entity, count, Construction.HAUL, options)
    end
end

-- Puts in what `entity` plans, piling what it replaces on its tile, and takes the blueprint away.
local function finish(entity, column, row)
    local ground = gg.find("Ground")
    local at = gg.tile_middle(column, row)
    local layer, symbol = entity[Blueprint.layer], entity[Blueprint.symbol]
    if layer == "tile" then
        local was = gg.tile(at)
        if gg.set_tile(at, symbol) then
            Construction.refund(ground, column, row, Construction.COSTS[was or ""])
        end
    elseif layer == "floor" then
        local was = gg.floor(at)
        if gg.set_floor(at, symbol) then
            Construction.refund(ground, column, row, Construction.COSTS[was or ""])
        end
    else
        local placed = entity[Transform.translation]
        gg.spawn({ Transform = { translation = placed } }, { prefab = entity[Blueprint.prefab], parent = ground })
    end
    gg.cancel_job(entity[Blueprint.job])
    gg.despawn(entity)
end

function Blueprint.tick(entity)
    local column, row = tile_of(entity)
    local job = entity[Blueprint.job]
    if gg.alive(job) then
        if job[Job.done] then
            finish(entity, column, row)
            return
        end
        local done = progress(job, entity[Blueprint.work])
        if done then
            show(entity, done)
        end
        return
    end
    if entity[Stock.count] < entity[Blueprint.need] then
        show(entity, -1)
        supply(entity, column, row)
        return
    end
    -- Supplied: a frame, which a colonist builds before it hauls.
    if gg.alive(entity[Blueprint.haul]) then
        gg.cancel_job(entity[Blueprint.haul])
        entity[Blueprint.haul] = nil
    end
    local options = { touch = true, work = entity[Blueprint.work], priority = 1 }
    entity[Blueprint.job] = gg.post_job(column, row, Construction.BUILD, options)
    gg.add(entity[Blueprint.job], "JobClip", { name = "build" })
    show(entity, 0)
end

return Blueprint
