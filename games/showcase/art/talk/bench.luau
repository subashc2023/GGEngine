-- A courtyard bench of oak boards on iron, turned a number of quarters from facing the viewer.
local kit = require("../kit")
return function(quarters: number)
    local seat = gg.box({0, 0, 0}, {0.84, 0.095, 0.035}, 0.008):repeated({0, 0.11, 0}, 3):moved{0, -0.16, 0.28}
    local back = gg.box({0, 0, 0}, {0.84, 0.03, 0.095}, 0.008):repeated({0, 0.02, 0.12}, 2):moved{0, 0.16, 0.43}
    local iron = gg.tube{{0.38, -0.2, 0.012, 0.02}, {0.38, -0.18, 0.14, 0.018}, {0.38, -0.19, 0.26, 0.018}} + gg.tube{{0.38, 0.14, 0.012, 0.02}, {0.38, 0.13, 0.26, 0.018}, {0.38, 0.2, 0.62, 0.016}}
        + gg.capsule({0.38, -0.2, 0.25}, {0.38, 0.13, 0.25}, 0.016)
        + gg.tube{{0.38, 0.16, 0.44, 0.015}, {0.38, -0.05, 0.46, 0.015}, {0.38, -0.2, 0.44, 0.017}, {0.38, -0.19, 0.27, 0.014}}
    return (kit.wood(seat, "#8a6038", "x", "y", 0.11) + kit.wood(back, "#80582f", "x", "z", 0.12) + kit.iron(iron:mirrored())):turned("z", quarters * 90)
end
