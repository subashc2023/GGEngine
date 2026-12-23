-- What the climb's tower and ledges share: its courses of stone and the snow that lies on them.
local kit = { K = gg.toys, edge = { rounded = 0.1, edge = 0.02, waves = 2, soft = 0.06, seed = 3 } }

-- Dressed stone in courses half a metre tall, its joints a step darker and its blocks hardly apart in lightness.
function kit.ashlar(shape, color: string, joint: string, seed: number)
    local laid = gg.blocks({ 0.5, 1, 0.5 }, 0.035, 7)
    return shape:paint(color):varied(laid, 0.05):lined(laid, joint):carved(laid, 0.02)
end

-- Snow on a ledge's tops, `deep`, its edge hanging in round tongues.
local TONGUES = { { -0.36, 0.05 }, { -0.1, 0.14 }, { 0.17, 0.03 }, { 0.38, 0.09 } }
function kit.snow(ground, by: number, deep: number)
    local made = ground:grown(by):meet(gg.top(deep, 0))
    for _, at in TONGUES do
        made = made + gg.capsule({ 0, 0, -0.12 }, { 0, 0, 0.08 - deep - at[2] }, 0.1 + by * 0.4):scaled({ 1, 0.35, 1 }, { 0, 0, 0 }):moved{ 0, 0.04 - by, 0 }:strewn{ at = { { at[1], 0 } }, on = "rim", turned = false, inset = 0.03 }
    end
    return made
end

return kit
