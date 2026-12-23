-- Has an agent's body, a child drawing a model, walk as its agent goes and stand as it stops, facing
-- the way it goes. `walking` says which clip plays.
local Transform = gg.component("Transform")
local NavAgent = gg.component("NavAgent")

local Amble = gg.declare("Amble", { body = gg.entity, walking = false, started = false })

function Amble.tick(entity, dt)
    local body = entity[Amble.body]
    if body == nil or not gg.alive(body) then
        return
    end
    local velocity = entity[NavAgent.velocity]
    local speed = math.sqrt(velocity.x * velocity.x + velocity.z * velocity.z)
    -- Two thresholds, so one that jostles as it arrives doesn't flicker.
    local walking = speed > (entity[Amble.walking] and 0.25 or 0.6)
    if walking ~= entity[Amble.walking] or not entity[Amble.started] then
        entity[Amble.walking] = walking
        entity[Amble.started] = true
        gg.play(body, walking and "walk" or "idle", 0.12)
    end
    if walking then
        local facing = gg.quat.from_rotation_y(math.atan2(velocity.x, velocity.z))
        local from = body[Transform.rotation]
        -- The shorter way round, a part of it each tick.
        if from.x * facing.x + from.y * facing.y + from.z * facing.z + from.w * facing.w < 0 then
            facing = -facing
        end
        body[Transform.rotation] = vector.normalize(from + (facing - from) * math.min(dt * 14, 1))
    end
end

return Amble
