-- Bare rock high up: flat and pale. `marks` says what lies in one of its looks: `{kind, x, y, size, turn}`, metres
-- from the tile's middle: a `plate` a shade lighter, a `crack`, or a `stone` standing on it.
local kit = require("./kit")

local KINDS = {
    plate = kit.crumb(1, 0.72, 0.066, "#a9b1cb"),
    crack = gg.slab({ 0, 0, 0.064 }, { { -0.5, 0.02 }, { -0.12, 0.09 }, { 0.14, -0.05 }, { 0.5, 0.03 }, { 0.15, -0.12 }, { -0.12, 0.02 } },
        0.01, { axis = "z" }):paint(kit.seen("rock_dark")),
    stone = gg.cylinder({ 0, 0, 0 }, { 0, 0, 0.55 }, 0.5, 0.3, 0, { sides = 7, turn = 10, shading = "flat" })
        :paint("#9aa1bd"):facing({ 0, 0, 1 }, kit.seen("rock_light"), 0.8, 0.95),
}

return function(marks)
    return gg.ground(kit.edge(0.06), function(ground)
        local parts = { kit.top(ground, "rock", kit.colors.rock_side) }
        for _, m in marks do
            table.insert(parts, KINDS[m[1]]:scaled({ m[4], m[4], if m[1] == "stone" then m[4] else 1 }, { 0, 0, 0 }):turned("z", m[5] or 0)
                :surface{ rough = 0.9 }:strewn{ at = { { m[2], m[3] } }, turned = false, vary = 0, inset = 0.06 })
        end
        return parts
    end)
end
