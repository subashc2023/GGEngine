-- Seasonal: changes its entity with the season of the world's clock. A picture shows the model of its sheet named
-- for the season, as a tree in leaf, in gold and under snow. With `ground`, grass as drawn in spring is tinted
-- instead: it yellows, dries and lies under snow. That needs a `Tint`.
local Tint = gg.component("Tint")
local SheetClip = gg.component("SheetClip")

local Seasonal = gg.declare("Seasonal", {
    ground = false,
    spring = "",
    summer = "",
    autumn = "",
    winter = "",
})

-- Linear, so snow's reaches far over 1: grass holds little red and less blue.
local GROUND = {
    Spring = vector.create(1, 1, 1, 1),
    Summer = vector.create(1.25, 1.02, 0.85, 1),
    Autumn = vector.create(2.2, 0.92, 0.9, 1),
    Winter = vector.create(3.6, 1.62, 8.6, 1),
}
local MODEL = { Spring = Seasonal.spring, Summer = Seasonal.summer, Autumn = Seasonal.autumn, Winter = Seasonal.winter }

function Seasonal.tick(entity)
    local clock = gg.clock()
    if clock == nil or GROUND[clock.season] == nil then
        return
    end
    if entity[Seasonal.ground] then
        entity[Tint["0"]] = GROUND[clock.season]
        return
    end
    local model = entity[MODEL[clock.season]]
    if model ~= "" and entity[SheetClip.name] ~= model then
        entity[SheetClip.name] = model
    end
end

return Seasonal
