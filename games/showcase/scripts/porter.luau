-- A porter: carries crates from where it starts to `to`, a place in its parent's space beside it, and walks back
-- for the next. At each end it stands for `rest` ticks. Its character is `visual`'s `SheetClip`, whose sheet faces
-- right in its first row and left in its third.
local Transform = gg.component("Transform")
local SheetClip = gg.component("SheetClip")

local Porter = gg.declare("Porter", {
    visual = gg.entity,
    to = vector.create(3, 0, 0),
    speed = 1.2,
    rest = 40,
    wait = 40,
    back = false,
    -- How far along it is.
    along = 0,
})

function Porter.tick(entity, dt)
    local visual = entity[Porter.visual]
    if not gg.alive(visual) then
        return
    end
    local to = entity[Porter.to]
    local length = vector.magnitude(to)
    local back = entity[Porter.back]
    local wait = entity[Porter.wait]
    local clip
    if wait > 0 then
        entity[Porter.wait] = wait - 1
        -- It has a load as it sets out, and as it comes.
        clip = if back then "porter/idle" else "porter/hold"
    else
        local along = entity[Porter.along]
        local step = math.min(entity[Porter.speed] * dt, if back then along else length - along)
        if step > 0 then
            entity[Porter.along] = along + (if back then -step else step)
            entity[Transform.translation] = entity[Transform.translation] + to * ((if back then -step else step) / length)
            clip = if back then "porter/walk" else "porter/carry"
        else
            entity[Porter.back] = not back
            entity[Porter.wait] = entity[Porter.rest]
            clip = if back then "porter/hold" else "porter/idle"
        end
    end
    if visual[SheetClip.name] ~= clip then
        visual[SheetClip.name] = clip
    end
    local faces = if (to.x >= 0) == entity[Porter.back] then 2 else 0
    if visual[SheetClip.direction] ~= faces then
        visual[SheetClip.direction] = faces
    end
end

return Porter
