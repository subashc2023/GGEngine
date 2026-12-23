-- Water with a slow swell: `seed` gives another moment of it.
local kit = require("./kit")

return function(deep: string, body: string, light: string, seed: number)
    return gg.ground(kit.edge(0.01), function(ground)
        return ground:paint(body):patched(deep, 0.5, 3, 0.9, { seed = 1 })
            :patched(light, 0.2, 7, 0.35, { drawn = 2.5, axis = "x", seed = seed }):surface{ rough = 0.2 }
    end)
end
