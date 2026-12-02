-- Stairs: take the hero down to the floor `to` names, a scene, carrying its health, coins and keys.
-- With no `to`, they're the dungeon's last, and the hero has won.
local Things = require("./things")

local Stairs = gg.declare("Stairs", {
    to = "scenes/floor2.ron",
})

function Stairs.tick(entity)
    local hero, distance = Things.hero_near(entity)
    if not hero or distance > 0.45 then
        return
    end
    local to = entity[Stairs.to]
    if to == "" then
        gg.ui.set_visible("hud", "won", true)
    else
        gg.send(hero, "Descend", { to = to })
    end
end

return Stairs
