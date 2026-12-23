-- A mountain's mass: dark rock standing over the ground round it, too rough to climb. `rocks` says what juts from one
-- of its looks: `{x, y, wide, tall, turn}`, metres from the tile's middle.
local kit = require("./kit")

return function(rocks)
    return gg.ground(kit.edge(0.28), function(ground)
        local mass = ground:paint("#8f97b6"):fade(0.26, 0, "#646b8b"):facing({ 0, 0, 1 }, kit.seen("peak"), 0.55, 0.8):surface{ rough = 0.9 }
        local parts = { mass }
        for _, r in rocks do
            local rock = gg.cylinder({ 0, 0, -0.02 }, { 0, 0, r[4] }, r[3] / 2, r[3] * 0.3, 0, { sides = 6, turn = r[5], shading = "flat" })
                :paint("#8b93b1"):facing({ 0, 0, 1 }, kit.seen("peak_light"), 0.8, 0.95):surface{ rough = 0.9 }
            table.insert(parts, rock:strewn{ at = { { r[1], r[2] } }, turned = false, vary = 0, inset = 0.12 })
        end
        return parts
    end)
end
