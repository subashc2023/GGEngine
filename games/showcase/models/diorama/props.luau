-- Small things in blocks: each function gives a list round its middle on the ground.
local Q = gg.diorama
local M = {}
function M.barrel(x, y, seed)
    local c, parts = Q.ramps.plank, {}
    for i = 0, 5 do
        local shade = c[2 + (i + seed) % 3]
        parts[#parts + 1] = Q.block(x - 6 + i * 2, y - (if i == 0 or i == 5 then 4 else 6), 0, 2, if i == 0 or i == 5 then 8 else 12, 17, shade)
    end
    for _, z in { 3, 12 } do parts[#parts + 1] = Q.block(x - 6.3, y - 6.2, z, 12.6, 12, 2, Q.ramps.iron[3]) end
    parts[#parts + 1] = Q.block(x - 5, y - 5, 16.5, 10, 10, 1, c[5])
    return parts
end
function M.crate(x, y, z, side, seed)
    local parts = Q.stand(Q.boards(side, side, seed, "plank", 4, true), x - side / 2, y - side / 2, z)
    for _, beam in { { 0, 0, 2, side }, { side - 2, 0, 2, side }, { 0, 0, side, 2 }, { 0, side - 2, side, 2 } } do
        for _, p in Q.stand(Q.beam(beam[1], beam[2], beam[3], beam[4], seed, 1.5, "plank"), x - side / 2, y - side / 2, z) do parts[#parts + 1] = p end
    end
    parts[#parts + 1] = Q.block(x - side / 2, y - side / 2, z, side, side, side - 0.5, Q.ramps.plank[3])
    parts[#parts + 1] = Q.block(x - side / 2, y - side / 2, z + side - 0.5, side, side, 0.6, Q.ramps.plank[5])
    return parts
end
return M
