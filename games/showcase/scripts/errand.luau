-- An errand: has its colonist (a `Worker` of job kind 0) work a job at `inside` for `work` ticks,
-- then one at `outside`, and back, each a tile's column and row. So it passes the door between
-- them, opening it as it goes.
local Job = gg.component("Job")

local Errand = gg.declare("Errand", {
    inside = vector.create(9, 6, 0),
    outside = vector.create(19, 7, 0),
    work = 160,
    job = gg.entity,
    out = false,
})

function Errand.tick(entity)
    local job = entity[Errand.job]
    if gg.alive(job) then
        if not job[Job.done] then
            return
        end
        gg.despawn(job)
        entity[Errand.out] = not entity[Errand.out]
    end
    local at = if entity[Errand.out] then entity[Errand.outside] else entity[Errand.inside]
    entity[Errand.job] = gg.post_job(at.x, at.y, 0, { work = entity[Errand.work] })
end

return Errand
