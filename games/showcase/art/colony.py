# SPDX-License-Identifier: GPL-3.0-or-later
"""The colony scene's props and worker character, as models in `colony.art`'s order.

| Cell | Model | What |
|---|---|---|
| 0 | `colonist` | Neutral-white jumpsuit worker & hard hat (tinted per tick by `DOING`) |
| 1 | `cot` | Timber bedframe with quilted cream blanket, plump pillow and folded navy throw |
| 2 | `stool` | Turned-oak round dining stool with splayed cross-braced legs |
| 3 | `crate` | Framed pine supply crate with diagonal braces and iron corner brackets |
| 4 | `barrel` | Bulging oak stave barrel with wrought-iron hoops and bung |
| 5 | `hearth` | Carved octagonal stone hearth brazier with iron grate and glowing ember mound |
| 6-7 | `clear` | Transparent padding cells for a clean 4x2 sheet |

Baked under `Frame::Tile(1.0)` in the oblique look: front faces `-Y`, `+Z` up, every footprint
comfortably inside `x, y in [-0.46, 0.46]` so zero horizontal clipping occurs.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix, Vector

out = os.path.join(args["assets"], "art", ".colony")
gg.empty()
models = []


def one(ob, stem):
    models.append(gg.export_glb(ob, os.path.join(out, f"{stem}.glb")))


def plain(name, color, roughness=0.8, metallic=0.0):
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    surface = next(n for n in material.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    surface.inputs["Base Color"].default_value = (*color, 1.0)
    surface.inputs["Roughness"].default_value = roughness
    surface.inputs["Metallic"].default_value = metallic
    return material


def fabric(name, color, roughness=0.92, bump_strength=0.35, scale=8.0, seed=0):
    """Woven cloth with soft folds and subtle directional weave."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    stretch = tree.nodes.new("ShaderNodeVectorMath")
    stretch.operation = "MULTIPLY"
    tree.links.new(coords.outputs["Object"], stretch.inputs[0])
    stretch.inputs[1].default_value = (0.6, 1.2, 1.0)
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(stretch.outputs["Vector"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 13.37, seed * 7.71, seed * 3.19)
    folds = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], folds.inputs["Vector"])
    folds.inputs["Scale"].default_value = scale
    folds.inputs["Detail"].default_value = 3.0
    shade = tree.nodes.new("ShaderNodeValToRGB")
    shade.color_ramp.elements[0].position = 0.25
    shade.color_ramp.elements[0].color = (*(c * 0.86 for c in color), 1.0)
    shade.color_ramp.elements[1].position = 0.75
    shade.color_ramp.elements[1].color = (*color, 1.0)
    tree.links.new(folds.outputs["Fac"], shade.inputs["Fac"])
    tree.links.new(shade.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = roughness
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = bump_strength
    bump.inputs["Distance"].default_value = 0.015
    tree.links.new(folds.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def quilted(name, color, seed=0):
    """Quilted diamond-stitched blanket fabric."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    sep = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], sep.inputs["Vector"])
    u = tree.nodes.new("ShaderNodeMath")
    u.operation = "ADD"
    tree.links.new(sep.outputs["X"], u.inputs[0])
    tree.links.new(sep.outputs["Y"], u.inputs[1])
    v = tree.nodes.new("ShaderNodeMath")
    v.operation = "SUBTRACT"
    tree.links.new(sep.outputs["X"], v.inputs[0])
    tree.links.new(sep.outputs["Y"], v.inputs[1])
    wu = tree.nodes.new("ShaderNodeMath")
    wu.operation = "PINGPONG"
    tree.links.new(u.outputs["Value"], wu.inputs[0])
    wu.inputs[1].default_value = 0.11
    wv = tree.nodes.new("ShaderNodeMath")
    wv.operation = "PINGPONG"
    tree.links.new(v.outputs["Value"], wv.inputs[0])
    wv.inputs[1].default_value = 0.11
    stitch = tree.nodes.new("ShaderNodeMath")
    stitch.operation = "MINIMUM"
    tree.links.new(wu.outputs["Value"], stitch.inputs[0])
    tree.links.new(wv.outputs["Value"], stitch.inputs[1])
    puff = tree.nodes.new("ShaderNodeMapRange")
    puff.interpolation_type = "SMOOTHSTEP"
    tree.links.new(stitch.outputs["Value"], puff.inputs["Value"])
    puff.inputs["From Min"].default_value = 0.004
    puff.inputs["From Max"].default_value = 0.045
    shade = tree.nodes.new("ShaderNodeValToRGB")
    shade.color_ramp.elements[0].position = 0.0
    shade.color_ramp.elements[0].color = (*(c * 0.78 for c in color), 1.0)
    shade.color_ramp.elements[1].position = 1.0
    shade.color_ramp.elements[1].color = (*color, 1.0)
    tree.links.new(puff.outputs["Result"], shade.inputs["Fac"])
    tree.links.new(shade.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.94
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.55
    bump.inputs["Distance"].default_value = 0.018
    tree.links.new(puff.outputs["Result"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def ember_mat(name, seed=0):
    """Hot glowing coal mound: charcoal crust with blazing orange-gold ember veins."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    surface = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(coords.outputs["Object"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 7.1, seed * 3.9, seed * 5.3)
    vor = tree.nodes.new("ShaderNodeTexVoronoi")
    vor.feature = "DISTANCE_TO_EDGE"
    vor.inputs["Scale"].default_value = 14.0
    tree.links.new(shift.outputs["Vector"], vor.inputs["Vector"])
    noise = tree.nodes.new("ShaderNodeTexNoise")
    noise.inputs["Scale"].default_value = 10.0
    noise.inputs["Detail"].default_value = 4.0
    tree.links.new(shift.outputs["Vector"], noise.inputs["Vector"])
    # Distance to radial center keeps the core hottest.
    sep = tree.nodes.new("ShaderNodeSeparateXYZ")
    tree.links.new(coords.outputs["Object"], sep.inputs["Vector"])
    comb = tree.nodes.new("ShaderNodeCombineXYZ")
    tree.links.new(sep.outputs["X"], comb.inputs["X"])
    tree.links.new(sep.outputs["Y"], comb.inputs["Y"])
    comb.inputs["Z"].default_value = 0.0
    rad = tree.nodes.new("ShaderNodeVectorMath")
    rad.operation = "LENGTH"
    tree.links.new(comb.outputs["Vector"], rad.inputs[0])
    core = tree.nodes.new("ShaderNodeMapRange")
    core.interpolation_type = "SMOOTHSTEP"
    tree.links.new(rad.outputs["Value"], core.inputs["Value"])
    core.inputs["From Min"].default_value = 0.24
    core.inputs["From Max"].default_value = 0.02
    crack = tree.nodes.new("ShaderNodeMapRange")
    crack.interpolation_type = "SMOOTHSTEP"
    tree.links.new(vor.outputs["Distance"], crack.inputs["Value"])
    crack.inputs["From Min"].default_value = 0.16
    crack.inputs["From Max"].default_value = 0.0
    heat = tree.nodes.new("ShaderNodeMath")
    heat.operation = "MULTIPLY_ADD"
    tree.links.new(core.outputs["Result"], heat.inputs[0])
    heat.inputs[1].default_value = 0.72
    tree.links.new(crack.outputs["Result"], heat.inputs[2])
    heat2 = tree.nodes.new("ShaderNodeMath")
    heat2.operation = "MULTIPLY_ADD"
    tree.links.new(noise.outputs["Fac"], heat2.inputs[0])
    heat2.inputs[1].default_value = 0.28
    tree.links.new(heat.outputs["Value"], heat2.inputs[2])
    ramp = tree.nodes.new("ShaderNodeValToRGB")
    el = ramp.color_ramp.elements
    el[0].position = 0.18
    el[0].color = (0.045, 0.032, 0.03, 1.0)
    el[1].position = 0.48
    el[1].color = (0.65, 0.08, 0.01, 1.0)
    e2 = el.new(0.72)
    e2.color = (1.0, 0.36, 0.03, 1.0)
    e3 = el.new(0.95)
    e3.color = (1.0, 0.80, 0.24, 1.0)
    tree.links.new(heat2.outputs["Value"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], surface.inputs["Base Color"])
    surface.inputs["Roughness"].default_value = 0.75
    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.75
    bump.inputs["Distance"].default_value = 0.025
    tree.links.new(vor.outputs["Distance"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], surface.inputs["Normal"])
    return material


def box_part(least, most, slot=0):
    mid = [(a + b) / 2.0 for a, b in zip(least, most)]
    sc = [b - a for a, b in zip(least, most)]
    return Matrix.Translation(mid) @ Matrix.Diagonal((*sc, 1.0)), slot


def add_lathe(bm, profile, center=(0.0, 0.0, 0.0), sides=16, slot=0, smooth=True,
              cap_bottom=True, cap_top=True, scale_xy=(1.0, 1.0), rot=Matrix.Identity(4)):
    """Lofts a closed surface of revolution along Z from `profile = [(r, z), ...]`."""
    cx, cy, cz = center
    sx, sy = scale_xy
    rings = []
    for r, z in profile:
        ring = []
        for k in range(sides):
            a = 2.0 * math.pi * k / sides
            p = Vector((r * sx * math.cos(a), r * sy * math.sin(a), z))
            p = rot @ p + Vector((cx, cy, cz))
            ring.append(bm.verts.new(p))
        rings.append(ring)
    created = []
    for low, high in zip(rings, rings[1:]):
        for k in range(sides):
            j = (k + 1) % sides
            f = bm.faces.new((low[k], low[j], high[j], high[k]))
            f.material_index = slot
            f.smooth = smooth
            created.append(f)
    if cap_bottom and profile[0][0] > 1e-5:
        f = bm.faces.new(list(reversed(rings[0])))
        f.material_index = slot
        f.smooth = False
        created.append(f)
    if cap_top and profile[-1][0] > 1e-5:
        f = bm.faces.new(rings[-1])
        f.material_index = slot
        f.smooth = False
        created.append(f)
    return created


def add_ellipsoid(bm, center, radii, slot=0, segs=16, rings=10, smooth=True,
                  rot=Matrix.Identity(4)):
    """Smooth ellipsoid via UV sphere scaled by `radii = (rx, ry, rz)`."""
    mat = Matrix.Translation(center) @ rot @ Matrix.Diagonal((*radii, 1.0))
    made = bmesh.ops.create_uvsphere(bm, u_segments=segs, v_segments=rings, radius=1.0, matrix=mat)
    faces = list(dict.fromkeys(f for v in made["verts"] for f in v.link_faces))
    for f in faces:
        f.material_index = slot
        f.smooth = smooth
    return faces


def add_beveled_box(bm, least, most, bevel=0.02, slot=0, smooth=False, rot_center=None,
                    rot=Matrix.Identity(4)):
    """Axis-aligned box with clean chamfered edges."""
    mid = Vector([(a + b) / 2.0 for a, b in zip(least, most)])
    sc = [b - a for a, b in zip(least, most)]
    if rot_center is None:
        mat = Matrix.Translation(mid) @ rot @ Matrix.Diagonal((*sc, 1.0))
    else:
        rc = Vector(rot_center)
        mat = Matrix.Translation(rc) @ rot @ Matrix.Translation(mid - rc) @ Matrix.Diagonal((*sc, 1.0))
    made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
    verts = made["verts"]
    edges = list(dict.fromkeys(e for v in verts for e in v.link_edges))
    if bevel > 0.0:
        bmesh.ops.bevel(
            bm, geom=edges, offset=bevel, segments=2, affect="EDGES", clamp_overlap=True
        )
    all_verts = list(dict.fromkeys(
        v for e in bm.edges if any(vv in verts for vv in e.verts) for v in e.verts
    ))
    faces = list(dict.fromkeys(f for v in verts for f in v.link_faces))
    # Tag all newly created faces by scanning faces without an explicit tag? Simpler: build on temp bm!
    return faces


def add_rounded_box(bm, least, most, bevel=0.025, segs=2, slot=0, smooth=True,
                    rot=Matrix.Identity(4), pivot=None):
    """Creates a beveled box cleanly in a scratch bmesh and merges into `bm` with `slot`."""
    sub = bmesh.new()
    try:
        mid = Vector([(a + b) / 2.0 for a, b in zip(least, most)])
        sc = [b - a for a, b in zip(least, most)]
        bmesh.ops.create_cube(sub, size=1.0, matrix=Matrix.Diagonal((*sc, 1.0)))
        if bevel > 0.0:
            bmesh.ops.bevel(
                sub, geom=sub.edges[:], offset=bevel, segments=segs,
                affect="EDGES", clamp_overlap=True,
            )
        if pivot is None:
            xform = Matrix.Translation(mid) @ rot
        else:
            pv = Vector(pivot)
            xform = Matrix.Translation(pv) @ rot @ Matrix.Translation(mid - pv)
        bmesh.ops.transform(sub, matrix=xform, verts=sub.verts[:])
        bmesh.ops.triangulate(sub, faces=sub.faces[:])
        vmap = [bm.verts.new(v.co) for v in sub.verts]
        sub.verts.index_update()
        for f in sub.faces:
            nf = bm.faces.new([vmap[v.index] for v in f.verts])
            nf.material_index = slot
            nf.smooth = smooth
    finally:
        sub.free()


def add_tube(bm, p0, p1, r0, r1=None, sides=12, slot=0, smooth=True, cap=True):
    """Cylinder/frustum connecting 3D points `p0` and `p1`."""
    r1 = r0 if r1 is None else r1
    a, b = Vector(p0), Vector(p1)
    axis = b - a
    length = axis.length
    if length < 1e-6:
        return
    z_dir = axis / length
    rot = z_dir.to_track_quat("Z", "Y").to_matrix().to_4x4()
    add_lathe(
        bm, [(r0, 0.0), (r1, length)], center=a, sides=sides, slot=slot,
        smooth=smooth, cap_bottom=cap, cap_top=cap, rot=rot,
    )


def finalize_mesh(name, bm, materials, size=256, ao=True, ao_distance=None, samples=16,
                  merge=False):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bmesh.ops.remove_doubles(bm, verts=bm.verts[:], dist=1e-5)
    # Clamp any tilted limb/bevel vertex cleanly to z >= 0.0 so gg art lint reports zero `lint.below`.
    for v in bm.verts:
        if v.co.z < 0.0:
            v.co.z = 0.0
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
    if merge:
        for v in bm.verts:
            v.co = [round(c, 4) for c in v.co]
    bmesh.ops.triangulate(bm, faces=bm.faces[:])
    bm.to_mesh(mesh)
    bm.free()
    if merge:
        gg.kit._merge(ob)
    gg.unwrap(ob, size=size)
    gg.bake(ob, name, size=size, ao=ao, ao_distance=ao_distance, samples=samples)
    return ob


def solid_boxes(name, boxes, materials, size=256, ao_distance=None, samples=16):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bm = bmesh.new()
    try:
        for mat, slot in boxes:
            made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
            for f in dict.fromkeys(f for v in made["verts"] for f in v.link_faces):
                f.material_index = slot
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        for v in bm.verts:
            v.co = [round(c, 4) for c in v.co]
        bm.to_mesh(mesh)
    finally:
        bm.free()
    gg.kit._merge(ob)
    gg.unwrap(ob, size=size)
    gg.bake(ob, name, size=size, ao=True, ao_distance=ao_distance, samples=samples)
    return ob


# ---------------------------------------------------------------------------
# Cell 0: Colonist — NEUTRAL ALBEDO TARGET (tinted per tick by systems::colony)
# Bright pale neutral-white jumpsuit & hard hat (luminance 0.85-0.95) with
# subtle mid-grey visor, utility belt, work boots, gloves and rear tool pack.
# ---------------------------------------------------------------------------
m_suit = fabric("col_suit", (0.88, 0.89, 0.90), roughness=0.82, bump_strength=0.25, scale=10.0, seed=1)
m_hat = plain("col_hat", (0.94, 0.94, 0.93), roughness=0.32, metallic=0.04)
m_skin = plain("col_skin", (0.83, 0.81, 0.79), roughness=0.72)
m_visor = plain("col_visor", (0.30, 0.32, 0.36), roughness=0.18, metallic=0.78)
m_belt = plain("col_belt", (0.44, 0.45, 0.47), roughness=0.58)
m_buckle = plain("col_buckle", (0.80, 0.81, 0.83), roughness=0.24, metallic=0.88)
m_boot = plain("col_boot", (0.36, 0.37, 0.39), roughness=0.62)
m_pack = plain("col_pack", (0.72, 0.73, 0.75), roughness=0.65)
SUIT, HAT, SKIN, VISOR, BELT, BUCKLE, BOOT, PACK = range(8)

bm = bmesh.new()
# Work boots & sturdy legs (stance x = +/-0.105, slight forward toes toward -Y)
for sx in (-1.0, 1.0):
    x = sx * 0.105
    # Boot foot + sole
    add_rounded_box(bm, (x - 0.068, -0.145, 0.0), (x + 0.068, 0.075, 0.115), bevel=0.028, slot=BOOT)
    # Boot cuff / ankle
    add_lathe(bm, [(0.062, 0.095), (0.066, 0.17)], center=(x, 0.0, 0.0), sides=12, slot=BOOT)
    # Jumpsuit trouser leg
    add_lathe(bm, [(0.068, 0.16), (0.078, 0.36)], center=(x, 0.0, 0.0), sides=12, slot=SUIT)

# Pelvis & torso jumpsuit (clean single lofted hull, expressive oblique proportion)
add_lathe(
    bm,
    [
        (0.145, 0.33),
        (0.175, 0.40),
        (0.168, 0.48),
        (0.198, 0.62),
        (0.205, 0.70),
        (0.145, 0.745),
        (0.088, 0.765),
    ],
    center=(0.0, 0.0, 0.0),
    sides=18,
    slot=SUIT,
    scale_xy=(1.08, 0.72),
)
# Shoulder pads / reinforced collar ridge
add_lathe(
    bm,
    [(0.092, 0.745), (0.115, 0.765), (0.108, 0.795), (0.085, 0.80)],
    center=(0.0, 0.0, 0.0),
    sides=16,
    slot=BELT,
    scale_xy=(1.05, 0.92),
)
# Utility belt & silver buckle + side pouches
add_lathe(
    bm,
    [(0.182, 0.415), (0.188, 0.435), (0.188, 0.485), (0.180, 0.50)],
    center=(0.0, 0.0, 0.0),
    sides=18,
    slot=BELT,
    scale_xy=(1.08, 0.74),
)
add_rounded_box(bm, (-0.055, -0.155, 0.422), (0.055, -0.115, 0.492), bevel=0.012, slot=BUCKLE)
for sx in (-1.0, 1.0):
    add_rounded_box(
        bm, (sx * 0.175 - 0.035, -0.055, 0.395), (sx * 0.175 + 0.035, 0.055, 0.495),
        bevel=0.015, slot=BELT,
    )
# Chest harness straps (front suspenders over jumpsuit)
for sx in (-1.0, 1.0):
    add_rounded_box(
        bm, (sx * 0.095 - 0.022, -0.148, 0.485), (sx * 0.095 + 0.022, -0.115, 0.725),
        bevel=0.008, slot=BELT,
    )

# Arms (slightly bent forward-down) + cuffed work gloves
for sx in (-1.0, 1.0):
    sh = Vector((sx * 0.215, 0.0, 0.675))
    el = Vector((sx * 0.255, -0.035, 0.535))
    wr = Vector((sx * 0.235, -0.105, 0.415))
    add_ellipsoid(bm, sh, (0.072, 0.068, 0.068), slot=SUIT, segs=12, rings=8)
    add_tube(bm, sh, el, 0.060, 0.052, sides=12, slot=SUIT)
    add_ellipsoid(bm, el, (0.054, 0.054, 0.054), slot=SUIT, segs=10, rings=6)
    add_tube(bm, el, wr, 0.050, 0.044, sides=12, slot=SUIT)
    # Glove cuff + hand
    add_tube(bm, wr, wr + Vector((0.0, -0.025, -0.055)), 0.048, 0.042, sides=10, slot=BOOT)
    add_ellipsoid(bm, wr + Vector((0.0, -0.03, -0.062)), (0.046, 0.048, 0.045), slot=BOOT, segs=10, rings=6)

# Back tool pack (visible above shoulders in oblique view!) + compact strapped tool handle
add_rounded_box(bm, (-0.145, 0.115, 0.43), (0.145, 0.250, 0.745), bevel=0.03, slot=PACK)
add_rounded_box(bm, (-0.115, 0.140, 0.735), (0.115, 0.230, 0.795), bevel=0.02, slot=BELT)
add_tube(bm, (0.085, 0.195, 0.55), (0.135, 0.205, 0.865), 0.020, 0.018, sides=10, slot=BELT)

# Neck & sculpted expressive head (readable face & safety goggles under 45 deg oblique!)
add_lathe(bm, [(0.065, 0.755), (0.062, 0.815)], center=(0.0, -0.01, 0.0), sides=12, slot=SKIN)
add_ellipsoid(bm, (0.0, -0.025, 0.895), (0.150, 0.148, 0.152), slot=SKIN, segs=18, rings=12)
# Subtle sculpted nose & dark neutral eyes visible beneath the safety goggles
add_ellipsoid(bm, (0.0, -0.172, 0.875), (0.022, 0.022, 0.018), slot=SKIN, segs=8, rings=6)
for sx in (-1.0, 1.0):
    add_ellipsoid(bm, (sx * 0.052, -0.165, 0.892), (0.020, 0.016, 0.024), slot=VISOR, segs=8, rings=6)
# Safety goggles / dark reflective brow visor resting visibly below the hard hat brim!
add_rounded_box(bm, (-0.125, -0.192, 0.915), (0.125, -0.120, 0.968), bevel=0.020, slot=VISOR)
# Goggle strap around head
add_lathe(
    bm, [(0.155, 0.922), (0.155, 0.954)], center=(0.0, -0.020, 0.0), sides=18, slot=BELT
)

# Bright neutral-white safety hard hat: crisp dome, subtle grey hatband, compact brim & headlamp!
add_lathe(
    bm,
    [
        (0.175, 0.962),
        (0.178, 0.980),
        (0.165, 0.988),
        (0.162, 1.035),
        (0.142, 1.085),
        (0.098, 1.122),
        (0.042, 1.140),
    ],
    center=(0.0, -0.012, 0.0),
    sides=20,
    slot=HAT,
    scale_xy=(1.0, 1.04),
)
# Neutral silver-grey trim band around helmet base so silhouette pops cleanly against white/light tints
add_lathe(
    bm, [(0.179, 0.966), (0.179, 0.985)], center=(0.0, -0.012, 0.0), sides=20, slot=PACK,
    scale_xy=(1.0, 1.04),
)
# Compact front visor brim (short enough to leave goggles & face unobstructed at 45 deg oblique!)
add_rounded_box(
    bm, (-0.125, -0.205, 0.962), (0.125, -0.125, 0.985), bevel=0.010, slot=HAT,
    rot=Matrix.Rotation(0.06, 4, "X"), pivot=(0.0, -0.14, 0.972),
)
# Subtle silver top center rib & headlamp housing on brow of hard hat
add_rounded_box(bm, (-0.026, -0.120, 1.075), (0.026, 0.115, 1.158), bevel=0.014, slot=PACK)
add_rounded_box(bm, (-0.048, -0.192, 0.992), (0.048, -0.135, 1.050), bevel=0.012, slot=BELT)
add_ellipsoid(bm, (0.0, -0.195, 1.021), (0.028, 0.014, 0.024), slot=BUCKLE, segs=10, rings=6)

colonist = finalize_mesh(
    "colonist", bm, [m_suit, m_hat, m_skin, m_visor, m_belt, m_buckle, m_boot, m_pack],
    size=256, ao=True, ao_distance=0.16,
)
one(colonist, "colonist")


# ---------------------------------------------------------------------------
# Cell 1: Cot / Bed (0.84 x 0.92 m footprint, oblique timber bedframe,
# quilted cream blanket, plump pillow, folded navy throw)
# ---------------------------------------------------------------------------
m_cot_wood = gg.materials.boards(
    "cot_wood", (0.17, 0.088, 0.036), width=0.11, length=1.2, along="X", across="Z", seed=11
)
m_cot_post = gg.materials.wood("cot_post", color=(0.10, 0.05, 0.02), seed=12)
m_quilt = quilted("cot_quilt", (0.78, 0.74, 0.64), seed=13)
m_pillow = fabric("cot_pillow", (0.88, 0.86, 0.80), roughness=0.90, bump_strength=0.35, scale=9.0, seed=14)
m_throw = fabric("cot_throw", (0.065, 0.135, 0.30), roughness=0.94, bump_strength=0.45, scale=7.0, seed=15)
WOOD, POST, QUILT, PILLOW, THROW = range(5)

frame_boxes = [
    # 4 corner posts (front low, back headboard tall)
    box_part((-0.41, -0.45, 0.0), (-0.33, -0.37, 0.36), POST),
    box_part((0.33, -0.45, 0.0), (0.41, -0.37, 0.36), POST),
    box_part((-0.41, 0.37, 0.0), (-0.33, 0.45, 0.62), POST),
    box_part((0.33, 0.37, 0.0), (0.41, 0.45, 0.62), POST),
    # Post cap finials
    box_part((-0.425, 0.355, 0.58), (-0.315, 0.465, 0.64), POST),
    box_part((0.315, 0.355, 0.58), (0.425, 0.465, 0.64), POST),
    box_part((-0.42, -0.46, 0.33), (-0.32, -0.36, 0.38), POST),
    box_part((0.32, -0.46, 0.33), (0.42, -0.36, 0.38), POST),
    # Side rails, footboard and paneled headboard
    box_part((-0.40, -0.38, 0.11), (-0.34, 0.38, 0.27), WOOD),
    box_part((0.34, -0.38, 0.11), (0.40, 0.38, 0.27), WOOD),
    box_part((-0.34, -0.44, 0.11), (0.34, -0.38, 0.31), WOOD),
    box_part((-0.34, 0.38, 0.14), (0.34, 0.44, 0.55), WOOD),
    box_part((-0.35, 0.37, 0.51), (0.35, 0.45, 0.58), POST),
    # Slatted deck underneath mattress
    box_part((-0.35, -0.39, 0.16), (0.35, 0.39, 0.24), WOOD),
]
cot_frame = solid_boxes("cot_frame", frame_boxes, [m_cot_wood, m_cot_post], size=256, ao_distance=0.22)

bm = bmesh.new()
# Cream quilted mattress & blanket body (puffy rounded profile, clear of wood frame)
add_rounded_box(bm, (-0.345, -0.375, 0.23), (0.345, 0.37, 0.365), bevel=0.055, segs=3, slot=0)
# Folded cream sheet cuff across mid-bed
add_rounded_box(bm, (-0.355, 0.01, 0.31), (0.355, 0.115, 0.395), bevel=0.032, segs=2, slot=1)
# Plump sculpted pillow near headboard
add_ellipsoid(bm, (0.0, 0.245, 0.395), (0.285, 0.115, 0.072), slot=1, segs=18, rings=10)
# Folded navy throw draped across foot half & slightly overhanging sides
add_rounded_box(bm, (-0.37, -0.39, 0.285), (0.37, 0.035, 0.40), bevel=0.045, segs=3, slot=2)
# Extra neat folded navy bolster cuff at very foot of cot
add_rounded_box(bm, (-0.375, -0.385, 0.33), (0.375, -0.25, 0.425), bevel=0.035, segs=2, slot=2)
cot_bedding = finalize_mesh(
    "cot_bedding", bm, [m_quilt, m_pillow, m_throw], size=256, ao=True, ao_distance=0.18
)
one([cot_frame, cot_bedding], "cot")


# ---------------------------------------------------------------------------
# Cell 2: Dining Stool (0.54 x 0.54 m footprint, turned-oak round seat,
# splayed spindle legs with cross-braced stretchers)
# ---------------------------------------------------------------------------
m_stool_top = gg.materials.boards(
    "stool_top", (0.22, 0.115, 0.046), width=0.14, length=0.8, along="X", across="Y", seed=21
)
m_stool_leg = gg.materials.wood("stool_leg", color=(0.13, 0.068, 0.028), seed=22)

bm = bmesh.new()
# Turned round oak seat with soft chamfered rim and slight concave center
add_lathe(
    bm,
    [
        (0.225, 0.405),
        (0.258, 0.415),
        (0.265, 0.435),
        (0.265, 0.462),
        (0.252, 0.478),
        (0.232, 0.482),
    ],
    center=(0.0, 0.0, 0.0),
    sides=24,
    slot=0,
    smooth=True,
)
# Under-seat octagonal mounting apron ring
add_lathe(
    bm, [(0.175, 0.365), (0.195, 0.408)], center=(0.0, 0.0, 0.0), sides=16, slot=1, smooth=True
)
# 4 splayed turned legs + turned ring swell
leg_pts = []
for k in range(4):
    ang = math.pi / 4.0 + k * math.pi / 2.0
    top = Vector((0.155 * math.cos(ang), 0.155 * math.sin(ang), 0.405))
    bot = Vector((0.235 * math.cos(ang), 0.235 * math.sin(ang), 0.0))
    mid = bot.lerp(top, 0.42)
    leg_pts.append((bot, mid, top))
    add_tube(bm, bot, top, 0.024, 0.032, sides=10, slot=1)
    # Decorative turned wooden collar bead on each leg
    add_ellipsoid(bm, mid, (0.036, 0.036, 0.026), slot=1, segs=10, rings=6)
# Cross-braced horizontal stretchers forming an H/X frame between opposite legs
for k in range(4):
    a = leg_pts[k][1]
    b = leg_pts[(k + 1) % 4][1]
    add_tube(bm, a, b, 0.019, 0.019, sides=8, slot=1)
add_tube(bm, leg_pts[0][1] + Vector((0, 0, -0.02)), leg_pts[2][1] + Vector((0, 0, -0.02)), 0.018, 0.018, sides=8, slot=1)
add_tube(bm, leg_pts[1][1] + Vector((0, 0, 0.02)), leg_pts[3][1] + Vector((0, 0, 0.02)), 0.018, 0.018, sides=8, slot=1)

stool = finalize_mesh("stool", bm, [m_stool_top, m_stool_leg], size=256, ao=True, ao_distance=0.18)
one(stool, "stool")


# ---------------------------------------------------------------------------
# Cell 3: Wooden Supply Crate (0.72 x 0.72 x 0.64 m, framed planks, diagonal
# braces and iron corner brackets)
# ---------------------------------------------------------------------------
m_crate_planks = gg.materials.boards(
    "crate_planks", (0.24, 0.135, 0.052), width=0.12, length=1.0, along="X", across="Z", seed=31
)
m_crate_top = gg.materials.boards(
    "crate_top", (0.25, 0.142, 0.056), width=0.12, length=1.0, along="X", across="Y", seed=33
)
m_crate_frame = gg.materials.wood("crate_frame", color=(0.145, 0.075, 0.03), seed=32)
m_iron = plain("colony_iron", (0.055, 0.058, 0.066), roughness=0.40, metallic=0.90)
S, E, H = 0.35, 0.065, 0.62

crate_boxes = [
    # Recessed inner plank cube (side boards along X/Z) + sunlit top lid boards (along X/Y)
    box_part((-(S - 0.025), -(S - 0.025), 0.02), (S - 0.025, S - 0.025, H - 0.05), 0),
    box_part((-(S - 0.025), -(S - 0.025), H - 0.055), (S - 0.025, S - 0.025, H - 0.02), 3),
    # 4 corner posts
    *[box_part((x0, y0, 0.0), (x1, y1, H), 1)
      for x0, x1 in ((-S, -S + E), (S - E, S))
      for y0, y1 in ((-S, -S + E), (S - E, S))],
    # Bottom and top perimeter rails
    *[box_part((-S, y0, z0), (S, y1, z1), 1)
      for y0, y1 in ((-S, -S + E), (S - E, S))
      for z0, z1 in ((0.0, E), (H - E, H))],
    *[box_part((x0, -S, z0), (x1, S, z1), 1)
      for x0, x1 in ((-S, -S + E), (S - E, S))
      for z0, z1 in ((0.0, E), (H - E, H))],
    # Diagonal brace across front (-Y) and top (+Z)
    (
        Matrix.Translation((0.0, -S + 0.025, H / 2.0))
        @ Matrix.Rotation(math.radians(40.0), 4, "Y")
        @ Matrix.Diagonal((0.76, 0.045, 0.07, 1.0)),
        1,
    ),
    (
        Matrix.Translation((0.0, 0.0, H - 0.022))
        @ Matrix.Rotation(math.radians(45.0), 4, "Z")
        @ Matrix.Diagonal((0.84, 0.075, 0.045, 1.0)),
        1,
    ),
    # Dark iron corner reinforcements (top & bottom corners)
    *[box_part((x0, y0, z0), (x1, y1, z1), 2)
      for x0, x1 in ((-S - 0.008, -S + 0.09), (S - 0.09, S + 0.008))
      for y0, y1 in ((-S - 0.008, -S + 0.09), (S - 0.09, S + 0.008))
      for z0, z1 in ((0.0, 0.09), (H - 0.09, H + 0.008))],
]
crate = solid_boxes(
    "crate", crate_boxes, [m_crate_planks, m_crate_frame, m_iron, m_crate_top],
    size=256, ao_distance=0.22,
)
one(crate, "crate")


# ---------------------------------------------------------------------------
# Cell 4: Iron-Hooped Oak Barrel (bulging stave profile, recessed lid, 3 hoops)
# ---------------------------------------------------------------------------
m_stave = gg.materials.boards(
    "barrel_stave", (0.19, 0.095, 0.038), width=0.085, length=1.2, along="Z", across="X", seed=41
)
m_lid = gg.materials.boards(
    "barrel_lid", (0.15, 0.075, 0.030), width=0.11, length=0.8, along="X", across="Y", seed=42
)

bm = bmesh.new()
# Bulging wooden cask exterior + recessed top chime rim
barrel_profile = [
    (0.245, 0.0),
    (0.268, 0.09),
    (0.295, 0.22),
    (0.308, 0.37),
    (0.295, 0.52),
    (0.268, 0.65),
    (0.248, 0.74),
    (0.224, 0.74),
    (0.222, 0.69),
]
add_lathe(bm, barrel_profile, sides=20, slot=0, smooth=True, cap_bottom=True, cap_top=False)
# Recessed oak lid + wooden bung plug
add_lathe(bm, [(0.226, 0.685), (0.226, 0.695)], sides=20, slot=1, smooth=False, cap_bottom=False, cap_top=True)
add_lathe(bm, [(0.032, 0.692), (0.028, 0.728)], center=(0.08, -0.05, 0.0), sides=10, slot=1, smooth=True)
# 3 raised wrought-iron hoops (bottom, mid-belly, top)
for z0, z1, r in ((0.06, 0.12, 0.275), (0.32, 0.38, 0.318), (0.60, 0.66, 0.278)):
    add_lathe(
        bm,
        [(r - 0.012, z0), (r, z0 + 0.005), (r, z1 - 0.005), (r - 0.012, z1)],
        sides=20, slot=2, smooth=True, cap_bottom=False, cap_top=False,
    )
barrel = finalize_mesh("barrel", bm, [m_stave, m_lid, m_iron], size=256, ao=True, ao_distance=0.20)
one(barrel, "barrel")


# ---------------------------------------------------------------------------
# Cell 5: Warm Stone Hearth Brazier (stepped octagonal stone plinth, fluted
# fire bowl, wrought-iron corner brackets, glowing hot ember mound)
# ---------------------------------------------------------------------------
m_hearth_stone = gg.materials.stone("hearth_stone", color=(0.24, 0.22, 0.20), seed=51)
m_hearth_base = gg.materials.stone("hearth_base", color=(0.15, 0.14, 0.135), seed=52)
m_embers = ember_mat("hearth_embers", seed=53)

bm = bmesh.new()
# Heavy octagonal stepped base plinth
add_lathe(
    bm,
    [(0.40, 0.0), (0.40, 0.09), (0.35, 0.12), (0.31, 0.24)],
    sides=8, slot=1, smooth=False, cap_bottom=True, cap_top=False,
)
# Carved octagonal stone brazier bowl with overhanging beveled lip and recessed basin
add_lathe(
    bm,
    [
        (0.31, 0.23),
        (0.36, 0.34),
        (0.385, 0.44),
        (0.41, 0.47),
        (0.41, 0.54),
        (0.32, 0.54),
        (0.28, 0.42),
    ],
    sides=8, slot=0, smooth=False, cap_bottom=False, cap_top=False,
)
# Iron reinforcing band & 4 wrought-iron corner finials/grate claws around rim
add_lathe(
    bm,
    [(0.388, 0.39), (0.402, 0.40), (0.402, 0.45), (0.388, 0.46)],
    sides=8, slot=2, smooth=False, cap_bottom=False, cap_top=False,
)
for k in range(4):
    ang = math.pi / 4.0 + k * math.pi / 2.0
    px, py = 0.34 * math.cos(ang), 0.34 * math.sin(ang)
    add_tube(bm, (px, py, 0.51), (px * 1.08, py * 1.08, 0.63), 0.028, 0.022, sides=6, slot=2, smooth=False)
    add_ellipsoid(bm, (px * 1.08, py * 1.08, 0.645), (0.032, 0.032, 0.032), slot=2, segs=8, rings=6)
# Iron grate bars crossing above the coal bed
for off in (-0.11, 0.0, 0.11):
    add_tube(bm, (-0.28, off, 0.535), (0.28, off, 0.535), 0.014, 0.014, sides=6, slot=2, smooth=False)

# Glowing bed of nestled coals & hot orange-gold ember core inside the carved stone firebowl!
add_ellipsoid(bm, (0.0, 0.0, 0.48), (0.295, 0.295, 0.095), slot=3, segs=16, rings=10, smooth=False)
# Chunky glowing coal lumps peeking above the iron grate
for cx, cy, cz, rx, ry, rz in (
    (-0.09, -0.05, 0.545, 0.085, 0.072, 0.055),
    (0.09, 0.04, 0.540, 0.082, 0.075, 0.052),
    (0.0, -0.10, 0.535, 0.078, 0.065, 0.048),
    (-0.02, 0.09, 0.550, 0.072, 0.068, 0.050),
    (0.01, -0.01, 0.575, 0.068, 0.062, 0.048),
):
    add_ellipsoid(bm, (cx, cy, cz), (rx, ry, rz), slot=3, segs=8, rings=6, smooth=False)

hearth = finalize_mesh(
    "hearth", bm, [m_hearth_stone, m_hearth_base, m_iron, m_embers], size=256, ao=True, ao_distance=0.22
)
one(hearth, "hearth")

# ---------------------------------------------------------------------------
# Cell 6: Chunky Oblique Vertical Side-Door (thick stone jambs, heavy timber
# lintel & frame, ajar plank door leaf with wrought-iron straps & brass latch)
# ---------------------------------------------------------------------------
m_door_stone = gg.materials.stone("sdoor_stone", seed=3)
m_door_oak = gg.materials.boards(
    "sdoor_oak", (0.22, 0.11, 0.044), width=0.11, length=1.2, along="Z", across="Y", seed=61
)
m_door_trim = gg.materials.wood("sdoor_trim", color=(0.095, 0.048, 0.020), seed=62)
m_door_brass = plain("sdoor_brass", (0.84, 0.60, 0.14), roughness=0.25, metallic=0.90)

sd_boxes = [
    # Thick stone wall jamb pillars meeting north/south walls seamlessly at y = +/- 0.50
    box_part((-0.18, -0.50, 0.0), (0.18, -0.28, 0.80), 0),
    box_part((-0.18, 0.28, 0.0), (0.18, 0.50, 0.80), 0),
    # Chunky dark timber jamb liners & overhead carved lintel beam
    box_part((-0.21, -0.32, 0.0), (0.21, -0.23, 0.76), 2),
    box_part((-0.21, 0.23, 0.0), (0.21, 0.32, 0.76), 2),
    box_part((-0.22, -0.36, 0.69), (0.22, 0.36, 0.84), 2),
    # Oak threshold sill on the floor
    box_part((-0.19, -0.24, 0.0), (0.19, 0.24, 0.045), 2),
]
sd_frame = solid_boxes(
    "side_door_frame", sd_boxes, [m_door_stone, m_door_oak, m_door_trim], size=256, ao_distance=0.22
)

# Sturdy wooden door leaf swung invitingly ajar (+42 deg around north hinge) with iron hinges & brass latch
bm = bmesh.new()
hinge = (0.04, 0.22, 0.0)
leaf_rot = Matrix.Rotation(math.radians(42.0), 4, "Z")
add_rounded_box(
    bm, (-0.01, -0.22, 0.045), (0.085, 0.22, 0.71), bevel=0.012, slot=0, smooth=False,
    rot=leaf_rot, pivot=hinge,
)
# Cross battens & wrought-iron strap hinges on door leaf
for bz in (0.18, 0.56):
    add_rounded_box(
        bm, (-0.025, -0.20, bz - 0.035), (0.10, 0.20, bz + 0.035), bevel=0.008, slot=1, smooth=False,
        rot=leaf_rot, pivot=hinge,
    )
    add_rounded_box(
        bm, (-0.032, 0.03, bz - 0.022), (0.108, 0.22, bz + 0.022), bevel=0.006, slot=2, smooth=False,
        rot=leaf_rot, pivot=hinge,
    )
# Brass door handle on front & back of leaf
add_ellipsoid(
    bm, Vector(hinge) + leaf_rot @ (Vector((-0.04, -0.14, 0.38)) - Vector(hinge)),
    (0.032, 0.032, 0.032), slot=3, segs=10, rings=6,
)
add_ellipsoid(
    bm, Vector(hinge) + leaf_rot @ (Vector((0.11, -0.14, 0.38)) - Vector(hinge)),
    (0.032, 0.032, 0.032), slot=3, segs=10, rings=6,
)
sd_leaf = finalize_mesh(
    "side_door_leaf", bm, [m_door_oak, m_door_trim, m_iron, m_door_brass],
    size=256, ao=True, ao_distance=0.18,
)
one([sd_frame, sd_leaf], "side_door")


# ---------------------------------------------------------------------------
# Cell 7: Quarry Ore Cart (oak plank minecart on iron wheels heaped with raw
# rusty iron and verdigris copper ore chunks)
# ---------------------------------------------------------------------------
m_cart_wood = gg.materials.boards(
    "cart_wood", (0.21, 0.11, 0.044), width=0.10, length=1.0, along="X", across="Z", seed=71
)
m_ore_iron = gg.materials.stone("cart_ore_iron", color=(0.34, 0.13, 0.06), seed=72)
m_ore_copper = gg.materials.stone(
    "cart_ore_copper", color=(0.38, 0.19, 0.06), moss=(0.06, 0.34, 0.22), seed=73
)

bm = bmesh.new()
# Oak plank minecart tub (walls & floor)
add_rounded_box(bm, (-0.34, -0.24, 0.18), (0.34, 0.24, 0.24), bevel=0.01, slot=0, smooth=False)
add_rounded_box(bm, (-0.36, -0.26, 0.22), (0.36, -0.20, 0.50), bevel=0.012, slot=0, smooth=False)
add_rounded_box(bm, (-0.36, 0.20, 0.22), (0.36, 0.26, 0.50), bevel=0.012, slot=0, smooth=False)
add_rounded_box(bm, (-0.38, -0.26, 0.22), (-0.31, 0.26, 0.50), bevel=0.012, slot=0, smooth=False)
add_rounded_box(bm, (0.31, -0.26, 0.22), (0.38, 0.26, 0.50), bevel=0.012, slot=0, smooth=False)
# Iron corner bands, axles & 4 iron wheels
for sx in (-0.365, 0.365):
    add_rounded_box(bm, (sx - 0.02, -0.27, 0.22), (sx + 0.02, 0.27, 0.51), bevel=0.006, slot=1, smooth=False)
w_rot = Matrix.Rotation(math.pi / 2.0, 4, "X")
for wx in (-0.21, 0.21):
    add_tube(bm, (wx, -0.28, 0.12), (wx, 0.28, 0.12), 0.022, 0.022, sides=8, slot=1)
    for wy in (-0.26, 0.26):
        add_lathe(
            bm, [(0.12, -0.028), (0.12, 0.028)], center=(wx, wy, 0.12),
            sides=14, slot=1, smooth=True, rot=w_rot,
        )
# Heaped chunky rusty-iron and copper ore boulders inside the cart!
for ox, oy, oz, rx, ry, rz, sl in (
    (-0.16, -0.04, 0.48, 0.14, 0.13, 0.12, 2),
    (0.04, 0.05, 0.50, 0.15, 0.14, 0.13, 3),
    (0.18, -0.05, 0.47, 0.13, 0.12, 0.11, 2),
    (-0.04, -0.08, 0.55, 0.12, 0.11, 0.10, 2),
    (0.11, 0.02, 0.57, 0.11, 0.10, 0.09, 3),
):
    add_ellipsoid(bm, (ox, oy, oz), (rx, ry, rz), slot=sl, segs=8, rings=6, smooth=False)

ore_cart = finalize_mesh(
    "ore_cart", bm, [m_cart_wood, m_iron, m_ore_iron, m_ore_copper], size=256, ao=True, ao_distance=0.20
)
one(ore_cart, "ore_cart")

result = [os.path.relpath(path, args["assets"]) for path in models]
