# SPDX-License-Identifier: GPL-3.0-or-later
"""glTF export, with the settings GGEngine reads."""

import os

import bpy


def export_glb(objects, path, tangents=None):
    """Writes `objects` alone to the GLB at `path`, +Y up, its images embedded as PNG.

    It writes meshes, materials, UV maps and the colors a material reads from its mesh
    (`gg.surface`), with modifiers applied; no cameras, lights or custom properties. With a rig
    (`gg.rig`) among them, it writes its bones and every clip (`gg.clip`). `tangents` writes TANGENT,
    by default where a material has a normal map: without it, a reader builds tangents of its own,
    which needn't match the bake's. Returns `path`.
    """
    objects = list(objects) if isinstance(objects, (list, tuple, set)) else [objects]
    if not objects:
        raise ValueError("export_glb requires at least one object")
    if tangents is None:
        tangents = any(_has_normal_map(ob) for ob in objects)
    rigged = any(ob.type == "ARMATURE" for ob in objects)
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    layer = bpy.context.view_layer
    for ob in objects:
        if bpy.context.scene.objects.get(ob.name) is not ob:
            bpy.context.scene.collection.objects.link(ob)
    layer.update()
    selected = [o for o in layer.objects if o.select_get()]
    active = layer.objects.active
    try:
        for o in selected:
            o.select_set(False)
        for ob in objects:
            ob.select_set(True)
        layer.objects.active = objects[0]
        bpy.ops.export_scene.gltf(
            filepath=os.path.abspath(path),
            check_existing=False,
            export_format="GLB",
            use_selection=True,
            export_yup=True,
            export_apply=True,
            export_materials="EXPORT",
            export_image_format="AUTO",
            export_texcoords=True,
            export_normals=True,
            export_tangents=tangents,
            export_vertex_color="MATERIAL",
            export_all_vertex_colors=False,
            export_attributes=False,
            export_cameras=False,
            export_lights=False,
            export_animations=rigged,
            export_animation_mode="ACTIONS",
            export_force_sampling=True,
            export_frame_range=False,
            export_anim_slide_to_zero=True,
            export_optimize_animation_size=False,
            export_skins=True,
            export_def_bones=False,
            export_rest_position_armature=True,
            export_morph=False,
            export_extras=False,
            will_save_settings=False,
        )
    finally:
        for ob in objects:
            ob.select_set(False)
        for o in selected:
            o.select_set(True)
        layer.objects.active = active
    return path


def export_set(objects, folder, stem):
    """Writes each of `objects` to `folder/<stem>_NN.glb`, `NN` its index from 00: a set's pieces.

    Returns the paths, in order.
    """
    return [
        export_glb(ob, os.path.join(folder, f"{stem}_{index:02}.glb"))
        for index, ob in enumerate(objects)
    ]


def _has_normal_map(ob):
    for slot in ob.material_slots:
        material = slot.material
        if material and material.use_nodes:
            if any(n.bl_idname == "ShaderNodeNormalMap" for n in material.node_tree.nodes):
                return True
    return False
