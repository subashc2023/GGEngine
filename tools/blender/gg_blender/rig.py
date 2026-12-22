# SPDX-License-Identifier: GPL-3.0-or-later
"""Rigs and clips: a model's bones, what they move, and the poses that make it run, jump and blink.

    bones = {"body": ((0, 0, 0.3), (0, 0, 0.9)), "arm.l": ((0.3, 0, 0.7), (0.5, 0, 0.5), "body")}
    rig = gg.rig("hero", bones)
    gg.bind(body, rig, "body")
    gg.clip(rig, "run", 0.6, [(0.0, {"arm.l": gg.pose(turn=(40, 0, 0))}), (0.5, {...})])
    gg.export_glb([rig, body, arm], path)

`gg art bake` draws every clip as a sheet's frames, which a game plays by name. Turns and moves are
along the model's own axes, never a bone's: x is the model's left, y its back, z up, its front -Y.
So a leg of a model running toward its front swings about x.
"""

import math

import bpy
import numpy as np
from mathutils import Euler, Matrix, Vector

# What the exporter samples clips at, in frames a second. The baker takes its own from them.
RATE = 30


def rig(name, bones):
    """An armature of `bones`: each name's `(head, tail)` or `(head, tail, parent)`, in metres.

    A bone turns about its head. A child follows its parent; name parents before their children.
    """
    data = bpy.data.armatures.new(name)
    ob = bpy.data.objects.new(name, data)
    scene = bpy.context.scene
    scene.collection.objects.link(ob)
    scene.render.fps = RATE
    layer = bpy.context.view_layer
    layer.update()
    active = layer.objects.active
    layer.objects.active = ob
    bpy.ops.object.mode_set(mode="EDIT")
    try:
        for bone_name, (head, tail, *parent) in bones.items():
            bone = data.edit_bones.new(bone_name)
            bone.head, bone.tail = head, tail
            if bone.length < 1e-4:
                raise ValueError(f"bone {bone_name!r} has no length, so Blender would drop it")
            if parent:
                if parent[0] not in data.edit_bones:
                    raise KeyError(f"bone {bone_name!r}'s parent {parent[0]!r} isn't above it")
                bone.parent = data.edit_bones[parent[0]]
    finally:
        bpy.ops.object.mode_set(mode="OBJECT")
        layer.objects.active = active
    for bone in ob.pose.bones:
        bone.rotation_mode = "QUATERNION"
    return ob


def bind(ob, rig, bone=None, soft=0.12):
    """Has `rig` move `ob`: whole by `bone`, or, without one, each vertex by the bones nearest it.

    `soft` is how far in metres, past the nearest bone, others still pull a vertex, so a tail or a
    cloak bends smoothly. Bind heads, boots and hats whole.
    """
    names = [bone] if bone else [b.name for b in rig.data.bones]
    missing = [n for n in names if n not in rig.data.bones]
    if missing:
        raise KeyError(f"{rig.name!r} has no bone {missing[0]!r}; it has {[b.name for b in rig.data.bones]}")
    groups = [ob.vertex_groups.new(name=n) for n in names]
    count = len(ob.data.vertices)
    if bone:
        groups[0].add(range(count), 1.0, "REPLACE")
    else:
        at = np.empty(count * 3)
        ob.data.vertices.foreach_get("co", at)
        at = at.reshape(-1, 3)
        away = np.stack([_from(at, rig.data.bones[n]) for n in names], axis=1)
        pull = np.clip(1 - (away - away.min(axis=1, keepdims=True)) / max(soft, 1e-6), 0, 1) ** 2
        # glTF holds four bones a vertex.
        least = np.sort(pull, axis=1)[:, -min(4, pull.shape[1])][:, None]
        pull = np.where(pull >= least, pull, 0)
        pull /= pull.sum(axis=1, keepdims=True)
        for group, weights in zip(groups, pull.T):
            for vertex in np.nonzero(weights > 1e-4)[0]:
                group.add([int(vertex)], float(weights[vertex]), "REPLACE")
    ob.parent = rig
    modifier = ob.modifiers.new("rig", "ARMATURE")
    modifier.object = rig
    return ob


def _from(points, bone):
    """How far each of `points` is from `bone`."""
    head, tail = np.array(bone.head_local), np.array(bone.tail_local)
    along = tail - head
    t = np.clip((points - head) @ along / (along @ along), 0, 1)[:, None]
    return np.linalg.norm(points - head - along * t, axis=1)


def pose(turn=(0, 0, 0), move=(0, 0, 0), stretch=1.0, scale=1.0):
    """How a bone stands: turned `turn` degrees about the model's x, then y, then z, and moved `move`
    metres, both from its parent. `stretch` lengthens it and thins it to keep its volume, for squash
    and stretch. `scale` sizes it: near 0 hides what it moves."""
    return {"turn": turn, "move": move, "stretch": stretch, "scale": scale}


def clip(rig, name, seconds, poses, loop=True, ease=True):
    """A clip of `rig` named `name`, `seconds` long: `poses` is `(when, {bone: gg.pose(...)})` pairs,
    `when` from 0 to 1 through it. Its length is taken to the nearest 1/30 s.

    A `loop` ends on its first pose, so leave that out. Bones a pose doesn't name go straight between
    the poses that do, and stand at rest if none does. Motion eases through poses, or goes at one
    speed between them without `ease`.
    """
    poses = sorted(poses, key=lambda pair: pair[0])
    if not poses:
        raise ValueError(f"clip {name!r} has no poses")
    if poses[0][0] > 0:
        poses.insert(0, (0.0, poses[0][1]))
    if loop:
        poses = [pair for pair in poses if pair[0] < 1] + [(1.0, poses[0][1])]
    known = {bone.name for bone in rig.pose.bones}
    for _, bones in poses:
        for bone in bones:
            if bone not in known:
                raise KeyError(f"clip {name!r} poses {bone!r}, which {rig.name!r} lacks: it has {sorted(known)}")
    rig.animation_data_create()
    action = bpy.data.actions.new(name)
    action.use_fake_user = True
    rig.animation_data.action = action
    # Whole frames, so a loop's last sample is its first pose.
    last = max(1, round(seconds * RATE))
    for bone in rig.pose.bones:
        rest = bone.bone.matrix_local.to_3x3()
        keys = [(when, bones[bone.name]) for when, bones in poses if bone.name in bones]
        if not keys:
            keys = [(0.0, pose())]
        if keys[0][0] > 0:
            keys.insert(0, (0.0, keys[0][1]))
        if keys[-1][0] < 1:
            keys.append((1.0, keys[0][1] if loop else keys[-1][1]))
        before = None
        for when, held in keys:
            turn = Euler([math.radians(d) for d in held["turn"]]).to_matrix()
            # From the model's axes to the bone's own.
            turned = (rest.inverted() @ turn @ rest).to_quaternion()
            if before is not None and turned.dot(before) < 0:
                turned.negate()
            before = turned
            long, size = held["stretch"], max(held["scale"], 1e-3)
            thin = 1 / math.sqrt(max(long, 1e-3))
            bone.rotation_quaternion = turned
            bone.location = rest.inverted() @ Vector(held["move"])
            bone.scale = (thin * size, long * size, thin * size)
            frame = when * last
            for channel in ("rotation_quaternion", "location", "scale"):
                bone.keyframe_insert(channel, frame=frame)
    for curve in _curves(action):
        for key in curve.keyframe_points:
            key.interpolation = "BEZIER" if ease else "LINEAR"
            key.handle_left_type = key.handle_right_type = "AUTO_CLAMPED"
        if loop and ease:
            # Its ends meet at one speed, so a run doesn't hitch as it comes round.
            curve.modifiers.new("CYCLES")
        curve.update()
    action.frame_range = (0, last)
    rig.animation_data.action = None
    for bone in rig.pose.bones:
        bone.matrix_basis = Matrix.Identity(4)
    return action


def _curves(action):
    """An action's curves, which Blender 5 keeps in its layers' strips."""
    for layer in action.layers:
        for strip in layer.strips:
            for bag in strip.channelbags:
                yield from bag.fcurves
