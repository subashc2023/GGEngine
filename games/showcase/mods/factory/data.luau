-- The showcase's items, recipes and machines: the factory scene's, and the fields scene's pump. Its
-- machines (`Machine`) name a machine and a recipe of these, and craft by them: a recipe's time is
-- in seconds, a machine's power in watts.
data.extend({
    { type = "item", name = "ore" },
    { type = "item", name = "plate" },
    { type = "recipe", name = "ore", time = 0.625, outputs = { ore = 1 } },
    { type = "recipe", name = "plate", time = 0.75, inputs = { ore = 1 }, outputs = { plate = 1 } },
    { type = "machine", name = "miner", power = 40, recipes = { "ore" } },
    -- A worn miner: a miner at under half its speed.
    { type = "machine", name = "worn miner", power = 40, speed = 0.45, recipes = { "ore" } },
    { type = "machine", name = "smelter", power = 60, recipes = { "plate" } },
    -- A pump: as it crafts, it takes a level of liquid a second from its tile of a tile world's
    -- fields, down to a quarter of a level. Its recipe makes nothing.
    { type = "recipe", name = "pump", time = 2 },
    {
        type = "machine",
        name = "pump",
        recipes = { "pump" },
        fields = { liquid = { rate = -1, floor = 0.25 } },
    },
})
