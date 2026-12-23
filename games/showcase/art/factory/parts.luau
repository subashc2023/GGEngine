-- What the factory's machines share, from the low-poly kit: one color for what each does, steel for what holds
-- it, and the hoods that swallow the belts' ends.
--
-- | Color | Who |
-- |---|---|
-- | `gold` | The miners |
-- | `red` | The smelter |
-- | `blue` | The generator |
-- | `green` | The packer, where goods leave |
local K = gg.toys
local P = { K = K }

-- How wide a belt is over its rails, how high they stand and how high its bed is: whole pixels at 64 a metre, so that
-- its edges stay sharp.
P.belt = { wide = 0.875, rail = 0.125, bed = 0.0625 }

-- What glows: a fire's heart, its flames and a lamp. The studio's light leaves it its own color.
function P.lit(shape, color, glow)
    return shape:paint(color):surface{ glow = glow or 1, glow_color = color }
end

-- A hood over a belt's end, at `x` along it: a steel tunnel in a collar, dark inside.
function P.hood(x, long, tall)
    local wide, thick = P.belt.wide + 0.14, 0.09
    local shell = K.block({ x, 0, tall / 2 }, { long, wide, tall }, 0.06)
    local hole = gg.box({ x, 0, (tall - thick) / 2 - 0.1 }, { long * 2, wide - thick * 2, tall - thick + 0.2 }, 0)
    local dark = gg.box({ x, 0, (tall - thick) / 2 }, { long * 0.5, wide - thick * 2, tall - thick }, 0):paint(K.flat.ink)
    return K.ramp(shell - hole, "stone", 0, tall * 1.1), dark
end

-- A bolt's head on a front that faces -y.
function P.bolt(x, y, z, r)
    return K.ramp(K.disc(6, { x, y, z }, r or 0.045, 0.05, "y"), "steel")
end

-- A lightning mark's outline round `(x, z)`, `tall` high.
function P.spark(x, z, tall)
    local s = tall / 2
    local points = { { 0.18, 1 }, { -0.5, -0.12 }, { -0.06, -0.12 }, { -0.22, -1 }, { 0.5, 0.2 }, { 0.06, 0.2 }, { 0.5, 1 } }
    for i, p in points do
        points[i] = { x + p[1] * s, z + p[2] * s }
    end
    return points
end

return P
