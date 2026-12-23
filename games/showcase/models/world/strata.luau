-- Desert sandstone: beds of rock one on another, worn back unevenly and streaked down their faces.
return function(shape, seed: number)
    local beds = gg.bands(0.095, 0.036, "z", seed)
    return shape:bumpy(0.05, 4, { seed = seed }):bumpy(0.014, 9, { seed = seed + 2, drawn = 4, axis = "z" }):carved(beds, 0.02):bumpy(0.007, 26, { seed = seed })
        :paint("#b5673a"):varied(beds, 0.36):patched("#d49460", 0.35, 3, 0.5, { seed = seed }):mottled(0.16, 12, { drawn = 4, axis = "z" })
        :lined(beds, "#8a4a2c"):facing({0, 0, 1}, "#d6a062", 0.35, 0.9):surface{ rough = 0.95 }:cut(gg.box({0, 0, -1}, {6, 6, 2}))
end
