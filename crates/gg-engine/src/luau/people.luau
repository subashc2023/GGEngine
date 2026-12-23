-- `gg.people`: toy people on `gg.biped`'s bones, and the hair, clothes and things that make one somebody. The gg-art
-- skill's `styles/people.md` says when to use each. A person is `P.person{...}`, then a line for each thing worn.
--
-- Shapes for the head are made in head units: the chin's middle is the origin and the crown is at z = 1. Shapes for
-- the body are in body units: the ground is z = 0 and the chin z = 1. So one hat fits every head, and one tunic
-- every body. A color is a ramp's name, of `gg.toys`.
--
-- Where `hair`, `beard`, `hat` and `hold` take a name, they also take a function of your own that makes one.
local K = gg.toys
local P = { K = K }

P.ink = "#1a1c24"

local ramp = K.ramp
-- What `name` is of `all`, or `name` itself if it's a function of the artist's.
local function kind(all, name, what) return if type(name) == "function" then name else K.named(all, name, what) end
-- What a hat's or a thing's function made, as a list: one of the artist's may give one shape alone.
local function several(made) return if type(made) == "table" then made else { made } end
local function mix(a, b, t) return a + (b - a) * t end

-- A line of `from` to `to` cut into a round post, with a slight taper: limbs and handles.
local function post(from, to, foot, head, rounded) return gg.cylinder(from, to, foot, head, rounded or math.min(foot, head) * 0.35) end

------------------------------------------------------------------------------------------------ The head

-- What a head is unless it's told: nearly a cube, its crown a dome, its jaw drawn in and its face flat. `like` names one of
-- `P.heads`. `wide`, `deep` and `tall` are times the usual, and so is `jaw`, how broad the chin is. `square` goes from -1, a
-- ball, to 1, a block.
local HEAD = { wide = 1, deep = 1, tall = 1, jaw = 1, square = 0 }
P.heads = {
    toy = {},
    round = { square = -0.9, wide = 1.03, jaw = 0.95 },
    square = { square = 1, wide = 1.02, jaw = 1.12 },
    long = { wide = 0.82, deep = 0.94, tall = 1.1, jaw = 0.72 },
    heart = { jaw = 0.55, wide = 1.04 },
    broad = { wide = 1.16, deep = 1.04, tall = 0.9, jaw = 1.14 },
}
local function headed(how)
    local hard, soft = math.max(how.square, 0), math.max(-how.square, 0)
    local dome = 1 + 0.6 * hard - 0.17 * soft
    local made = gg.box({ 0, 0, 0.56 }, { 0.95, 0.79, 0.83 }, 0.2 - 0.12 * hard + 0.14 * soft):meet(gg.ellipsoid({ 0, -0.03, 0.42 }, { 0.68 * dome, 0.55 * dome, 0.58 * dome }), 0.08)
    made = made:blend(gg.box({ 0, -0.03, 0.25 }, { (0.8 + 0.12 * hard) * math.max(how.jaw, 1), 0.72, 0.48 }, 0.13 - 0.05 * hard), 0.12)
    if how.jaw < 1 then
        -- Cheeks that draw in to the chin.
        local chin = 0.34 * how.jaw
        made = made:meet(gg.slab({ 0, 0, 0 }, { { -0.62, 1.3 }, { -0.62, 0.62 }, { -chin, -0.06 }, { chin, -0.06 }, { 0.62, 0.62 }, { 0.62, 1.3 } }, 3), 0.12)
    end
    if how.wide == 1 and how.deep == 1 and how.tall == 1 then return made end
    return made:scaled({ how.wide, how.deep, how.tall }, { 0, 0, 0 })
end

-- The head that hair, beards and hats are made round: the usual one, or, as a person's own are made, that person's, sized to
-- the usual one's width, depth and height. What's made for one so fits every other.
P.skull = headed(HEAD)
local USUAL = P.skull
-- How far forward the face is at `x`, `z`.
local function face(x, z) return P.skull:touch({ x, -3, z }, { 0, 1, 0 })[2] end
P.face = face
-- How wide, deep and tall a skull is, and its middle front to back.
local function spans(skull)
    local _, high = skull:bounds()
    local top = skull:touch({ 0, 0, high[3] + 1 }, { 0, 0, -1 })[3]
    local wide, front, back = 0, math.huge, -math.huge
    for _, share in { 0.35, 0.5, 0.65 } do
        wide = math.max(wide, skull:touch({ high[1] + 1, 0, share * top }, { -1, 0, 0 })[1])
        front = math.min(front, skull:touch({ 0, -high[2] - 3, share * top }, { 0, 1, 0 })[2])
        back = math.max(back, skull:touch({ 0, high[2] + 3, share * top }, { 0, -1, 0 })[2])
    end
    return wide, back - front, top, (front + back) / 2
end

local function cap(by) return P.skull:grown(by or 0.035) end

------------------------------------------------------------------------------------------------ A person

local person = {}
person.__index = K.methods(person, "a person")

-- A body with a face, bare. `set` has `gg.biped`'s settings and these:
--
-- - `skin`, a ramp. `cheeks`, 0 for none. `smile`, 1 usual, 0 flat, -1 down.
-- - `head`, `eyes`, `brows`, `nose`, `mouth` and `ears`: a name in `P.heads`, `P.eyes` and so on, "none", a table of settings,
--   which may be `like` a name, or a function of your own. `eyes` and `nose` may be a size, times the usual.
-- - `brow`, the brows' ramp, and `stern`, how they slope: 0 level, 2 angry, -1 worried.
-- - `girth` and `limbs`, how thick its body and its arms and legs are, times the usual. One of over 3 `heads` is slimmer and
--   has less of a toy's hands and feet, the more the taller, unless it says.
-- - `step`, for a 3D game: how fine it's meshed, in metres. A 40th of the height draws 6,000 to 12,000 triangles
--   rather than 50,000, and looks the same. A sheet's needs none.
-- - `marks`, how high on the head a `.px` file lays eyes: `P.marks`' two colors show it, on the face's middle and at
--   each side's eye.
local OWN = {
    skin = "fair", cheeks = 1, smile = 1, brow = "chestnut", stern = 0, head = "toy", eyes = 1, brows = "thick", nose = 1, mouth = true, ears = true,
    girth = 1, limbs = 1, step = false, marks = false,
}
local BODY = "height, build, heads, shoulders, hips, belly, neck, arms, legs, hands, feet, hunch, stance, bounce, sway, swing, lean, carry, spread, blink, walk, run"
function P.person(set)
    local own, biped = table.clone(OWN), { like = "toy", blink = 0 }
    for name, value in set or {} do
        if own[name] ~= nil then own[name] = value
        elseif string.find(`, {BODY}, `, `, {name}, `, 1, true) then biped[name] = value
        else error(`a person has no "{name}": it takes {K.names(own)}, {BODY}`) end
    end
    local b = gg.biped(biped)
    local m = b.measures
    local slim = math.min(3 / m.set.heads, 1)
    local self = setmetatable({
        b = b, m = m, set = own, high = m.body, head = m.head, parts = {}, wide = (0.62 + 0.38 * m.set.build) * slim * own.girth, belly = m.set.belly,
        slim = slim * own.girth, limb = slim * own.limbs, skull = USUAL, fits = false, eye = false,
        -- What it wears, once it does.
        ears = false, locks = false, pressed = false, seat = false, hem = false, coat_points = false, bends = false, soft = false, doffed = false, bare = false,
    }, person)
    self:face_of(own)
    return self
end

-- A person that a `.px` file draws at 24 pixels a metre, as HD-2D has them: leaner, on legs that show, without eyes,
-- brows or a mouth. The drawing lays eyes on the `marks`, which go higher, at 0.45, over a beard or a high collar. `set` is
-- as `P.person`'s.
function P.drawn(set)
    local own = {
        height = 1.5, heads = 2.75, build = 0.84, shoulders = 1.12, hips = 1.7, legs = 1.12, arms = 0.95, hands = 1.35,
        feet = 1.45, eyes = 0.05, nose = 0.7, cheeks = 0, mouth = false, walk = 1.2, spread = 18, swing = 1.35, marks = 0.32,
    }
    for name, value in set do own[name] = value end
    own.brow = own.brow or own.skin or "fair"
    return P.person(own)
end

-- `make`, a method that makes what fits a head, run with `P.skull` this person's.
local function fitted(make)
    return function(self, ...)
        local was = P.skull
        P.skull = self.skull
        local made = make(self, ...)
        P.skull = was
        return made
    end
end

-- Where a place on or by `P.skull` is on this person's own head.
local function at(self, x, y, z)
    local f = self.fits
    return if f then { x * f[1], (y - f[5]) * f[2] + f[4], z * f[3] } else { x, y, z }
end

-- `shape`, in this head's own units, on the head as it is.
local function lay(self, shape, bone)
    table.insert(self.parts, shape:scaled(self.head, { 0, 0, 0 }):moved({ 0, 0, self.high }):bone(bone or "head"))
    return self
end

-- `shape`, made in head units round `P.skull`, on the head.
function person.on_head(self, shape, bone)
    local f = self.fits
    if f then shape = shape:moved({ 0, -f[5], 0 }):scaled({ f[1], f[2], f[3] }, { 0, 0, 0 }):moved({ 0, f[4], 0 }) end
    return lay(self, shape, bone)
end

-- `shape`, made in body units, on `bone` or bent by several, `soft` body units about each joint.
function person.on_body(self, shape, bone, soft)
    shape = shape:scaled(self.high, { 0, 0, 0 })
    table.insert(self.parts, if type(bone) == "table" then shape:bone(bone, (soft or 0.08) * self.high) else shape:bone(bone))
    return self
end

-- For a game, meshes the last part `share` times its step. What's wide or a low disc needs no finer, and by itself it
-- would take a share of its least side.
function person.coarse(self, share)
    if self.set.step then self.parts[#self.parts] = self.parts[#self.parts]:step(share * self.set.step) end
    return self
end

-- Joint `name` of the left side in body units.
function person.joint(self, name)
    local at = self.m[name]
    return { at[1] / self.high, at[2] / self.high, at[3] / self.high }
end

-- What `marks` paints, as the kit `gg:hd2d` has them: `!` and `?`.
P.marks = { front = "#00ffc8", side = "#00c8ff" }

-- `shape` with the marks on it at `z`, spots about a pixel wide of a drawing 13 pixels to the head.
local function marked(shape, z)
    if not z then return shape end
    local side = gg.box({ 0.6, -0.235, z - 0.04 }, { 0.34, 0.1, 0.12 }, 0.01):mirrored()
    return shape:spot(gg.box({ 0, -0.6, z }, { 0.12, 0.6, 0.12 }, 0.01), P.marks.front, 0):spot(side, P.marks.side, 0)
end

-- The parts of a face, by name. Each is settings over the usual, times it unless said.
P.eyes = {
    -- `size`, `wide` and `tall`. `apart`, and `up`, how high in heads. `tilt` lifts their outer ends, in degrees. `color`, and
    -- `white`, what's round it. `glint`, whether they catch light. `pointed`, whether they end in corners.
    oval = {}, round = { wide = 1.1, tall = 0.78 }, dot = { wide = 0.72, tall = 0.5, glint = false },
    almond = { wide = 1.5, tall = 0.74, tilt = 12, pointed = true }, narrow = { wide = 1.35, tall = 0.46, glint = false },
    open = { size = 1.3, wide = 1.15, tall = 0.95, white = "#ffffff", color = "#3a5a8c" },
}
P.brows = { thick = {}, thin = { thick = 0.5 }, bushy = { thick = 1.45, wide = 1.12 }, short = { wide = 0.6 } }
P.noses = {
    -- `size`, `wide`, and `up`, how high in heads. `long` draws it down and out.
    wedge = {}, long = { long = 1.7, wide = 0.85 }, broad = { wide = 1.7, size = 1.05 }, button = { made = function() return gg.ellipsoid({ 0, -0.02, 0 }, { 0.065, 0.06, 0.055 }) end },
}
P.mouths = {
    -- `wide`, and `up`, how high in heads.
    line = {}, small = { wide = 0.5 }, broad = { wide = 1.5 },
    open = { made = function() return gg.ellipsoid({ 0, 0, 0 }, { 0.1, 0.03, 0.06 }):below(0.02):paint("#5a1f28") + gg.ellipsoid({ 0, -0.004, -0.035 }, { 0.06, 0.03, 0.025 }):paint("#d8606a") end },
}
P.ears = {
    round = { made = function() return gg.ellipsoid({ 0.485, 0.04, 0.3 }, { 0.055, 0.075, 0.1 }):turned("z", -15, { 0.485, 0.04, 0.3 }) end },
    pointed = { made = function() return gg.tube({ { 0.45, 0.03, 0.29, 0.085 }, { 0.6, 0.08, 0.4, 0.075 }, { 0.8, 0.15, 0.62, 0.012 } }):scaled({ 1, 0.75, 1 }, { 0.45, 0.03, 0.29 }) end },
}
local EYES = { size = 1, wide = 1, tall = 1, apart = 1, up = 0.385, tilt = 0, color = false, white = false, glint = true, pointed = false }
local BROWS, MOUTH, EARS = { wide = 1, thick = 1, up = 0 }, { wide = 1, up = 0.17 }, {}
local NOSE = { size = 1, wide = 1, long = 1, up = 0.3 }

-- What a person was `given` for a part of the face, over `usual`: one of `kinds`, a size, settings or a function. None is nil.
local function part_of(given, kinds, usual, what)
    if given == false or given == "none" or type(given) == "number" and given <= 0 then return nil end
    if given == true then given = nil end
    if type(given) == "number" then
        if usual.size == nil then error(`{what} are "none" or like {K.names(kinds)}, not {given}`) end
        given = { size = given }
    elseif type(given) == "string" then given = { like = given }
    elseif type(given) == "function" then given = { made = given } end
    local all = table.clone(usual)
    for name, value in if given and given.like then K.named(kinds, given.like, what) else {} do all[name] = value end
    for name, value in given or {} do
        if name ~= "like" and name ~= "made" and usual[name] == nil then error(`{what} has no "{name}": it takes like{if next(usual) then `, {K.names(usual)}` else ""}`) end
        all[name] = value
    end
    return all
end

-- Has the head be as `given`, and `P.skull` it. Returns what a function of the artist's lays on it besides.
local function heads_as(self, given)
    if given == "toy" or given == nil then return {} end
    local skull, more = nil, {}
    if type(given) == "function" then
        more = several(given())
        skull = table.remove(more, 1)
    else
        skull = headed(part_of(given, P.heads, HEAD, "a head"))
    end
    local wide, deep, tall, middle = spans(skull)
    local usual_wide, usual_deep, usual_tall, usual_middle = spans(USUAL)
    local f = { wide / usual_wide, deep / usual_deep, tall / usual_tall, middle, usual_middle }
    self.fits = f
    self.skull = skull:moved({ 0, -middle, 0 }):scaled({ 1 / f[1], 1 / f[2], 1 / f[3] }, { 0, 0, 0 }):moved({ 0, usual_middle, 0 })
    P.skull = self.skull
    return more
end

-- Eyes shut, as a line `thick`, on the face `P.skull` has.
local function lids(self, thick)
    local eye = self.eye
    local line = {}
    for i, by in { { -0.055, 0 }, { -0.02, -0.022 }, { 0.02, -0.022 }, { 0.055, 0 } } do
        local x = eye.x + by[1] * eye.lid
        line[i] = at(self, x, face(x, eye.z) - 0.004, eye.z + by[2] * eye.lid)
        line[i][4] = thick
    end
    return gg.tube(line):paint(P.ink):mirrored()
end

person.face_of = fitted(function(self, own)
    K.named(K.ramps, own.skin, "ramp")
    local more = heads_as(self, own.head)
    local ears = part_of(own.ears, P.ears, EARS, "ears")
    if ears then
        -- As far out as the head is there.
        local out = if self.fits then P.skull:touch({ 3, 0.04, 0.3 }, { -1, 0, 0 })[1] - USUAL:touch({ 3, 0.04, 0.3 }, { -1, 0, 0 })[1] else 0
        local ear = (ears.made or P.ears.round.made)()
        if out ~= 0 then ear = ear:moved({ out, 0, 0 }) end
        self.ears = ramp(ear, own.skin, 0, 0.9):mirrored()
    end
    local head = ramp(P.skull, own.skin, 0, 0.9)
    local dark = K.ramps[own.skin][1]
    if own.cheeks > 0 then
        local blush = gg.mix(dark, "#e8503f", 0.35)
        head = head:spot(gg.ellipsoid({ 0.29, -0.4, 0.235 }, { 0.055, 0.2, 0.035 }):mirrored(), blush, 0.06)
    end
    self:on_head(marked(head, own.marks))
    self.bare = { #self.parts, head }
    for _, shape in more do lay(self, shape) end
    -- Eyes are plain tall ovals, low on the face and well apart.
    local eyes = part_of(own.eyes, P.eyes, EYES, "eyes")
    local how = eyes or EYES
    local e, x, z = how.size, 0.195 * how.apart, how.up
    self.eye = { x = x, z = z, lid = if type(own.eyes) == "table" or type(own.eyes) == "string" then e * how.wide else 1 }
    if eyes then
        local place = at(self, x, face(x, z), z)
        if eyes.made then
            lay(self, eyes.made():moved(place):mirrored(), "eyes")
        else
            local wide, tall = 0.05 * e * eyes.wide, 0.073 * e * eyes.tall
            local function oval(share, out, thick, color)
                local middle = { place[1], place[2] + out, place[3] }
                local made
                if eyes.pointed and share == 1 then
                    -- Where two ovals meet it ends in corners.
                    local lens = function(by) return gg.ellipsoid({ middle[1], middle[2], middle[3] + by }, { wide * 1.08, thick, tall * 1.5 }) end
                    made = lens(tall * 0.5):meet(lens(-tall * 0.5))
                else
                    made = gg.ellipsoid(middle, { wide * share, thick, tall * share })
                end
                if eyes.tilt ~= 0 then made = made:turned("y", -eyes.tilt, middle) end
                return made:paint(color)
            end
            local eye, color = nil, if eyes.color then K.hue(eyes.color, true) else P.ink
            if eyes.white then
                eye = gg.apart({ oval(1, 0.004, 0.024, K.hue(eyes.white)), oval(0.64, -0.006, 0.024, color), oval(0.34, -0.013, 0.022, P.ink) })
            else
                eye = oval(1, 0.004, 0.024, color)
            end
            local all = { eye:mirrored() }
            if eyes.glint then
                local glint = gg.ellipsoid({ place[1] - 0.014 * e, place[2] - 0.018 - (if eyes.white then 0.016 else 0), place[3] + 0.03 * e * eyes.tall }, { 0.015 * e, 0.01, 0.019 * e }):paint("#ffffff")
                table.insert(all, glint)
                table.insert(all, glint:moved({ -2 * place[1], 0, 0 }))
            end
            lay(self, gg.apart(all), "eyes")
        end
        lay(self, lids(self, 0.013), "lids")
    end
    -- Brows are thick blocks. They say more of the mood than the mouth does.
    local brows = part_of(own.brows, P.brows, BROWS, "brows")
    if brows then
        local tall = if self.fits then self.fits[3] else 1
        local bz = z + 0.073 * e * how.tall / tall + 0.06 / tall + brows.up
        local brow = if brows.made then brows.made() else gg.box({ 0, 0, 0 }, { 0.215 * brows.wide, 0.07, 0.075 * brows.thick }, 0.026 * math.min(brows.thick, 1))
        brow = brow:turned("y", -9 * own.stern + 4):moved(at(self, x + 0.012, face(x, bz) - 0.004, bz))
        lay(self, ramp(brow, own.brow):mirrored())
    end
    local nose = part_of(own.nose, P.noses, NOSE, "a nose")
    if nose then
        local n, long, low = nose.size, nose.long, nose.up - 0.03
        local shape = if nose.made then nose.made():scaled(n) else gg.slab({ 0, 0, 0 }, { { 0.05, 0.14 }, { -0.018, 0.09 }, { -0.07 * n * long, 0.015 * (2 - long) }, { -0.06 * n * long, -0.03 * long }, { 0.05, -0.035 * long } }, 0.115 * n * nose.wide, { axis = "x", rounded = 0.022 })
        shape = shape:moved(at(self, 0, face(0, low), nose.up))
        lay(self, marked(ramp(shape, own.skin, 0.15, 0.39), own.marks))
    end
    local mouth = part_of(own.mouth, P.mouths, MOUTH, "a mouth")
    if mouth then
        local up = mouth.up
        if mouth.made then
            lay(self, mouth.made():moved(at(self, 0, face(0, up), up)))
        else
            local wide, curl = 0.13 * mouth.wide, 0.026 * own.smile
            local lip = function(dx, dz)
                local place = at(self, dx, face(dx, up + dz) + 0.004, up + dz)
                place[4] = 0.019
                return place
            end
            lay(self, gg.tube({ lip(-wide, curl), lip(-wide * 0.5, -curl * 0.25), lip(wide * 0.5, -curl * 0.25), lip(wide, curl) }):paint(gg.mix(dark, "#4a1a20", 0.75)))
        end
    end
end)

-- What `wear` puts on the head, as `function() p:hat("wool", "red"):glasses() end`, comes off in `clips`, a name or a list of
-- them, and the hair is whole there.
function person.doff(self, clips, wear)
    clips = if type(clips) == "table" then clips else { clips }
    local first, top = #self.parts + 1, self.high + self.head
    wear()
    for i = first, #self.parts do self.parts[i] = self.parts[i]:bone("doffed") end
    self.b.bones.doffed = { { 0, 0, top - 0.05 }, { 0, 0, top + 0.05 }, "head", without = clips }
    -- What the hat pressed, as it is without.
    self.b.bones.unpressed = { { 0, 0, top - 0.05 }, { 0, 0, top + 0.05 }, "head", only = clips }
    self.doffed = clips
    return self
end

-- The model, once it's dressed. `more` may add `clips` of its own.
person.model = fitted(function(self, more)
    -- Hats go over the usual head, so what's up in one is no broader than that.
    if self.fits and self.pressed and self.pressed > 0 and self.pressed < 1 then
        local head, count = self.bare[2], #self.parts
        self:on_head(head:meet(USUAL + gg.box({ 0, 0, self.pressed - 5 }, { 10, 10, 10 })), if self.doffed then "doffed" else nil)
        self.parts[self.bare[1]] = table.remove(self.parts, count + 1)
        if self.doffed then self:on_head(head, "unpressed") end
    end
    -- What comes down over the ears hides them.
    if self.ears and (self.pressed or 1) > 0 then self:on_head(self.ears) end
    if self.locks then
        local low = self.pressed
        local hair = self.locks[1](low and low < 1)
        -- What's under a hat goes, or it would show through.
        if low then hair = hair:below(low) end
        self:on_head(ramp(hair, self.locks[2], 0.15, 1))
        if low and self.doffed then
            self:on_head(ramp(self.locks[1](false), self.locks[2], 0.15, 1), "unpressed")
        end
    end
    -- A coat to the thighs covers the seat of the trousers.
    if self.seat and (self.hem or 1) > 0.38 then self:on_body(self.seat, "hips") end
    local made = { body = self.b, parts = self.parts, step = self.set.step or nil }
    for name, value in more or {} do made[name] = value end
    return made
end)

------------------------------------------------------------------------------------------------ Hair

-- What's before `y`, under `z` and within `x` of the middle.
local function front(y, z, x) return gg.box({ 0, y - 1, z - 1 }, { 2 * (x or 1), 2, 2 }, 0.03) end

-- The cap of hair, off the face from the hairline down, to `nape` at the back and `side` before the ears.
local function mop(line, side, nape, by)
    return cap(by):above(nape) - front(-0.12, line, 0.4) - front(0.0, side)
end

-- Each is told whether a hat presses it `flat`.
P.hairs = {
    -- Short, parted on the left, with a lifted front.
    crop = function(flat)
        if flat then return mop(0.77, 0.5, 0.24) end
        local swoop = gg.box({ -0.13, -0.27, 0.93 }, { 0.68, 0.38, 0.17 }, 0.07):turned("y", 6, { -0.13, -0.27, 0.93 })
        local side = gg.box({ 0.31, -0.25, 0.88 }, { 0.27, 0.4, 0.19 }, 0.07):turned("y", 16, { 0.31, -0.25, 0.88 })
        return mop(0.77, 0.5, 0.24):blend(swoop, 0.03) + side
    end,
    -- Straight to the jaw all round, with a fringe.
    bob = function()
        local whole = cap(0.055):blend(gg.box({ 0, 0.1, 0.3 }, { 1.06, 0.78, 0.5 }, 0.12), 0.1)
        return whole:above(0.07) - gg.box({ 0, -0.8, -0.3 }, { 0.74, 1.3, 1.96 }, 0.05)
    end,
    -- Drawn back from the face to a knot high behind.
    bun = function()
        return mop(0.78, 0.44, 0.2) + gg.ellipsoid({ 0, 0.26, 0.99 }, { 0.21, 0.2, 0.17 })
    end,
    -- Parted in the middle and drawn back to a low knot, a lock before each ear. It goes under a cap set back.
    parted = function()
        local face_out = gg.slab({ 0, -0.9, 0 }, { { -0.42, -0.2 }, { -0.42, 0.6 }, { -0.3, 0.73 }, { -0.03, 0.83 }, { 0, 0.79 }, { 0.03, 0.83 }, { 0.3, 0.73 }, { 0.42, 0.6 }, { 0.42, -0.2 } }, 1.6)
        return P.skull:grown(0.04):above(0.22) - face_out + gg.sphere({ 0, 0.47, 0.52 }, 0.2) + gg.capsule({ 0.45, -0.22, 0.62 }, { 0.47, -0.25, 0.33 }, 0.08, 0.055):mirrored()
    end,
    -- Round a bald crown.
    ring = function() return cap(0.065):above(0.18):below(0.56) - front(0.02, 2) end,
    -- Big soft curls.
    curls = function()
        local whole = cap(0.03):above(0.3) - front(-0.1, 0.74, 0.37) - front(-0.02, 0.5)
        for i, at in {
            { -0.3, -0.36, 0.84 }, { 0, -0.41, 0.88 }, { 0.3, -0.36, 0.84 }, { -0.44, -0.1, 0.78 }, { 0.44, -0.1, 0.78 }, { -0.46, 0.18, 0.6 }, { 0.46, 0.18, 0.6 },
            { -0.2, -0.1, 1.02 }, { 0.2, -0.12, 1.02 }, { 0, 0.2, 1.02 }, { -0.36, 0.2, 0.92 }, { 0.36, 0.2, 0.92 }, { -0.3, 0.42, 0.7 }, { 0.3, 0.42, 0.7 }, { 0, 0.46, 0.78 },
            { -0.38, 0.36, 0.42 }, { 0.38, 0.36, 0.42 }, { 0, 0.45, 0.45 },
        } do
            whole = whole + gg.sphere(at, 0.165 + 0.02 * (i % 3))
        end
        return whole
    end,
    -- Locks that stand up and lean, every one its own way.
    tufts = function()
        local whole = mop(0.76, 0.5, 0.24)
        for _, lock in {
            -- Where it stands, which way it leans, left and back, and its size.
            { -0.24, -0.3, 0.8, -34, -34, 1 }, { 0.06, -0.33, 0.83, 12, -38, 1.15 }, { 0.3, -0.24, 0.8, 44, -20, 0.9 }, { -0.2, 0, 0.92, -24, 4, 1.05 }, { 0.14, 0.02, 0.94, 20, 6, 1.1 }, { 0, 0.26, 0.86, -8, 40, 1.1 },
            { -0.36, 0.14, 0.7, -62, 20, 0.9 }, { 0.36, 0.14, 0.7, 62, 20, 0.9 },
        } do
            local spike = gg.cylinder({ 0, 0, -0.1 }, { 0.03, 0, 0.32 }, 0.17, 0.02, 0.015):scaled({ 1, 0.8, 1 }, { 0, 0, 0 }):scaled(lock[6], { 0, 0, 0 })
            whole = whole:blend(spike:turned("x", -lock[5]):turned("y", lock[4]):moved({ lock[1], lock[2], lock[3] }), 0.025)
        end
        return whole
    end,
    -- Long and loose, behind the ears and down the back.
    long = function()
        return mop(0.78, 0.46, 0.2, 0.05):blend(gg.box({ 0, 0.36, 0.2 }, { 0.8, 0.24, 1 }, 0.1), 0.08)
    end,
}

-- `style` of `P.hairs`, in ramp `color`.
function person.hair(self, style, color)
    self.locks = { kind(P.hairs, style, "hair"), color }
    return self
end

------------------------------------------------------------------------------------------------ Limbs and clothes

-- An upright round body part through `{radius, height}` pairs from the top down, a little flatter front to back,
-- wider and fuller by the person's own build. `by` grows it, for what's worn over it. With `sides` it's that many
-- flat ones, lit as round.
function person.barrel(self, points, by, flat, sides)
    local outline = { { 0, points[1][2] + (by or 0) * 0.5 } }
    for _, point in points do
        -- A belly swells out round a height of 0.55.
        local round = self.belly * 0.12 * math.exp(-((point[2] - 0.55) / 0.2) ^ 2)
        table.insert(outline, { point[1] * self.wide + round + (by or 0), point[2] })
    end
    table.insert(outline, { 0, points[#points][2] })
    local cut = if sides then { sides = sides } else { rounded = 0.012, smooth = false }
    return gg.lathe({ 0, 0, 0 }, outline, cut):scaled({ 1, flat or 0.88, 1 }, { 0, 0, 0 })
end

-- How wide a coat is at height `z`, in body units, before the person's own build.
local COAT = { { 0.15, 1.0 }, { 0.225, 0.96 }, { 0.25, 0.88 }, { 0.285, 0.72 }, { 0.31, 0.56 }, { 0.315, 0.42 } }
local function coat_to(hem, flare)
    local points = {}
    for _, point in COAT do
        if point[2] > hem + 0.02 then table.insert(points, point) end
    end
    local last = points[#points]
    table.insert(points, { math.max(last[1], 0.31) * (flare or 1.03), hem })
    return points
end

-- What a coat bends by, and what lies on it does too, or it would sink into it as the body turns. A coat to the
-- thighs is stiff, as the legs under it swing too little to reach it. A long one's foot goes with
-- the shins alone: thighs would pull its waist and its belt along.
local STIFF, LONG = { "chest", "hips" }, { "chest", "hips", "shin.l", "shin.r" }

-- A shirt, a tunic, a dress or a robe: `hem` is how high it ends, 0.36 a shirt, 0.24 a tunic, 0.05 a robe. `flare` widens
-- its hem. `sleeves` are "long", "short", "wide" or "none". `cuffs`, `collar` and `trim` are ramps of their own.
function person.coat(self, color, how)
    how = K.settings(how, "hem, flare, sleeves, cuffs, collar, trim", "a coat")
    local hem = how.hem or 0.3
    local points = coat_to(hem, how.flare)
    local whole = ramp(self:barrel(points), color, hem - 0.05, 1.02)
    local bones = if hem < 0.2 then LONG else STIFF
    self.bends = bones
    self.soft = if hem < 0.2 then 0.16 else 0.09
    self:on_body(whole, bones, self.soft)
    self.hem, self.coat_points = hem, points
    if how.trim then
        local width = points[#points][1]
        local band = { { width - 0.004, hem + 0.05 }, { width, hem - 0.004 } }
        if bones == STIFF then
            -- The hem of a stiff coat goes with the hips alone, so its band may be flat faces, which cost little.
            self:on_body(ramp(self:barrel(band, 0.022, nil, 24), how.trim), "hips")
        else
            self:on_body(ramp(self:barrel(band, 0.012), how.trim), bones, self.soft):coarse(0.8)
        end
    end
    if how.collar then
        self:on_body(ramp(gg.torus({ 0, 0, 0.965 }, 0.19, 0.045):scaled({ self.wide, 0.95 * self.slim, 1 }, { 0, 0, 0.965 }), how.collar), "chest")
    end
    if how.sleeves ~= "none" then self:sleeves(color, how.sleeves, how.cuffs) end
    return self
end

-- Sleeves from the shoulder: "long" to the wrist, "short" over the elbow, "wide" with an open mouth.
function person.sleeves(self, color, kind, cuffs)
    if kind and not table.find({ "long", "short", "wide" }, kind) then error(`sleeves are "long", "short", "wide" or "none", not "{tostring(kind)}"`) end
    local s, e, w = self:joint("shoulder"), self:joint("elbow"), self:joint("wrist")
    local thick = 0.098 * (0.55 + 0.45 * self.wide) * self.limb
    local at = function(a, b, t) return { mix(a[1], b[1], t), mix(a[2], b[2], t), mix(a[3], b[3], t) } end
    local upper = gg.capsule(s, at(s, e, 0.9), thick * 1.02, thick)
    if kind == "short" then
        local sleeve = post(at(s, e, -0.05), at(s, e, 0.85), thick * 1.02, thick * 1.18):blend(gg.sphere(s, thick * 1.05), 0.03)
        self:on_body(ramp(sleeve, color, 0.6, 1.0):mirrored(), { "upper.l", "upper.r" }, 0.02)
    else
        local mouth = if kind == "wide" then thick * 1.7 else thick * 1.12
        local fore = post(e, at(e, w, 0.98), thick * 0.98, mouth):blend(gg.sphere(e, thick * 0.98), 0.02)
        self:on_body(ramp(upper:blend(fore, 0.03), color, 0.5, 1.0):mirrored(), { "upper.l", "fore.l", "upper.r", "fore.r" }, 0.05)
        if cuffs then
            self:on_body(ramp(post(at(e, w, 0.74), at(e, w, 1.04), mouth * 1.04, mouth * 1.14), cuffs):mirrored(), { "fore.l", "fore.r" }, 0.01)
        end
    end
    return self
end

-- Bare arms and mitten hands: `color` is the skin's ramp unless they're gloves.
function person.hands(self, color)
    local e, w, h = self:joint("elbow"), self:joint("wrist"), self:joint("hand_at")
    local s = self:joint("shoulder")
    local size = self.m.hand / self.high
    local lean = math.deg(math.atan2(h[1] - w[1], w[3] - h[3]))
    local palm = gg.box({ 0, 0, -0.01 }, { size * 1.55, size * 2.05, size * 2.1 }, size * 0.62)
        :blend(gg.box({ -size * 0.35, -size * 0.95, size * 0.35 }, { size * 0.8, size * 0.8, size * 1.1 }, size * 0.36), size * 0.2)
        :turned("y", -lean):moved(h)
    self:on_body(ramp(palm, color or self.set.skin):mirrored(), { "hand.l", "hand.r" }, 0.01)
    local thick = 0.078 * (0.55 + 0.45 * self.wide) * self.limb
    local arm = gg.capsule(s, e, thick, thick):blend(gg.capsule(e, h, thick, thick * 0.9), 0.02)
    self:on_body(ramp(arm, self.set.skin, 0.45, 0.95):mirrored(), { "upper.l", "fore.l", "upper.r", "fore.r" }, 0.05)
    return self
end

-- Trouser legs. `short` ones end at the knee, and the shin is bare.
function person.trousers(self, color, short)
    local h, k, a = self:joint("hip"), self:joint("knee"), self:joint("ankle_at")
    local thick = 0.09 * (0.5 + 0.5 * self.wide) * self.limb
    local legs = { "thigh.l", "shin.l", "thigh.r", "shin.r" }
    local seat = gg.box({ 0, 0.01, h[3] + 0.03 }, { 2 * (h[1] + thick * 0.9), 0.36, 0.2 }, 0.07)
    self.seat = ramp(seat, color, 0, h[3] + 0.1)
    local low = if short then k else a
    local leg = post({ h[1], 0, h[3] + 0.04 }, { low[1], 0, low[3] + (if short then 0.01 else 0.03) }, thick * 1.05, thick * (if short then 1.2 else 1))
    -- Dark where it meets the coat, so that it shows under it.
    self:on_body(ramp(leg, color, h[3] + 0.06, 0):mirrored(), legs, 0.05)
    if short then
        self:on_body(ramp(post({ k[1], 0, k[3] + 0.05 }, { a[1], 0, a[3] }, thick * 0.68, thick * 0.66), self.set.skin, 0, 0.3):mirrored(), { "shin.l", "shin.r" }, 0.02)
    end
    return self
end

-- Boots `tall` up the leg: 0.3 is under the knee and 0.12 a shoe. `top` is a cuff of its own ramp.
function person.boots(self, color, tall, top)
    local a = self:joint("ankle_at")
    tall = tall or 0.25
    local long = self.m.foot / self.high
    local thick = 0.1 * (0.6 + 0.4 * self.wide) * self.limb
    -- The sole is a flat block with a round toe, and the instep slopes up to the shaft.
    local sole = gg.slab({ a[1], 0, 0.065 }, K.outline(0, -long * 0.2, thick * 2.05, long * 0.96, { 0.06, 0.09, 0.09, 0.06 }, 3), 0.13, { axis = "z", rounded = 0.03 })
    local wedge = gg.slab({ a[1], 0, 0 }, { { long * 0.24, 0 }, { long * 0.26, 0.2 }, { -long * 0.12, 0.21 }, { -long * 0.42, 0.12 }, { -long * 0.62, 0.1 }, { -long * 0.68, 0 } }, thick * 1.9, { axis = "x", rounded = 0.03 })
    local foot = sole:blend(wedge, 0.02):above(0)
    self:on_body(ramp(foot, color, -0.02, 0.24):mirrored(), { "foot.l", "foot.r" }, 0.01)
    if tall > 0.14 then
        self:on_body(ramp(post({ a[1], 0, 0.08 }, { a[1], 0, tall }, thick * 0.95, thick * 1.08), color, 0, tall):mirrored(), { "shin.l", "shin.r" }, 0.01)
        if top then
            self:on_body(ramp(post({ a[1], 0, tall - 0.045 }, { a[1], 0, tall + 0.02 }, thick * 1.2, thick * 1.24, 0.015), top):mirrored(), { "shin.l", "shin.r" }, 0.01)
        end
    end
    return self
end

-- A belt round the coat at height `z`, and its buckle.
function person.belt(self, color, buckle, z, tall)
    z, tall = z or 0.5, tall or 0.09
    local at = function(high)
        local points = self.coat_points or COAT
        for i = 1, #points - 1 do
            local a, b = points[i], points[i + 1]
            if high <= a[2] and high >= b[2] then return mix(a[1], b[1], (a[2] - high) / (a[2] - b[2])) end
        end
        return points[#points][1]
    end
    self:on_body(ramp(self:barrel({ { at(z + tall / 2), z + tall / 2 }, { at(z - tall / 2), z - tall / 2 } }, 0.02), color), self.bends or STIFF, self.soft or 0.09):coarse(1)
    if buckle then
        local y = -(at(z) * self.wide + self.belly * 0.12 + 0.02) * 0.88
        local frame = K.block({ 0, y, z }, { 0.15, 0.06, tall * 1.45 }, 0.015)
        self:on_body(ramp(frame, buckle), self.bends or STIFF, self.soft or 0.09)
        self:on_body(ramp(gg.box({ 0, y - 0.03, z }, { 0.07, 0.02, tall * 0.55 }, 0), color, z - tall, z + tall * 2), self.bends or STIFF, self.soft or 0.09)
    end
    return self
end

-- A place for something of its own, by `gg.biped`'s places. `shape` is in body units round the origin.
function person.put(self, place, shape, shows)
    table.insert(self.parts, self.b:on(place, shape:scaled(self.high, { 0, 0, 0 }), shows))
    return self
end

------------------------------------------------------------------------------------------------ Beards

P.beards = {
    -- Close round the jaw, the mouth clear.
    short = function()
        return P.skull:grown(0.03):below(0.3) - front(3, 3, 0.2):meet(gg.box({ 0, -0.5, 0.19 }, { 0.36, 1, 0.11 }, 0.04)) - gg.box({ 0, 0.62, 0 }, { 2, 1, 2 })
    end,
    -- Down over the chest, squared off, under a heavy moustache.
    full = function()
        local jaw = P.skull:grown(0.045):below(0.27) - gg.box({ 0, 0.6, 0 }, { 2, 1, 2 })
        local bib = gg.box({ 0, -0.34, 0 }, { 0.56, 0.24, 0.42 }, 0.09)
        return jaw:blend(bib, 0.08) + P.beards.moustache()
    end,
    -- Two thick wings under the nose.
    moustache = function()
        return gg.box({ 0, 0, 0 }, { 0.22, 0.1, 0.09 }, 0.035):turned("y", 14):moved({ 0.095, face(0.1, 0.215) - 0.01, 0.205 }):mirrored()
    end,
    -- A point on the chin.
    goatee = function() return gg.box({ 0, face(0, 0.1) + 0.02, 0.06 }, { 0.2, 0.14, 0.2 }, 0.06) end,
}

-- `style` of `P.beards`, in ramp `color`.
function person.beard(self, style, color)
    local made = kind(P.beards, style, "beard")
    return self:on_head(ramp(made(), color))
end

------------------------------------------------------------------------------------------------ Hats, hoods and helmets

-- Each is made in head units and gives painted shapes. `color` and `trim` are ramps.
P.hats = {
    -- Straw, broad and round. It's worn on the back of the head, so that the brim frames the face.
    straw = function(color, trim)
        local brim = gg.lathe({ 0, 0, 0 }, { { 0, 0.06 }, { 0.46, 0.06 }, { 0.74, 0 }, { 0.74, -0.04 }, { 0.46, 0 }, { 0, 0 } }, { rounded = 0.012 })
        local crown = gg.lathe({ 0, 0, 0 }, { { 0, 0.4 }, { 0.3, 0.38 }, { 0.42, 0.28 }, { 0.47, 0.02 }, { 0, 0.02 } }, { rounded = 0.03 })
        local band = gg.lathe({ 0, 0, 0 }, { { 0, 0.15 }, { 0.475, 0.15 }, { 0.5, 0.05 }, { 0, 0.05 } }, { rounded = 0.012 })
        local set = function(shape) return shape:scaled({ 1.07, 1, 1 }, { 0, 0, 0 }):turned("x", -20):moved({ 0, 0.1, 0.72 }) end
        return { set(ramp(crown, color)), set(ramp(brim, color, -0.1, 0.07)), set(ramp(band, trim or "red")) }
    end,
    -- A wool hat with a turned-up edge and a bobble.
    wool = function(color, trim)
        local edge = P.skull:grown(0.075):above(0.66):below(0.82)
        local bobble = gg.sphere({ 0, 0.08, 1.14 }, 0.15)
        return { ramp(P.skull:grown(0.045):above(0.7), color, 0.68, 1.05), ramp(edge, trim or "cream", 0.62, 0.84), ramp(bobble, trim or "cream") }
    end,
    -- A flat cap, its peak short and pulled down.
    flat = function(color)
        local crown = gg.lathe({ 0, 0, 0 }, { { 0, 0.27 }, { 0.3, 0.24 }, { 0.5, 0.13 }, { 0.54, 0.04 }, { 0.47, -0.05 }, { 0, -0.05 } }, { rounded = 0.03, smooth = true })
            :scaled({ 1.07, 1, 1 }, { 0, 0, 0 }):turned("x", 7):moved({ 0, 0.01, 0.78 })
        local peak = gg.ellipsoid({ 0, -0.4, 0.74 }, { 0.4, 0.24, 0.045 }):turned("x", 14, { 0, -0.4, 0.74 })
        return { ramp(crown, color), ramp(peak, color, 0.6, 0.9) }
    end,
    -- A cloth tied over the hair and knotted behind.
    scarf = function(color, trim)
        local cloth = P.skull:grown(0.055) - gg.box({ 0, -0.9, 0.2 }, { 0.84, 1.36, 1.1 }, 0.12)
        local knot = gg.box({ 0, 0.5, 0.16 }, { 0.2, 0.16, 0.16 }, 0.05) + gg.box({ 0.12, 0.55, 0.02 }, { 0.16, 0.08, 0.24 }, 0.03):turned("y", -24, { 0.12, 0.55, 0.02 }):mirrored()
        local shown = ramp(cloth:above(0.12) + knot, color, 0, 1.05)
        if trim then
            shown = shown:spot(gg.box({ 0, -0.9, 0.2 }, { 0.95, 1.47, 1.21 }, 0.16), K.ramps[trim][2], 0.01)
        end
        return { shown }
    end,
    -- For rain: a round crown with a seam over it, and a brim that is short in front and long down the neck.
    rain = function(color, trim)
        local crown = gg.lathe({ 0, 0, 0 }, { { 0, 0.4 }, { 0.26, 0.37 }, { 0.43, 0.22 }, { 0.5, 0.02 }, { 0, 0.02 } }, { rounded = 0.03 })
        local brim = gg.lathe({ 0, 0, 0 }, { { 0, 0.05 }, { 0.48, 0.05 }, { 0.7, -0.08 }, { 0.7, -0.13 }, { 0.48, -0.01 }, { 0, -0.01 } }, { rounded = 0.015 })
        local seam = gg.slab({ 0, 0, 0 }, { { -0.51, 0.04 }, { -0.46, 0.22 }, { -0.28, 0.39 }, { 0, 0.44 }, { 0.28, 0.39 }, { 0.46, 0.22 }, { 0.51, 0.04 } }, 0.08, { axis = "x", bevel = 0.02 })
        local band = gg.lathe({ 0, 0, 0 }, { { 0, 0.13 }, { 0.5, 0.13 }, { 0.515, 0.04 }, { 0, 0.04 } }, { rounded = 0.012 })
        local set = function(shape) return shape:scaled({ 1.07, 1, 1 }, { 0, 0, 0 }):turned("x", -16):moved({ 0, 0.06, 0.73 }) end
        return { set(ramp(crown + seam, color)), set(ramp(brim:moved({ 0, 0.1, 0 }), color, -0.2, 0.08)), set(ramp(band, trim or color, -0.1, 0.3)) }
    end,
    -- A band of cloth round the brow, over the hair.
    band = function(color) return { ramp(P.skull:grown(0.055):above(0.63):below(0.77), color, 0.58, 0.8), ramp(gg.box({ 0.46, 0.2, 0.68 }, { 0.12, 0.22, 0.13 }, 0.04):turned("x", 20, { 0.46, 0.2, 0.68 }), color) } end,
    -- A guard's iron hat, its brim shallow and all round.
    kettle = function(color, trim)
        local bowl = gg.lathe({ 0, 0, 0 }, { { 0, 0.42 }, { 0.2, 0.39 }, { 0.38, 0.27 }, { 0.49, 0.06 }, { 0.5, 0 }, { 0, 0 } }, { rounded = 0.02 })
        local brim = gg.lathe({ 0, 0, 0 }, { { 0, 0.05 }, { 0.5, 0.05 }, { 0.65, -0.04 }, { 0.65, -0.08 }, { 0.48, -0.02 }, { 0, -0.02 } }, { rounded = 0.012 })
        local ridge = gg.box({ 0, 0, 0.36 }, { 0.09, 0.62, 0.16 }, 0.03)
        local rivets = gg.sphere({ 0, -0.51, 0.09 }, 0.035):around(8)
        local set = function(shape) return shape:scaled({ 1.07, 1, 1 }, { 0, 0, 0 }):turned("x", -9):moved({ 0, 0.03, 0.7 }) end
        return { set(ramp(bowl, color)), set(ramp(brim, trim or "polish", -0.1, 0.05)), set(ramp(ridge, trim or "polish")), set(ramp(rivets, "brass")) }
    end,
    -- A hood drawn up, its edge thick and its peak behind.
    hood = function(color, trim)
        local out = P.skull:grown(0.1):blend(gg.capsule({ 0, 0.2, 0.86 }, { 0, 0.5, 0.86 }, 0.26, 0.1), 0.14)
        local hood = out - gg.box({ 0, -0.95, 0.38 }, { 0.8, 1.26, 0.94 }, 0.2)
        local lip = P.skull:grown(0.125):meet(gg.box({ 0, -0.4, 0.4 }, { 3, 0.2, 3 }, 0.03)) - gg.box({ 0, -0.95, 0.38 }, { 0.78, 2.4, 0.92 }, 0.2)
        return { ramp(hood, color, -0.1, 1.05), ramp(lip, trim or color, -0.1, 1.05) }
    end,
    -- A wizard's, its cone folding over to the left and a star on its band. It's worn back, so that the brim frames the face.
    pointed = function(color, trim)
        local brim = gg.lathe({ 0, 0, 0 }, { { 0, 0.07 }, { 0.46, 0.07 }, { 0.72, 0.01 }, { 0.72, -0.04 }, { 0.46, 0 }, { 0, 0 } }, { rounded = 0.012 })
        local cone = gg.cylinder({ 0, 0, 0.02 }, { 0, 0.04, 0.52 }, 0.49, 0.24, 0.03)
            :blend(gg.tube({ { 0, 0.04, 0.46, 0.24 }, { 0.08, 0.08, 0.76, 0.15 }, { 0.24, 0.12, 0.92, 0.09 }, { 0.48, 0.14, 0.86, 0.025 } }), 0.06)
        local band = gg.cylinder({ 0, 0, 0.05 }, { 0, 0.012, 0.2 }, 0.51, 0.455, 0.012)
        local star = gg.slab({ 0, 0, 0 }, { { 0, 0.14 }, { 0.035, 0.04 }, { 0.13, 0 }, { 0.035, -0.04 }, { 0, -0.14 }, { -0.035, -0.04 }, { -0.13, 0 }, { -0.035, 0.04 } }, 0.05)
            :turned("x", -14):moved({ 0, -0.385, 0.31 })
        local set = function(shape) return shape:turned("x", -18):moved({ 0, 0.09, 0.79 }) end
        trim = trim or "gold"
        return { set(ramp(cone, color, 0, 1)), set(ramp(brim, color, -0.3, 0.1)), set(ramp(band, trim)), set(ramp(star, trim, 0.1, 0.45)) }
    end,
    -- An iron cap with a brow band, a nose guard and two horns that sweep out and up.
    horned = function(color, trim)
        color, trim = color or "iron", trim or "polish"
        local dome, band = P.skull:grown(0.065):above(0.75), P.skull:grown(0.095):above(0.73):below(0.85)
        local nasal = gg.box({ 0, face(0, 0.74) - 0.07, 0.74 }, { 0.09, 0.06, 0.17 }, 0.02)
        local horn = gg.tube({ { 0.44, 0.02, 0.86, 0.14 }, { 0.66, 0.02, 0.91, 0.11 }, { 0.78, 0.01, 1.08, 0.075 }, { 0.76, -0.02, 1.3, 0.015 } })
        return { ramp(dome, color, 0.7, 1.08), ramp(band + nasal, trim, 0.62, 0.9), ramp(horn, "horn", 0.8, 1.25):mirrored() }
    end,
    -- A cook's or a maid's soft cap, puffed over a band and set back over the hair.
    puff = function(color, trim)
        local puff = gg.ellipsoid({ 0, 0, 0.14 }, { 0.54, 0.46, 0.15 })
        for i = 0, 6 do
            local a = math.rad(i * 360 / 7 + 13)
            puff = puff:blend(gg.sphere({ 0.41 * math.cos(a), 0.34 * math.sin(a), 0.14 }, 0.16), 0.03)
        end
        local band = gg.cylinder({ 0, 0, -0.04 }, { 0, 0, 0.1 }, 0.48, 0.46, 0.03)
        local set = function(shape) return shape:turned("x", -12):scaled({ 1.14, 1.14, 1 }, { 0, 0, 0 }):moved({ 0, -0.01, 0.87 }) end
        return { set(ramp(puff, color, -0.1, 0.45)), set(ramp(band, trim or color, -0.05, 0.12)) }
    end,
    -- A knight's helmet, open to the face, its visor pushed up to a beak over the brow.
    helm = function(color, trim)
        color, trim = color or "iron", trim or "polish"
        local shell = gg.box({ 0, 0.02, 0.55 }, { 1.09, 1.0, 1.04 }, 0.36):blend(gg.box({ 0, 0.05, 0.1 }, { 0.76, 0.76, 0.3 }, 0.08), 0.08) - gg.box({ 0, -1, 0.36 }, { 0.84, 1.36, 0.5 }, 0.04)
        -- The guard round the jaw, which comes to an edge in front.
        local cup = gg.slab({ 0, 0, 0 }, { { 0.55, 0.14 }, { 0.55, -0.3 }, { 0.33, -0.53 }, { 0, -0.63 }, { -0.33, -0.53 }, { -0.55, -0.3 }, { -0.55, 0.14 } }, 3, { axis = "z" })
            :meet(gg.slab({ 0, 0, 0 }, { { 0.14, 0.58 }, { -0.06, 0.58 }, { -0.3, 0.28 }, { -0.72, 0.21 }, { -0.68, 0.06 }, { -0.36, -0.07 }, { 0.14, -0.03 } }, 3, { axis = "x" }))
            :meet(gg.slab({ 0, 0, 0 }, { { -0.55, 0.7 }, { -0.55, 0.2 }, { -0.36, -0.02 }, { 0, -0.09 }, { 0.36, -0.02 }, { 0.55, 0.2 }, { 0.55, 0.7 } }, 3))
        local visor = gg.slab({ 0, 0, 0 }, { { 0.57, 0.1 }, { 0.57, -0.24 }, { 0.36, -0.5 }, { 0, -0.72 }, { -0.36, -0.5 }, { -0.57, -0.24 }, { -0.57, 0.1 } }, 3, { axis = "z" })
            :meet(gg.slab({ 0, 0, 0 }, { { -0.84, 0.4 }, { -0.36, 1.12 }, { -0.12, 1.1 }, { 0.12, 0.74 }, { 0.02, 0.56 }, { -0.3, 0.4 } }, 3, { axis = "x", shading = "flat" }))
            :meet(gg.slab({ 0, 0, 0 }, { { -0.58, 0.55 }, { -0.58, 0.8 }, { -0.4, 1.0 }, { 0, 1.13 }, { 0.4, 1.0 }, { 0.58, 0.8 }, { 0.58, 0.55 }, { 0.26, 0.62 }, { 0, 0.5 }, { -0.26, 0.62 } }, 3))
        -- Slits go in only a little, to a dark face inside. All of it is flat, so a game draws few triangles.
        local core = visor:scaled(0.95, { 0, 0.1, 0.79 }):meet(gg.box({ 0, -0.6, 0.79 }, { 0.56, 0.8, 0.34 }, 0))
        local slit = gg.slab({ 0, -0.5, 0 }, K.outline(0, 0.79, 0.075, 0.27, 0.036), 1)
        local slits = slit + slit:moved({ 0.19, 0, -0.02 }) + slit:moved({ -0.19, 0, -0.02 })
        local comb = gg.slab({ 0, 0, 0 }, { { -0.42, 0.98 }, { -0.34, 1.2 }, { 0.1, 1.15 }, { 0.4, 1.02 }, { 0.5, 0.8 }, { 0, 0.8 } }, 0.15, { axis = "x", bevel = 0.045 })
        local fin = gg.slab({ 0, 0, 0 }, { { -0.3, 0.9 }, { -0.24, 1.12 }, { 0.16, 1.06 }, { 0.32, 0.9 }, { 0, 0.8 } }, 0.13, { axis = "x", bevel = 0.04 }):turned("y", 16, { 0, 0, 0.9 }):moved({ 0.33, 0, -0.01 }):mirrored()
        return {
            ramp(shell, color, -0.05, 1.25), ramp(cup, color, -0.4, 0.62), (ramp(visor, color, 0.25, 1.15) - slits) + core:paint("#33383e"), ramp(comb + fin, trim, 0.7, 1.2),
            ramp(gg.cylinder({ 0.55, -0.06, 0.62 }, { 0.62, -0.06, 0.62 }, 0.085, 0.07, 0.015):mirrored(), trim),
        }
    end,
}

-- How high each hat comes down on the hair.
local PRESSES = { straw = 0.68, rain = 0.68, wool = 0.6, flat = 0.7, scarf = 0, band = 1.1, kettle = 0.62, hood = 0, helm = 0, pointed = 0.96, horned = 0.76, puff = 2 }

-- `style` of `P.hats`, in ramps `color` and `trim`. `press` is how high one of your own comes down on the hair.
function person.hat(self, style, color, trim, press)
    local made = kind(P.hats, style, "hat")
    for _, shape in several(made(color, trim)) do self:on_head(shape) end
    self.pressed = press or PRESSES[style] or false
    return self
end

------------------------------------------------------------------------------------------------ Over the coat

-- What goes over a coat is cut to it.
local function over_coat(self, what) return self.coat_points or error(`{what} goes over a coat: call \`coat\` before it`) end

-- An apron from the chest down to `hem`, with a bib unless `low`, straps and a pocket. `ties` and `pocket` are ramps.
function person.apron(self, color, how)
    how = K.settings(how, "hem, low, ties, pocket", "an apron")
    over_coat(self, "an apron")
    local points = {}
    for i, point in self.coat_points do points[i] = point end
    local hem = how.hem or math.max(self.hem - 0.02, 0.1)
    points[#points] = { points[#points][1] + 0.005, hem }
    local whole = self:barrel(points, 0.028)
    local half = 0.24 * self.wide + self.belly * 0.05
    local front = gg.slab({ 0, 0, 0 }, { { -half * 1.25, -1 }, { -half * 1.2, 0.56 }, { -half * 0.72, 0.62 }, { -half * 0.62, 0.87 }, { half * 0.62, 0.87 }, { half * 0.72, 0.62 }, { half * 1.2, 0.56 }, { half * 1.25, -1 } }, 3)
    local cloth = whole:meet(front):meet(gg.box({ 0, -1, 0 }, { 3, 1.9, 3 }))
    local waist = if how.low then 0.47 else 0.57
    if how.low then cloth = cloth:below(waist - 0.01) end
    self:on_body(ramp(cloth, color, hem - 0.1, 0.9), self.bends or STIFF, self.soft or 0.09)
    local strings = self:barrel({ { 0.32, waist }, { 0.335, waist - 0.06 } }, 0.034)
    self:on_body(ramp(strings, how.ties or color, 0.3, 0.6), self.bends or STIFF, self.soft or 0.09):coarse(0.9)
    if not how.low then
        local strap = self:barrel(self.coat_points, 0.022):meet(gg.box({ half * 0.5, 0, 0.9 }, { 0.07, 3, 0.24 }, 0.01)):mirrored()
        self:on_body(ramp(strap, how.ties or color, 0.4, 1), "chest")
    end
    if how.pocket then
        local pocket = self:barrel(points, 0.045):meet(gg.box({ 0, -1, 0.41 }, { 0.26 * self.wide, 1.9, 0.13 }, 0.02))
        self:on_body(ramp(pocket, how.pocket), self.bends or STIFF, self.soft or 0.09)
    end
    return self
end

-- A waistcoat or a jerkin, open down the front, over a shirt.
function person.vest(self, color, hem)
    hem = hem or 0.36
    local points = coat_to(hem, 1.02)
    local whole = self:barrel(points, 0.024):below(0.94) - gg.slab({ 0, -1, 0 }, { { -0.05, 0 }, { -0.05, 0.6 }, { -0.13, 1.1 }, { 0.13, 1.1 }, { 0.05, 0.6 }, { 0.05, 0 } }, 2)
    self.hem, self.coat_points = hem, points
    return self:on_body(ramp(whole, color, hem - 0.08, 0.96), self.bends or STIFF, self.soft or 0.09)
end

-- A cape down the back to `hem`, which swings, `torn` along its foot or straight, held by a collar in `trim`.
function person.cape(self, color, how)
    how = K.settings(how, "hem, torn, trim", "a cape")
    local hem, high = how.hem or 0.16, self.high
    local wide = self.wide
    -- A sheet bent round the back.
    local sheet = function(by)
        return gg.lathe({ 0, 0, 0 }, { { 0, 1 }, { 0.2 * wide + by, 1 }, { 0.32 * wide + by, 0.86 }, { 0.39 * wide + by, 0.6 }, { 0.42 * wide + by, hem - 0.05 }, { 0, hem - 0.05 } }, { rounded = 0.005, smooth = true }):scaled({ 1, 0.94, 1 }, { 0, 0, 0 })
    end
    -- Thick enough to mesh whole at a game's step.
    local cloth = (sheet(0.04) - sheet(-0.06)):meet(gg.box({ 0, 1.03, 0.5 }, { 0.8 * wide, 2, 1.1 }, 0.03))
    if how.torn then
        for i, notch in { { -0.3, 0.05 }, { -0.17, 0.09 }, { 0, 0.04 }, { 0.13, 0.1 }, { 0.29, 0.06 } } do
            cloth = cloth - gg.slab({ notch[1] * wide, 0.5, hem }, { { -0.1, -0.2 }, { 0.012 * (i % 3), notch[2] }, { 0.1, -0.2 } }, 1.4)
        end
        cloth = cloth:above(hem - 0.05)
    else
        cloth = cloth:above(hem)
    end
    local bones = {}
    for i = 1, 3 do
        local z = function(n) return mix(0.96, hem, n / 3) * high end
        bones[i] = `cape{i}`
        self.b.bones[bones[i]] = { { 0, 0.3 * high, z(i - 1) }, { 0, (0.3 + 0.03 * i) * high, z(i) }, if i == 1 then "chest" else `cape{i - 1}`, loose = 0.3 + 0.12 * i }
    end
    cloth = ramp(cloth, color, hem - 0.05, 0.95)
    self:on_body(cloth, bones, 0.12)
    self:coarse(1.2)
    local collar = gg.torus({ 0, 0.01, 0.965 }, 0.235, 0.05):scaled({ wide, 0.95 * self.slim, 1 }, { 0, 0.01, 0.965 })
    return self:on_body(ramp(collar, how.trim or color, 0.85, 1.02), "chest")
end

-- A mantle of fat tufts of fur round the shoulders and the back, open in front.
function person.mantle(self, color)
    local tufts = {}
    for _, t in { { 0.2, -0.22, 0.89, 0.085 }, { 0.34, -0.15, 0.91, 0.11 }, { 0.43, 0, 0.93, 0.125 }, { 0.37, 0.17, 0.9, 0.12 }, { 0.2, 0.26, 0.89, 0.12 }, { 0, 0.28, 0.88, 0.13 } } do
        local tuft = gg.ellipsoid({ t[1] * (0.4 + 0.52 * self.wide), t[2], t[3] }, { t[4] * 1.1, t[4], t[4] * 0.85 })
        table.insert(tufts, if t[1] > 0 then tuft:mirrored() else tuft)
    end
    return self:on_body(ramp(gg.join(tufts, 0.015), color or "fur", 0.8, 1.02), "chest")
end

-- A scarf wound at the neck, with an end that hangs in front.
function person.neckerchief(self, color)
    local roll = gg.torus({ 0, -0.01, 0.945 }, 0.225, 0.062):scaled({ self.wide, 0.98 * self.slim, 1 }, { 0, -0.01, 0.945 })
    local tail = gg.box({ 0.09, -0.3, 0.8 }, { 0.12, 0.05, 0.26 }, 0.02):turned("x", -12, { 0.09, -0.3, 0.9 })
    return self:on_body(ramp(roll, color, 0.84, 1), "chest"):on_body(ramp(tail, color), "chest")
end

-- A shawl round the shoulders, open in front, in `color` with an edge of `trim`. A closed one of a pale color reads
-- as a beard from above.
function person.shawl(self, color, trim)
    local made = function(by, low)
        return self:barrel({ { 0.17, 1.0 }, { 0.285, 0.93 }, { 0.36, 0.8 }, { 0.375, low } }, by, 0.9)
    end
    local v = gg.slab({ 0, 0, 0 }, { { -1, 0.72 }, { -0.2, 0.6 }, { 0, 0.5 }, { 0.2, 0.6 }, { 1, 0.72 }, { 1, 2 }, { -1, 2 } }, 3)
    local gap = gg.slab({ 0, -1, 0 }, { { -0.2, 0 }, { -0.12, 1.2 }, { 0.12, 1.2 }, { 0.2, 0 } }, 2)
    self:on_body(ramp(made(0.012, 0.5):meet(v) - gap, color, 0.5, 1), { "chest", "upper.l", "upper.r" }, 0.05)
    if trim then
        local edge = made(0.024, 0.5):meet(v) - v:moved({ 0, 0, 0.055 }) - gap
        self:on_body(ramp(edge, trim, 0.4, 0.8), { "chest", "upper.l", "upper.r" }, 0.05)
    end
    return self
end

-- Plates over the coat: `chest`, `shoulders`, `arms`, `knees`, each a ramp or left out. `straps` hold them.
function person.armor(self, how)
    K.settings(how, "chest, trim, shoulders, arms, knees, straps", "armor")
    local s, e, w, k = self:joint("shoulder"), self:joint("elbow"), self:joint("wrist"), self:joint("knee")
    local wide = 0.55 + 0.45 * self.wide
    if how.chest then
        local plate = self:barrel({ { 0.2, 0.97 }, { 0.25, 0.9 }, { 0.29, 0.74 }, { 0.31, 0.6 }, { 0.3, 0.55 } }, 0.022)
        -- A keel down its middle, and lines where its plates meet.
        local keel = gg.slab({ 0, 0, 0 }, { { -0.18, 0.93 }, { -0.33, 0.74 }, { -0.35, 0.6 }, { -0.2, 0.56 } }, 0.05, { axis = "x", bevel = 0.015 })
        self:on_body(ramp(plate, how.chest, 0.4, 1), "chest"):on_body(ramp(keel, how.trim or how.chest, 0.3, 0.95), "chest")
    end
    if how.shoulders then
        local cup = gg.ellipsoid({ 0, 0, 0 }, { 0.155, 0.17, 0.13 }):above(-0.03) + gg.lathe({ 0, 0, 0 }, { { 0, 0.02 }, { 0.17, 0.02 }, { 0.19, -0.05 }, { 0, -0.05 } }, { rounded = 0.012 })
        self:on_body(ramp(cup:scaled(wide, { 0, 0, 0 }):turned("y", 34):moved({ s[1] + 0.04, s[2], s[3] + 0.03 }), how.shoulders, 0.75, 1.05):mirrored(), { "upper.l", "upper.r" }, 0.01)
    end
    local at = function(a, b, t) return { mix(a[1], b[1], t), mix(a[2], b[2], t), mix(a[3], b[3], t) } end
    if how.arms then
        local guard = post(at(e, w, 0.12), at(e, w, 1.02), 0.106 * wide, 0.135 * wide, 0.02)
        self:on_body(ramp(guard, how.arms, 0.45, 0.85):mirrored(), { "fore.l", "fore.r" }, 0.01)
    end
    if how.straps then
        self:on_body(ramp(post(at(s, e, 0.62), at(s, e, 0.86), 0.112 * wide, 0.114 * wide, 0.012), how.straps):mirrored(), { "upper.l", "upper.r" }, 0.01)
        self:on_body(ramp(post({ k[1], 0, k[3] + 0.06 }, { k[1], 0, k[3] + 0.12 }, 0.115 * wide, 0.115 * wide, 0.012), how.straps):mirrored(), { "thigh.l", "thigh.r" }, 0.01)
    end
    if how.knees then
        local cop = gg.box({ k[1], -0.075, k[3] - 0.01 }, { 0.15, 0.1, 0.15 }, 0.045)
        self:on_body(ramp(cop, how.knees):mirrored(), { "shin.l", "shin.r" }, 0.01)
    end
    return self
end

-- A pack on the back, with a roll of cloth on it and straps over the shoulders.
function person.pack(self, color, roll)
    over_coat(self, "a pack")
    local y = 0.3 * self.wide + 0.1
    self:on_body(ramp(gg.box({ 0, y, 0.7 }, { 0.42, 0.24, 0.42 }, 0.07), color), "chest")
    self:on_body(ramp(gg.box({ 0, y + 0.02, 0.8 }, { 0.45, 0.25, 0.14 }, 0.05), "belt"), "chest")
    if roll then self:on_body(ramp(gg.capsule({ -0.22, y, 0.98 }, { 0.22, y, 0.98 }, 0.085), roll), "chest") end
    local strap = self:barrel(self.coat_points, 0.02):meet(gg.box({ 0.15, 0, 0.85 }, { 0.07, 3, 0.4 }, 0.01)):mirrored()
    return self:on_body(ramp(strap, "belt", 0.5, 1), "chest")
end

-- A rosette on the right breast, its ribbon hanging: a small bright mark that breaks the symmetry.
function person.badge(self, color)
    local rose = gg.cylinder({ 0, 0.02, 0 }, { 0, -0.03, 0 }, 0.062, 0.055, 0.01) + gg.sphere({ 0.058, 0, 0 }, 0.026):around(8, "y")
    local ribbon = gg.box({ -0.018, 0.01, -0.09 }, { 0.036, 0.02, 0.12 }, 0.005):turned("y", 8) + gg.box({ 0.022, 0.012, -0.08 }, { 0.036, 0.02, 0.11 }, 0.005):turned("y", -8)
    local set = function(shape) return shape:turned("x", -12):moved({ -0.13, -0.27 * self.wide - 0.02, 0.83 }) end
    return self:on_body(set(ramp(ribbon, "white")), "chest"):on_body(set(ramp(rose, color)), "chest")
end

-- Round glasses, low on the nose.
function person.glasses(self, color)
    local z, x = self.eye.z - 0.025, self.eye.x
    local y = face(x, z) - 0.05
    local rim = gg.torus({ x, y, z }, 0.125, 0.016, "y"):mirrored()
    local bridge = gg.box({ 0, y, z + 0.01 }, { 0.15, 0.03, 0.028 }, 0.01) + gg.box({ 0.36, y + 0.16, z + 0.02 }, { 0.13, 0.36, 0.028 }, 0.01):turned("z", 38, { 0.31, y, z }):mirrored()
    return self:on_head((rim + bridge):paint(K.ramps[color or "brass"][2]))
end

-- A pouch at the belt, on the left.
function person.pouch(self, color, z)
    local at = 0.3 * self.wide + self.belly * 0.08
    local bag = gg.box({ 0, 0, 0 }, { 0.15, 0.11, 0.16 }, 0.045) + gg.box({ 0, -0.012, 0.045 }, { 0.16, 0.115, 0.07 }, 0.03)
    return self:on_body(ramp(bag:turned("z", 40):moved({ at * 0.72, -at * 0.76, (z or 0.5) - 0.08 }), color), "hips")
end

------------------------------------------------------------------------------------------------ Things to hold

-- Each is in body units, standing up z with its grip at the origin, its edge toward y, and fatter than life by half
-- to read at a small size. A blade's edge toward y is a line from the front: `turned_out` shows its flat. `P.side` is
-- the hand a thing is made for, "l" or "r", as `hold` calls it.
P.side = "r"

-- `shapes` leaning `lean` degrees out from their own side, `out` from the hand, and turned `turn` to show a flat.
function P.turned_out(shapes, turn, lean, out)
    local way = if P.side == "l" then 1 else -1
    for i, shape in shapes do shapes[i] = shape:turned("z", (turn or 0) * way):turned("y", (lean or 0) * way):moved({ (out or 0) * way, 0, 0 }) end
    return shapes
end

local function pole(low, high, color) return ramp(post({ 0, 0, low }, { 0, 0, high }, 0.038, 0.034, 0.01), color or "bark") end
P.things = {
    -- `turn` is how many degrees its flat turns to the front: 35 shows it and still cuts edge first.
    sword = function(blade, hilt, turn)
        local edge = gg.slab({ 0, 0, 0 }, { { -0.11, 0.14 }, { -0.11, 0.93 }, { 0, 1.18 }, { 0.11, 0.93 }, { 0.11, 0.14 } }, 0.075, { axis = "x", bevel = 0.03 })
        local guard = K.block({ 0, 0, 0.13 }, { 0.1, 0.36, 0.075 }, 0.02)
        return P.turned_out({ ramp(edge, blade or "iron", -0.2, 1.1), ramp(guard, "polish"), ramp(post({ 0, 0, -0.17 }, { 0, 0, 0.12 }, 0.035, 0.035, 0.01), hilt or "belt"), ramp(gg.sphere({ 0, 0, -0.19 }, 0.06), "polish") }, turn)
    end,
    -- Broad and short, its flat to the front.
    dagger = function(blade, trim)
        local edge = gg.slab({ 0, 0, 0 }, { { -0.085, 0.12 }, { -0.1, 0.48 }, { 0, 0.72 }, { 0.1, 0.48 }, { 0.085, 0.12 } }, 0.07, { axis = "x", bevel = 0.028 })
        local guard = K.block({ 0, 0, 0.11 }, { 0.09, 0.28, 0.07 }, 0.018)
        local grip = gg.cylinder({ 0, 0, -0.14 }, { 0, 0, 0.1 }, 0.038, 0.038, 0.01)
        return P.turned_out({ ramp(edge, blade or "polish", -0.1, 0.7), ramp(guard, trim or "brass"), ramp(grip, "belt"), ramp(gg.sphere({ 0, 0, -0.16 }, 0.055), trim or "brass") }, 35, 16, 0.045)
    end,
    -- A great axe, its bit toward the outside and a spike behind. Carry it "up".
    axe = function(blade)
        local bit = gg.slab({ 0, 0, 0 }, { { -0.02, 1.13 }, { -0.16, 1.2 }, { -0.33, 1.36 }, { -0.39, 1.14 }, { -0.37, 0.92 }, { -0.27, 0.74 }, { -0.14, 0.93 }, { -0.02, 0.97 } }, 0.085, { axis = "y", bevel = 0.03 })
        local spike = gg.slab({ 0, 0, 0 }, { { 0.02, 1.13 }, { 0.17, 1.05 }, { 0.02, 0.97 } }, 0.085, { axis = "y", bevel = 0.02 })
        local made = { ramp(post({ 0, 0, -0.45 }, { 0, 0, 1.22 }, 0.042, 0.038, 0.01), "bark"), ramp(bit + spike, blade or "polish", 0.7, 1.35), ramp(gg.cylinder({ 0, 0, 0.94 }, { 0, 0, 1.17 }, 0.065, 0.065, 0.012), "iron") }
        for i, shape in made do
            made[i] = (if P.side == "l" then shape:turned("z", 180) else shape):scaled({ 1.18, 1.18, 1.08 }, { 0, 0, 0 })
        end
        return P.turned_out(made, 0, 0, 0.05)
    end,
    -- A wizard's, a stone in the claw at its head that glows in `color`. It's held out past a brim. Carry it "up".
    staff = function(color, wood)
        color = color or "#5cc8ff"
        local pole = gg.tube({ { 0, 0, -0.42, 0.036 }, { 0.015, 0, 0.3, 0.042 }, { -0.01, 0, 0.82, 0.044 }, { 0, 0, 1.0, 0.052 } })
        local claw = gg.tube({ { 0, 0, 0.98, 0.05 }, { 0.12, 0, 1.07, 0.042 }, { 0.13, 0, 1.2, 0.034 }, { 0.08, 0, 1.29, 0.018 } })
        color = K.hue(color)
        local stone = gg.sphere({ 0, 0, 1.18 }, 0.105):paint(gg.mix(color, "#ffffff", 0.35)):surface{ glow = 1.2, glow_color = color }
        return P.turned_out({ ramp(pole + claw + claw:mirrored(), wood or "bark", -0.4, 1.3), stone }, 0, 12, 0.07)
    end,
    -- A cook's, soup in it. Carry it "up".
    ladle = function(fill)
        local bowl = gg.sphere({ 0, -0.02, 0.77 }, 0.15):below(0.79) - gg.sphere({ 0, -0.02, 0.8 }, 0.115)
        return P.turned_out({ ramp(gg.cylinder({ 0, 0, -0.2 }, { 0, 0, 0.66 }, 0.04, 0.036, 0.01), "bark"), ramp(bowl, "polish", 0.55, 0.85), ramp(gg.cylinder({ 0, -0.02, 0.76 }, { 0, -0.02, 0.805 }, 0.12, 0.12, 0.008), fill or "gold") }, 0, 10, 0.05)
    end,
    spear = function(head) return { pole(-0.44, 1.2), ramp(gg.slab({ 0, 0, 0 }, { { -0.03, 1.12 }, { -0.1, 1.24 }, { 0, 1.52 }, { 0.1, 1.24 }, { 0.03, 1.12 } }, 0.06, { axis = "x", bevel = 0.025 }), head or "polish"), ramp(gg.cylinder({ 0, 0, 1.06 }, { 0, 0, 1.15 }, 0.055, 0.05, 0.01), "brass") } end,
    -- A bow for the left hand, its string toward the back.
    bow = function(wood, tips)
        local limb = gg.tube({ { 0, -0.02, 0, 0.045 }, { 0, -0.05, 0.22, 0.042 }, { 0, 0.03, 0.5, 0.034 }, { 0, 0.14, 0.64, 0.022 } })
        local string = gg.box({ 0, 0.135, 0 }, { 0.016, 0.016, 1.26 }, 0)
        local grip = post({ 0, -0.02, -0.09 }, { 0, -0.02, 0.09 }, 0.055, 0.055, 0.01)
        return P.turned_out({ ramp(limb:mirrored("z"), wood or "bark"), string:paint("#f5efe0"), ramp(grip, tips or "belt") }, 25)
    end,
    hammer = function()
        return { pole(-0.12, 0.5), ramp(K.block({ 0, 0, 0.5 }, { 0.17, 0.36, 0.18 }, 0.03), "iron") }
    end,
    fork = function()
        local tines = gg.tube({ { 0, 0, 0.94, 0.026 }, { 0, 0.15, 0.98, 0.026 }, { 0, 0.16, 1.12, 0.026 }, { 0, 0.15, 1.34, 0.014 } })
        tines = tines + tines:turned("z", 180) + post({ 0, 0, 0.92 }, { 0, 0, 1.34 }, 0.026, 0.014)
        return { pole(-0.44, 0.96), ramp(tines, "iron", 0.7, 1.35) }
    end,
    hoe = function() return { pole(-0.5, 0.95), ramp(K.block({ 0, -0.09, 0.93 }, { 0.2, 0.24, 0.05 }, 0.015), "iron") } end,
    cane = function() return { ramp(gg.tube({ { 0, 0, -0.42, 0.028 }, { 0, 0, 0.1, 0.034 }, { 0, -0.02, 0.2, 0.036 }, { 0, -0.1, 0.24, 0.036 }, { 0, -0.17, 0.19, 0.034 } }), "bark") } end,
    basket = function(color, fill)
        local bowl = gg.lathe({ 0, 0, -0.3 }, { { 0, 0 }, { 0.15, 0 }, { 0.21, 0.2 }, { 0.17, 0.2 }, { 0.13, 0.05 }, { 0, 0.05 } }, { rounded = 0.012 })
        local rim = gg.torus({ 0, 0, -0.1 }, 0.195, 0.03)
        local handle = gg.torus({ 0, 0, -0.12 }, 0.17, 0.022, "y"):above(-0.12)
        local eggs = gg.sphere({ 0.07, 0.03, -0.13 }, 0.085) + gg.sphere({ -0.08, 0.04, -0.13 }, 0.085) + gg.sphere({ 0, -0.08, -0.13 }, 0.085)
        return { ramp(bowl, color or "tan", -0.35, -0.05), ramp(rim + handle, "belt", -0.2, 0.1), ramp(eggs, fill or "red") }
    end,
    -- A shield of a flat top and a round foot, its face toward x, held on the forearm.
    shield = function(face_color, rim)
        local outline = function(by) return { { -0.33 + by, 0.38 - by }, { 0.33 - by, 0.38 - by }, { 0.33 - by, -0.06 }, { 0.27 - by * 0.8, -0.25 + by * 0.4 }, { 0.13, -0.38 + by * 0.9 }, { 0, -0.42 + by }, { -0.13, -0.38 + by * 0.9 }, { -0.27 + by * 0.8, -0.25 + by * 0.4 }, { -0.33 + by, -0.06 } } end
        local bent = function(by) return gg.cylinder({ -0.62, 0, -1 }, { -0.62, 0, 1 }, 0.74 + by) end
        local plate = function(by, out) return gg.slab({ 0, 0, 0 }, outline(by), 3, { axis = "x" }):meet(gg.box({ 1, 0, 0 }, { 2.4, 3, 3 })):meet(bent(out)) - bent(-0.05) end
        return { ramp(plate(0, 0.03) - gg.slab({ 0.5, 0, 0 }, outline(0.075), 1, { axis = "x" }):meet(gg.box({ 1, 0, 0 }, { 2, 3, 3 })), rim or "polish"), ramp(plate(0.06, 0), face_color or "belt") }
    end,
}

local function thing(name) return kind(P.things, name, "thing to hold") end

-- What's in the hands is put down in these clips, which need both.
local BUSY = { without = { "sleep", "eat", "carry", "hold" } }

-- `name` of `P.things` in hand `side`, "l" or "r". More settings go to the thing. A shield goes on the forearm.
function person.hold(self, side, name, ...)
    P.side = side
    if side ~= "l" and side ~= "r" then error(`a hand is "l" or "r", its own left or right, not {tostring(side)}`) end
    local made = gg.apart(several(thing(name)(...)))
    if name == "shield" then
        if side == "r" then made = made:turned("z", 180) end
        return self:put("shield." .. side, made:moved({ if side == "r" then -0.05 else 0.05, 0, 0 }), BUSY)
    elseif name == "basket" then
        return self:put("hand." .. side, made, BUSY)
    end
    return self:put("held." .. side, made, BUSY)
end

------------------------------------------------------------------------------------------------ Hair and hats for work

-- Fat locks on `whole`, a head of hair: where each stands, which way it leans, left and back in degrees, and its size.
function P.locks(whole, list)
    for _, lock in list do
        local spike = gg.cylinder({ 0, 0, -0.1 }, { 0, 0, 0.3 }, 0.2, 0.05, 0.03):scaled({ 1, 0.75, 1 }, { 0, 0, 0 }):scaled(lock[6] or 1, { 0, 0, 0 })
        whole = whole:blend(spike:turned("x", -lock[5]):turned("y", lock[4]):moved({ lock[1], lock[2], lock[3] }), 0.03)
    end
    return whole
end

-- Hair close to the head, off the face from `line` down, to `nape` behind and `side` before the ears: what locks grow on.
P.mop = mop

-- Swept up off the brow and to its left, for a hero.
P.hairs.swept = function(flat)
    local close = mop(0.78, 0.46, 0.18, 0.045)
    if flat then return close end
    return P.locks(close, {
        { -0.3, -0.3, 0.84, 54, -50, 1.05 }, { -0.02, -0.34, 0.88, 58, -48, 1.3 }, { 0.26, -0.28, 0.86, 70, -32, 1.2 },
        { -0.16, -0.04, 0.95, 46, 4, 1.15 }, { 0.2, 0.02, 0.94, 60, 14, 1.15 }, { 0.02, 0.28, 0.84, 30, 58, 1.15 },
        { -0.3, 0.26, 0.66, -30, 84, 1 }, { 0.3, 0.26, 0.64, 40, 88, 1 }, { 0, 0.36, 0.44, 8, 108, 1 },
    })
end

-- A hard hat, its peak short and in front alone, so that the face shows from the side too.
P.hats.hard = function(color, trim)
    color = color or "gold"
    local dome = gg.lathe({ 0, 0, 0 }, { { 0, 0.42 }, { 0.2, 0.39 }, { 0.38, 0.28 }, { 0.49, 0.08 }, { 0.5, -0.02 }, { 0, -0.02 } }, { rounded = 0.02 })
    local rim = gg.lathe({ 0, 0, 0 }, { { 0, 0.05 }, { 0.53, 0.05 }, { 0.545, -0.03 }, { 0, -0.03 } }, { rounded = 0.012 })
    local peak = gg.ellipsoid({ 0, -0.46, 0.01 }, { 0.4, 0.27, 0.05 }):turned("x", 8, { 0, -0.4, 0.01 })
    local ridge = gg.box({ 0, 0, 0.34 }, { 0.13, 0.66, 0.2 }, 0.04)
    local set = function(shape) return shape:scaled({ 1.07, 1, 1 }, { 0, 0, 0 }):turned("x", -12):moved({ 0, 0.05, 0.75 }) end
    return { set(ramp(dome, color)), set(ramp(rim + peak, color, -0.12, 0.08)), set(ramp(ridge, trim or color, 0.1, 0.46)) }
end
PRESSES.hard = 0.74

-- A miner's, with a brim all round and a lamp in a ring on its front.
P.hats.miner = function(color, trim)
    color = color or "gold"
    local bowl = gg.lathe({ 0, 0, 0 }, { { 0, 0.46 }, { 0.22, 0.43 }, { 0.41, 0.3 }, { 0.5, 0.08 }, { 0.5, 0 }, { 0, 0 } }, { rounded = 0.03, smooth = true })
    local ridge = gg.box({ 0, 0, 0.36 }, { 0.15, 0.74, 0.24 }, 0.05)
    local brim = gg.lathe({ 0, 0, 0 }, { { 0, 0.06 }, { 0.52, 0.06 }, { 0.62, 0.01 }, { 0.62, -0.05 }, { 0.48, -0.03 }, { 0, -0.03 } }, { rounded = 0.015 })
    local peak = gg.ellipsoid({ 0, -0.5, 0.0 }, { 0.42, 0.26, 0.055 })
    local set = function(shape) return shape:scaled({ 1.07, 1, 1 }, { 0, 0, 0 }):turned("x", -8):moved({ 0, 0.03, 0.7 }) end
    return {
        set(ramp(bowl + ridge, color, 0, 0.48)), set(ramp(brim:blend(peak, 0.05), color, -0.12, 0.09)),
        set(ramp(K.disc(12, { 0, -0.53, 0.2 }, 0.17, 0.2, "y"), trim or "steel")),
        set(K.disc(12, { 0, -0.64, 0.2 }, 0.12, 0.05, "y"):paint("#fffbe0")),
    }
end
PRESSES.miner = 0.68

------------------------------------------------------------------------------------------------ Work, scarves and idles

-- A pick, its points along y.
P.things.pick = function(head, wood)
    local iron = gg.slab({ 0, 0, 0 }, { { -0.42, 0.55 }, { -0.3, 0.69 }, { -0.12, 0.76 }, { 0.12, 0.76 }, { 0.3, 0.69 }, { 0.42, 0.55 }, { 0.27, 0.6 }, { 0.1, 0.64 }, { -0.1, 0.64 }, { -0.27, 0.6 } }, 0.11, { axis = "x", bevel = 0.025 })
    return {
        ramp(gg.cylinder({ 0, 0, -0.14 }, { 0, 0, 0.72 }, 0.045, 0.045, 0.012), wood or "copper"),
        ramp(iron, head or "steel", 0.4, 0.8), ramp(K.block({ 0, 0, 0.7 }, { 0.14, 0.16, 0.17 }, 0.02), "stone"),
    }
end

-- `name` of `P.things` as a tool: in the right hand in `clip`, a name or a list of them, and on the back in the rest.
function person.tool(self, name, clip, ...)
    P.side = "r"
    local made = gg.apart(several(thing(name)(...)))
    self:put("held.r", made, { only = clip })
    return self:put("back", made:turned("z", 50):moved({ 0, 0.36, -0.3 }):turned("y", 20):moved({ -0.05, 0, 0.24 }), { without = clip })
end

-- A fat scarf wound at the neck, whose two ends fly behind on bones of their own. The lower end is in ramp `under`.
function person.scarf(self, color, under)
    self:on_body(ramp(gg.torus({ 0, -0.01, 0.955 }, 0.24, 0.075):scaled({ self.slim, 0.98 * self.slim, 1 }, { 0, -0.01, 0.955 }), color, 0.86, 1.03), "chest")
    local high = self.high
    local function sized(at) return { at[1] * high, at[2] * high, at[3] * high } end
    for i, tail in {
        { { -0.2, 0.16, 0.98 }, { -0.22, 0.5, 1.06 }, { -0.22, 0.84, 0.98 }, { -0.22, 1.16, 1.04 } },
        { { -0.12, 0.18, 0.93 }, { -0.12, 0.46, 0.9 }, { -0.1, 0.72, 0.78 }, { -0.1, 0.94, 0.76 } },
    } do
        local bones, cloth = {}, nil
        for n = 1, 3 do
            local a, b = tail[n], tail[n + 1]
            bones[n] = `scarf{i}{n}`
            self.b.bones[bones[n]] = { sized(a), sized(b), if n == 1 then "chest" else bones[n - 1], loose = 0.3 + 0.15 * n }
            local up, on = math.deg(math.atan2(b[3] - a[3], b[2] - a[2])), math.sqrt((b[2] - a[2]) ^ 2 + (b[3] - a[3]) ^ 2)
            local piece = gg.box({ 0, on / 2, 0 }, { 0.07, on + 0.06, 0.17 + 0.02 * n }, 0.03):turned("x", up):moved(a)
            cloth = if cloth then cloth:blend(piece, 0.03) else piece
        end
        self:on_body(ramp(cloth, if i == 1 then color else under or color, tail[4][3] - 0.12, tail[1][3] + 0.14), bones, 0.1)
    end
    return self
end

-- 0 to 1 and back to 0 between `from` and `to`, easing at both ends and holding between.
function P.pulse(t, from, to, ease)
    ease = ease or 0.05
    local function up(x) x = math.clamp(x, 0, 1) return x * x * (3 - 2 * x) end
    return up((t - from) / ease) * up((to - t) / ease)
end

-- Turns `bone` of `pose` by as many degrees more about x, y and z.
function P.turn(pose, bone, x, y, z)
    local had = pose[bone] or {}
    local turn = had.turn or { 0, 0, 0 }
    had.turn = { turn[1] + x, turn[2] + y, turn[3] + z }
    pose[bone] = had
end

-- Points `bone` of `pose` toward `to` by `share`, from where it was.
function P.aim(pose, bone, to, share)
    local had = pose[bone] or {}
    local from, s = had.aim or { 0, 0, -1 }, share or 1
    had.aim = { mix(from[1], to[1], s), mix(from[2], to[2], s), mix(from[3], to[3], s) }
    pose[bone] = had
end

-- An idle of its own, over `breaths` breaths, 2 unless given. `blinks` are when its eyes shut, from 0 to 1 through the
-- whole. `change(pose, t)` adds what this person does as it stands, by `P.turn`, `P.aim` and `P.pulse`.
person.idle = fitted(function(self, how)
    how = K.settings(how, "breaths, blinks, change", "an idle")
    local breaths, blinks, change = how.breaths or 2, how.blinks or {}, how.change
    local made = self.b.clips.idle
    if #blinks > 0 then
        -- The usual lids show in `sleep` alone. These are too small to see until they shut.
        local high = self.high + self.eye.z * self.head
        self.b.bones.blink = { { 0, 0, high }, { 0, 0, high + 0.1 }, "head", only = "idle" }
        lay(self, lids(self, 0.018), "blink")
    end
    self.b.clips.idle = function()
        local all, clip = {}, nil
        for n = 0, breaths - 1 do
            clip = made()
            for _, pose in clip.poses do
                pose[1] = (n + pose[1]) / breaths
                if change then change(pose, pose[1]) end
                if #blinks > 0 then pose.eyes, pose.blink = { scale = 1 }, { scale = 0.01 } end
                for _, at in blinks do
                    if math.abs(pose[1] - at) < 0.6 / (breaths * #clip.poses) then pose.eyes, pose.blink = { scale = 0.01 }, { scale = 1 } end
                end
                table.insert(all, pose)
            end
        end
        return { seconds = clip.seconds * breaths, poses = all }
    end
    return self
end)

for name, takes in {
    on_head = "shape, bone?", on_body = "shape, bone, soft?", put = "place, shape, shows?", joint = "name", hair = "style, color", beard = "style, color",
    hat = "style, color?, trim?, press?", coat = "color, how?", sleeves = "color, kind?, cuffs?", hands = "color?", trousers = "color, short?",
    boots = "color, tall?, top?", belt = "color, buckle?, z?, tall?", apron = "color, how?", vest = "color, hem?", cape = "color, how?", mantle = "color?",
    neckerchief = "color", shawl = "color, trim?", armor = "how", pack = "color, roll?", badge = "color", glasses = "color?", pouch = "color, z?",
    hold = "side, name", tool = "name, clip", scarf = "color, under?", doff = "clips, wear",
} do person[name] = K.takes(name, takes, if name == "beard" or name == "hat" or name == "glasses" then fitted(person[name]) else person[name], true) end

return K.strict(P, "gg.people")
