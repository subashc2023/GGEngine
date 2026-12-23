-- gg.crawler: a low body on many legs, a spider's, a beetle's, a crab's or a scorpion's, and what it
-- does.
local kit = ...
local add, sub, times, mix, smooth, turned = kit.add, kit.sub, kit.times, kit.mix, kit.smooth, kit.turned
local sin, cos = kit.sin, kit.cos

local KNOWN = {
    height = { 0.4, 0.03, 30 }, long = { 1, 0.4, 3 }, build = { 1, 0.4, 2.5 }, pairs = { 4, 2, 6 }, reach = { 1, 0.4, 2.5 }, knees = { 1, 0, 2 },
    limbs = { 1, 0.4, 3 }, head = { 1, 0.3, 3 }, abdomen = { 1, 0, 3 }, eyes = { 1, 0.3, 3 }, mouth = { "fangs", { "fangs", "jaws", "none" } },
    claws = { 0, 0, 3 }, sting = { 0, 0, 2 }, feelers = { 0, 0, 3 }, walk = { 0, 0, 100 }, run = { 0, 0, 200 },
}
local LIKE = {
    spider = { abdomen = 1.35 },
    beetle = { height = 0.35, pairs = 3, reach = 0.75, knees = 0.35, abdomen = 1.3, build = 1.45, head = 0.9, mouth = "jaws", feelers = 0.7, limbs = 0.9 },
    ant = { height = 0.3, pairs = 3, reach = 1.05, knees = 0.8, abdomen = 1.05, build = 0.7, head = 1.35, long = 1.2, mouth = "jaws", feelers = 1, limbs = 0.7 },
    crab = { height = 0.4, pairs = 4, reach = 1, knees = 0.75, abdomen = 0, build = 2, long = 0.8, head = 0.4, mouth = "none", claws = 1.3, eyes = 1.1 },
    scorpion = { height = 0.35, pairs = 4, reach = 0.85, knees = 0.5, abdomen = 0.75, long = 1.25, head = 0.7, mouth = "none", claws = 1, sting = 1 },
}

local function measured(set)
    local h = set.height
    local m = { set = set, h = h }
    m.thick = h * 0.26 * set.build
    m.long = h * 0.34 * set.long
    m.high = h * 0.5
    m.limb = h * 0.055 * set.limbs
    m.legs = {}
    local out = h * 0.95 * set.reach
    for i = 1, set.pairs do
        local share = if set.pairs == 1 then 0.5 else (i - 1) / (set.pairs - 1)
        -- The first reaches forward and the last back.
        local way = mix(-52, 50, share)
        local hip = { m.thick * 0.62 * cos(way * 0.6), m.long * mix(-0.62, 0.5, share), m.high - m.thick * 0.12 }
        local long = out * (if i == 1 or i == set.pairs then 1.12 else 1)
        local foot = { hip[1] + cos(way) * long, hip[2] + sin(way) * long, m.limb * 0.3 }
        local knee = add(kit.mix3(hip, foot, 0.42), { 0, 0, h * (0.22 + 0.34 * set.knees) })
        m.legs[i] = { hip = hip, knee = knee, foot = foot }
    end
    return m
end

local function shaped(m)
    local set, h, thick, long, limb, high = m.set, m.h, m.thick, m.long, m.limb, m.high
    local p, places = {}, {}
    p.chest = gg.ellipsoid({ 0, 0, high }, { thick, long, thick * 0.72 }):bone("body")
    local front = -long
    local bones = { body = { { 0, 0, high }, { 0, -long, high } } }
    local size = h * 0.17 * set.head
    local face = { 0, front - size * 0.45, high + size * 0.06 }
    p.head = gg.ellipsoid(face, { size * 1.08, size, size * 0.9 }):bone("head")
    bones.head = { { 0, front + size * 0.3, high }, { 0, front - size * 1.4, high }, "body" }
    local root = { 0, long * 0.8, high }
    if set.abdomen > 0 then
        local fat = h * 0.27 * set.abdomen
        local middle = add(root, { 0, fat * 0.95, fat * 0.3 })
        p.abdomen = gg.ellipsoid(middle, { fat * (0.8 + 0.2 * set.build), fat * 1.22, fat * 0.92 }):bone("abdomen")
        bones.abdomen = { root, add(root, { 0, fat * 2, fat * 0.4 }), "body" }
        places.abdomen = { at = middle, wide = fat, bone = "abdomen" }
        places.back = { at = add(middle, { 0, 0, fat * 0.92 }), wide = fat, bone = "abdomen" }
        root = add(root, { 0, fat * 1.7, fat * 0.45 })
    end
    places.shell = { at = { 0, 0, high + thick * 0.72 }, wide = thick, bone = "body" }
    places.head = { at = face, wide = size, bone = "head" }
    places.crown = { at = add(face, { 0, 0, size * 0.9 }), wide = size, bone = "head" }
    places.mouth = { at = add(face, { 0, -size * 0.9, -size * 0.25 }), wide = size * 0.5, bone = "head" }

    -- Two large eyes in front, and for a spider's jaws small ones above.
    local eye = h * 0.052 * set.eyes
    local on = if set.head < 0.55 then p.chest else p.head
    local from = add(face, { size * 0.55 + eye, -size * 3, size * 1.6 })
    local at = on:touch(from, sub(add(face, { size * 0.2 + eye * 0.6, 0, size * 0.1 }), from))
    if set.head < 0.55 then
        -- On stalks.
        local top = add(at, { 0, -eye * 0.6, eye * 2.6 })
        p.stalks = gg.capsule(at, top, eye * 0.42):bone("head"):mirrored()
        at = add(top, { 0, 0, eye * 0.4 })
    end
    p.eyes = gg.sphere(at, eye):bone("head"):mirrored()
    p.pupils = gg.ellipsoid(add(at, { eye * 0.12, -eye * 0.62, eye * 0.18 }), { eye * 0.52, eye * 0.45, eye * 0.56 }):bone("head"):mirrored()
    if set.mouth == "fangs" then
        local small = eye * 0.52
        local over = add(face, { size * 0.3 + small, -size * 2, size * 2.4 })
        local up = p.head:touch(over, sub(add(face, { size * 0.2, size * 0.1, 0 }), over))
        p.small_eyes = (gg.sphere(up, small) + gg.sphere(add(up, { small * 1.9, small * 1.2, -small * 0.3 }), small * 0.85)):bone("head"):mirrored()
        local jaw = add(face, { size * 0.34, -size * 0.72, -size * 0.35 })
        p.fangs = gg.tube({ { jaw[1], jaw[2], jaw[3], size * 0.27 }, { jaw[1] * 1.05, jaw[2] - size * 0.3, jaw[3] - size * 0.4, size * 0.2 }, { jaw[1] * 0.7, jaw[2] - size * 0.22, jaw[3] - size * 0.95, size * 0.02 } })
            :bone("fang.l"):mirrored()
        bones["fang.l"] = { jaw, add(jaw, { 0, -size * 0.2, -size * 0.9 }), "head" }
    elseif set.mouth == "jaws" then
        local jaw = add(face, { size * 0.5, -size * 0.66, -size * 0.28 })
        p.fangs = gg.tube({ { jaw[1], jaw[2], jaw[3], size * 0.17 }, { jaw[1] + size * 0.22, jaw[2] - size * 0.42, jaw[3], size * 0.14 }, { jaw[1] - size * 0.28, jaw[2] - size * 0.85, jaw[3], size * 0.03 } })
            :bone("fang.l"):mirrored()
        bones["fang.l"] = { jaw, add(jaw, { 0, -size * 0.8, 0 }), "head" }
    end
    if set.feelers > 0 then
        local base = add(face, { size * 0.4, -size * 0.6, size * 0.6 })
        local far = h * 0.42 * set.feelers
        p.feelers = gg.tube({
            { base[1], base[2], base[3], limb * 0.42 }, { base[1] + far * 0.3, base[2] - far * 0.3, base[3] + far * 0.6, limb * 0.36 },
            { base[1] + far * 0.6, base[2] - far, base[3] + far * 0.5, limb * 0.3 },
        }):bone("feeler.l"):mirrored()
        bones["feeler.l"] = { base, add(base, { far * 0.6, -far, far * 0.5 }), "head", loose = 0.3 }
    end

    -- Legs, numbered from the front.
    local legs
    for i, leg in m.legs do
        local upper, lower = `leg{i}.l`, `shin{i}.l`
        bones[upper], bones[lower] = { leg.hip, leg.knee, "body" }, { leg.knee, leg.foot, upper }
        local one = gg.capsule(leg.hip, leg.knee, limb * 1.15, limb * 0.92):bone(upper):blend(gg.capsule(leg.knee, leg.foot, limb * 0.92, limb * 0.32):bone(lower), limb * 0.4)
        legs = if legs then legs + one else one
        places[`knee{i}.l`] = { at = leg.knee, wide = limb, bone = lower }
        places[`knee{i}.r`] = { at = { -leg.knee[1], leg.knee[2], leg.knee[3] }, wide = limb, bone = `shin{i}.r` }
    end
    p.legs = legs:mirrored()

    if set.claws > 0 then
        local big = h * 0.2 * set.claws
        local shoulder = { thick * 0.66, -long * 0.66, high }
        local elbow = add(shoulder, { h * 0.2 + big * 0.35, -h * 0.14, h * 0.05 })
        local wrist = add(elbow, { -big * 0.1, -h * 0.17 - big * 0.2, h * 0.04 })
        local tip = add(wrist, { -big * 0.42, -big * 1.75, 0 })
        m.claw = { shoulder, elbow, wrist, tip }
        p.arms = gg.capsule(shoulder, elbow, limb * 1.25, limb * 1.1):bone("arm.l"):blend(gg.capsule(elbow, wrist, limb * 1.15, limb * 1.2):bone("fore.l"), limb * 0.4):mirrored()
        local palm = add(wrist, { -big * 0.05, -big * 0.55, 0 })
        local finger = function(side, thin)
            return gg.tube({
                { palm[1] + side * big * 0.24, palm[2] - big * 0.3, palm[3], big * 0.24 * thin }, { palm[1] + side * big * 0.42, palm[2] - big * 0.85, palm[3], big * 0.2 * thin },
                { palm[1] + side * big * 0.06 - big * 0.12, palm[2] - big * 1.35, palm[3], big * 0.03 },
            })
        end
        p.claws = (gg.ellipsoid(palm, { big * 0.5, big * 0.58, big * 0.36 }):blend(finger(1, 1.1), big * 0.12)):bone("claw.l"):mirrored()
        p.thumbs = finger(-1, 0.85):bone("thumb.l"):mirrored()
        bones["arm.l"] = { shoulder, elbow, "body" }
        bones["fore.l"] = { elbow, wrist, "arm.l" }
        bones["claw.l"] = { wrist, tip, "fore.l" }
        bones["thumb.l"] = { add(palm, { -big * 0.24, -big * 0.25, 0 }), add(palm, { -big * 0.2, -big * 1.3, 0 }), "claw.l" }
        places["claw.l"] = { at = palm, wide = big * 0.5, bone = "claw.l" }
        places["claw.r"] = { at = { -palm[1], palm[2], palm[3] }, wide = big * 0.5, bone = "claw.r" }
    end
    if set.sting > 0 then
        -- A tail that arches over the back.
        local at, way, points = add(root, { 0, 0, -h * 0.05 }), 12, {}
        local step = h * 0.27 * set.sting
        points[1] = { at[1], at[2], at[3], limb * 1.9 }
        for i = 1, 5 do
            local to = add(at, { 0, cos(way) * step, sin(way) * step })
            bones["tail" .. i] = { at, to, if i == 1 then (if set.abdomen > 0 then "abdomen" else "body") else `tail{i - 1}` }
            at, way = to, way + 36
            points[i + 1] = { at[1], at[2], at[3], limb * (1.9 - i * 0.16) }
        end
        local names = { "tail1", "tail2", "tail3", "tail4", "tail5" }
        local beads = gg.sphere({ points[1][1], points[1][2], points[1][3] }, points[1][4] * 1.1)
        for i = 2, 6 do beads = beads:blend(gg.sphere({ points[i][1], points[i][2], points[i][3] }, points[i][4] * 1.12), limb * 0.3) end
        p.tail = gg.tube(points):blend(beads, limb * 0.3):bone(names, step * 0.2)
        local tip = add(at, { 0, cos(way) * step * 0.75, sin(way) * step * 0.75 - step * 0.2 })
        p.sting = gg.tube({ { at[1], at[2], at[3], limb * 1.35 }, { 0, mix(at[2], tip[2], 0.4), mix(at[3], tip[3], 0.3) + step * 0.12, limb * 0.8 }, { tip[1], tip[2], tip[3], limb * 0.06 } }):bone("tail5")
        places.sting = { at = tip, wide = limb, bone = "tail5" }
    end

    local whole = { "chest", "head", "legs" }
    for _, name in { "abdomen", "arms", "claws", "thumbs", "tail", "stalks" } do
        if p[name] then table.insert(whole, name) end
    end
    local down = { points = { { 0, -long * 0.7, high }, { 0, long * 0.7, high } }, out = { 0, 0, 1 }, bones = { "body" } }
    if set.abdomen > 0 then
        table.insert(down.points, bones.abdomen[2])
        table.insert(down.bones, "abdomen")
    end
    return kit.body({ parts = p, places = places, bones = kit.sides(bones), whole = whole, groups = {}, measures = m, melt = limb, ridge = down,
        melts = { head = h * 0.02, abdomen = h * 0.02, legs = limb * 0.5, arms = limb * 0.5, claws = limb * 0.3, thumbs = 0, tail = limb * 0.6 } })
end

-- A pose at time `t` of all of the body, from `how`. Lengths are shares of its height.
--
-- - `body`: moved to its left, back and up. `tilt`: turned. `head`, `abdomen`: how far each dips.
-- - `foot`: given a leg's number and side, 1 or -1, its foot's place from rest, or nil. Or `curl`, how
--   far each is drawn in to the body, as it's turned.
-- - `fangs`: apart. `arms`: both, or `left` and `right`: how far each reaches out ahead and up, and
--   how far its claw is open. `tail`: each of its bones turned over forward.
local function posed(m, t, how)
    local h, set = m.h, m.set
    local tilt = how.tilt or { 0, 0, 0 }
    local moved = times(how.body or { 0, 0, 0 }, h)
    local pose = { t, body = { move = moved, turn = tilt }, head = { turn = { how.head or 0, 0, how.turn or 0 } } }
    if set.abdomen > 0 then pose.abdomen = { turn = { how.abdomen or 0, 0, how.sway or 0 } } end
    local middle = { 0, 0, m.high }
    for side, sign in { l = 1, r = -1 } do
        for i, leg in m.legs do
            local rest = { leg.foot[1] * sign, leg.foot[2], leg.foot[3] }
            local to
            if how.curl then
                local hip = { leg.hip[1] * sign, leg.hip[2], leg.hip[3] }
                local out = add(hip, add(times(sub(rest, hip), 1 - how.curl * 0.62), { 0, 0, -h * 0.12 * how.curl }))
                to = add(add(middle, moved), turned(sub(out, middle), tilt))
            else
                to = add(rest, times(how.foot and how.foot(i, sign) or { 0, 0, 0 }, h))
            end
            pose[`shin{i}.{side}`] = { to = to, bend = { 0.25 * sign, 0, 1 } }
        end
        if set.mouth ~= "none" then
            local open = how.fangs or 0
            pose["fang." .. side] = { turn = if set.mouth == "jaws" then { 0, 0, open * sign } else { -open, 0, open * 0.3 * sign } }
        end
        if set.claws > 0 then
            local arm = (if sign > 0 then how.left else how.right) or how.arms or { 0, 0, 14 }
            pose["arm." .. side] = { turn = { 0, -arm[2] * sign, -arm[1] * 0.5 * sign } }
            pose["fore." .. side] = { turn = { -arm[2] * 0.5, 0, -arm[1] * 0.35 * sign } }
            pose["claw." .. side] = { turn = { -arm[2] * 0.3, 0, arm[1] * 0.75 * sign } }
            pose["thumb." .. side] = { turn = { 0, 0, -arm[3] * sign } }
        end
    end
    if set.sting > 0 then
        for i = 1, 5 do pose["tail" .. i] = { turn = { (how.tail and how.tail[i]) or 0, 0, (how.sway or 0) * 0.5 } } end
    end
    return pose
end

-- What goes first and what follows, in seconds: a sting comes over after the claws have hold.
local TRAILS = { body = -0.02, abdomen = 0.03, fang = 0.01, fore = 0.01, claw = 0.02, thumb = 0.025, tail = 0.045 }

local function clips(m)
    local set, h = m.set, m.h
    local pace = math.sqrt(9.81 * m.high)
    local slow = math.clamp(math.sqrt(h / 0.4), 0.8, 2)
    local at = function(t, how) return posed(m, t, how) end
    -- What's done once. Its poses' times are seconds, of a body 0.4 m tall.
    local once = function(seconds, poses, grounded)
        return { seconds = seconds * slow, loops = false, poses = kit.trailing(seconds, poses, false, TRAILS), grounded = grounded }
    end
    -- Legs step in two sets, neighbors and those across from each other by turns.
    local going = function(speed, stride, planted, lifted, bob)
        local seconds = stride / speed
        return kit.round(seconds, speed, math.clamp(math.round(seconds * 30), 8, 20), function(t)
            local wave = function(turns, late) return cos(360 * (turns * t - (late or 0))) end
            return at(t, {
                body = { 0.012 * wave(1), 0, bob * wave(2, 0.2) - bob }, tilt = { 1.2 * wave(2), 2 * wave(1, 0.1), 2.5 * wave(1, 0.25) }, head = 2 * wave(2, 0.3),
                abdomen = 3 * wave(2, 0.4), sway = 4 * wave(1, 0.4), fangs = 5 + 4 * wave(2), arms = { 6 * wave(1), 4 + 3 * wave(2), 14 },
                tail = { 2 * wave(2), 2 * wave(2, 0.1), 3 * wave(2, 0.2), 3 * wave(2, 0.3), 3 * wave(2, 0.4) },
                foot = function(i, sign)
                    local late = if (i % 2 == 0) == (sign > 0) then 0.5 else 0
                    local back, up = kit.step(t - late - i * 0.03, { stride = stride, planted = planted, lifted = lifted * h, heel = 0, ball = 0, ankle = 0 })
                    return { 0, back / h, up / h }
                end,
            })
        end)
    end
    local all = {}
    all.idle = function()
        return { seconds = 1.9 * slow, poses = {
            at(0, { fangs = 4, arms = { 0, 0, 12 } }),
            at(0.3, { body = { 0, 0, -0.03 }, abdomen = -3, fangs = 12, head = 3, arms = { 5, 5, 26 }, tail = { 2, 2, 2, 2, 2 } }),
            at(0.5, { body = { 0, 0, -0.035 }, abdomen = -4, fangs = 3, head = 2, turn = 6, arms = { 6, 6, 8 }, tail = { 2, 3, 3, 3, 4 } }),
            at(0.75, { body = { 0, 0, -0.015 }, abdomen = -1, fangs = 10, turn = -5, arms = { 2, 3, 20 }, tail = { 1, 1, 0, -2, -2 } }),
        } }
    end
    all.walk = function()
        local speed, stride = kit.pace(set.walk, 0.5 * pace, 0.62 * h, 0.45)
        return going(speed, stride, 0.6, 0.16, 0.012)
    end
    all.run = function()
        local speed, stride = kit.pace(set.run, 1.5 * pace, 0.95 * h, 0.3)
        return going(speed, stride, 0.5, 0.24, 0.02)
    end
    -- Up on its hind legs, where it waits, then down on what's ahead and its jaws shut.
    all.attack = function()
        local reared = function(far)
            return function(i, sign)
                return if i == 1 then { 0.05 + 0.05 * far, -0.14 - 0.05 * far * sign, 0.6 + 0.08 * far } elseif i == 2 and set.pairs > 3 then { 0.04, -0.1, 0.28 + 0.05 * far } else nil
            end
        end
        local down = function(lift)
            return function(i, sign) return if i == 1 then { -0.12, -0.26, lift } elseif i == 2 then { 0, -0.14, lift } elseif i == 3 and set.pairs > 3 then { 0, -0.05, lift * 0.5 } else nil end
        end
        local coil = function(t, far)
            return at(t, {
                body = { 0, 0.15 + 0.03 * far, 0.03 + 0.02 * far }, tilt = { -24 - 6 * far, 0, 0 }, head = -8, abdomen = 14 + 4 * far, fangs = 26 + 12 * far, foot = reared(far), arms = { -20 - 6 * far, 32 + 8 * far, 34 + 10 * far },
                tail = { -8 - 3 * far, -8 - 3 * far, -6 - 3 * far, 0, 0 },
            })
        end
        local bit = function(t, low, back)
            return at(t, {
                body = { 0, -0.3 + back, -0.07 - low }, tilt = { 11 + 30 * low, 0, 0 }, head = 14 + 40 * low, abdomen = -6 - 60 * low, fangs = -4, foot = down(0), arms = { 38 - 60 * back, -6 - 20 * low, 0 }, tail = { 18, 28 + 40 * low, 28 + 40 * low, 16, 10 },
            })
        end
        return once(0.86, {
            at(0, { fangs = 6 }), coil(0.13, 0), coil(0.27, 1),
            at(0.33, { body = { 0, -0.14, 0 }, tilt = { -4, 0, 0 }, head = 4, fangs = 40, foot = down(0.12), arms = { 24, 6, 44 }, tail = { 2, 8, 8, 6, 2 } }),
            bit(0.38, 0, 0), bit(0.46, 0.07, 0.01), bit(0.58, 0.06, 0.05),
            at(0.71, { body = { 0, -0.1, -0.02 }, tilt = { 1, 0, 0 }, fangs = 12, foot = down(0.1), arms = { 8, 4, 16 }, tail = { 4, 6, 6, 4, 2 } }),
            at(0.86, { fangs = 6 }),
        })
    end
    all.jump = function()
        local reach = function(back, up) return function(i, sign) return { 0.02, back * (i / set.pairs), up } end end
        return once(0.44, {
            at(0, { body = { 0, 0.04, -0.18 }, tilt = { -4, 0, 0 } }),
            at(0.07, { body = { 0, 0.05, -0.23 }, tilt = { -7, 0, 0 }, abdomen = 5 }),
            at(0.18, { body = { 0, -0.07, 0.2 }, tilt = { -20, 0, 0 }, foot = reach(0.12, 0.02), fangs = 20, abdomen = -6 }),
            at(0.44, { body = { 0, 0, 0.1 }, tilt = { -6, 0, 0 }, foot = reach(0.3, 0.2), fangs = 26, arms = { -14, 24, 34 } }),
        })
    end
    -- Knocked back at once and flat, and up past where it stood before it settles.
    all.hurt = function()
        local struck = function(t, far)
            return at(t, {
                body = { 0.03 * far, 0.2 * far, -0.13 * far }, tilt = { -13 * far, 9 * far, 12 * far }, head = -14 * far, turn = 10 * far, abdomen = 14 * far, fangs = 30 * far, sway = 12 * far, arms = { -22 * far, 28 * far, 14 + 26 * far },
                foot = function(i, sign) return if i == 1 then { 0.06 * far, 0.06 * far, 0.24 * far } else nil end, tail = { 8 * far, 8 * far, 6 * far, 0, 0 },
            })
        end
        return once(0.5, {
            struck(0, 0.35), struck(0.07, 1), struck(0.17, 0.85),
            at(0.33, { body = { 0, -0.02, 0.03 }, tilt = { 3, 0, -3 }, head = 4, turn = -4, abdomen = -4, fangs = 10 }), at(0.5, {}),
        })
    end
    -- Over onto its back, its legs drawn in, and there it stays.
    all.die = function()
        local low = -(m.high - m.thick * 0.66) / h
        local over = function(t, turn, high, curl) return at(t, { body = { 0, 0.05, high }, tilt = { 0, turn, 0 }, curl = curl, fangs = 16, abdomen = 6, arms = { 10, 10 * curl, 8 }, tail = { -20, -34, -34, -30, -24 } }) end
        return once(1.2, {
            at(0, { body = { 0, 0.05, 0 }, tilt = { -8, 0, 0 } }), at(0.08, { body = { 0, 0.12, 0.1 }, tilt = { -20, 6, 0 }, fangs = 30, head = -12, abdomen = 10, arms = { -20, 30, 40 } }),
            over(0.2, 40, 0.24, 0.05), over(0.36, 135, 0.2, 0.1), over(0.48, 184, low, 0.12), over(0.57, 174, low + 0.05, 0.3), over(0.67, 180, low, 0.42),
            -- Its legs draw in slowly, let go once, and shut.
            over(0.85, 180, low, 0.86), over(0.93, 180, low, 0.72), over(1.05, 180, low, 1), over(1.2, 180, low, 0.97),
        }, true)
    end
    return all
end

return function(given)
    local set = kit.settings("crawler", given, KNOWN, LIKE)
    set.pairs = math.round(set.pairs)
    local m = measured(set)
    local body = shaped(m)
    body.clips = clips(m)
    return body
end
