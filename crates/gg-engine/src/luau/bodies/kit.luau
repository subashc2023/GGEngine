-- What the bodies share: how their settings are read, the places things go on them, how legs step
-- and how poses are written.
--
-- A body is a table: its parts as shapes, `at` its places, `bones` and `clips`. Angles are degrees.
-- `fail` stops with an error at the artist's own line.
local fail = ...
local kit = { fail = fail }

local sin = function(degrees) return math.sin(math.rad(degrees)) end
local cos = function(degrees) return math.cos(math.rad(degrees)) end
kit.sin, kit.cos = sin, cos

local function mix(a, b, share) return a + (b - a) * share end
kit.mix = mix

-- Smoothly from 0 at `from` to 1 at `to`.
local function smooth(from, to, value)
    local t = math.clamp((value - from) / (to - from), 0, 1)
    return t * t * (3 - 2 * t)
end
kit.smooth = smooth

local function add(a, b) return { a[1] + b[1], a[2] + b[2], a[3] + b[3] } end
local function sub(a, b) return { a[1] - b[1], a[2] - b[2], a[3] - b[3] } end
local function times(a, by) return { a[1] * by, a[2] * by, a[3] * by } end
local function dot(a, b) return a[1] * b[1] + a[2] * b[2] + a[3] * b[3] end
local function long(a) return math.sqrt(dot(a, a)) end
kit.add, kit.sub, kit.times, kit.long = add, sub, times, long
function kit.mix3(a, b, share) return add(a, times(sub(b, a), share)) end

-- `v` turned as a pose's `turn` does: about x, then y, then z.
local function turned(v, turn)
    local x, y, z = v[1], v[2], v[3]
    local s, c = sin(turn[1]), cos(turn[1])
    y, z = y * c - z * s, y * s + z * c
    s, c = sin(turn[2]), cos(turn[2])
    x, z = x * c + z * s, z * c - x * s
    s, c = sin(turn[3]), cos(turn[3])
    return { x * c - y * s, x * s + y * c, z }
end
kit.turned = turned

-- The way a limb that hangs down points once swung `forward` and then `out` to the left.
function kit.way(forward, out)
    return { sin(out), -sin(forward) * cos(out), -cos(forward) * cos(out) }
end

local function cross(a, b)
    return { a[2] * b[3] - a[3] * b[2], a[3] * b[1] - a[1] * b[3], a[1] * b[2] - a[2] * b[1] }
end

-- The turning that takes the model's left to `a` and its back near `b`: where its three axes go.
function kit.frame(a, b)
    a = times(a, 1 / long(a))
    b = sub(b, times(a, dot(a, b)))
    b = times(b, 1 / long(b))
    return { a, b, cross(a, b) }
end

-- The `turn` of a pose that takes a bone from a parent turned as `from`, a frame, to `to`.
function kit.turn(from, to)
    local cell = function(row, column) return dot(from[row], to[column]) end
    return {
        math.deg(math.atan2(cell(3, 2), cell(3, 3))), math.deg(math.asin(math.clamp(-cell(3, 1), -1, 1))),
        math.deg(math.atan2(cell(2, 1), cell(1, 1))),
    }
end
kit.straight = { { 1, 0, 0 }, { 0, 1, 0 }, { 0, 0, 1 } }

-- The `turn` in the model of a foot whose body is turned by `tilt`, itself down by `pitch`.
function kit.along(tilt, pitch)
    local to = {}
    for i, axis in kit.straight do to[i] = turned(turned(axis, { pitch, 0, 0 }), tilt) end
    return kit.turn(kit.straight, to)
end

-- Where the joint of a limb from `start` goes for its end to be at `to`, bent toward `bend`, and
-- where its end then is: nearer, if it can't reach.
function kit.joint(start, to, upper, lower, bend)
    local reach = sub(to, start)
    local far = math.clamp(long(reach), math.abs(upper - lower) + 1e-4, (upper + lower) * 0.999)
    local along = times(reach, 1 / math.max(long(reach), 1e-6))
    local side = sub(bend, times(along, dot(bend, along)))
    side = times(side, 1 / math.max(long(side), 1e-6))
    local forth = (upper * upper - lower * lower + far * far) / (2 * far)
    local up = math.sqrt(math.max(upper * upper - forth * forth, 0))
    return add(start, add(times(along, forth), times(side, up))), add(start, times(along, far))
end

-- How far a limb `reach` long, from `start`, must come down for its end to be at `to`.
function kit.short(start, to, reach)
    local out, back = to[1] - start[1], to[2] - start[2]
    return math.max(start[3] - to[3] - math.sqrt(math.max(reach * reach - out * out - back * back, 0)), 0)
end

-- A gait's speed and stride: at `speed` if the artist gave one, else at `usual`, in strides of `stride`
-- that take `least` seconds or more, as a small body's would be too quick to see. A faster one takes
-- longer strides too, up to `most` times as long.
function kit.pace(speed, usual, stride, least, most)
    usual = math.min(usual, stride / least)
    if speed <= 0 then return usual, stride end
    return speed, stride * math.min(math.sqrt(speed / usual), most or 1.25)
end

local function names(of)
    local all = {}
    for name in of do table.insert(all, name) end
    table.sort(all)
    return table.concat(all, ", ")
end

-- The settings `given` to `gg.<called>`, those it leaves out as `known` says: each its usual value,
-- then its least and most, or the words it may be. `alike` has other usual values by a name to be
-- `like`.
function kit.settings(called, given, known, alike)
    if given ~= nil and type(given) ~= "table" then
        fail(`{called} takes a table, as gg.{called}\{ height = 1.2 }`)
    end
    local all = {}
    for name, about in known do all[name] = about[1] end
    local like = given and given.like
    if like ~= nil then
        if not alike[like] then fail(`{called} is like one of {names(alike)}, not {like}`) end
        for name, value in alike[like] do all[name] = value end
    end
    for name, value in given or {} do
        if name == "like" then continue end
        local about = known[name]
        if not about then fail(`{called} has no \`{name}\`: it takes like, {names(known)}`) end
        local words = type(about[2]) == "table" and about[2]
        if words then
            if not table.find(words, value) then
                fail(`{called}'s {name} is one of {table.concat(words, ", ")}, not {value}`)
            end
        elseif type(value) ~= "number" or not (value >= about[2] and value <= about[3]) then
            fail(`{called}'s {name} is from {about[2]} to {about[3]}, not {value}`)
        end
        all[name] = value
    end
    return all
end

-- A body of `made`, whose fields are:
--
-- - `parts`: shapes by name, both sides of each.
-- - `places`: by name, where each is `at`, how `wide` the part there is from its middle, the `bone`
--   that carries it, and `held` where a thing's up points forward.
-- - `whole`: the parts its skin is made of, and `melts`, how softly some melt into the others.
-- - `groups`: names for several parts. `limbs`: the lists of parts that touch the rest of it, or each
--   other across its middle, only as it stands. `clad`: the parts and `melts` clothes go over, if not its own.
-- - `ridge`: the line down its back that spines stand on: its `points`, from the head to the tail, the
--   way `out` of it, and the `bones` along it.
-- - `bones` and `clips`, and `methods` of its own.
local methods = {}

-- `place`'s bone and more, or an error that names those there are.
local function place_of(body, place)
    local found = body.places[place]
    if not found then fail(`the body has no place "{place}": it has {names(body.places)}`) end
    return found
end

-- `shape`, made at the origin, put at `place` and carried by its bone.
--
-- `shows` may name the clips it shows in, `{ only = "dig" }`, or doesn't, `{ without = "sleep" }`. It then
-- has a bone of its own there.
function methods.on(body, place, shape, shows)
    local held = place_of(body, place)
    if type(shape) ~= "userdata" then fail("`on` takes a place, then a shape made at the origin") end
    if held.held then shape = shape:turned("x", 90) end
    if held.turn then shape = shape:turned("y", held.turn) end
    local at, bone = body.at[place], held.bone
    if shows ~= nil then
        if type(shows) ~= "table" then fail(`what's on "{place}" shows \{ only = "dig" } or \{ without = "sleep" }`) end
        for name in shows do
            if name ~= "only" and name ~= "without" then
                fail(`what's on "{place}" shows \{ only = "dig" } or \{ without = "sleep" }: it has no {name}`)
            end
        end
        local count = 1
        while body.bones[`{place}+{count}`] do count += 1 end
        bone = `{place}+{count}`
        local long = body.high * 0.1
        body.bones[bone] = { at, add(at, { 0, if held.held then -long else 0, if held.held then 0 else long }), held.bone, only = shows.only, without = shows.without }
    end
    return shape:moved(at):bone(bone)
end

-- Like `on`, for a shape made for a part 1 m from its middle to its side: it's sized to this body's.
function methods.fit(body, place, shape, shows)
    local wide = place_of(body, place).wide
    if type(shape) ~= "userdata" then fail("`fit` takes a place, then a shape made at the origin") end
    return methods.on(body, place, shape:scaled(wide), shows)
end

-- The parts named, melted together, or of `clad` what clothes go over. A group's name stands for its
-- parts.
local function melted(body, parts, clad)
    local list = {}
    for _, name in parts do
        for _, name in body.groups[name] or { name } do
            local part = body.parts[name]
            if not part then
                fail(`the body has no part "{name}": it has {names(body.groups)}, {names(body.parts)}`)
            end
            if not table.find(list, name) then table.insert(list, name) end
        end
    end
    -- In the body's own order, so that what's joined is next to what it's joined to.
    local whole
    table.sort(list, function(a, b)
        local a_at, b_at = table.find(body.whole, a) or 99, table.find(body.whole, b) or 99
        return a_at < b_at or a_at == b_at and a < b
    end)
    for _, name in list do
        local part = (clad and clad.parts or body.parts)[name]
        whole = if whole then whole:blend(part, (clad or body).melts[name] or body.melt * 0.6) else part
    end
    return whole
end

-- What of `list` is a limb's of `body`, a list a limb, and the rest of it before them.
local function limbs_of(body, list)
    local rest, limbs = {}, {}
    for at, limb in rawget(body, "limbs") or {} do limbs[at] = { parts = {}, across = limb.across } end
    for _, name in list do
        local own = rest
        for at, limb in rawget(body, "limbs") or {} do
            if table.find(limb, name) then own = limbs[at].parts end
        end
        table.insert(own, name)
    end
    return rest, limbs
end

-- The parts named, `thick` metres larger, as clothes over them are.
--
-- Limbs are apart from the rest, a surface each: a sleeve that touches the side at rest would tear
-- from it as the arm lifts, and trouser legs from each other as it walks.
function methods.cover(body, parts, thick)
    if type(parts) == "string" then parts = { parts } end
    if type(parts) ~= "table" or #parts == 0 then
        fail(`cover takes the parts it covers, as cover(\{"chest", "upper"}, 0.02)`)
    end
    local list = {}
    for _, name in parts do
        for _, name in body.groups[name] or { name } do table.insert(list, name) end
    end
    local over = function(parts) return melted(body, parts, rawget(body, "clad")):grown(thick or body.melt * 0.4) end
    local rest, limbs = limbs_of(body, list)
    local pieces = if #rest > 0 then { over(rest) } else {}
    for _, limb in limbs do
        if #limb.parts == 0 then continue end
        local both = over(limb.parts)
        if limb.across then
            -- A hair short of the middle, where each side's own bones are the nearest.
            for _, side in { 1, -1 } do
                table.insert(pieces, both:meet(gg.box({ (50 + body.high * 0.001) * side, 0, 0 }, { 100, 100, 100 })))
            end
        else
            table.insert(pieces, both)
        end
    end
    local cover = if #pieces > 1 then gg.apart(pieces) else pieces[1]
    -- Soles stay on the ground, a hair under the skin's, which would show through them.
    return if cover:bounds()[3] < 0 and body.at_ground then cover:above(-body.high * 0.004) else cover
end

-- Bones by the name of what hangs, `name1` on, through `points` from the one at `from` of `bone`.
function kit.hang(body, name, bone, points, loose)
    local names = {}
    if type(name) ~= "string" then fail("what hangs takes a name, for its bones") end
    if body.bones[name .. 1] then fail(`the body has a "{name}" already: give this another name`) end
    for i = 1, #points - 1 do
        names[i] = name .. i
        body.bones[names[i]] = {
            { points[i][1], points[i][2], points[i][3] }, { points[i + 1][1], points[i + 1][2], points[i + 1][3] }, if i == 1 then bone else names[i - 1],
            -- Looser toward its end.
            loose = math.clamp(loose * (0.7 + 0.5 * (i - 1) / math.max(#points - 2, 1)), 0.02, 1),
        }
    end
    return names
end

-- A band round the body at `place`, `wide` along it and `thick` over it: a belt, a collar, a strap, a cuff.
function methods.band(body, place, wide, thick)
    local held = place_of(body, place)
    if not held.round then
        local all = {}
        for name, about in body.places do if about.round then all[name] = true end end
        fail(`a band goes round {names(all)}, not "{place}"`)
    end
    if type(wide) ~= "number" or wide <= 0 then fail("band takes a place, how wide it is and how thick, as band(\"belt\", 0.06, 0.02)") end
    -- Square to the way the body goes there.
    local way = held.along or { 0, 0, 1 }
    local over = math.deg(math.acos(math.clamp(way[3] / long(way), -1, 1)))
    local reach = body.at[place]
    local far = 4 * held.wide
    local slice = gg.box({ 0, 0, 0 }, { far * 2, far * 2, wide }, math.min(wide, far) * 0.2)
    local side = { -way[2], way[1] }
    if over > 0.1 then
        -- Only front to back, as every body lies.
        slice = if math.abs(way[1]) < 1e-3 then slice:turned("x", if way[2] < 0 then over else -over)
            else slice:turned("y", over):turned("z", math.deg(math.atan2(way[2], way[1])))
    end
    return melted(body, held.round, rawget(body, "clad")):grown(thick or body.melt * 0.4):meet(slice:moved(reach), body.melt * 0.1)
end

-- `count` of `shape`, made standing at the origin, in a row down its back, on its skin and carried by the
-- bones there. `how` may say where it goes `from` and `to`, 0 at the head and 1 at the tail's end, and
-- how `small` those at the ends are, 1 for all alike.
function methods.spines(body, count, shape, how)
    local ridge = rawget(body, "ridge")
    if not ridge then fail("this body has no back for spines") end
    if type(count) ~= "number" or count < 1 or type(shape) ~= "userdata" then
        fail("spines takes how many, then a shape made standing at the origin")
    end
    how = how or {}
    for name in how do
        if name ~= "from" and name ~= "to" and name ~= "small" then
            fail(`spines goes \{ from = 0.1, to = 0.9, small = 0.45 }: it has no {name}`)
        end
    end
    local from, to, small = how.from or 0.1, how.to or 0.9, how.small or 0.45
    local points, lengths, whole = ridge.points, {}, 0
    for i = 1, #points - 1 do
        lengths[i] = long(sub(points[i + 1], points[i]))
        whole += lengths[i]
    end
    local all
    for i = 0, count - 1 do
        local share = if count == 1 then 0.5 else i / (count - 1)
        local left = mix(from, to, share) * whole
        local at = 1
        while at < #lengths and left > lengths[at] do left -= lengths[at]; at += 1 end
        local a, b = points[at], points[at + 1]
        local place = add(a, times(sub(b, a), math.clamp(left / lengths[at], 0, 1)))
        local out = ridge.out
        local high = body.high * 3
        place = body.skin:touch(add(place, times(out, high)), times(out, -1))
        local size = mix(small, 1, sin(180 * share))
        -- It stands square to the back, which slopes there.
        local way = sub(b, a)
        local slope = if out[3] > 0.5 then math.deg(math.atan2(way[3], way[2])) else math.deg(math.atan2(-way[2], -way[3])) - 90
        local one = shape:scaled(size):turned("x", slope):moved(place)
        all = if all then all + one else one
    end
    return all:bone(ridge.bones, body.high * 0.01)
end

-- A plume, a braid, a tail or a chain hung at `place` from its bone, that swings by itself: a curve
-- through `points`, each a place from there and a radius, and `loose` from 0, stiff, to 1, limp.
function methods.strand(body, place, name, points, loose)
    local held = place_of(body, place)
    if type(points) ~= "table" or #points < 2 then
        fail("strand takes a place, a name and 2 points or more, as { {0, 0, 0, 0.05}, {0, 0.2, 0.1, 0.02} }")
    end
    local at, through = body.at[place], {}
    for i, point in points do
        if type(point) ~= "table" or #point ~= 4 then fail(`strand's point {i} is a place and a radius, as \{0, 0.2, 0.1, 0.03}`) end
        through[i] = { at[1] + point[1], at[2] + point[2], at[3] + point[3], point[4] }
    end
    local bones = kit.hang(body, name, held.bone, through, loose or 0.4)
    return gg.tube(through):bone(bones, long(sub(through[2], through[1])) * 0.35)
end

function kit.body(made)
    made.at, made.radius = {}, {}
    for name, place in made.places do
        made.at[name], made.radius[name] = place.at, place.wide
    end
    made.skin = melted(made, made.whole)
    local low, high = made.skin:bounds()
    made.high = math.max(high[1] - low[1], high[2] - low[2], high[3] - low[3])
    -- A box round a shape isn't cut with it, so it may reach a little lower.
    made.at_ground = low[3] > -made.high * 0.1
    for name, part in made.parts do made[name] = part end
    for name, method in methods do made[name] = method end
    local more = made.methods or {}
    for name, method in more do made[name] = method end
    for _, held in { { made.at, "place" }, { made.radius, "place" } } do
        setmetatable(held[1], {
            __index = function(_, name) fail(`the body has no {held[2]} "{name}": it has {names(made.places)}`) end,
        })
    end
    return setmetatable(made, {
        __index = function(_, name)
            fail(`the body has no \`{name}\`: it has skin, its parts {names(made.parts)}, and at, radius, `
                .. "bones, clips, on, fit, cover, band, strand, spines" .. (if next(more) then ` and {names(more)}` else ""))
        end,
    })
end

-- Both sides of a table of the left's `.l` bones.
function kit.sides(bones)
    local both = {}
    for name, bone in bones do
        both[name] = bone
        if string.sub(name, -2) == ".l" then
            local across = function(at) return { -at[1], at[2], at[3] } end
            local parent = bone[3]
            if parent then parent = string.gsub(parent, "%.l$", ".r") end
            both[string.sub(name, 1, -3) .. ".r"] = { across(bone[1]), across(bone[2]), parent, loose = bone.loose }
        end
    end
    return both
end

-- A foot through a stride, at `phase` of it from 0 as it lands.
--
-- `step` has the `stride` in metres, the share of it `planted`, how high it's `lifted`, how far in
-- degrees its toes point up as it `lands` and down as it `leaves`, and where its `heel` and `ball`
-- are from its ankle: metres back and front of it, and the ankle's height.
--
-- Returns the ankle's place, back from where it is at rest and up from there, and the foot's pitch,
-- its toes down. On the ground, it goes back evenly, and rolls from its heel to its ball.
function kit.step(phase, step)
    phase = phase % 1
    local planted, stride = step.planted, step.stride
    local rolls = function(back, pitch)
        -- About the ball with the heel up, or the heel with the toes up.
        local pivot = if pitch > 0 then -step.ball else step.heel
        local spot = turned({ 0, -pivot, step.ankle }, { pitch, 0, 0 })
        return back + pivot + spot[2], spot[3] - step.ankle
    end
    local lands, leaves = -(step.lands or 0), step.leaves or 0
    if phase < planted then
        local pitch = lands * (1 - smooth(0, planted * 0.25, phase))
            + leaves * smooth(planted * 0.55, planted * 1.02, phase)
        local back, up = rolls(stride * (phase - planted / 2), pitch)
        return back, up, pitch
    end
    -- In the air it leaves and lands at the ground's own speed.
    local t = (phase - planted) / (1 - planted)
    local from, up_from = rolls(stride * planted / 2, leaves)
    local to, up_to = rolls(-stride * planted / 2, lands)
    local speed = stride * (1 - planted) * 0.6
    local t2, t3 = t * t, t * t * t
    local back = from * (2 * t3 - 3 * t2 + 1) + speed * (t3 - 2 * t2 + t) + to * (3 * t2 - 2 * t3) + speed * (t3 - t2)
    local rise = math.sin(math.pi * t ^ 0.8)
    local up = mix(up_from, up_to, smooth(0, 1, t)) + step.lifted * rise
    local pitch = mix(leaves * (1 + 0.35 * math.sin(math.pi * math.min(t * 2.2, 1))), lands, smooth(0.1, 0.85, t))
    return back, up, pitch
end

-- `poses`, at times in seconds of a clip that lasts `seconds`, as shares of it. Each bone's are as late as
-- `trails` says by its name less its side and number, in seconds: what leads a motion goes first and what's
-- loose last. In what `loops`, times go round. Else its first and last poses stay whole.
function kit.trailing(seconds, poses, loops, trails)
    local all = {}
    for _, pose in poses do
        local time = pose[1]
        local ends = not loops and (time == 0 or time == seconds)
        local parts = {}
        for bone, stands in pose do
            if bone == 1 then continue end
            local late = if ends then 0 else trails[string.match(bone, "^%a+")] or 0
            if not parts[late] then
                -- Never past the poses at its ends.
                local when = if loops then (time + late) % seconds else time + math.clamp(late, -time / 2, (seconds - time) / 2)
                parts[late] = { when / seconds }
                table.insert(all, parts[late])
            end
            parts[late][bone] = stands
        end
    end
    return all
end

-- A clip of `count` poses evenly through it, each what `pose` gives for its time from 0 to 1.
function kit.round(seconds, speed, count, pose)
    local poses = {}
    for at = 0, count - 1 do
        local t = at / count
        local held = pose(t)
        held[1] = t
        table.insert(poses, held)
    end
    return { seconds = seconds, speed = speed, poses = poses }
end

-- `a` some `share` of the way to `b`: numbers, or tables of them, such as two poses. What only one has is as it is there.
local function between(a, b, share)
    if type(a) ~= "table" or type(b) ~= "table" then
        if type(a) == "number" and type(b) == "number" then return mix(a, b, share) end
        return if share < 0.5 then a else b
    end
    local made = {}
    for key, value in a do made[key] = if b[key] == nil then value else between(value, b[key], share) end
    for key, value in b do if a[key] == nil then made[key] = value end end
    return made
end

-- `gg.motion`: what a file writes clips of its own by, on any body. The gg-model skill's `bodies.md` says how.
kit.motion = setmetatable({
    sin = sin, cos = cos, smooth = smooth, mix = between, turned = turned, way = kit.way, step = kit.step,
    -- `pose` with `more` over it.
    with = function(pose, more)
        local made = table.clone(pose)
        for name, value in more do made[name] = value end
        return made
    end,
    -- The ways a limb's two bones point for its end to be at `to`, or as near as it reaches, from `start`.
    reach = function(start, to, upper, lower, bend)
        local joint, tip = kit.joint({ 0, 0, 0 }, sub(to, start), upper, lower, bend)
        return joint, sub(tip, joint)
    end,
    round = kit.round,
}, { __index = function(_, name) fail(`gg.motion has no \`{name}\`: it has sin, cos, smooth, mix, with, turned, way, reach, step, round`) end })

return kit
