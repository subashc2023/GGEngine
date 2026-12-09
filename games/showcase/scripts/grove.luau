-- A grove's gauge: shows on its entity's Text, every `every` ticks, how many of the tiles from
-- `from` to `to` burn, and how many are `burnt`, and how many of those from `beyond` to
-- `beyond_to` still stand as `tree`. Each is a column and row.
local Text = gg.component("Text")

local Grove = gg.declare("Grove", {
    from = vector.create(17, 9, 0),
    to = vector.create(18, 12, 0),
    beyond = vector.create(22, 9, 0),
    beyond_to = vector.create(24, 12, 0),
    tree = "T",
    burnt = "x",
    every = 8,
    wait = 0,
})

-- How many tiles from `from` to `to` `counts` counts.
local function count(from, to, counts)
    local counted = 0
    for row = from.y, to.y do
        for column = from.x, to.x do
            if counts(gg.tile_middle(column, row)) then
                counted += 1
            end
        end
    end
    return counted
end

function Grove.tick(entity)
    if entity[Grove.wait] > 0 then
        entity[Grove.wait] -= 1
        return
    end
    entity[Grove.wait] = entity[Grove.every]
    local from, to = entity[Grove.from], entity[Grove.to]
    local tree, burnt = entity[Grove.tree], entity[Grove.burnt]
    local burning = count(from, to, function(at)
        return (gg.field_at("fire", at) or 0) > 0
    end)
    local spent = count(from, to, function(at)
        return gg.tile(at) == burnt
    end)
    local standing = count(entity[Grove.beyond], entity[Grove.beyond_to], function(at)
        return gg.tile(at) == tree
    end)
    local text = string.format(
        "Grove: %d burning, %d burnt  ·  %d trees stand across the path",
        burning,
        spent,
        standing
    )
    if entity[Text.text] ~= text then
        entity[Text.text] = text
    end
end

return Grove
