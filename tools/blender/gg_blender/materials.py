# SPDX-License-Identifier: GPL-3.0-or-later
"""Procedural materials for terrain: grounds, floors and roofs that repeat every tile, stone, bark,
wood, boards and leaves.

Each is one Principled BSDF fed by noise, which `gg.bake` turns into images. Colors are linear
RGB. A `seed` moves the noise, so two seeds of one kind differ while keeping their look.
"""

import bpy

from .field import torus

# Ground kinds' colors (dark, light, speck), roughness and how strong their bump is.
GROUNDS = {
    "grass": ((0.035, 0.09, 0.02), (0.09, 0.2, 0.035), (0.16, 0.22, 0.05), 0.9, 0.4),
    "dirt": ((0.08, 0.045, 0.022), (0.17, 0.1, 0.05), (0.24, 0.2, 0.16), 0.95, 0.5),
    "sand": ((0.42, 0.33, 0.19), (0.6, 0.5, 0.3), (0.35, 0.28, 0.18), 0.9, 0.25),
    "stone": ((0.12, 0.12, 0.11), (0.3, 0.29, 0.27), (0.05, 0.05, 0.05), 0.8, 0.7),
    "snow": ((0.62, 0.66, 0.72), (0.86, 0.88, 0.92), (0.7, 0.75, 0.82), 0.6, 0.2),
    "slate": ((0.04, 0.04, 0.045), (0.12, 0.12, 0.13), (0.025, 0.025, 0.03), 0.75, 0.7),
    "paving": ((0.26, 0.2, 0.14), (0.45, 0.37, 0.27), (0.15, 0.12, 0.09), 0.85, 0.5),
    "shallow": ((0.02, 0.12, 0.2), (0.05, 0.22, 0.3), (0.12, 0.32, 0.38), 0.2, 0.15),
    "deep": ((0.005, 0.025, 0.08), (0.01, 0.06, 0.16), (0.03, 0.1, 0.22), 0.15, 0.15),
    "cave": ((0.014, 0.011, 0.009), (0.04, 0.032, 0.025), (0.075, 0.07, 0.064), 1.0, 0.6),
}

# Roof kinds, shingles laid in courses: their colors (dark, light, gap), roughness, how strong
# their bump is, and how many courses a period and shingles a course. Courses must be even, so
# that every other course's half-shingle shift repeats.
ROOFS = {
    "roof": ((0.2, 0.045, 0.02), (0.42, 0.11, 0.045), (0.03, 0.008, 0.004), 0.7, 1.0, 8, 4),
}

# Floor kinds, boards laid along x (`boards`): their color, roughness, how strong their bump is,
# and how many boards a period.
FLOORS = {
    "planks": ((0.2, 0.1, 0.042), 0.7, 0.8, 5),
}


def ground(name, kind="grass", period=1.0, seed=0, scale=1.0):
    """A ground that repeats every `period` metres in x and y: one of `GROUNDS`', `ROOFS`' or
    `FLOORS`' kinds.

    Two noises make a `GROUNDS` kind: a broad one for patches between dark and light, and fine
    Voronoi cells for specks, both 4D on a torus. `scale` sizes both: 2 halves their features.
    A `ROOFS` kind is shingles in courses along x (`_shingles`), and a `FLOORS` kind boards along
    x (`boards`), a period long; `scale` sizes neither.
    """
    if kind in ROOFS:
        return _shingles(name, ROOFS[kind], period, seed)
    if kind in FLOORS:
        color, roughness, bump, count = FLOORS[kind]
        return boards(
            name, color, width=period / count, length=period, repeat=count, seed=seed,
            roughness=roughness, bump=bump,
        )
    dark, light, speck, roughness, bump = GROUNDS[kind]
    material, tree, surface = _new(name)
    vector, w = torus(tree, period)
    vector, w = _seeded(tree, vector, w, seed)
    broad = _noise4(tree, vector, w, 4.0 * scale, detail=6.0, roughness=0.55)
    fine = _voronoi4(tree, vector, w, 40.0 * scale)
    patches = _ramp(tree, broad.outputs["Fac"], [(0.3, dark), (0.7, light)])
    specks = _mix(tree, patches, speck, _step(tree, fine.outputs["Distance"], 0.18))
    tree.links.new(specks, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    height = _add(tree, broad.outputs["Fac"], fine.outputs["Distance"], 0.5)
    _bump(tree, surface, height, bump, 0.02)
    return material


def _shingles(name, kind, period, seed):
    """A roof seen from above: rounded shingles in courses along x, every other one shifted by half.

    A shingle's lower edge curves down to its middle. Between two shingles' curves shows the top
    of the course below, in the shadow of the course over it. Each shingle takes a shade between
    dark and light from white noise of its course and place, both counted modulo a period, so a
    shingle cut by the period's edge is one shade.
    """
    dark, light, gap, roughness, bump, courses, across = kind
    material, tree, surface = _new(name)
    coords = tree.nodes.new("ShaderNodeTexCoord")
    split = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], split.inputs["Vector"])
    rows = _math(tree, "MULTIPLY", split.outputs["Y"], courses / period)
    x = _math(tree, "MULTIPLY", split.outputs["X"], across / period)

    def placed(course):
        """Where along its course x falls: shingles from the course's start, in shingles."""
        shift = _math(tree, "MULTIPLY", _math(tree, "FLOORED_MODULO", course, 2.0), 0.5)
        return _math(tree, "ADD", x, shift)

    # In a course, `up` runs from 0 at its lower edge to 1 at its top, and `side` from 0 at a
    # shingle's sides to 0.5 at its middle. Below its curve, a point is in the course below.
    course = _math(tree, "FLOOR", rows)
    up = _math(tree, "FRACT", rows)
    side = _math(tree, "PINGPONG", placed(course), 0.5)
    off = _math(tree, "SUBTRACT", 1.0, _math(tree, "MULTIPLY", side, 2.0))
    curve = _math(tree, "MULTIPLY", _math(tree, "MULTIPLY", off, off), 0.45)
    below = _math(tree, "LESS_THAN", up, curve)
    course = _math(tree, "SUBTRACT", course, below)
    up = _math(tree, "ADD", up, below)
    along = placed(course)
    side = _math(tree, "PINGPONG", along, 0.5)
    which = tree.nodes.new("ShaderNodeCombineXYZ")
    place = _math(tree, "FLOOR", along)
    tree.links.new(_math(tree, "FLOORED_MODULO", place, float(across)), which.inputs["X"])
    tree.links.new(_math(tree, "FLOORED_MODULO", course, float(courses)), which.inputs["Y"])
    which.inputs["Z"].default_value = seed * 3.19
    shade = tree.nodes.new("ShaderNodeTexWhiteNoise")
    shade.noise_dimensions = "3D"
    tree.links.new(which.outputs["Vector"], shade.inputs["Vector"])
    vector, w = _seeded(tree, *torus(tree, period), seed)
    grain = _noise4(tree, vector, w, 24.0, detail=4.0, roughness=0.6)
    tone = _add(tree, shade.outputs["Value"], grain.outputs["Fac"], 0.5)
    base = _ramp(tree, tone, [(0.35, dark), (1.15, light)])
    overhang = _smoothstep(tree, up, 0.7, 1.15)
    base = _mix(tree, base, tuple(c * 0.35 for c in dark), overhang)
    parted = _step(tree, side, 0.04)
    base = _mix(tree, base, gap, parted)
    tree.links.new(base, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    height = _add(tree, _math(tree, "SUBTRACT", 1.0, up), grain.outputs["Fac"], 0.15)
    height = _add(tree, height, parted, -0.5)
    _bump(tree, surface, height, bump, 0.03)
    return material


def stone(name, color=(0.2, 0.19, 0.17), moss=None, seed=0, period=None, scale=1.0):
    """Stone for rocks and cliffs' faces: mottled, cracked by Voronoi's edges, bumped.

    `moss`, a color, covers faces turned up, fully where they're within about 30° of flat. `period`
    makes it repeat every that many metres in x and y, for a set's pieces, with z read up its
    walls; else it reads the object's coordinates.
    """
    material, tree, surface = _new(name)
    if period:
        vector, w = torus(tree, period, height=1.0)
        vector, w = _seeded(tree, vector, w, seed)
        mottle = _noise4(tree, vector, w, 3.0 * scale, detail=5.0, roughness=0.6)
        cracks = _voronoi4(tree, vector, w, 6.0 * scale, feature="DISTANCE_TO_EDGE")
    else:
        vector = _object(tree, seed)
        mottle = _noise3(tree, vector, 3.0 * scale, detail=5.0, roughness=0.6)
        cracks = _voronoi3(tree, vector, 6.0 * scale, feature="DISTANCE_TO_EDGE")
    dark = tuple(c * 0.45 for c in color)
    light = tuple(min(1.0, c * 1.5) for c in color)
    base = _ramp(tree, mottle.outputs["Fac"], [(0.25, dark), (0.75, light)])
    crack = _step(tree, cracks.outputs["Distance"], 0.03)
    base = _mix(tree, base, tuple(c * 0.3 for c in color), crack)
    if moss is not None:
        base = _mix(tree, base, moss, _upward(tree, 0.5, 0.85))
    tree.links.new(base, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.85
    height = _add(tree, mottle.outputs["Fac"], cracks.outputs["Distance"], 2.0)
    _bump(tree, surface, height, 0.6, 0.03)
    return material


def bark(name, color=(0.07, 0.045, 0.025), seed=0):
    """Bark: furrows up the trunk, from noise stretched along z."""
    material, tree, surface = _new(name)
    vector = _object(tree, seed)
    stretch = tree.nodes.new("ShaderNodeVectorMath")
    stretch.operation = "MULTIPLY"
    tree.links.new(vector, stretch.inputs[0])
    stretch.inputs[1].default_value = (1.0, 1.0, 0.15)
    furrows = _noise3(tree, stretch.outputs["Vector"], 20.0, detail=3.0, roughness=0.5)
    dark = tuple(c * 0.5 for c in color)
    base = _ramp(tree, furrows.outputs["Fac"], [(0.35, dark), (0.65, color)])
    tree.links.new(base, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.9
    _bump(tree, surface, furrows.outputs["Fac"], 0.8, 0.02)
    return material


def wood(name, color=(0.16, 0.08, 0.03), seed=0):
    """Planks' wood: grain along x, from noise stretched across it, and darker seams every 0.25 m
    along y."""
    material, tree, surface = _new(name)
    vector = _object(tree, seed)
    stretch = tree.nodes.new("ShaderNodeVectorMath")
    stretch.operation = "MULTIPLY"
    tree.links.new(vector, stretch.inputs[0])
    stretch.inputs[1].default_value = (0.1, 1.0, 1.0)
    grain = _noise3(tree, stretch.outputs["Vector"], 25.0, detail=4.0, roughness=0.5)
    split = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(vector, split.inputs["Vector"])
    across = tree.nodes.new("ShaderNodeMath")
    across.operation = "PINGPONG"
    tree.links.new(split.outputs["Y"], across.inputs[0])
    across.inputs[1].default_value = 0.125
    seam = _step(tree, across.outputs["Value"], 0.012)
    dark = tuple(c * 0.55 for c in color)
    light = tuple(min(1.0, c * 1.4) for c in color)
    base = _ramp(tree, grain.outputs["Fac"], [(0.3, dark), (0.7, light)])
    base = _mix(tree, base, tuple(c * 0.25 for c in color), seam)
    tree.links.new(base, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.8
    height = _add(tree, grain.outputs["Fac"], seam, -0.5)
    _bump(tree, surface, height, 0.6, 0.02)
    return material


def boards(
    name, color=(0.16, 0.08, 0.03), width=0.2, length=1.0, along="X", across="Y", repeat=5,
    seed=0, roughness=0.75, bump=0.8,
):
    """Boards `width` metres wide laid side by side, each running along the object's axis `along`
    and butted end to end every `length` metres, seams dark between them.

    Board edges fall on multiples of `width` along `across`. Each board takes a shade, and its
    butt joint a place, from white noise of its index modulo `repeat`; its grain is 4D noise whose
    `along` wraps every `length`. So the pattern repeats every `length` along and `repeat` boards
    across: a floor `period` metres square takes `length = period` and `width × repeat = period`.
    For walls and doors, `along` and `across` name the axes their faces span, such as `"X"` and
    `"Z"` for horizontal boards on a wall facing -Y. Colors are `color`'s shades, as `wood`'s.
    """
    material, tree, surface = _new(name)
    coords = tree.nodes.new("ShaderNodeTexCoord")
    split = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], split.inputs["Vector"])
    lengthwise, crosswise = split.outputs[along], split.outputs[across]
    rows = _math(tree, "DIVIDE", crosswise, width)
    index = _math(tree, "FLOORED_MODULO", _math(tree, "FLOOR", rows), float(repeat))

    def chance(slot):
        """White noise of the board's index, one value a board, different for each `slot`."""
        which = tree.nodes.new("ShaderNodeCombineXYZ")
        tree.links.new(index, which.inputs["X"])
        which.inputs["Y"].default_value = seed * 3.19
        which.inputs["Z"].default_value = float(slot)
        noise = tree.nodes.new("ShaderNodeTexWhiteNoise")
        noise.noise_dimensions = "3D"
        tree.links.new(which.outputs["Vector"], noise.inputs["Vector"])
        return noise.outputs["Value"]

    # Grain: along wraps onto a circle `length` round, across is metres into the board, and each
    # board reads its own slice of W, so boards differ and the pattern still repeats.
    turn = _math(tree, "MULTIPLY", lengthwise, 2.0 * 3.141592653589793 / length)
    radius = length / (2.0 * 3.141592653589793)
    grain_at = tree.nodes.new("ShaderNodeCombineXYZ")
    tree.links.new(_math(tree, "MULTIPLY", _math(tree, "COSINE", turn), radius), grain_at.inputs["X"])
    tree.links.new(_math(tree, "MULTIPLY", _math(tree, "SINE", turn), radius), grain_at.inputs["Y"])
    into = _math(tree, "MULTIPLY", _math(tree, "FRACT", rows), width * 10.0)
    tree.links.new(into, grain_at.inputs["Z"])
    w = _math(tree, "ADD", _math(tree, "MULTIPLY", index, 1.73), seed * 5.3)
    grain = _noise4(tree, grain_at.outputs["Vector"], w, 5.0, detail=6.0, roughness=0.6)
    # Distances to the nearest seam across and butt joint along, in metres.
    seam = _math(tree, "PINGPONG", crosswise, width / 2.0)
    shifted = _math(tree, "SUBTRACT", _math(tree, "DIVIDE", lengthwise, length), chance(1))
    joint = _math(tree, "MULTIPLY", _math(tree, "PINGPONG", shifted, 0.5), length)
    gap = _math(tree, "MINIMUM", seam, joint)
    dark = tuple(c * 0.5 for c in color)
    light = tuple(min(1.0, c * 1.5) for c in color)
    tone = _add(tree, grain.outputs["Fac"], chance(0), 0.45)
    base = _ramp(tree, tone, [(0.45, dark), (1.05, light)])
    # Boards darken toward their edges, worn and dirty there.
    worn = _smoothstep(tree, gap, 0.004, 0.02)
    base = _mix(tree, base, tuple(c * 0.6 for c in color), _math(tree, "SUBTRACT", 1.0, worn))
    parted = _step(tree, gap, 0.005)
    base = _mix(tree, base, tuple(c * 0.15 for c in color), parted)
    tree.links.new(base, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    height = _add(tree, _math(tree, "MULTIPLY", worn, 0.3), grain.outputs["Fac"], 0.3)
    _bump(tree, surface, height, bump, 0.02)
    return material


def leaves(name, color=(0.04, 0.12, 0.025), seed=0):
    """Leaves massed into a crown: clumps of light and shade, bumped as many small leaves."""
    material, tree, surface = _new(name)
    vector = _object(tree, seed)
    clumps = _noise3(tree, vector, 3.0, detail=3.0, roughness=0.5)
    small = _voronoi3(tree, vector, 30.0)
    dark = tuple(c * 0.5 for c in color)
    light = tuple(min(1.0, c * 1.8) for c in color)
    base = _ramp(tree, clumps.outputs["Fac"], [(0.3, dark), (0.7, light)])
    tree.links.new(base, surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.75
    height = _add(tree, clumps.outputs["Fac"], small.outputs["Distance"], 1.0)
    _bump(tree, surface, height, 0.7, 0.03)
    return material


def _new(name):
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    return material, tree, surface


def _seeded(tree, vector, w, seed):
    """`vector` and `w` moved by `seed`, which keeps them periodic: a constant shift."""
    if not seed:
        return vector, w
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(vector, shift.inputs[0])
    shift.inputs[1].default_value = (seed * 13.37, seed * 7.71, seed * 3.19)
    lift = tree.nodes.new("ShaderNodeMath")
    lift.operation = "ADD"
    tree.links.new(w, lift.inputs[0])
    lift.inputs[1].default_value = seed * 5.3
    return shift.outputs["Vector"], lift.outputs["Value"]


def _object(tree, seed):
    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(coords.outputs["Object"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 13.37, seed * 7.71, seed * 3.19)
    return shift.outputs["Vector"]


def _noise4(tree, vector, w, scale, detail, roughness):
    node = tree.nodes.new("ShaderNodeTexNoise")
    node.noise_dimensions = "4D"
    tree.links.new(vector, node.inputs["Vector"])
    tree.links.new(w, node.inputs["W"])
    _set_noise(node, scale, detail, roughness)
    return node


def _noise3(tree, vector, scale, detail, roughness):
    node = tree.nodes.new("ShaderNodeTexNoise")
    node.noise_dimensions = "3D"
    tree.links.new(vector, node.inputs["Vector"])
    _set_noise(node, scale, detail, roughness)
    return node


def _set_noise(node, scale, detail, roughness):
    node.inputs["Scale"].default_value = scale
    node.inputs["Detail"].default_value = detail
    node.inputs["Roughness"].default_value = roughness


def _voronoi4(tree, vector, w, scale, feature="F1"):
    node = tree.nodes.new("ShaderNodeTexVoronoi")
    node.voronoi_dimensions = "4D"
    node.feature = feature
    tree.links.new(vector, node.inputs["Vector"])
    tree.links.new(w, node.inputs["W"])
    node.inputs["Scale"].default_value = scale
    return node


def _voronoi3(tree, vector, scale, feature="F1"):
    node = tree.nodes.new("ShaderNodeTexVoronoi")
    node.voronoi_dimensions = "3D"
    node.feature = feature
    tree.links.new(vector, node.inputs["Vector"])
    node.inputs["Scale"].default_value = scale
    return node


def _ramp(tree, fac, stops):
    node = tree.nodes.new("ShaderNodeValToRGB")
    elements = node.color_ramp.elements
    while len(elements) > len(stops):
        elements.remove(elements[-1])
    while len(elements) < len(stops):
        elements.new(1.0)
    for element, (at, color) in zip(elements, stops):
        element.position = at
        element.color = (*color, 1.0)
    tree.links.new(fac, node.inputs["Fac"])
    return node.outputs["Color"]


def _mix(tree, a, b, fac):
    """`a` toward `b` by `fac`: each a socket, or `b` a color."""
    node = tree.nodes.new("ShaderNodeMix")
    node.data_type = "RGBA"
    inputs = [s for s in node.inputs if s.type == "RGBA"]
    factor = next(s for s in node.inputs if s.name == "Factor" and s.type == "VALUE")
    tree.links.new(fac, factor)
    tree.links.new(a, inputs[0])
    if isinstance(b, tuple):
        inputs[1].default_value = (*b, 1.0)
    else:
        tree.links.new(b, inputs[1])
    return next(s for s in node.outputs if s.type == "RGBA")


def _step(tree, value, edge):
    """1 where `value` is below `edge`, else 0."""
    node = tree.nodes.new("ShaderNodeMath")
    node.operation = "LESS_THAN"
    tree.links.new(value, node.inputs[0])
    node.inputs[1].default_value = edge
    return node.outputs["Value"]


def _add(tree, a, b, weight):
    """`a` plus `b` times `weight`."""
    node = tree.nodes.new("ShaderNodeMath")
    node.operation = "MULTIPLY_ADD"
    tree.links.new(b, node.inputs[0])
    node.inputs[1].default_value = weight
    tree.links.new(a, node.inputs[2])
    return node.outputs["Value"]


def _math(tree, operation, a, b=None):
    """A Math node's `operation` of `a` and `b`: each a socket or a number."""
    node = tree.nodes.new("ShaderNodeMath")
    node.operation = operation
    for slot, value in ((0, a), (1, b)):
        if value is None:
            continue
        if isinstance(value, (int, float)):
            node.inputs[slot].default_value = value
        else:
            tree.links.new(value, node.inputs[slot])
    return node.outputs["Value"]


def _smoothstep(tree, value, low, high):
    """From 0 where `value` is under `low` to 1 over `high`, smoothly."""
    node = tree.nodes.new("ShaderNodeMapRange")
    node.interpolation_type = "SMOOTHSTEP"
    tree.links.new(value, node.inputs["Value"])
    node.inputs["From Min"].default_value = low
    node.inputs["From Max"].default_value = high
    return node.outputs["Result"]


def _upward(tree, low, high):
    """From 0 where a face's normal's z is under `low` to 1 over `high`."""
    geometry = tree.nodes.new("ShaderNodeNewGeometry")
    split = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(geometry.outputs["Normal"], split.inputs["Vector"])
    return _smoothstep(tree, split.outputs["Z"], low, high)


def _bump(tree, surface, height, strength, distance):
    node = tree.nodes.new("ShaderNodeBump")
    node.inputs["Strength"].default_value = strength
    node.inputs["Distance"].default_value = distance
    tree.links.new(height, node.inputs["Height"])
    tree.links.new(node.outputs["Normal"], surface.inputs["Normal"])
