-- Fade: despawns its entity `life` seconds after it's made, such as a sword's slash or a puff of
-- smoke, whose flipbooks play once.
local Fade = gg.declare("Fade", {
    life = 0.3,
})

function Fade.tick(entity, dt)
    local life = entity[Fade.life] - dt
    entity[Fade.life] = life
    if life <= 0 then
        gg.despawn(entity)
    end
end

return Fade
