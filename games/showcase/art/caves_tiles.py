# SPDX-License-Identifier: GPL-3.0-or-later
"""The caves scene's tile sheet (16 columns x 4 rows, 64 px/tile under ortho).

Because caves.ron uses TileLight (CORNER_LIGHT) with zero dynamic Light entities,
crisp top-left directional bevel shading and raytraced Cycles Ambient Occlusion
are baked directly into each material's Base Color!

Layout (64 cells):
  0..15  : Surface turf ("g", Joins::Sides) — lush layered grass cap, dangling roots, warm loam
  16..31 : Subsoil dirt ("d", Joins::Sides) — earthy clay strata, embedded pebbles, sculpted edges
  32..47 : Granite stone ("#", Joins::Sides) — chiseled slate-blue-grey fractured cavern rock
  48..51 : Ore rock ("o", 4 variants) — dark granite shot through with glittering gold/amber crystals
  52..55 : Cavern backwall (".", 4 variants) — deep recessed dark slate rock strata & cracks
  56..57 : Lava ("~", 2 frames) — dark volcanic basalt crust & incandescent orange-gold magma fissures
  58..59 : Wall torch ("*", 2 frames) — wrought-iron sconce, wooden shaft & flickering flame (transparent bg)
  60..63 : Clear padding (gg.blank)
"""

import math
import os

import bmesh
import bpy
import numpy as np
from mathutils import Matrix, Vector

out = os.path.join(args["assets"], "art", ".caves_tiles")
gg.empty()
models = []

UP, RIGHT, DOWN, LEFT = 1, 2, 4, 8


def srgb(r, g, b):
    def lin(c):
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    return (lin(r), lin(g), lin(b))


def clamp_xy(v):
    return max(-0.5, min(0.5, v))


def baked_shaded_mat(
    name, dark_srgb, light_srgb,
    bump_scale=10.0, bump_strength=0.45,
    ao_min=0.42, ao_dist=0.22, use_ao=True,
    key_min=0.38, key_max=1.18,
    spec_strength=0.0, spec_color=(1.0, 0.94, 0.72), spec_power=14.0,
    seed=0, period=True, roughness=0.85, metallic=0.0,
):
    """Material that bakes top-left directional shading (+ optional Cycles AO) into Base Color."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")

    if period:
        vec, w = gg.field.torus(tree, 1.0, height=1.0)
        shift = tree.nodes.new("ShaderNodeVectorMath")
        shift.operation = "ADD"
        shift.inputs[1].default_value = (seed * 13.37, seed * 7.71, seed * 3.19)
        tree.links.new(vec, shift.inputs[0])
        w_add = tree.nodes.new("ShaderNodeMath")
        w_add.operation = "ADD"
        w_add.inputs[1].default_value = seed * 5.3
        tree.links.new(w, w_add.inputs[0])

        noise = tree.nodes.new("ShaderNodeTexNoise")
        noise.noise_dimensions = "4D"
        noise.inputs["Scale"].default_value = bump_scale
        noise.inputs["Detail"].default_value = 5.0
        noise.inputs["Roughness"].default_value = 0.6
        tree.links.new(shift.outputs["Vector"], noise.inputs["Vector"])
        tree.links.new(w_add.outputs["Value"], noise.inputs["W"])

        vor = tree.nodes.new("ShaderNodeTexVoronoi")
        vor.voronoi_dimensions = "4D"
        vor.inputs["Scale"].default_value = bump_scale * 2.4
        tree.links.new(shift.outputs["Vector"], vor.inputs["Vector"])
        tree.links.new(w_add.outputs["Value"], vor.inputs["W"])
    else:
        coords = tree.nodes.new("ShaderNodeTexCoord")
        shift = tree.nodes.new("ShaderNodeVectorMath")
        shift.operation = "ADD"
        shift.inputs[1].default_value = (seed * 13.37, seed * 7.71, seed * 3.19)
        tree.links.new(coords.outputs["Object"], shift.inputs[0])

        noise = tree.nodes.new("ShaderNodeTexNoise")
        noise.inputs["Scale"].default_value = bump_scale
        noise.inputs["Detail"].default_value = 4.0
        noise.inputs["Roughness"].default_value = 0.55
        tree.links.new(shift.outputs["Vector"], noise.inputs["Vector"])

        vor = tree.nodes.new("ShaderNodeTexVoronoi")
        vor.inputs["Scale"].default_value = bump_scale * 2.2
        tree.links.new(shift.outputs["Vector"], vor.inputs["Vector"])

    # Combine broad mottle and fine grit into albedo ramp and height bump.
    h_mix = tree.nodes.new("ShaderNodeMath")
    h_mix.operation = "MULTIPLY_ADD"
    h_mix.inputs[1].default_value = 0.25
    tree.links.new(vor.outputs["Distance"], h_mix.inputs[0])
    tree.links.new(noise.outputs["Fac"], h_mix.inputs[2])

    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.30
    ramp.color_ramp.elements[0].color = (*srgb(*dark_srgb), 1.0)
    ramp.color_ramp.elements[1].position = 0.85
    ramp.color_ramp.elements[1].color = (*srgb(*light_srgb), 1.0)
    tree.links.new(h_mix.outputs["Value"], ramp.inputs["Fac"])

    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = bump_strength
    bump.inputs["Distance"].default_value = 0.022
    tree.links.new(h_mix.outputs["Value"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])

    # Directional key shading matching ortho.ron light (-0.48, 0.70, 0.53)
    dot_key = tree.nodes.new("ShaderNodeVectorMath")
    dot_key.operation = "DOT_PRODUCT"
    dot_key.inputs[1].default_value = (-0.48, 0.70, 0.53)
    tree.links.new(bump.outputs["Normal"], dot_key.inputs[0])

    key_mr = tree.nodes.new("ShaderNodeMapRange")
    key_mr.inputs["From Min"].default_value = -0.35
    key_mr.inputs["From Max"].default_value = 1.0
    key_mr.inputs["To Min"].default_value = key_min
    key_mr.inputs["To Max"].default_value = key_max
    tree.links.new(dot_key.outputs["Value"], key_mr.inputs["Value"])

    shade_out = key_mr.outputs["Result"]
    if use_ao:
        ao = tree.nodes.new("ShaderNodeAmbientOcclusion")
        ao.samples = 12
        ao.only_local = True
        ao.inputs["Distance"].default_value = ao_dist
        ao_mr = tree.nodes.new("ShaderNodeMapRange")
        ao_mr.inputs["From Min"].default_value = 0.0
        ao_mr.inputs["From Max"].default_value = 1.0
        ao_mr.inputs["To Min"].default_value = ao_min
        ao_mr.inputs["To Max"].default_value = 1.0
        tree.links.new(ao.outputs["AO"], ao_mr.inputs["Value"])

        shade = tree.nodes.new("ShaderNodeMath")
        shade.operation = "MULTIPLY"
        tree.links.new(key_mr.outputs["Result"], shade.inputs[0])
        tree.links.new(ao_mr.outputs["Result"], shade.inputs[1])
        shade_out = shade.outputs["Value"]

    lit_col = tree.nodes.new("ShaderNodeVectorMath")
    lit_col.operation = "SCALE"
    tree.links.new(ramp.outputs["Color"], lit_col.inputs[0])
    tree.links.new(shade_out, lit_col.inputs["Scale"])

    out_socket = lit_col.outputs["Vector"]
    if spec_strength > 0.0:
        dot_h = tree.nodes.new("ShaderNodeVectorMath")
        dot_h.operation = "DOT_PRODUCT"
        dot_h.inputs[1].default_value = (-0.274, 0.400, 0.874)
        tree.links.new(bump.outputs["Normal"], dot_h.inputs[0])
        clamp_h = tree.nodes.new("ShaderNodeClamp")
        tree.links.new(dot_h.outputs["Value"], clamp_h.inputs["Value"])
        pow_h = tree.nodes.new("ShaderNodeMath")
        pow_h.operation = "POWER"
        pow_h.inputs[1].default_value = spec_power
        tree.links.new(clamp_h.outputs["Result"], pow_h.inputs[0])
        spec_mul = tree.nodes.new("ShaderNodeMath")
        spec_mul.operation = "MULTIPLY"
        spec_mul.inputs[1].default_value = spec_strength
        tree.links.new(pow_h.outputs["Value"], spec_mul.inputs[0])
        spec_vec = tree.nodes.new("ShaderNodeVectorMath")
        spec_vec.operation = "SCALE"
        spec_vec.inputs[0].default_value = spec_color
        tree.links.new(spec_mul.outputs["Value"], spec_vec.inputs["Scale"])
        add_spec = tree.nodes.new("ShaderNodeVectorMath")
        add_spec.operation = "ADD"
        tree.links.new(out_socket, add_spec.inputs[0])
        tree.links.new(spec_vec.outputs["Vector"], add_spec.inputs[1])
        out_socket = add_spec.outputs["Vector"]

    # Clamp baked Base Color strictly to [0, 1] so specular highlights never overflow sRGB baking!
    clamp_max = tree.nodes.new("ShaderNodeVectorMath")
    clamp_max.operation = "MINIMUM"
    clamp_max.inputs[1].default_value = (1.0, 1.0, 1.0)
    tree.links.new(out_socket, clamp_max.inputs[0])
    clamp_min = tree.nodes.new("ShaderNodeVectorMath")
    clamp_min.operation = "MAXIMUM"
    clamp_min.inputs[1].default_value = (0.0, 0.0, 0.0)
    tree.links.new(clamp_max.outputs["Vector"], clamp_min.inputs[0])

    tree.links.new(clamp_min.outputs["Vector"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    return mat


def plain_glow_mat(name, color_srgb, roughness=0.4):
    """Unshaded luminous material for molten magma cracks and torch flames."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    surface = next(n for n in mat.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    surface.inputs["Base Color"].default_value = (*srgb(*color_srgb), 1.0)
    surface.inputs["Roughness"].default_value = roughness
    return mat


def add_heightfield(bm, xs, ys, zs, slot_fn, smooth=False, z_floor=0.0):
    """Adds a watertight closed heightfield slab over xs x ys with bottom at z_floor."""
    ny, nx = zs.shape
    top_v = [[bm.verts.new((xs[i], ys[j], float(zs[j, i]))) for i in range(nx)] for j in range(ny)]
    bot_v = [[bm.verts.new((xs[i], ys[j], z_floor)) for i in range(nx)] for j in range(ny)]
    # Top faces
    for j in range(ny - 1):
        for i in range(nx - 1):
            f = bm.faces.new((top_v[j][i], top_v[j][i + 1], top_v[j + 1][i + 1], top_v[j + 1][i]))
            cx = 0.5 * (xs[i] + xs[i + 1])
            cy = 0.5 * (ys[j] + ys[j + 1])
            cz = 0.25 * (zs[j, i] + zs[j, i + 1] + zs[j + 1, i + 1] + zs[j + 1, i])
            f.material_index = slot_fn(cx, cy, cz, i, j)
            f.smooth = smooth
    # Bottom face (single quad via outer boundary or grid)
    b00, b10 = bot_v[0][0], bot_v[0][nx - 1]
    b11, b01 = bot_v[ny - 1][nx - 1], bot_v[ny - 1][0]
    # Perimeter skirts (using only perimeter bottom verts)
    for i in range(nx - 1):
        bm.faces.new((bot_v[0][i], bot_v[0][i + 1], top_v[0][i + 1], top_v[0][i])).material_index = 0
        bm.faces.new((top_v[ny - 1][i], top_v[ny - 1][i + 1], bot_v[ny - 1][i + 1], bot_v[ny - 1][i])).material_index = 0
    for j in range(ny - 1):
        bm.faces.new((top_v[j][0], bot_v[j][0], bot_v[j + 1][0], top_v[j + 1][0])).material_index = 0
        bm.faces.new((bot_v[j][nx - 1], top_v[j][nx - 1], top_v[j + 1][nx - 1], bot_v[j + 1][nx - 1])).material_index = 0
    # Close bottom perimeter cleanly
    ring_bot = (
        [bot_v[0][i] for i in range(nx)]
        + [bot_v[j][nx - 1] for j in range(1, ny)]
        + [bot_v[ny - 1][i] for i in range(nx - 2, -1, -1)]
        + [bot_v[j][0] for j in range(ny - 2, 0, -1)]
    )
    bm.faces.new(list(reversed(ring_bot))).material_index = 0
    # Remove interior unused bot_v
    unused = [bot_v[j][i] for j in range(1, ny - 1) for i in range(1, nx - 1)]
    if unused:
        bmesh.ops.delete(bm, geom=unused, context="VERTS")


def add_dome(bm, cx, cy, z0, rx, ry, h, slot=0, segs=8, smooth=False):
    r0, r1 = [], []
    for k in range(segs):
        a = 2.0 * math.pi * k / segs
        r0.append(bm.verts.new((clamp_xy(cx + math.cos(a) * rx), clamp_xy(cy + math.sin(a) * ry), z0)))
        r1.append(bm.verts.new((clamp_xy(cx + math.cos(a) * rx * 0.62), clamp_xy(cy + math.sin(a) * ry * 0.62), z0 + h * 0.72)))
    top_v = bm.verts.new((clamp_xy(cx), clamp_xy(cy), z0 + h))
    bm.faces.new(list(reversed(r0))).material_index = slot
    for k in range(segs):
        j = (k + 1) % segs
        f1 = bm.faces.new((r0[k], r0[j], r1[j], r1[k]))
        f2 = bm.faces.new((r1[k], r1[j], top_v))
        f1.material_index = slot
        f2.material_index = slot
        f1.smooth = smooth
        f2.smooth = smooth


def add_crystal(bm, base_xyz, tip_xyz, radius, slot=0, segs=5):
    """Faceted crystal spire prism jutting from base_xyz to tip_xyz."""
    v0, v1 = Vector(base_xyz), Vector(tip_xyz)
    axis = v1 - v0
    length = axis.length
    if length < 0.01:
        return
    z_ax = axis.normalized()
    ref = Vector((0.0, 0.0, 1.0)) if abs(z_ax.z) < 0.9 else Vector((1.0, 0.0, 0.0))
    x_ax = ref.cross(z_ax).normalized()
    y_ax = z_ax.cross(x_ax).normalized()
    shoulder = v0 + axis * 0.68
    ring_b, ring_s = [], []
    for k in range(segs):
        a = 2.0 * math.pi * k / segs
        off = (x_ax * math.cos(a) + y_ax * math.sin(a)) * radius
        pb = v0 + off * 0.92
        ps = shoulder + off
        ring_b.append(bm.verts.new((clamp_xy(pb.x), clamp_xy(pb.y), max(0.02, pb.z))))
        ring_s.append(bm.verts.new((clamp_xy(ps.x), clamp_xy(ps.y), max(0.02, ps.z))))
    tip_v = bm.verts.new((clamp_xy(v1.x), clamp_xy(v1.y), max(0.02, v1.z)))
    bm.faces.new(list(reversed(ring_b))).material_index = slot
    for k in range(segs):
        j = (k + 1) % segs
        bm.faces.new((ring_b[k], ring_b[j], ring_s[j], ring_s[k])).material_index = slot
        bm.faces.new((ring_s[k], ring_s[j], tip_v)).material_index = slot


def add_cylinder_3d(bm, p0, p1, r0, r1, slot=0, segs=8, clamp=True):
    v0, v1 = Vector(p0), Vector(p1)
    delta = v1 - v0
    length = delta.length
    if length < 1e-4:
        return
    z_axis = delta.normalized()
    up = Vector((0.0, 0.0, 1.0)) if abs(z_axis.z) < 0.9 else Vector((1.0, 0.0, 0.0))
    x_axis = up.cross(z_axis).normalized()
    y_axis = z_axis.cross(x_axis).normalized()
    rot = Matrix((
        (x_axis.x, y_axis.x, z_axis.x, 0.0),
        (x_axis.y, y_axis.y, z_axis.y, 0.0),
        (x_axis.z, y_axis.z, z_axis.z, 0.0),
        (0.0, 0.0, 0.0, 1.0),
    ))
    mat = Matrix.Translation((v0 + v1) * 0.5) @ rot
    made = bmesh.ops.create_cone(
        bm, cap_ends=True, cap_tris=False, segments=segs, radius1=r0, radius2=r1, depth=length, matrix=mat
    )
    if clamp:
        for v in made["verts"]:
            v.co.x = clamp_xy(v.co.x)
            v.co.y = clamp_xy(v.co.y)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_ellipsoid(bm, center, radii, slot=0, rot_z=0.0, segs=10, rings=6):
    mat = Matrix.Translation(center) @ Matrix.Rotation(rot_z, 4, "Z") @ Matrix.Diagonal((*radii, 1.0))
    made = bmesh.ops.create_uvsphere(bm, u_segments=segs, v_segments=rings, radius=1.0, matrix=mat)
    for v in made["verts"]:
        v.co.x = clamp_xy(v.co.x)
        v.co.y = clamp_xy(v.co.y)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def finalize_mesh(name, bm, materials, size=128, merge=False, samples=10, strip_skirts=False, bake_ao=True):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
    for v in bm.verts:
        v.co = (round(clamp_xy(v.co.x), 4), round(clamp_xy(v.co.y), 4), round(v.co.z, 4))
    bm.to_mesh(mesh)
    bm.free()
    if merge:
        gg.kit._merge(ob)
    with gg.edit(ob) as bm2:
        if strip_skirts:
            # Remove invisible bottom & 90-degree perimeter skirt faces AFTER boolean merge so
            # smooth vertex normals on joined tile edges NEVER bend 45° into fake grid seams!
            bm2.faces.ensure_lookup_table()
            gone = []
            for f in bm2.faces:
                f.normal_update()
                if f.normal.z < -0.5:
                    gone.append(f)
                elif abs(f.normal.z) < 0.25:
                    c = f.calc_center_median()
                    if abs(c.x) > 0.495 or abs(c.y) > 0.495:
                        gone.append(f)
            if gone:
                bmesh.ops.delete(bm2, geom=gone, context="FACES")
            loose = [v for v in bm2.verts if not v.link_faces]
            if loose:
                bmesh.ops.delete(bm2, geom=loose, context="VERTS")
        bmesh.ops.dissolve_degenerate(bm2, dist=1e-4, edges=bm2.edges[:])
        bmesh.ops.triangulate(bm2, faces=bm2.faces[:])
        for v in bm2.verts:
            v.co.x = clamp_xy(v.co.x)
            v.co.y = clamp_xy(v.co.y)
    gg.unwrap(ob, size=size)
    gg.bake(ob, name, size=size, ao=bake_ao, samples=samples, ao_samples=16)
    return ob


def edge_bevel(X, Y, mask, bevel_width=0.22, wave_amp=0.03):
    """Returns 0..1 smooth edge-bevel factor dropping toward exposed sides of Joins::Sides."""
    has_up = bool(mask & UP)
    has_right = bool(mask & RIGHT)
    has_down = bool(mask & DOWN)
    has_left = bool(mask & LEFT)

    # Periodic edge wave so adjacent exposed edges continue organically without breaks!
    wx = wave_amp * np.sin(2.0 * np.pi * X * 2.0 + 0.7) + (wave_amp * 0.5) * np.cos(2.0 * np.pi * X * 3.0)
    wy = wave_amp * np.sin(2.0 * np.pi * Y * 2.0 + 1.3) + (wave_amp * 0.5) * np.cos(2.0 * np.pi * Y * 3.0)

    f = np.ones_like(X)
    if not has_up:
        d = (0.5 - Y) + wx
        t = np.clip(d / bevel_width, 0.0, 1.0)
        f *= t * t * (3.0 - 2.0 * t)
    if not has_down:
        d = (Y + 0.5) - wx
        t = np.clip(d / bevel_width, 0.0, 1.0)
        f *= t * t * (3.0 - 2.0 * t)
    if not has_left:
        d = (X + 0.5) + wy
        t = np.clip(d / bevel_width, 0.0, 1.0)
        f *= t * t * (3.0 - 2.0 * t)
    if not has_right:
        d = (0.5 - X) - wy
        t = np.clip(d / bevel_width, 0.0, 1.0)
        f *= t * t * (3.0 - 2.0 * t)
    return f


def periodic_voronoi_plates(X, Y, sites):
    """Periodic 2D Voronoi cell heights & edge cracks across [-0.5, 0.5]^2."""
    d1 = np.full_like(X, 99.0)
    d2 = np.full_like(X, 99.0)
    cid = np.zeros_like(X, dtype=np.int32)
    for idx, (sx, sy) in enumerate(sites):
        for ox in (-1.0, 0.0, 1.0):
            for oy in (-1.0, 0.0, 1.0):
                dist = np.hypot(X - (sx + ox), Y - (sy + oy))
                closer = dist < d1
                d2 = np.where(closer, d1, np.minimum(d2, dist))
                d1 = np.where(closer, dist, d1)
                cid = np.where(closer, idx, cid)
    edge = d2 - d1
    return cid, edge


# ==============================================================================
# Shared Materials (with directional shading + Cycles AO baked into Base Color!)
# ==============================================================================
# Seamless warm loamy earth shared by BOTH "g" (turf subsoil) and "d" (dirt) —
# use_ao=False & gentle directional range eliminates all 4-sided grid seams on hillsides!
mat_earth = baked_shaded_mat("caves_earth", (0.31, 0.19, 0.11), (0.50, 0.33, 0.20), bump_scale=8.0, bump_strength=0.38, use_ao=False, key_min=0.72, key_max=1.10, seed=11)
mat_grass_top = baked_shaded_mat("caves_grass_top", (0.18, 0.44, 0.12), (0.42, 0.76, 0.22), bump_scale=12.0, bump_strength=0.52, use_ao=False, key_min=0.58, key_max=1.22, seed=3)
mat_grass_deep = baked_shaded_mat("caves_grass_deep", (0.10, 0.28, 0.07), (0.24, 0.54, 0.14), bump_scale=14.0, bump_strength=0.48, use_ao=False, key_min=0.56, key_max=1.12, seed=4)
mat_root = baked_shaded_mat("caves_root", (0.36, 0.25, 0.14), (0.64, 0.48, 0.28), bump_scale=16.0, bump_strength=0.36, use_ao=False, key_min=0.65, key_max=1.12, seed=5, period=False)

mat_pebble_a = baked_shaded_mat("caves_pebble_a", (0.38, 0.34, 0.30), (0.62, 0.56, 0.49), bump_scale=14.0, bump_strength=0.32, use_ao=False, key_min=0.55, key_max=1.14, spec_strength=0.10, seed=13, period=False)
mat_pebble_b = baked_shaded_mat("caves_pebble_b", (0.32, 0.28, 0.27), (0.52, 0.47, 0.44), bump_scale=14.0, bump_strength=0.32, use_ao=False, key_min=0.55, key_max=1.12, spec_strength=0.08, seed=14, period=False)

mat_stone_a = baked_shaded_mat("caves_stone_a", (0.24, 0.28, 0.36), (0.50, 0.56, 0.66), bump_scale=6.0, bump_strength=0.62, spec_strength=0.14, spec_color=(0.82, 0.90, 1.0), seed=21)
mat_stone_b = baked_shaded_mat("caves_stone_b", (0.18, 0.22, 0.29), (0.39, 0.45, 0.55), bump_scale=7.0, bump_strength=0.62, spec_strength=0.10, spec_color=(0.80, 0.88, 1.0), seed=22)
mat_stone_crack = baked_shaded_mat("caves_stone_crack", (0.09, 0.11, 0.16), (0.20, 0.24, 0.31), bump_scale=11.0, bump_strength=0.50, seed=23)

mat_ore_rock = baked_shaded_mat("caves_ore_rock", (0.15, 0.18, 0.24), (0.34, 0.39, 0.48), bump_scale=7.0, bump_strength=0.60, spec_strength=0.12, seed=31)
mat_gold_bright = baked_shaded_mat("caves_gold_bright", (0.86, 0.58, 0.10), (1.0, 0.92, 0.38), bump_scale=16.0, bump_strength=0.18, key_min=0.68, key_max=1.45, spec_strength=0.90, spec_color=(1.0, 0.99, 0.84), spec_power=9.0, seed=32, period=False, roughness=0.22, metallic=0.88)
mat_amber_gem = baked_shaded_mat("caves_amber_gem", (0.82, 0.42, 0.08), (1.0, 0.78, 0.24), bump_scale=14.0, bump_strength=0.18, key_min=0.62, key_max=1.40, spec_strength=0.78, spec_color=(1.0, 0.95, 0.74), spec_power=10.0, seed=33, period=False, roughness=0.25)

# Deep, recessed cool neutral blue-slate cavern backwall (soft irregular rock depth, NO horizontal stripes!)
mat_back_a = baked_shaded_mat("caves_back_a", (0.08, 0.095, 0.13), (0.165, 0.185, 0.24), bump_scale=5.5, bump_strength=0.36, use_ao=False, key_min=0.62, key_max=1.02, seed=41)
mat_back_b = baked_shaded_mat("caves_back_b", (0.055, 0.068, 0.095), (0.125, 0.145, 0.195), bump_scale=7.5, bump_strength=0.38, use_ao=False, key_min=0.60, key_max=1.00, seed=42)

# Lava material: volcanic flowing molten magma currents calibrated for glow: 2.0 + bloom!
# Uses linear RGB directly so glow: 2.0 produces rich dark volcanic crust -> fiery crimson ->
# molten orange streams -> narrow incandescent golden-amber filaments (ZERO neon-yellow polka dots!).
def make_lava_mat(name, phase=0.0):
    """Flowing organic volcanic magma streams & dark cooled basalt/crimson crust."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")

    vec, w = gg.field.torus(tree, 1.0, height=0.5)
    # Stretch Y relative to X so magma currents flow in organic horizontal volcanic ripples!
    stretch = tree.nodes.new("ShaderNodeVectorMath")
    stretch.operation = "MULTIPLY"
    stretch.inputs[1].default_value = (1.0, 1.0, 2.2)
    tree.links.new(vec, stretch.inputs[0])

    # Advance phase smoothly along periodic torus between frame 0 and frame 1.
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    shift.inputs[1].default_value = (phase * 0.5, phase * 0.25, 0.0)
    tree.links.new(stretch.outputs["Vector"], shift.inputs[0])
    w_shift = tree.nodes.new("ShaderNodeMath")
    w_shift.operation = "ADD"
    w_shift.inputs[1].default_value = phase * 0.65
    tree.links.new(w, w_shift.inputs[0])

    # Broad domain-warping fluid current
    warp = tree.nodes.new("ShaderNodeTexNoise")
    warp.noise_dimensions = "4D"
    warp.inputs["Scale"].default_value = 2.6
    warp.inputs["Detail"].default_value = 4.0
    warp.inputs["Roughness"].default_value = 0.55
    tree.links.new(shift.outputs["Vector"], warp.inputs["Vector"])
    tree.links.new(w_shift.outputs["Value"], warp.inputs["W"])

    w_scale = tree.nodes.new("ShaderNodeVectorMath")
    w_scale.operation = "SCALE"
    w_scale.inputs["Scale"].default_value = 0.55
    tree.links.new(warp.outputs["Color"], w_scale.inputs[0])
    w_add = tree.nodes.new("ShaderNodeVectorMath")
    w_add.operation = "ADD"
    tree.links.new(shift.outputs["Vector"], w_add.inputs[0])
    tree.links.new(w_scale.outputs["Vector"], w_add.inputs[1])

    # Flowing molten current filaments (smooth ridged fBm — zero circular polka-dot spots!)
    flow = tree.nodes.new("ShaderNodeTexNoise")
    flow.noise_dimensions = "4D"
    flow.inputs["Scale"].default_value = 4.2
    flow.inputs["Detail"].default_value = 5.0
    flow.inputs["Roughness"].default_value = 0.52
    tree.links.new(w_add.outputs["Vector"], flow.inputs["Vector"])
    tree.links.new(w_shift.outputs["Value"], flow.inputs["W"])

    # Ridge transform + contrast power: turns smooth noise contours into dramatic flowing magma
    # streams carving between dark cooled basalt/crimson crust plates!
    m2 = tree.nodes.new("ShaderNodeMath")
    m2.operation = "MULTIPLY_ADD"
    m2.inputs[1].default_value = 2.0
    m2.inputs[2].default_value = -1.0
    tree.links.new(flow.outputs["Fac"], m2.inputs[0])
    ab = tree.nodes.new("ShaderNodeMath")
    ab.operation = "ABSOLUTE"
    tree.links.new(m2.outputs["Value"], ab.inputs[0])
    ridge = tree.nodes.new("ShaderNodeMath")
    ridge.operation = "SUBTRACT"
    ridge.inputs[0].default_value = 1.0
    tree.links.new(ab.outputs["Value"], ridge.inputs[1])

    # Spread Blender Noise's centered 0.35..0.65 values across 0..1, then sharpen into glowing veins!
    spread = tree.nodes.new("ShaderNodeMapRange")
    spread.inputs["From Min"].default_value = 0.52
    spread.inputs["From Max"].default_value = 0.99
    spread.inputs["To Min"].default_value = 0.0
    spread.inputs["To Max"].default_value = 1.0
    tree.links.new(ridge.outputs["Value"], spread.inputs["Value"])

    sharp = tree.nodes.new("ShaderNodeMath")
    sharp.operation = "POWER"
    sharp.inputs[1].default_value = 2.4
    tree.links.new(spread.outputs["Result"], sharp.inputs[0])

    # Volcanic blackbody color ramp (linear RGB calibrated for glow: 2.0!):
    # ~55% dark volcanic basalt/crimson crust, ~25% deep fiery red, ~14% molten orange, ~6% amber core!
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    els = ramp.color_ramp.elements
    els[0].position = 0.14
    els[0].color = (0.045, 0.008, 0.005, 1.0)  # Deep charred volcanic basalt crust
    e0 = els.new(0.36)
    e0.color = (0.14, 0.02, 0.01, 1.0)         # Cooling dark crimson-basalt crust
    e1 = els.new(0.58)
    e1.color = (0.48, 0.05, 0.01, 1.0)         # Glowing deep crimson-red magma pool
    e2 = els.new(0.78)
    e2.color = (0.85, 0.22, 0.02, 1.0)         # Hot molten orange flow stream
    els[4].position = 0.93
    els[4].color = (1.0, 0.52, 0.06, 1.0)      # Narrow incandescent golden-amber filament
    tree.links.new(sharp.outputs["Value"], ramp.inputs["Fac"])

    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.55
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.45
    bump.inputs["Distance"].default_value = 0.025
    tree.links.new(sharp.outputs["Value"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return mat


mat_lava_0 = make_lava_mat("caves_lava_0", phase=0.0)
mat_lava_1 = make_lava_mat("caves_lava_1", phase=1.0)

# Torch materials (note caves.ron applies glow: 2.6 to "*" -> keep wood & iron purposefully dark so only flame blooms!)
mat_torch_iron = baked_shaded_mat("caves_torch_iron", (0.14, 0.14, 0.17), (0.30, 0.30, 0.35), bump_scale=18.0, bump_strength=0.35, key_min=0.45, key_max=1.05, seed=61, period=False)
mat_torch_wood = baked_shaded_mat("caves_torch_wood", (0.18, 0.10, 0.05), (0.34, 0.20, 0.10), bump_scale=16.0, bump_strength=0.45, key_min=0.45, key_max=1.0, seed=62, period=False)
mat_flame_outer = plain_glow_mat("caves_flame_outer", (0.96, 0.36, 0.05))
mat_flame_mid = plain_glow_mat("caves_flame_mid", (1.0, 0.72, 0.14))
mat_flame_core = plain_glow_mat("caves_flame_core", (1.0, 0.97, 0.76))

# Higher-res 24x24 grid for silky sculpted heightfields!
GRID = 24
steps = np.linspace(-0.5, 0.5, GRID + 1)
GX, GY = np.meshgrid(steps, steps)


# ==============================================================================
# Row 0 (cells 0..15): Surface Turf ("g", Joins::Sides — seamless with dirt below!)
# ==============================================================================
TURF_MATS = [mat_earth, mat_grass_top, mat_grass_deep, mat_root, mat_pebble_a]
T_LOAM, T_GRASS, T_GRASS_DEEP, T_ROOT, T_PEB = range(5)

for mask in range(16):
    has_up = bool(mask & UP)
    bm = bmesh.new()
    # Soft organic soil roll ONLY on truly air-exposed sides; connected sides stay 100% flush!
    eb = edge_bevel(GX, GY, mask, bevel_width=0.12, wave_amp=0.018)
    Z = 0.145 + 0.055 * eb

    # Scalloped grass cap along y > 0.16 when top is exposed!
    grass_line = 0.17 + 0.065 * np.sin(2.0 * np.pi * GX * 2.0 + 0.5) + 0.035 * np.cos(2.0 * np.pi * GX * 3.0)
    if not has_up:
        over = np.clip((GY - grass_line) / 0.12, 0.0, 1.0)
        cap_smooth = over * over * (3.0 - 2.0 * over)
        top_roll = np.clip((0.5 - GY) / 0.12, 0.0, 1.0)
        top_roll = 0.52 + 0.48 * (top_roll * top_roll * (3.0 - 2.0 * top_roll))
        Z = np.where(GY > grass_line - 0.02, np.maximum(Z, (0.15 + 0.135 * cap_smooth) * top_roll), Z)

    def turf_slot(cx, cy, cz, i, j, has_up=has_up):
        if not has_up:
            gl = 0.17 + 0.065 * math.sin(2.0 * math.pi * cx * 2.0 + 0.5) + 0.035 * math.cos(2.0 * math.pi * cx * 3.0)
            if cy > gl + 0.07:
                return T_GRASS
            if cy > gl - 0.01:
                return T_GRASS_DEEP
        return T_LOAM

    add_heightfield(bm, steps, steps, Z, turf_slot, smooth=True, z_floor=0.0)

    if not has_up:
        for gx, rx, ry, gh in [
            (-0.34, 0.14, 0.085, 0.082),
            (-0.10, 0.15, 0.095, 0.090),
            (0.16, 0.15, 0.090, 0.086),
            (0.37, 0.12, 0.080, 0.078),
        ]:
            add_dome(bm, gx, 0.39, 0.21, rx, ry, gh, slot=T_GRASS, segs=8, smooth=True)
        for rx0, rx1, ry0, ry1 in [
            (-0.28, -0.25, 0.22, -0.02),
            (-0.25, -0.31, 0.08, -0.08),
            (0.04, 0.07, 0.24, -0.05),
            (0.30, 0.27, 0.20, 0.00),
        ]:
            add_cylinder_3d(bm, (rx0, ry0, 0.20), (rx1, ry1, 0.18), 0.022, 0.010, slot=T_ROOT, segs=6)

    ob = finalize_mesh(f"turf_{mask:02}", bm, TURF_MATS, size=128, merge=True, samples=10, strip_skirts=True, bake_ao=False)
    models.append(gg.export_glb(ob, os.path.join(out, f"turf_{mask:02}.glb")))


# ==============================================================================
# Row 1 (cells 16..31): Subsoil Dirt ("d", Joins::Sides — ZERO 4-sided grid seams!)
# ==============================================================================
DIRT_MATS = [mat_earth, mat_pebble_a, mat_pebble_b]
D_EARTH, D_PEB_A, D_PEB_B = range(3)

DIRT_PEBBLES = [
    (-0.20, 0.18, 0.084, 0.062, 0.055, D_PEB_A),
    (0.20, -0.16, 0.078, 0.056, 0.050, D_PEB_B),
    (-0.04, -0.04, 0.088, 0.062, 0.056, D_PEB_A),
]

for mask in range(16):
    bm = bmesh.new()
    # Completely flush on connected sides; soft rounded soil shoulder ONLY on air-exposed edges!
    eb = edge_bevel(GX, GY, mask, bevel_width=0.12, wave_amp=0.018)
    Z = 0.145 + 0.055 * eb

    add_heightfield(bm, steps, steps, Z, lambda cx, cy, cz, i, j: D_EARTH, smooth=True, z_floor=0.0)

    has_up, has_right, has_down, has_left = bool(mask & UP), bool(mask & RIGHT), bool(mask & DOWN), bool(mask & LEFT)
    for idx, (px, py, rx, ry, ph, pslot) in enumerate(DIRT_PEBBLES):
        if (not has_left and px < -0.18) or (not has_right and px > 0.18):
            continue
        if (not has_down and py < -0.18) or (not has_up and py > 0.18):
            continue
        if (mask + idx) % 3 != 0:
            continue
        add_dome(bm, px, py, 0.185, rx, ry, ph, slot=pslot, segs=8, smooth=True)

    ob = finalize_mesh(f"dirt_{mask:02}", bm, DIRT_MATS, size=128, merge=True, samples=10, strip_skirts=True, bake_ao=False)
    models.append(gg.export_glb(ob, os.path.join(out, f"dirt_{mask:02}.glb")))


# ==============================================================================
# Row 2 (cells 32..47): Granite Stone ("#", Joins::Sides — layered dark-slate strata!)
# ==============================================================================
STONE_MATS = [mat_stone_a, mat_stone_b, mat_stone_crack]
S_A, S_B, S_CRACK = range(3)

# Layered geological dark-slate rock strata & diagonal crevices (100% periodic across joined seams,
# zero monotonous fine-pebble cobble look!).
STRATA_Y = GY + 0.11 * np.sin(2.0 * np.pi * GX + 0.4) + 0.045 * np.cos(4.0 * np.pi * GX - 0.8)
# Broad horizontal/gently-tilted slate bedding planes (2 bold slabs per tile)
BED_WAVE = np.sin(2.0 * np.pi * STRATA_Y * 2.0)
BED_SEAM = np.abs(np.sin(np.pi * (STRATA_Y * 2.0 + 0.22)))
# Diagonal geological joint fractures intersecting the slate beds
DIAG_A = np.abs(np.sin(np.pi * (GX * 1.0 + GY * 1.0 + 0.35 + 0.08 * np.sin(2.0 * np.pi * GY))))
DIAG_B = np.abs(np.sin(np.pi * (GX * 1.0 - GY * 2.0 - 0.18 + 0.07 * np.cos(2.0 * np.pi * GX))))
# Only cut secondary diagonal fracture inside one strata band so fractures stagger naturally!
STAGGER_DIAG = np.where(BED_WAVE > 0.0, DIAG_A, DIAG_B)
CREVICE_DIST = np.minimum(BED_SEAM, STAGGER_DIAG * 1.35)

for mask in range(16):
    bm = bmesh.new()
    # Sculpted rocky cliff bevel ONLY on exposed cavern faces ((mask & bit) == 0)!
    eb = edge_bevel(GX, GY, mask, bevel_width=0.26, wave_amp=0.045)
    c_t = np.clip(CREVICE_DIST / 0.11, 0.0, 1.0)
    c_bevel = c_t * c_t * (3.0 - 2.0 * c_t)
    # Bold layered slab height relief: alternating slightly proud/recessed tilted slate shelves
    slab_z = 0.215 + 0.032 * BED_WAVE + 0.022 * np.sin(2.0 * np.pi * (GX + 0.5 * GY))
    Z = 0.020 + (0.085 + (slab_z - 0.085) * (0.28 + 0.72 * c_bevel)) * (0.18 + 0.82 * eb)

    def stone_slot(cx, cy, cz, i, j):
        cd = 0.25 * (CREVICE_DIST[j, i] + CREVICE_DIST[j, i + 1] + CREVICE_DIST[j + 1, i + 1] + CREVICE_DIST[j + 1, i])
        if cd < 0.068 or cz < 0.105:
            return S_CRACK
        bw = 0.25 * (BED_WAVE[j, i] + BED_WAVE[j, i + 1] + BED_WAVE[j + 1, i + 1] + BED_WAVE[j + 1, i])
        return S_A if bw > 0.0 else S_B

    add_heightfield(bm, steps, steps, Z, stone_slot, smooth=True, z_floor=0.0)
    ob = finalize_mesh(f"stone_{mask:02}", bm, STONE_MATS, size=128, merge=False, samples=10, strip_skirts=True)
    models.append(gg.export_glb(ob, os.path.join(out, f"stone_{mask:02}.glb")))


# ==============================================================================
# Row 3a (cells 48..51): Ore Rock ("o", 4 variants — bright sparkling gold/amber!)
# ==============================================================================
ORE_MATS = [mat_ore_rock, mat_stone_crack, mat_gold_bright, mat_amber_gem]
O_ROCK, O_CRACK, O_GOLD, O_AMBER = range(4)

ORE_CLUSTERS = [
    [((-0.24, -0.10, 0.14), (-0.36, 0.14, 0.36), 0.088, O_GOLD),
     ((-0.02, -0.14, 0.14), (0.04, 0.14, 0.38), 0.098, O_GOLD),
     ((0.20, 0.10, 0.14), (0.36, 0.34, 0.35), 0.088, O_AMBER),
     ((0.18, -0.22, 0.14), (0.34, -0.35, 0.33), 0.084, O_GOLD),
     ((-0.22, -0.26, 0.14), (-0.34, -0.34, 0.30), 0.068, O_AMBER)],
    [((-0.24, 0.16, 0.14), (-0.36, 0.36, 0.35), 0.088, O_AMBER),
     ((0.04, -0.02, 0.14), (0.20, 0.24, 0.38), 0.100, O_GOLD),
     ((-0.08, -0.14, 0.14), (-0.22, -0.35, 0.36), 0.092, O_GOLD),
     ((0.24, -0.18, 0.14), (0.38, -0.04, 0.33), 0.080, O_GOLD),
     ((-0.28, -0.02, 0.14), (-0.38, 0.06, 0.30), 0.066, O_GOLD)],
    [((-0.26, -0.20, 0.14), (-0.12, 0.06, 0.37), 0.096, O_GOLD),
     ((-0.08, 0.18, 0.14), (-0.26, 0.37, 0.34), 0.084, O_AMBER),
     ((0.16, 0.04, 0.14), (0.37, 0.22, 0.38), 0.098, O_GOLD),
     ((0.14, -0.18, 0.14), (0.28, -0.37, 0.35), 0.088, O_GOLD),
     ((-0.30, 0.04, 0.14), (-0.38, 0.16, 0.30), 0.066, O_AMBER)],
    [((-0.14, 0.12, 0.14), (-0.35, 0.28, 0.37), 0.094, O_GOLD),
     ((0.04, -0.02, 0.14), (0.18, -0.28, 0.38), 0.098, O_AMBER),
     ((0.16, 0.14, 0.14), (0.34, 0.37, 0.35), 0.088, O_GOLD),
     ((-0.22, -0.18, 0.14), (-0.35, -0.36, 0.33), 0.082, O_GOLD),
     ((0.26, -0.04, 0.14), (0.38, 0.06, 0.30), 0.068, O_GOLD)],
]

for vi, cluster in enumerate(ORE_CLUSTERS):
    bm = bmesh.new()
    ph = vi * 0.27
    sy = GY + 0.11 * np.sin(2.0 * np.pi * (GX + ph))
    bs = np.abs(np.sin(np.pi * (sy * 2.0 + 0.22)))
    dg = np.abs(np.sin(np.pi * (GX + GY + ph)))
    cd = np.minimum(bs, dg * 1.4)
    ct = np.clip(cd / 0.11, 0.0, 1.0)
    cb = ct * ct * (3.0 - 2.0 * ct)
    Z = 0.09 + 0.135 * cb + 0.018 * np.sin(2.0 * np.pi * sy * 2.0)
    add_heightfield(
        bm, steps, steps, Z,
        lambda cx, cy, cz, i, j, e=cd: O_CRACK if e[j, i] < 0.068 else O_ROCK,
        smooth=True, z_floor=0.0,
    )
    for p0, p1, rad, cslot in cluster:
        add_crystal(bm, (p0[0], p0[1], 0.08), p1, rad, slot=cslot, segs=5)
    ob = finalize_mesh(f"ore_{vi}", bm, ORE_MATS, size=128, merge=True, samples=10, strip_skirts=True)
    models.append(gg.export_glb(ob, os.path.join(out, f"ore_{vi}.glb")))


# ==============================================================================
# Row 3b (cells 52..55): Cavern Backwall (".", 4 variants — soft irregular cool slate!)
# ==============================================================================
BACK_MATS = [mat_back_a, mat_back_b]

for vi in range(4):
    bm = bmesh.new()
    # Distinct irregular angled rock undulations & subtle cracks per variant (ZERO horizontal wallpaper stripes!)
    p1 = vi * 1.57 + 0.3
    p2 = vi * 2.13 + 0.9
    swell = (
        0.018 * np.sin(2.0 * np.pi * (GX + GY) + p1)
        + 0.015 * np.cos(2.0 * np.pi * (GX - GY * 1.0) + p2)
        + 0.010 * np.sin(2.0 * np.pi * (GX * 2.0 - GY) + p1 * 0.7)
    )
    diag = np.abs(np.sin(np.pi * (GX + GY * (1 if vi % 2 == 0 else -1) + vi * 0.27)))
    crack_dip = np.where(diag < 0.10, -0.018 * (1.0 - diag / 0.10), 0.0)
    Z = 0.085 + swell + crack_dip
    add_heightfield(
        bm, steps, steps, Z,
        lambda cx, cy, cz, i, j, d=diag: 1 if (d[j, i] < 0.09 or cz < 0.072) else 0,
        smooth=True, z_floor=0.0,
    )
    ob = finalize_mesh(f"back_{vi}", bm, BACK_MATS, size=128, merge=False, samples=10, strip_skirts=True, bake_ao=False)
    models.append(gg.export_glb(ob, os.path.join(out, f"back_{vi}.glb")))


# ==============================================================================
# Row 3c (cells 56..57): Lava ("~", 2 animated frames — flowing volcanic magma!)
# ==============================================================================
for fi, lmat in enumerate((mat_lava_0, mat_lava_1)):
    bm = bmesh.new()
    ph = fi * math.pi
    ripple = (
        0.022 * np.sin(2.0 * np.pi * GX + ph + 0.5 * np.sin(2.0 * np.pi * GY))
        + 0.015 * np.cos(2.0 * np.pi * GY * 2.0 - ph * 0.5)
    )
    Z = 0.12 + ripple
    add_heightfield(bm, steps, steps, Z, lambda cx, cy, cz, i, j: 0, smooth=True, z_floor=0.0)
    ob = finalize_mesh(f"lava_{fi}", bm, [lmat], size=128, merge=False, samples=10, strip_skirts=True, bake_ao=False)
    models.append(gg.export_glb(ob, os.path.join(out, f"lava_{fi}.glb")))


# ==============================================================================
# Row 3d (cells 58..59): Wall Torch ("*", 2 animated frames, TRANSPARENT bg!)
# ==============================================================================
TORCH_MATS = [mat_torch_iron, mat_torch_wood, mat_flame_outer, mat_flame_mid, mat_flame_core]
TR_IRON, TR_WOOD, TR_FLAME_O, TR_FLAME_M, TR_FLAME_C = range(5)

for fi in range(2):
    bm = bmesh.new()
    # Forged wrought-iron wall sconce mount backplate & curved side-scroll arms
    add_cylinder_3d(bm, (0.0, -0.26, 0.06), (0.0, 0.08, 0.06), 0.058, 0.058, slot=TR_IRON, segs=8)
    for sx in (-1.0, 1.0):
        add_cylinder_3d(bm, (sx * 0.05, -0.14, 0.08), (sx * 0.16, -0.06, 0.10), 0.024, 0.020, slot=TR_IRON, segs=6)
        add_ellipsoid(bm, (sx * 0.16, -0.05, 0.10), (0.032, 0.032, 0.025), slot=TR_IRON, segs=6, rings=4)
    add_ellipsoid(bm, (0.0, -0.14, 0.12), (0.125, 0.048, 0.055), slot=TR_IRON, segs=10, rings=6)
    # Carved tapered wooden torch shaft leaning slightly forward
    add_cylinder_3d(bm, (0.0, -0.40, 0.11), (0.0, 0.08, 0.16), 0.048, 0.076, slot=TR_WOOD, segs=10)
    # Flared iron fire-cup collar
    add_cylinder_3d(bm, (0.0, 0.02, 0.155), (0.0, 0.12, 0.17), 0.088, 0.132, slot=TR_IRON, segs=10)

    # Multi-layered sculpted 3D flame swaying lively between frame 0 and frame 1!
    sway = 0.065 if fi == 0 else -0.068
    tall = 0.45 if fi == 0 else 0.48
    # Outer fiery orange flame body + curved tip
    add_ellipsoid(bm, (sway * 0.28, 0.22, 0.175), (0.140, 0.150, 0.105), slot=TR_FLAME_O, rot_z=-sway * 2.5, segs=10, rings=8)
    add_cylinder_3d(bm, (sway * 0.2, 0.23, 0.175), (sway * 1.6, tall, 0.18), 0.118, 0.012, slot=TR_FLAME_O, segs=10)
    # Mid golden flame tongue
    add_ellipsoid(bm, (sway * 0.20, 0.21, 0.22), (0.092, 0.108, 0.075), slot=TR_FLAME_M, rot_z=-sway * 2.0, segs=10, rings=6)
    add_cylinder_3d(bm, (sway * 0.15, 0.22, 0.225), (sway * 1.1, tall - 0.06, 0.225), 0.074, 0.010, slot=TR_FLAME_M, segs=8)
    # Incandescent white-gold heart core
    add_ellipsoid(bm, (sway * 0.08, 0.19, 0.265), (0.054, 0.070, 0.048), slot=TR_FLAME_C, segs=8, rings=6)
    # Tiny rising sparks dancing off the flame
    sparks = [(-0.16, 0.35, 0.028), (0.15, 0.42, 0.024)] if fi == 0 else [(0.17, 0.31, 0.028), (-0.14, 0.45, 0.024)]
    for sx, sy, sr in sparks:
        add_ellipsoid(bm, (sx, sy, 0.22), (sr, sr, sr), slot=TR_FLAME_C, segs=6, rings=4)

    ob = finalize_mesh(f"torch_{fi}", bm, TORCH_MATS, size=128, merge=True, samples=10)
    models.append(gg.export_glb(ob, os.path.join(out, f"torch_{fi}.glb")))

# Padding cell for slots 60..63
clear = gg.blank("clear")
models.append(gg.export_glb(clear, os.path.join(out, "clear.glb")))

result = [os.path.relpath(path, args["assets"]) for path in models]
