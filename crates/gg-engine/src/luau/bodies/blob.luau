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
    -- However soft, it's never flatter than 0.45, or than it usually is there: its face would leave it.
    local by = function(size) return math.max(1 + (size - 1) * soft, if soft > 1 then math.min(size, 0.45) else 0) end
    local tall = by(how.tall or 1)
    local pose = {
        t, body = { move = { 0, (how.back or 0) * m.h, (how.up or 0) * m.h }, stretch = tall, turn = { how.lean or 0, how.side or 0, how.turn or 0 } },
        top = { turn = { how.nod or 0, (how.side or 0) * 0.6, 0 }, stretch = by(how.top or 1) },
    }
    if m.set.floats > 0 then pose.tail1, pose.tail2 = {}, {} end
    if m.set.arms > 0 then
        for side, sign in { l = 1, r = -1 } do pose["arm." .. side] = { turn = { -(how.arms or 0), 0, 0 } } end
    end
    return pose
end

-- What follows, in seconds: its top wobbles after the rest of it.
local TRAILS = { body = 0, top = 0.03, arm = 0.03, tail = 0.05 }

local function clips(m)
    local set, h = m.set, m.h
    local slow = math.clamp(math.sqrt(h / 0.6), 0.8, 2)
    local at = function(t, how) return posed(m, t, how) end
    -- What's done once. Its poses' times are seconds, of a body 0.6 m tall.
    local once = function(seconds, poses, grounded)
        return { seconds = seconds * slow, loops = false, poses = kit.trailing(seconds, poses, false, TRAILS), grounded = grounded }
    end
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
    -- A hop: down, off the ground and stretched, then down again. On the ground it stays where it landed, as
    -- its feet would, from `lands` of the cycle to `leaves`, and it catches up in the air.
    local hop = function(speed, high, seconds)
        local lands, leaves = -0.16, 0.22
        local middle, reach = (lands + leaves) / 2, speed * seconds / h
        local back = function(t)
            if t > leaves and t < 1 + lands then return reach * (leaves - middle) * cos(180 * (t - leaves) / (1 + lands - leaves)) end
            return reach * ((if t > 0.5 then t - 1 else t) - middle)
        end
        local held = function(t, how)
            how.back = back(t)
            return at(t, how)
        end
        return { seconds = seconds, speed = speed, poses = {
            held(0, { tall = 0.64, top = 0.9 }), held(0.09, { tall = 0.66, top = 0.92, lean = 5, nod = -3 }), held(0.17, { tall = 0.9, lean = 12, nod = -6 }), held(0.25, { tall = 1.3, top = 1.12, up = high * 0.16, lean = 15, nod = -6 }),
            held(0.36, { tall = 1.2, top = 1.06, up = high * 0.72, lean = 9 }), held(0.5, { tall = 1.02, up = high, lean = 1 }), held(0.66, { tall = 1.12, top = 0.97, up = high * 0.7, lean = -6, nod = 4 }),
            held(0.8, { tall = 1.24, top = 0.96, up = high * 0.1, lean = -9, nod = 5 }), held(0.86, { tall = 0.94, lean = -5 }), held(0.93, { tall = 0.68, top = 0.88, lean = -1 }),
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
        local up = if floats then 0.2 else 0.05
        return once(0.42, {
            at(0, { tall = 0.66, top = 0.92 }), at(0.08, { tall = 0.56, top = 0.88, arms = 10 }), at(0.17, { tall = 1.42, top = 1.14, up = up, arms = -44 }), at(0.28, { tall = 1.26, top = 1.08, up = up, arms = -34 }), at(0.42, { tall = 1.12, up = up, arms = -20 }),
        })
    end
    all.fall = function()
        return { seconds = 0.4 * slow, poses = { at(0, { tall = 1.14, top = 1.05, arms = 40 }), at(0.5, { tall = 1.2, top = 1.09, arms = 60 }) } }
    end
    all.land = function()
        return once(0.52, {
            at(0, { tall = 1.18, top = 1.05 }), at(0.07, { tall = 0.6, top = 0.88 }), at(0.14, { tall = 0.5, top = 0.82 }), at(0.21, { tall = 0.58, top = 0.86 }), at(0.32, { tall = 1.2, top = 1.08 }), at(0.42, { tall = 0.92, top = 0.97 }), at(0.52, {}),
        })
    end
    -- Down like a spring, where it waits, then at them, flat against what it hits, and a hop back.
    all.attack = function()
        local coil = function(t, far) return at(t, { tall = 0.7 - 0.1 * far, top = 0.95 - 0.05 * far, back = 0.14 + 0.05 * far, lean = -5 - 2 * far, nod = -12 - 7 * far, arms = -44 - 16 * far, up = if floats then 0.06 else 0 }) end
        return once(0.88, {
            at(0, {}), coil(0.13, 0), coil(0.27, 1),
            at(0.33, { tall = 1.38, top = 1.14, back = -0.2, up = 0.14, lean = 30, nod = 8, arms = 60 }),
            at(0.38, { tall = 0.82, top = 0.84, back = -0.5, up = 0.05, lean = 9, nod = 14, arms = 70 }), at(0.46, { tall = 0.66, top = 0.86, back = -0.52, lean = 3, nod = 10, arms = 58 }), at(0.55, { tall = 0.72, top = 0.9, back = -0.5, lean = 2, nod = 5, arms = 50 }),
            at(0.66, { tall = 1.16, top = 1.06, back = -0.26, up = 0.14, lean = -8, nod = -4, arms = 10 }), at(0.76, { tall = 0.84, top = 0.94, back = -0.02, lean = -2 }), at(0.83, { tall = 1.05 }), at(0.88, {}),
        })
    end
    all.hurt = function()
        local struck = function(t, far) return at(t, { tall = 1 - 0.32 * far, top = 1 - 0.08 * far, back = 0.22 * far, lean = (if floats then -22 else -7) * far, nod = (if floats then -14 else -24) * far, side = (if floats then 8 else 3) * far, arms = -46 * far }) end
        return once(0.52, { struck(0, 0.35), struck(0.07, 1), struck(0.17, 0.85), at(0.29, { tall = 1.2, top = 1.08, back = 0.08, lean = 7, nod = 5, side = -5 }), at(0.41, { tall = 0.93, back = 0.01, lean = -2 }), at(0.52, {}) })
    end
    -- A slime melts flat and stays. A ghost thins out and is gone.
    all.die = function()
        if floats then
            local gone = posed(m, 1.1, { tall = 1.5, up = 0.7, arms = -90 })
            gone.body.scale = 0.02
            return once(1.1, { at(0, { lean = -10 }), at(0.08, { tall = 0.76, back = 0.14, lean = -24, nod = -14, arms = -40 }), at(0.26, { tall = 0.72, up = -0.08, back = 0.12, lean = -12, nod = 14, arms = -20 }), at(0.4, { tall = 0.76, up = -0.09, back = 0.1, lean = -8, nod = 18, arms = -24 }),
                at(0.72, { tall = 1.3, up = 0.25, back = 0.06, nod = -10, arms = -80 }), gone })
        end
        return once(1.1, {
            at(0, { tall = 1.08, lean = -8 }), at(0.08, { tall = 1.32, top = 1.1, back = 0.08, up = 0.05, lean = -16, nod = -12 }), at(0.22, { tall = 0.42, top = 0.66 }), at(0.29, { tall = 0.4, top = 0.64 }), at(0.42, { tall = 0.82, top = 0.9, lean = 3 }),
            at(0.58, { tall = 0.36, top = 0.56 }), at(0.7, { tall = 0.42, top = 0.58 }), at(0.86, { tall = 0.32, top = 0.5 }), at(1.1, { tall = 0.3, top = 0.46 }),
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
