-- Chest: opened by a swing beside it, it gives what `gives` names: a pickup's kind ("key", "heart",
-- "coin" or "container"), dropped just below it.
local Things = require("./things")
local Tuning = require("./tuning")

local Transform = gg.component("Transform")
local Flip = gg.component("Flipbook")

local Chest = gg.declare("Chest", {
    gives = "key",
    opened = false,
    -- The cell of the tile sheet it shows open.
    open_cell = 13,
})

local PREFABS = {
    key = "prefabs/key.prefab",
    heart = "prefabs/heart.prefab",
    coin = "prefabs/coin.prefab",
    container = "prefabs/container.prefab",
}

function Chest.tick(entity)
    if entity[Chest.opened] or not gg.action.pressed("Attack") then
        return
    end
    local hero, distance = Things.hero_near(entity)
    if not hero or distance > Tuning.hero.near + 0.6 then
        return
    end
    entity[Chest.opened] = true
    entity[Flip.first] = entity[Chest.open_cell]
    gg.play_sound("chest", entity)
    local at = entity[Transform.translation]
    local prefab = PREFABS[entity[Chest.gives]]
    if prefab then
        local below = vector.create(at.x, at.y - 0.9, 0.1)
        gg.spawn({ Transform = { translation = below } }, { prefab = prefab })
    end
end

return Chest
