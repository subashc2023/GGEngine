-- A glide: moves its entity by `velocity` units a second, on and on, such as the layers of a sky or
-- a sea a fight flies over. A `Parallax` with a `repeat` brings it round again.
local Transform = gg.component("Transform")

local Glide = gg.declare("Glide", { velocity = vector.create(0, 0, 0) })

function Glide.tick(entity, dt)
    entity[Transform.translation] += entity[Glide.velocity] * dt
end

return Glide
