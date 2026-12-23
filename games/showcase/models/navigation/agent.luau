-- The maze's walkers: the low-poly kit's hero in ramp `color`. Its feet step as fast as the agents
-- go, and its clips are `idle` and `walk` alone.
local K = gg.toys

return function(color)
    local cube = K.soft({ 0, 0, 0.5 }, { 0.6, 0.6, 0.6 }, 0.1)
    -- One color all over, so that a walker is told apart from above.
    local body = K.ramp(cube, color, 0.1, 0.8)
    local plate = K.ramp(K.plate(0, -0.29, 0.5, 0.44, 0.44, 0.035, 0.1, 0.02), "gold", -0.4, 0.72)
    local eye = K.mark(-0.32, K.outline(0.105, 0.543, 0.075, 0.075, 0), "ink"):mirrored()
    local mouth = K.mark(-0.32, {
        { -0.098, 0.445 }, { -0.075, 0.459 }, { -0.038, 0.449 }, { 0.038, 0.449 }, { 0.075, 0.459 }, { 0.098, 0.445 },
        { 0.085, 0.422 }, { 0.043, 0.411 }, { -0.043, 0.411 }, { -0.085, 0.422 },
    }, "ink")
    local stalk = K.ramp(K.box({ 0, 0, 0.85 }, { 0.07, 0.07, 0.14 }), "ink")
    local knob = K.ramp(K.soft({ 0, 0, 1 }, { 0.2, 0.2, 0.2 }, 0.05), "white")
    local cuff = gg.slab({ 0.3, 0, 0.375 }, K.outline(0, 0, 0.25, 0.25, 0.055), 0.1, { axis = "x" })
    local hand = gg.slab({ 0, 0, 0 }, K.outline(0.4625, 0.375, 0.275, 0.125, { 0.025, 0, 0, 0 }), 0.15)
    local arm = (K.ramp(cuff, "white") + K.ramp(hand, color, 0.313, 0.5)):bone("arm.l")
    local side = gg.slab({ 0.125, 0, 0 }, {
        { 0.075, 0.3 }, { 0.075, 0 }, { -0.15, 0 }, { -0.15, 0.1 }, { -0.075, 0.15 }, { -0.075, 0.3 },
    }, 0.15, { axis = "x" })
    local leg = K.ramp(side:meet(gg.slab({ 0, 0, 0.15 }, K.outline(0.125, -0.0375, 0.15, 0.225, 0.025), 0.32, { axis = "z" })), color, 0.3, 0.12)
        :bone("leg.l")
    return {
        step = 0.03,
        parts = {
            body:bone("body"), plate:bone("body"), (eye + mouth):bone("body"), (stalk + knob):bone("knob"),
            gg.apart({ arm:mirrored(), leg:mirrored() }),
        },
        bones = {
            body = { { 0, 0, 0.2 }, { 0, 0, 0.8 } },
            knob = { { 0, 0, 0.78 }, { 0, 0, 1.1 }, "body", loose = 0.35 },
            ["arm.l"] = { { 0.27, 0, 0.375 }, { 0.6, 0, 0.375 }, "body" },
            ["arm.r"] = { { -0.27, 0, 0.375 }, { -0.6, 0, 0.375 }, "body" },
            ["leg.l"] = { { 0.125, 0, 0.22 }, { 0.125, 0, 0 } },
            ["leg.r"] = { { -0.125, 0, 0.22 }, { -0.125, 0, 0 } },
        },
        clips = {
            idle = { seconds = 0.67, poses = {
                { 0, body = { turn = { 4, 0, 0 } }, ["arm.l"] = { turn = { 0, 50, 0 } }, ["arm.r"] = { turn = { 0, -50, 0 } } },
                { 0.5, body = {}, ["arm.l"] = { turn = { 0, 36, 0 } }, ["arm.r"] = { turn = { 0, -36, 0 } } },
            } },
            walk = { seconds = 0.32, speed = 2.3, mirrored = true, poses = {
                { 0, body = { turn = { 6, 0, -5 }, move = { 0, 0, 0 } }, ["leg.l"] = { turn = { -43, 0, 0 }, move = { 0, 0, 0.03 } },
                    ["leg.r"] = { turn = { 43, 0, 0 }, move = { 0, 0, 0.03 } },
                    ["arm.l"] = { turn = { 0, 17, 0 } }, ["arm.r"] = { turn = { 0, -17, 0 } } },
                { 0.25, body = { turn = { 4, 0, 0 }, move = { 0, 0, 0.09 } }, ["leg.l"] = { move = { 0, 0, 0 } },
                    ["leg.r"] = { move = { 0, 0, 0.09 } },
                    ["arm.l"] = { turn = { 0, 45, 0 } }, ["arm.r"] = { turn = { 0, -45, 0 } } },
            } },
        },
    }
end
