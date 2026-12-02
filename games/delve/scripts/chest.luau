-- Chest: opened by a hero's swing beside it, it gives what `gives` names: a pickup's kind ("key", "heart",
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

-- Whether a hero that's up swung beside `entity` this tick.
local function swung_beside(entity)
    local at = entity[Transform.translation]
    for _, hero in gg.each("Hero") do
        local d = hero[Transform.translation] - at
        local near = vector.magnitude(vector.create(d.x, d.y, 0)) <= Tuning.hero.near + 0.6
        if near and Things.up(hero) and gg.action.pressed("Attack", Things.player_of(hero)) then
            return true
        end
    end
    return false
end

function Chest.tick(entity)
    if entity[Chest.opened] or not gg.action.pressed("Attack") or not swung_beside(entity) then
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
