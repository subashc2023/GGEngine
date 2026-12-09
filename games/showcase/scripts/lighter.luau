-- A lighter: a press of `Place` warms the tile where the pointer is (`Point`) by `heat` degrees of
-- open ground, which lights it if its matter burns (`TileFields`). `after` ticks in, it lights the
-- tile at `first`, a column and row, so the scene's fire starts by itself.
local Lighter = gg.declare("Lighter", {
    heat = 600,
    first = vector.create(17, 9, 0),
    after = 128,
    lit = 0,
})

-- Warms the tile at `at` by the lighter's heat.
local function light(entity, at)
    if gg.add_field("temperature", at, entity[Lighter.heat]) then
        entity[Lighter.lit] += 1
    end
end

function Lighter.tick(entity)
    if entity[Lighter.after] > 0 then
        entity[Lighter.after] -= 1
        if entity[Lighter.after] == 0 then
            local first = entity[Lighter.first]
            light(entity, gg.tile_middle(first.x, first.y))
        end
    end
    local at = gg.action.point("Point")
    if at ~= nil and gg.action.pressed("Place") ~= nil then
        light(entity, at)
    end
end

return Lighter
