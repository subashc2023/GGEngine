-- Water, flat and clear, with a few short waves on it that swell and slide. `phase`, 0 to 1, is how far through its
-- cycle a frame is.
local kit = require("./kit")

-- A wave: a short bar with drooping ends, lying on the water.
local function wave(wide, thick)
    local points = {}
    for i = 0, 6 do
        local t = i / 3 - 1
        table.insert(points, { t * wide / 2, -t * t * wide * 0.16 + thick * (1 - t * t) / 2 })
    end
    for i = 6, 0, -1 do
        local t = i / 3 - 1
        table.insert(points, { t * wide / 2, -t * t * wide * 0.16 - thick * (1 - t * t) / 2 })
    end
    return gg.slab({ 0, 0, 0.016 }, points, 0.012, { axis = "z" })
end

return function(color, light, waves, phase)
    return gg.ground(kit.edge(0.01), function(ground)
        local parts = {}
        -- Its front shows as its top does, or it would draw a line under each tile from far away.
        table.insert(parts, ground:paint(kit.seen(color, true)):facing({ 0, 0, 1 }, kit.seen(color), 0.3, 0.6):surface{ rough = 0.25 })
        for _, w in waves do
            local turn = (phase + w[4]) % 1
            -- It swells from nothing, slides and sinks again.
            local size = math.sin(turn * math.pi)
            if size > 0.25 then
                table.insert(parts, wave(w[3] * size, 0.035 * size + 0.012):paint(kit.seen(light)):surface{ rough = 0.25 }
                    :strewn{ at = { { w[1] + (turn - 0.5) * 0.1, w[2] } }, turned = false, vary = 0, inset = 0.05 })
            end
        end
        return parts
    end)
end
