-- Shows on its entity's Text how many bullets (Bullet2D) fly.
local Text = gg.component("Text")

local Census = gg.declare("Census", {})

function Census.tick(entity)
    local text = `BULLETS  {#gg.each("Bullet2D")}`
    if entity[Text.text] ~= text then
        entity[Text.text] = text
    end
end

return Census
