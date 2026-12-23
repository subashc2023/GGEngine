-- Counts the damage of the bullets that hit its entity (the `BulletHit` event) in `hits`, and
-- shows `title` and the count on the `label` entity's Text. Each hit throws sparks where it struck,
-- and flickers the entity's `Tint` to `flash` at `alpha` for `blink` ticks. A blast goes off
-- instead as the hits pass each `every`. If that's 1, each hit is a blast, except while the one
-- before still flickers.
local Text = gg.component("Text")
local Tint = gg.component("Tint")

local SPARK = "prefabs/bullet_spark.prefab"
local BLAST = "prefabs/bullet_blast.prefab"
-- How near the view hits show: over the fighters and their bullets, under the cabinet's frame.
local NEAR = 0.6
local PLAIN = vector.create(1, 1, 1, 1)

local Tally = gg.declare("Tally", {
    title = "HITS",
    label = gg.entity,
    hits = 0,
    every = 1,
    flash = vector.create(1, 1, 1),
    alpha = 0.3,
    blink = 0,
})

function Tally.received(entity, name, event)
    if name ~= "BulletHit" then
        return
    end
    local before, every = entity[Tally.hits], math.max(entity[Tally.every], 1)
    local hits = before + event.damage
    local bursts = hits // every > before // every
    if every == 1 then
        bursts = entity[Tally.blink] == 0
    end
    local at = vector.create(event.point.x, event.point.y, NEAR)
    gg.spawn({ Transform = { translation = at } }, { prefab = if bursts then BLAST else SPARK })
    entity[Tally.hits] = hits
    entity[Tally.blink] = 16
end

function Tally.tick(entity)
    local blink = math.max(0, entity[Tally.blink] - 1)
    entity[Tally.blink] = blink
    local flash = entity[Tally.flash]
    local tint = PLAIN
    if blink % 4 >= 2 then
        tint = vector.create(flash.x, flash.y, flash.z, entity[Tally.alpha])
    end
    if entity[Tint["0"]] ~= tint then
        entity[Tint["0"]] = tint
    end
    local label = entity[Tally.label]
    if gg.alive(label) then
        local text = `{entity[Tally.title]} {entity[Tally.hits]}`
        if label[Text.text] ~= text then
            label[Text.text] = text
        end
    end
end

return Tally
