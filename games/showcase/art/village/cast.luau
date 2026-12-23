-- What the village's people share: what comes off in bed, and a quilt of the bed's own colors over who sleeps.
local P = gg.people
local M = { P = P, K = P.K }

-- What `wear` puts on `p` and it takes off to sleep, its `hair` whole under it: a hat, a headband, glasses.
function M.doffed(p, wear, hair, tone)
    local first, top = #p.parts + 1, p.high + p.head
    wear()
    for i = first, #p.parts do p.parts[i] = p.parts[i]:bone("hat") end
    p.bones = { hat = { { 0, 0, top - 0.05 }, { 0, 0, top + 0.05 }, "head", without = "sleep" } }
    if hair then
        p:on_head(P.K.ramp(P.hairs[hair](false), tone, 0.15, 1), "hair")
        p.bones.hair = { { 0, 0, top - 0.05 }, { 0, 0, top + 0.05 }, "head", only = "sleep" }
    end
    return p
end

-- A quilt in `color` with patches of `trim` and its sheet turned down, from under the chin to past the feet. It's made
-- upright before the body, so it lies over a sleeper.
function M.quilt(p, color, trim)
    local h, belt = p.high, p.b.at.belt[3]
    local high, low, out = h - belt - 0.07, -belt - 0.36, { only = "sleep" }
    local function lay(shape) p:put("belt", shape:scaled(1 / h, { 0, 0, 0 }), out) end
    local tall, middle = high - 0.1 - low, (high - 0.1 + low) / 2
    lay(P.K.soft({ 0, -0.32, middle }, { 0.9, 0.3, tall }, 0.08):ramp(P.K.ramps[color][1], P.K.ramps[color][2], { -0.05, -0.55 }, "y"))
    local patches = {}
    for i = -1, 1 do table.insert(patches, P.K.block({ i * 0.26, -0.47, high - 0.36 - 0.26 * ((i + 1) % 2) }, { 0.22, 0.04, 0.22 }, 0.015)) end
    lay(gg.join(patches):paint(P.K.ramps[trim][2]))
    lay(P.K.soft({ 0, -0.34, high - 0.09 }, { 0.93, 0.31, 0.18 }, 0.07):paint(P.K.ramps.cream[2]))
    return p
end

-- The model of `p`, with `clips` alone.
function M.model(p, clips) return p:model({ bones = p.bones, clips = clips }) end
return M
