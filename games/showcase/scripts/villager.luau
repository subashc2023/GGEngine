-- A villager: counts the places its `Schedule` brings it to, and keeps the last one's name, from
-- the `Arrived` events the schedule sends ("" for a point).
local Villager = gg.declare("Villager", {
    arrivals = 0,
    place = "",
})

function Villager.received(entity, name, event)
    if name == "Arrived" then
        entity[Villager.arrivals] += 1
        entity[Villager.place] = event.place
    end
end

return Villager
