-- The hero's helpers for what lies about a floor: where the hero is, and whether it's near.
local Transform = gg.component("Transform")

return {
    -- The hero, if there's one, and its distance from `entity`, flat.
    hero_near = function(entity)
        local hero = gg.find("Hero")
        if not hero then
            return nil, math.huge
        end
        local d = hero[Transform.translation] - entity[Transform.translation]
        return hero, vector.magnitude(vector.create(d.x, d.y, 0))
    end,
}
