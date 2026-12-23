-- A bridge's deck. It gives a piece's planks with their piers, then its rails.
--
-- A piece joined on one side slopes up to it from the ground. One joined on two or more is the run,
-- half a metre up. A side has a rail when neither it nor the one across joins.
local kit = require("./kit")

local LOW, HIGH, THICK, RAIL = 0.08, 0.5, 0.08, 0.4

return function(joins)
    -- Which way it's crossed, and how high it is at that way's two ends.
    local across = (joins.up or joins.down) and not (joins.left or joins.right)
    local from, to = LOW, LOW
    if joins.count > 1 then
        from, to = HIGH, HIGH
    elseif joins.right or joins.up then
        to = HIGH
    elseif joins.left or joins.down then
        from = HIGH
    end
    -- A beam the way it's crossed, `side` metres to a side, over the planks' top by `lift`.
    local function beam(side: number, wide: number, lift: number, tall: number)
        local outline = {{-0.5, from + lift}, {0.5, to + lift}, {0.5, to + lift + tall}, {-0.5, from + lift + tall}}
        local at = if across then {side, 0, 0} else {0, side, 0}
        return gg.slab(at, outline, wide, { axis = if across then "x" else "y", rounded = 0.006 })
    end
    local function post(along: number, side: number, low: number, high: number)
        local at = if across then {side, along, (low + high) / 2} else {along, side, (low + high) / 2}
        return gg.box(at, {0.07, 0.07, high - low}, 0.008)
    end

    local travel, other = if across then "y" else "x", if across then "x" else "y"
    local planks = kit.wood(beam(0, 1, -THICK, THICK), "#85633f", other, travel, 0.125)
    local rails, piers = {}, {}
    local railed = joins.count < 3 and not ((joins.up or joins.down) and (joins.left or joins.right))
    if railed then
        for _, side in {-0.46, 0.46} do
            table.insert(rails, beam(side, 0.055, RAIL - 0.06, 0.06))
            for _, along in {-0.465, 0.465} do
                local top = from + (to - from) * (along + 0.5)
                table.insert(rails, post(along, side, top - 0.02, top + RAIL + 0.03))
            end
            if joins.count > 0 then
                table.insert(piers, post(0, side, 0, (from + to) / 2 - THICK / 2))
            end
        end
        if joins.count == 0 then
            for _, along in {-0.46, 0.46} do
                table.insert(rails, gg.box({along, 0, LOW + RAIL - 0.03}, {0.055, 0.92, 0.06}, 0.006))
            end
        end
    end
    local function trim(shapes)
        return gg.join(shapes):paint("#4b3522"):mottled(0.2, 12):surface{ rough = 0.8 }
    end
    if #piers > 0 then
        planks = planks + trim(piers)
    end
    return planks, if #rails > 0 then trim(rails) else nil
end
