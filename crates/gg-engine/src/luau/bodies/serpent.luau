-- gg.serpent: a long body with no legs, a snake's, a worm's or an eel's, and what it does.
local kit = ...
local add, sub, times, mix, smooth = kit.add, kit.sub, kit.times, kit.mix, kit.smooth
local sin, cos = kit.sin, kit.cos

local KNOWN = {
    long = { 1.6, 0.1, 60 }, thick = { 1, 0.3, 4 }, taper = { 1, 0, 1 }, head = { 1, 0.4, 2.5 }, muzzle = { 1, 0.2, 2.5 }, eyes = { 1, 0, 3 }, hood = { 0, 0, 2.5 },
    raised = { 1, 0, 1.6 }, wave = { 1, 0.2, 2 }, walk = { 0, 0, 100 },
}
local LIKE = {
    snake = {},
    cobra = { long = 1.8, hood = 1.2, raised = 1.4 },
    worm = { long = 1, thick = 1.9, taper = 0.35, head = 0.75, muzzle = 0.35, eyes = 0.8, raised = 0.5, wave = 0.55 },
    eel = { long = 1.4, thick = 1.15, taper = 0.85, raised = 0, wave = 1.1, muzzle = 0.8 },
}
-- Bones behind the middle, and ahead of it before the head.
local BACK, FRONT = 7, 3

local function shaped(set)
    local long = set.long
    local fat = long * 0.036 * set.thick
    local m = { set = set, long = long, fat = fat }
    local p, places = {}, {}
    local step = long * 0.62 / BACK
    local ahead = long * 0.3 / FRONT
    m.step, m.ahead = step, ahead
    local bones, trunk, names = {}, {}, {}
    local y = -ahead * FRONT
    for i = FRONT, 1, -1 do
        table.insert(trunk, { 0, y, fat, fat * (if i == FRONT then 0.8 else 0.95) })
        bones["fore" .. i] = { { 0, y + ahead, fat }, { 0, y, fat }, if i == 1 then "body1" else `fore{i - 1}` }
        table.insert(names, "fore" .. i)
        y = y + ahead
    end
    for i = 1, BACK do
        table.insert(trunk, { 0, y, fat, fat * (1 - set.taper * 0.92 * ((i - 1) / BACK) ^ 1.7) })
        bones["body" .. i] = { { 0, y, fat }, { 0, y + step, fat }, if i == 1 then nil else `body{i - 1}` }
        table.insert(names, "body" .. i)
        y = y + step
    end
    table.insert(trunk, { 0, y, fat * 0.7, fat * (1 - set.taper * 0.92) })
    p.trunk = gg.tube(trunk):bone(names, step * 0.6)
    local head = fat * 1.3 * set.head
    local neck = -ahead * FRONT
    local at = { 0, neck - head * 0.7, fat * 1.05 }
    local tip = neck - head * 1.3 - head * 1.0 * set.muzzle
    p.head = gg.ellipsoid(at, { head * 1.02, head * 1.15, head * 0.74 }):blend(gg.tube({ { 0, at[2] - head * 0.5, at[3], head * 0.66 }, { 0, tip + head * 0.4, at[3] - head * 0.08, head * 0.44 } }), head * 0.3):bone("head")
    p.jaw = gg.tube({ { 0, at[2] - head * 0.1, at[3] - head * 0.42, head * 0.5 }, { 0, tip + head * 0.42, at[3] - head * 0.34, head * 0.32 } }):bone("jaw")
    bones.head = { { 0, neck, fat }, { 0, tip, fat }, "fore" .. FRONT }
    bones.jaw = { { 0, at[2] + head * 0.2, at[3] - head * 0.3 }, { 0, tip, at[3] - head * 0.36 }, "head" }
    if set.eyes > 0 then
        local eye = head * 0.24 * set.eyes
        local from = { head * 2.6, at[2] - head * 1.7, at[3] + head * 1.5 }
        local on = p.head:touch(from, sub({ head * 0.2, at[2] - head * 0.4, at[3] + head * 0.1 }, from))
        p.eyes = gg.sphere(on, eye):bone("head"):mirrored()
        p.pupils = gg.ellipsoid(add(on, { eye * 0.55, -eye * 0.42, eye * 0.22 }), { eye * 0.42, eye * 0.42, eye * 0.62 }):bone("head"):mirrored()
    end
    p.tongue = (gg.capsule({ 0, tip + head * 0.6, at[3] - head * 0.22 }, { 0, tip - head * 0.55, at[3] - head * 0.24 }, head * 0.07)
        + gg.capsule({ 0, tip - head * 0.5, at[3] - head * 0.24 }, { head * 0.2, tip - head * 0.9, at[3] - head * 0.18 }, head * 0.055, head * 0.03):mirrored()):bone("tongue")
    bones.tongue = { { 0, tip + head * 0.6, at[3] - head * 0.22 }, { 0, tip - head * 0.6, at[3] - head * 0.22 }, "head" }
    if set.hood > 0 then
        local wide = fat * 1.9 * set.hood
        p.hood = gg.ellipsoid({ 0, neck + ahead * 0.55, fat }, { wide, ahead * 0.95, fat * 0.5 }):bone({ "fore2", "fore3", "head" }, ahead * 0.4)
    end
    m.head = head
    places.head = { at = at, wide = head, bone = "head" }
    places.crown = { at = add(at, { 0, 0, head * 0.74 }), wide = head, bone = "head" }
    places.mouth = { at = { 0, tip + head * 0.2, at[3] - head * 0.2 }, wide = head * 0.4, bone = "head" }
    places.middle = { at = { 0, 0, fat }, wide = fat, bone = "body1" }
    places.tail = { at = { 0, y, fat * 0.7 }, wide = fat * 0.3, bone = "body" .. BACK }
    local whole = { "trunk", "head", "jaw" }
    if p.hood then table.insert(whole, "hood") end
    return kit.body({ parts = p, places = places, bones = bones, whole = whole, groups = {},
        ridge = { points = { { 0, neck, fat }, { 0, y, fat * 0.7 } }, out = { 0, 0, 1 }, bones = names }, melts = { head = head * 0.4, jaw = head * 0.04, hood = fat * 0.8 }, melt = fat * 0.4, measures = m }), m
end

-- A pose at time `t` of all of the body, from `how`:
--
-- - `turn`: given a place along it from its front, in bones, the way it heads there, to its left.
-- - `rears`: how far its front is raised, 0 to 1. `look`: the head turned, whatever is under it.
-- - `jaw`: how far open. `tongue`: how far out, 0 to 1. `moved`: the whole, in metres.
local function posed(m, t, how)
    local turn = how.turn or function() return 0 end
    local rears = (how.rears or 0) * m.set.raised
    local pose = { t }
    local base = turn(FRONT)
    pose.body1 = { turn = { 0, 0, base }, move = how.moved or { 0, 0, 0 } }
    for i = 2, BACK do pose["body" .. i] = { turn = { 0, 0, turn(FRONT + i - 1) - turn(FRONT + i - 2) } } end
    -- Its front goes up in a curve, then level at the head.
    local up = { -52 * rears, -34 * rears, 14 * rears }
    local way, pitch = base, 0
    for i = 1, FRONT do
        local to = turn(FRONT - i) * (1 - 0.7 * math.min(rears, 1))
        pose["fore" .. i] = { turn = { up[i], 0, to - way } }
        way, pitch = to, pitch + up[i]
    end
    local look = how.look or { 0, 0, 0 }
    pose.head = { turn = { look[1] - pitch, 0, look[3] - way } }
    pose.jaw = { turn = { how.jaw or 0, 0, 0 } }
    pose.tongue = { stretch = 1, scale = math.max(how.tongue or 0, 0.02) }
    return pose
end

local function clips(m)
    local set, long = m.set, m.long
    local slow = math.clamp(math.sqrt(long / 1.6), 0.55, 2)
    local at = function(t, how) return posed(m, t, how) end
    local once = function(seconds, poses) return { seconds = seconds * slow, loops = false, poses = poses } end
    -- One wave and a bit along it, which goes to its tail as fast as it goes forward.
    local size = 44 * set.wave
    local waves = 1.25
    local bones = BACK + FRONT
    local wave = function(t, much)
        return function(i) return much * size * (0.55 + 0.45 * i / bones) * sin(360 * (t - waves * i / bones)) end
    end
    local all = {}
    all.idle = function()
        local held = function(t, sway, tongue)
            local lies = wave(0.12, 0.85)
            return at(t, { turn = function(i) return lies(i) + sway * math.max(1 - i / 4, 0) end, rears = 0.75 + sway * 0.004, look = { 4, 0, sway * 1.4 }, tongue = tongue })
        end
        return { seconds = 2.4 * slow, poses = { held(0, -6, 0), held(0.2, 0, 0), held(0.26, 2, 1), held(0.32, 3, 0.5), held(0.38, 4, 1), held(0.45, 6, 0), held(0.75, 0, 0) } }
    end
    all.walk = function()
        local speed = if set.walk > 0 then set.walk else 0.62 * long / slow
        -- What a wave's length comes to once it's bent.
        local across = long * 0.92 / waves * (1 - 0.00006 * size * size)
        return kit.round(across / speed, speed, 16, function(t)
            local way = wave(t, 1)
            return at(t, { turn = way, rears = 0.12, look = { 2, 0, way(0) * 0.25 }, tongue = if t > 0.6 and t < 0.75 then 1 else 0 })
        end)
    end
    all.attack = function()
        local lies = wave(0.12, 0.9)
        return once(0.6, {
            at(0, { turn = lies, rears = 0.75, look = { 4, 0, 0 } }),
            at(0.34, { turn = wave(0.12, 1.15), rears = 1.25, look = { 0, 0, 0 }, moved = { 0, long * 0.05, 0 }, jaw = 22 }),
            at(0.48, { turn = wave(0.12, 0.3), rears = 0.3, look = { -6, 0, 0 }, moved = { 0, -long * 0.16, 0 }, jaw = 46 }),
            at(0.56, { turn = wave(0.12, 0.26), rears = 0.26, look = { 8, 0, 0 }, moved = { 0, -long * 0.17, 0 }, jaw = 0 }),
            at(1, { turn = lies, rears = 0.75, look = { 4, 0, 0 } }),
        })
    end
    all.hurt = function()
        local lies = wave(0.12, 0.85)
        return once(0.45, {
            at(0, { turn = lies, rears = 0.75, look = { 4, 0, 0 } }),
            at(0.22, { turn = wave(0.3, 1.3), rears = 0.95, look = { -26, 0, 22 }, moved = { 0, long * 0.06, 0 }, jaw = 34 }),
            at(0.5, { turn = wave(0, 1.1), rears = 0.6, look = { 6, 0, -14 }, moved = { 0, long * 0.03, 0 }, jaw = 14 }),
            at(1, { turn = lies, rears = 0.75, look = { 4, 0, 0 } }),
        })
    end
    all.die = function()
        return once(1.1, {
            at(0, { turn = wave(0.12, 0.85), rears = 0.75, look = { -10, 0, 0 } }),
            at(0.2, { turn = wave(0.35, 1.3), rears = 1.1, look = { -40, 0, 20 }, jaw = 36 }),
            at(0.42, { turn = wave(0.05, 1.25), rears = 0.3, look = { 0, 0, -30 }, jaw = 24 }),
            at(0.6, { turn = wave(0.24, 0.9), rears = 0, look = { 0, 0, 24 }, jaw = 20 }),
            at(0.8, { turn = wave(0.18, 0.75), rears = 0, look = { 0, 0, 16 }, jaw = 20 }),
            at(1, { turn = wave(0.18, 0.72), rears = 0, look = { 0, 0, 16 }, jaw = 18 }),
        })
    end
    return all
end

return function(given)
    local set = kit.settings("serpent", given, KNOWN, LIKE)
    local body, m = shaped(set)
    body.clips = clips(m)
    return body
end
