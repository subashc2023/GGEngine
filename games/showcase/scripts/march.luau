-- Has a character on its `Rounds` turn the way it goes and play `go`, and `stand` as it stops. It goes on the entity
-- that draws the model, whose clips it names. `from` is where it was at the last tick, and `going` which clip plays.
local Transform = gg.component("Transform")

local March = gg.declare("March", {
    go = "walk",
    stand = "idle",
    from = vector.create(0, 0, 0),
    going = false,
    started = false,
})

function March.tick(entity, dt)
    local at = entity[Transform.translation]
    local way = if entity[March.started] then at - entity[March.from] else vector.create(0, 0, 0)
    entity[March.from] = at
    local going = way.x * way.x + way.z * way.z > 1e-8
    if going ~= entity[March.going] or not entity[March.started] then
        entity[March.going] = going
        entity[March.started] = true
        gg.play(entity, if going then entity[March.go] else entity[March.stand], 0.15)
    end
    if going then
        local facing = gg.quat.from_rotation_y(math.atan2(way.x, way.z))
        local from = entity[Transform.rotation]
        -- The shorter way round, a part of it each tick.
        if from.x * facing.x + from.y * facing.y + from.z * facing.z + from.w * facing.w < 0 then
            facing = -facing
        end
        entity[Transform.rotation] = vector.normalize(from + (facing - from) * math.min(dt * 10, 1))
    end
end

return March
