-- What the market's people share over the people kit: idles of their own, blinks, hair and things to hold.
local P = gg.people
local K = P.K
local C = { P = P, K = K }

local function wave(turns, late) return math.cos(math.rad(360 * (turns - (late or 0)))) end
C.wave = wave

-- 0 to 1 and back to 0 between `from` and `to`, easing at both ends and holding between.
function C.pulse(t, from, to, ease)
    ease = ease or 0.05
    local function up(x) x = math.clamp(x, 0, 1) return x * x * (3 - 2 * x) end
    return up((t - from) / ease) * up((to - t) / ease)
end

-- The kit's idle has 10 poses a breath, 6 a second: enough for a breath, but too few for a shaken flask. So each is parted
-- into so many, 24 a second or more, before `change`.
local PARTS = 4
local SHUT = 0.07 -- seconds, half of how long a blink's eyes stay shut

-- `p`'s idle over `breaths` breaths, `change(pose, t)` adding what this person does as it stands. `t` is 0 to 1 through
-- the whole. `blinks` are when its eyes shut.
function C.idle(p, breaths, blinks, change)
    local made = p.b.clips.idle
    if blinks then
        -- The kit's lids show in `sleep` alone. These are in the head until they shut.
        local x, z, high = 0.195, 0.385, p.high + 0.385 * p.head
        local at = function(dx, dz) return { x + dx, P.face(x + dx, z) - 0.004, z + dz, 0.018 } end
        p.b.bones.blink = { { 0, 0, high }, { 0, 0, high + 0.1 }, "head", only = "idle" }
        p:on_head(gg.tube({ at(-0.055, 0), at(-0.02, -0.022), at(0.02, -0.022), at(0.055, 0) }):paint(P.ink):mirrored(), "blink")
    end
    p.b.clips.idle = function()
        local all = {}
        local clip
        for n = 0, breaths - 1 do
            clip = made()
            local count = #clip.poses
            for i = 0, count * PARTS - 1 do
                local from, share = i // PARTS, i % PARTS / PARTS
                local pose = gg.motion.mix(clip.poses[from + 1], clip.poses[(from + 1) % count + 1], share)
                pose[1] = (n + i / (count * PARTS)) / breaths
                if change then change(pose, pose[1]) end
                if blinks then pose.eyes, pose.blink = { scale = 1 }, { scale = 0.01 } end
                for _, at in blinks or {} do
                    if math.abs(pose[1] - at) < SHUT / (clip.seconds * breaths) then pose.eyes, pose.blink = { scale = 0.01 }, { scale = 1 } end
                end
                table.insert(all, pose)
            end
        end
        return { seconds = clip.seconds * breaths, poses = all }
    end
end

-- Turns `bone` of `pose` by as much more.
function C.turn(pose, bone, x, y, z)
    local had = pose[bone] or {}
    local turn = had.turn or { 0, 0, 0 }
    had.turn = { turn[1] + x, turn[2] + y, turn[3] + z }
    pose[bone] = had
end

-- Points `bone` toward `to` by `share`, from where it was.
function C.aim(pose, bone, to, share)
    local had = pose[bone] or {}
    local from = had.aim or { 0, 0, -1 }
    local s = share or 1
    had.aim = { from[1] + (to[1] - from[1]) * s, from[2] + (to[2] - from[2]) * s, from[3] + (to[3] - from[3]) * s }
    pose[bone] = had
end

-- A cap of hair off the face, down to `nape` behind and `side` before the ears.
local function box(y, z, x) return gg.box({ 0, y - 1, z - 1 }, { 2 * x, 2, 2 }, 0.03) end
local function mop(line, side, nape, by) return P.skull:grown(by or 0.035):above(nape) - box(-0.12, line, 0.4) - box(0, side, 1) end
C.mop = mop

-- Fat locks on the scalp: where each stands, which way it leans, left and back in degrees, and its size.
local function locks(whole, list)
    for _, lock in list do
        local spike = gg.cylinder({ 0, 0, -0.1 }, { 0, 0, 0.3 }, 0.2, 0.05, 0.03):scaled({ 1, 0.75, 1 }, { 0, 0, 0 }):scaled(lock[6] or 1, { 0, 0, 0 })
        whole = whole:blend(spike:turned("x", -lock[5]):turned("y", lock[4]):moved({ lock[1], lock[2], lock[3] }), 0.03)
    end
    return whole
end
C.locks = locks

-- Swept up off the brow and to its left, a lock down over the forehead.
P.hairs.swept = function()
    return locks(mop(0.78, 0.46, 0.18, 0.045), {
        { -0.3, -0.3, 0.84, 54, -50, 1.05 }, { -0.02, -0.34, 0.88, 58, -48, 1.3 }, { 0.26, -0.28, 0.86, 70, -32, 1.2 },
        { -0.16, -0.04, 0.95, 46, 4, 1.15 }, { 0.2, 0.02, 0.94, 60, 14, 1.15 }, { 0.02, 0.28, 0.84, 30, 58, 1.15 },
        { -0.3, 0.26, 0.66, -30, 84, 1 }, { 0.3, 0.26, 0.64, 40, 88, 1 }, { 0, 0.36, 0.44, 8, 108, 1 },
    })
end

return C
