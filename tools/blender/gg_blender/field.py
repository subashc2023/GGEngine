# SPDX-License-Identifier: GPL-3.0-or-later
"""Periodic noise: fields that repeat every tile, in numpy and in shader nodes.

A field that repeats with the tile makes edges that meet their neighbours' without a seam, so
pieces of a tile set can sit in any order.

- `fbm` is a numpy grid made periodic by its spectrum: only whole waves per period are summed.
  Sample it on whole steps of the period from 0, or a mesh built on it won't repeat although the
  field does.
- `torus` feeds a 4D Noise or Voronoi node from a point's x and y wrapped onto a flat torus, so a
  material repeats every period in x and y. Its radius is period / 2π, so features keep their
  size in metres.
"""

import math

import numpy as np


def fbm(n, seed=0, beta=2.0, lowest=1, highest=None):
    """An `n`×`n` periodic field of fractal noise, from −1 to 1, rows y and columns x.

    Waves of `lowest` to `highest` (n / 4 by default) cycles a period are summed, each with
    amplitude 1 / f^(beta / 2), so its power falls as 1 / f^beta: 2 is rolling, 3 smooth.
    """
    highest = highest or max(lowest, n // 4)
    rng = np.random.default_rng(seed)
    fx = np.fft.fftfreq(n, 1.0 / n)
    fy = np.fft.fftfreq(n, 1.0 / n)
    f = np.hypot(fx[None, :], fy[:, None])
    band = (f >= lowest) & (f <= highest)
    amplitude = np.where(band, np.power(np.maximum(f, 1.0), -beta / 2.0), 0.0)
    phase = rng.uniform(0.0, 2.0 * math.pi, (n, n))
    spectrum = amplitude * np.exp(1j * phase)
    field = np.fft.ifft2(spectrum).real
    peak = np.abs(field).max()
    return field / peak if peak > 0 else field


def sample(field, x, y):
    """`field` read bilinearly at `x` and `y`, in periods, wrapping: any arrays of one shape."""
    n = field.shape[0]
    x = np.asarray(x, dtype=np.float64) * n
    y = np.asarray(y, dtype=np.float64) * n
    x0 = np.floor(x).astype(np.int64)
    y0 = np.floor(y).astype(np.int64)
    tx = x - x0
    ty = y - y0
    x0 %= n
    y0 %= n
    x1 = (x0 + 1) % n
    y1 = (y0 + 1) % n
    low = field[y0, x0] * (1 - tx) + field[y0, x1] * tx
    high = field[y1, x0] * (1 - tx) + field[y1, x1] * tx
    return low * (1 - ty) + high * ty


def torus(tree, period=1.0, height=0.0):
    """Sockets for a 4D Noise or Voronoi node of `tree` that repeat every `period` metres in x, y.

    Returns `(vector, w)`: link them to the node's Vector and W, with its dimensions set to 4D.
    They read the object's coordinates. `height` adds z into W, times that factor, so walls vary
    up their height and stay periodic across.
    """
    nodes, links = tree.nodes, tree.links
    coords = nodes.new("ShaderNodeTexCoord")
    split = nodes.new("ShaderNodeSeparateXYZ")
    links.new(coords.outputs["Object"], split.inputs["Vector"])
    radius = period / (2.0 * math.pi)

    def angle(axis):
        node = nodes.new("ShaderNodeMath")
        node.operation = "MULTIPLY"
        links.new(split.outputs[axis], node.inputs[0])
        node.inputs[1].default_value = 2.0 * math.pi / period
        return node.outputs["Value"]

    def trig(operation, of):
        node = nodes.new("ShaderNodeMath")
        node.operation = operation
        links.new(of, node.inputs[0])
        scaled = nodes.new("ShaderNodeMath")
        scaled.operation = "MULTIPLY"
        links.new(node.outputs["Value"], scaled.inputs[0])
        scaled.inputs[1].default_value = radius
        return scaled.outputs["Value"]

    u, v = angle("X"), angle("Y")
    vector = nodes.new("ShaderNodeCombineXYZ")
    links.new(trig("COSINE", u), vector.inputs["X"])
    links.new(trig("SINE", u), vector.inputs["Y"])
    links.new(trig("COSINE", v), vector.inputs["Z"])
    w = trig("SINE", v)
    if height:
        lift = nodes.new("ShaderNodeMath")
        lift.operation = "MULTIPLY_ADD"
        links.new(split.outputs["Z"], lift.inputs[0])
        lift.inputs[1].default_value = height
        links.new(w, lift.inputs[2])
        w = lift.outputs["Value"]
    return vector.outputs["Vector"], w
