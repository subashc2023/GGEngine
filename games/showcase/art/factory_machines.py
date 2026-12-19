# SPDX-License-Identifier: GPL-3.0-or-later
"""The factory scene's industrial machines and collector hopper (`factory_machines.art`).

Cells in `factory_machines.art`'s order (4 columns x 1 row, ortho 64 px/m, Frame::Pivot):
  0: Miner       (1.2 x 1.2 m) — yellow-and-gunmetal rotary drill rig with +X output chute
  1: Smelter     (1.4 x 1.4 m) — cast-iron blast furnace with molten orange crucible & twin stacks
  2: Generator   (1.7 x 1.2 m) — copper-wound turbine generator with twin flywheels & cyan core
  3: Sink Hopper (1.0 x 1.0 m) — industrial steel collector chute with hazard rim & +X intake

Because `factory_machines.art` uses `frame: Pivot` with `directions: Some(1)`, each model is
exported via `gg.turned(part, 1, ...)` so it lands upright with +X right and +Y up in the sheet.
"""

import math
import os

import bmesh
import bpy
from mathutils import Matrix

out = os.path.join(args["assets"], "art", ".factory_machines")
gg.empty()
models = []


def save(parts, stem):
    """Exports `parts` turned a quarter clockwise so Frame::Pivot row 0 matches Blender XY."""
    turned = [gg.turned(p, 1, f"{p.name}_turned") for p in parts]
    models.append(gg.export_glb(turned, os.path.join(out, f"{stem}.glb")))


def mat_metal(name, color, roughness=0.38, metallic=0.50, bump_strength=0.25, seed=1):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    shift = tree.nodes.new("ShaderNodeVectorMath")
    shift.operation = "ADD"
    tree.links.new(coords.outputs["Object"], shift.inputs[0])
    shift.inputs[1].default_value = (seed * 11.7, seed * 6.3, seed * 4.1)

    grain = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(shift.outputs["Vector"], grain.inputs["Vector"])
    grain.inputs["Scale"].default_value = 12.0
    grain.inputs["Detail"].default_value = 5.0
    grain.inputs["Roughness"].default_value = 0.58

    ramp = tree.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[0].color = (*(c * 0.78 for c in color), 1.0)
    ramp.color_ramp.elements[1].position = 0.78
    ramp.color_ramp.elements[1].color = (*(min(1.0, c * 1.18) for c in color), 1.0)
    tree.links.new(grain.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
    bsdf.inputs["Roughness"].default_value = roughness
    bsdf.inputs["Metallic"].default_value = metallic

    if bump_strength > 0.0:
        bump = tree.nodes.new("ShaderNodeBump")
        bump.inputs["Strength"].default_value = bump_strength
        bump.inputs["Distance"].default_value = 0.01
        tree.links.new(grain.outputs["Fac"], bump.inputs["Height"])
        tree.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    return mat


def mat_molten(name, seed=91):
    """Incandescent swirling molten orange metal for the smelter crucible (catches bloom/light)."""
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    tree = mat.node_tree
    bsdf = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    coords = tree.nodes.new("ShaderNodeTexCoord")
    noise = tree.nodes.new("ShaderNodeTexNoise")
    tree.links.new(coords.outputs["Object"], noise.inputs["Vector"])
    noise.inputs["Scale"].default_value = 7.5
    noise.inputs["Detail"].default_value = 4.0
    noise.inputs["Distortion"].default_value = 1.2

    ramp = tree.nodes.new("ShaderNodeValToRGB")
    elems = ramp.color_ramp.elements
    elems[0].position = 0.22
    elems[0].color = (0.95, 0.20, 0.02, 1.0)
    mid = elems.new(0.55)
    mid.color = (1.0, 0.48, 0.06, 1.0)
    elems[2].position = 0.82
    elems[2].color = (1.0, 0.80, 0.22, 1.0)
    tree.links.new(noise.outputs["Fac"], ramp.inputs["Fac"])
    tree.links.new(ramp.outputs["Color"], bsdf.inputs["Base Color"])
    bsdf.inputs["Roughness"].default_value = 0.22
    bsdf.inputs["Metallic"].default_value = 0.05

    bump = tree.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.35
    bump.inputs["Distance"].default_value = 0.015
    tree.links.new(noise.outputs["Fac"], bump.inputs["Height"])
    tree.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    return mat


def mat_plain(name, color, roughness=0.25, metallic=0.05):
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    bsdf = next(n for n in mat.node_tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = (*color, 1.0)
    bsdf.inputs["Roughness"].default_value = roughness
    bsdf.inputs["Metallic"].default_value = metallic
    return mat


def add_box(bm, x0, y0, z0, x1, y1, z1, slot):
    mid = ((x0 + x1) * 0.5, (y0 + y1) * 0.5, (z0 + z1) * 0.5)
    sz = (x1 - x0, y1 - y0, z1 - z0)
    made = bmesh.ops.create_cube(
        bm, size=1.0, matrix=Matrix.Translation(mid) @ Matrix.Diagonal((*sz, 1.0))
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_bevel_slab(bm, x0, y0, x1, y1, z0, z1, bevel, slot):
    bot = [
        bm.verts.new((x0, y0, z0)),
        bm.verts.new((x1, y0, z0)),
        bm.verts.new((x1, y1, z0)),
        bm.verts.new((x0, y1, z0)),
    ]
    mid_z = max(z0 + 0.005, z1 - bevel)
    mid = [
        bm.verts.new((x0, y0, mid_z)),
        bm.verts.new((x1, y0, mid_z)),
        bm.verts.new((x1, y1, mid_z)),
        bm.verts.new((x0, y1, mid_z)),
    ]
    top = [
        bm.verts.new((x0 + bevel, y0 + bevel, z1)),
        bm.verts.new((x1 - bevel, y0 + bevel, z1)),
        bm.verts.new((x1 - bevel, y1 - bevel, z1)),
        bm.verts.new((x0 + bevel, y1 - bevel, z1)),
    ]
    faces = [bm.faces.new(list(reversed(bot))), bm.faces.new(top)]
    for k in range(4):
        j = (k + 1) % 4
        faces.append(bm.faces.new((bot[k], bot[j], mid[j], mid[k])))
        faces.append(bm.faces.new((mid[k], mid[j], top[j], top[k])))
    for f in faces:
        f.material_index = slot


def add_cyl(bm, x, y, z0, z1, r1, r2, slot, segs=12, axis="Z"):
    if axis == "Z":
        mat = Matrix.Translation((x, y, (z0 + z1) * 0.5))
        depth = z1 - z0
    elif axis == "X":
        mat = Matrix.Translation(((z0 + z1) * 0.5, x, y)) @ Matrix.Rotation(math.pi * 0.5, 4, "Y")
        depth = z1 - z0
    else:
        mat = Matrix.Translation((x, (z0 + z1) * 0.5, y)) @ Matrix.Rotation(math.pi * 0.5, 4, "X")
        depth = z1 - z0
    made = bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=segs,
        radius1=r1,
        radius2=r2,
        depth=depth,
        matrix=mat,
    )
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def add_rot_box(bm, cx, cy, cz, sx, sy, sz, angle_z, slot):
    mat = (
        Matrix.Translation((cx, cy, cz))
        @ Matrix.Rotation(angle_z, 4, "Z")
        @ Matrix.Diagonal((sx, sy, sz, 1.0))
    )
    made = bmesh.ops.create_cube(bm, size=1.0, matrix=mat)
    for f in {f for v in made["verts"] for f in v.link_faces}:
        f.material_index = slot


def build_machine(name, materials, builder, size=512):
    mesh = bpy.data.meshes.new(name)
    ob = bpy.data.objects.new(name, mesh)
    for m in materials:
        mesh.materials.append(m)
    bm = bmesh.new()
    try:
        builder(bm)
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces[:])
        for v in bm.verts:
            v.co = [round(c, 4) for c in v.co]
        bm.to_mesh(mesh)
    finally:
        bm.free()
    gg.kit._merge(ob)
    gg.finish(ob, name, size=size, ao=True, samples=16)
    return ob


# Shared factory machine materials.
gunmetal = mat_metal("fm_gunmetal", (0.14, 0.16, 0.19), roughness=0.44, metallic=0.48, seed=1)
cast_iron = mat_metal("fm_cast_iron", (0.11, 0.115, 0.13), roughness=0.52, metallic=0.42, bump_strength=0.40, seed=2)
steel_mid = mat_metal("fm_steel_mid", (0.38, 0.41, 0.46), roughness=0.34, metallic=0.56, seed=3)
steel_bright = mat_metal("fm_steel_bright", (0.68, 0.72, 0.78), roughness=0.26, metallic=0.62, seed=4)
ind_yellow = mat_metal("fm_ind_yellow", (0.90, 0.62, 0.05), roughness=0.38, metallic=0.22, seed=5)
hazard_dark = mat_metal("fm_hazard_dark", (0.045, 0.05, 0.058), roughness=0.55, metallic=0.18, seed=6)
copper = mat_metal("fm_copper", (0.82, 0.36, 0.13), roughness=0.28, metallic=0.62, seed=7)
bronze = mat_metal("fm_bronze", (0.52, 0.34, 0.14), roughness=0.36, metallic=0.52, seed=8)
pit_dark = mat_plain("fm_pit_dark", (0.028, 0.03, 0.036), roughness=0.88, metallic=0.08)
ao_skirt = mat_plain("fm_ao_skirt", (0.016, 0.018, 0.024), roughness=0.96, metallic=0.0)
molten = mat_molten("fm_molten", seed=9)
cyan_core = mat_plain("fm_cyan_core", (0.28, 0.90, 1.0), roughness=0.18, metallic=0.04)
green_lamp = mat_plain("fm_green_lamp", (0.16, 0.90, 0.36), roughness=0.16, metallic=0.02)
ceramic = mat_plain("fm_ceramic", (0.78, 0.80, 0.84), roughness=0.24, metallic=0.05)

# ---------------------------------------------------------------------------
# Cell 0: Miner (1.2 x 1.2 m) — yellow & gunmetal rotary drill rig, output +X
# ---------------------------------------------------------------------------
# Slots: 0 gunmetal, 1 steel_mid, 2 steel_bright, 3 ind_yellow, 4 hazard_dark, 5 copper, 6 pit_dark
def make_miner(bm):
    # Subtle darkened contact-AO halo border grounding the machine base to the floor.
    add_bevel_slab(bm, -0.63, -0.63, 0.59, 0.63, 0.0, 0.028, 0.018, 7)
    # Heavy bolted gunmetal base skid (1.16 x 1.16 m).
    add_bevel_slab(bm, -0.58, -0.58, 0.54, 0.58, 0.0, 0.14, 0.028, 0)
    # Four corner yellow stabilizer feet + dark bumper stripes.
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            x0, x1 = sorted((sx * 0.58, sx * 0.36))
            y0, y1 = sorted((sy * 0.58, sy * 0.36))
            add_bevel_slab(bm, x0, y0, x1, y1, 0.12, 0.24, 0.02, 3)
            add_cyl(bm, sx * 0.47, sy * 0.47, 0.22, 0.27, 0.038, 0.028, 4, segs=6)

    # Dark recessed central bore pit.
    add_cyl(bm, 0.02, 0.0, 0.12, 0.17, 0.36, 0.34, 6, segs=16)
    # Protective steel bore collar ring (built from 8 overlapping arc segments).
    for k in range(8):
        ang = k * math.pi / 4.0
        cx = 0.02 + 0.33 * math.cos(ang)
        cy = 0.33 * math.sin(ang)
        add_rot_box(bm, cx, cy, 0.22, 0.08, 0.27, 0.14, ang, 1)

    # Chunky 6-bladed fluted steel rotary auger drill head in center!
    add_cyl(bm, 0.02, 0.0, 0.16, 0.44, 0.12, 0.08, 2, segs=12)
    add_cyl(bm, 0.02, 0.0, 0.42, 0.50, 0.09, 0.04, 5, segs=10)
    for k in range(6):
        ang = k * math.pi / 3.0 + 0.2
        cx = 0.02 + 0.16 * math.cos(ang)
        cy = 0.16 * math.sin(ang)
        add_rot_box(bm, cx, cy, 0.31, 0.22, 0.065, 0.16, ang + 0.35, 2)

    # Heavy yellow safety roll-cage gantry spanning top and bottom of drill pit.
    add_bevel_slab(bm, -0.34, 0.33, 0.36, 0.48, 0.14, 0.44, 0.025, 3)
    add_bevel_slab(bm, -0.34, -0.48, 0.36, -0.33, 0.14, 0.44, 0.025, 3)
    # Crossbar overhead yoke clamping the drill drive shaft.
    add_bevel_slab(bm, -0.10, -0.44, 0.14, 0.44, 0.40, 0.50, 0.020, 3)
    add_cyl(bm, 0.02, 0.0, 0.46, 0.55, 0.135, 0.11, 0, segs=12)
    add_cyl(bm, 0.02, 0.0, 0.53, 0.58, 0.065, 0.045, 5, segs=8)

    # Rear electric drive motor housing (-X side) with cooling fins.
    add_bevel_slab(bm, -0.55, -0.30, -0.28, 0.30, 0.12, 0.40, 0.03, 0)
    for sy in (-0.22, -0.11, 0.0, 0.11, 0.22):
        add_bevel_slab(bm, -0.53, sy - 0.025, -0.30, sy + 0.025, 0.38, 0.45, 0.008, 1)
    add_cyl(bm, -0.42, 0.22, 0.40, 0.49, 0.055, 0.045, 5, segs=8)

    # Output ore discharge hopper chute on +X feeding the conveyor belt!
    add_bevel_slab(bm, 0.34, -0.24, 0.60, 0.24, 0.10, 0.24, 0.02, 1)
    add_bevel_slab(bm, 0.34, -0.24, 0.60, -0.16, 0.22, 0.36, 0.016, 3)
    add_bevel_slab(bm, 0.34, 0.16, 0.60, 0.24, 0.22, 0.36, 0.016, 3)
    # Ore chunks peeking out of the chute.
    add_cyl(bm, 0.47, -0.04, 0.22, 0.31, 0.065, 0.04, 5, segs=6)
    add_cyl(bm, 0.52, 0.06, 0.22, 0.29, 0.055, 0.03, 5, segs=6)


miner = build_machine(
    "miner",
    [gunmetal, steel_mid, steel_bright, ind_yellow, hazard_dark, copper, pit_dark, ao_skirt],
    make_miner,
    size=512,
)
save([miner], "miner")

# ---------------------------------------------------------------------------
# Cell 1: Smelter (1.4 x 1.4 m) — cast-iron blast furnace with molten crucible
# ---------------------------------------------------------------------------
# Slots: 0 cast_iron, 1 steel_mid, 2 bronze, 3 copper, 4 molten, 5 pit_dark, 6 steel_bright
def make_smelter(bm):
    # Subtle darkened contact-AO halo border grounding the blast furnace.
    add_bevel_slab(bm, -0.71, -0.71, 0.71, 0.71, 0.0, 0.028, 0.020, 7)
    # Heavy cast-iron plinth & furnace body (1.36 x 1.36 m).
    add_bevel_slab(bm, -0.66, -0.66, 0.66, 0.66, 0.0, 0.18, 0.035, 0)
    add_bevel_slab(bm, -0.58, -0.58, 0.58, 0.58, 0.16, 0.38, 0.045, 0)
    # Heavy oxidized bronze corner armor brackets & rivets.
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            x0, x1 = sorted((sx * 0.64, sx * 0.44))
            y0, y1 = sorted((sy * 0.64, sy * 0.44))
            add_bevel_slab(bm, x0, y0, x1, y1, 0.14, 0.28, 0.02, 2)

    # Central glowing incandescent molten orange crucible!
    add_cyl(bm, 0.0, -0.02, 0.28, 0.43, 0.42, 0.38, 2, segs=16)
    add_cyl(bm, 0.0, -0.02, 0.36, 0.45, 0.33, 0.32, 4, segs=16)
    # Protective cast-iron crucible grate bars across molten pool.
    for sy in (-0.16, 0.0, 0.16):
        add_bevel_slab(bm, -0.35, -0.02 + sy - 0.026, 0.35, -0.02 + sy + 0.026, 0.43, 0.49, 0.008, 0)
    add_bevel_slab(bm, -0.03, -0.36, 0.03, 0.32, 0.43, 0.50, 0.010, 1)

    # Twin tall cylindrical exhaust smokestacks at upper-left & upper-right (+Y).
    for sx in (-0.43, 0.43):
        add_cyl(bm, sx, 0.43, 0.34, 0.52, 0.18, 0.16, 1, segs=14)
        add_cyl(bm, sx, 0.43, 0.50, 0.58, 0.19, 0.18, 3, segs=14)
        add_cyl(bm, sx, 0.43, 0.56, 0.63, 0.15, 0.14, 0, segs=14)
        add_cyl(bm, sx, 0.43, 0.61, 0.65, 0.095, 0.095, 5, segs=12)

    # Slotted heat-vent louver bay along lower front (-Y) glowing warm orange inside!
    add_bevel_slab(bm, -0.36, -0.62, 0.36, -0.44, 0.26, 0.39, 0.015, 4)
    for sx in (-0.28, -0.14, 0.0, 0.14, 0.28):
        add_bevel_slab(bm, sx - 0.032, -0.63, sx + 0.032, -0.43, 0.36, 0.44, 0.008, 0)

    # Ore intake chute (-X) & forged-plate output chute (+X) aligned with Lines A and B.
    add_bevel_slab(bm, -0.70, -0.22, -0.48, 0.22, 0.10, 0.28, 0.02, 1)
    add_bevel_slab(bm, -0.70, -0.22, -0.48, -0.15, 0.26, 0.37, 0.012, 2)
    add_bevel_slab(bm, -0.70, 0.15, -0.48, 0.22, 0.26, 0.37, 0.012, 2)

    add_bevel_slab(bm, 0.48, -0.22, 0.70, 0.22, 0.10, 0.28, 0.02, 1)
    add_bevel_slab(bm, 0.48, -0.22, 0.70, -0.15, 0.26, 0.37, 0.012, 6)
    add_bevel_slab(bm, 0.48, 0.15, 0.70, 0.22, 0.26, 0.37, 0.012, 6)


smelter = build_machine(
    "smelter",
    [cast_iron, steel_mid, bronze, copper, molten, pit_dark, steel_bright, ao_skirt],
    make_smelter,
    size=512,
)
save([smelter], "smelter")

# ---------------------------------------------------------------------------
# Cell 2: Generator (1.7 x 1.2 m) — copper-wound turbine generator & cyan core
# ---------------------------------------------------------------------------
# Slots: 0 gunmetal, 1 steel_mid, 2 steel_bright, 3 copper, 4 cyan_core, 5 ind_yellow, 6 ceramic, 7 hazard_dark
def make_generator(bm):
    # Subtle darkened contact-AO halo border grounding the turbine bedplate.
    add_bevel_slab(bm, -0.88, -0.63, 0.88, 0.63, 0.0, 0.028, 0.020, 8)
    # Heavy reinforced rectangular bedplate (1.66 x 1.16 m).
    add_bevel_slab(bm, -0.83, -0.58, 0.83, 0.58, 0.0, 0.14, 0.03, 0)
    # Corner yellow-black hazard bumper mounts.
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            x0, x1 = sorted((sx * 0.83, sx * 0.66))
            y0, y1 = sorted((sy * 0.58, sy * 0.42))
            add_bevel_slab(bm, x0, y0, x1, y1, 0.12, 0.22, 0.015, 5)

    # Twin ribbed flywheel turbine drums at x = -0.48 and +0.48 (axes along Y).
    for sx in (-0.48, 0.48):
        # Outer dark steel turbine drum cradle.
        add_bevel_slab(bm, sx - 0.26, -0.46, sx + 0.26, 0.46, 0.12, 0.28, 0.025, 1)
        # Copper-wound cylindrical stator core along Y.
        add_cyl(bm, sx, 0.28, -0.40, 0.40, 0.21, 0.21, 3, segs=14, axis="Y")
        # 5 heavy dark-steel cooling fins slicing across each turbine drum.
        for fy in (-0.34, -0.17, 0.0, 0.17, 0.34):
            add_bevel_slab(bm, sx - 0.25, fy - 0.032, sx + 0.25, fy + 0.032, 0.22, 0.51, 0.012, 0)
        # End-cap bearing hubs.
        for ey in (-0.44, 0.44):
            add_cyl(bm, sx, ey, 0.24, 0.42, 0.09, 0.07, 2, segs=10)

    # Central glowing cyan induction coil core!
    add_bevel_slab(bm, -0.22, -0.34, 0.22, 0.34, 0.12, 0.36, 0.025, 1)
    add_bevel_slab(bm, -0.16, -0.26, 0.16, 0.26, 0.34, 0.47, 0.035, 4)
    # Twin copper busbars linking the turbine drums into the cyan core.
    for sy in (-0.16, 0.16):
        add_bevel_slab(bm, -0.36, sy - 0.035, 0.36, sy + 0.035, 0.44, 0.53, 0.012, 3)
    # Central steel containment arch strap.
    add_bevel_slab(bm, -0.055, -0.33, 0.055, 0.33, 0.45, 0.56, 0.014, 2)

    # High-voltage terminal box & twin ceramic-copper insulator taps on +Y side.
    add_bevel_slab(bm, -0.24, 0.38, 0.24, 0.56, 0.12, 0.36, 0.018, 7)
    for tx in (-0.12, 0.12):
        add_cyl(bm, tx, 0.47, 0.34, 0.45, 0.068, 0.058, 6, segs=10)
        add_cyl(bm, tx, 0.47, 0.44, 0.52, 0.040, 0.030, 3, segs=8)


generator = build_machine(
    "generator",
    [gunmetal, steel_mid, steel_bright, copper, cyan_core, ind_yellow, ceramic, hazard_dark, ao_skirt],
    make_generator,
    size=512,
)
save([generator], "generator")

# ---------------------------------------------------------------------------
# Cell 3: Sink Hopper (1.0 x 1.0 m) — industrial collector chute, intake +X
# ---------------------------------------------------------------------------
# Slots: 0 gunmetal, 1 steel_mid, 2 steel_bright, 3 ind_yellow, 4 hazard_dark, 5 pit_dark, 6 green_lamp
def make_sink_hopper(bm):
    # Subtle darkened contact-AO halo border grounding the collector hopper.
    add_bevel_slab(bm, -0.53, -0.53, 0.51, 0.53, 0.0, 0.025, 0.016, 7)
    # Heavy bolted steel outer collector casing (0.96 x 0.96 m).
    add_bevel_slab(bm, -0.48, -0.48, 0.46, 0.48, 0.0, 0.14, 0.025, 0)
    # Recessed dark collection sorting pit inside hopper.
    add_box(bm, -0.34, -0.34, 0.08, 0.38, 0.34, 0.15, 5)
    # Gleaming steel funnel guide vanes inside the hopper pit.
    for sy in (-0.14, 0.0, 0.14):
        add_bevel_slab(bm, -0.28, sy - 0.022, 0.32, sy + 0.022, 0.13, 0.19, 0.006, 2)
    # Tapered inner hopper walls on -X, -Y, +Y leaving +X wide open for Line D!
    add_bevel_slab(bm, -0.46, -0.46, -0.26, 0.46, 0.12, 0.36, 0.035, 1)
    add_bevel_slab(bm, -0.46, -0.46, 0.46, -0.26, 0.12, 0.36, 0.035, 1)
    add_bevel_slab(bm, -0.46, 0.26, 0.46, 0.46, 0.12, 0.36, 0.035, 1)
    # Bold yellow-black hazard rim segments along top perimeter!
    # Back (-X) wall stripes
    for i, sy in enumerate((-0.34, -0.17, 0.0, 0.17, 0.34)):
        add_bevel_slab(bm, -0.45, sy - 0.085, -0.31, sy + 0.085, 0.34, 0.43, 0.012, 3 if i % 2 == 0 else 4)
    # Top (+Y) & bottom (-Y) wall stripes
    for sign in (-1.0, 1.0):
        yc = sign * 0.38
        for i, sx in enumerate((-0.24, -0.06, 0.12, 0.30)):
            add_bevel_slab(bm, sx - 0.09, yc - 0.07, sx + 0.09, yc + 0.07, 0.34, 0.43, 0.012, 3 if i % 2 == 0 else 4)
    # Flared brushed-steel intake guide lips on +X mouth receiving Line D items.
    add_bevel_slab(bm, 0.32, -0.27, 0.50, -0.19, 0.12, 0.35, 0.015, 2)
    add_bevel_slab(bm, 0.32, 0.19, 0.50, 0.27, 0.12, 0.35, 0.015, 2)
    add_bevel_slab(bm, 0.28, -0.20, 0.50, 0.20, 0.10, 0.17, 0.012, 1)
    # Active green status beacon on rear-left corner.
    add_cyl(bm, -0.38, 0.38, 0.41, 0.49, 0.055, 0.042, 6, segs=10)


sink_hopper = build_machine(
    "sink_hopper",
    [gunmetal, steel_mid, steel_bright, ind_yellow, hazard_dark, pit_dark, green_lamp, ao_skirt],
    make_sink_hopper,
    size=256,
)
save([sink_hopper], "sink_hopper")

result = [os.path.relpath(path, args["assets"]) for path in models]
