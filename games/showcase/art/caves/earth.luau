-- Earth with stones and roots in it.
return function(ground)
    local stones = gg.ellipsoid({0, 0, 0}, {0.075, 0.035, 0.055}):paint("#a39a8c"):mottled(0.14, 14):strewn{ count = 5, on = "face", vary = 0.5, seed = 4 }
    local clods = gg.ellipsoid({0, 0.02, 0}, {0.13, 0.05, 0.09}):strewn{ count = 7, on = "face", vary = 0.4, seed = 9 }
    return ground:blend(clods, 0.05):paint("#8a5a38"):mottled(0.2, 5):patched("#6f4529", 0.35, 6, 0.3):bumpy(0.018, 11):surface{ rough = 0.95 } + stones
end
