# SPDX-License-Identifier: GPL-3.0-or-later
"""Open-world desert terrain tile and four monumental landmarks for `scenes/world.ron`.

Exports five baked PBR GLB models directly to `models/`:

| Model | Bounds (Blender XYZ, m) | Role |
|---|---|---|
| `world_terrain.glb` | 1.0 × 1.0 × 0.5 (z ∈ [0.0, 0.5]) | Seamless 4×4 tiled arid-steppe ground |
| `world_mesa.glb` | ~1.0 × 1.0 × 0.76 (base z = 0.0) | Stratified multi-tier canyon mesa |
| `world_arch.glb` | ~1.3 × 0.6 × 0.95 (base z = 0.0) | Monumental weathered sandstone arch |
| `world_tower.glb` | ~0.7 × 0.7 × 1.35 (base z = 0.0) | Stepped desert watchtower & bronze collars |
| `world_monolith.glb` | ~0.95 × 0.95 × 1.15 (base z = 0.0) | Clustered hexagonal basalt rock spires |

Every model rests cleanly on z = 0.0 so `gg art lint` reports zero errors and zero warnings.
`world_terrain.glb`'s top face lies at z = +0.5 (+Y = +0.5 in glTF), matching `BoxCollider3D`'s
top surface at scale (1024, 1, 1024) and props placed at y = 0.5 with `up = 0.0`.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix, Vector, noise

out = os.path.join(args["assets"], "models")
gg.empty()
models = []


# ---------------------------------------------------------------------------
# Shader node helpers (Blender 5 safe: pick multi-type sockets by name & type)
# ---------------------------------------------------------------------------


def _new_material(name):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    return mat, tree, bsdf


def _math(tree, op, a, b=None, c=None):
    node = tree.nodes.new("ShaderNodeMath")
    node.operation = op
    for slot, val in ((0, a), (1, b), (2, c)):
        if val is None:
            continue
        if isinstance(val, (int, float)):
            node.inputs[slot].default_value = float(val)
        else:
            tree.links.new(val, node.inputs[slot])
    return node.outputs["Value"]


def _vec_math(tree, op, a, b=None):
    node = tree.nodes.new("ShaderNodeVectorMath")
    node.operation = op
    if isinstance(a, (tuple, list)):
        node.inputs[0].default_value = tuple(a)
    else:
        tree.links.new(a, node.inputs[0])
    if b is not None:
        if op == "SCALE":
            scale_in = node.inputs["Scale"]
            if isinstance(b, (int, float)):
                scale_in.default_value = float(b)
            else:
                tree.links.new(b, scale_in)
        elif isinstance(b, (tuple, list)):
            node.inputs[1].default_value = tuple(b)
        else:
            tree.links.new(b, node.inputs[1])
    return node.outputs["Vector"]


def _ramp(tree, fac, stops):
    node = tree.nodes.new("ShaderNodeValToRGB")
    elems = node.color_ramp.elements
    while len(elems) > len(stops):
        elems.remove(elems[-1])
    while len(elems) < len(stops):
        elems.new(1.0)
    for elem, (pos, color) in zip(elems, stops):
        elem.position = pos
        elem.color = (*color, 1.0)
    tree.links.new(fac, node.inputs["Fac"])
    return node.outputs["Color"]


def _mix_color(tree, a, b, fac):
    node = tree.nodes.new("ShaderNodeMix")
    node.data_type = "RGBA"
    node.clamp_factor = True
    rgba_in = [s for s in node.inputs if s.type == "RGBA"]
    factor = next(s for s in node.inputs if s.name == "Factor" and s.type == "VALUE")
    if isinstance(fac, (int, float)):
        factor.default_value = float(fac)
    else:
        tree.links.new(fac, factor)
    if isinstance(a, tuple):
        rgba_in[0].default_value = (*a, 1.0)
    else:
        tree.links.new(a, rgba_in[0])
    if isinstance(b, tuple):
        rgba_in[1].default_value = (*b, 1.0)
    else:
        tree.links.new(b, rgba_in[1])
    return next(s for s in node.outputs if s.type == "RGBA")


def _mix_float(tree, a, b, fac):
    node = tree.nodes.new("ShaderNodeMix")
    node.data_type = "FLOAT"
    node.clamp_factor = True
    factor = next(s for s in node.inputs if s.name == "Factor" and s.type == "VALUE")
    in_a = next(s for s in node.inputs if s.name == "A" and s.type == "VALUE")
    in_b = next(s for s in node.inputs if s.name == "B" and s.type == "VALUE")
    if isinstance(fac, (int, float)):
        factor.default_value = float(fac)
    else:
        tree.links.new(fac, factor)
    if isinstance(a, (int, float)):
        in_a.default_value = float(a)
    else:
        tree.links.new(a, in_a)
    if isinstance(b, (int, float)):
        in_b.default_value = float(b)
    else:
        tree.links.new(b, in_b)
    return next(s for s in node.outputs if s.type == "VALUE")


def _smoothstep(tree, val, low, high):
    node = tree.nodes.new("ShaderNodeMapRange")
    node.interpolation_type = "SMOOTHSTEP"
    node.clamp = True
    tree.links.new(val, node.inputs["Value"])
    node.inputs["From Min"].default_value = low
    node.inputs["From Max"].default_value = high
    return node.outputs["Result"]


def _object_pos(tree, seed=0):
    coords = tree.nodes.new("ShaderNodeTexCoord")
    if not seed:
        return coords.outputs["Object"]
    return _vec_math(tree, "ADD", coords.outputs["Object"], (seed * 11.3, seed * 7.1, seed * 3.7))


def _noise3(tree, vec, scale, detail=5.0, roughness=0.58, distortion=0.0):
    node = tree.nodes.new("ShaderNodeTexNoise")
    node.noise_dimensions = "3D"
    tree.links.new(vec, node.inputs["Vector"])
    node.inputs["Scale"].default_value = scale
    node.inputs["Detail"].default_value = detail
    node.inputs["Roughness"].default_value = roughness
    node.inputs["Distortion"].default_value = distortion
    return node.outputs["Fac"]


def _noise3_color(tree, vec, scale, detail=4.0, roughness=0.55):
    node = tree.nodes.new("ShaderNodeTexNoise")
    node.noise_dimensions = "3D"
    tree.links.new(vec, node.inputs["Vector"])
    node.inputs["Scale"].default_value = scale
    node.inputs["Detail"].default_value = detail
    node.inputs["Roughness"].default_value = roughness
    return node.outputs["Color"]


def _noise4(tree, vec, w, scale, detail=5.0, roughness=0.58, distortion=0.0):
    node = tree.nodes.new("ShaderNodeTexNoise")
    node.noise_dimensions = "4D"
    tree.links.new(vec, node.inputs["Vector"])
    tree.links.new(w, node.inputs["W"])
    node.inputs["Scale"].default_value = scale
    node.inputs["Detail"].default_value = detail
    node.inputs["Roughness"].default_value = roughness
    node.inputs["Distortion"].default_value = distortion
    return node.outputs["Fac"]


def _noise4_color(tree, vec, w, scale, detail=4.0, roughness=0.55):
    node = tree.nodes.new("ShaderNodeTexNoise")
    node.noise_dimensions = "4D"
    tree.links.new(vec, node.inputs["Vector"])
    tree.links.new(w, node.inputs["W"])
    node.inputs["Scale"].default_value = scale
    node.inputs["Detail"].default_value = detail
    node.inputs["Roughness"].default_value = roughness
    return node.outputs["Color"]


def _voronoi3(tree, vec, scale, feature="F1"):
    node = tree.nodes.new("ShaderNodeTexVoronoi")
    node.voronoi_dimensions = "3D"
    node.feature = feature
    tree.links.new(vec, node.inputs["Vector"])
    node.inputs["Scale"].default_value = scale
    return node.outputs["Distance"]


def _voronoi4(tree, vec, w, scale, feature="F1"):
    node = tree.nodes.new("ShaderNodeTexVoronoi")
    node.voronoi_dimensions = "4D"
    node.feature = feature
    tree.links.new(vec, node.inputs["Vector"])
    tree.links.new(w, node.inputs["W"])
    node.inputs["Scale"].default_value = scale
    return node.outputs["Distance"]


def _upward(tree, low=0.55, high=0.88):
    geom = tree.nodes.new("ShaderNodeNewGeometry")
    sep = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(geom.outputs["Normal"], sep.inputs["Vector"])
    return _smoothstep(tree, sep.outputs["Z"], low, high)


def _bump(tree, bsdf, height, strength=0.65, distance=0.025):
    node = tree.nodes.new("ShaderNodeBump")
    node.inputs["Strength"].default_value = strength
    node.inputs["Distance"].default_value = distance
    tree.links.new(height, node.inputs["Height"])
    tree.links.new(node.outputs["Normal"], bsdf.inputs["Normal"])


# ---------------------------------------------------------------------------
# Procedural desert PBR materials
# ---------------------------------------------------------------------------


def desert_terrain_material(name):
    """Purely isotropic seamless arid sandstone steppe (period = 1.0 m in XY, tight luminance)."""
    mat, tree, bsdf = _new_material(name)
    vec, w = gg.field.torus(tree, period=1.0)
    vec = _vec_math(tree, "ADD", vec, (4.7, 9.3, 2.1))
    w = _math(tree, "ADD", w, 3.7)

    # Purely isotropic multi-octave 4D periodic noise (zero directional stripes, zero blotches).
    warp_col = _noise4_color(tree, vec, w, scale=2.5, detail=3.0, roughness=0.50)
    warp_centered = _vec_math(tree, "SUBTRACT", warp_col, (0.5, 0.5, 0.5))
    vec_warped = _vec_math(tree, "ADD", vec, _vec_math(tree, "SCALE", warp_centered, 0.10))

    broad = _noise4(tree, vec_warped, w, scale=2.2, detail=5.0, roughness=0.52)
    medium = _noise4(tree, vec_warped, w, scale=8.5, detail=6.0, roughness=0.60)
    grain = _noise4(tree, vec, w, scale=42.0, detail=6.0, roughness=0.68)
    pebbles = _voronoi4(tree, vec, w, scale=64.0, feature="F1")

    # Tight-luminance warm golden-ochre sandstone steppe (no dark repeating blotches at distance).
    base = _ramp(
        tree,
        broad,
        [
            (0.20, (0.37, 0.205, 0.095)),  # warm ochre terracotta flat
            (0.50, (0.45, 0.270, 0.132)),  # sunlit golden sandstone steppe
            (0.82, (0.52, 0.335, 0.178)),  # warm pale desert sand
        ],
    )
    # Subtle isotropic warm hue modulation from medium desert gravel/sandstone patches.
    med_mask = _smoothstep(tree, medium, 0.38, 0.72)
    base = _mix_color(tree, base, (0.41, 0.230, 0.108), _math(tree, "MULTIPLY", med_mask, 0.24))
    # Tactile fine sand grains and tiny pale mineral pebbles for foreground crispness.
    grain_mask = _smoothstep(tree, grain, 0.45, 0.78)
    base = _mix_color(tree, base, (0.54, 0.365, 0.205), _math(tree, "MULTIPLY", grain_mask, 0.16))
    pebble_mask = _math(tree, "SUBTRACT", 1.0, _smoothstep(tree, pebbles, 0.05, 0.16))
    base = _mix_color(tree, base, (0.34, 0.185, 0.088), _math(tree, "MULTIPLY", pebble_mask, 0.16))

    tree.links.new(base, bsdf.inputs["Base Color"])

    # Matte sun-baked desert sandstone roughness with subtle tactile variation.
    rough = _mix_float(tree, 0.84, 0.94, grain)
    tree.links.new(rough, bsdf.inputs["Roughness"])

    # Fine isotropic normal relief (micro-grain & desert pavement without directional banding).
    height = _math(tree, "MULTIPLY_ADD", medium, 0.25, 0.0)
    height = _math(tree, "MULTIPLY_ADD", grain, 0.45, height)
    height = _math(tree, "MULTIPLY_ADD", pebbles, 0.30, height)
    _bump(tree, bsdf, height, strength=0.45, distance=0.018)
    return mat


def stratified_sandstone_material(name, seed=0, warm_shift=0.0):
    """Organic wind-carved canyon sandstone with irregular sedimentary strata and fine grain."""
    mat, tree, bsdf = _new_material(name)
    pos = _object_pos(tree, seed=seed)

    # Organic horizontal strata from Z-compressed 3D FBM noise (never regular zebra stripes!).
    warp_col = _noise3_color(tree, pos, scale=2.2, detail=4.0, roughness=0.55)
    warp_centered = _vec_math(tree, "SUBTRACT", warp_col, (0.5, 0.5, 0.5))
    pos_warped = _vec_math(tree, "ADD", pos, _vec_math(tree, "SCALE", warp_centered, 0.14))

    strata_coord = _vec_math(tree, "MULTIPLY", pos_warped, (0.42, 0.42, 3.6))
    strata_broad = _noise3(tree, strata_coord, scale=1.9, detail=7.0, roughness=0.62)
    strata_fine = _noise3(tree, _vec_math(tree, "MULTIPLY", pos_warped, (0.55, 0.55, 11.0)), scale=2.6, detail=5.0, roughness=0.65)
    rock_mottle = _noise3(tree, pos, scale=5.5, detail=6.0, roughness=0.65)
    rock_grain = _noise3(tree, pos, scale=32.0, detail=6.0, roughness=0.72)

    # Fine vertical erosion fissures (heavily domain-warped Voronoi at high scale, subtle blend).
    fissure_coord = _vec_math(tree, "MULTIPLY", pos_warped, (1.6, 1.6, 0.55))
    fissures = _voronoi3(tree, fissure_coord, scale=11.0, feature="DISTANCE_TO_EDGE")
    fissure_mask = _math(tree, "SUBTRACT", 1.0, _smoothstep(tree, fissures, 0.006, 0.028))

    tone = _math(tree, "MULTIPLY_ADD", strata_broad, 0.62, _math(tree, "MULTIPLY", strata_fine, 0.24))
    tone = _math(tree, "MULTIPLY_ADD", rock_mottle, 0.26, tone)
    tone = _smoothstep(tree, tone, 0.22, 0.90)

    s = warm_shift
    base = _ramp(
        tree,
        tone,
        [
            (0.08, (0.19 + s * 0.04, 0.062 + s * 0.025, 0.030 + s * 0.012)),  # deep canyon rust
            (0.32, (0.33 + s * 0.05, 0.125 + s * 0.035, 0.052 + s * 0.018)),  # rich terracotta stone
            (0.62, (0.46 + s * 0.05, 0.215 + s * 0.045, 0.092 + s * 0.024)),  # warm Navajo sandstone
            (0.88, (0.56 + s * 0.04, 0.335 + s * 0.045, 0.165 + s * 0.030)),  # sunlit ochre buff
        ],
    )
    # Subtle dark erosion joint lines (not giraffe patches!).
    base = _mix_color(tree, base, (0.11, 0.042, 0.022), _math(tree, "MULTIPLY", fissure_mask, 0.36))
    # Subtle fine micro-grain darkening in pores.
    base = _mix_color(tree, base, (0.24, 0.10, 0.048), _math(tree, "MULTIPLY", _smoothstep(tree, rock_grain, 0.55, 0.85), 0.18))

    # Warm wind-blown desert dust on upward-facing benches & talus skirts.
    up = _upward(tree, 0.56, 0.88)
    dust_col = (0.51, 0.33, 0.17)
    base = _mix_color(tree, base, dust_col, _math(tree, "MULTIPLY", up, 0.54))
    tree.links.new(base, bsdf.inputs["Base Color"])

    rough = _mix_float(tree, 0.78, 0.91, rock_grain)
    rough = _mix_float(tree, rough, 0.95, up)
    tree.links.new(rough, bsdf.inputs["Roughness"])

    height = _math(tree, "MULTIPLY_ADD", strata_broad, 0.36, _math(tree, "MULTIPLY", strata_fine, 0.26))
    height = _math(tree, "MULTIPLY_ADD", rock_grain, 0.22, height)
    height = _math(tree, "MULTIPLY_ADD", fissure_mask, -0.35, height)
    _bump(tree, bsdf, height, strength=0.78, distance=0.024)
    return mat


def ashlar_sandstone_material(name, seed=0):
    """Weathered hand-dressed desert sandstone ashlar masonry for the ancient watchtower."""
    mat, tree, bsdf = _new_material(name)
    pos = _object_pos(tree, seed=seed)
    sep = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(pos, sep.inputs["Vector"])

    # Horizontal coursed masonry joints every 0.09 m along Z, with subtle weathered jitter.
    course_h = 0.09
    z_course = _math(tree, "DIVIDE", sep.outputs["Z"], course_h)
    course_idx = _math(tree, "FLOOR", z_course)
    z_seam = _math(tree, "PINGPONG", sep.outputs["Z"], course_h * 0.5)
    xy_sum = _math(tree, "ADD", sep.outputs["X"], sep.outputs["Y"])
    odd = _math(tree, "FLOORED_MODULO", course_idx, 2.0)
    xy_shift = _math(tree, "MULTIPLY_ADD", odd, 0.085, xy_sum)
    xy_seam = _math(tree, "PINGPONG", xy_shift, 0.085)
    joint_dist = _math(tree, "MINIMUM", z_seam, xy_seam)
    mortar = _math(tree, "SUBTRACT", 1.0, _smoothstep(tree, joint_dist, 0.0025, 0.0075))

    mottle = _noise3(tree, pos, scale=6.5, detail=6.0, roughness=0.62)
    grain = _noise3(tree, pos, scale=32.0, detail=5.0, roughness=0.70)
    block_vec = tree.nodes.new("ShaderNodeCombineXYZ")
    tree.links.new(_math(tree, "FLOOR", _math(tree, "DIVIDE", xy_shift, 0.17)), block_vec.inputs["X"])
    tree.links.new(course_idx, block_vec.inputs["Y"])
    block_vec.inputs["Z"].default_value = seed * 2.71
    block_wn = tree.nodes.new("ShaderNodeTexWhiteNoise")
    block_wn.noise_dimensions = "3D"
    tree.links.new(block_vec.outputs["Vector"], block_wn.inputs["Vector"])

    tone = _math(tree, "MULTIPLY_ADD", mottle, 0.68, _math(tree, "MULTIPLY", block_wn.outputs["Value"], 0.32))
    base = _ramp(
        tree,
        tone,
        [
            (0.18, (0.31, 0.175, 0.085)),
            (0.54, (0.48, 0.305, 0.155)),
            (0.88, (0.60, 0.425, 0.245)),
        ],
    )
    base = _mix_color(tree, base, (0.14, 0.080, 0.044), _math(tree, "MULTIPLY", mortar, 0.65))
    up = _upward(tree, 0.60, 0.90)
    base = _mix_color(tree, base, (0.54, 0.37, 0.20), _math(tree, "MULTIPLY", up, 0.48))
    tree.links.new(base, bsdf.inputs["Base Color"])

    rough = _mix_float(tree, 0.76, 0.90, grain)
    rough = _mix_float(tree, rough, 0.96, mortar)
    tree.links.new(rough, bsdf.inputs["Roughness"])

    height = _math(tree, "MULTIPLY_ADD", mortar, -0.45, _math(tree, "MULTIPLY", mottle, 0.30))
    height = _math(tree, "MULTIPLY_ADD", grain, 0.22, height)
    _bump(tree, bsdf, height, strength=0.65, distance=0.016)
    return mat


def dark_stone_trim_material(name, seed=0):
    """Warm dark weathered volcanic-slate trim for plinth, embrasures and battlements."""
    mat, tree, bsdf = _new_material(name)
    pos = _object_pos(tree, seed=seed)
    mottle = _noise3(tree, pos, scale=7.5, detail=6.0, roughness=0.65)
    grain = _noise3(tree, pos, scale=28.0, detail=5.0, roughness=0.70)
    base = _ramp(
        tree,
        mottle,
        [
            (0.20, (0.055, 0.048, 0.045)),
            (0.56, (0.105, 0.092, 0.084)),
            (0.86, (0.165, 0.142, 0.125)),
        ],
    )
    up = _upward(tree, 0.65, 0.92)
    base = _mix_color(tree, base, (0.40, 0.26, 0.14), _math(tree, "MULTIPLY", up, 0.48))
    tree.links.new(base, bsdf.inputs["Base Color"])
    rough = _mix_float(tree, 0.64, 0.84, grain)
    tree.links.new(rough, bsdf.inputs["Roughness"])
    height = _math(tree, "MULTIPLY_ADD", mottle, 0.40, _math(tree, "MULTIPLY", grain, 0.28))
    _bump(tree, bsdf, height, strength=0.60, distance=0.015)
    return mat


def weathered_bronze_material(name, seed=0):
    """Hammered antique bronze with turquoise verdigris patina in crevices."""
    mat, tree, bsdf = _new_material(name)
    pos = _object_pos(tree, seed=seed)
    hammer = _voronoi3(tree, pos, scale=24.0, feature="F1")
    oxid = _noise3(tree, pos, scale=9.0, detail=6.0, roughness=0.65)
    patina_mask = _smoothstep(tree, oxid, 0.50, 0.68)

    bronze_col = _ramp(
        tree,
        hammer,
        [
            (0.15, (0.28, 0.17, 0.065)),
            (0.75, (0.50, 0.32, 0.130)),
        ],
    )
    patina_col = _ramp(
        tree,
        oxid,
        [
            (0.45, (0.08, 0.25, 0.19)),
            (0.82, (0.16, 0.38, 0.30)),
        ],
    )
    base = _mix_color(tree, bronze_col, patina_col, patina_mask)
    tree.links.new(base, bsdf.inputs["Base Color"])

    metallic = _mix_float(tree, 0.88, 0.12, patina_mask)
    rough = _mix_float(tree, 0.30, 0.80, patina_mask)
    tree.links.new(metallic, bsdf.inputs["Metallic"])
    tree.links.new(rough, bsdf.inputs["Roughness"])

    height = _math(tree, "MULTIPLY_ADD", hammer, 0.35, _math(tree, "MULTIPLY", oxid, 0.25))
    _bump(tree, bsdf, height, strength=0.45, distance=0.012)
    return mat


def volcanic_basalt_material(name, seed=0):
    """Dark crystalline basalt spires with crisp thin quartz mineral veins and sand-dusted bases."""
    mat, tree, bsdf = _new_material(name)
    pos = _object_pos(tree, seed=seed)
    coords = tree.nodes.new("ShaderNodeTexCoord")
    sep_obj = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], sep_obj.inputs["Vector"])

    mottle = _noise3(tree, pos, scale=6.0, detail=6.0, roughness=0.62)
    grain = _noise3(tree, pos, scale=32.0, detail=5.0, roughness=0.68)
    crystal = _voronoi3(tree, pos, scale=18.0, feature="DISTANCE_TO_EDGE")

    # Rich dark volcanic basalt with subtle cool charcoal-slate mineral facets.
    base = _ramp(
        tree,
        mottle,
        [
            (0.18, (0.028, 0.027, 0.034)),
            (0.55, (0.056, 0.054, 0.065)),
            (0.88, (0.102, 0.098, 0.112)),
        ],
    )

    # Razor-thin fractured quartz mineral veins (crisp crystalline seams, not wide paint stripes!).
    wave = tree.nodes.new("ShaderNodeTexWave")
    wave.wave_type = "BANDS"
    wave.bands_direction = "DIAGONAL"
    wave.wave_profile = "SIN"
    tree.links.new(pos, wave.inputs["Vector"])
    wave.inputs["Scale"].default_value = 3.8
    wave.inputs["Distortion"].default_value = 9.5
    wave.inputs["Detail"].default_value = 5.0
    wave.inputs["Detail Scale"].default_value = 1.8
    vein_core = _smoothstep(tree, wave.outputs["Fac"], 0.945, 0.988)
    vein_break = _smoothstep(tree, _noise3(tree, pos, scale=3.6, detail=3.0), 0.40, 0.62)
    vein_mask = _math(tree, "MULTIPLY", vein_core, vein_break)
    base = _mix_color(tree, base, (0.68, 0.62, 0.52), _math(tree, "MULTIPLY", vein_mask, 0.72))

    # Organic desert sand-dusting hugging the lowest base (z < 0.18 m) and upward fractured ledges.
    base_z = _math(tree, "MULTIPLY_ADD", mottle, 0.12, sep_obj.outputs["Z"])
    low_dust = _math(tree, "SUBTRACT", 1.0, _smoothstep(tree, base_z, 0.02, 0.21))
    top_dust = _math(tree, "MULTIPLY", _upward(tree, 0.65, 0.92), 0.55)
    dust_mask = _math(tree, "MAXIMUM", _math(tree, "MULTIPLY", low_dust, 0.72), top_dust)
    base = _mix_color(tree, base, (0.45, 0.28, 0.14), dust_mask)

    tree.links.new(base, bsdf.inputs["Base Color"])

    # Basalt facets carry crisp crystalline specular sheen; quartz veins gleam; sand dust is matte.
    rough = _mix_float(tree, 0.44, 0.66, grain)
    rough = _mix_float(tree, rough, 0.28, vein_mask)
    rough = _mix_float(tree, rough, 0.94, dust_mask)
    tree.links.new(rough, bsdf.inputs["Roughness"])

    height = _math(tree, "MULTIPLY_ADD", crystal, 0.35, _math(tree, "MULTIPLY", grain, 0.26))
    height = _math(tree, "MULTIPLY_ADD", vein_mask, 0.30, height)
    _bump(tree, bsdf, height, strength=0.62, distance=0.018)
    return mat


# ---------------------------------------------------------------------------
# Geometry cleanup & export helpers
# ---------------------------------------------------------------------------


def _clean_and_seat(ob, bisect_z0=False):
    """Cleans degenerates, optionally bisects at z=0, enforces z >= 0, and triangulates."""
    with gg.edit(ob) as bm:
        if bisect_z0:
            geom = bm.verts[:] + bm.edges[:] + bm.faces[:]
            res = bmesh.ops.bisect_plane(
                bm,
                geom=geom,
                dist=1e-4,
                plane_co=(0.0, 0.0, 0.0),
                plane_no=(0.0, 0.0, 1.0),
                clear_inner=True,
            )
            cut_edges = [e for e in res["geom_cut"] if isinstance(e, bmesh.types.BMEdge)]
            if cut_edges:
                bmesh.ops.triangle_fill(bm, use_beauty=True, use_dissolve=False, edges=cut_edges)
        bmesh.ops.remove_doubles(bm, verts=bm.verts[:], dist=2e-4)
        bmesh.ops.dissolve_degenerate(bm, dist=2e-4, edges=bm.edges[:])
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        bmesh.ops.triangulate(bm, faces=bm.faces[:])
        low = min(v.co.z for v in bm.verts)
        if low < 0.0:
            for v in bm.verts:
                v.co.z -= low
        for v in bm.verts:
            if v.co.z < 1e-4:
                v.co.z = 0.0
        for f in bm.faces:
            f.smooth = False


def _add_lofted_rings(bm, rings, slot=0, cap_bottom=True, cap_top=True):
    """Creates a closed lofted shell through `rings` (each a list of 3D points of equal length)."""
    v_rings = [[bm.verts.new(p) for p in ring] for ring in rings]
    n = len(v_rings[0])
    for low, high in zip(v_rings, v_rings[1:]):
        for i in range(n):
            j = (i + 1) % n
            f = bm.faces.new((low[i], low[j], high[j], high[i]))
            f.material_index = slot
    if cap_bottom:
        f = bm.faces.new(list(reversed(v_rings[0])))
        f.material_index = slot
    if cap_top:
        f = bm.faces.new(v_rings[-1])
        f.material_index = slot


def _chamfer_square(half_w, chamfer=0.22):
    """8-point CCW chamfered square centered at origin."""
    h = half_w
    c = half_w * (1.0 - chamfer)
    return [
        (c, -h),
        (h, -c),
        (h, c),
        (c, h),
        (-c, h),
        (-h, c),
        (-h, -c),
        (-c, -h),
    ]


def _add_chamfer_tier(bm, z0, z1, w0, w1, slot=0, center=(0.0, 0.0), chamfer=0.22):
    """Adds a closed tapered chamfered-square prism from z0 to z1 with widths w0 to w1."""
    cx, cy = center
    r0 = [(cx + x, cy + y, z0) for x, y in _chamfer_square(w0 * 0.5, chamfer)]
    r1 = [(cx + x, cy + y, z1) for x, y in _chamfer_square(w1 * 0.5, chamfer)]
    _add_lofted_rings(bm, [r0, r1], slot=slot, cap_bottom=True, cap_top=True)


def _add_box(bm, least, most, slot=0):
    mid = [(a + b) * 0.5 for a, b in zip(least, most)]
    sc = [b - a for a, b in zip(least, most)]
    mat = Matrix.Translation(mid) @ Matrix.Diagonal((*sc, 1.0))
    made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
    for f in {face for v in made["verts"] for face in v.link_faces}:
        f.material_index = slot


def _export(ob, filename):
    path = os.path.join(out, filename)
    models.append(gg.export_glb([ob], path))
    return path


# ---------------------------------------------------------------------------
# 1. world_terrain.glb — seamless 8×8 tiled arid desert ground (1.0 × 1.0 × 0.5 m)
# ---------------------------------------------------------------------------


def build_terrain():
    bake_mesh = bpy.data.meshes.new("world_terrain_bake")
    bake_ob = bpy.data.objects.new("world_terrain_bake", bake_mesh)
    bake_mesh.materials.append(desert_terrain_material("world_terrain_proc"))
    bm = bmesh.new()
    try:
        uv = bm.loops.layers.uv.new("UVMap")
        verts = [
            bm.verts.new((-0.5, -0.5, 0.0)),
            bm.verts.new((0.5, -0.5, 0.0)),
            bm.verts.new((0.5, 0.5, 0.0)),
            bm.verts.new((-0.5, 0.5, 0.0)),
        ]
        face = bm.faces.new(verts)
        for loop, coord in zip(face.loops, [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]):
            loop[uv].uv = coord
        bmesh.ops.triangulate(bm, faces=bm.faces[:])
        bm.to_mesh(bake_mesh)
    finally:
        bm.free()

    baked = gg.bake(bake_ob, "world_terrain", size=1024, ao=False, samples=16, margin=0)
    baked_mat = baked["material"]
    bpy.data.objects.remove(bake_ob, do_unlink=True)
    bpy.data.meshes.remove(bake_mesh)

    mesh = bpy.data.meshes.new("world_terrain")
    ob = bpy.data.objects.new("world_terrain", mesh)
    mesh.materials.append(baked_mat)
    bm = bmesh.new()
    try:
        uv = bm.loops.layers.uv.new("UVMap")
        mat = Matrix.Translation((0.0, 0.0, 0.25)) @ Matrix.Diagonal((1.0, 1.0, 0.5, 1.0))
        bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        for face in bm.faces:
            face.normal_update()
            n = face.normal
            for loop in face.loops:
                co = loop.vert.co
                if n.z > 0.5:
                    loop[uv].uv = ((co.x + 0.5) * 4.0, (co.y + 0.5) * 4.0)
                elif n.z < -0.5:
                    loop[uv].uv = (co.x + 0.5, co.y + 0.5)
                elif abs(n.x) > 0.5:
                    loop[uv].uv = ((co.y + 0.5) * 4.0, co.z * 2.0)
                else:
                    loop[uv].uv = ((co.x + 0.5) * 4.0, co.z * 2.0)
            face.smooth = False
        bmesh.ops.triangulate(bm, faces=bm.faces[:])
        bm.to_mesh(mesh)
    finally:
        bm.free()

    _export(ob, "world_terrain.glb")
    return ob


# ---------------------------------------------------------------------------
# 2. world_mesa.glb — stratified multi-tier canyon mesa / desert butte
# ---------------------------------------------------------------------------


def build_mesa():
    mesh = bpy.data.meshes.new("world_mesa")
    ob = bpy.data.objects.new("world_mesa", mesh)
    mesh.materials.append(stratified_sandstone_material("world_mesa_stone", seed=11, warm_shift=0.0))

    # 16-sided sculpted geological contour with bold buttress spurs and recessed erosion gullies.
    main_profile = [
        0.52, 0.45, 0.51, 0.42, 0.49, 0.54, 0.44, 0.40,
        0.50, 0.53, 0.43, 0.48, 0.41, 0.47, 0.53, 0.45,
    ]
    # Broad splayed talus skirt, sheer lower cliff, distinct mid terrace, crisp caprock rim.
    main_tiers = [
        (0.00, 1.00, 0.000),
        (0.09, 0.86, 0.018),
        (0.17, 0.72, 0.022),
        (0.21, 0.67, 0.018),
        (0.36, 0.64, 0.020),
        (0.41, 0.53, 0.016),  # wide mid-elevation stepped canyon terrace
        (0.45, 0.50, 0.016),
        (0.62, 0.47, 0.018),  # sheer upper red sandstone cliff
        (0.69, 0.52, 0.018),  # resistant sandstone caprock lip
        (0.74, 0.46, 0.012),  # crisp beveled mesa rim
        (0.76, 0.22, 0.008),  # broad plateau summit
    ]

    # Flanking subsidiary canyon shoulder / mitten buttress fused into the main talus.
    spur_profile = [0.25, 0.21, 0.26, 0.22, 0.24, 0.20, 0.25, 0.22, 0.23, 0.20]
    spur_tiers = [
        (0.00, 1.00, 0.000),
        (0.10, 0.82, 0.014),
        (0.18, 0.68, 0.016),
        (0.32, 0.62, 0.015),
        (0.37, 0.50, 0.012),
        (0.47, 0.48, 0.012),
        (0.51, 0.41, 0.010),
    ]

    def make_rings(profile, tiers, center, aspect, angle_off, seed_vec):
        cx, cy = center
        ax, ay = aspect
        n = len(profile)
        rings = []
        for z, r_scale, n_amp in tiers:
            ring = []
            for i in range(n):
                ang = 2.0 * math.pi * i / n + angle_off
                r = profile[i] * r_scale
                x = cx + math.cos(ang) * r * ax
                y = cy + math.sin(ang) * r * ay
                if n_amp > 0.0:
                    sample = Vector((x * 2.8, y * 2.8, z * 4.2)) + seed_vec
                    dx = noise.noise(sample) * n_amp
                    dy = noise.noise(sample + Vector((17.3, 5.1, 2.9))) * n_amp
                    dz = noise.noise(sample + Vector((3.7, 13.9, 8.1))) * (n_amp * 0.45)
                    x += dx
                    y += dy
                    z_eff = max(0.02, z + dz)
                else:
                    z_eff = z
                ring.append((round(x, 4), round(y, 4), round(z_eff, 4)))
            rings.append(ring)
        return rings

    bm = bmesh.new()
    try:
        _add_lofted_rings(
            bm,
            make_rings(main_profile, main_tiers, (-0.06, 0.03), (1.02, 0.90), 0.18, Vector((2.1, 4.7, 1.3))),
            slot=0,
        )
        _add_lofted_rings(
            bm,
            make_rings(spur_profile, spur_tiers, (0.28, -0.17), (0.95, 1.05), 0.65, Vector((9.4, 1.8, 5.2))),
            slot=0,
        )
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        bm.to_mesh(mesh)
    finally:
        bm.free()

    gg.kit._merge(ob)
    _clean_and_seat(ob, bisect_z0=False)
    with gg.edit(ob) as bm:
        xs = [v.co.x for v in bm.verts]
        ys = [v.co.y for v in bm.verts]
        cx = (min(xs) + max(xs)) * 0.5
        cy = (min(ys) + max(ys)) * 0.5
        for v in bm.verts:
            v.co.x -= cx
            v.co.y -= cy
    gg.finish(ob, "world_mesa", size=512, ao=True, samples=16)
    _export(ob, "world_mesa.glb")
    return ob


# ---------------------------------------------------------------------------
# 3. world_arch.glb — monumental weathered sandstone arch with clear sky opening
# ---------------------------------------------------------------------------


def build_arch():
    mesh = bpy.data.meshes.new("world_arch")
    ob = bpy.data.objects.new("world_arch", mesh)
    mesh.materials.append(stratified_sandstone_material("world_arch_stone", seed=29, warm_shift=0.18))

    # Swept continuous horseshoe/Roman sandstone arch spanning Blender Y (left-to-right from Eastbound camera).
    # Each station specifies (center_y, center_z, out_ny, out_nz, depth_x, thick_r, erode)
    # where (out_ny, out_nz) ALWAYS points radially OUTWARD from the arch interior — zero twist!
    def section_ring(center_y, center_z, out_ny, out_nz, depth_x, thick_r, chamfer=0.26, erode=0.0):
        nlen = math.hypot(out_ny, out_nz)
        ny, nz = out_ny / nlen, out_nz / nlen
        hx = depth_x * 0.5
        hr = thick_r * 0.5
        cx = hx * (1.0 - chamfer)
        cr = hr * (1.0 - chamfer)
        # 8-point beveled rectangular cross-section (u along X, v along outward normal).
        pts_2d = [
            (cx, -hr),
            (hx, -cr),
            (hx, cr),
            (cx, hr),
            (-cx, hr),
            (-hx, cr),
            (-hx, -cr),
            (-cx, -hr),
        ]
        ring = []
        for u, v in pts_2d:
            px = u
            py = center_y + ny * v
            pz = center_z + nz * v
            if erode > 0.0:
                s = Vector((px * 3.5 + 1.9, py * 3.5 + 6.2, pz * 3.5 + 3.1))
                px += noise.noise(s) * erode
                py += noise.noise(s + Vector((8.1, 2.3, 4.7))) * erode
                pz += noise.noise(s + Vector((3.4, 9.5, 1.2))) * (erode * 0.65)
            ring.append((round(px, 4), round(py, 4), round(pz, 4)))
        return ring

    # Centerline path from left pier footing (-Y, z=0) -> arch crown (y=0, z=0.81) -> right pier (+Y, z=0).
    stations = [
        # Left battered pier: outward normal points (-1, 0) (toward -Y).
        (-0.50, -0.02, -1.0, 0.0, 0.56, 0.36, 0.000),  # wide battered base
        (-0.48,  0.14, -1.0, 0.0, 0.49, 0.30, 0.012),  # plinth step
        (-0.45,  0.34, -1.0, 0.0, 0.44, 0.25, 0.014),  # tapered pier shaft
        (-0.45,  0.42, -1.0, 0.0, 0.48, 0.29, 0.011),  # projecting impost capital base
        (-0.45,  0.46, -1.0, 0.0, 0.47, 0.27, 0.011),  # impost capital top (springline)
    ]

    # Semicircular/elliptical arch curve from ang = π (left) to ang = 0 (right).
    # Outward radial normal is simply (cos(ang), sin(ang)) — guaranteed smooth & twist-free!
    R_y = 0.45
    R_z = 0.35
    arch_steps = 12
    for k in range(1, arch_steps):
        t = k / arch_steps
        ang = math.pi * (1.0 - t)
        cy = R_y * math.cos(ang)
        cz = 0.46 + R_z * math.sin(ang)
        # Normal to ellipse (R_y cos, R_z sin) is (R_z cos, R_y sin).
        ny = R_z * math.cos(ang)
        nz = R_y * math.sin(ang)
        crown_weight = math.exp(-((t - 0.5) / 0.14) ** 2)
        dx = 0.42 - 0.03 * math.sin(math.pi * t) + 0.05 * crown_weight
        tr = 0.24 - 0.02 * math.sin(math.pi * t) + 0.05 * crown_weight
        stations.append((cy, cz, ny, nz, dx, tr, 0.012))

    # Right battered pier: outward normal points (+1, 0) (toward +Y).
    stations.extend([
        (0.45,  0.46, 1.0, 0.0, 0.47, 0.27, 0.011),
        (0.45,  0.42, 1.0, 0.0, 0.48, 0.29, 0.011),
        (0.45,  0.34, 1.0, 0.0, 0.44, 0.25, 0.014),
        (0.48,  0.14, 1.0, 0.0, 0.49, 0.30, 0.012),
        (0.50, -0.02, 1.0, 0.0, 0.56, 0.36, 0.000),
    ])

    rings = [section_ring(*st) for st in stations]

    bm = bmesh.new()
    try:
        _add_lofted_rings(bm, rings, slot=0, cap_bottom=True, cap_top=True)
        # Flanking battered sandstone talus buttresses anchoring each pier base.
        _add_chamfer_tier(bm, -0.02, 0.24, 0.40, 0.24, slot=0, center=(0.02, -0.56), chamfer=0.28)
        _add_chamfer_tier(bm, -0.02, 0.21, 0.38, 0.22, slot=0, center=(-0.02,  0.56), chamfer=0.28)
        # Carved proud keystone block crowning the arch apex.
        _add_chamfer_tier(bm, 0.72, 0.96, 0.26, 0.20, slot=0, center=(0.0, 0.0), chamfer=0.22)
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        bm.to_mesh(mesh)
    finally:
        bm.free()

    gg.kit._merge(ob)
    _clean_and_seat(ob, bisect_z0=True)
    # Subtle 15° cant around Z so Eastbound camera sees both the wide sky opening and sculpted 3D pier faces.
    ob.data.transform(Matrix.Rotation(math.radians(15.0), 4, "Z"))
    gg.finish(ob, "world_arch", size=512, ao=True, samples=16)
    _export(ob, "world_arch.glb")
    return ob


# ---------------------------------------------------------------------------
# 4. world_tower.glb — ancient stepped watchtower / desert beacon obelisk
# ---------------------------------------------------------------------------


def build_tower():
    mesh = bpy.data.meshes.new("world_tower")
    ob = bpy.data.objects.new("world_tower", mesh)
    STONE, DARK, BRONZE = 0, 1, 2
    mesh.materials.append(ashlar_sandstone_material("world_tower_stone", seed=41))
    mesh.materials.append(dark_stone_trim_material("world_tower_dark", seed=42))
    mesh.materials.append(weathered_bronze_material("world_tower_bronze", seed=43))

    bm = bmesh.new()
    try:
        # 1. Heavy stepped volcanic-stone foundation & battered masonry plinth.
        _add_chamfer_tier(bm, 0.00, 0.11, 0.70, 0.64, slot=DARK)
        _add_chamfer_tier(bm, 0.09, 0.30, 0.60, 0.49, slot=STONE)
        _add_chamfer_tier(bm, 0.28, 0.35, 0.55, 0.52, slot=DARK)

        # 2. Lower tapered stone shaft + 4 tapered corner buttress pilasters.
        _add_chamfer_tier(bm, 0.33, 0.64, 0.46, 0.41, slot=STONE)
        for sx in (-1.0, 1.0):
            for sy in (-1.0, 1.0):
                _add_chamfer_tier(
                    bm, 0.31, 0.96, 0.12, 0.09, slot=STONE, center=(sx * 0.165, sy * 0.165), chamfer=0.25
                )

        # 3. Lower weathered bronze collar band wrapping the shaft cleanly.
        _add_chamfer_tier(bm, 0.60, 0.67, 0.47, 0.46, slot=BRONZE)

        # 4. Upper tapered shaft with deeply framed recessed embrasure slits on all 4 cardinal faces.
        _add_chamfer_tier(bm, 0.65, 0.98, 0.40, 0.35, slot=STONE)
        for sign in (-1.0, 1.0):
            # Full-height dark embrasure recess backed into the tapered shaft, framed by proud jambs & lintel.
            # Shaft half-width tapers from 0.20 at z=0.65 to 0.175 at z=0.98, so protrude dark backing to 0.197
            # and stone frame pilasters/lintel/sill out to 0.214.
            def _range_x(inner, outer):
                a, b = sign * inner, sign * outer
                return (min(a, b), max(a, b))

            x0, x1 = _range_x(0.155, 0.197)
            fx0, fx1 = _range_x(0.160, 0.214)
            _add_box(bm, (x0, -0.028, 0.72), (x1, 0.028, 0.90), slot=DARK)
            for sy in (-1.0, 1.0):
                _add_box(bm, (fx0, sy * 0.044 - 0.018, 0.70), (fx1, sy * 0.044 + 0.018, 0.92), slot=STONE)
            _add_box(bm, (fx0, -0.064, 0.892), (fx1, 0.064, 0.928), slot=DARK)
            _add_box(bm, (fx0, -0.064, 0.692), (fx1, 0.064, 0.725), slot=DARK)

            y0, y1 = _range_x(0.155, 0.197)
            fy0, fy1 = _range_x(0.160, 0.214)
            _add_box(bm, (-0.028, y0, 0.72), (0.028, y1, 0.90), slot=DARK)
            for sx in (-1.0, 1.0):
                _add_box(bm, (sx * 0.044 - 0.018, fy0, 0.70), (sx * 0.044 + 0.018, fy1, 0.92), slot=STONE)
            _add_box(bm, (-0.064, fy0, 0.892), (0.064, fy1, 0.928), slot=DARK)
            _add_box(bm, (-0.064, fy0, 0.692), (0.064, fy1, 0.725), slot=DARK)

        # 5. Upper weathered bronze crown collar band.
        _add_chamfer_tier(bm, 0.94, 1.02, 0.42, 0.43, slot=BRONZE)

        # 6. Flared corbeled stone parapet gallery & dark-stone coping rim.
        _add_chamfer_tier(bm, 1.00, 1.12, 0.37, 0.49, slot=STONE)
        _add_chamfer_tier(bm, 1.10, 1.16, 0.51, 0.51, slot=DARK)

        # 7. Four dark-stone corner crenellations (merlons) framing clear crown embrasures.
        for sx in (-1.0, 1.0):
            for sy in (-1.0, 1.0):
                mx, my = sx * 0.175, sy * 0.175
                _add_box(bm, (mx - 0.075, my - 0.075, 1.14), (mx + 0.075, my + 0.075, 1.29), slot=DARK)
                _add_box(bm, (mx - 0.055, my - 0.055, 1.27), (mx + 0.055, my + 0.055, 1.31), slot=STONE)

        # 8. Central beacon pedestal & weathered bronze finial obelisk rising to z = 1.35 m.
        _add_chamfer_tier(bm, 1.14, 1.23, 0.22, 0.17, slot=DARK)
        _add_chamfer_tier(bm, 1.21, 1.35, 0.13, 0.03, slot=BRONZE)

        for v in bm.verts:
            v.co = Vector([round(c, 4) for c in v.co])
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        bm.to_mesh(mesh)
    finally:
        bm.free()

    gg.kit._merge(ob)
    _clean_and_seat(ob, bisect_z0=False)
    gg.finish(ob, "world_tower", size=512, ao=True, samples=16)
    _export(ob, "world_tower.glb")
    return ob


# ---------------------------------------------------------------------------
# 5. world_monolith.glb — clustered hexagonal basalt rock spires
# ---------------------------------------------------------------------------


def build_monolith():
    mesh = bpy.data.meshes.new("world_monolith")
    ob = bpy.data.objects.new("world_monolith", mesh)
    mesh.materials.append(volcanic_basalt_material("world_monolith_basalt", seed=57))

    def add_basalt_column(bm, base_xy, radius, height, lean_deg, lean_dir_deg, twist_deg, cleave_tilt, cleave_dir):
        """Adds one angled hexagonal basalt spire with an obliquely cleaved fractured top."""
        sides = 6
        bx, by = base_xy
        lean_rad = math.radians(lean_deg)
        dir_rad = math.radians(lean_dir_deg)
        axis_lean = Vector((-math.sin(dir_rad), math.cos(dir_rad), 0.0))
        rot = Matrix.Rotation(lean_rad, 4, axis_lean) @ Matrix.Rotation(math.radians(twist_deg), 4, "Z")
        xform = Matrix.Translation((bx, by, 0.0)) @ rot

        levels = [
            (-0.14, 1.06),
            (height * 0.38, 1.01),
            (height * 0.72, 0.96),
            (height * 0.95, 0.90),
        ]
        rings = []
        for idx, (z_lv, r_sc) in enumerate(levels):
            ring = []
            for k in range(sides):
                ang = 2.0 * math.pi * k / sides
                r = radius * r_sc * (1.0 + 0.06 * math.sin(k * 2.3 + twist_deg))
                lx = math.cos(ang) * r
                ly = math.sin(ang) * r
                lz = z_lv
                if idx == len(levels) - 1:
                    proj = math.cos(ang - cleave_dir) * r
                    lz += proj * math.tan(math.radians(cleave_tilt))
                p = xform @ Vector((lx, ly, lz))
                ring.append((round(p.x, 4), round(p.y, 4), round(p.z, 4)))
            rings.append(ring)

        apex_ring = []
        for k in range(sides):
            ang = 2.0 * math.pi * k / sides
            r = radius * 0.58
            lx = math.cos(ang) * r
            ly = math.sin(ang) * r
            proj = math.cos(ang - cleave_dir) * r
            lz = height + proj * math.tan(math.radians(cleave_tilt)) + 0.025
            p = xform @ Vector((lx, ly, lz))
            apex_ring.append((round(p.x, 4), round(p.y, 4), round(p.z, 4)))
        rings.append(apex_ring)

        _add_lofted_rings(bm, rings, slot=0, cap_bottom=True, cap_top=True)

    columns = [
        ((-0.02,  0.01), 0.175, 1.12,  4.5,   25.0, 12.0, 26.0,  0.4),
        ((-0.19,  0.13), 0.155, 0.88,  9.0,  140.0, 38.0, 24.0,  2.2),
        (( 0.18,  0.14), 0.145, 0.72, 11.5,   38.0,  5.0, 28.0,  1.1),
        (( 0.14, -0.18), 0.150, 0.58, 10.0,  -52.0, 27.0, 22.0, -0.8),
        ((-0.21, -0.15), 0.155, 0.43, 13.0, -142.0, 51.0, 20.0,  3.0),
        (( 0.01,  0.25), 0.135, 0.30,  8.5,   88.0, 19.0, 18.0,  1.7),
    ]

    bm = bmesh.new()
    try:
        for col in columns:
            add_basalt_column(bm, *col)
        root_profile = [0.46, 0.42, 0.47, 0.41, 0.45, 0.40, 0.46, 0.43, 0.45, 0.40]
        root_rings = []
        for z_lv, sc in [(-0.08, 1.02), (0.04, 0.94), (0.14, 0.76), (0.19, 0.58)]:
            ring = []
            for i, r in enumerate(root_profile):
                ang = 2.0 * math.pi * i / len(root_profile) + 0.3
                ring.append((round(math.cos(ang) * r * sc, 4), round(math.sin(ang) * r * sc, 4), z_lv))
            root_rings.append(ring)
        _add_lofted_rings(bm, root_rings, slot=0, cap_bottom=True, cap_top=True)
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        bm.to_mesh(mesh)
    finally:
        bm.free()

    gg.kit._merge(ob)
    _clean_and_seat(ob, bisect_z0=True)
    gg.finish(ob, "world_monolith", size=512, ao=True, samples=16)
    _export(ob, "world_monolith.glb")
    return ob


build_terrain()
build_mesa()
build_arch()
build_tower()
build_monolith()

result = [os.path.relpath(path, args["assets"]) for path in models]
