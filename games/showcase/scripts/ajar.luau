-- A door drawn by a baked cell: `open` while a colonist is within `reach` of its tile's middle, else `shut`.
local Transform = gg.component("Transform")
local SheetClip = gg.component("SheetClip")

local Ajar = gg.declare("Ajar", {
    shut = "doors_00",
    open = "doors_02",
    -- The middle of its tile, and how near opens it, in tiles.
    at = vector.create(0, 0, 0),
    reach = 0.95,
})

function Ajar.tick(entity)
    local at, reach = entity[Ajar.at], entity[Ajar.reach]
    local cell = entity[Ajar.shut]
    for _, walker in gg.each("Walker") do
        local gap = walker[Transform.translation] - at
        if gap.x * gap.x + gap.y * gap.y < reach * reach then
            cell = entity[Ajar.open]
            break
        end
    end
    if entity[SheetClip.name] ~= cell then
        entity[SheetClip.name] = cell
    end
end

return Ajar
