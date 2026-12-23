-- Open water at `phase` of its cycle.
return function(phase)
    return require("./water")("deep", "deep_light", { { -0.18, 0.2, 0.34, 0 }, { 0.2, -0.18, 0.28, 0.5 } }, phase)
end
