-- Lava at `frame` of its `FRAMES`: bright under its skin, deep red below, with crusts that ride up through it. Each goes a
-- metre in the whole, so the last frame meets the first.
local kit = require("./kit")
local FRAMES = 6
return function(frame: number)
    local part = (frame - 1) / FRAMES
    local round = part * 2 * math.pi
    return gg.ledge({ rounded = 0.16, edge = 0.03, waves = 2, soft = 0.05, seed = 11 }, function(ground)
        local melt = ground:paint("#ffb52e"):spot(gg.inside(0.14), "#ff7a22", 0.12):spot(gg.inside(0.5), "#ef5320", 0.4)
        -- One great soft bubble and one small.
        local function bubble(x, from, size, color)
            local z = (from + part) % 1 - 0.5
            return gg.ellipsoid({ 0, 0, 0 }, { size, 0.03, size * 0.7 }):paint(color):strewn{ at = { { x + 0.04 * math.sin(round), z } }, on = "face", turned = false, inset = size }
        end
        melt = melt + bubble(-0.2, 0.15, 0.17, "#ff8f2c") + bubble(0.27, 0.68, 0.09, "#ffa53a")
        local skin = ground:grown(0.02 + 0.008 * math.sin(round)):meet(gg.top(0.09, 0)):paint("#fff0a0")
        return { melt, skin }
    end)
end
