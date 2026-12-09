-- A basin's gauge: shows on its entity's Text, every `every` ticks, the least and the most depth
-- of liquid over the tiles from `from` to `to`, each a column and row, and how many crafts `pump`
-- has made. As it crafts, the pump takes liquid down to its prototype's floor (mods/factory).
local Text = gg.component("Text")
local Machine = gg.component("Machine")

local Basin = gg.declare("Basin", {
    from = vector.create(18, 2, 0),
    to = vector.create(23, 3, 0),
    pump = gg.entity,
    every = 8,
    wait = 0,
})

function Basin.tick(entity)
    if entity[Basin.wait] > 0 then
        entity[Basin.wait] -= 1
        return
    end
    entity[Basin.wait] = entity[Basin.every]
    local from, to = entity[Basin.from], entity[Basin.to]
    local least, most = math.huge, 0
    for row = from.y, to.y do
        for column = from.x, to.x do
            local depth = gg.field_at("liquid", gg.tile_middle(column, row)) or 0
            least = math.min(least, depth)
            most = math.max(most, depth)
        end
    end
    local pump = entity[Basin.pump]
    local made = if gg.alive(pump) then pump[Machine.made] else 0
    local text = string.format("Basin %.3f to %.3f deep  ·  pump: %d crafts", least, most, made)
    if entity[Text.text] ~= text then
        entity[Text.text] = text
    end
end

return Basin
