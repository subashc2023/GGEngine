-- A climb against the clock, beside a PlatformerMotor that moves the climber. It counts the ticks
-- of a run and shows them, the best run's and the climbs so far, on the `label` entity's Text.
-- Reaching within `reach` of the `goal` entity ends the run and puts the climber back at `start`.
-- Each landing bursts the `dust` emitter, and one faster than `hard` units a second adds `shake`
-- to the `camera`'s CameraShake.
local Text = gg.component("Text")
local Transform = gg.component("Transform")
local Character = gg.component("CharacterController2D")
local Emitter = gg.component("ParticleEmitter")
local Shake = gg.component("CameraShake")

local Climb = gg.declare("Climb", {
    start = vector.create(3, 1.52, 0.2),
    goal = gg.entity,
    reach = 1,
    label = gg.entity,
    dust = gg.entity,
    camera = gg.entity,
    hard = 14,
    shake = 0.4,
    ticks = 0,
    best = 0,
    climbs = 0,
})

function Climb.received(entity, name, event)
    if name ~= "Landed" then
        return
    end
    local fall = -event.velocity.y
    local dust = entity[Climb.dust]
    if fall > 3 and gg.alive(dust) then
        dust[Emitter.burst_count] += 1
    end
    local camera = entity[Climb.camera]
    if fall > entity[Climb.hard] and gg.alive(camera) then
        camera[Shake.trauma] = math.min(camera[Shake.trauma] + entity[Climb.shake], 1)
    end
end

-- Ticks as seconds, to the hundredth.
local function seconds(ticks)
    return string.format("%.2f", ticks / 64)
end

function Climb.tick(entity)
    entity[Climb.ticks] += 1
    local goal = entity[Climb.goal]
    if gg.alive(goal) then
        local at = entity[Transform.translation]
        local flag = goal[Transform.translation]
        local reach = entity[Climb.reach]
        if math.abs(at.x - flag.x) < reach and math.abs(at.y - flag.y) < reach then
            local time = entity[Climb.ticks]
            local best = entity[Climb.best]
            if best == 0 or time < best then
                entity[Climb.best] = time
            end
            entity[Climb.climbs] += 1
            entity[Climb.ticks] = 0
            entity[Transform.translation] = entity[Climb.start]
            entity[Character.velocity] = vector.create(0, 0, 0)
        end
    end
    local label = entity[Climb.label]
    if gg.alive(label) then
        local best = entity[Climb.best]
        local text = `TIME {seconds(entity[Climb.ticks])}`
        if best > 0 then
            text = `{text}   BEST {seconds(best)}   CLIMBS {entity[Climb.climbs]}`
        end
        label[Text.text] = text
    end
end

return Climb
