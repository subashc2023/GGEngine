-- A tile of standing water: shows how deep the liquid is on the tile its entity's sprite lies on, checked every
-- `every` ticks. The sprite is clear where it's dry, and up to `thick` opaque at a level deep.
local Sprite = gg.component("Sprite")
local Transform = gg.component("Transform")

local Pool = gg.declare("Pool", { thick = 0.9, every = 8, wait = 0 })

function Pool.tick(entity)
    if entity[Pool.wait] > 0 then
        entity[Pool.wait] -= 1
        return
    end
    entity[Pool.wait] = entity[Pool.every]
    local at = entity[Transform.translation]
    local depth = gg.field_at("liquid", gg.tile_middle(gg.tile_at(at))) or 0
    -- A little water shows well: half as opaque as it gets at a tenth of a level.
    local alpha = entity[Pool.thick] * depth / (depth + 0.1) * 1.1
    local color = entity[Sprite.color]
    if math.abs(color.w - alpha) > 0.004 then
        entity[Sprite.color] = vector.create(color.x, color.y, color.z, alpha)
    end
end

return Pool
