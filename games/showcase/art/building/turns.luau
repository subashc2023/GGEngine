-- A building's four cells: as made, then turned a quarter, a half and three quarters clockwise, for a
-- player who turns it before placing it.
--
-- `parts` are made round the middle of its foot, which stands `middle` from the middle of its front-left tile, the
-- cell's origin. It reaches +x over its `columns` and +y over its `rows`.
return function(parts, columns: number, rows: number, middle)
    local cells = {}
    for quarters = 0, 3 do
        local at = if quarters % 2 == 0 then middle else { middle[2], middle[1], 0 }
        local turned = {}
        for _, part in parts do
            table.insert(turned, part:turned("z", -90 * quarters):moved(at))
        end
        table.insert(cells, turned)
    end
    return gg.several(cells)
end
