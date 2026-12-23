-- The caves' stone, `way` of 3: calm blue-grey inside a pale rim, its tops a bright lip to stand on, and a few flat stones
-- in its face.
local kit = require("./kit")
local STONES = {
    { { -0.14, 0.14, 0.42, 0.28, 6 }, { 0.24, -0.24, 0.24, 0.17, -10 } },
    { { 0.18, 0.16, 0.26, 0.19, -8 }, { -0.24, -0.26, 0.16, 0.12, 12 } },
    { { 0.06, -0.14, 0.46, 0.3, -4 }, { -0.28, 0.26, 0.17, 0.13, 8 } },
}
return function(way: number)
    return gg.ledge(kit.edge, function(ground)
        local face = ground:paint("#a3abd0"):spot(gg.inside(0.09), "#7b82a2", 0.04):spot(gg.inside(0.42), "#747b9b", 0.2)
        local lip = ground:grown(0.03):meet(gg.top(0.1, 0.12)):paint("#ccd4f7")
        return { face + kit.stones(STONES[way]):paint("#878eae"), lip }
    end)
end
