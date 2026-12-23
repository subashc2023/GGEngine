-- What the side views' skies share: round hills, fat clouds and firs. A sky is `wide` metres and goes round: its right
-- side meets its left.
local hills = {}

-- How high a hill's back is at `x`: `base`, and `waves` of {how high, how many round, where it starts}.
function hills.height(wide: number, x: number, base: number, waves)
    local z = base
    for _, wave in waves do z += wave[1] * math.sin((x / wide * wave[2] + wave[3]) * 2 * math.pi) end
    return z
end

-- Hills standing `deep` back, in a ramp from their foot, `low`, up to their crest.
function hills.row(wide: number, deep: number, base: number, waves, foot: string, head: string, low: number)
    local far, points, top = wide / 2 + 0.1, {}, 0
    table.insert(points, { -far, 0 })
    for at = 0, 240 do
        local x = (at / 120 - 1) * far
        local z = hills.height(wide, x, base, waves)
        top = math.max(top, z)
        table.insert(points, { x, z })
    end
    table.insert(points, { far, 0 })
    return gg.slab({ 0, deep, 0 }, points, 0.2):ramp(foot, head, { low, top })
end

-- A flat-bottomed cloud of fat puffs, `size` times 2 m across.
function hills.cloud(x: number, deep: number, z: number, size: number, foot: string, head: string)
    local puffs = nil
    for _, at in { { -0.62, 0.12, 0.28 }, { -0.25, 0.3, 0.4 }, { 0.22, 0.22, 0.34 }, { 0.6, 0.1, 0.25 } } do
        local puff = gg.sphere({ at[1], 0, at[2] }, at[3])
        puffs = if puffs then puffs + puff else puff
    end
    puffs = (puffs + gg.box({ 0, 0, 0.02 }, { 1.4, 0.3, 0.2 }, 0.1)):above(-0.04)
    return puffs:ramp(foot, head, { -0.1, 0.62 }):scaled(size, { 0, 0, 0 }):moved{ x, deep, z }
end

-- A fir of three tiers, `tall` metres, a flat shape far off.
function hills.fir(x: number, deep: number, z: number, tall: number, foot: string, head: string)
    local tiers = {}
    for i, at in { { 0, 0.5, 0.36 }, { 0.26, 0.42, 0.28 }, { 0.52, 0.48, 0.2 } } do
        tiers[i] = gg.cylinder({ 0, 0, at[1] }, { 0, 0, at[1] + at[2] }, at[3], 0.01, 0, { sides = 8, turn = i * 20 }):ramp(foot, head, { at[1] - 0.05, at[1] + at[2] * 0.8 })
    end
    return gg.apart(tiers):scaled(tall, { 0, 0, 0 }):moved{ x, deep, z }
end

return hills
