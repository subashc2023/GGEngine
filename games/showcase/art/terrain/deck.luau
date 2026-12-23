-- A bridge's deck. It gives a piece's planks with their piers, then its rails.
--
-- A piece joined on one side slopes up to it from the ground. One joined on two or more is the run,
-- half a metre up. A side has a rail when neither it nor the one across joins.
local kit = require("./kit")

local LOW, HIGH, THICK, RAIL = 0.08, 0.5, 0.1, 0.36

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
        return gg.slab(at, outline, wide, { axis = if across then "x" else "y" })
    end
    local function post(along: number, side: number, low: number, high: number, wide: number)
        local at = if across then {side, along, (low + high) / 2} else {along, side, (low + high) / 2}
        return gg.box(at, {wide, wide, high - low}, 0)
    end

    local boards = gg.bands(0.25, 0.026, if across then "y" else "x", 5)
    local planks = beam(0, 1, -THICK, THICK):paint("#96583e"):facing({0, 0, 1}, kit.seen("#d99a70"), 0.4, 0.7):varied(boards, 0.06)
        :lined(boards, "#a9694a"):surface{ rough = 0.85 }:carved(boards, 0.012)
    local rails, piers = {}, {}
    local railed = joins.count < 3 and not ((joins.up or joins.down) and (joins.left or joins.right))
    if railed then
        for _, side in {-0.45, 0.45} do
            table.insert(rails, beam(side, 0.08, RAIL - 0.09, 0.09))
            for _, along in {-0.44, 0.44} do
                local top = from + (to - from) * (along + 0.5)
                table.insert(rails, post(along, side, top - 0.02, top + RAIL + 0.05, 0.12))
            end
            if joins.count > 0 then
                table.insert(piers, post(0, side, 0, (from + to) / 2 - THICK / 2, 0.12))
            end
        end
        if joins.count == 0 then
            for _, along in {-0.45, 0.45} do
                table.insert(rails, gg.box({along, 0, LOW + RAIL - 0.045}, {0.08, 0.92, 0.09}, 0))
            end
        end
    end
    local function trim(shapes)
        return gg.join(shapes):paint("#8a5440"):facing({0, 0, 1}, "#b9805c", 0.4, 0.7):surface{ rough = 0.85 }
    end
    if #piers > 0 then
        planks = planks + trim(piers)
    end
    return planks, if #rails > 0 then trim(rails) else nil
end
