-- A pile: items lying on the ground (`Stock`), drawn as its kind's look with its count beside it.
-- A pile emptied goes. Piles come from the scene, from what's taken down, and from loads colonists
-- put down when a haul can't go on. A blueprint's stock is no pile: it draws itself.
local Construction = require("./construction")

local Stock = gg.component("Stock")
local Text = gg.component("Text")
local Transform = gg.component("Transform")

local Pile = gg.declare("Pile", {
    look = gg.entity,
    label = gg.entity,
    -- The kind `look` currently shows.
    kind = 0,
    -- The count its label shows, -1 before it's shown, or HIDDEN while under a roof.
    shown = -1,
}, { on = "Stock" })

-- Where the look and the count stand on the pile's tile, and the look's size.
local LOOK = vector.create(0, 0, 0.1)
local LOOK_SCALE = vector.create(0.85, 0.85, 1)
local LABEL = vector.create(0.3, -0.3, 0.2)
local LABEL_COLOR = vector.create(1, 0.97, 0.85, 1)
-- Sentinel in `Pile.shown` while a roof hides the pile's label.
local HIDDEN = -2

-- Despawns `look` if it is still alive.
local function clear_look(look)
    if gg.alive(look) then
        gg.despawn(look)
    end
end

function Pile.removed(_, last)
    clear_look(last[Pile.look])
end

function Pile.tick(entity)
    if gg.has(entity, "Blueprint") then
        return
    end
    local count = entity[Stock.count]
    if count == 0 then
        clear_look(entity[Pile.look])
        gg.despawn(entity)
        return
    end
    local at = entity[Transform.translation]
    local ground = gg.find("Ground")
    local stands = ground ~= nil and gg.has(ground, "TileWorld")
    local kind = entity[Stock.kind]
    local material = Construction.MATERIALS[kind]
    local look = entity[Pile.look]
    if gg.alive(look) and (material == nil or entity[Pile.kind] ~= kind) then
        gg.despawn(look)
        entity[Pile.look] = nil
        look = nil
    end
    if material and not gg.alive(look) then
        local look_at = if stands then vector.create(at.x, at.y, 0) else LOOK
        local placed = { Transform = { translation = look_at, scale = LOOK_SCALE } }
        local spawned = gg.spawn(placed, {
            prefab = material.look,
            parent = if stands then ground else entity,
        })
        if not stands then
            gg.remove(spawned, "Stands")
        end
        entity[Pile.look] = spawned
        entity[Pile.kind] = kind
    elseif stands and gg.alive(look) then
        local want = vector.create(at.x, at.y, 0)
        if look[Transform.translation] ~= want then
            look[Transform.translation] = want
        end
    end
    if not gg.alive(entity[Pile.label]) then
        entity[Pile.label] = gg.spawn({
            Text = { text = "", size = 0.44, color = LABEL_COLOR },
            Transform = { translation = LABEL },
        }, { parent = entity })
        entity[Pile.shown] = -1
    end
    local shown = if Construction.room_hidden(at) then HIDDEN else count
    if entity[Pile.shown] ~= shown then
        entity[Pile.shown] = shown
        entity[Pile.label][Text.text] = if shown == HIDDEN then "" else tostring(count)
    end
end

return Pile
