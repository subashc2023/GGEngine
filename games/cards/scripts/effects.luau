-- Logs each fight's end, which the game sends the fight's entity as `FightEnded`. Card effects are
-- Rust's, so their numbers live in one place.
local Effects = gg.declare("Effects", { logged = 0 })

function Effects.received(entity, name, event)
    if name == "FightEnded" then
        print(if event.won then "Fight won" else "Fight lost")
        entity[Effects.logged] = entity[Effects.logged] + 1
    end
end

return Effects
