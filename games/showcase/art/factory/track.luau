-- The conveyor's materials, which its straight track and its corners share. A belt is a metre wide with
-- its rails at its edges, and its chevrons are half a metre apart.
local kit = require("../kit")
local track = {}
function track.rubber(shape)
    return shape:paint("#2f3237"):mottled(0.12, 8, { period = 1 }):surface{ rough = 0.85 }
end
function track.rail(shape)
    return kit.iron(shape, "#9aa0ab")
end
-- An arrow that points along +x, its tip at the origin.
function track.arrow(size: number)
    local arm = gg.box({-size / 2, 0, 0}, {size * 1.15, size * 0.42, 0.03}, 0.006)
    return (arm:turned("z", 45) + arm:turned("z", -45)):paint("#e8b81f"):mottled(0.06, 14):surface{ rough = 0.7 }
end
return track
