-- A seat or a bed: who takes it sits or lies down first, by its job's clip `first`, then does `after` for the rest
-- of the job. So nobody snaps into bed.
local Job = gg.component("Job")
local JobClip = gg.component("JobClip")

local Settles = gg.declare("Settles", {
    first = "sit",
    after = "eat",
    -- The ticks `first` takes.
    ticks = 26,
})

function Settles.tick(entity)
    local clip = if entity[Job.worked] < entity[Settles.ticks] then entity[Settles.first] else entity[Settles.after]
    if entity[JobClip.name] ~= clip then
        entity[JobClip.name] = clip
    end
end

return Settles
