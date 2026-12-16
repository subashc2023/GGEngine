# SPDX-License-Identifier: GPL-3.0-or-later
"""Renders a scene file with Cycles, as a reference the engine's paths and raster are held to.

Run it in a worker::

    gg art run tools/blender/cycles_reference.py --args '{"scene": SCENE, "out": OUT,
        "bounces": 8, "batches": 16, "samples": 16384, "shadows": true, "filter": "box"}'

`scene` is a file of the format crates/gg-renderer/tests/references/cornell_box.txt describes,
with the lights cornell_box_lights.txt adds, the metals cornell_box_metal.txt adds and the plastics
cornell_box_plastic.txt adds. `bounces` is the most a path bounces, as Cycles' Max Bounces counts
them: 0 lights each point only straight from the lights. `shadows` false turns every object's
shadow-ray visibility off, so nothing casts a shadow. `filter` is `box`, a box filter a pixel
wide, as the engine's paths jitter within their pixels, or `point`, a sample at each pixel's
middle, as the raster takes one. `out` is the path the images go to, without an extension:

- OUT.pfm: each pixel's light, the mean of the batches, linear Rec. 709 RGB.
- OUT_error.pfm: the standard error of that mean, each channel's, from the batches' spread.

A PFM (Portable Float Map) holds three little-endian 32-bit floats a pixel, its bottom row first.

Each batch renders `samples` paths a pixel with a seed of its own, so the batches are
independent. The settings make Cycles a plain path tracer: no clamping, glossy filter, light
threshold, adaptive sampling or denoising, and every kind of bounce up to `bounces`. Its materials
are a Diffuse BSDF of roughness 0, Lambertian, and an Emission, or a Principled BSDF by
Multiscatter GGX, Blender's default, its Specular Tint white and its diffuse Lambertian:

- for a metal, of Metallic 1: Schlick's Fresnel of its base color;
- for a plastic, of Metallic 0, IOR 1.5 and Specular IOR Level 0.5: the dielectric Blender's glTF
  importer makes of glTF's default IOR and a specular factor of 1.

Both faces of every triangle are flat, in a black world. Its point lights have no radius and its
suns no angle: deltas, as the engine's lights are.

It sets `result` to what it rendered: Blender's version, the device, the seconds each batch took,
and each channel's mean over the image.
"""

import math
import os
import struct
import tempfile
import time

import bpy
import numpy as np
from mathutils import Matrix, Vector


def read_scene(path):
    """The scene in the file at `path`, as a dict."""
    scene = {'materials': {}, 'quads': [], 'lights': []}
    with open(path, encoding='utf-8') as file:
        for number, line in enumerate(file, 1):
            words = line.split('#', 1)[0].split()
            if not words:
                continue
            kind, rest = words[0], words[1:]
            if kind == 'size':
                scene['size'] = (int(rest[0]), int(rest[1]))
            elif kind == 'camera':
                values = [float(word) for word in rest]
                scene['camera'] = (Vector(values[0:3]), Vector(values[3:6]), values[6])
            elif kind == 'material':
                values = [float(word) for word in rest[1:]]
                scene['materials'][rest[0]] = {'reflectance': values[0:3], 'emission': values[3:6]}
            elif kind == 'metal':
                values = [float(word) for word in rest[1:]]
                scene['materials'][rest[0]] = {'metal': values[0:3], 'roughness': values[3]}
            elif kind == 'plastic':
                values = [float(word) for word in rest[1:]]
                scene['materials'][rest[0]] = {'plastic': values[0:3], 'roughness': values[3]}
            elif kind == 'quad':
                values = [float(word) for word in rest[1:]]
                corners = [Vector(values[i:i + 3]) for i in range(0, 12, 3)]
                scene['quads'].append((rest[0], corners))
            elif kind in ('point', 'sun'):
                values = [float(word) for word in rest]
                scene['lights'].append((kind.upper(), Vector(values[0:3]), values[3:6]))
            else:
                raise ValueError(f'{path}:{number}: no line starts {kind!r}')
    return scene


# From the scene's +Y up to Blender's +Z up: a quarter turn about X.
UP = Matrix.Rotation(math.pi / 2, 4, 'X')


def material_of(name, made_of):
    """The material `made_of` says, as `read_scene` reads it.

    Lambertian of its `reflectance` that gives off its `emission`, a metal of head-on color
    `metal` and `roughness`, or a plastic of base color `plastic` and `roughness`.
    """
    material = bpy.data.materials.new(name)
    if hasattr(material, 'use_nodes'):
        material.use_nodes = True
    nodes = material.node_tree.nodes
    nodes.clear()
    output = nodes.new('ShaderNodeOutputMaterial')
    links = material.node_tree.links
    if 'metal' in made_of or 'plastic' in made_of:
        metal = 'metal' in made_of
        principled = nodes.new('ShaderNodeBsdfPrincipled')
        principled.distribution = 'MULTI_GGX'
        inputs = {
            'Base Color': (*made_of['metal' if metal else 'plastic'], 1.0),
            'Metallic': 1.0 if metal else 0.0,
            'Roughness': made_of['roughness'],
            'IOR': 1.5,
            'Specular IOR Level': 0.5,
            'Specular Tint': (1.0, 1.0, 1.0, 1.0),
            'Diffuse Roughness': 0.0,
            'Subsurface Weight': 0.0,
            'Transmission Weight': 0.0,
            'Anisotropic': 0.0,
            'Coat Weight': 0.0,
            'Sheen Weight': 0.0,
            'Thin Film Thickness': 0.0,
            'Emission Strength': 0.0,
            'Alpha': 1.0,
        }
        for socket, value in inputs.items():
            principled.inputs[socket].default_value = value
        links.new(principled.outputs['BSDF'], output.inputs['Surface'])
        return material
    reflectance, emission = made_of['reflectance'], made_of['emission']
    shaders = []
    if any(channel > 0.0 for channel in reflectance) or not any(emission):
        diffuse = nodes.new('ShaderNodeBsdfDiffuse')
        diffuse.inputs['Color'].default_value = (*reflectance, 1.0)
        diffuse.inputs['Roughness'].default_value = 0.0
        shaders.append(diffuse.outputs['BSDF'])
    if any(channel > 0.0 for channel in emission):
        glow = nodes.new('ShaderNodeEmission')
        glow.inputs['Color'].default_value = (*emission, 1.0)
        glow.inputs['Strength'].default_value = 1.0
        shaders.append(glow.outputs['Emission'])
        material.cycles.emission_sampling = 'FRONT_BACK'
    if len(shaders) == 1:
        links.new(shaders[0], output.inputs['Surface'])
    else:
        added = nodes.new('ShaderNodeAddShader')
        links.new(shaders[0], added.inputs[0])
        links.new(shaders[1], added.inputs[1])
        links.new(added.outputs['Shader'], output.inputs['Surface'])
    return material


def build(read, bounces, shadows, point):
    """A new Blender scene of `read`, set to render it bouncing at most `bounces` times.

    Its objects cast shadows if `shadows`. Its pixels take a sample at their middles if `point`,
    else a box filter a pixel wide.
    """
    scene = bpy.data.scenes.new('cycles reference')
    for name, made_of in read['materials'].items():
        quads = [corners for material, corners in read['quads'] if material == name]
        if not quads:
            continue
        mesh = bpy.data.meshes.new(name)
        vertices = [tuple(corner) for corners in quads for corner in corners]
        faces = []
        for i in range(len(quads)):
            first = 4 * i
            faces.append((first, first + 1, first + 2))
            faces.append((first, first + 2, first + 3))
        mesh.from_pydata(vertices, [], faces)
        for polygon in mesh.polygons:
            polygon.use_smooth = False
        mesh.materials.append(material_of(name, made_of))
        mesh.update()
        thing = bpy.data.objects.new(name, mesh)
        thing.matrix_world = UP
        thing.cycles.shadow_terminator_geometry_offset = 0.0
        thing.cycles.shadow_terminator_offset = 0.0
        thing.visible_shadow = shadows
        scene.collection.objects.link(thing)
    for kind, where, color in read['lights']:
        strongest = max(color)
        if strongest <= 0.0:
            continue
        light = bpy.data.lights.new(kind.lower(), kind)
        light.color = [channel / strongest for channel in color]
        held = bpy.data.objects.new(kind.lower(), light)
        if kind == 'POINT':
            # A point's power is its flux: each steradian gets a 4π-th of it.
            light.energy = 4.0 * math.pi * strongest
            light.shadow_soft_size = 0.0
            if hasattr(light, 'use_soft_falloff'):
                light.use_soft_falloff = False
            held.matrix_world = UP @ Matrix.Translation(where)
        else:
            # A sun's strength is what it gives a surface facing it. It shines down its -Z.
            light.energy = strongest
            light.angle = 0.0
            way = (UP.to_3x3() @ where).normalized()
            held.matrix_world = way.to_track_quat('-Z', 'Y').to_matrix().to_4x4()
        scene.collection.objects.link(held)
    eye, toward, fov = read['camera']
    camera = bpy.data.cameras.new('camera')
    camera.sensor_fit = 'VERTICAL'
    camera.angle_y = math.radians(fov)
    camera.clip_start = 0.001
    camera.clip_end = 1000.0
    forward = (toward - eye).normalized()
    right = forward.cross(Vector((0.0, 1.0, 0.0))).normalized()
    up = right.cross(forward)
    # Blender's cameras look down their -Z, their +Y up.
    turn = Matrix((right, up, -forward)).transposed().to_4x4()
    seeing = bpy.data.objects.new('camera', camera)
    seeing.matrix_world = UP @ Matrix.Translation(eye) @ turn
    scene.collection.objects.link(seeing)
    scene.camera = seeing
    world = bpy.data.worlds.new('black')
    if hasattr(world, 'use_nodes'):
        world.use_nodes = True
    background = next(node for node in world.node_tree.nodes if node.type == 'BACKGROUND')
    background.inputs['Color'].default_value = (0.0, 0.0, 0.0, 1.0)
    background.inputs['Strength'].default_value = 0.0
    scene.world = world

    render = scene.render
    render.engine = 'CYCLES'
    render.resolution_x, render.resolution_y = read['size']
    render.resolution_percentage = 100
    render.pixel_aspect_x = render.pixel_aspect_y = 1.0
    render.film_transparent = False
    render.use_persistent_data = True
    render.image_settings.file_format = 'OPEN_EXR'
    render.image_settings.color_depth = '32'
    render.image_settings.exr_codec = 'NONE'
    scene.view_settings.view_transform = 'Standard'
    scene.view_settings.look = 'None'
    scene.view_settings.exposure = 0.0
    scene.view_settings.gamma = 1.0
    cycles = scene.cycles
    cycles.max_bounces = bounces
    cycles.diffuse_bounces = bounces
    cycles.glossy_bounces = bounces
    cycles.transmission_bounces = bounces
    cycles.volume_bounces = 0
    cycles.transparent_max_bounces = 64
    cycles.sample_clamp_direct = 0.0
    cycles.sample_clamp_indirect = 0.0
    cycles.blur_glossy = 0.0
    cycles.light_sampling_threshold = 0.0
    cycles.caustics_reflective = True
    cycles.caustics_refractive = True
    cycles.use_adaptive_sampling = False
    cycles.use_denoising = False
    cycles.use_guiding = False
    if point:
        # Cycles' box filter is a pixel wide whatever its width, so a Gaussian of the least width
        # Blender takes, its samples within 0.015 pixels of the middle.
        cycles.pixel_filter_type = 'GAUSSIAN'
        cycles.filter_width = 0.01
    else:
        cycles.pixel_filter_type = 'BOX'
        cycles.filter_width = 1.0
    cycles.film_exposure = 1.0
    cycles.use_animated_seed = False
    cycles.auto_scrambling_distance = False
    cycles.scrambling_distance = 1.0
    scene.view_layers[0].cycles.denoising_store_passes = False
    return scene


def use_gpu(scene):
    """Renders `scene` on Metal where Blender has it, else on the CPU. Returns the device's name."""
    preferences = bpy.context.preferences.addons['cycles'].preferences
    try:
        preferences.compute_device_type = 'METAL'
        preferences.get_devices()
        metal = [device for device in preferences.devices if device.type == 'METAL']
    except TypeError:
        metal = []
    for device in preferences.devices:
        device.use = device in metal
    scene.cycles.device = 'GPU' if metal else 'CPU'
    return metal[0].name if metal else 'CPU'


def write_pfm(path, pixels):
    """Writes `pixels`, rows of RGB from the bottom, as a PFM."""
    height, width, _ = pixels.shape
    with open(path, 'wb') as file:
        file.write(f'PF\n{width} {height}\n-1.0\n'.encode('ascii'))
        file.write(np.ascontiguousarray(pixels, dtype='<f4').tobytes())


def main(args):
    read = read_scene(args['scene'])
    batches = int(args.get('batches', 16))
    samples = int(args.get('samples', 16384))
    shadows = bool(args.get('shadows', True))
    filtered = args.get('filter', 'box')
    if filtered not in ('box', 'point'):
        raise ValueError(f'no filter {filtered!r}: box or point')
    scene = build(read, int(args['bounces']), shadows, filtered == 'point')
    device = use_gpu(scene)
    scene.cycles.samples = samples
    width, height = read['size']
    total = np.zeros((height, width, 3))
    squares = np.zeros((height, width, 3))
    seconds = []
    folder = tempfile.mkdtemp(prefix='cycles_reference_')
    for batch in range(batches):
        scene.cycles.seed = batch
        scene.render.filepath = os.path.join(folder, f'batch_{batch}.exr')
        started = time.monotonic()
        bpy.ops.render.render(write_still=True, scene=scene.name)
        seconds.append(round(time.monotonic() - started, 2))
        image = bpy.data.images.load(scene.render.filepath, check_existing=False)
        pixels = np.empty(width * height * 4, dtype=np.float32)
        image.pixels.foreach_get(pixels)
        bpy.data.images.remove(image)
        os.remove(scene.render.filepath)
        light = pixels.reshape(height, width, 4)[:, :, :3].astype(np.float64)
        total += light
        squares += light * light
    os.rmdir(folder)
    mean = total / batches
    spread = np.maximum(squares - batches * mean * mean, 0.0) / (batches - 1)
    error = np.sqrt(spread / batches)
    out = args['out']
    write_pfm(out + '.pfm', mean)
    write_pfm(out + '_error.pfm', error)
    space = getattr(bpy.data, 'colorspace', None)
    return {
        'blender': bpy.app.version_string,
        'device': device,
        'working_space': getattr(space, 'working_space', None),
        'paths': batches * samples,
        'shadows': shadows,
        'filter': filtered,
        'seconds': seconds,
        'mean': [round(float(channel), 6) for channel in mean.mean(axis=(0, 1))],
        'largest_error': round(float(error.max()), 6),
    }


result = main(args)
