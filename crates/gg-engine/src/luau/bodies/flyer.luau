-- gg.flyer: a body on two wings, a bird's, a bat's, a bee's or a dragon's, and what it does.
--
-- A wing is three panels, each on its own bone, that slide over each other as it folds.
local kit = ...
local add, sub, times, mix, smooth, turned = kit.add, kit.sub, kit.times, kit.mix, kit.smooth, kit.turned
local sin, cos = kit.sin, kit.cos

local KNOWN = {
    height = { 0.4, 0.03, 30 }, build = { 1, 0.4, 2.5 }, long = { 1, 0.5, 2.5 }, upright = { 35, 0, 80 },
    span = { 1, 0.3, 2.5 }, wings = { "feather", { "feather", "skin", "insect" } }, chord = { 1, 0.4, 2.5 },
    neck = { 1, 0, 6 }, head = { 1, 0.4, 2.5 }, eyes = { 1, 0.3, 3 }, mouth = { "beak", { "beak", "muzzle", "none" } }, beak = { 1, 0.2, 3 },
    ears = { "none", { "none", "pointed", "horns" } }, tail = { 1, 0, 5 }, fan = { "feather", { "feather", "thin", "none" } }, legs = { 1, 0, 2.5 },
    flap = { 1, 0.3, 3 }, fly = { 0, 0, 200 },
}
local LIKE = {
    bird = {},
    eagle = { height = 0.8, span = 1.35, build = 0.95, head = 0.85, beak = 1.1, upright = 48, chord = 1.15, flap = 0.7 },
    duck = { height = 0.45, long = 1.25, upright = 12, neck = 2.33, head = 0.9, beak = 1.3, span = 0.85, tail = 0.5, legs = 0.7 },
    bat = { height = 0.35, wings = "skin", mouth = "muzzle", ears = "pointed", head = 1.35, eyes = 1.2, neck = 0.17, tail = 0.2, fan = "thin", span = 1.3, chord = 1.2, upright = 60, legs = 0.6 },
    bee = { height = 0.3, wings = "insect", mouth = "none", ears = "none", head = 1.15, eyes = 1.7, neck = 0.07, build = 1.35, tail = 0, fan = "none", span = 0.62, upright = 8, legs = 0.5, flap = 3 },
    dragon = { height = 2.4, wings = "skin", mouth = "muzzle", ears = "horns", head = 0.8, neck = 3.5, tail = 2.83, fan = "thin", span = 1.5, chord = 1.25, long = 1.25, upright = 22, build = 0.95, legs = 1.25, flap = 0.8 },
}

local function measured(set)
    local h = set.height
    local m = { set = set, h = h }
    -- The trunk is an egg, its middle over the feet.
    m.thick = h * 0.2 * set.build
    m.long = h * 0.32 * set.long
    m.leg = h * 0.24 * set.legs
    m.along = { 0, -cos(set.upright), sin(set.upright) }
    m.middle = { 0, 0, m.leg + mix(m.thick, m.long, sin(set.upright)) * 0.92 }
    m.head = h * 0.155 * set.head
    m.neck = h * (set.neck * 0.3) * 0.62
    m.base = add(m.middle, times(m.along, m.long * 0.72))
    local up = math.clamp(set.upright + 22, 25, 78)
    m.poll = add(m.base, times({ 0, -cos(up), sin(up) }, m.neck + m.head * 0.9))
    m.root = add(m.middle, times(m.along, -m.long * 0.86))
    -- Folded, the arm goes down the trunk's side and the forearm up again. The hand lies back over
    -- them, so that the wing narrows toward the tail.
    local back = function(out, more) return { out, cos(set.upright + more), -sin(set.upright + more) } end
    local down = { 0.12, -sin(set.upright), -cos(set.upright) }
    local lies = {
        kit.frame(add(times(down, 0.9), { 0.3, 0.2, 0 }), back(0, 0)), kit.frame(add(times(down, -0.9), { 0.14, -0.2, 0 }), back(0, 0)),
        kit.frame(back(-0.05, 5), down),
    }
    if set.wings == "insect" then lies = { kit.frame({ 0.45, 1, 0.16 }, { -1, 0.45, -0.3 }), kit.straight, kit.straight } end
    m.folds = { kit.turn(kit.straight, lies[1]), kit.turn(lies[1], lies[2]), kit.turn(lies[2], lies[3]) }
    if set.wings == "insect" then m.folds = { m.folds[1], { 0, 0, 0 }, { 0, 0, 0 } } end
    m.arm = h * 0.3 * set.span
    m.chord = h * 0.34 * set.chord
    return m
end

local function shaped(m)
    local set, h, thick, long, head = m.set, m.h, m.thick, m.long, m.head
    local p, places = {}, {}
    local lean = function(shape, about) return shape:turned("x", -set.upright, about) end
    p.chest = lean(gg.ellipsoid({ 0, m.middle[2] - long * 0.22, m.middle[3] }, { thick, long * 0.74, thick * 1.02 }), m.middle):bone("chest")
    p.hips = lean(gg.ellipsoid({ 0, m.middle[2] + long * 0.4, m.middle[3] }, { thick * 0.78, long * 0.66, thick * 0.76 }), m.middle):bone("hips")
    p.neck = gg.tube({
        { 0, mix(m.middle[2], m.base[2], 0.6), mix(m.middle[3], m.base[3], 0.6), thick * 0.72 },
        { 0, mix(m.base[2], m.poll[2], 0.45), mix(m.base[3], m.poll[3], 0.42), mix(thick * 0.6, head * 0.72, 0.6) },
        { 0, m.poll[2], m.poll[3], head * 0.7 },
    }):bone({ "chest", "neck", "head" }, thick * 0.5)
    local x, y, z = m.poll[1], m.poll[2], m.poll[3]
    p.head = gg.ellipsoid({ x, y - head * 0.1, z + head * 0.1 }, { head * 0.9, head, head * 0.92 })
    local tip = { 0, y - head * 1.05, z }
    if set.mouth == "beak" then
        local out = head * 0.95 * set.beak
        tip = { 0, y - head * 0.95 - out, z - head * 0.2 }
        p.beak = gg.tube({ { 0, y - head * 0.8, z + head * 0.05, head * 0.36 }, { 0, mix(y - head * 0.9, tip[2], 0.55), z + head * 0.02, head * 0.24 }, { 0, tip[2], tip[3], head * 0.05 } }):bone("head")
        p.jaw = gg.tube({ { 0, y - head * 0.75, z - head * 0.22, head * 0.24 }, { 0, tip[2] + out * 0.3, z - head * 0.3, head * 0.07 } }):bone("jaw")
    elseif set.mouth == "muzzle" then
        local out = head * (if set.ears == "horns" then 1.15 else 0.35)
        tip = { 0, y - head * 0.9 - out, z - head * 0.12 }
        p.head = p.head:blend(gg.tube({ { 0, y - head * 0.6, z - head * 0.05, head * 0.6 }, { 0, tip[2] + head * 0.3, z - head * 0.1, head * 0.4 } }), head * 0.35)
        p.jaw = gg.tube({ { 0, y - head * 0.3, z - head * 0.5, head * 0.4 }, { 0, tip[2] + head * 0.38, z - head * 0.48, head * 0.24 } }):bone("jaw")
        p.nose = gg.ellipsoid({ 0, tip[2] - head * 0.06, z + head * 0.02 }, { head * 0.17, head * 0.1, head * 0.12 }):bone("head")
    end
    p.head = p.head:bone("head")
    local eye = head * 0.2 * set.eyes
    local from = { head * 2.4, y - head * 2.2, z + head * 0.45 }
    local eye_at = p.head:touch(from, sub({ 0, y - head * 0.2, z + head * 0.28 }, from))
    p.eyes = gg.ellipsoid({ 0, 0, 0 }, { eye * 0.62, eye * 0.8, eye }):turned("z", -42):moved(eye_at):bone("head"):mirrored()
    p.pupils = gg.ellipsoid({ eye * 0.36, -eye * 0.22, 0 }, { eye * 0.4, eye * 0.46, eye * 0.66 }):turned("z", -34):moved(eye_at):bone("head"):mirrored()
    if set.ears == "pointed" then
        local at = { head * 0.42, y + head * 0.05, z + head * 0.72 }
        p.ears = gg.slab({ 0, 0, 0 }, { { -head * 0.36, 0 }, { -head * 0.26, head * 0.6 }, { 0, head * 1.15 }, { head * 0.26, head * 0.6 }, { head * 0.36, 0 } }, head * 0.16, { bevel = head * 0.05, rounded = head * 0.04 })
            :cut(gg.ellipsoid({ 0, -head * 0.1, head * 0.42 }, { head * 0.17, head * 0.09, head * 0.4 }), head * 0.03):turned("y", 20):moved(at):bone("head"):mirrored()
    elseif set.ears == "horns" then
        p.ears = gg.tube({
            { head * 0.42, y + head * 0.2, z + head * 0.7, head * 0.2 }, { head * 0.62, y + head * 0.9, z + head * 1.15, head * 0.14 },
            { head * 0.72, y + head * 1.6, z + head * 1.3, head * 0.02 },
        }):bone("head"):mirrored()
    end

    -- Wings, spread flat: an arm, a forearm and a hand, each with its panel behind it.
    local arm, chord = m.arm, m.chord
    local shoulder = add(add(m.middle, times(m.along, long * 0.34)), { thick * 0.62, 0, thick * 0.42 })
    local bend = if set.wings == "skin" then -0.34 else -0.2
    local elbow = add(shoulder, { arm * 0.82, arm * 0.16, 0 })
    local wrist = add(elbow, { arm * 0.95, arm * bend, 0 })
    local hand = add(wrist, { arm * 1.25, arm * 0.36, 0 })
    m.shoulder, m.elbow, m.wrist, m.hand = shoulder, elbow, wrist, hand
    local z_at = shoulder[3]
    -- A panel through places seen from above, `thick` metres thick, its sides a little below its front.
    local function panel(points, deep, drop)
        local flat = {}
        for i, at in points do flat[i] = { at[1], at[2] } end
        return gg.slab({ 0, 0, z_at - (drop or 0) }, flat, deep, { axis = "z", bevel = deep * 0.42, rounded = deep * 0.1 })
    end
    local at = function(from, x, y) return { from[1] + x * arm, from[2] + y * chord } end
    if set.wings == "insect" then
        local wing = function(turn, size)
            return gg.ellipsoid({ size * 0.95, 0, 0 }, { size, size * 0.4, h * 0.012 }):turned("z", turn):moved(shoulder)
        end
        p.wing = (wing(-8, arm * 1.75) + wing(32, arm * 1.25):moved({ 0, thick * 0.25, -h * 0.012 })):bone("wing1.l"):mirrored()
    else
        local deep = h * (if set.wings == "skin" then 0.018 else 0.026)
        local one, two, three
        if set.wings == "skin" then
            -- Skin hangs in curves between its fingers.
            one = panel({ at(shoulder, -0.12, 0), at(elbow, 0.05, -0.08), at(elbow, 0.1, 0.98), at(elbow, -0.34, 0.86), at(shoulder, 0.1, 0.98), at(shoulder, -0.15, 0.75) }, deep)
            two = panel({ at(elbow, -0.05, -0.08), at(wrist, 0.05, -0.06), at(wrist, 0.22, 1.12), at(wrist, -0.22, 0.98), at(elbow, 0.45, 1.0), at(elbow, 0.02, 1.02) }, deep, deep * 0.5)
            three = panel({ at(wrist, -0.05, -0.06), at(hand, 0, 0), at(hand, -0.22, 0.42), at(hand, -0.42, 0.86), at(wrist, 0.52, 0.94), at(wrist, 0.12, 1.12) }, deep, deep)
            local bone = function(a, b, r1, r2) return gg.capsule(a, b, r1, r2) end
            local finger = h * 0.017
            p.fingers = bone(shoulder, elbow, finger * 1.7, finger * 1.3):bone("wing1.l")
                + bone(elbow, wrist, finger * 1.3, finger * 1.1):bone("wing2.l")
                + (bone(wrist, hand, finger, finger * 0.5) + bone(wrist, { wrist[1] + arm * 0.8, wrist[2] + chord * 0.82, z_at }, finger * 0.9, finger * 0.4)
                    + bone(wrist, { wrist[1] + arm * 0.16, wrist[2] + chord * 1.06, z_at }, finger * 0.9, finger * 0.4)
                    + bone(wrist, { wrist[1] + arm * 0.02, wrist[2] - chord * 0.24, z_at + finger }, finger * 0.9, finger * 0.2)):bone("wing3.l")
            p.fingers = p.fingers:mirrored()
        else
            -- Feathers: short ones over long, their tips a saw's.
            local function edge(from, to, count, long_from, long_to, spread)
                local points = {}
                for i = 0, count do
                    local t = i / count
                    local x, y = mix(from[1], to[1], t), mix(from[2], to[2], t)
                    local long = mix(long_from, long_to, t) * chord
                    local out = (spread or 0) * t * arm
                    if i > 0 then table.insert(points, { x + out * 0.9 - arm * 0.05, y + long * 0.86 }) end
                    table.insert(points, { x + out, y + long })
                end
                return points
            end
            local function feathers(front, back)
                local points = table.clone(front)
                for i = #back, 1, -1 do table.insert(points, back[i]) end
                return points
            end
            one = panel(feathers({ at(shoulder, -0.12, -0.08), at(elbow, 0.04, -0.12) }, edge(at(shoulder, -0.05, 0), at(elbow, 0.1, 0), 3, 0.78, 0.86)), deep)
            two = panel(feathers({ at(elbow, -0.05, -0.12), at(wrist, 0.05, -0.12) }, edge(at(elbow, -0.05, 0), at(wrist, 0.12, 0), 3, 0.88, 1)), deep, deep * 0.5)
            three = panel(feathers({ at(wrist, -0.05, -0.12), at(wrist, 0.5, -0.02), at(hand, 0.02, 0.06) }, edge(at(wrist, 0, 0), at(hand, -0.05, 0.1), 5, 1.02, 0.24, 0.16)), deep, deep)
            -- The short feathers over them, for another color.
            p.coverts = gg.join({
                panel({ at(shoulder, -0.12, -0.1), at(elbow, 0.04, -0.14), at(elbow, 0.06, 0.36), at(shoulder, -0.1, 0.36) }, deep, -deep * 0.55):bone("wing1.l"),
                panel({ at(elbow, -0.05, -0.14), at(wrist, 0.05, -0.14), at(wrist, 0.14, 0.4), at(elbow, -0.02, 0.36) }, deep, -deep * 0.2):bone("wing2.l"),
                panel({ at(wrist, -0.05, -0.14), at(wrist, 0.52, -0.04), at(wrist, 0.72, 0.24), at(wrist, 0.06, 0.4) }, deep, deep * 0.3):bone("wing3.l"),
            }):mirrored()
        end
        p.wing = (one:bone("wing1.l") + two:bone("wing2.l") + three:bone("wing3.l")):mirrored()
    end

    local bones = {
        hips = { m.middle, m.root },
        chest = { m.middle, m.base, "hips" },
        neck = { m.base, m.poll, "chest" },
        head = { m.poll, { 0, y - head * 1.05, z }, "neck" },
        ["wing1.l"] = { shoulder, elbow, "chest" },
        ["wing2.l"] = { elbow, wrist, "wing1.l" },
        ["wing3.l"] = { wrist, hand, "wing2.l" },
    }
    if p.jaw then bones.jaw = { { 0, y - head * 0.3, z - head * 0.35 }, { 0, tip[2] + head * 0.2, z - head * 0.42 }, "head" } end

    local length = h * (set.tail * 0.6) * 0.62
    if set.tail > 0 then
        local lift = math.min(set.upright * 0.5, 30)
        local along = { 0, cos(lift), -sin(lift) }
        local ends = { m.root }
        for i = 1, 3 do
            ends[i + 1] = add(ends[i], times(along, length / 3))
            bones["tail" .. i] = { ends[i], ends[i + 1], if i == 1 then "hips" else `tail{i - 1}`, loose = if set.fan == "feather" then 0.12 else 0.2 + 0.1 * i }
        end
        if set.fan == "feather" then
            local wide = thick * 0.4
            p.tail = gg.slab({ 0, 0, 0 }, {
                { -wide, -h * 0.06 }, { wide, -h * 0.06 }, { wide * 1.7, length * 0.86 }, { wide * 1.1, length * 0.9 }, { wide * 0.9, length }, { 0, length * 0.94 },
                { -wide * 0.9, length }, { -wide * 1.1, length * 0.9 }, { -wide * 1.7, length * 0.86 },
            }, h * 0.03, { axis = "z", bevel = h * 0.01 }):turned("x", -lift):moved(m.root):bone({ "tail1", "tail2", "tail3" }, length * 0.2)
        else
            local fat = thick * (if set.fan == "thin" and set.tail > 0.83 then 0.52 else 0.16)
            p.tail = gg.tube({
                { 0, m.root[2] - long * 0.2, m.root[3] + long * 0.1, fat }, { 0, ends[2][2], ends[2][3], fat * 0.72 }, { 0, ends[3][2], ends[3][3], fat * 0.42 },
                { 0, ends[4][2], ends[4][3], fat * 0.12 },
            }):bone({ "tail1", "tail2", "tail3" }, length * 0.14)
        end
        places.tail = { at = ends[4], wide = thick * 0.3, bone = "tail3" }
    end

    if set.legs > 0 then
        local limb = h * 0.024 * (0.5 + 0.5 * set.build) * (if set.fan == "thin" and set.tail > 0.83 then 2.6 else 1)
        local hip = { thick * 0.44, m.middle[2] + long * 0.06, m.middle[3] - thick * 0.42 }
        local ankle = { thick * 0.46, m.middle[2] + h * 0.02, h * 0.035 + limb * 0.5 }
        local knee = add(kit.mix3(hip, ankle, 0.46), { 0, -h * 0.05, 0 })
        m.hip, m.knee, m.ankle = hip, knee, ankle
        bones["thigh.l"], bones["shin.l"] = { hip, knee, "hips" }, { knee, ankle, "thigh.l" }
        bones["foot.l"] = { ankle, add(ankle, { 0, -h * 0.08, -h * 0.02 }), "shin.l" }
        p.thigh = gg.capsule(hip, knee, math.max(thick * 0.3, limb * 1.6), limb * 1.3):bone("thigh.l"):mirrored()
        p.shin = gg.capsule(knee, ankle, limb * 1.15, limb * 0.9):bone("shin.l"):mirrored()
        local toe = function(turn, size)
            return gg.capsule(ankle, add({ ankle[1], ankle[2], limb * 0.7 }, { sin(turn) * size, -cos(turn) * size, 0 }), limb * 0.95, limb * 0.6)
        end
        local size = h * 0.085 + limb
        p.foot = (toe(0, size) + toe(34, size * 0.9) + toe(-34, size * 0.9) + toe(180, size * 0.55)):above(0):bone("foot.l"):mirrored()
        for side, sign in { l = 1, r = -1 } do
            places["foot." .. side] = { at = { ankle[1] * sign, ankle[2] - size * 0.4, limb }, wide = size, bone = "foot." .. side }
        end
    end
    m.head_at = { x, y, z }
    -- Down the neck and the back to the tail's end.
    local down = { points = { m.poll, m.base, m.middle, m.root }, out = { 0, 0, 1 }, bones = { "head", "neck", "chest", "hips" } }
    if set.tail > 0 and set.fan ~= "feather" then
        for i = 1, 3 do
            table.insert(down.points, bones["tail" .. i][2])
            table.insert(down.bones, "tail" .. i)
        end
    end

    places.head = { at = { x, y, z + head * 0.1 }, wide = head * 0.9, bone = "head" }
    places.crown = { at = { x, y - head * 0.05, z + head * 1.02 }, wide = head * 0.9, bone = "head" }
    places.brow = { at = { x, y - head * 0.95, z + head * 0.5 }, wide = head * 0.9, bone = "head" }
    places.mouth = { at = tip, wide = head * 0.3, bone = "head" }
    places.neck = { at = kit.mix3(m.base, m.poll, 0.4), wide = mix(thick * 0.6, head * 0.72, 0.6), bone = "neck", round = { "neck" }, along = sub(m.poll, m.base) }
    places.chest = { at = add(m.middle, { 0, -thick * 0.9 * sin(set.upright) - long * 0.5 * cos(set.upright), -thick * 0.4 * cos(set.upright) }), wide = thick, bone = "chest" }
    places.back = { at = add(m.middle, { 0, thick * 0.95 * sin(set.upright), thick * 0.95 * cos(set.upright) }), wide = thick, bone = "chest" }
    places.belly = { at = add(m.middle, { 0, 0, -thick * 0.95 }), wide = thick, bone = "hips" }
    places.root = { at = m.root, wide = thick * 0.4, bone = "hips" }

    local melts = { chest = thick * 0.5, neck = thick * 0.45, head = head * 0.3, thigh = thick * 0.2, tail = thick * 0.2, foot = h * 0.01, jaw = head * 0.04, ears = head * 0.06 }
    local whole = { "hips", "chest", "neck", "head" }
    if p.jaw and set.mouth == "muzzle" then table.insert(whole, "jaw") end
    if p.ears and set.ears == "pointed" then table.insert(whole, "ears") end
    if p.tail and set.fan ~= "feather" then table.insert(whole, "tail") end
    if set.legs > 0 then
        for _, name in { "thigh", "shin", "foot" } do table.insert(whole, name) end
    end
    return kit.body({ parts = p, places = places, bones = kit.sides(bones), whole = whole, melts = melts, melt = h * 0.03, measures = m, ridge = down,
        groups = { trunk = { "chest", "hips" }, legs = { "thigh", "shin", "foot" } } })
end

-- A pose at time `t` of how the body is, all of it, from `how`. Lengths are shares of its height.
--
-- - `hips`: moved to its left, back and up. `tilt`: turned. `chest`, `neck`: from what holds each.
-- - `look`: the head turned, whatever is under it. `jaw`: how far open. `tail`: turned up.
-- - `wing`: how far up its arm, forearm and hand are from level, and `sweep`, how far each is turned
--   back. `twist`: its front edge down. Or `folded`, against its sides.
-- - `l`, `r`: a foot, `y` back and `z` up from rest. Or `hang`, where it is from its hip.
local function posed(m, t, how)
    local h, set = m.h, m.set
    local tilt, chest, neck = how.tilt or { 0, 0, 0 }, how.chest or { 0, 0, 0 }, how.neck or { 0, 0, 0 }
    local moved = times(how.hips or { 0, 0, 0 }, h)
    local pose = {
        t, hips = { move = moved, turn = tilt }, chest = { turn = chest }, neck = { turn = neck },
        head = { turn = sub(how.look or { 0, 0, 0 }, add(tilt, add(chest, neck))) },
    }
    if set.mouth ~= "none" then pose.jaw = { turn = { how.jaw or 0, 0, 0 } } end
    if set.tail > 0 then
        for i = 1, 3 do pose["tail" .. i] = { turn = { how.tail or 0, 0, how.wag or 0 } } end
    end
    local wing, sweep = how.wing, how.sweep or { 0, 0, 0 }
    for side, sign in { l = 1, r = -1 } do
        local before_up, before_back = 0, 0
        for i = 1, if how.folded then 0 else 3 do
            local up = wing
            -- Each from the one before it.
            pose[`wing{i}.{side}`] = {
                turn = { if i == 1 then how.twist or 0 else 0, -(up[i] - before_up) * sign, (sweep[i] - before_back) * sign },
            }
            before_up, before_back = up[i], sweep[i]
        end
        if how.folded then
            for i, turn in m.folds do
                pose[`wing{i}.{side}`] = {
                    turn = { turn[1], turn[2] * sign, turn[3] * sign },
                    move = { if i == 1 then m.thick * (if set.wings == "insect" then 0 else 0.3) * sign else 0, 0, 0 },
                    scale = if i > 1 or set.wings == "insect" then 1 elseif set.wings == "skin" then 0.86 else 1.05,
                }
            end
        end
        if set.legs > 0 then
            local foot = how[side] or {}
            local to = { m.ankle[1] * sign, m.ankle[2] + (foot.y or 0) * h, m.ankle[3] + (foot.z or 0) * h }
            local turn = { foot.pitch or 0, 0, 0 }
            if foot.hang then
                local start = add(sub(m.hip, m.middle), times(foot.hang, h))
                to = add(add(m.middle, moved), turned({ start[1] * sign, start[2], start[3] }, tilt))
                turn = kit.along(tilt, turn[1])
            end
            pose["shin." .. side] = { to = to, bend = { 0, -1, 0 } }
            pose["foot." .. side] = { turn = turn }
        end
    end
    return pose
end

local function clips(m)
    local set, h = m.set, m.h
    local insect = set.wings == "insect"
    -- Large wings beat slowly.
    local beat = 0.42 * math.clamp(math.sqrt(h * set.span / 0.4), 0.5, 2.4) / set.flap
    local slow = math.clamp(math.sqrt(h / 0.5), 0.6, 1.8)
    local once = function(seconds, poses) return { seconds = seconds * slow, loops = false, poses = poses } end
    -- In the air the trunk lies level, its feet drawn up behind.
    local level = set.upright * (if insect then 0.2 else 0.72)
    local drawn = { hang = { 0.02, 0.16 * set.legs, -0.1 * set.legs }, pitch = 60 }
    local folded = function(more)
        local how = { folded = true }
        for name, value in more or {} do how[name] = value end
        return how
    end
    -- A beat: down fast and spread, up slower and drawn in. The hand lags behind the arm.
    local beating = function(t, size, more)
        local up = function(late) return cos(360 * (t - late)) end
        local rises = math.max(sin(360 * (t - 0.5)), 0)
        local how = {
            wing = { 6 + 42 * size * up(0), 6 + 52 * size * up(0.09), 4 + 64 * size * up(0.19) },
            sweep = { -8 + 14 * rises, -4 - 14 * rises, 6 + 34 * rises }, twist = 14 * sin(360 * t) * size,
            hips = { 0, 0, -0.07 * size * cos(360 * (t - 0.1)) }, l = drawn, r = drawn, tail = -6 * up(0.2),
        }
        if insect then
            how.wing = { 22 + 46 * up(0), 22 + 46 * up(0), 22 + 46 * up(0) }
            how.sweep = { 6, 6, 6 }
        end
        for name, value in more or {} do
            how[name] = if name == "hips" then add(how.hips, value) else value
        end
        return posed(m, t, how)
    end
    local count = 12
    local all = {}
    all.idle = function()
        local at = function(t, more) return posed(m, t, folded(more)) end
        if set.legs == 0 then return all.hover() end
        return { seconds = 2 * slow, poses = {
            at(0, {}),
            at(0.3, { hips = { 0, 0, -0.012 }, chest = { 1.5, 0, 0 }, look = { 0, 0, 14 }, tail = 3 }),
            at(0.45, { hips = { 0, 0, -0.012 }, chest = { 1.5, 0, 0 }, look = { 4, 0, 16 }, tail = 3 }),
            at(0.62, { hips = { 0, 0, 0 }, look = { 0, 0, -12 } }),
            at(0.85, { hips = { 0, 0, -0.008 }, look = { 6, 0, -8 }, tail = -3 }),
        } }
    end
    all.walk = function()
        if set.legs == 0 then return all.fly() end
        local speed, stride = kit.pace(0, 0.5 * math.sqrt(9.81 * m.leg), 1.5 * m.leg, 0.45)
        local long = kit.long(sub(m.knee, m.hip)) + kit.long(sub(m.ankle, m.knee))
        return kit.round(stride / speed, speed, 12, function(t)
            local how = folded({
                hips = { 0.02 * cos(360 * (t - 0.3)), 0, -0.02 + 0.012 * cos(720 * (t - 0.3)) }, tilt = { 2 * cos(720 * t), 3 * cos(360 * (t - 0.3)), 5 * cos(360 * t) },
                chest = { 0, 0, -5 * cos(360 * t) }, neck = { 9 * cos(720 * (t - 0.12)), 0, 0 }, look = { 0, 0, 0 }, tail = 4 * cos(720 * t),
            })
            local short = 0
            for side, phase in { l = t, r = t + 0.5 } do
                local back, up, pitch = kit.step(phase, { stride = stride, planted = 0.6, lifted = m.leg * 0.24, lands = 0, leaves = 34, heel = 0, ball = h * 0.08, ankle = m.ankle[3] })
                how[side] = { y = back / h, z = up / h, pitch = pitch }
                if phase % 1 < 0.6 then
                    local sign = if side == "l" then 1 else -1
                    local start = add(add(m.middle, times(how.hips, h)), turned(sub({ m.hip[1] * sign, m.hip[2], m.hip[3] }, m.middle), how.tilt))
                    short = math.max(short, kit.short(start, { m.ankle[1] * sign, m.ankle[2] + back, m.ankle[3] + up }, long * 0.985))
                end
            end
            how.hips[3] -= short / h
            return posed(m, t, how)
        end)
    end
    all.fly = function()
        local speed = if set.fly > 0 then set.fly else 2.6 * math.sqrt(9.81 * h * 0.4)
        return kit.round(if insect then 0.12 else beat, speed, count, function(t)
            return beating(t, 1, { tilt = { level, 0, 0 }, look = { 4, 0, 0 } })
        end)
    end
    -- In place, upright.
    all.hover = function()
        return kit.round(if insect then 0.12 else beat * 0.85, 0, count, function(t)
            return beating(t, 1.15, { tilt = { level * 0.25, 0, 0 }, look = { 4, 0, 0 }, l = { hang = { 0.02, 0.04, -0.2 * set.legs }, pitch = 30 }, r = { hang = { 0.02, 0.06, -0.18 * set.legs }, pitch = 36 } })
        end)
    end
    all.glide = function()
        return kit.round(1.6 * slow, 3 * math.sqrt(9.81 * h * 0.4), 8, function(t)
            local rock = cos(360 * t)
            return posed(m, t, {
                wing = { 10 + 2 * rock, 8 + 3 * rock, 14 + 4 * rock }, sweep = { -4, 0, 8 }, hips = { 0, 0, 0.02 * sin(360 * t) },
                tilt = { level + 2, 3 * sin(360 * t), 0 }, look = { 4, 0, 0 }, l = drawn, r = drawn, tail = 2 * rock,
            })
        end)
    end
    -- Off the ground: a crouch, then two beats.
    all.rise = function()
        local poses = { posed(m, 0, folded({ hips = { 0, 0.02, -0.08 }, chest = { 6, 0, 0 } })) }
        for i = 0, 10 do
            local t = i / 10
            local held = beating(t * 2, 1.2, {
                hips = { 0, 0, 0.1 + 0.35 * t }, tilt = { mix(-6, level * 0.25, t), 0, 0 }, look = { -8, 0, 0 },
                l = { hang = { 0.02, 0.1, -0.2 * set.legs }, pitch = 50 }, r = { hang = { 0.02, 0.12, -0.2 * set.legs }, pitch = 50 },
            })
            held[1] = 0.2 + 0.8 * t
            table.insert(poses, held)
        end
        return { seconds = beat * 2.4, loops = false, poses = poses }
    end
    all.dive = function()
        local held = function(t, shake)
            return posed(m, t, {
                wing = { 24 + shake, 14, 2 }, sweep = { 34, 18, 74 }, tilt = { level + 48, 0, 0 }, look = { 34, 0, 0 },
                l = { hang = { 0.02, 0.02, -0.2 * set.legs }, pitch = -10 }, r = { hang = { 0.02, 0.02, -0.2 * set.legs }, pitch = -10 },
            })
        end
        return { seconds = 0.4 * slow, speed = 4.5 * math.sqrt(9.81 * h * 0.4), poses = { held(0, 3), held(0.5, -3) } }
    end
    -- In the air: a lunge with claws and mouth first.
    all.attack = function()
        local at = function(t, wing, sweep, more)
            local how = { wing = wing, sweep = sweep }
            for name, value in more do how[name] = value end
            return posed(m, t, how)
        end
        local claws = { hang = { 0.03, -0.2, -0.16 * math.max(set.legs, 0.5) }, pitch = -40 }
        return once(0.55, {
            at(0, { 20, 20, 20 }, { 0, 0, 10 }, { tilt = { level * 0.4, 0, 0 }, l = drawn, r = drawn }),
            at(0.3, { 56, 62, 66 }, { 8, 0, 20 }, { hips = { 0, 0.12, 0.1 }, tilt = { -16, 0, 0 }, chest = { -6, 0, 0 }, neck = { -14, 0, 0 }, look = { -4, 0, 0 }, jaw = 14, l = drawn, r = drawn }),
            at(0.48, { -18, -30, -44 }, { 0, 0, 14 }, { hips = { 0, -0.24, -0.06 }, tilt = { 12, 0, 0 }, neck = { 22, 0, 0 }, look = { 8, 0, 0 }, jaw = 32, l = claws, r = claws, tail = -12 }),
            at(0.6, { -22, -34, -40 }, { 0, 0, 14 }, { hips = { 0, -0.24, -0.08 }, tilt = { 14, 0, 0 }, neck = { 24, 0, 0 }, look = { 14, 0, 0 }, jaw = 2, l = claws, r = claws, tail = -12 }),
            at(1, { 20, 20, 20 }, { 0, 0, 10 }, { tilt = { level * 0.4, 0, 0 }, l = drawn, r = drawn }),
        })
    end
    all.hurt = function()
        local at = function(t, far)
            return posed(m, t, {
                wing = { 20 + 34 * far, 20 + 6 * far, 20 - 30 * far }, sweep = { 0, 0, 10 + 20 * far }, hips = { 0, 0.16 * far, 0.04 * far }, tilt = { level * 0.4 - 30 * far, 10 * far, 8 * far },
                neck = { -14 * far, 0, 0 }, look = { -18 * far, 8 * far, 0 }, jaw = 24 * far, l = drawn, r = drawn, tail = 10 * far,
            })
        end
        return once(0.4, { at(0, 0.2), at(0.25, 1), at(0.5, 0.7), at(1, 0) })
    end
    -- Down from the air, and there it stays: onto its back, or onto its belly for one with wings of skin.
    all.die = function()
        if set.wings == "skin" then
            local low = -(m.middle[3] - m.thick * 0.9) / h
            local at = function(t, tilt, high, wing, bow, turn)
                local tucked = { hang = { 0.05, 0.12 * set.legs, -0.05 * set.legs }, pitch = 60 }
                return posed(m, t, {
                    tilt = { tilt, 0, 0 }, hips = { 0, 0, high }, wing = wing, sweep = { 4, 0, 16 }, neck = { bow, 0, turn * 0.4 }, look = { bow * 0.3, 0, turn }, jaw = 16,
                    l = tucked, r = tucked,
                })
            end
            local lies = set.upright * 0.96
            local bows = set.upright - lies + 22 + math.min((set.neck * 0.3) * 26, 34)
            return { seconds = 0.95 * slow, loops = false, grounded = true, poses = {
                at(0, -12, 0.1, { 40, 34, 20 }, -20, 0),
                at(0.3, lies + 26, 0.02, { 58, 70, 78 }, 10, 8),
                at(0.55, lies + 8, low, { 30, 44, 52 }, bows - 26, 14),
                at(0.7, lies, low, { -12, -14, -12 }, bows, 26),
                at(0.8, lies, low + 0.02, { -6, -6, -2 }, bows - 6, 26),
                at(0.92, lies, low, { -12, -13, -10 }, bows, 28),
                at(1, lies, low, { -12, -13, -10 }, bows, 28),
            } }
        end
        local flat = -(m.middle[3] - m.thick * 0.85) / h
        local at = function(t, tilt, high, wing, sweep, more)
            local how = { tilt = { tilt, 0, more or 0 }, hips = { 0, 0, high }, wing = wing, sweep = sweep, neck = { -10, 0, 0 }, look = { tilt - 14, 0, more or 0 }, jaw = 18, tail = 6,
                l = { hang = { 0.02, -0.06, -0.13 * set.legs }, pitch = 30 }, r = { hang = { 0.04, -0.1, -0.12 * set.legs }, pitch = 40 } }
            return posed(m, t, how)
        end
        local lies = -180 + set.upright
        return { seconds = 0.9 * slow, loops = false, grounded = true, poses = {
            at(0, -10, 0.1, { 40, 34, 20 }, { 0, 0, 20 }),
            at(0.3, -70, 0.02, { 52, 66, 74 }, { 10, 0, 30 }, 10),
            at(0.55, lies + 14, flat * 0.7, { 34, 50, 60 }, { 14, 0, 30 }, 16),
            at(0.68, lies, flat, { -14, -18, -14 }, { 10, 4, 30 }, 16),
            at(0.78, lies, flat + 0.03, { 0, 2, 6 }, { 10, 4, 30 }, 16),
            at(0.9, lies, flat, { -14, -16, -14 }, { 10, 4, 30 }, 16),
            at(1, lies, flat, { -14, -16, -14 }, { 10, 4, 30 }, 16),
        } }
    end
    return all
end

return function(given)
    local set = kit.settings("flyer", given, KNOWN, LIKE)
    local m = measured(set)
    local body = shaped(m)
    body.clips = clips(m)
    return body
end
