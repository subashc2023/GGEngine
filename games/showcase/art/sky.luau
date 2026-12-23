-- What the side views' night skies share. A sky is `WIDE` metres and goes round: its right side meets
-- its left.
local sky = {}

-- A ridge of peaks against the sky, its height at x by `waves`: how high, how many round, and where each
-- starts. `deep` is how far back it stands, and `past` how far it goes on past the sides.
function sky.ridge(wide: number, deep: number, base: number, waves, past: number?)
    local far = wide / 2 + (past or 0.1)
    local points = {{-far, 0}}
    for at = 0, 400 do
        local x = (at / 200 - 1) * far
        local z = base
        for _, wave in waves do
            local round = (x / wide * wave[2] + wave[3]) % 1
            z += wave[1] * (1 - math.abs(round * 2 - 1))
        end
        table.insert(points, {x, z})
    end
    table.insert(points, {far, 0})
    return gg.slab({0, deep, 0}, points, 0.2)
end

-- `count` stars over the heights `low` to `high`, a few of them large.
function sky.stars(wide: number, deep: number, count: number, low: number, high: number)
    local stars = {}
    for at = 1, count do
        local x, z = (math.random() - 0.5) * (wide - 0.4), low + (high - low) * math.random()
        local size = at % 9 == 0 and 0.045 or 0.02 + math.random() * 0.012
        table.insert(stars, gg.sphere({x, deep, z}, size):paint(gg.mix("#8fa4d8", "#ffffff", math.random())))
        if at % 9 == 0 then
            table.insert(stars, (gg.ellipsoid({x, deep, z}, {0.13, 0.02, 0.016}) + gg.ellipsoid({x, deep, z}, {0.016, 0.02, 0.13})):paint("#c4d2f4"))
        end
    end
    return gg.join(stars)
end

return sky
