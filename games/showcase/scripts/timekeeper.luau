-- A timekeeper: each press of the game's `Time` action doubles the time scale, or halves it the
-- other way, from `least` to `most`. So the world's clock, and everyone on it, runs faster or
-- slower.
local Timekeeper = gg.declare("Timekeeper", {
    least = 0.25,
    most = 4,
})

function Timekeeper.tick(entity)
    if gg.action.pressed("Time") == nil then
        return
    end
    local scale = gg.time_scale()
    if gg.action.axis("Time") > 0 then
        scale *= 2
    else
        scale /= 2
    end
    gg.set_time_scale(math.clamp(scale, entity[Timekeeper.least], entity[Timekeeper.most]))
end

return Timekeeper
