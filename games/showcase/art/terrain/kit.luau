-- The terrain's materials, and the edge its grounds share.
local kit = {}

-- One edge for every ground and for the cliffs, so a cliff's walls stand where the ground under them
-- ends.
function kit.edge(height: number)
    return { height = height, edge = 0.06, rounded = 0.24, waves = 3, seed = 7 }
end

-- Stones of a size, laid dry: walls, cliffs, floors.
function kit.stones(shape, size: number, color: string, gap: string)
    local laid = gg.cells(size, 0.035, 3)
    return shape:paint(color):mottled(0.14, 5):varied(laid, 0.22):lined(laid, gap):surface{ rough = 0.85 }
        :carved(laid, 0.018)
end

-- Cut stone in courses.
function kit.masonry(shape)
    local laid = gg.blocks({0.25, 0.25, 0.2}, 0.03, 4)
    return shape:paint("#85827a"):mottled(0.12, 7):varied(laid, 0.16):lined(laid, "#4f4d48"):surface{ rough = 0.85 }
        :carved(laid, 0.012)
end

-- Wood, its grain along an axis, in boards laid side by side along another.
function kit.wood(shape, color: string, grain: string, across: string, wide: number)
    local boards = gg.bands(wide, 0.02, across, 5)
    return shape:paint(color):mottled(0.22, 14, { drawn = 7, axis = grain }):varied(boards, 0.16)
        :lined(boards, "#35241a"):surface{ rough = 0.8 }
end

return kit
