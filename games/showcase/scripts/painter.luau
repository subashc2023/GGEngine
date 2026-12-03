-- A painter of sand: while `Dig` is held, paints a circle of `radius` units of its brush where
-- `aim` points, on every sand grid; as `Place` is pressed, takes the next of `brushes`, names
-- separated by commas. A brush other than air pours only over air, and air digs out anything. It
-- shows its brush on its own Text. The showcase's layer sets `aim` to where the mouse points.
local Text = gg.component("Text")

local Painter = gg.declare("Painter", {
    aim = vector.create(0, 0, 0),
    brushes = "sand,water,oil,wood,fire,acid,air",
    brush = 1,
    radius = 0.6,
    painted = 0,
})

-- The brushes' names, in order.
local function names(entity)
    local found = {}
    for name in string.gmatch(entity[Painter.brushes], "[^,%s]+") do
        table.insert(found, name)
    end
    return found
end

function Painter.tick(entity)
    local brushes = names(entity)
    if #brushes == 0 then
        return
    end
    if gg.action.pressed("Place") ~= nil then
        entity[Painter.brush] = entity[Painter.brush] % #brushes + 1
    end
    local brush = brushes[(entity[Painter.brush] - 1) % #brushes + 1]
    if gg.action.held("Dig") then
        local over = if brush == "air" then nil else "air"
        entity[Painter.painted] += gg.paint_sand(entity[Painter.aim], entity[Painter.radius], brush, over)
    end
    local text = `BRUSH  {string.upper(brush)}   left mouse paints, right mouse changes`
    if entity[Text.text] ~= text then
        entity[Text.text] = text
    end
end

return Painter
