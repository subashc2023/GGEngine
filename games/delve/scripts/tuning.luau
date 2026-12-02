-- The numbers to tune, which every script reads. A save reloads each script that requires this, so
-- a change shows from the next tick. Speeds are in units (tiles) a second, times in seconds, and
-- health in half hearts.
return {
    hero = {
        speed = 4.2,
        -- Speed kept while a swing lasts.
        swinging = 0.35,
        health = 6,
        -- The most health a hero holds: five hearts.
        most = 10,
        -- How far ahead a swing's middle is, and how far round it a foe is hit.
        reach = 0.75,
        width = 0.7,
        swing = 0.16,
        -- Seconds between swings.
        cooldown = 0.3,
        -- Seconds a hit keeps the hero from the next one.
        safe = 1.0,
        knock = 9,
        -- How close the hero picks things up and opens doors and chests.
        near = 0.7,
        radius = 0.3,
    },

    -- How a downed hero gets back up: its partner stands within `near` for `time` seconds, and it
    -- comes back with `health`.
    revive = { near = 1.0, time = 2.0, health = 4 },

    -- What each kind of foe is: health in hits, `speed`, `radius` of its body, the half hearts a
    -- touch costs, and the chance it leaves a pickup.
    foes = {
        slime = { health = 2, speed = 2.6, radius = 0.32, damage = 1, drop = 0.35, row = 0 },
        bat = { health = 1, speed = 3.2, radius = 0.28, damage = 1, drop = 0.25, row = 1 },
        skeleton = { health = 4, speed = 1.9, radius = 0.32, damage = 2, drop = 0.5, row = 2 },
    },

    -- What a foe's hit does to it: the seconds it flashes and can't be hit again, and the speed it
    -- is knocked back at, which each tick keeps `kept` of.
    hit = { hurt = 0.25, knock = 8, kept = 0.82 },

    -- How far a foe sees the hero from.
    sight = 7,

    -- The time a hit slows the game to, and for how long, in seconds of the game.
    stop = { scale = 0.15, length = 0.02 },

    -- Which pickup a foe leaves, by chance: hearts, then coins.
    drops = { heart = 0.4 },
}
