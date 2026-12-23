-- Daylit: gives its entity the daylight of the world's clock (`gg.clock`), in the season's own hue.
--
-- - A `Light` shines in its `color` times the daylight, as the sun and the sky do. With `night`, it shines at
--   `intensity` once the daylight fades, as a lamp does.
-- - Anything else is tinted, with what it carries: `strength` mixes from white, at 0, to the daylight, at 1.
--   With `night`, it shows only once the daylight fades. It needs a `Tint`.
local Tint = gg.component("Tint")
local Light = gg.component("Light")

local Daylit = gg.declare("Daylit", {
    strength = 1,
    night = false,
    color = vector.create(1, 1, 1),
    intensity = 0,
})

local WHITE = vector.create(1, 1, 1, 1)
local HUES = {
    Summer = vector.create(1.06, 1.01, 0.92),
    Autumn = vector.create(1.06, 0.94, 0.82),
    Winter = vector.create(0.9, 0.96, 1.08),
}

function Daylit.tick(entity)
    local clock = gg.clock()
    if clock == nil then
        return
    end
    local day = clock.daylight
    if entity[Daylit.night] then
        -- Lamps come on as the day falls under four fifths, and are full at a third.
        local dark = math.clamp((0.8 - day.y) / 0.45, 0, 1)
        if gg.has(entity, "Light") then
            entity[Light.intensity] = math.max(entity[Daylit.intensity] * dark, 1)
        else
            entity[Tint["0"]] = vector.create(1, 1, 1, dark)
        end
    elseif gg.has(entity, "Light") then
        entity[Light.color] = entity[Daylit.color] * vector.create(day.x, day.y, day.z) * (HUES[clock.season] or vector.create(1, 1, 1))
    else
        entity[Tint["0"]] = WHITE + (day - WHITE) * entity[Daylit.strength]
    end
end

return Daylit
