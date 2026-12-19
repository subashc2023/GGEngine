-- Keeps a flame prefab burning on each burning tile from `from` to `to`, columns and rows,
-- checked every `every` ticks. Stops each flame's emitter and light once its tile's fire is out,
-- so `DespawnWhenDone` removes it once its particles fade.
local Light = gg.component("Light")
local ParticleEmitter = gg.component("ParticleEmitter")
local Transform = gg.component("Transform")

local Flames = gg.declare("Flames", {
    from = vector.create(17, 9, 0),
    to = vector.create(24, 12, 0),
    prefab = "prefabs/flame.prefab",
    height = 1.5,
    every = 8,
    wait = 0,
})

function Flames.tick(entity)
    if entity[Flames.wait] > 0 then
        entity[Flames.wait] -= 1
        return
    end
    entity[Flames.wait] = math.max(0, entity[Flames.every] - 1)
    local active = {}
    for _, flame in gg.each("ParticleEmitter") do
        if gg.has(flame, "DespawnWhenDone") and flame[ParticleEmitter.rate] > 0 then
            local column, row = gg.tile_at(flame[Transform.translation])
            if column ~= nil then
                local fire = gg.field_at("fire", gg.tile_middle(column, row)) or 0
                if fire > 0 then
                    active[row * 1048576 + column] = true
                else
                    flame[ParticleEmitter.rate] = 0
                    if gg.has(flame, "Light") then
                        flame[Light.intensity] = 0
                    end
                end
            end
        end
    end
    local from, to = entity[Flames.from], entity[Flames.to]
    local prefab, height = entity[Flames.prefab], entity[Flames.height]
    for row = from.y, to.y do
        for column = from.x, to.x do
            local at = gg.tile_middle(column, row)
            if (gg.field_at("fire", at) or 0) > 0 and not active[row * 1048576 + column] then
                gg.spawn(
                    { Transform = { translation = vector.create(at.x, at.y, height) } },
                    { prefab = prefab }
                )
            end
        end
    end
end

return Flames
