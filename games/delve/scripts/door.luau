-- Door: a locked door, which a key opens as a hero holding one walks into it. Open, it draws as a doorway and
-- lets anything through: it loses its `RigidBody2D`, whose box collider held the way shut.
local Things = require("./things")

local Flip = gg.component("Flipbook")

local Door = gg.declare("Door", {
    locked = true,
    -- The cell of the tile sheet it shows open.
    open_cell = 9,
    -- Seconds before it asks the hero for a key again.
    waiting = 0,
})

function Door.tick(entity, dt)
    if not entity[Door.locked] then
        return
    end
    entity[Door.waiting] = math.max(entity[Door.waiting] - dt, 0)
    local hero, distance = Things.hero_near(entity)
    if hero and distance < 1.0 and entity[Door.waiting] == 0 then
        gg.send(hero, "AtDoor", { door = entity })
        entity[Door.waiting] = 0.25
    end
end

function Door.received(entity, name)
    if name == "Open" and entity[Door.locked] then
        entity[Door.locked] = false
        entity[Flip.first] = entity[Door.open_cell]
        gg.remove(entity, "RigidBody2D")
        gg.play_sound("unlock", entity)
    end
end

return Door
