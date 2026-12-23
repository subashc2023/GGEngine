-- gg.blob: a body with no bones to speak of, a slime that hops or a ghost that floats, and what it
-- does.
local kit = ...
local add, sub, times, mix = kit.add, kit.sub, kit.times, kit.mix
local sin, cos = kit.sin, kit.cos

local KNOWN = {
    height = { 0.6, 0.03, 30 }, wide = { 1, 0.4, 2.5 }, floats = { 0, 0, 1.5 }, eyes = { 1, 0.3, 3 }, apart = { 1, 0.4, 2 }, arms = { 0, 0, 2.5 },
    soft = { 1, 0, 2.5 }, walk = { 0, 0, 100 },
}
local LIKE = {
    slime = {},
    ghost = { height = 1, wide = 0.78, floats = 0.3, arms = 1, eyes = 1.15, soft = 0.6 },
}

local function shaped(set)
    local h = set.height
    local wide = h * 0.62 * set.wide
    local low = h * set.floats
    local m = { set = set, h = h, wide = wide, low = low }
    local p, places = {}, {}
    local bones = {
        body = { { 0, 0, low }, { 0, 0, low + h * 0.5 } },
        top = { { 0, 0, low + h * 0.5 }, { 0, 0, low + h }, "body" },
    }
    if set.floats > 0 then
        -- A head and shoulders over a tail that trails.
        p.shape = gg.ellipsoid({ 0, 0, low + h * 0.66 }, { wide * 0.84, wide * 0.74, h * 0.34 }):bone({ "body", "top" }, h * 0.3)
            :blend(gg.tube({
                { 0, 0, low + h * 0.56, wide * 0.62 }, { 0, h * 0.02, low + h * 0.32, wide * 0.44 }, { 0, h * 0.1, low + h * 0.1, wide * 0.24 }, { 0, h * 0.27, low - h * 0.06, wide * 0.03 },
            }):bone({ "body", "tail1", "tail2" }, h * 0.12), h * 0.12)
        bones.tail1 = { { 0, h * 0.03, low + h * 0.36 }, { 0, h * 0.1, low + h * 0.12 }, "body", loose = 0.35 }
        bones.tail2 = { { 0, h * 0.1, low + h * 0.12 }, { 0, h * 0.27, low - h * 0.06 }, "tail1", loose = 0.55 }
    else
        p.shape = gg.ellipsoid({ 0, 0, h * 0.42 }, { wide, wide * 0.94, h * 0.58 }):blend(gg.ellipsoid({ 0, 0, h * 0.12 }, { wide * 1.12, wide * 1.06, h * 0.2 }), h * 0.22)
            :above(0, h * 0.03):bone({ "body", "top" }, h * 0.3)
    end
    local eye = h * 0.105 * set.eyes
    local eye_z = low + h * (if set.floats > 0 then 0.68 else 0.52)
    local eye_x = wide * 0.36 * set.apart
    local at = p.shape:touch({ eye_x, -h * 3, eye_z }, { 0, 1, 0 })
    p.eyes = gg.ellipsoid(at, { eye * 0.82, eye * 0.5, eye * 1.1 }):bone("top"):mirrored()
    p.pupils = gg.ellipsoid(add(at, { -eye * 0.06, -eye * 0.3, 0 }), { eye * 0.46, eye * 0.32, eye * 0.66 }):bone("top"):mirrored()
    local mouth_z = eye_z - eye * 1.9
    local front = function(x, z) return p.shape:touch({ x, -h * 3, z }, { 0, 1, 0 }) end
    local side, middle = front(wide * 0.2, mouth_z + eye * 0.25), front(0, mouth_z)
    p.mouth = gg.tube({ { -side[1], side[2], side[3], eye * 0.2 }, { 0, middle[2], middle[3], eye * 0.32 }, { side[1], side[2], side[3], eye * 0.2 } }):bone("top")
    if set.arms > 0 then
        local shoulder = { wide * 0.66, -h * 0.04, low + h * 0.56 }
        local hand = add(shoulder, { h * 0.2 * set.arms, -h * 0.14 * set.arms, -h * 0.06 })
        p.arms = gg.tube({ { shoulder[1], shoulder[2], shoulder[3], h * 0.09 }, { mix(shoulder[1], hand[1], 0.6), mix(shoulder[2], hand[2], 0.5), hand[3] + h * 0.02, h * 0.075 }, { hand[1], hand[2], hand[3], h * 0.05 } })
            :bone("arm.l"):mirrored()
        bones["arm.l"] = { shoulder, hand, "body" }
        places["hand.l"] = { at = hand, wide = h * 0.06, bone = "arm.l" }
        places["hand.r"] = { at = { -hand[1], hand[2], hand[3] }, wide = h * 0.06, bone = "arm.r" }
    end
    places.middle = { at = { 0, 0, low + h * 0.45 }, wide = wide, bone = "body" }
    places.crown = { at = { 0, 0, low + h }, wide = wide, bone = "top" }
    places.face = { at = front(0, eye_z), wide = wide, bone = "top" }
    local whole = { "shape" }
    if p.arms then table.insert(whole, "arms") end
    return kit.body({ parts = p, places = places, bones = kit.sides(bones), whole = whole, groups = {}, melts = { arms = h * 0.06 }, melt = h * 0.05, measures = m }), m
end

-- A pose at time `t`: `up` and `back` in heights, `tall`, 1 at rest, `lean` forward, `side` over to its
-- left, the top's own `nod`, and `arms` raised.
local function posed(m, t, how)
    local soft = m.set.soft
    local tall = 1 + ((how.tall or 1) - 1) * soft
    local pose = {
        t, body = { move = { 0, (how.back or 0) * m.h, (how.up or 0) * m.h }, stretch = tall, turn = { how.lean or 0, how.side or 0, how.turn or 0 } },
        top = { turn = { how.nod or 0, (how.side or 0) * 0.6, 0 }, stretch = 1 + ((how.top or 1) - 1) * soft },
    }
    if m.set.floats > 0 then pose.tail1, pose.tail2 = {}, {} end
    if m.set.arms > 0 then
        for side, sign in { l = 1, r = -1 } do pose["arm." .. side] = { turn = { -(how.arms or 0), 0, 0 } } end
    end
    return pose
end

local function clips(m)
    local set, h = m.set, m.h
    local slow = math.clamp(math.sqrt(h / 0.6), 0.55, 2)
    local at = function(t, how) return posed(m, t, how) end
    local once = function(seconds, poses) return { seconds = seconds * slow, loops = false, poses = poses } end
    local floats = set.floats > 0
    local all = {}
    all.idle = function()
        if floats then
            return { seconds = 2.2 * slow, poses = {
                at(0, { up = 0.05, tall = 1.02, side = 2, arms = 6 }), at(0.25, { up = 0, tall = 1, nod = 2 }), at(0.5, { up = -0.05, tall = 0.98, side = -2, arms = -6 }), at(0.75, { up = 0, tall = 1, nod = -2 }),
            } }
        end
        return { seconds = 1.3 * slow, poses = { at(0, { tall = 1 }), at(0.3, { tall = 0.92, top = 0.97 }), at(0.62, { tall = 1.05, top = 1.03 }) } }
    end
    -- A hop: down, off the ground and stretched, then down again.
    local hop = function(speed, high, seconds)
        return { seconds = seconds, speed = speed, poses = {
            at(0, { tall = 0.7, top = 0.92, back = 0.02 }), at(0.16, { tall = 0.78, lean = 9, nod = -5 }), at(0.3, { tall = 1.24, top = 1.1, up = high * 0.35, lean = 13, nod = -6 }),
            at(0.5, { tall = 1.08, up = high, lean = 2 }), at(0.7, { tall = 1.14, top = 0.95, up = high * 0.38, lean = -7, nod = 5 }), at(0.82, { tall = 0.94, lean = -3 }), at(0.9, { tall = 0.72, top = 0.9 }),
        } }
    end
    all.walk = function()
        local speed = if set.walk > 0 then set.walk else 0.55 * math.sqrt(9.81 * h)
        if floats then
            return { seconds = 1.4 * slow, speed = speed, poses = {
                at(0, { up = 0.04, lean = 15, nod = -9, side = 3, arms = 24 }), at(0.5, { up = -0.04, lean = 19, nod = -12, side = -3, arms = 36 }),
            } }
        end
        return hop(speed, 0.34, 0.62 * slow)
    end
    all.jump = function()
        return once(0.4, { at(0, { tall = 0.62, top = 0.9 }), at(0.35, { tall = 1.38, top = 1.12, up = if floats then 0.2 else 0.06, arms = -40 }), at(1, { tall = 1.12, up = if floats then 0.2 else 0.04, arms = -20 }) })
    end
    all.fall = function()
        return { seconds = 0.4 * slow, poses = { at(0, { tall = 1.14, top = 1.05, arms = 40 }), at(0.5, { tall = 1.2, top = 1.09, arms = 60 }) } }
    end
    all.land = function()
        return once(0.45, { at(0, { tall = 1.1 }), at(0.2, { tall = 0.55, top = 0.85 }), at(0.48, { tall = 1.16, top = 1.05 }), at(0.72, { tall = 0.94 }), at(1, {}) })
    end
    all.attack = function()
        return once(0.55, {
            at(0, {}), at(0.32, { tall = 0.68, back = 0.14, lean = -14, nod = -8, arms = -50 }), at(0.48, { tall = 1.32, top = 1.12, back = -0.42, up = 0.16, lean = 26, nod = 8, arms = 60 }),
            at(0.6, { tall = 0.8, top = 0.92, back = -0.44, lean = 10, arms = 50 }), at(0.78, { tall = 1.08, back = -0.18, up = 0.08, lean = -5 }), at(1, {}),
        })
    end
    all.hurt = function()
        return once(0.4, { at(0, {}), at(0.2, { tall = 0.78, back = 0.14, lean = -18, nod = -12, side = 6, arms = -40 }), at(0.45, { tall = 1.14, back = 0.1, lean = 6, side = -5 }), at(0.72, { tall = 0.95, back = 0.03 }), at(1, {}) })
    end
    -- A slime melts flat and stays. A ghost thins out and is gone.
    all.die = function()
        if floats then
            local gone = posed(m, 1, { tall = 1.5, up = 0.7, arms = -90 })
            gone.body.scale = 0.02
            return once(1, { at(0, { lean = -10 }), at(0.25, { tall = 0.8, up = -0.08, lean = -16, arms = -30 }), at(0.6, { tall = 1.3, up = 0.25, arms = -80 }), gone })
        end
        return once(0.9, {
            at(0, { tall = 1.1, lean = -8 }), at(0.22, { tall = 0.5, top = 0.7 }), at(0.4, { tall = 0.86, top = 0.9 }), at(0.62, { tall = 0.3, top = 0.5 }), at(0.8, { tall = 0.34, top = 0.52 }), at(1, { tall = 0.26, top = 0.4 }),
        })
    end
    return all
end

return function(given)
    local set = kit.settings("blob", given, KNOWN, LIKE)
    local body, m = shaped(set)
    body.clips = clips(m)
    return body
end
