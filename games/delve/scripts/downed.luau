-- Downed: a hero whose health ran out (`hero.luau` adds it). It lies still until a partner that's
-- up stands beside it for `tuning.luau`'s revive time, then gets up (`Revived`). Other scripts tell
-- a downed hero by this component (`things.luau`).
local Things = require("./things")
local Tuning = require("./tuning")

local Downed = gg.declare("Downed", {
    -- Seconds a partner has stood beside it.
    revive = 0,
})

function Downed.tick(entity, dt)
    local _, distance = Things.hero_near(entity)
    if distance > Tuning.revive.near then
        entity[Downed.revive] = 0
        return
    end
    entity[Downed.revive] += dt
    if entity[Downed.revive] >= Tuning.revive.time then
        gg.remove(entity, "Downed")
        gg.send(entity, "Revived")
    end
end

return Downed
