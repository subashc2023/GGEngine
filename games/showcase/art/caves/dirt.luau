-- Dirt, `way` of 3: warm and calm, with a dark edge, a few clods and one pale stone.
local kit = require("./kit")
local CLODS = {
    { { -0.18, 0.18, 0.3, 0.18, 8 } },
    { { 0.2, -0.08, 0.24, 0.15, -10 }, { -0.26, -0.28, 0.16, 0.11, 0 } },
    { { -0.05, -0.2, 0.34, 0.2, -5 } },
}
local PALE = { { { 0.24, -0.26, 0.16, 0.12, 10 } }, { { -0.1, 0.24, 0.2, 0.14, -8 } }, { { 0.26, 0.24, 0.12, 0.1, 0 } } }
return function(way: number)
    return gg.ledge(kit.edge, function(ground)
        local face = ground:paint("#9c6b44"):spot(gg.inside(0.08), "#c8996a", 0.05)
        return face + kit.stones(CLODS[way]):paint("#bd8c5e") + kit.stones(PALE[way]):paint("#dcb183")
    end)
end
