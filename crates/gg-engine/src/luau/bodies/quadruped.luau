-- gg.quadruped: a body on four legs, from a mouse to a horse, and what it does.
--
-- Its front legs' bones are named as a biped's arms are: `upper`, `fore` and `hand`.
local kit = ...
local add, sub, times, mix, smooth, turned = kit.add, kit.sub, kit.times, kit.mix, kit.smooth, kit.turned
local sin, cos = kit.sin, kit.cos

local KNOWN = {
    height = { 0.8, 0.05, 30 }, long = { 1, 0.5, 2.5 }, build = { 1, 0.4, 2.5 }, belly = { 0, 0, 1.5 },
    legs = { 1, 0.4, 1.4 }, limbs = { 1, 0.4, 2.5 }, feet = { "paw", { "paw", "hoof" } },
    neck = { 1, 0.1, 4.5 }, up = { 35, -20, 85 }, head = { 1, 0.4, 2.5 }, muzzle = { 1, 0.2, 2.5 }, snout = { 1, 0.5, 2.5 }, eyes = { 1, 0.3, 3 },
    ears = { "pointed", { "pointed", "round", "long", "floppy", "none" } }, front = { 1, 0.6, 2 },
    tail = { 1, 0, 3.5 }, lift = { -35, -90, 80 }, bush = { 1, 0.2, 4 },
    bounce = { 1, 0, 3 }, walk = { 0, 0, 100 }, run = { 0, 0, 200 },
}
local LIKE = {
    wolf = {},
    dog = { height = 0.6, long = 0.95, muzzle = 0.8, up = 50, lift = 35, ears = "floppy", bush = 0.7 },
    cat = { height = 0.3, long = 1.15, build = 0.8, head = 1.25, muzzle = 0.4, neck = 0.78, up = 40, tail = 1.43, lift = 35, bush = 0.5 },
    horse = { height = 1.5, long = 0.95, build = 0.9, feet = "hoof", neck = 1.72, up = 52, head = 0.85, muzzle = 1.5, tail = 0.86, lift = -68, bush = 1.8, limbs = 0.85 },
    deer = { height = 1.1, long = 0.92, build = 0.78, feet = "hoof", neck = 1.67, up = 62, head = 0.75, muzzle = 1.1, ears = "long", tail = 0.26, lift = 20, limbs = 0.7 },
    cow = { height = 1.4, long = 1.15, build = 1.2, belly = 0.4, feet = "hoof", neck = 1, up = 18, head = 1, muzzle = 1.2, snout = 1.5, ears = "floppy", tail = 1, lift = -82, bush = 0.4 },
    pig = { height = 0.6, long = 1.2, build = 1.45, belly = 0.4, legs = 0.72, feet = "hoof", neck = 0.5, up = 8, head = 1.25, muzzle = 0.7, snout = 1.45, tail = 0.31, lift = 30, bush = 0.4 },
    bear = { height = 1.2, long = 1.1, build = 1.45, belly = 0.3, legs = 0.85, neck = 0.83, up = 12, head = 1.1, muzzle = 0.75, snout = 1.25, ears = "round", tail = 0.14, limbs = 1.7 },
    mouse = { height = 0.12, long = 1.5, build = 1.4, legs = 0.6, neck = 0.39, up = 14, head = 1.5, muzzle = 0.9, ears = "round", tail = 2.29, lift = -8, bush = 0.35, limbs = 0.8 },
}

local function measured(set)
    local h = set.height
    local m = { set = set, h = h }
    local thick = h * 0.2 * set.build
    m.thick = thick
    -- Longer legs lift the trunk off the ground. It stays as high as its height.
    m.long = h * 0.98 * set.long
    m.front, m.rear = -m.long * 0.46, m.long * 0.46
    m.chest_z = h - thick * 1.02
    m.rump_z = h * 0.985 - thick * 0.95
    -- Legs from the ground up: the wrist and the hock are its ankles.
    m.shoulder = { thick * 0.62, m.front - h * 0.03, mix(m.chest_z, h * 0.62, 0.6) }
    m.hip = { thick * 0.55, m.rear, mix(m.rump_z, h * 0.68, 0.5) }
    local low = math.clamp(set.legs, 0.4, 1.4)
    m.wrist = { thick * 0.6, m.front, h * 0.13 * low }
    m.elbow = { thick * 0.64, m.front + h * 0.1, mix(m.wrist[3], m.shoulder[3], 0.55) }
    m.hock = { thick * 0.58, m.rear + h * 0.115, h * 0.23 * low }
    m.knee = { thick * 0.66, m.rear - h * 0.085, mix(m.hock[3], m.hip[3], 0.52) }
    m.ball_front, m.ball_back = h * 0.045, h * 0.1
    m.limb = h * 0.052 * set.limbs * (0.6 + 0.4 * set.build)
    m.head = h * 0.19 * set.head
    m.neck = h * (set.neck * 0.36)
    m.withers = { 0, m.front + h * 0.02, m.chest_z + thick * 0.45 }
    m.poll = add(m.withers, times({ 0, -cos(set.up), sin(set.up) }, m.neck + thick * 0.55))
    -- The head hangs forward and down from the neck.
    m.dips = math.clamp(18 + set.up * 0.35, 8, 48)
    m.muzzle = m.head * 1.15 * set.muzzle
    m.leg = m.hip[3]
    m.arm_long = kit.long(sub(m.elbow, m.shoulder)) + kit.long(sub(m.wrist, m.elbow))
    m.leg_long = kit.long(sub(m.knee, m.hip)) + kit.long(sub(m.hock, m.knee))
    m.reach = h * (0.55 + 0.45 * set.legs)
    return m
end

local function shaped(m)
    local set, h, thick, head, limb = m.set, m.h, m.thick, m.head, m.limb
    local p, places = {}, {}
    local round = set.belly * thick * 0.35

    -- A heavy front stands over the rump and hangs lower.
    local heavy = set.front
    p.chest = gg.ellipsoid({ 0, m.front + m.long * 0.12, m.chest_z }, { thick * 0.86 * heavy, m.long * 0.3, thick * 1.05 * heavy }):blend(
        gg.ellipsoid({ 0, m.front + h * 0.03, m.chest_z + thick * (0.45 + (heavy - 1) * 1.1) }, { thick * 0.6 * heavy, h * 0.13 * heavy, thick * 0.55 }), thick * 0.5):bone("chest")
    p.belly = gg.ellipsoid({ 0, m.long * 0.08, (m.chest_z + m.rump_z) / 2 - round * 0.7 + thick * 0.08 },
        { thick * 0.76 + round * 0.6, m.long * 0.36, thick * 0.8 + round * 0.7 }):bone({ "hips", "chest" }, m.long * 0.3)
    p.hips = gg.ellipsoid({ 0, m.rear - h * 0.04, m.rump_z }, { thick * 0.82, m.long * 0.22 + h * 0.03, thick * 0.9 }):bone("hips")

    local along = sub(m.poll, m.withers)
    local up = function(share) return add(m.withers, times(along, share)) end
    local nape = up(0.02)
    p.neck = gg.tube({
        { 0, nape[2] + thick * 0.2, nape[3] - thick * 0.28, thick * 0.74 },
        { 0, up(0.5)[2], up(0.5)[3] - thick * 0.05, mix(thick * 0.55, head * 0.8, 0.45) },
        { 0, m.poll[2], m.poll[3], head * 0.72 },
    }):bone({ "chest", "neck", "head" }, thick * 0.6)

    -- The head is made level, its skull at the poll, then dipped.
    local dip = function(shape) return shape:turned("x", m.dips, m.poll) end
    local place = function(at) return add(m.poll, turned(at, { m.dips, 0, 0 })) end
    local x, y, z = m.poll[1], m.poll[2], m.poll[3]
    local skull = gg.ellipsoid({ x, y - head * 0.25, z }, { head * 0.86, head * 1.05, head * 0.84 })
    local nose = y - head * 0.95 - m.muzzle
    local broad = (if set.feet == "hoof" then 0.48 else 0.42) * set.snout
    p.head = dip(skull:blend(gg.tube({
        { x, y - head * 0.7, z - head * 0.1, head * 0.62 },
        { x, mix(y - head * 0.7, nose, 0.55), z - head * 0.2, head * mix(0.62, broad, 0.6) },
        { x, nose + head * 0.2, z - head * 0.26, head * broad },
    }), head * 0.35)):bone("head")
    p.jaw = dip(gg.tube({
        { x, y - head * 0.35, z - head * 0.5, head * 0.36 },
        { x, mix(y - head * 0.6, nose, 0.5), z - head * 0.58, head * 0.29 },
        { x, nose + head * 0.34, z - head * 0.56, head * 0.22 },
    })):bone("jaw")
    local tip = place({ 0, nose - y + head * 0.2 - head * broad * 0.9, -head * 0.16 })
    local wet = head * 0.2 * set.snout ^ 1.6
    p.nose = gg.ellipsoid(tip, { wet, head * 0.14, wet * 0.72 }):bone("head")
    -- Eyes look out and forward, on the skull's own surface.
    local eye = head * 0.17 * set.eyes
    local from = place({ head * 2, -head * 1.6, head * 0.3 })
    local eye_at = p.head:touch(from, sub(place({ 0, -head * 0.42, head * 0.2 }), from))
    p.eyes = gg.ellipsoid({ 0, 0, 0 }, { eye * 0.55, eye * 0.85, eye }):turned("z", -32):moved(eye_at):bone("head"):mirrored()
    p.pupils = gg.ellipsoid({ eye * 0.33, -eye * 0.2, 0 }, { eye * 0.36, eye * 0.45, eye * 0.68 }):turned("z", -32):moved(eye_at)
        :bone("head"):mirrored()

    local base = place({ head * 0.5, head * 0.1, head * 0.62 })
    local ear_end
    local function ear(length, out, back, wide)
        ear_end = add(base, times({ sin(out), sin(back) * cos(out), cos(back) * cos(out) }, length))
        return gg.slab({ 0, 0, 0 }, { { -wide, 0 }, { -wide * 0.85, length * 0.45 }, { 0, length }, { wide * 0.85, length * 0.45 }, { wide, 0 } },
            head * 0.16, { bevel = head * 0.05, rounded = head * 0.05, smooth = false }):cut(
            gg.ellipsoid({ 0, -head * 0.1, length * 0.36 }, { wide * 0.5, head * 0.09, length * 0.34 }), head * 0.03)
            :turned("x", -back):turned("y", out):moved(base):bone("ear.l"):mirrored()
    end
    if set.ears == "pointed" then
        p.ears = ear(head * 0.95, 16, 4, head * 0.34)
    elseif set.ears == "long" then
        p.ears = ear(head * 1.5, 48, 14, head * 0.32)
    elseif set.ears == "round" then
        ear_end = add(base, { head * 0.25, 0, head * 0.5 })
        p.ears = gg.ellipsoid(add(base, { head * 0.12, 0, head * 0.16 }), { head * 0.4, head * 0.12, head * 0.42 }):cut(
            gg.ellipsoid(add(base, { head * 0.12, -head * 0.12, head * 0.18 }), { head * 0.24, head * 0.1, head * 0.26 }), head * 0.04)
            :bone("ear.l"):mirrored()
    elseif set.ears == "floppy" then
        ear_end = add(base, { head * 0.65, 0, -head * 0.7 })
        p.ears = gg.tube({
            { base[1] - head * 0.05, base[2], base[3] - head * 0.1, head * 0.16 },
            { base[1] + head * 0.38, base[2], base[3] - head * 0.1, head * 0.22 },
            { ear_end[1] - head * 0.06, base[2], ear_end[3], head * 0.2 },
        }):scaled({ 1, 0.7, 1 }, base):bone("ear.l"):mirrored()
    end

    -- A tail of three bones, which swing by themselves.
    local root = { 0, m.rear + m.long * 0.17 + h * 0.03, m.rump_z + thick * 0.42 }
    local length = h * (set.tail * 0.7)
    local bones = {
        hips = { { 0, m.rear, m.hip[3] }, { 0, 0.04 * h, (m.chest_z + m.rump_z) / 2 } },
        chest = { { 0, 0.04 * h, (m.chest_z + m.rump_z) / 2 }, { 0, m.front, m.chest_z }, "hips" },
        neck = { m.withers, m.poll, "chest" },
        head = { m.poll, tip, "neck" },
        jaw = { place({ 0, -head * 0.2, -head * 0.45 }), place({ 0, nose - y + head * 0.3, -head * 0.56 }), "head" },
        ["upper.l"] = { m.shoulder, m.elbow, "chest" },
        ["fore.l"] = { m.elbow, m.wrist, "upper.l" },
        ["hand.l"] = { m.wrist, { m.wrist[1], m.wrist[2] - m.ball_front, 0 }, "fore.l" },
        ["thigh.l"] = { m.hip, m.knee, "hips" },
        ["shin.l"] = { m.knee, m.hock, "thigh.l" },
        ["foot.l"] = { m.hock, { m.hock[1], m.hock[2] - m.ball_back, 0 }, "shin.l" },
    }
    if ear_end then
        bones["ear.l"] = { base, ear_end, "head", loose = if set.ears == "floppy" then 0.45 else 0.16 }
    end
    if set.tail > 0 then
        local points, at = { root }, root
        for i, bend in { 0, 14, 30 } do
            -- It droops, or curls up, toward its end.
            local lift = set.lift + (if set.lift > 0 then bend else -bend * 0.4)
            at = add(at, times({ 0, cos(lift), sin(lift) }, length / 3))
            points[i + 1] = at
            bones["tail" .. i] = { points[i], at, if i == 1 then "hips" else `tail{i - 1}`, loose = 0.2 + 0.12 * i }
        end
        local fat = head * 0.2 * set.bush
        p.tail = gg.tube({
            { 0, points[1][2] - h * 0.05, points[1][3] - h * 0.01, fat * mix(0.9, 0.6, math.min(set.bush, 1.5) / 1.5) },
            { 0, points[2][2], points[2][3], fat * 0.95 },
            { 0, points[3][2], points[3][3], fat },
            { 0, points[4][2], points[4][3], fat * 0.35 },
        }):bone({ "tail1", "tail2", "tail3" }, length * 0.12)
        places.tail = { at = points[4], wide = fat, bone = "tail3" }
    end

    p.upper = gg.capsule(add(m.shoulder, { -thick * 0.16, 0, 0 }), m.elbow, thick * 0.46, limb * 1.35):bone("upper.l"):mirrored()
    p.fore = gg.capsule(m.elbow, m.wrist, limb * 1.2, limb * 0.78):bone("fore.l"):mirrored()
    p.thigh = gg.capsule(add(m.hip, { -thick * 0.1, 0, 0 }), m.knee, thick * 0.6, limb * 1.4):bone("thigh.l"):mirrored()
    p.shin = gg.capsule(m.knee, m.hock, limb * 1.35, limb * 0.72):bone("shin.l"):mirrored()
    local function foot(ankle, ball, bone)
        local x, y = ankle[1], ankle[2] - ball
        if set.feet == "hoof" then
            local cannon = gg.capsule(ankle, { x, y + limb * 0.1, h * 0.07 }, limb * 0.78, limb * 0.68)
            return cannon:bone(bone):mirrored(),
                gg.cylinder({ x, y - limb * 0.25, 0 }, { x, y, h * 0.075 }, limb * 1.2, limb * 0.82, limb * 0.2):above(0):bone(bone):mirrored()
        end
        local wide = limb * 1.25
        local pad = gg.ellipsoid({ x, y - limb * 0.35, wide * 0.62 }, { wide, wide * 1.4, wide * 0.8 })
        local toes = gg.ellipsoid({ x + wide * 0.4, y - limb * 1.35, wide * 0.42 }, { wide * 0.42, wide * 0.6, wide * 0.5 })
            + gg.ellipsoid({ x - wide * 0.4, y - limb * 1.35, wide * 0.42 }, { wide * 0.42, wide * 0.6, wide * 0.5 })
        return gg.capsule(ankle, { x, y, wide * 0.6 }, limb * 0.76, limb * 0.74):blend(pad:blend(toes, limb * 0.3), limb * 0.8)
            :above(0):bone(bone):mirrored(), nil
    end
    local hooves_front, hooves_back
    p.hand, hooves_front = foot(m.wrist, m.ball_front, "hand.l")
    p.foot, hooves_back = foot(m.hock, m.ball_back, "foot.l")
    if hooves_front then p.hooves = hooves_front + hooves_back end

    places.head = { at = place({ 0, -head * 0.25, 0 }), wide = head * 0.86, bone = "head" }
    places.crown = { at = place({ 0, -head * 0.1, head * 0.84 }), wide = head * 0.86, bone = "head" }
    places.brow = { at = place({ 0, -head * 0.8, head * 0.66 }), wide = head * 0.86, bone = "head" }
    places.nose = { at = tip, wide = head * broad, bone = "head" }
    places.mouth = { at = place({ 0, nose - y + head * 0.3, -head * 0.42 }), wide = head * broad, bone = "jaw" }
    places.neck = { at = up(0.5), wide = mix(thick * 0.55, head * 0.8, 0.45), bone = "neck", round = { "neck" }, along = along }
    places.mane = { at = add(up(0.55), { 0, sin(set.up) * thick * 0.5, cos(set.up) * thick * 0.5 }), wide = thick * 0.5, bone = "neck" }
    places.withers = { at = { 0, m.front + m.long * 0.08, m.chest_z + thick * 1.05 }, wide = thick * 0.86, bone = "chest" }
    places.chest = { at = { 0, m.front - m.long * 0.17, m.chest_z }, wide = thick * 0.86 * heavy, bone = "chest" }
    places.girth = { at = { 0, m.front + m.long * 0.24, m.chest_z }, wide = thick * 0.86 * heavy, bone = "chest", round = { "trunk" }, along = { 0, 1, 0 } }
    places.back = { at = { 0, m.long * 0.06, (m.chest_z + m.rump_z) / 2 + thick * 0.95 }, wide = thick * 0.8, bone = "chest" }
    places.rump = { at = { 0, m.rear, m.rump_z + thick * 0.9 }, wide = thick * 0.82, bone = "hips" }
    places.root = { at = root, wide = head * 0.2 * set.bush, bone = "hips" }
    for side, sign in { l = 1, r = -1 } do
        local at = function(v) return { v[1] * sign, v[2], v[3] } end
        places["shoulder." .. side] = { at = at(m.shoulder), wide = thick * 0.46, bone = "upper." .. side }
        places["wrist." .. side] = { at = at(add(m.wrist, { 0, 0, limb })), wide = limb * 0.8, bone = "fore." .. side, round = { "fore" } }
        places["hip." .. side] = { at = at(m.hip), wide = thick * 0.6, bone = "thigh." .. side }
        places["hock." .. side] = { at = at(add(m.hock, { 0, 0, limb })), wide = limb * 0.75, bone = "shin." .. side, round = { "shin" } }
        places["tusk." .. side] = { at = at(place({ head * broad * 0.72, nose - y + head * 0.42, -head * 0.42 })), wide = head * broad, bone = "head" }
        places["horn." .. side] = { at = at(place({ head * 0.42, -head * 0.12, head * 0.66 })), wide = head * 0.34, bone = "head" }
        places["ear." .. side] = { at = at(base), wide = head * 0.34, bone = "head" }
    end

    local both = kit.sides(bones)
    local melts = {
        chest = thick * 0.6, belly = thick * 0.6, hips = thick * 0.6, neck = thick * 0.5, upper = thick * 0.35, thigh = thick * 0.35,
        head = head * 0.35, jaw = head * 0.05, tail = head * 0.2, ears = head * 0.1, fore = limb * 0.7, shin = limb * 0.7, hand = limb * 0.5, foot = limb * 0.5,
    }
    local whole = { "chest", "belly", "hips", "thigh", "shin", "foot", "upper", "fore", "hand", "neck", "head", "jaw" }
    if p.ears then table.insert(whole, "ears") end
    if p.tail then table.insert(whole, "tail") end
    return kit.body({ parts = p, places = places, bones = both, whole = whole, melts = melts, melt = limb, measures = m,
        ridge = {
            points = { m.poll, m.withers, { 0, m.long * 0.05, m.chest_z }, { 0, m.rear, m.rump_z }, root },
            out = { 0, 0, 1 }, bones = { "head", "neck", "chest", "hips" },
        },
        groups = {
            trunk = { "chest", "belly", "hips" }, legs = { "upper", "fore", "hand", "thigh", "shin", "foot" },
            front = { "upper", "fore", "hand" }, hind = { "thigh", "shin", "foot" },
        } })
end

-- Where the top of a leg is once the body has turned as `how` says.
local function top_of(m, how, sign, front)
    local spine, tilt = { 0, m.rear, m.hip[3] }, how.tilt or { 0, 0, 0 }
    local joint = if front then m.shoulder else m.hip
    local start = { joint[1] * sign, joint[2], joint[3] }
    if front then
        local bend = { 0, 0.04 * m.h, (m.chest_z + m.rump_z) / 2 }
        start = add(bend, turned(sub(start, bend), how.chest or { 0, 0, 0 }))
    end
    return add(add(spine, times(how.hips or { 0, 0, 0 }, m.h)), turned(sub(start, spine), tilt))
end

-- A pose at time `t` of how the body stands, all of it, from `how`. Lengths are shares of its height.
--
-- - `hips`: moved to its left, back and up. `tilt`: turned, about its hips. `chest`: turned from them.
-- - `neck`: turned from the chest. `look`: the head turned, whatever is under it. `jaw`: how far open.
-- - `fl`, `fr`, `hl`, `hr`: a front or a hind foot. `y` back and `z` up from rest, `x` out, and its
--   `pitch`. Or `hang`, where its ankle is from its shoulder or hip, as the body is turned.
-- - `wag`: the tail turned to its left, and `tail`, up.
local function posed(m, t, how)
    local h = m.h
    local tilt, chest, neck = how.tilt or { 0, 0, 0 }, how.chest or { 0, 0, 0 }, how.neck or { 0, 0, 0 }
    local moved = times(how.hips or { 0, 0, 0 }, h)
    local pose = {
        t,
        hips = { move = moved, turn = tilt },
        chest = { turn = chest },
        neck = { turn = neck },
        head = { turn = sub(how.look or { 0, 0, 0 }, add(tilt, add(chest, neck))) },
        jaw = { turn = { how.jaw or 0, 0, 0 } },
    }
    if m.set.tail > 0 then
        for i = 1, 3 do pose["tail" .. i] = { turn = { how.tail or 0, 0, (how.wag or 0) * (0.5 + 0.25 * i) } } end
    end
    if m.set.ears ~= "none" then
        for _, side in { "l", "r" } do pose["ear." .. side] = { turn = { how.ears or 0, 0, 0 } } end
    end
    local function leg(name, sign, front)
        local foot = how[name] or {}
        local rest = if front then m.wrist else m.hock
        local to = { (rest[1] + (foot.x or 0) * h) * sign, rest[2] + (foot.y or 0) * h, rest[3] + (foot.z or 0) * h }
        local turn = { foot.pitch or 0, 0, 0 }
        if foot.hang then
            local hang = times({ foot.hang[1] * sign, foot.hang[2], foot.hang[3] }, h)
            if front then
                hang = turned(hang, chest)
                turn[1] += chest[1]
            end
            to = add(top_of(m, how, sign, front), turned(hang, tilt))
            turn = kit.along(tilt, turn[1])
        end
        local side = if sign > 0 then ".l" else ".r"
        if front then
            pose["upper" .. side] = { move = { 0, (foot.y or 0) * h * 0.28, 0 } }
            pose["fore" .. side] = { to = to }
            pose["hand" .. side] = { turn = turn }
        else
            pose["shin" .. side] = { to = to }
            pose["foot" .. side] = { turn = turn }
        end
    end
    leg("fl", 1, true)
    leg("fr", -1, true)
    leg("hl", 1, false)
    leg("hr", -1, false)
    return pose
end

-- A gait at `speed`: `lands` is when in it each foot does.
local function going(m, speed, gait)
    local h, set = m.h, m.set
    local reach = m.reach
    local stride = gait.stride * reach
    local seconds = stride / speed
    local step = function(phase, front)
        local ankle, ball = m.hock[3], m.ball_back
        if front then ankle, ball = m.wrist[3], m.ball_front end
        local back, up, pitch = kit.step(phase, {
            stride = stride, planted = gait.planted, lifted = gait.lifted * reach, lands = 0,
            leaves = if front then gait.leaves * 1.25 else gait.leaves, heel = 0, ball = ball, ankle = ankle,
        })
        -- A front foot folds back as it's lifted.
        if front and pitch > 0 then pitch = pitch * 1.3 end
        return { y = back / h + (gait.under or 0) * (if front then 1 else -1), z = up / h, pitch = pitch, x = gait.narrow }
    end
    return kit.round(seconds, speed, math.clamp(math.round(seconds * 30), 10, 24), function(t)
        local wave = function(turns, late) return cos(360 * (turns * t - (late or 0))) end
        local how = gait.pose(wave, set.bounce)
        how.fl, how.fr = step(t - gait.lands.fl, true), step(t - gait.lands.fr, true)
        how.hl, how.hr = step(t - gait.lands.hl), step(t - gait.lands.hr)
        -- Low enough for the legs on the ground to reach it.
        local short = 0
        for name, late in gait.lands do
            if (t - late) % 1 > gait.planted then continue end
            local foot, sign, front = how[name], if string.sub(name, 2) == "l" then 1 else -1, string.sub(name, 1, 1) == "f"
            local rest = if front then m.wrist else m.hock
            local long = if front then m.arm_long else m.leg_long
            local start = top_of(m, how, sign, front)
            if front then start[2] += foot.y * h * 0.28 end
            local to = { (rest[1] + foot.x * h) * sign, rest[2] + foot.y * h, rest[3] + foot.z * h }
            short = math.max(short, kit.short(start, to, long * 0.985))
        end
        how.hips[3] -= short / h
        return posed(m, t, how)
    end)
end

-- What goes first and what follows, in seconds. A lunge starts at the haunches and gets to the jaws last.
-- The feet keep the time of the pose.
local TRAILS = { hips = -0.02, chest = -0.01, neck = 0, head = 0.01, tail = 0.05, ear = 0.03 }
-- The same as it falls over: its neck and its head get there after its back.
local FALLS = { hips = -0.02, neck = 0.04, head = 0.07, jaw = 0.07, tail = 0.08, ear = 0.1 }

local function clips(m)
    local set = m.set
    local pace = math.sqrt(9.81 * m.leg)
    -- A smaller body does all it does quicker, but not so quick that its poses don't show.
    local slow = math.clamp(math.sqrt(m.h / 0.8), 0.75, 1.8)
    local at = function(t, how) return posed(m, t, how) end
    -- What's done once. Its poses' times are seconds, of a body 0.8 m tall.
    local once = function(seconds, poses, grounded, trails)
        return { seconds = seconds * slow, loops = false, poses = kit.trailing(seconds, poses, false, trails or TRAILS), grounded = grounded }
    end
    -- How far the neck turns down for the head, itself turned down by `dip`, to be on the ground.
    local graze = function(how, dip)
        local tilt, chest = how.tilt or { 0, 0, 0 }, how.chest or { 0, 0, 0 }
        local spine, bend = { 0, m.rear, m.hip[3] }, { 0, 0.04 * m.h, (m.chest_z + m.rump_z) / 2 }
        local base = add(sub(bend, spine), turned(sub(m.withers, bend), chest))
        local high = m.hip[3] + turned(base, tilt)[3] + (how.hips or { 0, 0, 0 })[3] * m.h
        local down = math.max(sin(m.dips + dip), 0) * (m.head * 0.95 + m.muzzle) + m.head * 0.4
        return set.up + math.deg(math.asin(math.clamp((high - down) / (m.neck + m.thick * 0.55), -0.5, 0.98))) - tilt[1] - chest[1]
    end
    local down = -m.hip[3] / m.h + m.thick / m.h * 0.7
    local all = {}

    all.idle = function()
        return { seconds = 2.4 * slow, poses = {
            at(0, { wag = 6, chest = { 0, 0, 0 } }),
            at(0.3, { wag = -4, chest = { 0.8, 0, 0 }, neck = { -2, 0, 0 }, look = { 2, 0, 2 }, hips = { 0, 0, -0.006 } }),
            at(0.6, { wag = 5, chest = { 1.2, 0, 0 }, neck = { -3, 0, 0 }, look = { 0, 0, -2 }, hips = { 0, 0, -0.01 } }),
        } }
    end
    all.walk = function()
        local speed, stride = kit.pace(set.walk, 0.4 * pace, 0.82 * m.reach, 0.5, 1.28)
        return going(m, speed, {
            stride = stride / m.reach, planted = 0.62, lifted = 0.09, leaves = 26, narrow = -0.01,
            lands = { hl = 0, fl = 0.25, hr = 0.5, fr = 0.75 },
            pose = function(wave, bounce)
                return {
                    -- Its rump is highest as a hind leg passes under it, and its chest a quarter of the cycle later.
                    hips = { 0.01 * wave(1, 0.3), 0, -0.02 + 0.013 * bounce * wave(2, 0.7) }, tilt = { -1.6 * bounce * wave(2, 0.2), 3 * wave(1, 0.3), 3 * wave(1) },
                    chest = { 0, -4 * wave(1, 0.45), -6 * wave(1, 0.1) }, neck = { 4 * wave(2, 0.42), 0, 2 * wave(1, 0.1) },
                    look = { 2 + 2.5 * wave(2, 0.5), 0, 0 }, wag = 10 * wave(1, 0.25), tail = 2 * wave(2, 0.5),
                }
            end,
        })
    end
    all.trot = function()
        return going(m, (kit.pace(0, 0.8 * pace, 1.25 * m.reach, 0.4)), {
            stride = 1.25, planted = 0.42, lifted = 0.14, leaves = 34, narrow = -0.015, lands = { hl = 0, fr = 0.02, hr = 0.5, fl = 0.52 },
            pose = function(wave, bounce)
                return {
                    -- Lowest as a pair of legs bears it, highest as they change over.
                    hips = { 0, 0, -0.025 - 0.034 * bounce * wave(2, 0.36) }, tilt = { 0.8 * wave(2, 0.3), 2 * wave(1, 0.2), 2 * wave(1) },
                    chest = { 1.5 * wave(2, 0.42), 0, -3.5 * wave(1, 0.1) }, -- Its neck gives the other way, so that its head keeps nearly level.
                    neck = { 3 * wave(2, 0.8) - 2, 0, 0 }, look = { 2 + 2 * wave(2, 0.7), 0, 0 }, wag = 7 * wave(1, 0.2), tail = -8 - 5 * wave(2, 0.6), ears = -6 + 5 * wave(2, 0.65),
                }
            end,
        })
    end
    -- A gallop: hind feet, then front, then all in the air, the back bending and stretching.
    all.run = function()
        local speed, stride = kit.pace(set.run, 1.7 * pace, 2.15 * m.reach, 0.36)
        return going(m, speed, {
            stride = stride / m.reach, planted = 0.28, lifted = 0.2, leaves = 44, narrow = -0.02, under = -0.03,
            lands = { hl = 0, hr = 0.1, fl = 0.4, fr = 0.52 },
            pose = function(wave, bounce)
                return {
                    -- Its back arches as its feet gather under it in the air, and is longest as its front feet reach out.
                    hips = { 0, 0, -0.025 + 0.045 * bounce * wave(1, 0.88) }, tilt = { 6 * wave(1, 0.52), 1.5 * wave(1), 1.5 * wave(1, 0.2) },
                    chest = { 2 + 13 * wave(1, 0.95), 0, 0 }, neck = { 14 - 11 * wave(1, 0.08), 0, 0 }, look = { 6 + 4 * wave(1, 0.5), 0, 0 },
                    tail = -20 + 16 * wave(1, 0.35), wag = 4 * wave(1), ears = -16 + 8 * wave(1, 0.1),
                }
            end,
        })
    end
    all.sneak = function()
        return going(m, (kit.pace(0, 0.25 * pace, 0.72 * m.reach, 0.6)), {
            stride = 0.72, planted = 0.66, lifted = 0.1, leaves = 18, narrow = 0, lands = { hl = 0, fl = 0.25, hr = 0.5, fr = 0.75 },
            pose = function(wave)
                return {
                    hips = { 0, 0, -0.13 + 0.006 * wave(2, 0.3) }, tilt = { 1.5, 3 * wave(1, 0.3), 3 * wave(1) }, chest = { 3, -4 * wave(1, 0.45), -6 * wave(1, 0.1) },
                    neck = { set.up * 0.6 + 6, 0, 2 * wave(1, 0.1) }, look = { 0, 0, 0 }, wag = 6 * wave(1, 0.2), tail = -6, ears = -10,
                }
            end,
        })
    end
    -- Deeper into its crouch, off its hind legs, then its front ones reach ahead.
    all.jump = function()
        return once(0.46, {
            at(0, { hips = { 0, 0.05, -0.14 }, tilt = { 3, 0, 0 }, chest = { -3, 0, 0 }, neck = { 10, 0, 0 }, look = { 0, 0, 0 }, ears = -10 }),
            at(0.07, { hips = { 0, 0.05, -0.18 }, tilt = { 0, 0, 0 }, chest = { -4, 0, 0 }, neck = { 8, 0, 0 }, look = { -6, 0, 0 }, ears = -16, tail = 8, fl = { z = 0.03, pitch = 24 }, fr = { z = 0.02, pitch = 18 } }),
            at(0.18, {
                hips = { 0, -0.05, 0.03 }, tilt = { -28, 0, 0 }, chest = { -6, 0, 0 }, neck = { 18, 0, 0 }, look = { -14, 0, 0 }, ears = -24,
                hl = { y = 0.12, z = 0.03, pitch = 38 }, hr = { y = 0.16, z = 0.03, pitch = 42 },
                fl = { hang = { 0, -0.14, -0.28 }, pitch = 70 }, fr = { hang = { 0, -0.06, -0.27 }, pitch = 80 }, tail = -14,
            }),
            at(0.46, {
                hips = { 0, 0, 0 }, tilt = { -9, 0, 0 }, chest = { 4, 0, 0 }, neck = { 12, 0, 0 }, look = { -3, 0, 0 }, ears = -18,
                hl = { hang = { 0, 0.34, -0.28 }, pitch = 64 }, hr = { hang = { 0, 0.29, -0.33 }, pitch = 60 },
                fl = { hang = { 0, -0.38, -0.2 }, pitch = -30 }, fr = { hang = { 0, -0.31, -0.26 }, pitch = -20 }, tail = -20,
            }),
        })
    end
    all.fall = function()
        local held = function(t, kick)
            return at(t, {
                tilt = { 10, 0, 0 }, chest = { 2, 0, 0 }, neck = { -4, 0, 0 }, look = { 6, 0, 0 }, tail = -30 + 60 * kick,
                hl = { hang = { 0.02, 0.24 + kick, -0.36 }, pitch = 40 }, hr = { hang = { 0.02, 0.16 - kick, -0.4 }, pitch = 34 },
                fl = { hang = { 0.02, -0.2 - kick, -0.4 }, pitch = -14 }, fr = { hang = { 0.02, -0.12 + kick, -0.44 }, pitch = -6 },
            })
        end
        return { seconds = 0.5 * slow, poses = { held(0, 0.04), held(0.5, -0.04) }, grounded = true }
    end
    -- Its front feet take the ground, then its hind feet, and its back sinks between them.
    all.land = function()
        return once(0.5, {
            at(0, {
                hips = { 0, 0.02, 0.02 }, tilt = { 10, 0, 0 }, chest = { -3, 0, 0 }, neck = { -8, 0, 0 }, look = { 2, 0, 0 }, tail = -16,
                fl = { y = -0.05 }, fr = { y = -0.02 }, hl = { y = 0.03, z = 0.13, pitch = 30 }, hr = { y = 0.06, z = 0.16, pitch = 36 },
            }),
            at(0.07, {
                hips = { 0, -0.03, -0.09 }, tilt = { 8, 0, 0 }, chest = { 3, 0, 0 }, neck = { 6, 0, 0 }, look = { 8, 0, 0 }, tail = -4, ears = -10,
                fl = { y = -0.05 }, fr = { y = -0.02 }, hl = { y = -0.02, z = 0.02, pitch = 8 }, hr = { y = 0.01, z = 0.03, pitch = 12 },
            }),
            at(0.15, { hips = { 0, -0.02, -0.21 }, tilt = { -1, 0, 0 }, chest = { 5, 0, 0 }, neck = { 17, 0, 0 }, look = { 11, 0, 0 }, tail = 12, ears = -16, fl = { y = -0.05 }, fr = { y = -0.02 }, hl = { y = -0.03 } }),
            at(0.23, { hips = { 0, -0.02, -0.17 }, tilt = { -1, 0, 0 }, chest = { 4, 0, 0 }, neck = { 13, 0, 0 }, look = { 7, 0, 0 }, tail = 14, fl = { y = -0.05 }, fr = { y = -0.02 }, hl = { y = -0.03 } }),
            at(0.38, { hips = { 0, 0, 0.012 }, chest = { -2, 0, 0 }, neck = { -4, 0, 0 }, look = { -3, 0, 0 }, fl = { y = -0.02, z = 0.02, pitch = 14 }, hl = { y = -0.01, z = 0.02, pitch = 10 } }),
            at(0.5, {}),
        })
    end
    -- Back onto its haunches, a lunge, and jaws that snap shut on it and shake it.
    all.bite = function()
        local reach = set.up * 0.72
        local coil = function(t, far)
            return at(t, {
                hips = { 0, 0.13 + 0.02 * far, -0.13 - 0.02 * far }, tilt = { 2, 0, 0 }, chest = { 6 + far, 0, 0 }, neck = { -13 - 5 * far, 0, 0 }, look = { 3, 0, 0 }, jaw = 9 + 5 * far, ears = -26, tail = 6,
                fl = { y = -0.02 - 0.05 * far, z = 0.02 + 0.05 * far, pitch = 24 },
            })
        end
        -- Its teeth in it, a shake to one side and the other as its weight comes down.
        local held = function(t, low, back, shake)
            return at(t, {
                hips = { 0, -0.21 + back, -0.05 - low }, tilt = { 2 + 20 * low, 0, 0 }, chest = { 5, 0, 0.4 * shake }, neck = { reach + 8 - 60 * back, 0, shake }, look = { 12, -shake, 2 * shake }, jaw = 0, ears = -26, tail = -14,
                fl = { y = -0.24 }, hl = { y = 0.02, z = 0.02, pitch = 14 }, hr = { y = 0.02, z = 0.03, pitch = 18 },
            })
        end
        return once(0.86, {
            at(0, {}), coil(0.13, 0), coil(0.27, 1),
            at(0.33, {
                hips = { 0, -0.1, -0.08 }, tilt = { 0, 0, 0 }, chest = { 2, 0, 0 }, neck = { reach * 0.7, 0, 0 }, look = { -10, 0, 0 }, jaw = 42, ears = -26, tail = -10,
                fl = { y = -0.21, z = 0.03, pitch = -8 }, hl = { y = 0.02, z = 0.015, pitch = 10 }, hr = { y = 0.02, z = 0.02, pitch = 14 },
            }),
            held(0.38, 0, 0, 0), held(0.46, 0.06, 0.015, 9), held(0.54, 0.055, 0.04, -9), held(0.61, 0.04, 0.05, 3),
            at(0.72, { hips = { 0, -0.05, -0.03 }, chest = { 1, 0, 0 }, neck = { reach * 0.3, 0, 0 }, look = { 2, 0, 0 }, ears = -8, fl = { y = -0.1, z = 0.05, pitch = 26 } }),
            at(0.86, {}),
        })
    end
    -- Up on its hind legs, where it waits, then down on its front with all its weight.
    all.stomp = function()
        local reared = function(t, far)
            return at(t, {
                hips = { 0, -0.02 - 0.02 * far, -0.05 + 0.02 * far }, tilt = { -45 - 6 * far, 0, 0 }, chest = { -7 - 2 * far, 0, 0 }, neck = { 24, 0, 0 }, look = { -6 - 4 * far, 0, 0 }, jaw = 12 + 10 * far, ears = -20, tail = 14,
                hl = { y = -0.04 }, hr = { y = 0.06 },
                fl = { hang = { 0, -0.24 + 0.1 * far, -0.22 - 0.05 * far }, pitch = 30 + 26 * far }, fr = { hang = { 0, -0.12 - 0.12 * far, -0.27 + 0.06 * far }, pitch = 60 - 34 * far },
            })
        end
        local down = function(t, low, nod)
            return at(t, {
                hips = { 0, -0.05, -0.02 - low }, tilt = { 7, 0, 0 }, chest = { 4, 0, 0 }, neck = { 12 + nod, 0, 0 }, look = { 6 + nod, 0, 0 }, ears = -20, tail = -14,
                fl = { y = -0.08 }, fr = { y = -0.05 }, hl = { y = -0.04, z = 0.03 - 0.2 * low, pitch = 14 - 90 * low }, hr = { y = 0.06, z = 0.03 - 0.2 * low, pitch = 14 - 90 * low },
            })
        end
        return once(1.2, {
            at(0, {}),
            at(0.15, { hips = { 0, 0.07, -0.13 }, tilt = { 5, 0, 0 }, chest = { 3, 0, 0 }, neck = { 14, 0, 0 }, look = { 8, 0, 0 }, ears = -14 }),
            reared(0.4, 0), reared(0.58, 1),
            at(0.65, {
                hips = { 0, -0.05, -0.02 }, tilt = { -24, 0, 0 }, chest = { -2, 0, 0 }, neck = { 26, 0, 0 }, look = { 0, 0, 0 }, jaw = 12, ears = -20, tail = 4, hl = { y = -0.04 }, hr = { y = 0.06 },
                fl = { hang = { 0, -0.24, -0.4 }, pitch = 6 }, fr = { hang = { 0, -0.2, -0.42 }, pitch = 10 },
            }),
            down(0.7, 0.03, 0), down(0.78, 0.13, 14), down(0.9, 0.11, 10),
            at(1.05, { hips = { 0, 0, 0.005 }, neck = { -3, 0, 0 }, look = { -2, 0, 0 }, fl = { y = -0.04, z = 0.03, pitch = 20 } }),
            at(1.2, {}),
        })
    end
    -- Knocked back at once, its head thrown aside, and past straight again before it stands.
    all.hurt = function()
        local struck = function(t, far, nods)
            return at(t, {
                hips = { 0.03 * far, 0.16 * far, -0.13 * far }, tilt = { -5 * far, 7 * far, 5 * far }, chest = { 6 * far, 0, 14 * far }, neck = { (-20 + nods) * far, 0, 18 * far }, look = { (-20 + nods * 1.6) * far, 16 * far, 34 * far },
                jaw = 26 * far, ears = -34 * far, tail = 26 * far, fl = { y = 0.02 * far }, fr = { y = 0.1 * far, z = 0.09 * far, pitch = 46 * far }, hr = { y = 0.07 * far },
            })
        end
        return once(0.5, {
            struck(0, 0.35, 0), struck(0.07, 1, 0), struck(0.17, 0.9, 16),
            at(0.33, { hips = { 0, -0.02, -0.02 }, chest = { -2, 0, -4 }, neck = { 7, 0, -5 }, look = { 5, 0, -8 }, ears = -10, fr = { y = 0.02, z = 0.03, pitch = 20 }, hr = { y = 0.03, z = 0.03, pitch = 14 } }),
            at(0.5, {}),
        }, false, { chest = 0.01, neck = 0.015, head = 0.03, jaw = 0.02, ear = 0.06, tail = 0.06 })
    end
    -- Its legs give way in front, then it goes over onto its left side, and there it stays.
    all.die = function()
        local flat = -m.hip[3] / m.h + m.thick * 0.8 / m.h
        local struck = function(t, far)
            return at(t, {
                hips = { -0.02 * far, 0.06 * far, 0.035 * far }, tilt = { -7 * far, -5 * far, 0 }, chest = { -4 * far, 0, -7 * far }, neck = { -20 * far, 0, -12 * far }, look = { -32 * far, -10 * far, -20 * far },
                jaw = 28 * far, ears = -30 * far, tail = -14 * far, fl = { y = -0.02, z = 0.08 * far, pitch = 40 * far },
            })
        end
        -- `folds` is how far its legs are drawn up under it, as it can't roll over straight ones.
        local fallen = function(t, over, low, stiff, head, folds)
            local out, reach = m.thick / m.h, 1 - (folds or 0)
            return at(t, {
                hips = { out * over / 90, 0, low }, tilt = { 0, over, 0 }, chest = { 0, 0, 5 * stiff }, neck = { 8, (6 - 20 * head) * over / 90, 0 },
                look = { 10, over + (6 - 34 * head) * over / 90, 0 }, jaw = 8 + 6 * head, tail = 10,
                fl = { hang = { 0.04, -0.2 * stiff, -0.42 * reach }, pitch = 24 }, fr = { hang = { -0.02 - 0.12 * head, -0.06 - 0.1 * (1 - stiff), -0.4 * reach }, pitch = 30 + 20 * head },
                hl = { hang = { 0.04, 0.2 * stiff, -0.37 * reach }, pitch = 26 }, hr = { hang = { -0.02 - 0.12 * head, 0.06, -0.36 * reach }, pitch = 32 + 10 * head },
            })
        end
        return once(1.15, {
            struck(0, 0.35), struck(0.08, 1),
            at(0.27, {
                hips = { -0.03, 0.01, -0.13 }, tilt = { 15, 6, 0 }, chest = { 4, 0, 4 }, neck = { 12, 0, 6 }, look = { 22, 8, 10 }, jaw = 14, ears = -10, tail = 8,
                fl = { y = 0.02, z = 0.02, pitch = 50 }, fr = { y = 0.1, z = 0.04, pitch = 64 }, hl = { y = 0.02 }, hr = { y = 0.06 },
            }),
            fallen(0.42, 46, flat * 0.7, 0.5, 0.4, 0.6), fallen(0.56, 93, flat, 1, 0.6, 0.25), fallen(0.65, 86, flat + 0.02, 0.95, 0.3),
            fallen(0.76, 90, flat, 0.85, 0), fallen(0.92, 90, flat - 0.005, 0.7, 0), fallen(1.15, 90, flat - 0.005, 0.66, 0),
        }, true, FALLS)
    end
    all.eat = function()
        local reach = function(t, lift, jaw)
            local how = {
                hips = { 0, 0, -0.01 }, tilt = { 3, 0, 0 }, chest = { 4, 0, 0 }, look = { 32 - lift * 0.5, 0, 0 }, jaw = jaw,
                fl = { y = -0.09 }, fr = { y = 0.03 }, wag = if t < 0.5 then 6 else -6,
            }
            how.neck = { graze(how, 32) - lift, 0, 0 }
            return at(t, how)
        end
        return { seconds = 1.6 * slow, poses = {
            reach(0, 0, 0), reach(0.15, 2, 14), reach(0.3, 0, 0), reach(0.45, 4, 12), reach(0.6, 7, 0), reach(0.75, 6, 12), reach(0.9, 2, 0),
        } }
    end
    -- Its head down, then thrown back to howl, roar or neigh.
    all.call = function()
        local out = function(t, far, shake)
            return at(t, {
                hips = { 0, 0.02 + 0.01 * far, -0.02 - 0.01 * far }, tilt = { -3 - far, 0, 0 }, chest = { -4 - far, 0, 0 }, neck = { -math.max(70 - set.up, 0) * (0.66 + 0.08 * far), 0, shake }, look = { -32 - 6 * far, 0, shake },
                jaw = 24 + 8 * far, ears = -26, tail = -8,
            })
        end
        return once(1.6, {
            at(0, {}), at(0.2, { neck = { 15, 0, 0 }, look = { 15, 0, 0 }, chest = { 3, 0, 0 }, hips = { 0, 0, -0.045 }, ears = -8 }), at(0.3, { neck = { 17, 0, 0 }, look = { 18, 0, 0 }, chest = { 3, 0, 0 }, hips = { 0, 0, -0.05 }, ears = -10 }),
            out(0.52, 0, 0), out(0.72, 0.6, 2), out(0.92, 0.8, -2), out(1.15, 1, 1), at(1.42, { neck = { 4, 0, 0 }, look = { 3, 0, 0 }, hips = { 0, 0, -0.012 } }), at(1.6, {}),
        })
    end
    all.sit = function()
        local rump = -(m.hip[3] - m.hock[3] * 0.72 - m.thick * 0.3) / m.h
        local pitch = -math.deg(math.asin(math.clamp(-rump * m.h / m.long, 0, 0.8))) * 0.95
        local held = function(t, breath, wag)
            return at(t, {
                hips = { 0, -0.02, rump }, tilt = { pitch, 0, 0 }, chest = { breath, 0, 0 }, neck = { -pitch * 0.5, 0, 0 }, look = { breath, 0, wag * 0.2 },
                hl = { y = -0.2, z = -m.hock[3] / m.h * 0.72, x = 0.06, pitch = -64 }, hr = { y = -0.2, z = -m.hock[3] / m.h * 0.72, x = 0.06, pitch = -64 },
                fl = { y = 0.06 }, fr = { y = 0.06 }, wag = wag, tail = -pitch * 0.9,
            })
        end
        return { seconds = 2 * slow, poses = { held(0, 0, 14), held(0.25, 0.7, -14), held(0.5, 1.4, 14), held(0.75, 0.7, -14) } }
    end
    -- Down on its belly, its head on the ground.
    all.sleep = function()
        local low = down + m.set.belly * 0.05
        local bows = graze({ hips = { 0, 0, low } }, 4 - m.dips)
        local held = function(t, breath)
            return at(t, {
                hips = { 0, 0, low + breath * 0.012 }, tilt = { 0, 5, 0 }, chest = { 1 - breath, 0, 6 }, neck = { bows, 0, 10 }, look = { 4 + breath, 6, 24 },
                fl = { hang = { 0.02, -0.3, -0.12 }, pitch = -70 }, fr = { hang = { 0.02, -0.26, -0.12 }, pitch = -70 },
                hl = { hang = { 0.12, 0.02, -0.1 }, pitch = -66 }, hr = { hang = { 0.08, 0.04, -0.1 }, pitch = -66 }, wag = 24, tail = -set.lift * 0.32,
            })
        end
        return { seconds = 3.2 * slow, poses = { held(0, 0), held(0.45, 1) }, grounded = true }
    end
    return all
end

return function(given)
    local set = kit.settings("quadruped", given, KNOWN, LIKE)
    local m = measured(set)
    local body = shaped(m)
    body.clips = clips(m)
    return body
end
