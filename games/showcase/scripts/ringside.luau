-- The camera of `hitboxes.ron`: it stays on the middle of its two fighters, `a` and `b`, `reach` to either
-- side at most, and jolts as a heavy blow holds them.
local Hitboxes = gg.component("Hitboxes")
local Transform = gg.component("Transform")

-- The hit-stop a blow must hold for to jolt it, and how far that goes for each tick left.
local HEAVY = 12
local JOLT = 0.008

local Ringside = gg.declare("Ringside", { a = gg.entity, b = gg.entity, reach = 2.2, height = 0.5, jolts = false })

function Ringside.tick(entity)
    local a, b = entity[Ringside.a], entity[Ringside.b]
    if not gg.alive(a) or not gg.alive(b) then
        return
    end
    local reach = entity[Ringside.reach]
    local middle = (a[Transform.translation].x + b[Transform.translation].x) / 2
    local at = entity[Transform.translation]
    local x = at.x + (math.clamp(middle, -reach, reach) - at.x) * 0.08
    local stop = a[Hitboxes.stop]
    local jolts = stop >= HEAVY or (entity[Ringside.jolts] and stop > 0)
    entity[Ringside.jolts] = jolts
    local shake = if jolts then JOLT * stop * (if stop % 4 < 2 then 1 else -1) else 0
    entity[Transform.translation] = vector.create(x, entity[Ringside.height] + shake, at.z)
end

return Ringside
