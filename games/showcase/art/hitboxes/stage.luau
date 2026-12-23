-- A stage's layer, 12.8 m wide and 6.4 m tall, in two square halves that lie side by side in a sheet: a cell is
-- 1,024 pixels at most. A part may be a function, given how far its half moves, for what must come last. Its parts stand with the fighters' feet at z = 0 and the yard's near edge below that.
local WIDE, UNDER = 6.4, 1.1
return function(parts)
    local half = function(name, x)
        local moved = {}
        local by = { x, 0, UNDER }
        for _, part in parts do
            if type(part) == "function" then
                for _, made in part(by) do table.insert(moved, made) end
            else
                table.insert(moved, part:moved(by))
            end
        end
        return { name = name, parts = moved }
    end
    return gg.several({ half("left", WIDE / 2), half("right", -WIDE / 2) }, 2)
end
