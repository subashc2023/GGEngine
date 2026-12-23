-- Lets its entity last `ticks` ticks, such as a hit's sparks until their flipbook has played.
local Fleeting = gg.declare("Fleeting", { ticks = 16 })

function Fleeting.tick(entity)
    local left = entity[Fleeting.ticks] - 1
    entity[Fleeting.ticks] = left
    if left <= 0 then
        gg.despawn(entity)
    end
end

return Fleeting
