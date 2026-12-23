-- The tower's stone, its courses and joints alike inside and out.
local tower = {}
function tower.ashlar(shape, warm: string, cool: string, gap: string, tall: number?, deep: number?)
    local laid = gg.blocks({0.5, 1, tall or 0.25}, 0.03, 7)
    return shape:paint(warm):varied(laid, 0.3):patched(cool, 0.3, 2.2, 0.8):mottled(0.16, 9):lined(laid, gap):surface{ rough = 0.9 }
        :carved(laid, deep or 0.02):bumpy(0.008, 14)
end
return tower
