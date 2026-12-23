-- A hard hat for the people kit: a dome with a ridge and a short peak in front. It has no brim at the sides, so that the
-- face shows as its wearer walks across.
local K = gg.toys

return function(person, color)
    local dome = gg.lathe({ 0, 0, 0 }, { { 0, 0.42 }, { 0.2, 0.39 }, { 0.38, 0.28 }, { 0.49, 0.08 }, { 0.5, -0.02 }, { 0, -0.02 } }, { rounded = 0.02 })
    local rim = gg.lathe({ 0, 0, 0 }, { { 0, 0.05 }, { 0.53, 0.05 }, { 0.545, -0.03 }, { 0, -0.03 } }, { rounded = 0.012 })
    local peak = gg.ellipsoid({ 0, -0.46, 0.01 }, { 0.4, 0.27, 0.05 }):turned("x", 8, { 0, -0.4, 0.01 })
    local ridge = gg.box({ 0, 0, 0.34 }, { 0.13, 0.66, 0.2 }, 0.04)
    local function set(shape)
        return shape:scaled({ 1.07, 1, 1 }, { 0, 0, 0 }):turned("x", -12):moved({ 0, 0.05, 0.75 })
    end
    person.pressed = 0.74
    person:on_head(set(K.ramp(dome, color)))
    person:on_head(set(K.ramp(rim + peak, color, -0.12, 0.08)))
    return person:on_head(set(K.ramp(ridge, color, 0.1, 0.46)))
end
