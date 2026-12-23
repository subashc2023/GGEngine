-- The caves' back wall, `way` of 3: far behind, dim and calm, a great stone or two in it a shade lighter.
local kit = require("./kit")
local STONES = {
    { { -0.12, 0.1, 0.52, 0.36, 4 }, { 0.26, -0.25, 0.3, 0.22, -8 } },
    { { 0.1, -0.14, 0.44, 0.3, -5 } },
    { { 0.16, 0.2, 0.34, 0.26, 10 }, { -0.2, -0.2, 0.42, 0.3, -4 } },
}
return function(way: number)
    return gg.ledge(kit.edge, function(ground)
        local wall = ground:moved{ 0, 0.2, 0 }:paint("#4b4b6c"):spot(gg.inside(0.14), "#57577b", 0.1)
        return wall + kit.stones(STONES[way], 0.2):paint("#605f85")
    end)
end
