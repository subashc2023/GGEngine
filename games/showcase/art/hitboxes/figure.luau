-- What both fighters are made with, over a bare `gg.biped`: a skin without its open hands, closed fists, and
-- a face drawn as a painted sprite's, all heavy lids and brows.
local figure = {}

-- The body's skin but its hands, with `more` melted into it: muscles, each on its bone.
function figure.skin(b, more, reach)
    local skin = b:cover({ "head", "neck", "trunk", "upper", "fore", "thigh", "shin" }, 0)
    return if more then skin:blend(more, reach or 0.03) else skin
end

-- A fist on each hand, `size` across its knuckles: four curled fingers and a thumb over them.
function figure.fists(b, size, color, crease)
    local at = b.at["wrist.l"]
    local fist = gg.box({ 0, 0, -size * 0.5 }, { size * 0.74, size * 0.96, size * 0.92 }, size * 0.26)
    for i = -1.5, 1.5 do
        fist = fist:blend(gg.capsule({ size * 0.12, i * size * 0.235, -size * 0.9 }, { -size * 0.3, i * size * 0.235, -size * 0.8 }, size * 0.15), size * 0.05)
    end
    local thumb = gg.capsule({ -size * 0.2, -size * 0.46, -size * 0.3 }, { -size * 0.4, -size * 0.1, -size * 0.66 }, size * 0.13)
    fist = fist:blend(thumb, size * 0.04):paint(color):lined(gg.bands(size * 0.235, size * 0.03, "y"), crease)
    local left = fist:turned("z", 25):moved({ at[1], at[2], at[3] + size * 0.05 }):bone("hand.l")
    return left:mirrored()
end

-- A face on `b`, its measures shares of the head: `wide` and `tall`, half an eye's. `set` has `brow`, how heavy,
-- `stern`, how it slopes, and the colors `hair`, `lips` and `iris`.
function figure.face(b, set)
    local m = b.measures
    local head = m.head
    local on = function(x, z, off)
        local up = m.chin + head * z
        return { head * x, b.skin:touch({ head * x, -2, up }, { 0, 1, 0 })[2] - head * (off or 0), up }
    end
    local line = function(points)
        local made = {}
        for i, p in points do
            local at = on(p[1], p[2], p[4] or 0.008)
            made[i] = { at[1], at[2], at[3], head * p[3] }
        end
        return gg.tube(made)
    end
    local x, z, wide, tall = set.x or 0.175, set.z or 0.46, set.wide, set.tall
    local white = gg.ellipsoid({ 0, 0, 0 }, { head * wide, head * 0.035, head * tall }):turned("y", -8):turned("z", 18):moved(on(x, z, -0.008)):paint("#fffaf0")
    local iris = gg.ellipsoid(on(x + 0.006, z - 0.004, 0.018), { head * tall * 0.74, head * 0.026, head * tall * 0.98 }):paint(set.iris or "night")
    local lash = line({ { x - wide * 1.02, z + tall * 0.35, 0.016, 0.024 }, { x, z + tall * 1.02, 0.026, 0.03 }, { x + wide * 1.1, z + tall * 0.75, 0.018, 0 } }):paint("night")
    local s = set.stern
    local brow = line({
        { x - wide * 1.1, z + tall + 0.055 - 0.02 * s, 0.024 * set.brow, 0.016 }, { x + wide * 0.2, z + tall + 0.085, 0.03 * set.brow, 0.012 }, { x + wide * 1.3, z + tall + 0.07 + 0.014 * s, 0.011 * set.brow, 0 },
    }):paint(set.hair)
    local parts = { white:mirrored(), iris:mirrored(), lash:mirrored(), brow:mirrored() }
    if set.lips then table.insert(parts, line({ { -0.085, 0.165, 0.012, 0.004 }, { 0, 0.15, 0.02, 0.008 }, { 0.085, 0.165, 0.012, 0.004 } }):paint(set.lips)) end
    return gg.apart(parts):bone("head")
end

return figure
