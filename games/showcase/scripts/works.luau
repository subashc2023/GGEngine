-- Has a machine's picture move only as it works: plays `visual`'s flipbook while its entity's `Machine` crafts, which
-- is while its `Power` asks for any, and stops it `linger` ticks after its last craft, as when its line is full.
local Power = gg.component("Power")
local Flipbook = gg.component("Flipbook")

local Works = gg.declare("Works", { visual = gg.entity, rate = 20, linger = 24, idle = 0 })

function Works.tick(entity)
    local visual = entity[Works.visual]
    if not gg.alive(visual) then
        return
    end
    local idle = if entity[Power.consume] > 0 then 0 else math.min(entity[Works.idle] + 1, entity[Works.linger])
    if entity[Works.idle] ~= idle then
        entity[Works.idle] = idle
    end
    local rate = if idle < entity[Works.linger] then entity[Works.rate] else 0
    if visual[Flipbook.rate] ~= rate then
        visual[Flipbook.rate] = rate
    end
end

return Works
