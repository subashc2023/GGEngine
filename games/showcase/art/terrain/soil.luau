-- Bare dirt. `crumbs` says what lies in one of its looks: `{color, x, y, wide, deep}`, metres from the tile's middle.
local kit = require("./kit")

return function(crumbs)
    return gg.ground(kit.edge(0.03), function(ground)
        local parts = { kit.top(ground, "dirt", kit.colors.dirt_side) }
        for _, c in crumbs do
            table.insert(parts, kit.crumb(c[4], c[5], 0.025, c[1])
                :strewn{ at = { { c[2], c[3] } }, turned = false, vary = 0, inset = 0.08 })
        end
        return parts
    end)
end
