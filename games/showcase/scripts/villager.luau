-- A villager: counts the places its `Schedule` brings it to, and keeps the last one's name, from
-- the `Arrived` events the schedule sends ("" for a point).
--
-- A place that's a `Station` says what's done there. The entity named `work` shows the villager at that clip of
-- its `role`, in place of `visual`, which stands and walks, until the schedule sends it on. The two are apart since
-- one is baked from four sides and the other from the front. Both are drawn in front of what's behind them.
local Transform = gg.component("Transform")
local Schedule = gg.component("Schedule")
local SheetClip = gg.component("SheetClip")
local Flipbook = gg.component("Flipbook")
local Sprite = gg.component("Sprite")
local Gait = gg.component("Gait")
local Station = gg.component("Station")

local Villager = gg.declare("Villager", {
    arrivals = 0,
    place = "",
    role = "",
    visual = "",
    work = "",
    -- What it does at its station, and the ticks until it does it again. "" is nothing of its own.
    doing = "",
    wait = 0,
    -- How far over its feet the middle of `work`'s picture is.
    middle = 0,
})

local SHOWN, HIDDEN = vector.create(1, 1, 1, 1), vector.create(1, 1, 1, 0)

function Villager.received(entity, name, event)
    if name ~= "Arrived" then
        return
    end
    entity[Villager.arrivals] += 1
    entity[Villager.place] = event.place
    local station = gg.find(event.place)
    if station == nil or not gg.has(station, "Station") then
        return
    end
    entity[Gait.facing] = station[Station.faces]
    local clip = station[Station.clip]
    local visual, work = gg.find(entity[Villager.visual]), gg.find(entity[Villager.work])
    if clip == "idle" or visual == nil or work == nil then
        return
    end
    entity[Villager.doing] = clip
    entity[Villager.wait] = station[Station.every]
    local at = entity[Transform.translation]
    local lift = station[Station.lift]
    work[Transform.translation] = vector.create(at.x, at.y + entity[Villager.middle] + lift, 0.2 - 0.01 * at.y)
    work[SheetClip.name] = `{entity[Villager.role]}/{clip}`
    work[Sprite.color] = SHOWN
    visual[Sprite.color] = HIDDEN
end

function Villager.tick(entity)
    local at = entity[Transform.translation]
    entity[Transform.translation] = vector.create(at.x, at.y, 0.2 - 0.01 * at.y)
    if entity[Villager.doing] == "" then
        return
    end
    local visual, work = gg.find(entity[Villager.visual]), gg.find(entity[Villager.work])
    if visual == nil or work == nil then
        return
    end
    if not entity[Schedule.arrived] then
        entity[Villager.doing] = ""
        work[Sprite.color] = HIDDEN
        visual[Sprite.color] = SHOWN
    elseif entity[Villager.wait] > 0 then
        -- A clip that ends, such as a swing of a sword, plays again after a rest.
        entity[Villager.wait] -= 1
        if entity[Villager.wait] == 0 then
            local station = gg.find(entity[Villager.place])
            entity[Villager.wait] = if station then station[Station.every] else 0
            work[Flipbook.time] = 0
        end
    end
end

return Villager
