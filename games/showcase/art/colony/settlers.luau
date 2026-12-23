-- What the colony's people share: the tools of each job, the bed's blanket, and the clips that lead into sitting and
-- lying down (`sit`, `lie`), which `scripts/settle.luau` plays before `eat` and `sleep`.
local P = gg.people
local K = P.K
local S = { P = P, K = K }

local ramp = K.ramp
local function pole(low, high, thick) return ramp(gg.cylinder({ 0, 0, low }, { 0, 0, high }, thick or 0.045, (thick or 0.045) * 0.9, 0.01), "copper") end

-- A pick, short, because its swing sizes every cell of the sheet: two beaks along y, one of them the edge it swings, and a socket that shows from the front.
local function pick()
    local beak = gg.slab({ 0, 0, 0 }, {
        { -0.4, 0.39 }, { -0.25, 0.54 }, { 0, 0.62 }, { 0.25, 0.54 }, { 0.36, 0.41 }, { 0.23, 0.41 }, { 0, 0.47 }, { -0.23, 0.41 },
    }, 0.11, { axis = "x", bevel = 0.025 })
    return gg.apart({ pole(-0.28, 0.57), ramp(beak, "steel", 0.28, 0.66), ramp(K.block({ 0, 0, 0.54 }, { 0.17, 0.2, 0.17 }, 0.03), "stone") })
end
local function hammer()
    return gg.apart({ pole(-0.14, 0.46), ramp(K.block({ 0, 0, 0.47 }, { 0.2, 0.42, 0.2 }, 0.035), "steel"), ramp(gg.box({ 0, 0, 0.47 }, { 0.215, 0.12, 0.215 }, 0.02), "gold") })
end
-- Off the hand's middle, toward the inside, so that it stands over the fingers.
local function bowl()
    local round = gg.lathe({ 0, 0, 0 }, { { 0, 0 }, { 0.11, 0 }, { 0.2, 0.15 }, { 0.165, 0.15 }, { 0.12, 0.08 }, { 0, 0.08 } }, { sides = 12 })
    return gg.apart({ ramp(round, "copper"), ramp(gg.cylinder({ 0, 0, 0.09 }, { 0, 0, 0.125 }, 0.165, 0.165, 0.005), "gold", -0.1, 0.12) }):moved({ -0.03, -0.02, 0.06 })
end
local function spoon()
    return ramp(gg.capsule({ 0, 0, -0.06 }, { 0, 0, 0.2 }, 0.022) + gg.ellipsoid({ 0, 0, 0.25 }, { 0.055, 0.035, 0.07 }), "steel")
end

-- Gives `p` its tools and the blanket, in `blanket`'s ramp, and returns the model. `worn` is what it takes off to
-- sleep: a function that puts shapes on the bone it's given, "hat".
function S.settler(p, blanket, worn)
    local b, high = p.b, p.high
    p:put("held.r", pick(), { only = "dig" }):put("held.r", hammer(), { only = "build" })
    p:put("held.r", spoon(), { only = { "eat" } }):put("held.l", bowl(), { only = { "eat" } })
    local top = high + 0.6 * p.head
    b.bones.hat = { { 0, 0, top }, { 0, 0, top + 0.1 }, "head", without = { "sleep", "lie" } }
    if worn then worn("hat") end
    -- The hair that a hat hides.
    if p.pressed then
        b.bones.mane = { { 0, 0, top }, { 0, 0, top + 0.1 }, "head", only = { "sleep", "lie" } }
        p:on_head(ramp(P.skull:grown(0.05):above(p.pressed - 0.04) - gg.box({ 0, -0.55, 0.6 }, { 0.8, 0.5, 0.36 }, 0.05), p.locks[2], 0.15, 1), "mane")
    end

    -- It lies from the chin to past the feet, a hill over the belly and one over the toes, its hem turned down white.
    local long = b.measures.body + p.head
    b.bones.blanket = { { 0, 0, 0.35 }, { 0, 0, 0.5 }, only = { "sleep", "lie" } }
    local y1 = -long / 2 - 0.05
    local cover = gg.box({ 0, y1 / 2, 0.13 }, { 0.72, -y1, 0.26 }, 0.07)
        :blend(gg.ellipsoid({ 0, y1 * 0.4, 0.22 }, { 0.31, 0.32, 0.2 + 0.36 * p.belly }), 0.1)
        :blend(gg.ellipsoid({ 0, y1 + 0.19, 0.24 }, { 0.31, 0.2, 0.25 }), 0.1)
    -- A stout one's arms rest higher.
    if p.belly > 0.3 then cover = cover:blend(gg.ellipsoid({ 0, -0.2, 0.24 }, { 0.36, 0.24, 0.34 }), 0.1) end
    table.insert(p.parts, ramp(cover, blanket, 0, 0.44):bone("blanket"))
    table.insert(p.parts, ramp(gg.box({ 0, 0.02, 0.15 }, { 0.75, 0.13, 0.3 }, 0.05), "white", 0, 0.33):bone("blanket"))

    -- From standing to the seat, and from the bed's edge to its pillow.
    local clips = b.clips
    local function first(name) local pose = table.clone(clips[name]().poses[1]) return pose end
    local eat, sleep, rest = clips.eat, clips.sleep, clips.sit
    clips.sit = function()
        local from, to = first("idle"), table.clone(eat().poses[1])
        from[1], to[1] = 0, 1
        return { seconds = 0.4, loops = false, poses = { from, to } }
    end
    -- Its boots are off, or their toes would come through the blanket.
    clips.sleep = function()
        local clip = sleep()
        for _, pose in clip.poses do
            for _, foot in { "foot.l", "foot.r" } do
                pose[foot] = pose[foot] or {}
                pose[foot].scale = 0.6
            end
        end
        return clip
    end
    clips.lie = function()
        local from, sits, to = first("idle"), table.clone(rest().poses[1]), table.clone(sleep().poses[1])
        from[1], sits[1], to[1] = 0, 0.4, 1
        from.blanket, sits.blanket, to.blanket = { scale = 0.01 }, { scale = 0.01 }, { scale = 1 }
        return { seconds = 0.75, loops = false, grounded = true, poses = { from, sits, to } }
    end
    -- Its arms reach out and up, longer than they are, round so big a head to the load on it.
    for _, name in { "carry", "hold" } do
        local made = clips[name]
        clips[name] = function()
            local clip = made()
            for _, pose in clip.poses do
                for side, way in { l = 1, r = -1 } do
                    pose[`upper.{side}`] = { aim = { 1 * way, -0.45, 0.3 }, stretch = 1.35 }
                    pose[`fore.{side}`] = { aim = { 0.22 * way, -0.3, 1 }, stretch = 1.5 }
                end
            end
            return clip
        end
    end
    return p:model()
end

return S
