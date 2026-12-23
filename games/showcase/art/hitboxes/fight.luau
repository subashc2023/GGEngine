-- How the fighters stand and fight: each clip of theirs, a pose a cell, on `gg.biped`'s bones.
--
-- A fighting game times its blows by the cell, so each clip is a list of poses at its own rate, and what
-- the sheet shows is what's written here: a coil that holds, a blow in one cell, a hold past it, and the
-- way back.
--
-- A pose's places are in the body's heights: x out to a side, y back, z up from the ground. The body faces
-- -Y with its left foot ahead, so its chest opens to the player. A pose is:
--
-- - `hips` moved from rest, and `tilt`, `chest` and `look` turned: `look` is the head, whatever is under it.
-- - `l`, `r`: each foot's ankle, `x`, `y`, `z` over its rest, its `yaw` and `pitch`, or how far its `heel` is up.
-- - `lh`, `rh`: each wrist, `{x, y, z}`, and `le`, `re`, the way its elbow points.
local F = {}

local sin, cos = function(a) return math.sin(math.rad(a)) end, function(a) return math.cos(math.rad(a)) end

local function mix(a, b, t)
    if type(a) == "table" then
        local made = {}
        for key, value in a do made[key] = mix(value, if b[key] == nil then value else b[key], t) end
        for key, value in b do if a[key] == nil then made[key] = value end end
        return made
    end
    return a + (b - a) * t
end

-- `pose` with `more` over it.
local function with(pose, more)
    local made = table.clone(pose)
    for name, value in more do made[name] = value end
    return made
end

local function add(a, b) return { a[1] + b[1], a[2] + b[2], a[3] + b[3] } end
local function sub(a, b) return { a[1] - b[1], a[2] - b[2], a[3] - b[3] } end
local function times(a, by) return { a[1] * by, a[2] * by, a[3] * by } end
local function dot(a, b) return a[1] * b[1] + a[2] * b[2] + a[3] * b[3] end
local function long(a) return math.sqrt(dot(a, a)) end
-- `v` turned as a bone is: about x, then y, then z.
local function turned(v, by)
    local x, y, z = v[1], v[2], v[3]
    y, z = y * cos(by[1]) - z * sin(by[1]), y * sin(by[1]) + z * cos(by[1])
    x, z = x * cos(by[2]) + z * sin(by[2]), z * cos(by[2]) - x * sin(by[2])
    return { x * cos(by[3]) - y * sin(by[3]), x * sin(by[3]) + y * cos(by[3]), z }
end

-- The ways an arm's two bones point for its wrist to be at `to`, or as near as it reaches, from the shoulder
-- at `from`. A target only a `to` gives would leave the hand as it is at rest, pointing down.
local function arm(from, to, upper, fore, elbow)
    local reach = sub(to, from)
    local far = math.clamp(long(reach), math.abs(upper - fore) + 0.001, (upper + fore) * 0.999)
    local along = times(reach, 1 / math.max(long(reach), 0.001))
    local side = sub(elbow, times(along, dot(elbow, along)))
    side = times(side, 1 / math.max(long(side), 0.001))
    local forth = (upper * upper - fore * fore + far * far) / (2 * far)
    local joint = add(times(along, forth), times(side, math.sqrt(math.max(upper * upper - forth * forth, 0))))
    return joint, sub(times(along, far), joint)
end

local function posed(b, t, how)
    local m, high = b.measures, b.measures.set.height
    local tilt, chest, look = how.tilt or { 0, 0, 0 }, how.chest or { 0, 0, 0 }, how.look or { 0, 0, 0 }
    local pose = {
        t,
        hips = { move = { how.hips[1] * high, how.hips[2] * high, how.hips[3] * high }, turn = tilt },
        chest = { turn = chest, stretch = how.puff },
        head = { turn = { look[1] - tilt[1] - chest[1], look[2] - tilt[2] - chest[2], look[3] - tilt[3] - chest[3] } },
    }
    for side, sign in { l = 1, r = -1 } do
        local foot = how[side]
        local x, y, z = m.foot_x + foot.x * high, foot.y * high, m.ankle + (foot.z or 0) * high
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
        local shoulder = turned({ m.shoulder[1] * sign, m.shoulder[2], (m.shoulder[3] - m.waist_z) * (how.puff or 1) }, chest)
        shoulder = add(turned(add({ 0, 0, m.waist_z - m.hip_z }, shoulder), tilt), { how.hips[1] * high, how.hips[2] * high, how.hips[3] * high + m.hip_z })
        local upper, fore = arm(shoulder, { hand[1] * high * sign, hand[2] * high, hand[3] * high }, m.upper, m.fore, { elbow[1] * sign, elbow[2], elbow[3] })
        pose["upper." .. side], pose["fore." .. side] = { aim = upper }, { aim = fore }
        if how[side .. "w"] then pose["hand." .. side] = { turn = how[side .. "w"] } end
    end
    return pose
end

-- A clip of `rate` cells a second, a pose each. Looped, the first follows the last.
local function cells(b, rate, poses, loops)
    local count = #poses
    local list = {}
    for i, how in poses do
        table.insert(list, posed(b, (i - 1) / (if loops then count else count - 1), how))
    end
    return { seconds = (if loops then count else count - 1) / rate, loops = loops or false, poses = list, eases = false }
end

-- Every clip of body `b`, which stands as `stance` says: a pose, with how far its `reach` and its `kick` go and
-- how high it strikes, `strike` and `kick_z`. `heavy` is its heavy blow and `won` how it stands
-- as it wins: functions of the stance. The first gives its poses, and the second its clip.
function F.clips(b, stance, heavy, won)
    local clips = {}

    local guard = {}
    for i = 0, 7 do
        local goes = function(late) return cos(360 * (i / 8 - late)) end
        table.insert(guard, with(stance, {
            hips = { stance.hips[1], stance.hips[2] + 0.004 * goes(0.25), stance.hips[3] - 0.006 + 0.006 * goes(0) },
            chest = { stance.chest[1] + 1.5 * goes(0.1), stance.chest[2], stance.chest[3] },
            lh = { stance.lh[1], stance.lh[2], stance.lh[3] + 0.012 * goes(0.16) },
            rh = { stance.rh[1], stance.rh[2], stance.rh[3] + 0.01 * goes(0.22) },
        }))
    end
    clips.guard = cells(b, 8, guard, true)

    -- A step in guard: the foot on the way it goes reaches first, and the other closes up. Going back is the
    -- same, the other way round.
    local step = function(way)
        local poses = {}
        for i = 0, 5 do
            local t = i / 6
            -- How far on its way a foot is, from half a step behind to half a step ahead, and how high.
            local foot = function(late)
                local at = (t - late) % 1
                if at < 0.34 then
                    local u = at / 0.34
                    return -0.05 + 0.1 * u, 0.03 * sin(180 * u)
                end
                return 0.05 - 0.1 * (at - 0.34) / 0.66, 0
            end
            local ly, lz = foot(if way > 0 then 0 else 0.5)
            local ry, rz = foot(if way > 0 then 0.5 else 0)
            table.insert(poses, with(stance, {
                hips = { stance.hips[1], stance.hips[2], stance.hips[3] + 0.012 * cos(720 * t - 60) },
                tilt = { stance.tilt[1] + 3 * way, stance.tilt[2], stance.tilt[3] },
                l = with(stance.l, { y = stance.l.y - way * ly, z = lz, pitch = if lz > 0.01 then -8 * way else 0 }),
                r = with(stance.r, { y = stance.r.y - way * ry, z = rz, heel = if rz > 0.01 then nil else stance.r.heel, pitch = if rz > 0.01 then 12 else nil }),
                lh = { stance.lh[1], stance.lh[2], stance.lh[3] + 0.01 * cos(720 * t) },
                rh = { stance.rh[1], stance.rh[2], stance.rh[3] + 0.01 * cos(720 * t + 60) },
            }))
        end
        return cells(b, 10, poses, true)
    end
    clips.advance, clips.retreat = step(1), step(-1)

    -- The straight right: the rear hip and shoulder drive the fist, and its heel turns up.
    local s = stance
    local coil = function(far)
        return with(s, {
            hips = { s.hips[1], s.hips[2] + 0.03 + 0.012 * far, s.hips[3] - 0.012 - 0.008 * far }, tilt = { s.tilt[1] - 2, 0, s.tilt[3] - 10 - 3 * far },
            chest = { s.chest[1] - 2, 0, s.chest[3] - 12 - 5 * far }, rh = { 0.17, 0.05 + 0.03 * far, 0.68 }, re = { 0.8, 1, 0.1 },
        })
    end
    local hit = function(far, sunk)
        return with(s, {
            hips = { s.hips[1], s.hips[2] - 0.115, s.hips[3] - 0.03 - 0.014 * sunk }, tilt = { 10, 0, 24 }, chest = { 10 + 3 * sunk, 0, 34 + 4 * sunk }, look = { 2, 0, -4 },
            lh = { 0.1, -0.13, s.strike }, rh = { -0.03, -s.reach * far, s.strike - 0.008 * sunk }, re = { 1, 0, -0.4 }, r = with(s.r, { heel = 40, yaw = 14 }), l = with(s.l, { y = s.l.y - 0.08 }),
        })
    end
    clips.punch = cells(b, 15, { coil(0), coil(0.7), coil(1), hit(1, 0), hit(0.97, 1), hit(0.95, 1.2), with(mix(hit(0.7, 0.6), s, 0.45), { l = with(s.l, { y = s.l.y - 0.04, z = 0.03, pitch = -8 }) }), mix(hit(0.7, 0.4), s, 0.8), s })

    -- The rear leg's kick, side on: the knee comes up across the body, waits, and the leg snaps out level.
    local up = function(far)
        return with(s, {
            hips = { s.hips[1] + 0.02, s.hips[2] - 0.03, s.hips[3] + 0.03 }, tilt = { -12 - 4 * far, 0, 6 + 6 * far }, chest = { -2, 0, -14 }, look = { 0, 0, -4 },
            l = with(s.l, { y = s.l.y + 0.06, yaw = 40, heel = 8 }), r = { x = 0.03, y = -0.1 - 0.02 * far, z = 0.33 + 0.03 * far, pitch = 40, yaw = 0 },
            lh = { 0.12, -0.17, 0.76 }, rh = { 0.17, 0.0, 0.68 },
        })
    end
    local kicks = function(far, sunk)
        return with(s, {
            hips = { s.hips[1] + 0.02, s.hips[2] - 0.12, s.hips[3] + 0.03 }, tilt = { -30 - 3 * sunk, 0, 20 }, chest = { 2, 0, -12 }, look = { 4, 0, -8 },
            l = with(s.l, { y = s.l.y + 0.05, yaw = 64, heel = 16 }), r = { x = -0.05, y = -s.kick * far, z = s.kick_z - 0.012 * sunk, pitch = -62, yaw = 0, knee = { -0.4, -0.6, 1 } },
            lh = { 0.14, -0.04, 0.78 }, rh = { 0.24, 0.2, 0.56 }, re = { 1, 0.6, 0.2 },
        })
    end
    local down = mix(up(0), s, 0.5)
    down.r = { x = s.r.x, y = 0.02, z = 0.09, pitch = 26, yaw = 10 }
    clips.kick = cells(b, 15, { mix(s, up(0), 0.6), up(0.2), up(1), kicks(1, 0), kicks(1, 1), kicks(0.96, 1.6), mix(kicks(0.7, 1), up(0.4), 0.7), down, mix(down, s, 0.75), s })

    clips.heavy = cells(b, 15, heavy(s, with, mix))

    -- Behind both forearms, sunk and drawn back.
    local shut = function(far)
        return with(s, {
            hips = { s.hips[1], s.hips[2] + 0.04 + 0.01 * far, s.hips[3] - 0.04 - 0.01 * far }, tilt = { 6, 0, -8 }, chest = { 12 + 3 * far, 0, -8 }, look = { 14 + 3 * far, 0, 0 },
            lh = { 0.035, -0.17, 0.83 }, le = { 0.5, -0.5, -1 }, rh = { 0.05, -0.14, 0.79 }, re = { 0.7, -0.3, -1 },
        })
    end
    clips.block = cells(b, 15, { mix(s, shut(0), 0.6), shut(0), shut(0.6), shut(1) })

    -- What's hit moves at once: the head snaps back, the body folds after it and hangs there.
    local reels = function(far, nods)
        return with(s, {
            hips = { s.hips[1], s.hips[2] + 0.075 * far, s.hips[3] - 0.015 * far }, tilt = { -14 * far, 0, s.tilt[3] - 8 * far }, chest = { -8 * far, 4 * far, s.chest[3] - 10 * far }, look = { nods, 8 * far, -20 * far },
            l = with(s.l, { heel = -14 * far }), r = with(s.r, { y = s.r.y + 0.05 * far, heel = 0 }),
            lh = { 0.26, -0.2 - 0.03 * far, 0.68 - 0.04 * far }, le = { 1, 0.2, -0.3 }, rh = { 0.3, -0.03, 0.6 + 0.04 * far }, re = { 1, 0.5, 0 },
        })
    end
    clips.hurt = cells(b, 15, { reels(1, -34), reels(1.12, -26), reels(1, -8), mix(reels(0.8, 6), s, 0.35), mix(reels(0.5, 12), s, 0.7), s })

    -- Off its feet and onto its back. The back lands first, then the head and the arms.
    local m, high = b.measures, b.measures.set.height
    local floor = -(m.hip_z - m.thick * 0.13) / high
    local lies = function(turn, low, back, knee, arms, nods)
        -- Feet lie ahead of the hips, the knees a little up.
        local y = back * 1 - (m.leg / high) * cos(math.max(90 + turn, 0) * 0.8) * (0.97 - 0.12 * knee)
        return {
            hips = { 0, back, low }, tilt = { turn, 0, -16 }, chest = { -4, 0, -10 }, look = { turn + nods, 0, -26 },
            l = { x = 0.03, y = y + 0.05, z = 0.02 + 0.1 * knee, pitch = turn * 0.7, yaw = 14 }, r = { x = 0.05, y = y - 0.02, z = 0.02 + 0.04 * knee, pitch = turn * 0.7, yaw = 24 },
            lh = { 0.24 + 0.05 * (1 - arms), back + 0.16 - 0.16 * arms, 0.05 + 0.34 * arms }, le = { 1, 0.2, 0.2 }, rh = { 0.3, back + 0.06 - 0.12 * arms, 0.05 + 0.4 * arms }, re = { 1, 0.3, 0.2 },
        }
    end
    local flung = with(s, {
        hips = { 0, 0.16, 0.02 }, tilt = { -34, 0, -16 }, chest = { -16, 0, -14 }, look = { -58, 0, -20 },
        l = { x = 0.03, y = -0.2, z = 0.14, pitch = -30, yaw = 8 }, r = { x = 0.05, y = -0.02, z = 0.06, pitch = -10, yaw = 20 },
        lh = { 0.26, -0.16, 0.82 }, le = { 1, 0, 0 }, rh = { 0.3, -0.06, 0.78 }, re = { 1, 0.3, 0 },
    })
    local flat = lies(-90, floor, 0.3, 0.35, 0, -2)
    clips.die = cells(b, 12, {
        reels(1.1, -34), reels(1.35, -40), flung, lies(-62, floor * 0.5, 0.26, 1.6, 1.5, 0), lies(-88, floor * 0.94, 0.3, 1.8, 1, 14),
        lies(-84, floor + 0.035, 0.31, 1.5, 0.6, 6), lies(-90, floor, 0.31, 0.9, 0.2, -4), lies(-90, floor, 0.3, 0.5, 0.05, -2), flat, flat,
    })

    -- Up again: it sits, gathers a knee under it and stands into its guard.
    local sits = {
        hips = { 0, 0.2, floor + 0.01 }, tilt = { -30, 0, -14 }, chest = { 24, 0, -8 }, look = { 4, 0, 0 },
        l = { x = 0.03, y = -0.16, z = 0, yaw = 10 }, r = { x = 0.06, y = -0.06, z = 0, yaw = 26 },
        lh = { 0.12, -0.06, 0.42 }, le = { 1, 0.2, 0 }, rh = { 0.24, 0.32, 0.06 }, re = { 0.6, 1, 0.3 },
    }
    local kneels = with(s, {
        hips = { 0, 0.08, floor * 0.62 }, tilt = { 10, 0, -12 }, chest = { 26, 0, -6 }, look = { 6, 0, 0 },
        l = with(s.l, { z = 0 }), r = with(s.r, { heel = 52 }), lh = { 0.1, -0.2, 0.42 }, le = { 1, 0.2, 0 }, rh = { 0.18, -0.08, 0.38 }, re = { 1, 0.4, 0 },
    })
    clips.rise = cells(b, 12, { mix(flat, sits, 0.35), mix(flat, sits, 0.8), sits, sits, mix(sits, kneels, 0.6), kneels, mix(kneels, s, 0.25), mix(kneels, s, 0.7), s })

    -- A jump, less its height, which the game adds: a crouch, up at full stretch, tucked at the top, and down.
    local crouch = function(deep)
        return with(s, {
            hips = { 0, 0.03 * deep, s.hips[3] - 0.13 * deep }, tilt = { 12 * deep, 0, -10 }, chest = { 22 * deep, 0, -8 }, look = { 4 * deep, 0, 0 }, r = with(s.r, { heel = 24, y = 0.09 }), l = with(s.l, { y = -0.1 }),
            lh = { 0.17, 0.02, 0.5 }, le = { 1, 1, 0 }, rh = { 0.2, 0.1, 0.5 }, re = { 1, 1, 0 },
        })
    end
    local leaps = with(s, {
        hips = { 0, -0.02, 0.05 }, tilt = { 0, 0, -10 }, chest = { -8, 0, -6 }, look = { -10, 0, 0 },
        l = { x = 0.02, y = -0.05, z = 0.1, pitch = 40, yaw = 6 }, r = { x = 0.02, y = 0.08, z = 0.03, pitch = 58, yaw = 6 },
        lh = { 0.12, -0.24, 0.98 }, le = { 1, 0, 0 }, rh = { 0.16, -0.16, 0.9 }, re = { 1, 0, 0 },
    })
    local tucks = function(far)
        return with(s, {
            hips = { 0, 0, 0.06 }, tilt = { 14, 0, -14 }, chest = { 16, 0, -10 }, look = { 4, 0, 0 },
            l = { x = 0.03, y = -0.17, z = 0.36 - 0.02 * far, pitch = 6, yaw = 4 }, r = { x = 0.05, y = 0.06, z = 0.3 - 0.02 * far, pitch = 40, yaw = 8 },
            lh = { 0.14, -0.22, 0.78 }, rh = { 0.18, -0.06, 0.7 },
        })
    end
    local falls = with(s, {
        hips = { 0, 0, 0.04 }, tilt = { 4, 0, -12 }, chest = { 6, 0, -10 }, look = { 12, 0, 0 },
        l = { x = 0.03, y = -0.15, z = 0.1, pitch = 6, yaw = 4 }, r = { x = 0.05, y = 0.08, z = 0.05, pitch = 34, yaw = 14 },
        lh = { 0.26, -0.14, 0.84 }, le = { 1, 0.2, 0 }, rh = { 0.3, 0.02, 0.82 }, re = { 1, 0.4, 0 },
    })
    clips.jump = cells(b, 12, { crouch(0.8), leaps, mix(leaps, tucks(0), 0.55), tucks(0), tucks(1), mix(tucks(1), falls, 0.6), falls, crouch(1), mix(crouch(0.7), s, 0.5) })

    clips.win = won(s, with, mix, function(rate, poses, loops) return cells(b, rate, poses, loops) end)
    return clips
end

return F
