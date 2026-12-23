-- A shell: at its first contact, carves a crater of `radius` out of every tile map, leaves a flash
-- and a blast (`prefabs/artillery_boom.prefab`), and is gone. One that falls off the world is gone
-- too.
local Transform = gg.component("Transform")

local Shell = gg.declare("Shell", { radius = 1.1 })

local BOOM = "prefabs/artillery_boom.prefab"

function Shell.tick(entity, dt)
    if entity[Transform.translation].y < -20 then
        gg.despawn(entity)
        return
    end
    for _, event in gg.contact_events(entity) do
        if event.started and not event.sensor then
            local at = entity[Transform.translation]
            local radius = entity[Shell.radius]
            gg.carve(at, radius)
            gg.spawn({
                Transform = {
                    translation = vector.create(at.x, at.y, 0.3),
                    scale = vector.create(radius * 2, radius * 2, 1),
                },
                Circle = { color = vector.create(3, 1.4, 0.4, 0.9), thickness = 1, fade = 0.3 },
                -- About 25 times the backdrop's base light under the blast, 1.3 units behind it.
                -- Scripts can't set a range, so it reaches as far as its falloff goes.
                Light = {
                    kind = "Point",
                    color = vector.create(1, 0.6, 0.25),
                    intensity = 5200000,
                    shadows = false,
                },
                Flash = { light = 5200000 },
            })
            gg.spawn({
                Transform = { translation = vector.create(at.x, at.y, 0.4) },
            }, { prefab = BOOM })
            gg.despawn(entity)
            return
        end
    end
end

return Shell
