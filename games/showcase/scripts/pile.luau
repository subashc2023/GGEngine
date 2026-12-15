-- A pile: items lying on the ground (`Stock`), drawn as its kind's look with its count beside it.
-- A pile emptied goes. Piles come from the scene, from what's taken down, and from loads colonists
-- put down when a haul can't go on. A blueprint's stock is no pile: it draws itself.
local Construction = require("./construction")

local Stock = gg.component("Stock")
local Text = gg.component("Text")

local Pile = gg.declare("Pile", {
    look = gg.entity,
    label = gg.entity,
    -- The count its label shows.
    shown = -1,
}, { on = "Stock" })

-- Where the look and the count stand on the pile's tile, and the look's size.
local LOOK = vector.create(0, 0, 0.1)
local LOOK_SCALE = vector.create(0.85, 0.85, 1)
local LABEL = vector.create(0.3, -0.3, 0.2)
local LABEL_COLOR = vector.create(1, 0.97, 0.85, 1)

function Pile.tick(entity)
    if gg.has(entity, "Blueprint") then
        return
    end
    local count = entity[Stock.count]
    if count == 0 then
        gg.despawn(entity)
        return
    end
    if not gg.alive(entity[Pile.label]) then
        local material = Construction.MATERIALS[entity[Stock.kind]]
        if material then
            local placed = { Transform = { translation = LOOK, scale = LOOK_SCALE } }
            entity[Pile.look] = gg.spawn(placed, { prefab = material.look, parent = entity })
        end
        entity[Pile.label] = gg.spawn({
            Text = { text = "", size = 0.44, color = LABEL_COLOR },
            Transform = { translation = LABEL },
        }, { parent = entity })
        entity[Pile.shown] = -1
    end
    if entity[Pile.shown] ~= count then
        entity[Pile.shown] = count
        entity[Pile.label][Text.text] = tostring(count)
    end
end

return Pile
