-- The caves' rock, which its solid ground, its back wall and its ore share, and the edge its grounds do.
local rock = { edge = { rounded = 0.22, edge = 0.05, waves = 2, soft = 0.12, seed = 11 } }
function rock.of(shape, color: string, dark: string, size: number?, deep: number?)
    local cracks = gg.cells(size or 0.34, 0.05, 5)
    return shape:paint(color):varied(cracks, 0.24):mottled(0.2, 5):lined(cracks, dark):surface{ rough = 0.9 }
        :carved(cracks, deep or 0.05):bumpy(0.02, 9)
end
return rock
