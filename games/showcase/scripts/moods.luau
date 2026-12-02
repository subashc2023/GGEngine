-- Moods: every `every` seconds, has its model's root cross-fade to its model's next clip, Survey,
-- then Walk, then Run, and round again, over `fade` seconds, through `gg.play`. `mood` is the clip
-- it's on, by its place among them, from 0. Each change is an event the entity sends itself
-- `every` seconds ahead.
local CLIPS = { "Survey", "Walk", "Run" }

local Moods = gg.declare("Moods", {
    every = 3,
    fade = 0.5,
    mood = 0,
})

function Moods.added(entity)
    gg.send(entity, "Mood", nil, { after = entity[Moods.every] })
end

function Moods.received(entity, name)
    if name ~= "Mood" then
        return
    end
    local mood = (entity[Moods.mood] + 1) % #CLIPS
    entity[Moods.mood] = mood
    gg.play(entity, CLIPS[mood + 1], entity[Moods.fade])
    gg.send(entity, "Mood", nil, { after = entity[Moods.every] })
end

return Moods
