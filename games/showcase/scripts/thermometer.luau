-- A thermometer: shows on its entity's Text, every `every` ticks, the mean temperature and gas
-- of the room at `room`, and the temperature at `outside`, each a tile's column and row. Once the
-- room is open to the outdoors, it shows the temperature at `room` instead. `hint` follows on a
-- line of its own.
local Text = gg.component("Text")

local Thermometer = gg.declare("Thermometer", {
    room = vector.create(9, 6, 0),
    outside = vector.create(19, 7, 0),
    hint = "",
    every = 8,
    wait = 0,
})

function Thermometer.tick(entity)
    if entity[Thermometer.wait] > 0 then
        entity[Thermometer.wait] -= 1
        return
    end
    entity[Thermometer.wait] = entity[Thermometer.every]
    local room, outside = entity[Thermometer.room], entity[Thermometer.outside]
    local at = gg.tile_middle(room.x, room.y)
    local out = gg.field_at("temperature", gg.tile_middle(outside.x, outside.y)) or 0
    local warm = gg.room_field("temperature", at)
    local text
    if warm then
        local smoke = gg.room_field("gas", at) or 0
        text = string.format("Room %.1f°, smoke %.2f   ·   outside %.1f°", warm, smoke, out)
    else
        local here = gg.field_at("temperature", at) or 0
        text = string.format("The room is open: %.1f° in it, %.1f° outside", here, out)
    end
    text = `{text}\n{entity[Thermometer.hint]}`
    if entity[Text.text] ~= text then
        entity[Text.text] = text
    end
end

return Thermometer
