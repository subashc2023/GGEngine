-- A place where a villager does something, once its `Schedule` brings it here: `clip` of its character's,
-- facing `faces`, `lift` metres over the ground, as on a bed. A clip that ends plays again every `every` ticks.
return gg.declare("Station", {
    clip = "idle",
    faces = vector.create(0, -1, 0),
    lift = 0,
    every = 0,
})
