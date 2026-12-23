-- Meadow. `marks` says what grows in one of its looks: `{kind, x, y}`, metres from the tile's middle.
--
-- Turf is one flat green with a fat darker lip, and a few soft marks a little lighter or darker than it. They keep
-- off the tile's sides, so any look lies beside any other.
local kit = require("./kit")

local function tuft(color, size)
    local blades = {}
    for at, lean in { -32, 0, 30 } do
        local tall = (if lean == 0 then 0.17 else 0.12) * size
        table.insert(blades, gg.cylinder({ 0, 0, -0.01 }, { 0, 0, tall }, 0.032 * size, 0.008, 0, { sides = 4, turn = 45 })
            :turned("y", lean):moved({ (at - 2) * 0.035 * size, 0, 0 }))
    end
    return gg.join(blades):paint(kit.seen(color)):surface{ rough = 0.9 }
end
local function flower(color)
    local petals = gg.cylinder({ 0, 0, 0.03 }, { 0, 0, 0.055 }, 0.045, 0.04, 0, { sides = 6 }):paint(kit.seen(color))
    local heart = gg.cylinder({ 0, 0, 0.05 }, { 0, 0, 0.07 }, 0.018, 0.015, 0, { sides = 6 }):paint(kit.seen("#ffc84a"))
    return petals + heart
end
local KINDS = {
    light = tuft("grass_light", 1), dark = tuft("#74b054", 1), small = tuft("grass_light", 0.75),
    white = flower("#fbf7ee"), pink = flower("#f3a5b8"),
}

return function(marks, patches)
    return gg.ground(kit.edge(0.07), function(ground)
        local turf = kit.top(ground, "grass", kit.colors.grass_side)
        for _, patch in patches or {} do
            turf = turf:spot(gg.ellipsoid({ patch[1], patch[2], 0.07 }, { patch[3], patch[4], 0.05 }), kit.seen(patch[5]), 0.05)
        end
        local parts = { turf }
        for _, mark in marks do
            table.insert(parts, KINDS[mark[1]]:strewn{ at = { { mark[2], mark[3] } }, turned = false, vary = 0, inset = 0.08 })
        end
        return parts
    end)
end
