-- Counts the damage of the bullets that hit its entity (the `BulletHit` event) in `hits`, and
-- shows `title` and the count on the `label` entity's Text. Each hit blinks the entity's sprite
-- for `blink` ticks.
local Sprite = gg.component("Sprite")
local Text = gg.component("Text")

local Tally = gg.declare("Tally", {
    title = "HITS",
    label = gg.entity,
    hits = 0,
    blink = 0,
})

function Tally.received(entity, name, event)
    if name == "BulletHit" then
        entity[Tally.hits] += event.damage
        entity[Tally.blink] = 16
    end
end

function Tally.tick(entity)
    local blink = math.max(0, entity[Tally.blink] - 1)
    entity[Tally.blink] = blink
    local color = entity[Sprite.color]
    local alpha = if blink % 4 >= 2 then 0.3 else 1
    if color.w ~= alpha then
        entity[Sprite.color] = vector.create(color.x, color.y, color.z, alpha)
    end
    local label = entity[Tally.label]
    if gg.alive(label) then
        local text = `{entity[Tally.title]}  {entity[Tally.hits]}`
        if label[Text.text] ~= text then
            label[Text.text] = text
        end
    end
end

return Tally
