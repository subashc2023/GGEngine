-- Walls cut level so that rooms show from above. Their height is whole pixels, or a seam shows at each tile.
local kit = require("./kit")
local K = kit.K
local W = { HEIGHT = 1.25, HALF = 0.15 }
local H, HALF = W.HEIGHT, W.HALF

local function straight(joins)
    return joins.count == 2 and (joins.up and joins.down or joins.left and joins.right)
end

-- An arm from the middle to the side it's turned to, `half` thick to a side, from `low` to `high`.
local function run(joins, half, low, high)
    local middle, tall = (low + high) / 2, high - low
    return gg.box({ 0, 0, middle }, { half * 2, half * 2, tall }, 0)
        + gg.box({ 0, 0.45, middle }, { half * 2, 0.9, tall }, 0):toward(joins)
end

-- A house's: cream plaster on a stone footing, under a beam. A post stands wherever it turns, ends or meets another.
function W.house(joins)
    local plaster = run(joins, HALF, 0, H - 0.1):ramp("#f2dcb8", "#fff3da", { 0.1, H - 0.1 }):surface{ rough = 0.9 }
    local footing = run(joins, HALF + 0.03, 0, 0.16):paint("#a3abc8"):facing({ 0, 0, 1 }, kit.seen("paving"), 0.5, 0.8):surface{ rough = 0.9 }
    local beam = run(joins, HALF + 0.025, H - 0.12, H):paint("#8a5642"):facing({ 0, 0, 1 }, kit.seen("#a2694e"), 0.5, 0.8):surface{ rough = 0.85 }
    local parts = { plaster, footing, beam }
    if not straight(joins) then
        table.insert(parts, gg.box({ 0, 0, (H - 0.1) / 2 }, { HALF * 2 + 0.05, HALF * 2 + 0.05, H - 0.1 }, 0)
            :ramp("#7d4e3f", "#9c6550", { 0, H }):surface{ rough = 0.85 })
    end
    return parts
end

-- A ruin's: cut stone, its cap pale.
function W.ruin(joins)
    local body = run(joins, HALF, 0, H - 0.14)
    local courses = gg.blocks({ 0.5, 0.5, 0.265 }, 0.03, 4)
    local stone = body:paint("#b9c0d8"):varied(courses, 0.07):fade(0.8, 0, "#8990ad"):lined(courses, "#7a819f")
        :surface{ rough = 0.9 }:carved(courses, 0.015)
    local cap = run(joins, HALF + 0.03, H - 0.14, H):paint("#a3abc8"):facing({ 0, 0, 1 }, kit.seen("#c6ccdf"), 0.5, 0.8):surface{ rough = 0.85 }
    return { stone, cap }
end

return W
