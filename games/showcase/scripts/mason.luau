-- A mason: a press of `Dig` takes down the `wall` where the pointer is (`Point`), leaving
-- `ground`, or builds a wall on ground there.
local Mason = gg.declare("Mason", {
    wall = "#",
    ground = " ",
    taken = 0,
    built = 0,
})

function Mason.tick(entity)
    local at = gg.action.point("Point")
    if at == nil or gg.action.pressed("Dig") == nil then
        return
    end
    local tile = gg.tile(at)
    if tile == entity[Mason.wall] then
        if gg.set_tile(at, entity[Mason.ground]) then
            entity[Mason.taken] += 1
        end
    elseif tile == entity[Mason.ground] then
        if gg.set_tile(at, entity[Mason.wall]) then
            entity[Mason.built] += 1
        end
    end
end

return Mason
