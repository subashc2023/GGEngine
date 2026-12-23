-- gg.biped: a body on two legs, from a child to an ogre, and what it does.
local kit = ...
local add, times, mix, smooth, turned, way = kit.add, kit.times, kit.mix, kit.smooth, kit.turned, kit.way
local sin, cos = kit.sin, kit.cos

local KNOWN = {
    height = { 1.7, 0.1, 30 }, heads = { 5, 2, 9 }, build = { 1, 0.3, 3 },
    shoulders = { 1, 0.4, 2.5 }, waist = { 1, 0.4, 2 }, hips = { 1, 0.4, 2.5 }, belly = { 0, 0, 1.5 },
    neck = { 1, 0, 3 }, arms = { 1, 0.4, 2 }, legs = { 1, 0.4, 1.6 }, hands = { 1, 0.4, 3 }, feet = { 1, 0.4, 3 },
    ears = { "round", { "round", "pointed", "none" } }, nose = { 1, 0, 4 }, eyes = { 1, 0.3, 3 }, stern = { 1, -2, 3 },
    hunch = { 0, -20, 60 }, stance = { 1, 0.3, 3 }, bounce = { 1, 0, 3 }, sway = { 1, 0, 4 }, swing = { 1, 0, 2.5 },
    lean = { 0, -20, 40 }, carry = { "down", { "down", "up", "ahead" } }, flesh = { "skin", { "skin", "bones" } }, walk = { 0, 0, 100 }, run = { 0, 0, 200 },
    -- Degrees its arms hang out over their own, and the breaths of `idle` to a blink.
    spread = { 0, 0, 60 }, blink = { 0, 0, 6 },
}

local LIKE = {
    hero = {},
    child = { height = 1.2, heads = 3.6, build = 0.9, stern = -0.5 },
    chibi = { height = 1, heads = 2.6, build = 1.1, stern = -0.5 },
    toy = {
        height = 1.5, heads = 2.3, shoulders = 1.2, hips = 1.95, legs = 0.92, arms = 0.84, hands = 1.6, feet = 1.7, stern = 0,
        bounce = 1.3, sway = 1.4, spread = 30, blink = 2,
    },
    adult = { height = 1.8, heads = 7.2 },
    dwarf = { height = 1.25, heads = 3.6, build = 1.5, shoulders = 1.3, belly = 0.3, legs = 0.8, hands = 1.2, feet = 1.2, nose = 1.8, stance = 1.4 },
    goblin = { height = 1.1, heads = 3.2, build = 0.85, arms = 1.15, hands = 1.3, feet = 1.3, ears = "pointed", nose = 2.4, hunch = 16, stance = 1.4 },
    ogre = { height = 2.5, heads = 5.8, build = 1.8, belly = 0.9, shoulders = 1.25, arms = 1.15, legs = 0.85, hands = 1.35, feet = 1.2, nose = 1.6, hunch = 12, stance = 1.4, sway = 1.7 },
    skeleton = { height = 1.7, heads = 4.8, build = 0.7, ears = "none", nose = 0, hunch = 6, hands = 1.15, flesh = "bones" },
    robot = { height = 1.7, heads = 5, build = 1.2, ears = "none", nose = 0, bounce = 0.6, sway = 0.5 },
}

-- The way what's in the left hand points while it isn't used, by how it's carried.
local CARRIED = { down = { 0.16, -0.86, -0.42 }, up = { 0.05, -0.12, 1 }, ahead = { 0, -1, 0.05 } }

-- Its measures, in metres.
local function measured(set)
    local m = { set = set }
    local small = 1 - math.clamp((set.heads - 3) / 4.5, 0, 1)
    m.small = small
    m.head = set.height / set.heads
    local body = set.height - m.head
    m.body = body
    m.chin = body
    m.neck = body * (1 - mix(0.055, 0.03, small) * set.neck)
    m.shoulder_z = m.neck - body * 0.035
    m.hip_z = math.min(body * mix(0.6, 0.47, small) * set.legs, m.shoulder_z - body * 0.18)
    m.ankle = body * 0.05
    local trunk = m.shoulder_z - m.hip_z
    m.trunk = trunk
    m.waist_z = m.hip_z + trunk * 0.3
    local thick = body * (0.22 + 0.78 * set.build)
    m.thick = thick
    m.shoulder_x = body * 0.15 * set.shoulders * (0.8 + 0.2 * set.build)
    m.hip_x = body * 0.07 * set.hips * (0.6 + 0.4 * set.build)
    m.foot_x = m.hip_x * (1.05 + 0.1 * set.stance) + body * 0.012 * (set.stance - 1)
    m.knee_z = mix(m.ankle, m.hip_z, 0.49)
    local arm = trunk * mix(1.22, 1, small) * set.arms
    m.upper, m.fore = arm * 0.52, arm * 0.48
    m.hand = body * mix(0.047, 0.062, small) * set.hands * (0.7 + 0.3 * set.build)
    m.foot = body * mix(0.165, 0.2, small) * set.feet
    m.heel, m.ball = m.foot * 0.26, m.foot * 0.58
    m.leg = m.hip_z - m.ankle
    return m
end

local methods = {}

-- A pose at `t`, from 0 to 1 through its clip, from `how` it stands. Places are in the body's heights, x out to a side, y back and z up
-- from the ground, so that one pose fits every biped. What's left out is as at rest.
--
-- - `hips`: moved from rest. `tilt` and `chest`: turned, in degrees about x, y and z. `look`: the head, whatever is
--   under it. `puff`: how long the chest is, 1 usual.
-- - `l`, `r`: each foot, moved `x` out, `y` and `z` from rest, its `yaw` out and its `pitch`, toes down. Or `heel`, how far that's up as
--   its ball stays put. `knee` is the way it bends.
-- - `lh`, `rh`: where each wrist is, `x` out to its own side. `le`, `re`: the way its elbow points. `lw`, `rw`: the hand turned.
function methods.pose(body, t, how)
    local m, high = body.measures, body.measures.set.height
    local tilt, chest, look = how.tilt or { 0, 0, 0 }, how.chest or { 0, 0, 0 }, how.look or { 0, 0, 0 }
    for name in how do
        if not table.find({ "hips", "tilt", "chest", "look", "puff", "l", "r", "lh", "rh", "le", "re", "lw", "rw" }, name) then
            kit.fail(`a pose has no \`{name}\`: it takes hips, tilt, chest, look, puff, and l, h, e and w of each side, as l, lh, le, lw`)
        end
    end
    local moved = times(how.hips or { 0, 0, 0 }, high)
    local pose = {
        t,
        hips = { move = moved, turn = tilt },
        chest = { turn = chest, stretch = how.puff },
        head = { turn = { look[1] - tilt[1] - chest[1], look[2] - tilt[2] - chest[2], look[3] - tilt[3] - chest[3] } },
    }
    for side, sign in { l = 1, r = -1 } do
        local foot = how[side] or {}
        local x, y, z = m.foot_x + (foot.x or 0) * high, (foot.y or 0) * high, m.ankle + (foot.z or 0) * high
        local turn = { foot.pitch or 0, 0, (foot.yaw or 0) * sign }
        if foot.heel then
            -- What's down stays put: the foot turns about its ball.
            local back = m.ball * cos(foot.heel) - m.ankle * sin(foot.heel) - m.ball
            x += -back * sin(foot.yaw or 0)
            y += back * cos(foot.yaw or 0)
            z += m.ball * sin(foot.heel) + m.ankle * cos(foot.heel) - m.ankle
            turn[1] = foot.heel
        end
        pose["shin." .. side] = { to = { x * sign, y, z }, bend = foot.knee or { 0.35 * sign, -1, 0 } }
        pose["foot." .. side] = { turn = turn }
        local hand, elbow = how[side .. "h"], how[side .. "e"] or { 0.6, 0.3, -1 }
        local upper, fore
        if hand then
            local shoulder = turned({ m.shoulder[1] * sign, m.shoulder[2], (m.shoulder[3] - m.waist_z) * (how.puff or 1) }, chest)
            shoulder = add(turned(add({ 0, 0, m.waist_z - m.hip_z }, shoulder), tilt), { moved[1], moved[2], moved[3] + m.hip_z })
            upper, fore = kit.motion.reach(shoulder, { hand[1] * high * sign, hand[2] * high, hand[3] * high }, m.upper, m.fore, { elbow[1] * sign, elbow[2], elbow[3] })
        else
            upper, fore = way(3, 14), way(19, 6)
            upper[1], fore[1] = upper[1] * sign, fore[1] * sign
        end
        pose["upper." .. side], pose["fore." .. side] = { aim = upper }, { aim = fore }
        if how[side .. "w"] then pose["hand." .. side] = { turn = how[side .. "w"] } end
    end
    return pose
end

-- A clip of `rate` cells a second, one of `poses` a cell, each as `pose` takes it: what a sheet shows is what's written. In one that
-- `loops`, the first follows the last.
function methods.cells(body, rate, poses, loops)
    local last, list = if loops then #poses else #poses - 1, {}
    if last < 1 then kit.fail("cells takes a rate and 2 poses or more, as body:cells(12, { coil, hit, hit })") end
    for i, how in poses do list[i] = methods.pose(body, (i - 1) / last, how) end
    return { seconds = last / rate, loops = loops or false, poses = list, eases = false }
end

-- A cloak from the shoulders down to the height `to`, `wide` times as wide as they are at its hem,
-- which trails and swings by itself.
function methods.cape(body, to, wide, loose)
    local m = body.measures
    local top = m.neck - m.body * 0.03
    if type(to) ~= "number" or to >= top - 0.05 * m.body then
        kit.fail(`cape takes the height of its hem, below the shoulders at {math.round(top * 100) / 100}`)
    end
    local far = body.at.back[2] + m.body * 0.022
    local broad = m.shoulder_x
    local hem = broad * (wide or 1.3)
    local points = {}
    -- It hangs out a little, clear of a skirt under it.
    local out = 9
    for i = 0, 3 do
        local down = (top - to) * i / 3
        points[i + 1] = { 0, far + down * sin(out), top - down * cos(out) }
    end
    local bones = kit.hang(body, "cape", "chest", points, loose or 0.6)
    local cloth = gg.slab({ 0, far, 0 }, { { -broad * 0.8, top }, { broad * 0.8, top }, { hem, to }, { -hem, to } }, m.body * 0.022, { rounded = m.body * 0.008 }):turned("x", out, { 0, far, top })
        :bone(bones, (top - to) * 0.14)
    -- Over the shoulders, it holds to the chest.
    local collar = gg.torus({ 0, m.body * 0.012, top - m.body * 0.012 }, broad * 0.62, m.body * 0.03):scaled({ 1.12, 0.92, 1 }, { 0, m.body * 0.012, top }):bone("chest")
    return collar:blend(cloth, m.body * 0.03)
end

-- A skirt, a kilt or a robe's lower half, from the belt down to the height `to`, `flare` times as wide
-- there. It parts round the legs as they stride.
function methods.skirt(body, to, flare, thick)
    local m = body.measures
    local top = body.at.belt[3]
    if type(to) ~= "number" or to >= top - 0.03 * m.body then
        kit.fail(`skirt takes the height of its hem, below the belt at {math.round(top * 100) / 100}`)
    end
    local waist = body.radius.belt + m.body * 0.018
    local seat = math.max(waist, m.hip_x + m.thick * 0.085)
    local hem = seat * (flare or 1.3)
    local wall = thick or m.body * 0.02
    local bones = { "hips", "thigh.l", "thigh.r" }
    if to < m.knee_z then table.insert(bones, "shin.l"); table.insert(bones, "shin.r") end
    return gg.lathe({ 0, 0, 0 }, {
        { 0, top }, { waist, top }, { seat, mix(top, m.hip_z, 0.9) }, { hem, to }, { hem - wall, to }, { seat - wall, mix(top, m.hip_z, 0.9) - wall }, { 0, top - wall * 2 },
    }, { rounded = wall * 0.3 }):scaled({ 1, 0.82, 1 }):bone(bones, m.body * 0.07)
end

local function shaped(m)
    local set, body, thick, head = m.set, m.body, m.thick, m.head
    local melt = body * 0.05
    local p, places = {}, {}
    local small = m.small

    -- The head: a skull and a jaw.
    local wide = head * mix(0.36, 0.47, small)
    local deep = head * mix(0.42, 0.46, small)
    local skull = { 0, head * 0.02, m.chin + head * mix(0.6, 0.54, small) }
    local tall = head - (skull[3] - m.chin)
    local jaw_z = m.chin + head * 0.26
    p.head = gg.ellipsoid(skull, { wide, deep, tall }):blend(
        gg.ellipsoid({ 0, -head * mix(0.12, 0.05, small), jaw_z },
            { wide * mix(0.72, 0.8, small), deep * mix(0.7, 0.8, small), head * 0.26 }), head * 0.2):bone("head")
    -- How far forward the face is at `x`, `z`.
    local function face(x, z) return p.head:touch({ x, -head * 2, z }, { 0, 1, 0 })[2] end
    local eye = head * mix(0.062, 0.115, small) * set.eyes
    local eye_z = m.chin + head * mix(0.52, 0.45, small)
    local eye_x = wide * mix(0.42, 0.44, small)
    local eye_at = { eye_x, face(eye_x, eye_z) + eye * 0.2, eye_z }
    local eye_turn = math.deg(math.asin(eye_x / wide)) * 0.7
    p.eyes = gg.ellipsoid({ 0, 0, 0 }, { eye * 0.78, eye * 0.5, eye }):turned("z", eye_turn):moved(eye_at)
        :bone("eyes"):mirrored()
    p.pupils = gg.ellipsoid({ 0, -eye * 0.3, 0 }, { eye * 0.42, eye * 0.32, eye * 0.6 }):turned("z", eye_turn * 0.6)
        :moved(eye_at):bone("eyes"):mirrored()
    -- Its eyes shut, in their place as it sleeps.
    local shut = function(x, z) return { eye_x + eye * x, face(eye_x + eye * x, eye_z + eye * z), eye_z + eye * z, eye * 0.17 } end
    p.lids = gg.tube({ shut(-0.8, 0), shut(-0.35, -0.3), shut(0.35, -0.3), shut(0.8, 0) }):bone("lids"):mirrored()
    local brow = eye_z + eye * 1.5
    -- Their inner ends come down as it's stern, and up as it's gentle.
    local inner, outer = brow + eye * (0.1 - 0.25 * set.stern), brow + eye * 0.1 * (set.stern - 1)
    p.brows = gg.tube({
        { eye_x - eye * 1.05, face(eye_x - eye, inner), inner, eye * 0.2 },
        { eye_x, face(eye_x, brow + eye * 0.12) - eye * 0.06, brow + eye * 0.12, eye * 0.27 },
        { eye_x + eye * 1.1, face(eye_x + eye * 1.1, outer), outer, eye * 0.13 },
    }):bone("head"):mirrored()
    local nose_z = eye_z - eye * mix(1.7, 1.15, small)
    local nose = head * mix(0.06, 0.045, small) * math.max(set.nose, 0.05)
    local nose_at = { 0, face(0, nose_z) - nose * 0.35, nose_z }
    p.nose = gg.ellipsoid(nose_at, { nose * 0.85, nose * 1.1, nose * 0.85 }):bone("head")
    if set.nose > 0.6 and small < 0.8 then
        p.nose = p.nose:blend(gg.capsule({ 0, face(0, eye_z), eye_z }, nose_at, nose * 0.4, nose * 0.6), nose * 0.7)
            :bone("head")
    end
    local mouth_z = m.chin + head * mix(0.2, 0.19, small)
    local mouth_y = face(0, mouth_z)
    local smile, corner = wide * 0.36, mouth_z + head * 0.03
    p.mouth = gg.tube({
        { -smile, face(smile, corner), corner, head * 0.016 },
        { 0, mouth_y, mouth_z, head * 0.022 },
        { smile, face(smile, corner), corner, head * 0.016 },
    }):bone("head")
    local ear_z = eye_z - eye * 0.3
    if set.ears == "pointed" then
        p.ears = gg.tube({
            { wide * 0.86, head * 0.03, ear_z, head * 0.075 },
            { wide * 1.35, head * 0.09, ear_z + head * 0.1, head * 0.07 },
            { wide * 1.95, head * 0.2, ear_z + head * 0.27, head * 0.008 },
        })
        p.ears = p.ears:cut(gg.ellipsoid({ wide * 1.25, -head * 0.03, ear_z + head * 0.08 },
            { wide * 0.34, head * 0.06, head * 0.05 }):turned("y", -20, { wide * 1.25, 0, ear_z + head * 0.08 }), head * 0.02)
            :bone("head"):mirrored()
    elseif set.ears == "round" then
        p.ears = gg.ellipsoid({ 0, 0, 0 }, { head * 0.035, head * 0.075, head * 0.105 }):turned("z", -22)
            :moved({ wide * 0.98, head * 0.05, ear_z }):bone("head"):mirrored()
    end
    -- Short hair: over the skull, back from the forehead and down to the nape.
    local line = eye_z + eye * 1.9
    p.hair = gg.ellipsoid(skull, { wide * 1.05, deep * 1.05, tall * 1.04 }):cut(
        gg.box({ 0, skull[2] - deep * 1.1, line - head }, { head * 2, deep * 1.7, head * 2 }, head * 0.1), head * 0.06)
        :above(m.chin + head * 0.2, head * 0.05):bone("head")

    -- A full beard round the jaw, under the cheeks, with a moustache over the mouth.
    p.beard = p.head:grown(head * 0.035):blend(
        gg.ellipsoid({ 0, mouth_y + head * 0.1, m.chin - head * 0.02 }, { wide * 0.62, head * 0.15, head * 0.24 }), head * 0.14)
        :below(mouth_z + head * 0.07, head * 0.05)
        :cut(gg.box({ 0, head * 0.52, m.chin }, { head * 2, head * 0.9, head * 2 }, head * 0.05), head * 0.06)
        :cut(gg.ellipsoid({ 0, mouth_y, mouth_z }, { smile * 0.72, head * 0.09, head * 0.034 }), head * 0.015)
        + gg.tube({
            { 0, face(0, mouth_z + head * 0.07) - head * 0.005, mouth_z + head * 0.07, head * 0.034 },
            { smile * 0.75, face(smile * 0.75, mouth_z + head * 0.055), mouth_z + head * 0.055, head * 0.034 },
            { smile * 1.3, face(smile * 1.2, mouth_z), mouth_z - head * 0.01, head * 0.018 },
        }):mirrored()
    p.beard = p.beard:bone("head")

    -- The neck and trunk.
    local neck = thick * mix(0.042, 0.04, small)
    p.neck = gg.capsule({ 0, head * 0.05, m.shoulder_z }, { 0, head * 0.03, m.chin + head * 0.15 }, neck * 1.25, neck)
        :bone({ "chest", "head" }, body * 0.03)
    local broad = m.shoulder_x
    local ribs = m.waist_z + (m.shoulder_z - m.waist_z) * 0.55
    local front = thick * 0.108
    p.chest = gg.ellipsoid({ 0, 0, ribs }, { broad * (0.78 + 0.16 * set.build), front, (m.shoulder_z - m.waist_z) * 0.62 }):blend(
        gg.capsule({ broad * 0.62, front * 0.1, m.shoulder_z - thick * 0.012 },
            { -broad * 0.62, front * 0.1, m.shoulder_z - thick * 0.012 }, thick * 0.055), body * 0.09):bone("chest")
    local narrow = mix(broad * 0.68, m.hip_x * 1.6, 0.5) * (0.8 + 0.2 * set.build) * set.waist
    local round = set.belly * thick * 0.13
    p.belly = gg.ellipsoid({ 0, -round * 0.55, m.waist_z + m.trunk * 0.02 },
        { narrow + round * 0.75, front * 0.86 + round * 0.75, m.trunk * 0.34 + round * 0.35 }):bone({ "hips", "chest" }, body * 0.12)
    local seat = m.hip_x + thick * 0.055
    p.hips = gg.ellipsoid({ 0, front * 0.1, m.hip_z + m.trunk * 0.03 }, { seat, front * 0.98 + round * 0.2, m.trunk * 0.24 })
        :bone("hips")

    -- Arms hang out from the sides, a little bent, so that sleeves come out right at any swing.
    local shoulder = { broad, 0, m.shoulder_z - thick * 0.012 }
    local elbow = add(shoulder, times(way(-3, 30), m.upper))
    local wrist = add(elbow, times(way(12, 24), m.fore))
    local hand = add(wrist, times(way(14, 20), m.hand * 0.85))
    m.shoulder, m.elbow, m.wrist, m.hand_at = shoulder, elbow, wrist, hand
    p.upper = gg.capsule(shoulder, elbow, thick * 0.047, thick * 0.036):bone("upper.l"):mirrored()
    p.fore = gg.capsule(elbow, wrist, thick * 0.037, thick * 0.028):blend(
        gg.ellipsoid(add(elbow, times(way(12, 24), m.fore * 0.3)), { thick * 0.04, thick * 0.04, m.fore * 0.32 })
            :turned("y", -24, add(elbow, times(way(12, 24), m.fore * 0.3))), thick * 0.03):bone("fore.l"):mirrored()
    local size = m.hand
    local palm = gg.ellipsoid(hand, { size * 0.72, size * 0.86, size }):turned("y", -20, hand)
    local thumb = gg.capsule(add(hand, { -size * 0.3, -size * 0.6, size * 0.35 }),
        add(hand, { -size * 0.42, -size * 0.95, -size * 0.25 }), size * 0.27, size * 0.22)
    p.hand = palm:blend(thumb, size * 0.18):bone("hand.l"):mirrored()

    -- Legs.
    local hip = { m.hip_x, 0, m.hip_z }
    local ankle = { m.foot_x, 0, m.ankle }
    local knee = { mix(m.foot_x, m.hip_x, 0.5), -body * 0.008, m.knee_z }
    m.hip, m.knee, m.ankle_at = hip, knee, ankle
    p.thigh = gg.capsule({ hip[1], 0, hip[3] - thick * 0.01 }, knee, thick * 0.068, thick * 0.049):bone("thigh.l"):mirrored()
    p.shin = gg.capsule(knee, { ankle[1], 0, ankle[3] + body * 0.01 }, thick * 0.048, thick * 0.034):blend(
        gg.ellipsoid({ mix(knee[1], ankle[1], 0.3), thick * 0.012, mix(knee[3], ankle[3], 0.32) },
            { thick * 0.046, thick * 0.05, (knee[3] - ankle[3]) * 0.33 }), thick * 0.03):bone("shin.l"):mirrored()
    local sole = m.foot * 0.21 * (0.75 + 0.25 * set.build)
    local toes = { ankle[1] + m.foot * 0.05, -m.foot * 0.44, sole * 0.52 }
    p.foot = gg.ellipsoid({ ankle[1], m.foot * 0.04, m.ankle * 0.62 }, { sole * 0.95, m.foot * 0.3, m.ankle * 0.95 }):blend(
        gg.ellipsoid(toes, { sole * 1.12, m.foot * 0.29, sole * 0.85 }), m.foot * 0.14):above(0):bone("foot.l"):mirrored()

    local flesh = table.clone(p)
    if set.flesh == "bones" then
        -- Bones in place of flesh, under the same names, so that clothes and armor go over them as well.
        local bar = thick * 0.021
        local function long_bone(from, to, size, name)
            local knob = function(at, big)
                return gg.sphere(add(at, { big * 0.62, 0, 0 }), big) + gg.sphere(add(at, { -big * 0.62, 0, 0 }), big)
            end
            return gg.capsule(from, to, size * 0.78):blend(knob(kit.mix3(from, to, 0.03), size * 0.98), size):blend(knob(kit.mix3(from, to, 0.97), size * 0.9), size)
                :bone(name):mirrored()
        end
        p.upper = long_bone(shoulder, elbow, bar, "upper.l")
        p.fore = (gg.capsule(add(elbow, { bar * 0.8, 0, 0 }), add(wrist, { bar * 0.6, 0, 0 }), bar * 0.55)
            + gg.capsule(add(elbow, { -bar * 0.8, 0, 0 }), add(wrist, { -bar * 0.6, 0, 0 }), bar * 0.55)):blend(gg.sphere(elbow, bar * 1.15), bar * 0.6)
            :blend(gg.sphere(wrist, bar * 1.05), bar * 0.6):bone("fore.l"):mirrored()
        p.thigh = long_bone({ hip[1], 0, hip[3] }, knee, bar * 1.35, "thigh.l")
        p.shin = (gg.capsule(add(knee, { -bar * 0.4, 0, 0 }), ankle, bar * 0.95, bar * 0.8) + gg.capsule(add(knee, { bar * 1.2, bar * 0.5, 0 }), add(ankle, { bar, bar * 0.4, 0 }), bar * 0.45))
            :blend(gg.sphere(knee, bar * 1.7), bar * 0.8):bone("shin.l"):mirrored()
        local fingers
        for i = 0, 3 do
            local x = (i - 1.5) * size * 0.4
            local finger = gg.tube({
                { hand[1] + x * 0.5, hand[2] - x * 0.6, hand[3] + size * 0.75, size * 0.16 }, { hand[1] + x * 0.7, hand[2] - x * 0.95, hand[3] - size * 0.1, size * 0.15 },
                { hand[1] + x * 0.6 - size * 0.2, hand[2] - x * 0.9 - size * 0.1, hand[3] - size * 0.85, size * 0.11 },
            })
            fingers = if fingers then fingers + finger else finger
        end
        p.hand = fingers:blend(gg.sphere(add(hand, { 0, 0, size * 0.7 }), size * 0.36), size * 0.2):bone("hand.l"):mirrored()
        local toes_bones = gg.ellipsoid({ ankle[1], m.foot * 0.08, m.ankle * 0.5 }, { sole * 0.6, m.foot * 0.2, m.ankle * 0.62 })
        for i = -1, 1 do
            toes_bones = toes_bones:blend(gg.capsule({ ankle[1] + i * sole * 0.3, -m.foot * 0.02, m.ankle * 0.5 }, { ankle[1] + m.foot * 0.05 + i * sole * 0.72, -m.foot * 0.62, sole * 0.24 }, sole * 0.24, sole * 0.2), sole * 0.12)
        end
        p.foot = toes_bones:above(0):bone("foot.l"):mirrored()

        -- A spine, ribs round it that open in front, collar bones and shoulder blades.
        local bead, tall = bar * 1.5, m.neck - m.hip_z
        local spine
        for i = 0, 9 do
            local z = m.hip_z + tall * i / 9
            local one = gg.ellipsoid({ 0, front * 0.42, z }, { bead * 1.1, bead, tall * 0.045 }) + gg.capsule({ 0, front * 0.42, z }, { 0, front * 0.42 + bead * 1.9, z - tall * 0.02 }, bead * 0.45, bead * 0.25)
            spine = if spine then spine + one else one
        end
        local cage = gg.ellipsoid({ 0, 0, ribs }, { broad * 0.8, front * 1.02, (m.shoulder_z - m.waist_z) * 0.62 })
        local rib_gap = (m.shoulder_z - m.waist_z) * 0.17
        local slices
        for i = -2, 2 do
            local slice = gg.box({ 0, 0, ribs + i * rib_gap }, { broad * 3, front * 4, rib_gap * 0.52 }, rib_gap * 0.12):turned("x", 14, { 0, 0, ribs + i * rib_gap })
            slices = if slices then slices + slice else slice
        end
        local hoops = cage:hollow(bar * 1.5):meet(slices, bar * 0.3):cut(gg.box({ 0, -front, ribs - rib_gap * 2 }, { broad * 0.55, front * 1.2, rib_gap * 2.3 }, bar), bar * 0.5)
        local breast = gg.capsule({ 0, -front * 0.86, ribs + rib_gap * 1.9 }, { 0, -front * 0.89, ribs - rib_gap * 0.6 }, bar * 1.15, bar * 0.8)
        local collar = gg.capsule({ bar, -front * 0.5, m.shoulder_z }, shoulder, bar * 0.8):mirrored()
        local blade = gg.ellipsoid({ broad * 0.52, front * 0.92, ribs + rib_gap * 1.1 }, { broad * 0.24, bar * 0.8, rib_gap * 1.5 }):mirrored()
        p.chest = (hoops + breast + collar + blade):bone("chest")
        p.belly = spine:bone({ "hips", "chest" }, body * 0.06)
        p.hips = gg.ellipsoid({ 0, front * 0.16, m.hip_z + m.trunk * 0.07 }, { m.hip_x + bar * 2.4, front * 0.72, m.trunk * 0.17 })
            :cut(gg.ellipsoid({ 0, -front * 0.2, m.hip_z + m.trunk * 0.18 }, { (m.hip_x + bar) * 0.78, front * 0.8, m.trunk * 0.2 }), bar)
            :cut(gg.capsule({ m.hip_x * 0.62, -front, m.hip_z + m.trunk * 0.01 }, { m.hip_x * 0.62, front, m.hip_z + m.trunk * 0.01 }, bar * 1.2):mirrored(), bar * 0.6):bone("hips")
        p.neck = gg.capsule({ 0, front * 0.42, m.neck - tall * 0.03 }, { 0, head * 0.06, m.chin + head * 0.22 }, bead * 0.95):bone({ "chest", "head" }, body * 0.03)

        -- A skull: hollows for eyes that may glow in them, a nose hole and teeth.
        local socket = eye * 1.45
        local bite = mouth_z + head * 0.015
        local hollows = gg.ellipsoid({ eye_x, face(eye_x, eye_z) + eye * 0.1, eye_z - eye * 0.1 }, { socket * 0.95, eye * 1.35, socket }):mirrored()
        local hole = gg.tube({ { 0, face(0, nose_z) + head * 0.01, nose_z + head * 0.03, head * 0.014 }, { 0, face(0, nose_z - head * 0.03) + head * 0.01, nose_z - head * 0.035, head * 0.034 } })
        local teeth = gg.box({ 0, face(0, bite), bite }, { wide * 0.9, head * 0.1, head * 0.012 }, 0)
            + gg.box({ 0, face(0, bite), bite }, { head * 0.012, head * 0.07, head * 0.09 }, 0):repeated({ wide * 0.19, 0, 0 }, 3):mirrored()
        p.mouth = (hollows + hole + teeth):grown(head * 0.004)
        p.head = p.head:cut(gg.ellipsoid({ wide * 1.02, -head * 0.1, m.chin + head * 0.26 }, { wide * 0.34, head * 0.24, head * 0.15 }):mirrored(), head * 0.05)
            :cut(hollows, head * 0.012):cut(hole, head * 0.006):cut(teeth, 0):bone("head")
        p.eyes = gg.sphere({ eye_x, face(eye_x, eye_z) + eye * 0.35, eye_z - eye * 0.1 }, eye * 0.5):bone("eyes"):mirrored()
        p.pupils = gg.sphere({ eye_x, face(eye_x, eye_z) + eye * 0.02, eye_z - eye * 0.1 }, eye * 0.24):bone("eyes"):mirrored()
        melt = bar * 0.5
    end

    -- How softly each melts into the others.
    local melts = {
        chest = body * 0.09, belly = body * 0.09, hips = body * 0.09, thigh = body * 0.06, neck = body * 0.05,
        head = body * 0.03, nose = nose * 0.5, ears = head * 0.03,
    }
    local clad
    if set.flesh == "bones" then clad, melts = { parts = flesh, melts = melts }, {} end

    local back = front + round * 0.1
    places.head = { at = skull, wide = wide, bone = "head" }
    places.crown = { at = { 0, skull[2], set.height }, wide = wide, bone = "head" }
    places.face = { at = { 0, face(0, eye_z), eye_z }, wide = wide, bone = "head" }
    places.brow = { at = { 0, face(0, brow + eye * 0.6), brow + eye * 0.6 }, wide = wide, bone = "head" }
    places.chin = { at = { 0, mouth_y, m.chin + head * 0.06 }, wide = wide, bone = "head" }
    places.neck = { at = { 0, head * 0.04, m.neck + body * 0.012 }, wide = neck * 1.2, bone = "chest", round = { "neck", "chest" } }
    places.chest = { at = { 0, -front, ribs }, wide = broad, bone = "chest", round = { "trunk" } }
    places.back = { at = { 0, back, ribs }, wide = broad, bone = "chest" }
    places.belt = { at = { 0, 0, m.waist_z - m.trunk * 0.1 }, wide = narrow + round * 0.6, bone = "hips", round = { "trunk" } }
    places.tail = { at = { 0, front * 0.9, m.hip_z + m.trunk * 0.04 }, wide = seat, bone = "hips" }
    for side, sign in { l = 1, r = -1 } do
        local at = function(v) return { v[1] * sign, v[2], v[3] } end
        places["shoulder." .. side] = { at = at(shoulder), wide = thick * 0.055, bone = "upper." .. side }
        places["elbow." .. side] = { at = at(elbow), wide = thick * 0.038, bone = "fore." .. side }
        places["wrist." .. side] = { at = at(wrist), wide = thick * 0.03, bone = "fore." .. side, round = { "fore" }, along = at(kit.sub(elbow, wrist)) }
        places["shield." .. side] = { at = add(at({ thick * 0.045, 0, 0 }), at(kit.mix3(elbow, wrist, 0.6))),
            wide = thick * 0.05, bone = "fore." .. side }
        places["hand." .. side] = { at = at(hand), wide = size, bone = "hand." .. side }
        places["held." .. side] = { at = at(hand), wide = size, bone = "held." .. side, held = true }
        places["knee." .. side] = { at = at(add(knee, { 0, -thick * 0.045, 0 })), wide = thick * 0.05, bone = "shin." .. side, round = { "thigh", "shin" } }
        places["ankle." .. side] = { at = at(add(ankle, { 0, 0, body * 0.02 })), wide = thick * 0.036, bone = "shin." .. side, round = { "shin" } }
        places["foot." .. side] = { at = at(toes), wide = sole, bone = "foot." .. side }
    end

    local bones = kit.sides({
        hips = { { 0, 0, m.hip_z }, { 0, 0, m.waist_z } },
        chest = { { 0, 0, m.waist_z }, { 0, 0, m.neck }, "hips" },
        head = { { 0, 0, m.neck }, { 0, 0, set.height }, "chest" },
        eyes = { { 0, 0, eye_z }, { 0, 0, eye_z + eye }, "head", without = "sleep" },
        lids = { { 0, 0, eye_z }, { 0, 0, eye_z + eye }, "head", only = if set.blink > 0 then { "sleep", "idle" } else "sleep" },
        ["upper.l"] = { shoulder, elbow, "chest" },
        ["fore.l"] = { elbow, wrist, "upper.l" },
        ["hand.l"] = { wrist, add(wrist, times(way(14, 20), m.hand * 1.8)), "fore.l" },
        ["held.l"] = { hand, add(hand, { 0, -m.hand * 4, 0 }), "hand.l" },
        ["thigh.l"] = { hip, knee, "hips" },
        ["shin.l"] = { knee, ankle, "thigh.l" },
        ["foot.l"] = { ankle, { ankle[1] + m.foot * 0.05, -m.foot * 0.6, m.ankle * 0.4 }, "shin.l" },
    })
    local whole = { "chest", "belly", "hips", "thigh", "shin", "foot", "neck", "head", "upper", "fore", "hand" }
    if set.nose > 0 then table.insert(whole, "nose") end
    if set.ears ~= "none" then table.insert(whole, "ears") end
    return kit.body({ parts = p, places = places, bones = bones, whole = whole, melts = melts, melt = melt, measures = m, methods = methods, clad = clad,
        ridge = {
            points = { { 0, 0, m.chin + head * 0.9 }, { 0, 0, m.neck }, { 0, 0, m.shoulder_z }, { 0, 0, m.hip_z } }, out = { 0, 1, 0 },
            bones = { "head", "chest", "hips" },
        },
        groups = {
            trunk = { "chest", "belly", "hips" }, arms = { "upper", "fore", "hand" }, legs = { "thigh", "shin", "foot" },
        },
        limbs = { { "upper", "fore", "hand" }, { "thigh", "shin", "foot", across = true } } })
end

-- A limb that points `aim`, turned out by `spread` degrees: the more it hangs, the more it turns.
local function hung(aim, spread)
    local turn = spread * math.max(-aim[3] / kit.long(aim), 0)
    return { aim[1] * cos(turn) - aim[3] * sin(turn), aim[2], aim[1] * sin(turn) + aim[3] * cos(turn) }
end

-- A pose at time `t` of how the body stands, all of it, from `how`:
--
-- - `hips`: moved in leg lengths, to its left, back and up. `tilt`: turned.
-- - `chest`: turned from the hips. `look`: the head turned, whatever is under it.
-- - `l`, `r`: each foot. `y` back and `z` up from rest in leg lengths, `x` out, its `pitch`, `yaw`. `heel`
--   is how far its heel is off the ground in degrees, or its toes if it's under 0: what's down stays put. Or
--   `hang`, where its ankle is from its hip, as the body is turned: out, back, up.
-- - `la`, `ra`: each arm. `swing` forward and `out` from hanging, `bend` at the elbow, `fold` inward. Or
--   `to`, where its wrist is from between the shoulders, in arm lengths: out, back, up. `elbow` is the
--   way it bends then. With `rides`, an arm turns as the body does.
-- - `lheld`, `rheld`: the way what's in the hand points, if not as it's carried. `lhand`, `rhand`: the hand turned.
local function posed(m, t, how)
    local set = m.set
    local leg = m.leg
    local tilt, chest = how.tilt or { 0, 0, 0 }, how.chest or { 0, 0, 0 }
    local look = how.look or { 0, 0, 0 }
    chest = { chest[1] + set.hunch, chest[2], chest[3] }
    local moved = how.hips or { 0, 0, 0 }
    local pose = {
        t,
        hips = { move = times(moved, leg), turn = tilt },
        chest = { turn = chest },
        head = { turn = kit.sub(look, add(tilt, chest)) },
    }
    if how.puff then pose.chest.stretch = how.puff end
    -- Between the shoulders, once the hips and chest have turned.
    local middle = turned(add({ 0, 0, m.waist_z - m.hip_z }, turned({ 0, 0, m.shoulder[3] - m.waist_z }, chest)), tilt)
    middle = add(add(middle, { 0, 0, m.hip_z }), times(moved, leg))
    for side, sign in { l = 1, r = -1 } do
        local foot = how[side] or {}
        local to = { (m.foot_x + (foot.x or 0) * leg) * sign, (foot.y or 0) * leg, m.ankle + (foot.z or 0) * leg }
        local turn = { foot.pitch or 0, 0, (foot.yaw or 6) * sign }
        if foot.heel then
            local down = { 0, if foot.heel > 0 then -m.ball else m.heel, -m.ankle }
            turn[1] = foot.heel
            to = add(to, kit.sub(turned(down, { 0, 0, turn[3] }), turned(down, turn)))
        end
        if foot.hang then
            local hip = add(add({ 0, 0, m.hip_z }, turned({ m.hip_x * sign, 0, 0 }, tilt)), times(moved, leg))
            to = add(hip, turned(times({ foot.hang[1] * sign, foot.hang[2], foot.hang[3] }, leg), tilt))
            turn = kit.along(tilt, turn[1])
        end
        pose["shin." .. side] = { to = to, bend = { 0.12 * sign, -1, 0 } }
        pose["foot." .. side] = { turn = turn }
        local arm = how[side .. "a"] or {}
        local upper, fore
        if arm.to then
            local start = add(middle, turned(turned({ m.shoulder[1] * sign, 0, 0 }, chest), tilt))
            local to = add(middle, times(arm.to, m.upper + m.fore))
            local elbow = arm.elbow or { 0.7, 0.4, -0.7 }
            to[1] = middle[1] + arm.to[1] * sign * (m.upper + m.fore)
            local joint, hand = kit.joint(start, to, m.upper, m.fore, { elbow[1] * sign, elbow[2], elbow[3] })
            upper, fore = kit.sub(joint, start), kit.sub(hand, joint)
        else
            local swing, out = arm.swing or 3, arm.out or 14
            upper = way(swing, out)
            fore = way(swing + (arm.bend or 16), (arm.fold and -arm.fold) or out * 0.45)
            if set.spread > 0 and not arm.rides then
                upper, fore = hung(upper, set.spread), hung(fore, set.spread * 0.55)
            end
            upper[1], fore[1] = upper[1] * sign, fore[1] * sign
            if arm.rides then
                upper, fore = turned(turned(upper, chest), tilt), turned(turned(fore, chest), tilt)
            end
        end
        pose["upper." .. side], pose["fore." .. side] = { aim = upper }, { aim = fore }
        pose["hand." .. side] = { turn = how[side .. "hand"] or { 0, 0, 0 } }
        local held = how[side .. "held"]
        if not held then
            held = CARRIED[set.carry]
            held = { held[1] * sign, held[2], held[3] }
            if arm.rides then held = turned(held, tilt) end
        end
        pose["held." .. side] = { aim = held }
    end
    return pose
end

-- Lowers the hips of `how` until the legs named reach their feet.
local function within(m, how, legs)
    local short = 0
    for _, side in legs do
        local sign, foot = if side == "l" then 1 else -1, how[side]
        local hip = add(add({ 0, 0, m.hip_z }, turned({ m.hip_x * sign, 0, 0 }, how.tilt)), times(how.hips, m.leg))
        local to = { (m.foot_x + (foot.x or 0) * m.leg) * sign, foot.y * m.leg, m.ankle + foot.z * m.leg }
        short = math.max(short, kit.short(hip, to, (kit.long(kit.sub(m.knee, m.hip)) + kit.long(kit.sub(m.ankle_at, m.knee))) * 0.985))
    end
    how.hips[3] -= short / m.leg
end

-- A walk or a run at `speed`. `gait.arms` holds the arms, or they swing, as `late` behind the legs as it says.
-- It's lowest at `gait.sinks`, just after a foot lands, and highest half a step on.
local function going(m, name, speed, gait)
    local set, leg = m.set, m.leg
    local seconds = gait.stride * leg / speed
    local step = {
        stride = gait.stride * leg, planted = gait.planted, lifted = gait.lifted * leg,
        lands = gait.lands, leaves = gait.leaves, heel = m.heel, ball = m.ball, ankle = m.ankle,
    }
    local count = math.clamp(math.round(seconds * 30), 10, 24)
    return kit.round(seconds, speed, count, function(t)
        local round = function(turns, late) return cos(360 * (turns * t - (late or 0))) end
        local how = { l = {}, r = {} }
        for side, phase in { l = t, r = t + 0.5 } do
            local back, up, pitch = kit.step(phase, step)
            how[side] = { y = back / leg + gait.behind, z = up / leg, pitch = pitch, x = gait.narrow, yaw = 5 }
        end
        local on = {}
        if t % 1 < gait.planted then table.insert(on, "l") end
        if (t + 0.5) % 1 < gait.planted then table.insert(on, "r") end
        -- Over the foot that carries.
        local side = gait.sway * set.sway * round(1, gait.planted / 2)
        how.hips = { side, 0, gait.high - gait.bob * set.bounce * round(2, gait.sinks) }
        how.tilt = { gait.tilt + set.lean * 0.4, -gait.drop * set.sway * round(1, gait.planted / 2 + 0.03), -gait.yaw * round(1) }
        within(m, how, on)
        how.chest = {
            gait.lean + set.lean * 0.6 + gait.nod * round(2, gait.sinks + 0.12), gait.drop * set.sway * round(1, gait.planted / 2 + 0.06) * 0.9,
            gait.yaw * 1.9 * set.swing * round(1, 0.02),
        }
        how.look = { gait.look + gait.nod * 0.5 * round(2, gait.sinks + 0.3), 0, -gait.yaw * 0.15 * round(1) }
        local arm = function(late)
            local swing = gait.swing * set.swing * round(1, late)
            return {
                swing = gait.forward + swing, out = gait.out,
                bend = gait.bend + gait.folds * round(1, late + 0.07), fold = gait.fold,
            }
        end
        if gait.arms then how.la, how.ra = gait.arms, gait.arms else how.la, how.ra = arm(0.5 + gait.late), arm(gait.late) end
        return posed(m, t, how)
    end)
end

-- What goes first as a body turns and what follows, in seconds. A blow starts at the hips and gets to
-- what's in the hand last. Feet keep the time of the pose. The head keeps the chest's, as it turns back against
-- it to look ahead: any later, and it would look away as the chest swings round.
local TRAILS = { hips = -0.035, chest = -0.015, head = -0.02, fore = 0.01, hand = 0.02, held = 0.025 }
-- The same as it falls over: its head and its arms get there after its back.
local FALLS = { hips = -0.03, head = 0.06, upper = 0.05, fore = 0.09, hand = 0.1, held = 0.1 }

local function clips(m)
    local set, leg = m.set, m.leg
    local pace = math.sqrt(9.81 * leg)
    -- A smaller body does all it does quicker, but not so quick that its poses don't show.
    local slow = math.clamp(math.sqrt(leg / 0.6), 0.8, 2.2)
    local at = function(t, how) return posed(m, t, how) end
    local wide = 0.05 * set.stance
    -- What's done once and what goes round. Their poses' times are seconds, of a body whose legs are 0.6 m long.
    local once = function(seconds, poses, grounded, trails)
        return { seconds = seconds * slow, loops = false, poses = kit.trailing(seconds, poses, false, trails or TRAILS), grounded = grounded }
    end
    local again = function(seconds, poses, trails)
        return { seconds = seconds * slow, poses = kit.trailing(seconds, poses, true, trails or TRAILS) }
    end
    -- How far the body rises as it breathes, as every size of it shows.
    local breath = 0.0045 * set.height / leg
    local stand = function(more)
        local how = {
            hips = { 0, 0, -0.012 }, l = { x = wide * 0.5, yaw = 12 }, r = { x = wide * 0.5, yaw = 12 },
            la = { swing = 2, out = 13, bend = 16 }, ra = { swing = 2, out = 13, bend = 16 },
        }
        for name, value in more or {} do how[name] = value end
        return how
    end
    -- Ready to fight: the left foot ahead, knees bent, both hands up.
    local ready = function(more)
        local how = {
            hips = { 0, 0, -0.07 }, tilt = { 3, 0, -14 }, chest = { 6, 0, -10 },
            l = { y = -0.2, x = 0.07, yaw = 4 }, r = { y = 0.2, x = 0.08, yaw = 34 },
            la = { swing = 34, out = 18, bend = 74, fold = 12 }, ra = { swing = 8, out = 24, bend = 66, fold = 2 },
        }
        for name, value in more or {} do how[name] = value end
        return how
    end
    -- Both hands on what the right holds, at `place` from between the shoulders, which points `way`.
    local grip = function(more, place, points)
        local how = ready(more)
        local low = kit.sub(place, times(points, 0.26 / kit.long(points)))
        how.ra = { to = { -place[1], place[2], place[3] }, elbow = { 0.9, 0.2, -0.6 } }
        how.la = { to = low, elbow = { 0.9, 0.2, -0.6 } }
        how.rheld = points
        return how
    end
    -- Both hands up to a load on its head, as high as they reach.
    local loaded = function(low)
        local arm = m.upper + m.fore
        local up = math.min((set.height - m.shoulder_z) / arm + 0.06, 0.94)
        local out = math.max(m.head * mix(0.36, 0.5, m.small) / arm - m.shoulder[1] / arm, 0.05)
        return { to = { m.shoulder[1] / arm + math.min(out, math.sqrt(1 - up * up)), -0.1, up - (low or 0) }, elbow = { 1, -0.3, 0.1 } }
    end
    local all = {}

    -- Each part breathes a little after what carries it, and its weight goes from foot to foot.
    all.idle = function()
        local breaths = math.max(math.round(set.blink), 1)
        local seconds = 1.7 * slow * breaths
        local clip = kit.round(seconds, 0, 10 * breaths, function(t)
            local goes = function(late) return cos(360 * (t * breaths - late)) end
            local arm = { swing = 1 + goes(0.2), out = 14.5 + 1.8 * goes(0.12), bend = 18 + 2.5 * goes(0.2) }
            return posed(m, t, stand({
                hips = { 0.01 * goes(0.25), 0, -0.02 - breath + breath * goes(0) }, tilt = { 0, -0.7 * goes(0.25), 0 },
                chest = { 0.6 - 1.4 * goes(0.05), 0.5 * goes(0.25), 0 }, look = { 0.5 - 1.6 * goes(0.16), 0, 0 }, puff = 1.008 + 0.008 * goes(0.03),
                la = arm, ra = arm,
            }))
        end)
        if set.blink > 0 then
            -- Late in the last breath, the eyes close as wide as they are to a slit, which the lids take the place
            -- of for long enough that 6 frames a second have them.
            local from = 1 - 0.8 / seconds
            local function open(share) return { stretch = share, scale = math.sqrt(share) } end
            local gone = { scale = 0 }
            for i, key in { { open(1), gone }, { open(0.5), {} }, { open(0.2), {} }, { gone, {} } } do
                for _, at in { (i - 1) * 0.035, 0.38 - (i - 1) * 0.035 } do
                    table.insert(clip.poses, { from + at / seconds, eyes = key[1], lids = key[2] })
                end
            end
            table.sort(clip.poses, function(a, b) return a[1] < b[1] end)
        end
        return clip
    end
    all.guard = function()
        return kit.round(1.1 * slow, 0, 8, function(t)
            local goes = function(late) return cos(360 * (t - late)) end
            return posed(m, t, ready({
                hips = { 0, 0.012 * goes(0.25), -0.075 - breath * 1.4 + breath * 1.4 * goes(0) }, chest = { 7 - 1.5 * goes(0.06), 0, -10 + goes(0.1) }, look = { -goes(0.16), 0, 0 },
                la = { swing = 32.5 + 2.5 * goes(0.12), out = 19 - goes(0.12), bend = 75 - 3 * goes(0.18), fold = 12 },
                ra = { swing = 6.5 + 2.5 * goes(0.14), out = 25 - goes(0.14), bend = 67 - 3 * goes(0.2), fold = 2 },
            }))
        end)
    end
    all.walk = function()
        local speed, stride = kit.pace(set.walk, 0.42 * pace, 1.42 * leg, 0.55, 1.23)
        return going(m, "walk", speed, {
            stride = stride / leg, planted = 0.6, lifted = 0.09, lands = 22, leaves = 46, behind = 0.02, narrow = -0.03,
            high = -0.05, bob = 0.034, sinks = 0.2, sway = 0.035, drop = 4, yaw = 7, tilt = 1, lean = 2, nod = 1.8, look = 1,
            swing = 27, late = 0.07, forward = 2, out = 11, bend = 18, folds = 11,
        })
    end
    -- A walk under a load on its head.
    all.carry = function()
        local speed, stride = kit.pace(set.walk, 0.42 * pace, 1.42 * leg, 0.55, 1.23)
        return going(m, "carry", speed, {
            stride = stride / leg, planted = 0.62, lifted = 0.09, lands = 18, leaves = 42, behind = 0.02, narrow = -0.02,
            high = -0.07, bob = 0.024, sinks = 0.2, sway = 0.04, drop = 4, yaw = 4, tilt = 1, lean = 1, nod = 0.8, look = 0,
            swing = 0, forward = 0, out = 0, bend = 0, folds = 0, arms = loaded(),
        })
    end
    -- Standing under it.
    all.hold = function()
        local under = function(t, deep)
            local arm = loaded(deep)
            return at(t, stand({
                hips = { 0, 0, -0.03 - deep * 0.3 }, l = { x = wide, yaw = 14 }, r = { x = wide, yaw = 14 }, la = arm, ra = arm,
            }))
        end
        return { seconds = 2 * slow, poses = { under(0, 0), under(0.5, 0.05) } }
    end
    all.run = function()
        local speed, stride = kit.pace(set.run, 1.3 * pace, 2.7 * leg, 0.38, 1.26)
        return going(m, "run", speed, {
            stride = stride / leg, planted = 0.36, lifted = 0.3, lands = 8, leaves = 58, behind = 0.07, narrow = -0.045,
            high = -0.035, bob = 0.08, sinks = 0.18, sway = 0.02, drop = 5, yaw = 12, tilt = 8, lean = 12, nod = 3, look = 4,
            swing = 48, late = 0.05, forward = 6, out = 15, bend = 82, folds = 18, fold = 9,
        })
    end
    all.sneak = function()
        local speed = 0.26 * pace
        return going(m, "sneak", speed, {
            stride = 1.05, planted = 0.64, lifted = 0.14, lands = 4, leaves = 38, behind = 0.02, narrow = -0.02,
            high = -0.25, bob = 0.03, sinks = 0.2, sway = 0.03, drop = 3, yaw = 8, tilt = 12, lean = 20, nod = 1.5, look = -4,
            swing = 16, late = 0.07, forward = 26, out = 20, bend = 62, folds = 8, fold = 6,
        })
    end
    -- Up from the ground, and held while it rises.
    all.jump = function()
        local low, high = { swing = -38, out = 16, bend = 20 }, { swing = 108, out = 24, bend = 26 }
        return once(0.42, {
            at(0, stand({ hips = { 0, 0.03, -0.24 }, tilt = { 6, 0, 0 }, chest = { 20, 0, 0 }, look = { 0, 0, 0 }, la = low, ra = low })),
            at(0.13, stand({
                hips = { 0, -0.02, 0.05 }, chest = { -5, 0, 0 }, look = { -12, 0, 0 }, puff = 1.05,
                l = { y = 0.05, z = 0.03, pitch = 50 }, r = { y = 0.1, z = 0.03, pitch = 54 }, la = high, ra = high,
            })),
            at(0.42, stand({
                hips = { 0, 0, 0 }, tilt = { 5, 0, 0 }, chest = { 5, 0, 0 }, look = { -6, 0, 0 },
                l = { hang = { 0.02, -0.32, -0.6 }, pitch = 26 }, r = { hang = { 0.02, 0.2, -0.85 }, pitch = 50 },
                la = { swing = 88, out = 44, bend = 38 }, ra = { swing = 76, out = 50, bend = 38 },
            })),
        })
    end
    all.fall = function()
        local held = function(t, up, kick)
            return at(t, stand({
                hips = { 0, 0, 0 }, tilt = { 6, 0, 0 }, chest = { 2, 0, 0 }, look = { 8, 0, 0 },
                l = { hang = { 0.05, -0.2 + kick, -0.78 }, pitch = 18 }, r = { hang = { 0.05, 0.14 - kick, -0.88 }, pitch = 34 },
                la = { swing = 14, out = 104 + up, bend = 24, fold = -112 - up }, ra = { swing = 14, out = 104 - up, bend = 24, fold = -112 + up },
            }))
        end
        return { seconds = 0.5 * slow, poses = { held(0, 9, 0.04), held(0.5, -9, -0.04) } }
    end
    -- Down at once, its arms after it, and a little too far up again.
    all.land = function()
        local feet = { x = wide * 0.5, yaw = 12 }
        local low = function(t, deep, arms)
            return at(t, stand({
                hips = { 0, 0.05 * deep, -0.36 * deep }, tilt = { 14 * deep, 0, 0 }, chest = { 18 * deep, 0, 0 }, look = { 8 * deep, 0, 0 }, puff = 1 - 0.05 * deep, l = feet, r = feet,
                la = { swing = 24, out = arms, bend = 30 }, ra = { swing = 24, out = arms, bend = 30 },
            }))
        end
        return once(0.5, {
            at(0, stand({
                hips = { 0, 0, -0.03 }, chest = { 4, 0, 0 }, la = { swing = 20, out = 78, bend = 20 },
                ra = { swing = 20, out = 78, bend = 20 }, l = feet, r = feet,
            })),
            low(0.08, 0.94, 52), low(0.15, 1, 24), low(0.23, 0.8, 20),
            at(0.38, stand({ hips = { 0, -0.01, -0.004 }, chest = { -3, 0, 0 }, look = { -2, 0, 0 }, puff = 1.015, l = feet, r = feet, la = { swing = -4, out = 18, bend = 14 }, ra = { swing = -4, out = 18, bend = 14 } })),
            at(0.5, stand()),
        })
    end
    -- Over its shoulders and up again.
    all.roll = function()
        local poses = {}
        for i = 0, 12 do
            local t = i / 12
            local tuck = smooth(0, 0.22, t) * (1 - smooth(0.72, 1, t))
            local turn = 360 * smooth(0.02, 0.9, t)
            -- Its middle stays as high as a ball's, so that its back is on the ground as it turns over.
            local ball, over = m.trunk * 0.62 / leg, m.trunk * 0.42 / leg
            local low = ball - over * cos(turn) - m.hip_z / leg
            table.insert(poses, at(t * 0.55, stand({
                hips = { 0, over * sin(turn) * tuck, mix(-0.02, low, tuck) }, tilt = { turn, 0, 0 }, chest = { 42 * tuck, 0, 0 }, look = { turn + 62 * tuck, 0, 0 },
                l = { hang = { 0.02, -0.3 * tuck, -0.985 + 0.52 * tuck }, pitch = 20 * tuck },
                r = { hang = { 0.02, -0.26 * tuck, -0.985 + 0.54 * tuck }, pitch = 20 * tuck },
                la = { swing = 2 + 58 * tuck, out = 14, bend = 16 + 66 * tuck, rides = true },
                ra = { swing = 2 + 58 * tuck, out = 14, bend = 16 + 66 * tuck, rides = true },
            })))
        end
        return once(0.55, poses, true, {})
    end

    -- A blow has five parts, and its poses are in this order: a coil, fast, that drifts on for as long as an eye takes
    -- to see it, a strike in a tenth of a second, a pose past it that the weight sinks into, and a slow way back. The front
    -- foot comes off the ground in the coil, lands ahead before the blow does, and steps back.
    local ahead = function(far) return { y = -far, x = 0.07, yaw = 4 } end
    local back = function(heel) return { y = 0.2, x = 0.08, yaw = 34, heel = heel } end
    local steps = function(far) return { y = -far, z = 0.06, x = 0.07, yaw = 4, pitch = -6 } end

    -- One hand's cut, from over its own shoulder down across the body.
    all.slash = function()
        local rest = { rheld = { -0.1, -0.75, 0.65 } }
        local coil = function(t, far)
            return at(t, ready({
                hips = { -0.02, 0.08 + 0.03 * far, -0.08 - 0.02 * far }, tilt = { -1, 0, -28 - 6 * far }, chest = { -4 - 3 * far, 0, -32 - 9 * far }, look = { 0, 0, -6 },
                l = steps(0.24), r = back(), la = { swing = 58 + 7 * far, out = 10, bend = 40, fold = 20 },
                ra = { to = { 0.75, 0.18 + 0.1 * far, 0.5 + 0.05 * far }, elbow = { 1, 0.3, -0.5 } }, rheld = { -0.28, 0.55 + 0.25 * far, 0.75 - 0.25 * far },
            }))
        end
        local past = function(t, sunk, far)
            return at(t, ready({
                hips = { 0.03, -0.12, -0.13 - 0.05 * sunk }, tilt = { 8, 0, 14 + 5 * far }, chest = { 16 + 4 * sunk, 0, 32 + 8 * far }, look = { 4 + 3 * sunk, 0, 6 },
                l = ahead(0.44), r = back(26), la = { swing = -28 - 8 * far, out = 34, bend = 40 },
                ra = { to = { -0.42 - 0.1 * far, -0.66 + 0.22 * far, -0.34 - 0.12 * far }, elbow = { 0.7, -0.6, -0.4 } }, rheld = { 0.85, -0.45 + 0.85 * far, -0.42 - 0.08 * far },
            }))
        end
        return once(0.86, {
            at(0, ready(rest)), coil(0.13, 0), coil(0.27, 1),
            at(0.33, ready({
                hips = { 0.01, -0.06, -0.1 }, tilt = { 4, 0, -6 }, chest = { 8, 0, -8 }, l = ahead(0.44), r = back(10),
                ra = { to = { 0.46, -0.6, 0.44 }, elbow = { 1, 0.3, -0.4 } }, rheld = { -0.5, -0.05, 0.86 }, la = { swing = 10, out = 26, bend = 40 },
            })),
            at(0.365, ready({
                hips = { 0.02, -0.1, -0.12 }, tilt = { 6, 0, 5 }, chest = { 14, 0, 12 }, l = ahead(0.44), r = back(18),
                ra = { to = { 0.12, -0.9, 0.06 }, elbow = { 1, 0.2, -0.3 } }, rheld = { -0.4, -0.9, 0.12 }, la = { swing = -12, out = 32, bend = 40 },
            })),
            past(0.41, 0, 0), past(0.48, 1, 0.8), past(0.58, 0.6, 1),
            at(0.72, ready({
                hips = { 0.01, -0.05, -0.1 }, tilt = { 5, 0, -2 }, chest = { 11, 0, 8 }, look = { 2, 0, 2 }, l = steps(0.32), r = back(8),
                ra = { to = { 0.1, -0.62, -0.38 }, elbow = { 0.9, 0.1, -0.5 } }, rheld = { 0.3, -0.85, 0.05 }, la = { swing = 12, out = 24, bend = 58 },
            })),
            at(0.86, ready(rest)),
        })
    end
    all.stab = function()
        local rest = { rheld = { 0, -0.95, 0.3 } }
        local coil = function(t, far)
            return at(t, ready({
                hips = { 0, 0.09 + 0.03 * far, -0.1 - 0.02 * far }, tilt = { 0, 0, -30 - 5 * far }, chest = { 2 + 2 * far, 0, -26 - 7 * far }, l = steps(0.26), r = back(),
                ra = { to = { 0.42, 0.28 + 0.08 * far, -0.2 }, elbow = { 0.6, 0.9, 0 } }, rheld = { 0, -1, 0.06 }, la = { swing = 62 + 6 * far, out = 10, bend = 30, fold = 16 },
            }))
        end
        local thrust = function(t, far, sunk)
            return at(t, ready({
                hips = { 0, -0.2, -0.16 - 0.03 * sunk }, tilt = { 8, 0, 16 }, chest = { 12 + 3 * sunk, 0, 26 + 3 * sunk }, look = { 3 * sunk, 0, 0 }, l = ahead(0.52), r = back(32),
                ra = { to = { 0.02, -far, -0.02 }, elbow = { 0.8, 0.1, -0.6 } }, rheld = { 0, -1, 0.02 }, la = { swing = -34 - 6 * sunk, out = 30, bend = 34 },
            }))
        end
        return once(0.8, {
            at(0, ready(rest)), coil(0.12, 0), coil(0.26, 1), thrust(0.35, 1.03, 0), thrust(0.42, 0.97, 1), thrust(0.52, 0.99, 0.8),
            at(0.67, ready({
                hips = { 0, -0.07, -0.11 }, tilt = { 5, 0, 0 }, chest = { 9, 0, 6 }, l = steps(0.36), r = back(10),
                ra = { to = { 0.14, -0.62, -0.22 }, elbow = { 0.7, 0.4, -0.5 } }, rheld = { 0, -1, 0.1 }, la = { swing = 8, out = 24, bend = 56 },
            })),
            at(0.8, ready(rest)),
        })
    end
    -- Both hands' blow, from overhead to the ground in front. It rises onto its toes, and lands on the blow.
    all.smash = function()
        local rest = function(t) return at(t, grip({ chest = { 6, 0, 0 }, tilt = { 3, 0, -6 } }, { -0.06, -0.52, -0.34 }, { 0, -0.62, 0.78 })) end
        local high = function(t, far)
            return at(t, grip({
                hips = { 0, 0.05 + 0.02 * far, -0.01 + 0.04 * far }, tilt = { -3 - 2 * far, 0, 0 }, chest = { -12 - 8 * far, 0, 0 }, look = { -6 - 3 * far, 0, 0 },
                l = { y = -0.2, x = 0.08, z = 0.05 + 0.03 * far, pitch = -8 }, r = { y = 0.2, x = 0.1, yaw = 28, heel = 14 + 12 * far },
            }, { -0.04, 0.08 + 0.08 * far, 0.82 }, { 0, 0.85 + 0.1 * far, 0.36 - 0.22 * far }))
        end
        local down = function(t, sunk, place, points)
            return at(t, grip({
                hips = { 0, -0.1, -0.2 - 0.1 * sunk }, tilt = { 14 + 3 * sunk, 0, 0 }, chest = { 26 + 9 * sunk, 0, 0 }, look = { 10 + 8 * sunk, 0, 0 }, puff = 1 - 0.03 * sunk,
                l = { y = -0.36, x = 0.08 }, r = { y = 0.2, x = 0.1, yaw = 28, heel = 24 },
            }, place, points))
        end
        return once(1, {
            rest(0), high(0.18, 0), high(0.36, 1),
            at(0.42, grip({
                hips = { 0, -0.04, -0.04 }, tilt = { 6, 0, 0 }, chest = { 6, 0, 0 }, look = { 4, 0, 0 }, l = { y = -0.36, x = 0.08 }, r = { y = 0.2, x = 0.1, yaw = 28, heel = 26 },
            }, { -0.04, -0.58, 0.5 }, { 0, 0.1, 1 })),
            down(0.46, 0, { -0.02, -0.84, -0.3 }, { 0, -0.88, -0.46 }), down(0.54, 1, { -0.02, -0.78, -0.4 }, { 0, -0.84, -0.54 }), down(0.68, 0.7, { -0.02, -0.78, -0.38 }, { 0, -0.86, -0.5 }),
            at(0.84, grip({
                hips = { 0, -0.04, -0.12 }, tilt = { 8, 0, -4 }, chest = { 14, 0, 0 }, look = { 6, 0, 0 }, l = { y = -0.28, x = 0.08, z = 0.05, pitch = -6 }, r = { y = 0.2, x = 0.1, yaw = 30, heel = 8 },
            }, { -0.05, -0.64, -0.38 }, { 0, -0.92, 0.2 })),
            rest(1),
        })
    end
    all.punch = function()
        local guard = { to = { 0.12, -0.42, 0.02 }, elbow = { 0.5, 0.2, -1 } }
        local rest = { la = guard, ra = { to = { 0.14, -0.34, 0 }, elbow = { 0.5, 0.2, -1 } } }
        local coil = function(t, far)
            return at(t, ready({
                hips = { -0.02, 0.05 + 0.02 * far, -0.1 - 0.02 * far }, tilt = { 2, 0, -22 - 4 * far }, chest = { 4, 0, -24 - 7 * far }, look = { 2, 0, -3 }, la = guard,
                ra = { to = { 0.36, 0.02 + 0.07 * far, -0.08 }, elbow = { 0.8, 0.8, -0.4 } },
            }))
        end
        local hit = function(t, far, sunk)
            return at(t, ready({
                hips = { 0.02, -0.11, -0.1 - 0.03 * sunk }, tilt = { 6, 0, 18 }, chest = { 10 + 3 * sunk, 0, 34 + 3 * sunk }, look = { 2 + 2 * sunk, 0, 0 }, la = { to = { 0.16, -0.34, 0 }, elbow = { 0.6, 0.4, -1 } },
                ra = { to = { -0.1, -far, 0.06 }, elbow = { 0.9, 0, -0.5 } }, r = back(32),
            }))
        end
        return once(0.62, { at(0, ready(rest)), coil(0.09, 0), coil(0.19, 1), hit(0.265, 1.03, 0), hit(0.32, 0.95, 1), hit(0.4, 0.97, 0.7), at(0.62, ready(rest)) })
    end
    -- A bow in the left hand, drawn by the right.
    all.bow = function()
        local side = { tilt = { 0, 0, -48 }, chest = { 0, 0, -22 }, look = { 0, 0, 0 }, l = { y = -0.24, x = 0.02, yaw = 0 }, r = { y = 0.2, x = 0.06, yaw = 70 } }
        local drawn = function(t, more, bow, string)
            local how = ready(side)
            for name, value in more do how[name] = value end
            how.la, how.lheld = { to = bow, elbow = { 0.6, 0, -0.8 } }, { 0, 0, 1 }
            how.ra = { to = string, elbow = { 0.35, 1, 0.12 } }
            return at(t, how)
        end
        return once(1.05, {
            drawn(0, {}, { 0.02, -0.72, -0.3 }, { 0.02, -0.5, -0.32 }),
            drawn(0.2, {}, { 0.0, -1.02, 0.08 }, { 0.02, -0.76, 0.06 }),
            drawn(0.46, { hips = { 0, 0.03, -0.08 }, chest = { -2, 0, -30 } }, { 0.0, -1.04, 0.09 }, { 0.12, -0.02, 0.12 }),
            drawn(0.68, { hips = { 0, 0.04, -0.085 }, chest = { -3, 0, -32 } }, { 0.0, -1.04, 0.1 }, { 0.13, 0.02, 0.12 }),
            drawn(0.72, { hips = { 0, 0.02, -0.08 }, chest = { -4, 0, -37 } }, { 0.05, -1.03, 0.04 }, { 0.4, 0.24, 0.1 }),
            drawn(0.84, { hips = { 0, 0.02, -0.075 }, chest = { -3, 0, -35 } }, { 0.04, -1.0, 0.0 }, { 0.44, 0.26, 0.04 }),
            drawn(1.05, {}, { 0.02, -0.72, -0.3 }, { 0.02, -0.5, -0.32 }),
        }, false, { hips = -0.01, chest = -0.005, head = 0.02 })
    end
    -- What's in the right hand fired ahead, the left under it.
    all.shoot = function()
        local aim = function(t, back, up, nods)
            local how = grip({ hips = { 0, back * 0.16, -0.07 - back * 0.1 }, chest = { 4 - up * 45, 0, -6 - back * 20 }, look = { -nods, 0, 0 } }, { -0.06, -0.84 + back, 0.02 + up }, { 0, -1, up * 3 })
            how.la.to = { -0.02, -0.82 + back, -0.05 + up }
            return at(t, how)
        end
        return once(0.5, { aim(0, 0, 0, 0), aim(0.05, 0.18, 0.13, 5), aim(0.12, 0.15, 0.09, 4), aim(0.3, -0.02, -0.02, -1), aim(0.5, 0, 0, 0) }, false, { hips = 0.02, chest = 0.01, head = 0.02 })
    end
    -- Gathered at its middle, then thrown out ahead from both hands.
    all.cast = function()
        local both = function(t, more, to)
            local how = stand(more)
            how.la, how.ra = { to = to, elbow = { 0.9, 0.3, -0.5 } }, { to = to, elbow = { 0.9, 0.3, -0.5 } }
            return at(t, how)
        end
        local gathers = function(t, far)
            return both(t, {
                hips = { 0, 0.05 + 0.03 * far, -0.12 - 0.05 * far }, tilt = { 2, 0, 0 }, chest = { 8 + 8 * far, 0, -4 * far }, look = { 8 + 4 * far, 0, 0 }, l = { y = -0.1, z = 0.05, x = 0.05 }, r = { x = wide * 0.5, yaw = 12 },
            }, { 0.1 - 0.02 * far, -0.3 + 0.08 * far, -0.2 - 0.06 * far })
        end
        local out = function(t, far, sunk)
            return both(t, {
                hips = { 0, -0.09, -0.07 - 0.04 * sunk }, tilt = { 4, 0, 0 }, chest = { 8 + 4 * sunk, 0, 0 }, look = { -4 + 3 * sunk, 0, 0 }, l = { y = -0.3, x = 0.05 }, r = { x = wide * 0.5, yaw = 12, heel = 22 },
            }, { 0.2, -far, 0.15 + 0.02 * sunk })
        end
        return once(0.96, {
            at(0, stand()), gathers(0.18, 0), gathers(0.38, 1), out(0.47, 0.98, 0), out(0.54, 0.9, 1), out(0.7, 0.93, 0.6),
            both(0.83, { hips = { 0, -0.03, -0.05 }, chest = { 4, 0, 0 }, l = { y = -0.16, z = 0.06, x = 0.05 }, r = { x = wide * 0.5, yaw = 12, heel = 6 } }, { 0.36, -0.5, -0.5 }),
            at(0.96, stand()),
        })
    end
    -- Behind what's on the left arm.
    all.block = function()
        return kit.round(1.2 * slow, 0, 8, function(t)
            local goes = function(late) return cos(360 * (t - late)) end
            return posed(m, t, ready({
                hips = { 0, 0.04 + 0.008 * goes(0.25), -0.17 - breath * 1.4 + breath * 1.4 * goes(0) }, tilt = { 6, 0, -20 }, chest = { 12 - 1.5 * goes(0.06), 0, -4 }, look = { 6 - goes(0.16), 0, 0 },
                la = { to = { -0.12, -0.46, 0.012 + 0.012 * goes(0.1) }, elbow = { 1, -0.7, -0.3 } }, ra = { swing = -13 + 2 * goes(0.15), out = 26, bend = 70 - 3 * goes(0.2) },
            }))
        end)
    end

    -- It folds over the blow at once, hangs there, springs a little too straight and stands.
    all.hurt = function()
        local folds = function(t, far, nods)
            return at(t, stand({
                hips = { 0, 0.15 * far, -0.03 - 0.1 * far }, tilt = { -7 * far, 0, 6 * far }, chest = { 27 * far, 6 * far, 12 * far }, look = { nods, 4 * far, -6 * far },
                l = { y = -0.03, x = wide, yaw = 10 }, r = { y = 0.1, x = wide, yaw = 22 }, la = { swing = 4 + 46 * far, out = 14 + 20 * far, bend = 16 + 22 * far }, ra = { swing = 4 + 34 * far, out = 14 + 26 * far, bend = 16 + 40 * far },
            }))
        end
        return once(0.5, {
            folds(0, 0.3, 4), folds(0.07, 1, 12), folds(0.17, 0.85, 26),
            at(0.33, stand({ hips = { 0, 0.02, -0.02 }, chest = { -5, 0, 0 }, look = { -5, 0, 0 }, l = { y = -0.02, z = 0.02, x = wide }, r = { y = 0.05, z = 0.03, x = wide, yaw = 16 }, la = { swing = -4, out = 20, bend = 18 }, ra = { swing = -4, out = 20, bend = 18 } })),
            at(0.5, stand()),
        }, false, { chest = 0.01, head = 0.02, upper = 0.02, fore = 0.03, hand = 0.04, held = 0.05 })
    end
    -- Onto its back, and there it stays.
    -- Struck off its feet onto its back, and there it stays. Its back lands first, then its head and its arms.
    all.die = function()
        local floor = -(m.hip_z - m.thick * 0.12) / leg
        local fallen = function(t, tilt, low, back, knees, arms, turns)
            return at(t, stand({
                hips = { 0.03 * turns, back, low }, tilt = { tilt, 0, -8 * turns }, chest = { -4 * math.sin(knees * 3), 0, -10 * turns }, look = { tilt - 6, 0, 34 * turns },
                l = { hang = { 0.1, -0.36 * knees, -0.985 + 0.24 * knees }, pitch = 24 }, r = { hang = { 0.06, -0.1 * knees, -0.985 + 0.05 * knees }, pitch = 24 },
                la = { swing = 60 * arms, out = 30 + 26 * (1 - arms), bend = 24, rides = true },
                ra = { swing = 74 * arms, out = 26 + 38 * (1 - arms), bend = 24, rides = true },
                rheld = { -0.6 - 0.3 * (1 - arms), -0.5 + (1 - arms), 0.6 * arms }, lheld = { 0.6 + 0.3 * (1 - arms), -0.5 + (1 - arms), 0.6 * arms },
            }))
        end
        return once(1.15, {
            at(0, stand({ hips = { 0, 0.02, -0.03 }, chest = { 6, 0, 0 }, look = { 4, 0, 0 } })),
            at(0.08, stand({
                hips = { 0, 0.09, -0.08 }, tilt = { -8, 0, 0 }, chest = { 24, 0, -8 }, look = { 16, 0, 0 }, l = { y = -0.02, x = wide }, r = { y = 0.04, x = wide },
                la = { swing = 48, out = 30, bend = 30 }, ra = { swing = 38, out = 34, bend = 50 },
            })),
            at(0.24, stand({
                hips = { 0, 0.17, -0.16 }, tilt = { -16, 0, -2 }, chest = { -14, 0, -6 }, look = { -24, 0, 4 }, l = { y = -0.02, x = wide, heel = -16 }, r = { y = 0.04, x = wide, heel = -10 },
                la = { swing = 62, out = 40, bend = 30 }, ra = { swing = 70, out = 40, bend = 36 },
            })),
            fallen(0.45, -56, floor * 0.6, 0.32, 1, 1, 0.2), fallen(0.58, -90, floor, 0.4, 0.75, 0.75, 0.6), fallen(0.68, -83, floor + 0.06, 0.41, 0.85, 0.4, 0.8),
            fallen(0.79, -90, floor, 0.41, 0.6, 0.08, 1), fallen(0.95, -90, floor, 0.41, 0.36, 0, 1), fallen(1.15, -90, floor, 0.41, 0.34, 0, 1),
        }, true, FALLS)
    end

    -- A jump with both arms thrown up, a knee higher than the other, that lands in a crouch.
    all.cheer = function()
        local crouch = function(t, deep)
            return at(t, stand({
                hips = { 0, 0.02, -0.06 - 0.16 * deep }, tilt = { 5 * deep, 0, 0 }, chest = { 3 + 7 * deep, 0, 0 }, look = { -2, 0, 0 }, puff = 1 - 0.04 * deep, l = { x = wide }, r = { x = wide },
                la = { swing = 62, out = 34, bend = 104 }, ra = { swing = 62, out = 34, bend = 104 }, lheld = { 0.6, -0.5, 0.6 }, rheld = { -0.6, -0.5, 0.6 },
            }))
        end
        local up = function(t, high, tucks, arms)
            return at(t, stand({
                hips = { 0, 0, high }, chest = { -6 - 3 * tucks, 0, 3 * tucks }, look = { -12 - 4 * tucks, 0, 0 }, puff = 1.03,
                l = { x = wide, z = high + 0.24 * tucks, y = -0.05 * tucks, heel = 40 }, r = { x = wide, z = high + 0.05 * tucks, y = 0.12 * tucks, heel = 48 },
                la = { swing = arms, out = 24 + 8 * tucks, bend = 18 }, ra = { swing = arms + 6, out = 26 + 8 * tucks, bend = 14 }, lheld = { 0.85, 0.15, 0.45 }, rheld = { -0.85, 0.15, 0.45 },
            }))
        end
        return again(0.78, { crouch(0, 1), crouch(0.09, 0.9), up(0.2, 0.03, 0, 140), up(0.38, 0.24, 1, 166), up(0.56, 0.03, 0.1, 158), crouch(0.66, 0.75) }, { hips = 0, chest = 0.015, head = 0.03, upper = 0.03, fore = 0.05, hand = 0.06, held = 0.07 })
    end
    -- Its hand comes after its forearm, and its body leans away.
    all.wave = function()
        return kit.round(0.66 * slow, 0, 8, function(t)
            local goes = function(late) return cos(360 * (t - late)) end
            local over = goes(0)
            return posed(m, t, stand({
                hips = { -0.02 + 0.006 * goes(0.4), 0, -0.02 + 0.008 * cos(720 * t) }, chest = { 0, -4 - 2 * goes(0.45), -4 }, look = { 0, 6 + 2.5 * goes(0.1), 0 },
                ra = { to = { 0.66 + over * 0.22, -0.16, 0.62 - math.abs(over) * 0.05 }, elbow = { 1, 0.1, -0.7 } },
                rheld = { -0.45 * goes(0.16), -0.2, 1 }, rhand = { 0, 14 * goes(0.16), 0 },
            }))
        end)
    end
    -- A hand, then the other, then both, a nod to each, and its weight goes with them.
    all.talk = function()
        local says = function(t, left, right, nod, turn)
            return at(t, stand({
                hips = { turn * 0.004, 0, -0.018 - math.abs(nod) * 0.001 }, tilt = { 0, -turn * 0.2, turn * 0.4 }, chest = { 1 + nod * 0.3, 0, turn * 1.2 }, look = { nod, turn * 0.6, turn * 0.6 },
                la = { swing = 8 + 14 * left, out = 14 + 8 * left, bend = 26 + 58 * left, fold = -14 * left },
                ra = { swing = 8 + 14 * right, out = 14 + 8 * right, bend = 26 + 58 * right, fold = -14 * right },
            }))
        end
        return again(2, {
            says(0, 0.1, 0.9, 0, 4), says(0.36, 0.1, 0.6, 7, 4), says(0.68, 0.2, 1.05, -3, 1), says(1.06, 0.95, 0.9, 6, -5),
            says(1.4, 0.7, 0.65, -3, -5), says(1.72, 0.3, 0.4, 5, 0),
        }, { hips = -0.04, head = -0.03, fore = 0.05, hand = 0.09, held = 0.09 })
    end
    -- On a seat as high as its knees.
    local thigh = (m.hip_z - m.knee_z) / leg
    local seat = function(t, deep, more)
        local how = stand({
            hips = { 0, 0, -thigh * 0.94 }, tilt = { -4, 0, 0 }, chest = { 4 - deep * 2, 0, 0 }, look = { deep * 2, 0, 0 }, puff = 1 + deep * 0.02,
            l = { y = -thigh, x = wide, yaw = 10 }, r = { y = -thigh * 0.94, x = wide, yaw = 10 },
            la = { swing = 20, out = 12, bend = 42, fold = -4 }, ra = { swing = 20, out = 12, bend = 42, fold = -4 },
        })
        for name, value in more or {} do how[name] = value end
        return at(t, how)
    end
    -- It breathes, and rocks a little as it does.
    all.sit = function()
        return kit.round(2.6 * slow, 0, 10, function(t)
            local goes = function(late) return cos(360 * (t - late)) end
            local arm = { swing = 20 + 1.5 * goes(0.2), out = 12 + goes(0.14), bend = 42 + 2 * goes(0.22), fold = -4 }
            return seat(t, 0, {
                chest = { 5 - 2.6 * goes(0), 0.8 * goes(0.3), 0 }, look = { 2 - 2.4 * goes(0.12), 0, 2 * goes(0.3) }, puff = 1.01 + 0.01 * goes(-0.04), la = arm, ra = arm,
            })
        end)
    end
    -- On that seat, from a bowl that stands in its left hand, with what's in its right.
    all.eat = function()
        local arm = m.upper + m.fore
        -- Its mouth, from between the shoulders.
        local ahead, above = m.head * mix(0.42, 0.47, m.small) / arm, (m.chin + m.head * 0.2 - m.shoulder_z) / arm
        local bowl = { to = { 0.02, -math.max(ahead * 0.95, 0.6), -0.12 }, elbow = { 1, 0.2, -0.6 } }
        local bites = function(t, up, nod)
            local from, to = { 0.2, -0.72, 0.1 }, { 0.3, -ahead - 0.2, above - 0.06 }
            return seat(t, 0, {
                chest = { 8 - nod * 0.4, 0, 0 }, look = { nod, 0, 0 }, la = bowl, lheld = { 0, 0, 1 },
                ra = { to = { mix(from[1], to[1], up), mix(from[2], to[2], up), mix(from[3], to[3], up) }, elbow = { 1, 0.3, -0.5 } },
                rheld = { mix(0.45, 0.9, up), mix(-0.3, 0.4, up), mix(-0.8, 0.12, up) },
            })
        end
        return again(2.2, { bites(0, 0, 14), bites(0.3, -0.12, 16), bites(0.85, 1, 2), bites(1.25, 1.02, 6), bites(1.75, 0.1, 12) }, { hips = 0, chest = 0, head = 0.06, held = 0.02 })
    end
    -- On its back, its middle over the origin and its feet to the front.
    all.sleep = function()
        local low = -(m.hip_z - m.thick * 0.12) / leg
        local breathes = function(t, deep)
            return at(t, stand({
                hips = { 0, (m.hip_z - set.height / 2) / leg, low }, tilt = { -90, 0, 0 }, chest = { 2, 0, 0 }, look = { -84, 0, 14 }, puff = 1 + deep * 0.035,
                l = { hang = { 0.1, -0.05, -0.97 }, pitch = 30, yaw = 26 }, r = { hang = { 0.12, -0.2, -0.9 }, pitch = 26, yaw = 30 },
                la = { to = { 0.3, -0.62, 0.34 + deep * 0.04 }, elbow = { 1, -0.2, 0.1 } }, ra = { to = { 0.16, -0.5, 0.36 + deep * 0.04 }, elbow = { 1, -0.2, 0.1 } },
                lheld = { -1, -0.2, 0 }, rheld = { 1, -0.2, 0 },
            }))
        end
        return { seconds = 4.6 * slow, grounded = true, poses = { breathes(0, 0), breathes(0.42, 1) } }
    end

    -- Both hands' swing of a pick, an axe or a hoe, from over a shoulder down to what's in front, again and again.
    -- It goes up slowly, waits there, and comes down in a sixth of a second. The body sinks after it.
    all.dig = function()
        local low = function(t, down, sink)
            return at(t, grip({
                hips = { 0, -0.08, -0.17 - sink }, tilt = { 12, 0, 4 }, chest = { 24 + down, 0, 4 }, look = { 14 + down, 0, 0 },
                l = { y = -0.3, x = 0.09 }, r = { y = 0.24, x = 0.1, yaw = 28, heel = 18 },
            }, { -0.02, -0.8, -0.24 - sink }, { 0, -0.94, -0.34 - sink }))
        end
        local high = function(t, far)
            return at(t, grip({
                hips = { -0.02, 0.05 + 0.02 * far, -0.03 + 0.015 * far }, tilt = { -4, 0, -8 }, chest = { -12 - 7 * far, 0, -10 - 3 * far }, look = { 2 - 2 * far, 0, 4 },
                l = { y = -0.27, x = 0.09, z = 0.03 + 0.02 * far, pitch = -6 }, r = { y = 0.24, x = 0.1, yaw = 28, heel = 4 * far },
            }, { -0.2, 0.05 + 0.06 * far, 0.8 + 0.03 * far }, { -0.1, 0.72 + 0.2 * far, 0.65 - 0.3 * far }))
        end
        return again(1.7, {
            low(0, 2, 0), low(0.08, 8, 0.05), low(0.26, 2, 0.01),
            at(0.68, grip({ hips = { 0, -0.02, -0.12 }, tilt = { 5, 0, 0 }, chest = { 10, 0, -2 }, look = { 8, 0, 0 }, l = { y = -0.3, x = 0.09 }, r = { y = 0.24, x = 0.1, yaw = 28, heel = 8 } },
                { -0.06, -0.66, 0.16 }, { 0, -0.7, 0.72 })),
            high(1.18, 0), high(1.53, 1),
        })
    end
    -- A hammer's taps at what's in front, held by the other hand.
    all.build = function()
        local lean = { hips = { 0, -0.06, -0.12 }, tilt = { 8, 0, 6 }, look = { 12, 0, 0 }, l = { y = -0.24, x = 0.07 }, r = { y = 0.2, x = 0.09, yaw = 30, heel = 8 } }
        local taps = function(t, turn, to, points)
            local how = ready(lean)
            how.chest = { 14 + turn * 0.3, 0, turn }
            how.la = { to = { 0.12, -0.84, -0.2 }, elbow = { 1, 0.1, -0.6 } }
            how.ra, how.rheld = { to = to, elbow = { 1, 0.3, -0.4 } }, points
            return at(t, how)
        end
        return again(0.9, {
            taps(0, 14, { 0.08, -0.88, -0.02 }, { 0.12, -0.98, -0.1 }),
            taps(0.09, 13, { 0.12, -0.8, 0.08 }, { 0.12, -0.9, 0.3 }),
            taps(0.2, 12, { 0.11, -0.83, 0.05 }, { 0.12, -0.92, 0.2 }),
            taps(0.54, -16, { 0.56, -0.36, 0.5 }, { 0, 0.3, 0.95 }),
            taps(0.76, -20, { 0.59, -0.28, 0.56 }, { 0, 0.5, 0.86 }),
        })
    end
    -- Both hands busy at a bench, a stove or a machine as high as its waist.
    all.tend = function()
        return kit.round(1.8 * slow, 0, 12, function(t)
            local busy = function(late)
                local turn = 360 * (t - late)
                return { to = { 0.2 + 0.14 * cos(turn), -0.74 - 0.14 * sin(turn), -0.24 + 0.08 * cos(turn * 2) }, elbow = { 1, 0.3, -0.6 } }
            end
            local sway = cos(360 * t)
            return posed(m, t, {
                hips = { 0.015 * sway, -0.02, -0.03 }, tilt = { 4, 0, 0 }, chest = { 12, 0, 5 * sway }, look = { 18, 0, 6 * cos(360 * (t - 0.12)) },
                l = { y = -0.05, x = wide, yaw = 12 }, r = { y = 0.05, x = wide, yaw = 12 }, la = busy(0), ra = busy(0.5),
            })
        end)
    end
    -- Up a ladder or a wall in front, a hand and the foot across from it at once.
    all.climb = function()
        return kit.round(0.8 * slow, 0, 12, function(t)
            local reach = function(late) return 0.5 + 0.5 * cos(360 * (t - late)) end
            local left, right = reach(0), reach(0.5)
            local off = function(late) return math.max(math.sin(2 * math.pi * (t - late)), 0) end
            return posed(m, t, {
                hips = { 0.03 * (right - left), 0.05, -0.12 }, tilt = { 4, 4 * (right - left), 0 }, chest = { 2, -6 * (right - left), 6 * (right - left) },
                look = { -16, 0, 0 },
                l = { y = -0.3 + 0.1 * off(0.5), x = 0.08, z = 0.1 + 0.34 * right, pitch = 8, yaw = 14 },
                r = { y = -0.3 + 0.1 * off(0), x = 0.08, z = 0.1 + 0.34 * left, pitch = 8, yaw = 14 },
                la = { to = { 0.26, -0.56 + 0.12 * off(0.5), 0.2 + 0.56 * left }, elbow = { 1, 0.4, -0.7 } },
                ra = { to = { 0.26, -0.56 + 0.12 * off(0), 0.2 + 0.56 * right }, elbow = { 1, 0.4, -0.7 } },
            })
        end)
    end
    all.swim = function()
        return kit.round(1.1 * slow, 0.3 * pace, 16, function(t)
            local kick = function(late) return cos(360 * (2 * t - late)) end
            local stroke = function(late)
                local turn = (360 * (t + late)) % 360
                return { swing = 180 - turn, out = 16, bend = 14 + 50 * math.max(sin(turn), 0), rides = true }
            end
            local rock = 16 * cos(360 * t)
            return posed(m, t, {
                hips = { 0, 0, -0.2 }, tilt = { 74, rock * 0.6, 0 }, chest = { -4, rock, 0 }, look = { 34, rock * 0.4, 0 },
                l = { hang = { 0.02, 0.17 * kick(0), -0.9 }, pitch = 62 }, r = { hang = { 0.02, 0.17 * kick(0.5), -0.9 }, pitch = 62 },
                la = stroke(0), ra = stroke(0.5),
            })
        end)
    end
    return all
end

-- What makes a toy squat. Over 3 heads tall it's less of one the taller it is, and at 6 it has a usual body's.
local SQUAT = { "shoulders", "hips", "legs", "arms", "hands", "feet", "spread", "bounce", "sway" }

return function(given)
    local set = kit.settings("biped", given, KNOWN, LIKE)
    if given and given.like == "toy" and set.heads > 3 then
        for _, name in SQUAT do
            if given[name] == nil then set[name] = mix(set[name], KNOWN[name][1], math.min((set.heads - 3) / 3, 1)) end
        end
    end
    local m = measured(set)
    local body = shaped(m)
    body.clips = clips(m)
    return body
end
