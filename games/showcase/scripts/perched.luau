-- A trimming that stands on the tiles: it falls when what's `under` it below its place has burned or
-- washed away, until something holds it again.
local Transform = gg.component("Transform")

local Perched = gg.declare("Perched", { under = 0.2, speed = 0 })

-- What holds: stone, wood, leaves, earth and obsidian.
local HOLDS = { ["#"] = true, w = true, [","] = true, ["%"] = true, o = true }

function Perched.tick(entity, dt)
    local at = entity[Transform.translation]
    local below = gg.tile(at - vector.create(0, entity[Perched.under], 0))
    if below == nil or HOLDS[below] then
        entity[Perched.speed] = 0
        return
    end
    local speed = entity[Perched.speed] + 12 * dt
    entity[Perched.speed] = speed
    entity[Transform.translation] = at - vector.create(0, speed * dt, 0)
end

return Perched
