# SPDX-License-Identifier: GPL-3.0-or-later
"""The climb scene's tower masonry & interior backwall tiles, 64 px a tile under ortho.

Cells 0-15: 16-piece Joins::Sides solid dressed sandstone/slate tower masonry.
Mask bits match gg-engine's Joins::Sides:
  bit 0 (1) = UP (+Y), bit 1 (2) = RIGHT (+X), bit 2 (4) = DOWN (-Y), bit 3 (8) = LEFT (-X).
Cells 16-19: 4 non-solid dark recessed interior tower backwall variants:
  16 = dressed dark ashlar, 17 = arched twilight slit window,
  18 = heavy oak timber brace, 19 = wrought-iron wall torch sconce bracket.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix

out = os.path.join(args["assets"], "art", ".climb_tiles")
gg.empty()
models = []

UP, RIGHT, DOWN, LEFT = 1, 2, 4, 8


def srgb(r, g, b):
    """Converts sRGB 0..1 triples to Blender linear RGB."""
    def lin(c):
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    return (lin(r), lin(g), lin(b))


def make_stone_mat(name, base_srgb, seed=0, roughness=0.82, bump_strength=0.55, scale=1.6):
    """Dressed tower sandstone/slate with periodic grain, micro-pits and tactile bump."""
    mat = gg.materials.stone(name, color=srgb(*base_srgb), seed=seed, period=1.0, scale=scale)
    surface = next(n for n in mat.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    surface.inputs["Roughness"].default_value = roughness
    for n in mat.node_tree.nodes:
        if n.bl_idname == "ShaderNodeBump":
            n.inputs["Strength"].default_value = bump_strength
            n.inputs["Distance"].default_value = 0.025
    return mat


def make_moss_mat(name, seed=0):
    """Weathered alpine olive-emerald moss for exposed top coping edges."""
    mat = gg.materials.leaves(name, color=srgb(0.21, 0.36, 0.14), seed=seed)
    surface = next(n for n in mat.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    surface.inputs["Roughness"].default_value = 0.94
    return mat


def make_iron_mat(name, base_srgb=(0.24, 0.25, 0.29), roughness=0.38, metallic=0.92, seed=0):
    """Hammered wrought iron for tie-plates, rivets, window bars and sconce brackets."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 28.0
    noise.inputs["Detail"].default_value = 4.0
    noise.inputs["Roughness"].default_value = 0.6
    tree.links.new(coords.outputs["Object"], noise.inputs["Vector"])
    dark = tuple(c * 0.65 for c in srgb(*base_srgb))
    light = tuple(min(1.0, c * 1.45) for c in srgb(*base_srgb))
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.3
    ramp.color_ramp.elements[0].color = (*dark, 1.0)
    ramp.color_ramp.elements[1].position = 0.72
    ramp.color_ramp.elements[1].color = (*light, 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.32
    bump.inputs["Distance"].default_value = 0.012
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return mat


def make_plain_mat(name, base_srgb, roughness=0.75, metallic=0.0):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    surface = next(n for n in mat.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    surface.inputs["Base Color"].default_value = (*srgb(*base_srgb), 1.0)
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    return mat


def make_sky_window_mat(name):
    """Twilight alpine sky gradient seen through the recessed arched arrow-slit window."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    sep = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], sep.inputs["Vector"])
    mr = tree.nodes.new("ShaderNodeMapRange")
    mr.inputs["From Min"].default_value = -0.35
    mr.inputs["From Max"].default_value = 0.35
    tree.links.new(sep.outputs["Y"], mr.inputs["Value"])
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.0
    ramp.color_ramp.elements[0].color = (*srgb(0.45, 0.56, 0.78), 1.0)
    el1 = ramp.color_ramp.elements.new(0.55)
    el1.color = (*srgb(0.18, 0.30, 0.56), 1.0)
    ramp.color_ramp.elements[2].position = 1.0
    ramp.color_ramp.elements[2].color = (*srgb(0.08, 0.14, 0.30), 1.0)
    tree.links.new(mr.outputs["Result"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.3
    return mat


def make_ember_mat(name):
    """Warm glowing charcoal & orange embers nestled in the wall torch sconce cup."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 24.0
    noise.inputs["Detail"].default_value = 3.0
    tree.links.new(coords.outputs["Object"], noise.inputs["Vector"])
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*srgb(0.85, 0.28, 0.05), 1.0)
    ramp.color_ramp.elements[1].position = 0.72
    ramp.color_ramp.elements[1].color = (*srgb(1.0, 0.76, 0.22), 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.6
    return mat


def clamp_xy(v):
    return max(-0.5, min(0.5, v))


def add_bevel_box(
    bm, x0, y0, x1, y1, z0, z1, slot=0,
    bx0=0.032, bx1=0.032, by0=0.032, by1=0.032, bz=0.048,
):
    """Adds a closed chamfered/beveled stone prism within [-0.5, 0.5] in XY."""
    x0, x1 = clamp_xy(x0), clamp_xy(x1)
    y0, y1 = clamp_xy(y0), clamp_xy(y1)
    if x1 - x0 < 0.004 or y1 - y0 < 0.004 or z1 - z0 < 0.004:
        return
    # Clamp bevels so top face stays non-degenerate.
    w, h = x1 - x0, y1 - y0
    if bx0 + bx1 > w * 0.7:
        s = (w * 0.7) / max(bx0 + bx1, 1e-5)
        bx0 *= s
        bx1 *= s
    if by0 + by1 > h * 0.7:
        s = (h * 0.7) / max(by0 + by1, 1e-5)
        by0 *= s
        by1 *= s
    zm = max(z0 + 0.005, z1 - min(bz, (z1 - z0) * 0.65))

    b0 = bm.verts.new((x0, y0, z0))
    b1 = bm.verts.new((x1, y0, z0))
    b2 = bm.verts.new((x1, y1, z0))
    b3 = bm.verts.new((x0, y1, z0))

    m0 = bm.verts.new((x0, y0, zm))
    m1 = bm.verts.new((x1, y0, zm))
    m2 = bm.verts.new((x1, y1, zm))
    m3 = bm.verts.new((x0, y1, zm))

    t0 = bm.verts.new((x0 + bx0, y0 + by0, z1))
    t1 = bm.verts.new((x1 - bx1, y0 + by0, z1))
    t2 = bm.verts.new((x1 - bx1, y1 - by1, z1))
    t3 = bm.verts.new((x0 + bx0, y1 - by1, z1))

    faces = [
        bm.faces.new((b3, b2, b1, b0)),
        bm.faces.new((b0, b1, m1, m0)),
        bm.faces.new((b1, b2, m2, m1)),
        bm.faces.new((b2, b3, m3, m2)),
        bm.faces.new((b3, b0, m0, m3)),
        bm.faces.new((m0, m1, t1, t0)),
        bm.faces.new((m1, m2, t2, t1)),
        bm.faces.new((m2, m3, t3, t2)),
        bm.faces.new((m3, m0, t0, t3)),
        bm.faces.new((t0, t1, t2, t3)),
    ]
    for f in faces:
        f.material_index = slot


def add_box(bm, x0, y0, x1, y1, z0, z1, slot=0):
    x0, x1 = clamp_xy(x0), clamp_xy(x1)
    y0, y1 = clamp_xy(y0), clamp_xy(y1)
    if x1 - x0 < 0.002 or y1 - y0 < 0.002 or z1 - z0 < 0.002:
        return
    cx, cy, cz = (x0 + x1) * 0.5, (y0 + y1) * 0.5, (z0 + z1) * 0.5
    sx, sy, sz = x1 - x0, y1 - y0, z1 - z0
    made = bmesh.ops.create_cube(
        bm, size=1.0, matrix=Matrix.Translation((cx, cy, cz)) @ Matrix.Diagonal((sx, sy, sz, 1.0))
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_pillow(bm, cx, cy, z0, rx, ry, h, slot=0, segs=8):
    """Rounded faceted moss pillow/cushion clamped strictly inside [-0.5, 0.5]."""
    ring0 = []
    ring1 = []
    for k in range(segs):
        a = 2.0 * math.pi * k / segs
        px = clamp_xy(cx + math.cos(a) * rx)
        py = clamp_xy(cy + math.sin(a) * ry)
        ring0.append(bm.verts.new((px, py, z0)))
        qx = clamp_xy(cx + math.cos(a) * rx * 0.62)
        qy = clamp_xy(cy + math.sin(a) * ry * 0.62)
        ring1.append(bm.verts.new((qx, qy, z0 + h * 0.72)))
    top_v = bm.verts.new((clamp_xy(cx), clamp_xy(cy), z0 + h))
    bot_f = bm.faces.new(list(reversed(ring0)))
    bot_f.material_index = slot
    for k in range(segs):
        j = (k + 1) % segs
        f1 = bm.faces.new((ring0[k], ring0[j], ring1[j], ring1[k]))
        f1.material_index = slot
        f2 = bm.faces.new((ring1[k], ring1[j], top_v))
        f2.material_index = slot


def add_rivet(bm, cx, cy, z0, r=0.022, h=0.032, slot=0):
    add_pillow(bm, cx, cy, z0, r, r, h, slot=slot, segs=6)


def finalize_tile(name, bm, materials, size=128, samples=16):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
    for v in bm.verts:
        v.co = (
            round(clamp_xy(v.co.x), 4),
            round(clamp_xy(v.co.y), 4),
            round(v.co.z, 4),
        )
    bm.to_mesh(mesh)
    bm.free()
    gg.kit._merge(ob)
    with gg.edit(ob) as bm2:
        bmesh.ops.dissolve_degenerate(bm2, dist=1e-4, edges=bm2.edges[:])
        bmesh.ops.triangulate(bm2, faces=bm2.faces[:])
        for v in bm2.verts:
            v.co.x = clamp_xy(v.co.x)
            v.co.y = clamp_xy(v.co.y)
    gg.finish(ob, name, size=size, ao=True, samples=samples)
    return ob


# Shared procedural materials for solid masonry tiles (0..15).
mat_mortar = make_stone_mat("climb_mortar", (0.20, 0.19, 0.18), seed=1, roughness=0.95, bump_strength=0.45)
mat_stone_a = make_stone_mat("climb_stone_a", (0.56, 0.52, 0.47), seed=2, roughness=0.80, bump_strength=0.58)
mat_stone_b = make_stone_mat("climb_stone_b", (0.48, 0.47, 0.49), seed=3, roughness=0.82, bump_strength=0.58)
mat_stone_c = make_stone_mat("climb_stone_c", (0.61, 0.55, 0.46), seed=4, roughness=0.78, bump_strength=0.55)
mat_coping = make_stone_mat("climb_coping", (0.66, 0.62, 0.55), seed=5, roughness=0.75, bump_strength=0.62)
mat_quoin = make_stone_mat("climb_quoin", (0.62, 0.58, 0.53), seed=6, roughness=0.76, bump_strength=0.60)
mat_moss = make_moss_mat("climb_moss", seed=7)
mat_iron = make_iron_mat("climb_iron", (0.22, 0.24, 0.28), roughness=0.38, metallic=0.92, seed=8)

SOLID_MATS = [mat_mortar, mat_stone_a, mat_stone_b, mat_stone_c, mat_coping, mat_quoin, mat_moss, mat_iron]
MORTAR, STONE_A, STONE_B, STONE_C, COPING, QUOIN, MOSS, IRON = range(8)


def build_solid_tile(mask):
    """Builds one of the 16 Joins::Sides dressed sandstone/slate tower masonry tiles."""
    has_up = bool(mask & UP)
    has_right = bool(mask & RIGHT)
    has_down = bool(mask & DOWN)
    has_left = bool(mask & LEFT)

    bm = bmesh.new()
    # Keep outer masonry flush with [-0.5, 0.5] so tiles match BoxCollider2D with zero hairline gaps.
    xmin, xmax, ymin, ymax = -0.5, 0.5, -0.5, 0.5

    # Recessed dark mortar core slab.
    add_box(bm, xmin, ymin, xmax, ymax, 0.0, 0.095, MORTAR)

    gap = 0.026
    # Course heights: if top is exposed, reserve top band for heavy beveled coping slab.
    # If bottom is exposed, reserve bottom band for beveled soffit lintel.
    y_top_course_max = 0.31 if not has_up else ymax
    y_bot_course_min = -0.34 if not has_down else ymin
    y_mid = (y_top_course_max + y_bot_course_min) * 0.5
    if not has_up and not has_down:
        # Thin 1-tile floor/bridge slab: single rich middle stone band between coping and soffit.
        courses = [(y_bot_course_min + gap * 0.5, y_top_course_max - gap * 0.5, True)]
    else:
        courses = [
            (y_bot_course_min + (0.0 if has_down else gap * 0.5), y_mid - gap * 0.5, False),
            (y_mid + gap * 0.5, y_top_course_max - (0.0 if has_up else gap * 0.5), True),
        ]

    # Reserve side columns for dressed quoin cornerstones when vertical sides are exposed.
    quoin_w = 0.165
    inner_x0 = xmin + (0.0 if has_left else quoin_w + gap * 0.5)
    inner_x1 = xmax - (0.0 if has_right else quoin_w + gap * 0.5)

    for ci, (cy0, cy1, shifted) in enumerate(courses):
        if cy1 - cy0 < 0.06:
            continue
        # Running-bond vertical mortar splits so masonry flows naturally across tile seams.
        splits = [-0.14, 0.34] if shifted else [-0.36, 0.14]
        pts = [inner_x0] + [s for s in splits if inner_x0 + 0.10 < s < inner_x1 - 0.10] + [inner_x1]
        for bi in range(len(pts) - 1):
            bx0_raw = pts[bi] + (0.0 if bi == 0 and has_left else gap * 0.5 if bi > 0 else 0.0)
            bx1_raw = pts[bi + 1] - (0.0 if bi == len(pts) - 2 and has_right else gap * 0.5 if bi < len(pts) - 2 else 0.0)
            if bx1_raw - bx0_raw < 0.05:
                continue
            slot = (STONE_A, STONE_B, STONE_C)[(mask + ci * 2 + bi) % 3]
            z_top = 0.225 + 0.015 * (((mask * 3 + ci + bi * 5) % 3) - 1)
            add_bevel_box(
                bm, bx0_raw, cy0, bx1_raw, cy1, 0.055, z_top, slot=slot,
                bx0=0.0 if (bi == 0 and has_left) else 0.032,
                bx1=0.0 if (bi == len(pts) - 2 and has_right) else 0.032,
                by0=0.0 if (ci == 0 and has_down) else 0.032,
                by1=0.0 if (ci == len(courses) - 1 and has_up) else 0.032,
                bz=0.052,
            )

    # Exposed LEFT vertical quoin stones (sharp wall-jump surface border).
    if not has_left:
        q_y0 = y_bot_course_min
        q_y1 = y_top_course_max
        q_mid = (q_y0 + q_y1) * 0.5
        if q_y1 - q_y0 > 0.36:
            add_bevel_box(
                bm, xmin, q_y0 + (0.0 if has_down else gap * 0.5), xmin + quoin_w, q_mid - gap * 0.5,
                0.055, 0.265, slot=QUOIN, bx0=0.044, bx1=0.030, by0=0.0 if has_down else 0.030, by1=0.030, bz=0.065,
            )
            add_bevel_box(
                bm, xmin, q_mid + gap * 0.5, xmin + quoin_w + 0.035, q_y1 - (0.0 if has_up else gap * 0.5),
                0.055, 0.275, slot=QUOIN, bx0=0.044, bx1=0.030, by0=0.030, by1=0.0 if has_up else 0.030, bz=0.065,
            )
        else:
            add_bevel_box(
                bm, xmin, q_y0 + gap * 0.5, xmin + quoin_w, q_y1 - gap * 0.5,
                0.055, 0.27, slot=QUOIN, bx0=0.044, bx1=0.030, by0=0.030, by1=0.030, bz=0.065,
            )

    # Exposed RIGHT vertical quoin stones.
    if not has_right:
        q_y0 = y_bot_course_min
        q_y1 = y_top_course_max
        q_mid = (q_y0 + q_y1) * 0.5
        if q_y1 - q_y0 > 0.36:
            add_bevel_box(
                bm, xmax - quoin_w - 0.035, q_y0 + (0.0 if has_down else gap * 0.5), xmax, q_mid - gap * 0.5,
                0.055, 0.275, slot=QUOIN, bx0=0.030, bx1=0.044, by0=0.0 if has_down else 0.030, by1=0.030, bz=0.065,
            )
            add_bevel_box(
                bm, xmax - quoin_w, q_mid + gap * 0.5, xmax, q_y1 - (0.0 if has_up else gap * 0.5),
                0.055, 0.265, slot=QUOIN, bx0=0.030, bx1=0.044, by0=0.030, by1=0.0 if has_up else 0.030, bz=0.065,
            )
        else:
            add_bevel_box(
                bm, xmax - quoin_w, q_y0 + gap * 0.5, xmax, q_y1 - gap * 0.5,
                0.055, 0.27, slot=QUOIN, bx0=0.030, bx1=0.044, by0=0.030, by1=0.030, bz=0.065,
            )

    # Exposed BOTTOM soffit/lintel band.
    if not has_down:
        sx_mid = 0.04 if (mask & 1) else -0.06
        if not has_left and not has_right:
            add_bevel_box(
                bm, xmin, ymin, xmax, -0.34, 0.055, 0.25, slot=STONE_B,
                bx0=0.045, bx1=0.045, by0=0.048, by1=0.030, bz=0.065,
            )
        else:
            add_bevel_box(
                bm, xmin, ymin, sx_mid - gap * 0.5, -0.34, 0.055, 0.25, slot=STONE_B,
                bx0=0.0 if has_left else 0.045, bx1=0.030, by0=0.048, by1=0.030, bz=0.065,
            )
            add_bevel_box(
                bm, sx_mid + gap * 0.5, ymin, xmax, -0.34, 0.055, 0.245, slot=STONE_A,
                bx0=0.030, bx1=0.0 if has_right else 0.045, by0=0.048, by1=0.030, bz=0.065,
            )

    # Exposed TOP coping slab + alpine moss tufts (immediately readable walkable top!).
    if not has_up:
        cx_split = 0.08 if (mask & 2) else -0.08
        if not has_left and not has_right:
            add_bevel_box(
                bm, xmin, 0.31, xmax, ymax, 0.06, 0.295, slot=COPING,
                bx0=0.046, bx1=0.046, by0=0.038, by1=0.050, bz=0.072,
            )
        else:
            add_bevel_box(
                bm, xmin, 0.31, cx_split - gap * 0.45, ymax, 0.06, 0.295, slot=COPING,
                bx0=0.0 if has_left else 0.046, bx1=0.030, by0=0.038, by1=0.050, bz=0.072,
            )
            add_bevel_box(
                bm, cx_split + gap * 0.45, 0.31, xmax, ymax, 0.06, 0.29, slot=COPING,
                bx0=0.030, bx1=0.0 if has_right else 0.046, by0=0.038, by1=0.050, bz=0.072,
            )
        # Organic weathered moss clusters hugging the top coping lip & mortar crevices.
        moss_spots = [
            (-0.34, 0.46, 0.13, 0.048, 0.045),
            (-0.22, 0.43, 0.11, 0.052, 0.048),
            (-0.12, 0.46, 0.09, 0.044, 0.040),
            (0.16, 0.46, 0.12, 0.046, 0.044),
            (0.29, 0.44, 0.13, 0.055, 0.050),
            (0.39, 0.46, 0.09, 0.042, 0.038),
        ]
        if (mask & 2) == 0:
            moss_spots.append((0.02, 0.45, 0.11, 0.048, 0.044))
        for mx, my, rx, ry, mh in moss_spots:
            if xmin + 0.04 < mx < xmax - 0.04:
                add_pillow(bm, mx, my, 0.268, rx, ry, mh, slot=MOSS, segs=8)

    # Keep vertical walls & floors clean dressed sandstone/slate masonry (zero mid-block dark dashes).

    return finalize_tile(f"stone_{mask:02}", bm, SOLID_MATS, size=128, samples=16)


for mask in range(16):
    ob = build_solid_tile(mask)
    models.append(gg.export_glb(ob, os.path.join(out, f"stone_{mask:02}.glb")))


# Backwall materials (cells 16..19): deep dark slate so solid foreground walls pop crisply.
mat_back_mortar = make_stone_mat("back_mortar", (0.11, 0.12, 0.15), seed=21, roughness=0.96, bump_strength=0.35)
mat_back_a = make_stone_mat("back_stone_a", (0.24, 0.26, 0.32), seed=22, roughness=0.88, bump_strength=0.45)
mat_back_b = make_stone_mat("back_stone_b", (0.20, 0.22, 0.28), seed=23, roughness=0.90, bump_strength=0.45)
mat_back_trim = make_stone_mat("back_trim", (0.31, 0.33, 0.38), seed=24, roughness=0.84, bump_strength=0.50)
mat_timber = gg.materials.boards(
    "back_timber_wood", srgb(0.28, 0.18, 0.11), width=0.14, length=1.0, along="X", across="Y", repeat=4, seed=25
)
mat_sky = make_sky_window_mat("back_window_sky")
mat_ember = make_ember_mat("back_sconce_ember")

BACK_MATS = [mat_back_mortar, mat_back_a, mat_back_b, mat_back_trim, mat_timber, mat_iron, mat_sky, mat_ember]
B_MORTAR, B_STONE_A, B_STONE_B, B_TRIM, B_TIMBER, B_IRON, B_SKY, B_EMBER = range(8)


def add_back_ashlar(bm, skip_rect=None):
    """Adds low-relief recessed dark slate ashlar courses across [-0.5, 0.5]."""
    add_box(bm, -0.5, -0.5, 0.5, 0.5, 0.0, 0.055, B_MORTAR)
    gap = 0.022
    rows = [(-0.5, -0.175, [-0.12, 0.34]), (-0.175, 0.175, [-0.32, 0.16]), (0.175, 0.5, [-0.08, 0.36])]
    for ri, (ry0, ry1, splits) in enumerate(rows):
        y0 = ry0 + (0.0 if ri == 0 else gap * 0.5)
        y1 = ry1 - (0.0 if ri == len(rows) - 1 else gap * 0.5)
        pts = [-0.5] + splits + [0.5]
        for bi in range(len(pts) - 1):
            x0 = pts[bi] + (0.0 if bi == 0 else gap * 0.5)
            x1 = pts[bi + 1] - (0.0 if bi == len(pts) - 2 else gap * 0.5)
            if skip_rect is not None:
                sx0, sy0, sx1, sy1 = skip_rect
                if x0 >= sx0 and x1 <= sx1 and y0 >= sy0 and y1 <= sy1:
                    continue
            slot = B_STONE_A if (ri + bi) % 2 == 0 else B_STONE_B
            add_bevel_box(
                bm, x0, y0, x1, y1, 0.035, 0.115 + 0.008 * ((ri + bi) % 2), slot=slot,
                bx0=0.0 if bi == 0 else 0.022,
                bx1=0.0 if bi == len(pts) - 2 else 0.022,
                by0=0.0 if ri == 0 else 0.022,
                by1=0.0 if ri == len(rows) - 1 else 0.022,
                bz=0.032,
            )


# Cell 16: Recessed dressed dark ashlar backwall.
bm16 = bmesh.new()
add_back_ashlar(bm16)
ob16 = finalize_tile("back_ashlar", bm16, BACK_MATS, size=128, samples=16)
models.append(gg.export_glb(ob16, os.path.join(out, "back_ashlar.glb")))

# Cell 17: Arched alpine slit window with twilight sky & carved stone voussoirs.
bm17 = bmesh.new()
add_back_ashlar(bm17)
# Recessed window sky pane inside carved opening.
add_box(bm17, -0.17, -0.32, 0.17, 0.30, 0.02, 0.125, B_SKY)
# Stone surround jambs, beveled sill, and arched header keystone.
add_bevel_box(bm17, -0.29, -0.34, -0.15, 0.24, 0.06, 0.185, slot=B_TRIM, bx0=0.022, bx1=0.028, by0=0.02, by1=0.02, bz=0.04)
add_bevel_box(bm17, 0.15, -0.34, 0.29, 0.24, 0.06, 0.185, slot=B_TRIM, bx0=0.028, bx1=0.022, by0=0.02, by1=0.02, bz=0.04)
add_bevel_box(bm17, -0.33, -0.42, 0.33, -0.28, 0.06, 0.21, slot=B_TRIM, bx0=0.028, bx1=0.028, by0=0.028, by1=0.028, bz=0.045)
# Stepped gothic arch voussoirs over the window opening.
add_bevel_box(bm17, -0.28, 0.20, -0.07, 0.34, 0.06, 0.19, slot=B_TRIM, bx0=0.024, bx1=0.024, by0=0.024, by1=0.024, bz=0.04)
add_bevel_box(bm17, 0.07, 0.20, 0.28, 0.34, 0.06, 0.19, slot=B_TRIM, bx0=0.024, bx1=0.024, by0=0.024, by1=0.024, bz=0.04)
add_bevel_box(bm17, -0.11, 0.26, 0.11, 0.42, 0.06, 0.205, slot=B_TRIM, bx0=0.024, bx1=0.024, by0=0.024, by1=0.024, bz=0.045)
# Wrought-iron window mullion crossbars.
add_bevel_box(bm17, -0.022, -0.30, 0.022, 0.28, 0.10, 0.165, slot=B_IRON, bx0=0.006, bx1=0.006, by0=0.006, by1=0.006, bz=0.015)
add_bevel_box(bm17, -0.17, -0.04, 0.17, 0.004, 0.10, 0.162, slot=B_IRON, bx0=0.006, bx1=0.006, by0=0.006, by1=0.006, bz=0.015)
ob17 = finalize_tile("back_window", bm17, BACK_MATS, size=128, samples=16)
models.append(gg.export_glb(ob17, os.path.join(out, "back_window.glb")))

# Cell 18: Heavy dark oak support beam flush to y = +0.50 (zero gap under stone platforms above!).
bm18 = bmesh.new()
add_back_ashlar(bm18)
# Main load-bearing horizontal oak beam tucked flush up against y = +0.50.
add_bevel_box(bm18, -0.5, 0.17, 0.5, 0.50, 0.07, 0.21, slot=B_TIMBER, bx0=0.0, bx1=0.0, by0=0.032, by1=0.0, bz=0.048)
# Sculpted oak support corbel brackets directly beneath the beam.
add_bevel_box(bm18, -0.36, -0.06, -0.18, 0.21, 0.06, 0.185, slot=B_TIMBER, bx0=0.022, bx1=0.022, by0=0.024, by1=0.012, bz=0.038)
add_bevel_box(bm18, 0.18, -0.06, 0.36, 0.21, 0.06, 0.185, slot=B_TIMBER, bx0=0.022, bx1=0.022, by0=0.024, by1=0.012, bz=0.038)
# Forged riveted iron hanger straps wrapping flush to y = +0.50.
for ix in (-0.27, 0.27):
    add_bevel_box(bm18, ix - 0.045, 0.15, ix + 0.045, 0.50, 0.11, 0.232, slot=B_IRON, bx0=0.01, bx1=0.01, by0=0.012, by1=0.0, bz=0.02)
    add_rivet(bm18, ix, 0.24, 0.224, r=0.020, h=0.024, slot=B_IRON)
    add_rivet(bm18, ix, 0.40, 0.224, r=0.020, h=0.024, slot=B_IRON)
ob18 = finalize_tile("back_timber", bm18, BACK_MATS, size=128, samples=16)
models.append(gg.export_glb(ob18, os.path.join(out, "back_timber.glb")))

# Cell 19: Wrought-iron wall torch sconce bracket with curved scrolls & glowing ember bowl.
bm19 = bmesh.new()
add_back_ashlar(bm19)
# Forged backplate mounted onto the stone wall with beveled edges.
add_bevel_box(bm19, -0.15, -0.34, 0.15, 0.12, 0.07, 0.165, slot=B_IRON, bx0=0.024, bx1=0.024, by0=0.028, by1=0.028, bz=0.030)
add_rivet(bm19, 0.0, -0.25, 0.158, r=0.024, h=0.026, slot=B_IRON)
add_rivet(bm19, 0.0, 0.02, 0.158, r=0.024, h=0.026, slot=B_IRON)
# Side forged scroll brackets supporting the brazier cup.
for sx in (-1.0, 1.0):
    x0, x1 = sorted((sx * 0.12, sx * 0.24))
    add_bevel_box(bm19, x0, -0.06, x1, 0.10, 0.09, 0.195, slot=B_IRON, bx0=0.014, bx1=0.014, by0=0.016, by1=0.016, bz=0.026)
# Vertical iron stem & wide flared iron brazier cup.
add_bevel_box(bm19, -0.052, -0.26, 0.052, 0.10, 0.11, 0.225, slot=B_IRON, bx0=0.014, bx1=0.014, by0=0.014, by1=0.014, bz=0.030)
add_bevel_box(bm19, -0.24, 0.04, 0.24, 0.19, 0.10, 0.252, slot=B_IRON, bx0=0.036, bx1=0.036, by0=0.032, by1=0.024, bz=0.048)
# Glowing orange-gold ember crown & dancing flame rising from the brazier cup!
add_pillow(bm19, 0.0, 0.19, 0.145, 0.155, 0.105, 0.145, slot=B_EMBER, segs=8)
add_pillow(bm19, 0.0, 0.29, 0.155, 0.095, 0.13, 0.125, slot=B_EMBER, segs=8)
# Front iron cage prongs wrapping the ember cup.
for px in (-0.15, -0.05, 0.05, 0.15):
    add_bevel_box(bm19, px - 0.020, 0.07, px + 0.020, 0.23, 0.175, 0.28, slot=B_IRON, bx0=0.006, bx1=0.006, by0=0.008, by1=0.008, bz=0.018)
ob19 = finalize_tile("back_sconce", bm19, BACK_MATS, size=128, samples=16)
models.append(gg.export_glb(ob19, os.path.join(out, "back_sconce.glb")))

result = [os.path.relpath(path, args["assets"]) for path in models]
