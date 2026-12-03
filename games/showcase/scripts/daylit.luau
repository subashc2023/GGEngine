-- Daylit: tints its entity, and what it carries, by the world's clock's daylight (`gg.clock`).
-- `strength` mixes from white, at 0, to the daylight, at 1. Its entity needs a `Tint`.
local Tint = gg.component("Tint")

local Daylit = gg.declare("Daylit", {
    strength = 1,
})

function Daylit.tick(entity)
    local clock = gg.clock()
    if clock == nil then
        return
    end
    local white = vector.create(1, 1, 1, 1)
    entity[Tint["0"]] = white + (clock.daylight - white) * entity[Daylit.strength]
end

return Daylit
