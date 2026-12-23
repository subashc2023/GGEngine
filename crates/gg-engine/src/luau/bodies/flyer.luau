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
    ears = { "none", { "none", "pointed", "horns" } }, tail = { 1, 0, 5 }, fan = { "feather", { "feather", "thin", "spade", "none" } }, legs = { 1, 0, 2.5 },
    -- On a bird's legs, or an animal's, deep in its chest.
    stands = { "bird", { "bird", "beast" } },
    flap = { 1, 0.3, 3 }, fly = { 0, 0, 200 },
}
local LIKE = {
    bird = {},
    eagle = { height = 0.8, span = 1.35, build = 0.95, head = 0.85, beak = 1.1, upright = 48, chord = 1.15, flap = 0.7 },
    duck = { height = 0.45, long = 1.25, upright = 12, neck = 2.33, head = 0.9, beak = 1.3, span = 0.85, tail = 0.5, legs = 0.7 },
    bat = { height = 0.35, wings = "skin", mouth = "muzzle", ears = "pointed", head = 1.35, eyes = 1.2, neck = 0.17, tail = 0.2, fan = "thin", span = 1.3, chord = 1.2, upright = 60, legs = 0.6 },
    bee = { height = 0.3, wings = "insect", mouth = "none", ears = "none", head = 1.15, eyes = 1.7, neck = 0.07, build = 1.35, tail = 0, fan = "none", span = 0.62, upright = 8, legs = 0.5, flap = 3 },
    dragon = { height = 2.4, wings = "skin", mouth = "muzzle", ears = "horns", head = 1.2, eyes = 0.75, neck = 2.7, tail = 2.7, fan = "spade", stands = "beast", span = 1.6, chord = 1.25, long = 1.2, upright = 24, build = 1.05, legs = 1.3, flap = 0.8 },
}

local function measured(set)
    local h = set.height
    local m = { set = set, h = h }
    m.beast = set.stands == "beast"
    -- The trunk is an egg, its middle over the feet.
    m.thick = h * 0.2 * set.build
    m.long = h * 0.32 * set.long
    m.leg = h * 0.24 * set.legs
    m.along = { 0, -cos(set.upright), sin(set.upright) }
    m.middle = { 0, 0, m.leg + mix(m.thick, m.long, sin(set.upright)) * 0.92 }
    m.head = h * 0.155 * set.head
    m.neck = h * (set.neck * 0.3) * 0.62
    m.base = add(m.middle, times(m.along, m.long * 0.72))
    local up = math.clamp(set.upright + (if m.beast then 30 else 22), 25, 78)
    m.up = up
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
    if set.wings == "skin" then
        -- Skin shuts like an umbrella: the elbow low, the wrist high over the shoulder, and the fingers back
        -- along the flank with the skin hung from them. Each is the way its bone goes, then the way its skin does.
        local way = function(out, along, over)
            return { out, cos(set.upright) * along + sin(set.upright) * over, -sin(set.upright) * along + cos(set.upright) * over }
        end
        local shut = {
            { way(0.16, 0.94, -0.28), way(0, 0.28, 0.94), 0.16 / 0.82 }, { way(0.1, -0.6, 0.8), way(0, 0.8, 0.6), -0.34 / 0.95 },
            { way(-0.08, 0.99, 0.1), way(0.1, 0.1, -0.99), 0.36 / 1.25 },
        }
        for i, held in shut do
            -- Spread, a bone isn't square to the body.
            lies[i] = kit.frame(sub(held[1], times(held[2], held[3])), add(held[2], times(held[1], held[3])))
        end
    end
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
    if m.beast then
        p.chest = lean(gg.ellipsoid({ 0, m.middle[2] - long * 0.24, m.middle[3] - thick * 0.12 }, { thick, long * 0.66, thick * 1.24 }), m.middle):bone("chest")
        p.hips = lean(gg.ellipsoid({ 0, m.middle[2] + long * 0.44, m.middle[3] + thick * 0.1 }, { thick * 0.74, long * 0.6, thick * 0.72 }), m.middle):bone("hips")
    else
        p.chest = lean(gg.ellipsoid({ 0, m.middle[2] - long * 0.22, m.middle[3] }, { thick, long * 0.74, thick * 1.02 }), m.middle):bone("chest")
        p.hips = lean(gg.ellipsoid({ 0, m.middle[2] + long * 0.4, m.middle[3] }, { thick * 0.78, long * 0.66, thick * 0.76 }), m.middle):bone("hips")
    end
    -- A long neck is held in an S: out from the chest, up, and over at the head.
    local bow = (m.neck + head * 0.9) * 0.18 * math.clamp((set.neck - 1.2) / 1.4, 0, 1)
    local along = function(share, over)
        return { 0, mix(m.base[2], m.poll[2], share) + sin(m.up) * bow * over, mix(m.base[3], m.poll[3], share) + cos(m.up) * bow * over }
    end
    local round = function(at, wide) return { at[1], at[2], at[3], wide } end
    local slim = head * (if m.beast then 0.48 else 0.7)
    m.collar = if bow > 0 then round(along(0.42, -0.5), mix(thick * 0.56, slim, 0.75)) else round(kit.mix3(m.base, m.poll, 0.4), mix(thick * 0.6, head * 0.72, 0.6))
    p.neck = gg.tube(if bow > 0 then {
        { 0, mix(m.middle[2], m.base[2], 0.5), mix(m.middle[3], m.base[3], 0.5), thick * 0.84 },
        round(along(0.14, -0.55), mix(thick * 0.66, slim, 0.3)), m.collar,
        round(along(0.76, 0.9), slim * 1.02), round(m.poll, slim),
    } else {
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
    elseif set.mouth == "muzzle" and set.ears == "horns" then
        -- A wedge, flat on top and long in the jaw, its brows low over its eyes.
        local at = function(x, back, up, wide) return { x * head, y + back * head, z + up * head, wide and wide * head } end
        tip = at(0, -2.2, -0.1)
        p.head = gg.ellipsoid(at(0, -0.02, 0.1), { head * 0.74, head * 0.92, head * 0.62 })
            :blend(gg.tube({ at(0, -0.5, 0.06, 0.52), at(0, -1.25, 0, 0.36), at(0, -1.95, -0.04, 0.27) }):scaled({ 1.12, 1, 0.86 }, at(0, -0.6, 0)), head * 0.3)
            :blend(gg.tube({ at(0.26, -1.05, 0.3, 0.09), at(0.5, -0.5, 0.52, 0.17), at(0.56, 0.2, 0.52, 0.1) }):mirrored(), head * 0.12)
            :blend(gg.sphere(at(0.17, -1.98, 0.14), head * 0.13):mirrored(), head * 0.1)
        p.jaw = gg.tube({ at(0, 0.02, -0.36, 0.36), at(0, -0.9, -0.42, 0.27), at(0, -1.82, -0.36, 0.17) }):scaled({ 1.15, 1, 0.8 }, at(0, -0.6, -0.4)):bone("jaw")
        p.nose = gg.ellipsoid(at(0.19, -2.06, 0.17), { head * 0.05, head * 0.07, head * 0.05 }):bone("head"):mirrored()
    elseif set.mouth == "muzzle" then
        local out = head * 0.35
        tip = { 0, y - head * 0.9 - out, z - head * 0.12 }
        p.head = p.head:blend(gg.tube({ { 0, y - head * 0.6, z - head * 0.05, head * 0.6 }, { 0, tip[2] + head * 0.3, z - head * 0.1, head * 0.4 } }), head * 0.35)
        p.jaw = gg.tube({ { 0, y - head * 0.3, z - head * 0.5, head * 0.4 }, { 0, tip[2] + head * 0.38, z - head * 0.48, head * 0.24 } }):bone("jaw")
        p.nose = gg.ellipsoid({ 0, tip[2] - head * 0.06, z + head * 0.02 }, { head * 0.17, head * 0.1, head * 0.12 }):bone("head")
    end
    p.head = p.head:bone("head")
    local eye = head * 0.2 * set.eyes
    local from = { head * 2.4, y - head * 2.2, z + head * 0.45 }
    local eye_at = p.head:touch(from, sub({ 0, y - head * 0.2, z + head * 0.28 }, from))
    if set.ears == "horns" then
        -- Out to the sides, half under its brows, each with a slit.
        from = { head * 2.4, y - head * 1.5, z + head * 0.34 }
        eye_at = p.head:touch(from, sub({ 0, y - head * 0.52, z + head * 0.22 }, from))
        p.eyes = gg.ellipsoid({ 0, 0, 0 }, { eye * 0.6, eye * 1.15, eye * 0.85 }):turned("x", 16):turned("z", -14):moved(eye_at):bone("head"):mirrored()
        p.pupils = gg.ellipsoid({ eye * 0.42, -eye * 0.3, 0 }, { eye * 0.3, eye * 0.26, eye * 0.72 }):turned("z", -14):moved(eye_at):bone("head"):mirrored()
    else
        p.eyes = gg.ellipsoid({ 0, 0, 0 }, { eye * 0.62, eye * 0.8, eye }):turned("z", -42):moved(eye_at):bone("head"):mirrored()
        p.pupils = gg.ellipsoid({ eye * 0.36, -eye * 0.22, 0 }, { eye * 0.4, eye * 0.46, eye * 0.66 }):turned("z", -34):moved(eye_at):bone("head"):mirrored()
    end
    if set.ears == "pointed" then
        local at = { head * 0.42, y + head * 0.05, z + head * 0.72 }
        p.ears = gg.slab({ 0, 0, 0 }, { { -head * 0.36, 0 }, { -head * 0.26, head * 0.6 }, { 0, head * 1.15 }, { head * 0.26, head * 0.6 }, { head * 0.36, 0 } }, head * 0.16, { bevel = head * 0.05, rounded = head * 0.04 })
            :cut(gg.ellipsoid({ 0, -head * 0.1, head * 0.42 }, { head * 0.17, head * 0.09, head * 0.4 }), head * 0.03):turned("y", 20):moved(at):bone("head"):mirrored()
    elseif set.ears == "horns" then
        -- Two long horns swept back, a spike behind each cheek, and its teeth, all of one stuff.
        local at = function(x, back, up, wide) return { x * head, y + back * head, z + up * head, wide * head } end
        local tooth = function(x, back, up, long, wide)
            return gg.cylinder({ x * head, y + back * head, z + up * head }, { x * head * 1.04, y + (back + 0.04) * head, z + (up + long) * head }, wide * head, head * 0.008)
        end
        p.ears = gg.join({
            gg.tube({ at(0.4, 0.3, 0.46, 0.22), at(0.58, 1, 0.84, 0.17), at(0.66, 1.75, 0.92, 0.1), at(0.62, 2.35, 1.2, 0.015) }),
            gg.tube({ at(0.58, 0.32, -0.12, 0.14), at(0.8, 0.75, -0.14, 0.1), at(0.88, 1.2, -0.02, 0.01) }),
            tooth(0.2, -1.92, -0.14, -0.34, 0.07), tooth(0.27, -1.5, -0.18, -0.22, 0.055), tooth(0.31, -1.15, -0.18, -0.2, 0.05),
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
            local function hung(ends, from, tight)
                local points = {}
                for i = 1, #ends - 1 do
                    local a, b = ends[i], ends[i + 1]
                    for step = 0, 3 do
                        local t = step / 4
                        local pull = tight * 4 * t * (1 - t)
                        local x, y = mix(a[1], b[1], t), mix(a[2], b[2], t)
                        table.insert(points, { mix(x, from[1], pull), mix(y, from[2], pull) })
                    end
                end
                table.insert(points, ends[#ends])
                return points
            end
            local function web(front, ends, from, tight)
                local points = table.clone(front)
                for _, point in hung(ends, from, tight) do table.insert(points, point) end
                return points
            end
            local second, third = at(wrist, 0.86, 0.86), at(wrist, 0.18, 1.16)
            one = panel(web({ at(shoulder, -0.12, 0), at(elbow, 0.05, -0.08) }, { at(elbow, 0.1, 1.04), at(shoulder, -0.14, 0.86) }, at(shoulder, 0.4, 0), 0.2), deep)
            two = panel(web({ at(elbow, -0.05, -0.08), at(wrist, 0.05, -0.06) }, { third, at(elbow, 0.02, 1.06) }, wrist, 0.22), deep, deep * 0.5)
            three = panel(web({ at(wrist, -0.05, -0.06) }, { at(hand, 0, 0), second, third }, wrist, 0.24), deep, deep)
            local bone = function(a, b, r1, r2) return gg.capsule(a, b, r1, r2) end
            local finger = h * 0.017
            p.fingers = bone(shoulder, elbow, finger * 1.7, finger * 1.3):bone("wing1.l")
                + bone(elbow, wrist, finger * 1.3, finger * 1.1):bone("wing2.l")
                -- Three fingers, and a thumb with a hooked claw.
                + (bone(wrist, hand, finger, finger * 0.5) + bone(wrist, { second[1], second[2], z_at }, finger * 0.9, finger * 0.4)
                    + bone(wrist, { third[1], third[2], z_at }, finger * 0.9, finger * 0.4)
                    + gg.tube({ { wrist[1], wrist[2], z_at, finger * 1.3 }, { wrist[1] + arm * 0.05, wrist[2] - chord * 0.18, z_at + finger, finger * 1.2 },
                        { wrist[1] - arm * 0.04, wrist[2] - chord * 0.34, z_at - finger * 0.4, finger * 0.2 } })):bone("wing3.l")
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
            -- A beast's goes down from its rump and up again at the end.
            if m.beast then along = { 0, cos(34 - 17 * i), -sin(34 - 17 * i) } end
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
            local fat = thick * (if m.beast then 0.6 else 0.16)
            p.tail = gg.tube({
                { 0, m.root[2] - long * 0.2, m.root[3] + long * 0.1, fat }, { 0, ends[2][2], ends[2][3], fat * 0.72 }, { 0, ends[3][2], ends[3][3], fat * 0.42 },
                { 0, ends[4][2], ends[4][3], fat * 0.12 },
            })
            if set.fan == "spade" then
                -- A spade at its end.
                local wide = thick * 0.42
                p.tail = p.tail:blend(gg.slab({ 0, 0, 0 }, { { 0, -wide * 0.9 }, { wide, wide * 0.1 }, { wide * 0.45, wide * 0.35 }, { 0, wide * 1.9 }, { -wide * 0.45, wide * 0.35 }, { -wide, wide * 0.1 } }, thick * 0.12,
                    { axis = "z", bevel = thick * 0.05 }):turned("x", 17):moved(ends[4]), thick * 0.05)
            end
            p.tail = p.tail:bone({ "tail1", "tail2", "tail3" }, length * 0.14)
        end
        places.tail = { at = ends[4], wide = thick * 0.3, bone = "tail3" }
    end

    if set.legs > 0 then
        local limb = h * 0.024 * (0.5 + 0.5 * set.build) * (if m.beast then 1.9 else 1)
        local hip = { thick * 0.44, m.middle[2] + long * 0.06, m.middle[3] - thick * 0.42 }
        local ankle = { thick * 0.46, m.middle[2] + h * 0.02, h * 0.035 + limb * 0.5 }
        m.ball = h * 0.08
        if m.beast then
            -- It stands on its toes, its hock behind them.
            hip = { thick * 0.52, m.middle[2] + long * 0.16, m.middle[3] - thick * 0.2 }
            m.ball = h * 0.13
            ankle = { thick * 0.62, m.middle[2] + h * 0.1, h * 0.15 * math.clamp(set.legs, 0.4, 1.3) }
        end
        local knee = add(kit.mix3(hip, ankle, 0.46), { 0, -h * (if m.beast then 0.14 else 0.05), 0 })
        m.hip, m.knee, m.ankle = hip, knee, ankle
        bones["thigh.l"], bones["shin.l"] = { hip, knee, "hips" }, { knee, ankle, "thigh.l" }
        bones["foot.l"] = { ankle, if m.beast then { ankle[1], ankle[2] - m.ball, 0 } else add(ankle, { 0, -h * 0.08, -h * 0.02 }), "shin.l" }
        p.thigh = gg.capsule(hip, knee, math.max(thick * (if m.beast then 0.52 else 0.3), limb * 1.6), limb * 1.3):bone("thigh.l"):mirrored()
        p.shin = gg.capsule(knee, ankle, limb * 1.15, limb * 0.9):bone("shin.l"):mirrored()
        local toe = function(turn, size)
            return gg.capsule(ankle, add({ ankle[1], ankle[2], limb * 0.7 }, { sin(turn) * size, -cos(turn) * size, 0 }), limb * 0.95, limb * 0.6)
        end
        local size = h * 0.085 + limb
        if m.beast then
            -- Three toes and a spur, each with a claw.
            local ball = { ankle[1], ankle[2] - m.ball, limb * 0.75 }
            local claw = function(turn, size, from)
                local way = { sin(turn), -cos(turn), 0 }
                local tip = add(from, times(way, size))
                return gg.capsule(from, tip, limb * 0.8, limb * 0.62):blend(
                    gg.tube({ { tip[1], tip[2], limb * 0.8, limb * 0.5 }, { tip[1] + way[1] * limb, tip[2] + way[2] * limb, limb * 0.72, limb * 0.34 }, { tip[1] + way[1] * limb * 2, tip[2] + way[2] * limb * 2, limb * 0.12, limb * 0.06 } }), limb * 0.15)
            end
            size = h * 0.075
            p.foot = gg.capsule(ankle, ball, limb * 0.88, limb * 0.86):blend(claw(0, size, ball) + claw(32, size * 0.85, ball) + claw(-32, size * 0.85, ball) + claw(180, size * 0.2, add(ball, { 0, limb * 0.4, 0 })), limb * 0.4)
                :above(0):bone("foot.l"):mirrored()
        else
            p.foot = (toe(0, size) + toe(34, size * 0.9) + toe(-34, size * 0.9) + toe(180, size * 0.55)):above(0):bone("foot.l"):mirrored()
        end
        for side, sign in { l = 1, r = -1 } do
            places["foot." .. side] = { at = { ankle[1] * sign, ankle[2] - (if m.beast then m.ball else size * 0.4), limb }, wide = size, bone = "foot." .. side }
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
    places.crown = { at = { x, y - head * 0.05, z + head * (if set.ears == "horns" and set.mouth == "muzzle" then 0.72 else 1.02) }, wide = head * 0.9, bone = "head" }
    places.brow = { at = { x, y - head * 0.95, z + head * 0.5 }, wide = head * 0.9, bone = "head" }
    places.mouth = { at = tip, wide = head * 0.3, bone = "head" }
    places.neck = { at = { m.collar[1], m.collar[2], m.collar[3] }, wide = m.collar[4], bone = "neck", round = { "neck" }, along = sub(m.poll, m.base) }
    places.chest = { at = add(m.middle, { 0, -thick * 0.9 * sin(set.upright) - long * 0.5 * cos(set.upright), -thick * 0.4 * cos(set.upright) }), wide = thick, bone = "chest" }
    places.back = { at = add(m.middle, times({ 0, sin(set.upright), cos(set.upright) }, thick * (if m.beast then 1.04 else 0.95))), wide = thick, bone = "chest" }
    places.belly = { at = add(m.middle, { 0, 0, -thick * 0.95 }), wide = thick, bone = "hips" }
    places.root = { at = m.root, wide = thick * 0.4, bone = "hips" }

    local melts = { chest = thick * 0.5, neck = thick * 0.45, head = head * 0.3, thigh = thick * 0.2, tail = thick * 0.2, foot = h * (if m.beast then 0.03 else 0.01), shin = if m.beast then h * 0.03 else nil, jaw = head * 0.04, ears = head * 0.06 }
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
                    scale = if i > 1 or set.wings == "insect" then 1 elseif m.beast then 1 elseif set.wings == "skin" then 0.86 else 1.05,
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

-- What goes first and what follows, in seconds. The body leads, and the wings and the tail give to the air.
local TRAILS = { hips = -0.02, chest = -0.01, head = 0.01, wing = 0.015, tail = 0.05 }
-- The same as it falls: its wings and its head come down after its back.
local FALLS = { hips = -0.02, neck = 0.04, head = 0.07, jaw = 0.07, wing = 0.06, tail = 0.08 }

local function clips(m)
    local set, h = m.set, m.h
    local insect = set.wings == "insect"
    -- Large wings beat slowly.
    local beat = 0.42 * math.clamp(math.sqrt(h * set.span / 0.4), 0.5, 2.4) / set.flap
    local slow = math.clamp(math.sqrt(h / 0.5), 0.8, 1.8)
    -- What's done once. Its poses' times are seconds, of a body 0.5 m tall.
    local once = function(seconds, poses, grounded, trails)
        return { seconds = seconds * slow, loops = false, poses = kit.trailing(seconds, poses, false, trails or TRAILS), grounded = grounded }
    end
    -- A long neck reaches ahead in the air.
    local reach = math.clamp((set.neck - 1.2) / 1.4, 0, 1) * 24
    -- Wings as long as a beast's beat higher, clear of the ground.
    local clear = if m.beast then 9 else 0
    -- In the air the trunk lies level, its feet drawn up behind.
    local level = set.upright * (if insect then 0.2 else 0.72)
    local drawn = { hang = { 0.02, 0.16 * set.legs, -0.1 * set.legs }, pitch = 60 }
    local folded = function(more)
        local how = { folded = true }
        for name, value in more or {} do how[name] = value end
        return how
    end
    -- A beat: down in two fifths of it and spread, then up slower and drawn in. The hand lags behind the arm.
    local DOWN = 0.4
    local beating = function(t, size, more)
        local up = function(late)
            local t = (t - late) % 1
            return if t < DOWN then cos(180 * t / DOWN) else -cos(180 * (t - DOWN) / (1 - DOWN))
        end
        local rises = math.max(sin(180 * (t % 1 - DOWN) / (1 - DOWN)), 0)
        local how = {
            wing = { 8 + clear + 42 * size * up(0), 8 + clear + 52 * size * up(0.07), 4 + clear + 64 * size * up(0.15) },
            sweep = { -8 + 14 * rises, -4 - 14 * rises, 4 + 42 * rises }, twist = 14 * sin(360 * t) * size, neck = { reach + 4 * size * up(0.12), 0, 0 },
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
                local back, up, pitch = kit.step(phase, { stride = stride, planted = 0.6, lifted = m.leg * 0.24, lands = 0, leaves = 34, heel = 0, ball = m.ball, ankle = m.ankle[3] })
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
                tilt = { level + 2, 3 * sin(360 * t), 0 }, look = { 4, 0, 0 }, l = drawn, r = drawn, tail = 2 * rock, neck = { reach, 0, 0 },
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
                wing = { 24 + shake, 14, 2 }, sweep = { 34, 18, 74 }, tilt = { level + 48, 0, 0 }, look = { 34, 0, 0 }, neck = { reach * 0.2, 0, 0 },
                l = { hang = { 0.02, 0.02, -0.2 * set.legs }, pitch = -10 }, r = { hang = { 0.02, 0.02, -0.2 * set.legs }, pitch = -10 },
            })
        end
        return { seconds = 0.4 * slow, speed = 4.5 * math.sqrt(9.81 * h * 0.4), poses = { held(0, 3), held(0.5, -3) } }
    end
    -- In the air: up and back with its wings high, then a lunge with claws and mouth first.
    all.attack = function()
        local rest = { wing = { 20, 20, 20 }, sweep = { 0, 0, 10 }, tilt = { level * 0.4, 0, 0 }, neck = { reach * 0.5, 0, 0 }, l = drawn, r = drawn }
        local claws = { hang = { 0.03, -0.2, -0.16 * math.max(set.legs, 0.5) }, pitch = -40 }
        local coil = function(t, far)
            return posed(m, t, {
                wing = { 50 + 8 * far, 58 + 8 * far, 60 + 12 * far }, sweep = { 8, 0, 20 }, hips = { 0, 0.14 + 0.03 * far, 0.1 + 0.02 * far }, tilt = { -14 - 5 * far, 0, 0 }, chest = { -5 - 2 * far, 0, 0 },
                neck = { -14 - 5 * far - reach * 0.4, 0, 0 }, look = { 2, 0, 0 }, jaw = 8 + 6 * far, tail = 8, l = drawn, r = { hang = { 0.02, 0.1 * set.legs, -0.13 * set.legs }, pitch = 40 },
            })
        end
        local bit = function(t, low, back, shake)
            return posed(m, t, {
                wing = { clear - 20 - 60 * low, clear - 34 - 60 * low, clear - 46 - 20 * low }, sweep = { 0, 0, 14 }, hips = { 0, -0.32 + back, -0.05 - low }, tilt = { 12, 0, 0 }, chest = { 4, 0, 0.4 * shake },
                neck = { 22 + reach * 0.8 - 50 * back, 0, shake }, look = { 13, -shake, 1.8 * shake }, jaw = 1, l = claws, r = claws, tail = -12,
            })
        end
        return once(0.88, {
            posed(m, 0, rest), coil(0.13, 0), coil(0.27, 1),
            posed(m, 0.33, {
                wing = { 14, 22, 40 }, sweep = { 0, 0, 10 }, hips = { 0, -0.14, 0 }, tilt = { 4, 0, 0 }, neck = { 10 + reach * 0.4, 0, 0 }, look = { -4, 0, 0 }, jaw = 40, l = claws, r = claws, tail = -6,
            }),
            bit(0.385, 0, 0, 0), bit(0.47, 0.045, 0.02, 9), bit(0.57, 0.04, 0.06, -8),
            posed(m, 0.72, { wing = { 30, 26, 0 }, sweep = { 6, -8, 40 }, hips = { 0, -0.06, -0.02 }, tilt = { level * 0.4 - 4, 0, 0 }, neck = { reach * 0.5, 0, 0 }, look = { 2, 0, 0 }, l = drawn, r = drawn, tail = 4 }),
            posed(m, 0.88, rest),
        })
    end
    -- Knocked back at once, its wings flung up, and it drops before they catch it.
    all.hurt = function()
        local struck = function(t, far, drop, crumples)
            return posed(m, t, {
                wing = { 20 + 40 * far, 20 + 22 * far - 30 * crumples, 20 + 6 * far - 60 * crumples }, sweep = { 0, 0, 10 + 24 * far }, hips = { 0.04 * far, 0.18 * far, 0.05 * far - drop }, tilt = { level * 0.4 - 26 * far, 12 * far, 10 * far },
                neck = { reach * 0.5 * (1 - far) - 14 * far + 40 * drop, 0, 16 * far }, look = { -20 * far + 90 * drop, 12 * far, 30 * far }, jaw = 30 * far, l = { hang = { 0.02, 0.08 * set.legs, -0.16 * set.legs }, pitch = 40 }, r = drawn, tail = 16 * far,
            })
        end
        return once(0.52, {
            struck(0, 0.35, 0, 0), struck(0.07, 1, 0, 0), struck(0.17, 0.85, 0.1, 0.8),
            posed(m, 0.33, { wing = { -12, -16, -24 }, sweep = { 0, 0, 12 }, hips = { 0, 0.03, -0.05 }, tilt = { level * 0.4 + 5, 0, -3 }, neck = { reach * 0.5 + 6, 0, -4 }, look = { 6, 0, -6 }, l = drawn, r = drawn, tail = -6 }),
            posed(m, 0.52, { wing = { 20, 20, 20 }, sweep = { 0, 0, 10 }, tilt = { level * 0.4, 0, 0 }, neck = { reach * 0.5, 0, 0 }, l = drawn, r = drawn }),
        }, false, { chest = 0.01, neck = 0.015, head = 0.03, jaw = 0.02, wing = 0.02, tail = 0.05 })
    end
    -- Down from the air, and there it stays: onto its back, or onto its belly for one with wings of skin.
    all.die = function()
        if set.wings == "skin" then
            local low = -(m.middle[3] - m.thick * 0.9) / h
            local at = function(t, tilt, high, wing, bow, turn)
                local tucked = { hang = { 0.05, 0.12 * set.legs, -0.05 * set.legs }, pitch = 60 }
                return posed(m, t, {
                    tilt = { tilt, 0, 0 }, hips = { 0, 0, high }, wing = wing, sweep = { 4, 0, 16 }, neck = { bow, 0, turn * 0.4 }, look = { bow * 0.3, if t > 0.6 then turn else 0, turn }, jaw = 16,
                    tail = if m.beast then -14 * smooth(0.3, 0.6, t) else 0, l = tucked, r = tucked,
                })
            end
            local lies = set.upright * 0.96
            local bows = set.upright - lies + 22 + math.min((set.neck * 0.3) * 26, 34)
            -- Its trunk hits first, then its wings, and its head last.
            return once(1.15, {
                at(0, -12, 0.1, { 40, 34, 20 }, -20, 0), at(0.08, -34, 0.16, { 62, 50, 26 }, -34, 12),
                at(0.3, lies + 22, 0.06, { 58, 72, 80 }, 6, 8), at(0.52, lies + 5, low, { 44, 58, 66 }, bows - 34, 12),
                at(0.6, lies - 3, low + 0.035, { 20, 36, 50 }, bows - 26, 16), at(0.69, lies, low, { -10, -12, -8 }, bows + 2, 24),
                at(0.77, lies, low, { -5, -3, 4 }, bows - 6, 26), at(0.88, lies, low, { -12, -14, -11 }, bows, 28), at(1.15, lies, low - 0.004, { -13, -15, -13 }, bows, 30),
            }, true, FALLS)
        end
        local flat = -(m.middle[3] - m.thick * 0.85) / h
        local at = function(t, tilt, high, wing, sweep, more)
            local how = { tilt = { tilt, 0, more or 0 }, hips = { 0, 0, high }, wing = wing, sweep = sweep, neck = { -10, 0, 0 }, look = { tilt - 14, 0, more or 0 }, jaw = 18, tail = 6,
                l = { hang = { 0.02, -0.06, -0.13 * set.legs }, pitch = 30 }, r = { hang = { 0.04, -0.1, -0.12 * set.legs }, pitch = 40 } }
            return posed(m, t, how)
        end
        -- On its back, what trails up behind it as it falls is down to its wings.
        local lies = -180 + set.upright
        return once(1.05, {
            at(0, -10, 0.1, { 40, 34, 20 }, { 0, 0, 20 }), at(0.08, -34, 0.16, { 60, 48, 24 }, { 4, 0, 24 }, 6),
            at(0.3, -96, 0.06, { -6, -14, -24 }, { 10, 0, 30 }, 12), at(0.5, lies + 8, flat, { -42, -58, -68 }, { 14, 0, 30 }, 16),
            at(0.58, lies - 4, flat + 0.045, { -30, -48, -62 }, { 12, 2, 30 }, 16), at(0.68, lies, flat, { -14, -18, -12 }, { 10, 4, 30 }, 16),
            at(0.77, lies, flat + 0.008, { -6, -4, 2 }, { 10, 4, 30 }, 16), at(0.88, lies, flat, { -14, -17, -15 }, { 10, 4, 30 }, 16), at(1.05, lies, flat, { -15, -18, -16 }, { 10, 4, 30 }, 16),
        }, true, FALLS)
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
