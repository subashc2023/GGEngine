-- A building's four cells: as made, then turned a quarter, a half and three quarters clockwise, for a
-- player who turns it before placing it.
--
-- The origin is the middle of its front-left tile, and it reaches +x over its `columns` and +y over its
-- `rows`. Each turn moves it so that its new front-left tile's middle is the origin.
return function(parts, columns: number, rows: number)
    local cells = {}
    for quarters, shift in { {0, 0, 0}, {0, columns - 1, 0}, {columns - 1, rows - 1, 0}, {rows - 1, 0, 0} } do
        local turned = {}
        for _, part in parts do
            table.insert(turned, part:turned("z", -90 * (quarters - 1)):moved(shift))
        end
        table.insert(cells, turned)
    end
    return gg.several(cells)
end
