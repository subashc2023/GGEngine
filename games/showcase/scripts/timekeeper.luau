-- Change the time scale once per press, including a press and release between ticks.
local Timekeeper = gg.declare("Timekeeper", {
    least = 0.25,
    most = 4,
})

function Timekeeper.tick(entity)
    local faster = gg.action.pressed("Increase") ~= nil
    local slower = gg.action.pressed("Decrease") ~= nil
    if faster ~= slower then
        local by = if faster then 2 else 0.5
        gg.set_time_scale(math.clamp(gg.time_scale() * by, entity[Timekeeper.least], entity[Timekeeper.most]))
    end
end

return Timekeeper
