-- What the caves' ground shares: its edge and the stones set in it.
local K = gg.toys
local kit = { K = K }

-- The edge that all the ground shares, so that grounds laid over each other meet.
kit.edge = { rounded = 0.2, edge = 0.035, waves = 2, soft = 0.07, seed = 11 }

-- Stones set in a face, one for each `{x, z, wide, tall, turn}` of `at`, its place from a piece's middle. Each lies clear of
-- the piece's sides, so that pieces with other stones meet it. `back` is how far behind the face they stand.
function kit.stones(at, back)
    local all = nil
    for i, one in at do
        local w, h = one[3] / 2, one[4] / 2
        local lean = 0.18 * (i % 3 - 1)
        local points = { { -w, -h * 0.35 }, { -w * 0.55, -h }, { w * (0.5 + lean), -h * 0.92 }, { w, -h * 0.2 }, { w * 0.72, h * 0.7 }, { w * (lean - 0.1), h }, { -w * 0.8, h * 0.6 } }
        local stone = gg.slab({ 0, back or 0, 0 }, points, 0.07, { rounded = 0.03 }):turned("y", one[5] or 0)
        local put = stone:strewn{ at = { { one[1], one[2] } }, on = "face", turned = false, inset = math.max(w, h) * 0.8 }
        all = if all then all + put else put
    end
    return all
end

return kit
