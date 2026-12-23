-- A coin, or a gem: `by` takes it by coming within `reach` of it. It hops up, fades and is gone.
local Transform = gg.component("Transform")
local Sprite = gg.component("Sprite")

local Coin = gg.declare("Coin", { by = "Hero", reach = 0.8, taken = 0 })

local HOP = 20 -- ticks

function Coin.tick(entity)
    local taken = entity[Coin.taken]
    if taken > 0 then
        entity[Coin.taken] = taken + 1
        if taken >= HOP then gg.despawn(entity) end
        return
    end
    local by = gg.find(entity[Coin.by])
    if by == nil then return end
    local at, from = entity[Transform.translation], by[Transform.translation]
    local x, y = from.x - at.x, from.y - at.y
    if x * x + y * y > entity[Coin.reach] ^ 2 then return end
    entity[Coin.taken] = 1
    gg.tween(entity, Transform.translation, vector.create(at.x, at.y + 0.9, at.z), HOP / 64, { curve = "Quad", ease = "Out" })
    gg.tween(entity, Sprite.color, vector.create(1, 1, 1, 0), HOP / 64, { curve = "Quad", ease = "In" })
end

return Coin
