-- `gg.beasts`: toy beasts, big plain blocks on the bones of the ready bodies, beside `gg.people`. The gg-art skill's
-- `styles/people.md` says how, under Beasts. A beast is `B.beast(gg.quadruped{...}, step)`, then a line for each part.
--
-- What's on one bone is made of flat faces lit as round, by `facets` and `sides`, which costs a game little. Only what
-- bends is meshed on a grid, `step` metres fine.
local P, K = gg.people, gg.toys
local ramp = K.ramp
local B = { P = P, K = K }

local beast = {}
beast.__index = K.methods(beast, "a beast")

-- A beast of `body`, a ready one, bare. `step` is for a 3D game: how fine what bends is meshed, in metres.
function B.beast(body, step)
    if type(body) ~= "table" or not rawget(body, "bones") then error("a beast is made of a ready body, as B.beast(gg.quadruped{ height = 0.8 })") end
    return setmetatable({ b = body, step = step or false, parts = {}, size = 1, from = { 0, 0, 0 }, skull = false, front = false }, beast)
end

-- `shape` on `bone`, or bent by several, `soft` metres about each joint. With `true` for `soft`, it's a left one on a
-- left bone, and the right one is made too.
function beast.on(self, shape, bone, soft)
    if soft == true then
        table.insert(self.parts, shape:bone(bone):mirrored())
        return self
    end
    table.insert(self.parts, if type(bone) == "table" then shape:bone(bone, soft or 0.05) else shape:bone(bone))
    return self
end

-- Where bone `name` is, `along` it from 0 to 1.
function beast.at(self, name, along)
    local bone = K.named(self.b.bones, name, "bone")
    local a, b, t = bone[1], bone[2], along or 0
    return { a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t }
end

-- From here on the head is `size` metres tall, its chin's middle at `from`: half of that under the body's own head,
-- unless given. What `face` and `eyes` are given is in shares of `size`, as a person's head is: z = 1 is the crown.
-- A body with no head has its face on another `bone`.
function beast.head(self, size, from, bone)
    self.skull = bone or "head"
    local at = self:at(self.skull)
    self.size, self.from, self.front = size, from or { 0, at[2], at[3] - size / 2 }, false
    return self
end

-- `shape` on the head. The first is the head's own block, on which `eyes` lie.
function beast.face(self, shape, bone)
    if not self.skull then error("a face goes on a head: call `head(size)` before it") end
    self.front = self.front or shape
    return self:on(shape:scaled(self.size, { 0, 0, 0 }):moved(self.from), bone or self.skull)
end

-- A block with edges rounded in 3 facets: heads, muzzles, paws.
function B.block(at, size, round) return gg.box(at, size, round or math.min(size[1], size[2], size[3]) / 4, { facets = 3 }) end
-- A post of flat sides, lit as round. A head of 0 is a spike.
function B.post(a, b, foot, head, sides) return gg.cylinder(a, b, foot, head or foot, 0, { sides = sides or 8, shading = "smooth" }) end

-- A small head is meshed as coarse as the body, whose steps are as large as its eyes are deep: the last part put on, `thin` in
-- shares of the head, is meshed finer.
local function fine(self, thin)
    if self.size < 0.6 then self.parts[#self.parts] = self.parts[#self.parts]:step(thin * self.size / 2.5) end
end

-- Two plain black ovals and a glint each, on the head's block or at `y`. `glow` makes them lamps of that color instead.
-- `brow` is a ramp of heavy blocks over them, which `stern` tips.
function beast.eyes(self, how)
    how = K.settings(how, "x, y, z, size, glow, brow, stern", "eyes")
    local x, z, s = how.x or 0.22, how.z or 0.42, how.size or 1
    local y = how.y or (self.front or error("eyes lie on a head: put its block on by `face` before them")):touch({ x, -9, z }, { 0, 1, 0 })[2]
    local oval = function(at, size) return gg.ellipsoid(at, size) end
    if how.glow then
        local glow = K.hue(how.glow)
        self:face(oval({ x, y, z }, { 0.05 * s, 0.03, 0.065 * s }):paint(gg.mix(glow, "#ffffff", 0.2)):surface{ glow = 2.2, glow_color = glow }:mirrored())
        fine(self, 0.06)
    else
        self:face(oval({ x, y, z }, { 0.055 * s, 0.026, 0.078 * s }):paint(P.ink):mirrored())
        fine(self, 0.052)
        local glint = oval({ x - 0.014 * s, y - 0.02, z + 0.032 * s }, { 0.017 * s, 0.011, 0.021 * s }):paint("#ffffff")
        self:face(gg.apart({ glint, glint:moved({ -2 * x + 0.028 * s, 0, 0 }) }))
        fine(self, 0.022)
    end
    if how.brow then
        local brow = B.block({ 0, 0, 0 }, { 0.27 * s, 0.13, 0.09 }, 0.03):turned("y", -9 * (how.stern or 0)):moved({ x + 0.02, y + 0.015, z + 0.078 * s + 0.055 })
        self:face(ramp(brow, how.brow):mirrored())
    end
    return self
end

-- A pair of legs through `bones`, from the body to the foot, `thick` at top and bottom, dark where they meet the body.
-- The foot is a big block of its own, `paw` wide, deep and tall, in ramp `shoe`.
function beast.legs(self, bones, thick, color, paw, shoe)
    local points = {}
    for i, name in bones do
        local at = self:at(name)
        table.insert(points, { at[1], at[2], at[3], thick[1] + (thick[2] - thick[1]) * (i - 1) / (#bones - 1) })
    end
    -- A foot whose ankle is well up has a leg down to its toes.
    local a, toe = self:at(bones[#bones]), self:at(bones[#bones], 1)
    local long = a[3] > paw[3] * 1.5
    if long then
        table.insert(points, { toe[1], toe[2] + paw[2] * 0.12, paw[3] * 0.7, thick[2] })
        a = { toe[1], toe[2] + paw[2] * 0.2 }
    end
    local top, both = points[1][3], {}
    for _, name in bones do table.insert(both, name); table.insert(both, (string.gsub(name, "%.l", ".r"))) end
    self:on(ramp(gg.tube(points), color, top + thick[1] * 0.5, 0):mirrored(), both, thick[1] * 0.5)
    self:on(ramp(B.block({ a[1], a[2] - paw[2] * 0.22, paw[3] / 2 }, paw), shoe or color), bones[#bones], true)
    return self
end

-- `count` spikes in a row from `a` to `b`, `tall` and leaning back, on `bone`.
function beast.spikes(self, a, b, count, tall, color, bone)
    local all = {}
    for i = 0, count - 1 do
        local t = i / math.max(count - 1, 1)
        local size = tall * (0.75 + 0.25 * math.sin(math.pi * (0.2 + 0.6 * t)))
        local at = { a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t }
        table.insert(all, gg.cylinder({ at[1], at[2], at[3] - size * 0.4 }, { at[1], at[2] + size * 0.45, at[3] + size }, size * 0.42, 0, 0, { sides = 4 }))
    end
    local whole = all[1]
    for i = 2, #all do whole = whole + all[i] end
    return self:on(ramp(whole, color), bone)
end

-- The tail, `foot` metres thick at the body and `tip` at its end, whose last part is in ramp `tipped`, if any.
function beast.tail(self, color, foot, tip, tipped)
    local names, points = {}, {}
    while self.b.bones[`tail{#names + 1}`] do table.insert(names, `tail{#names + 1}`) end
    if #names == 0 then error("the body has no tail: give it one, as `tail = 1`") end
    for i, name in names do
        local at = self:at(name)
        table.insert(points, { at[1], at[2], at[3], foot + (tip - foot) * (i - 1) / #names })
    end
    local last = self:at(names[#names], 1)
    table.insert(points, { last[1], last[2], last[3], tip })
    local low, high = math.huge, -math.huge
    for _, at in points do low, high = math.min(low, at[3] - at[4]), math.max(high, at[3] + at[4]) end
    local shape = ramp(gg.tube(points), color, low, high)
    if tipped then shape = shape:spot(gg.sphere(last, tip * 1.5), K.named(K.ramps, tipped, "ramp")[2], tip * 0.2) end
    return self:on(shape, names, foot)
end

-- A crawler's legs, `thick` at the knee: each a post up and a spike down to the ground, which ends in ramp `tips`.
function beast.walkers(self, color, tips, thick)
    if not self.b.bones["leg1.l"] then error("`walkers` are a `gg.crawler`'s legs: another body's are `legs`") end
    local foot, head = K.named(K.ramps, tips, "ramp"), K.named(K.ramps, color, "ramp")
    local i = 1
    while self.b.bones[`leg{i}.l`] do
        local upper, lower = `leg{i}.l`, `shin{i}.l`
        local hip, knee, toe = self:at(upper), self:at(lower), self:at(lower, 1)
        local joint = B.block(knee, { thick * 2.3, thick * 2.3, thick * 2.3 }, thick * 0.8)
        self:on(ramp(B.post(hip, knee, thick * 0.85, thick, 6) + joint, color, hip[3] - thick * 2, knee[3] + thick), upper, true)
        self:on(B.post(knee, { toe[1], toe[2], 0 }, thick * 0.95, thick * 0.25, 6):ramp(foot[1], head[1], { 0, knee[3] * 0.7 }), lower, true)
        i += 1
    end
    return self
end

-- A crawler's two claws on their arms, `size` metres long: a fat palm, a finger, and a thumb that snaps.
function beast.claws(self, color, size)
    if not self.b.bones["claw.l"] then error("the body has no claws: give it some, as `claws = 1.5`") end
    local shoulder, elbow, wrist, tip = self:at("arm.l"), self:at("fore.l"), self:at("claw.l"), self:at("claw.l", 1)
    local thick = size * 0.16
    self:on(ramp(B.post(shoulder, elbow, thick, thick, 6) + B.block(elbow, { thick * 2.2, thick * 2.2, thick * 2.2 }), color), "arm.l", true)
    self:on(ramp(B.post(elbow, wrist, thick * 0.9, thick * 0.9, 6), color), "fore.l", true)
    -- Seen from above, its points forward. It lies along the bone.
    local out = -math.deg(math.atan2(tip[1] - wrist[1], wrist[2] - tip[2]))
    local function part(points, tall, bone)
        local shape = gg.slab({ 0, 0, 0 }, points, tall, { axis = "z", bevel = tall * 0.22 }):scaled(size, { 0, 0, 0 })
        self:on(ramp(shape:turned("z", -out):moved(wrist), color), bone, true)
    end
    part({ { -0.1, 0.06 }, { 0.12, 0.06 }, { 0.32, -0.16 }, { 0.34, -0.5 }, { 0.22, -0.8 }, { 0.02, -1 }, { 0.06, -0.66 }, { -0.04, -0.46 }, { -0.24, -0.36 }, { -0.24, -0.12 } }, 0.4, "claw.l")
    part({ { -0.26, -0.3 }, { -0.06, -0.42 }, { -0.1, -0.66 }, { -0.04, -0.9 }, { -0.24, -0.76 }, { -0.33, -0.5 } }, 0.32, "thumb.l")
    return self
end

-- The clips in which a flyer's wings are shut.
local SHUT = { "idle", "walk" }

-- A flyer's wings in ramp `color`, lighter toward their edge, in ramp `edge`: a fat sail on each of an arm's three bones, its
-- foot in feathers or, with `skin`, scalloped. `deep` is how far back they reach. As it stands or walks, a shut one lies
-- on its side instead, `out` from its middle, the trunk's half width. All in metres.
function beast.wings(self, color, how)
    how = K.settings(how, "deep, edge, skin, out", "wings")
    local bones = self.b.bones
    if not bones["wing3.l"] then error("`wings` go on a `gg.flyer`") end
    -- One without legs never stands, so its wings never shut.
    local shuts = self.b.measures.set.legs > 0
    local a, b, c, d = self:at("wing1.l"), self:at("wing1.l", 1), self:at("wing2.l", 1), self:at("wing3.l", 1)
    local deep = how.deep or self.b.measures.chord
    local thick = deep * 0.14
    local from, to = K.named(K.ramps, color, "ramp"), K.named(K.ramps, how.edge or color, "ramp")
    -- A panel from `p` to `q` along the arm, `near` and `far` deep there, its foot in `count` feathers.
    local function panel(p, q, near, far, count, z, n)
        local points = { { p[1] - deep * 0.1, p[2] - deep * 0.08 }, { q[1] + deep * 0.05, q[2] - deep * 0.08 } }
        local function foot(t, by) return { p[1] + (q[1] - p[1]) * t, p[2] + (q[2] - p[2]) * t + (near + (far - near) * t) * by } end
        for i = count, 1, -1 do
            local s, t = (i - 1) / count, i / count
            -- A feather's end is cut round, and skin hangs from finger to finger.
            for _, at in if how.skin then { { t, 1 }, { (s + t) / 2, 0.82 } } else { { t, 0.84 }, { t - 0.2 / count, 1 }, { s + 0.2 / count, 1 }, { s, 0.84 } } do
                table.insert(points, foot(at[1], at[2]))
            end
        end
        if how.skin then table.insert(points, foot(0, 1)) end
        local sail = gg.slab({ 0, 0, a[3] + z }, points, thick, { axis = "z", bevel = thick * 0.3 })
        for _, side in { "l", "r" } do
            local held = bones[`wing{n}.{side}`]
            bones[`sail{n}.{side}`] = { held[1], held[2], `wing{n}.{side}`, without = if shuts then SHUT else nil }
        end
        self:on(sail:ramp(from[1], to[2], { p[2], p[2] + math.max(near, far) }, "y"), `sail{n}.l`, true)
    end
    panel(a, b, deep * 0.8, deep * 0.9, 2, 0, 1)
    panel(b, c, deep * 0.9, deep, 2, -thick * 0.5, 2)
    panel(c, d, deep, deep * 0.35, 3, -thick, 3)
    if not shuts then return self end
    -- Shut, it's one fat leaf down the trunk's side, its long feathers a step behind the short ones.
    local m = self.b.measures
    local long, out = m.long * 1.75, how.out or m.thick * 1.05
    for _, side in { "l", "r" } do
        local x = if side == "l" then out else -out
        bones[`shut.{side}`] = { { x, a[2], a[3] }, { x, a[2], a[3] - long }, "chest", only = SHUT }
    end
    local function leaf(points, x, foot, head)
        local shape = gg.slab({ 0, 0, 0 }, points, 0.13, { axis = "x", bevel = 0.035 }):moved({ x, 0, 0 }):ramp(foot, head, { -1, 0.1 })
        shape = shape:scaled(long, { 0, 0, 0 }):turned("y", -5):turned("x", 90 - m.set.upright)
        self:on(shape:moved({ out, a[2] + long * 0.08, a[3] }), "shut.l", true)
    end
    leaf({ { -0.12, 0 }, { 0.16, 0 }, { 0.26, -0.3 }, { 0.27, -0.72 }, { 0.22, -1 }, { 0.12, -1.02 }, { 0.08, -0.86 }, { 0, -0.88 }, { -0.05, -0.72 }, { -0.13, -0.7 }, { -0.2, -0.4 } }, 0, from[1], from[2])
    leaf({ { -0.12, 0.1 }, { 0.08, 0.12 }, { 0.2, 0 }, { 0.26, -0.24 }, { 0.2, -0.5 }, { 0.1, -0.54 }, { 0, -0.48 }, { -0.12, -0.5 }, { -0.23, -0.34 }, { -0.24, -0.1 } }, 0.06, to[1], to[2])
    return self
end

-- The model, once it's built. `more` may add `clips` of its own.
function beast.model(self, more)
    local made = { body = self.b, parts = self.parts, step = self.step or nil }
    for name, value in more or {} do made[name] = value end
    return made
end

for name, takes in {
    on = "shape, bone, soft?", at = "bone, along?", head = "size, from?, bone?", face = "shape, bone?", eyes = "how",
    legs = "bones, thick, color, paw, shoe?", spikes = "a, b, count, tall, color, bone", tail = "color, foot, tip, tipped?",
    walkers = "color, tips, thick", claws = "color, size", wings = "color, how?",
} do beast[name] = K.takes(name, takes, beast[name], true) end
B.block = K.takes("block", "at, size, round?", B.block)
B.post = K.takes("post", "a, b, foot, head?, sides?", B.post)

return K.strict(B, "gg.beasts")
