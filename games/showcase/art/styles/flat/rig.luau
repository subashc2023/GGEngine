-- Bones for a flat drawing: a character of `gg.flat` layers seen from the side, facing right.
--
-- Bones turn in the picture's plane, so each layer stays at its own depth. Places are pixels, as
-- the shapes' are, and a positive turn is clockwise, in degrees.
local flat = gg.flat
local rig = {}

-- `x` pixels right and `z` up, as a place of the model `under` layers from the front. A bone that
-- stretches does it about its start, so one near its own layers keeps them there.
local function place(x: number, z: number, under: number?)
    return { x / flat.tile, -(under or 0) * 2.8 / flat.tile, z / flat.tile }
end

-- Draws with `draw(art)` and gives every layer it lays the bone `name`, or bends them by a list of bones.
function rig.on(art, name, draw, soft: number?)
    local before = #art.parts
    draw(art)
    for at = before + 1, #art.parts do
        art.parts[at] = art.parts[at]:bone(name, if soft then soft / flat.tile else nil)
    end
end

-- A bone from one place to another, `under` layers deep.
function rig.bone(x0, z0, x1, z1, parent: string?, under: number?)
    return { place(x0, z0, under), place(x1, z1, under), parent }
end

-- A pose of a bone: turned clockwise, moved in pixels, stretched along itself.
function rig.pose(turn: number?, x: number?, z: number?, stretch: number?)
    return { turn = { 0, turn or 0, 0 }, move = place(x or 0, z or 0), stretch = stretch or 1 }
end

-- A leg's end put at a place, its knee to the front.
function rig.reach(x: number, z: number)
    return { to = place(x, z), bend = { 1, 0, 0 } }
end

-- A foot or a hand held at a slant whatever its limb does: its toe `down` degrees from level.
function rig.level(down: number)
    return { aim = { math.cos(math.rad(down)), 0, -math.sin(math.rad(down)) } }
end

-- A clip whose pose at each of `count` even times is `draw(t)`, a table by bone, t from 0 to 1.
function rig.clip(seconds: number, count: number, loops: boolean, draw, speed: number?)
    local poses = {}
    for at = 0, count - (if loops then 1 else 0) do
        local t = at / count
        local pose = draw(t)
        pose[1] = t
        poses[at + 1] = pose
    end
    return { seconds = seconds, poses = poses, loops = loops, eases = false, speed = speed }
end

-- A value that goes through `{time, value}` places, slowing into each. It holds the last.
function rig.keys(t: number, places)
    local before = places[1]
    if t <= before[1] then return before[2] end
    for _, after in places do
        if t <= after[1] then
            local share = (t - before[1]) / math.max(after[1] - before[1], 1e-6)
            share = share * share * (3 - 2 * share)
            return before[2] + (after[2] - before[2]) * share
        end
        before = after
    end
    return before[2]
end

-- The place at `t` on a round through `{time, x, z, down}` places, which goes evenly from each to the next.
function rig.path(t: number, places)
    t = t % 1
    for at, from in places do
        local to = places[at % #places + 1]
        local ends = if at == #places then to[1] + 1 else to[1]
        if t >= from[1] and t < ends then
            local share = (t - from[1]) / (ends - from[1])
            local function between(n)
                return from[n] + (to[n] - from[n]) * share
            end
            return between(2), between(3), between(4)
        end
    end
    return places[1][2], places[1][3], places[1][4]
end

return rig
