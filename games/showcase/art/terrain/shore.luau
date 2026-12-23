-- Shallow water at `phase` of its cycle.
return function(phase)
    return require("./water")("shallow", "shallow_light", { { 0.18, 0.2, 0.3, 0.25 }, { -0.2, -0.16, 0.24, 0.75 } }, phase)
end
