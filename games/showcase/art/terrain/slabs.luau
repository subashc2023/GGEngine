-- Stone laid in slabs: `rows`, each its depth and then its slabs' widths, which add up to a metre each way. A slab's
-- tone is a color's name, `tones[n]` for slab `n` or `color`. A `whole` row is one slab that never ends.
-- `top` is where the first row starts, the tile's top unless given.
local kit = require("./kit")

return function(ground, rows, set)
    local bed = kit.top(ground, set.joint, set.side)
    local gap, laid, n = set.gap or 0.035, {}, 0
    local y = set.top or 0.5
    for _, row in rows do
        local x = -0.5 + (row.shift or 0)
        for _, wide in row.wide do
            n += 1
            local tall = kit.whole(set.height) + 1 / 64
            local slab = gg.box({ 0, 0, tall / 2 }, { if row.whole then 3 else wide - (set.joint_gap or gap), row.deep - gap, tall }, 0.02, { facets = 2 })
                :paint(kit.seen(set.tones and set.tones[n] or set.color)):surface{ rough = 0.85 }
            local at = { x + wide / 2, y - row.deep / 2 }
            for _, over in if row.whole then { 0 } else { 0, 1, -1 } do
                if at[1] + over > -0.5 - wide and at[1] + over < 0.5 + wide then
                    table.insert(laid, slab:moved({ at[1] + over, at[2], 0 }))
                end
            end
            x += wide
        end
        y -= row.deep
    end
    return { bed, gg.join(laid):meet(ground:grown(0.02)) }
end
