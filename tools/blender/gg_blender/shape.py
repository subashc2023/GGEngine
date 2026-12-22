# SPDX-License-Identifier: GPL-3.0-or-later
"""Organic models from shapes that blend: characters, creatures, foliage and rounded props.

A `Shape` is a solid given by its distance function. Shapes join with `|`, cut with `-`, meet with
`&`, and melt together with `blend`. `solid` makes one a mesh, colored by a `Paint`:

    body = gg.capsule((0, 0, 0.3), (0, 0, 0.7), 0.3, 0.26).blend(gg.sphere((0.2, 0, 0.8), 0.1), 0.1)
    skin = gg.Paint("#f6e6c6").fade(0.2, 0.7, "#c99f98", flip=True).where(cheek, "#ff8a70", soft=0.04)
    ob = gg.solid("body", body, skin, gg.surface("wax", roughness=0.5))

Colors are the mesh's vertices', so nothing needs a UV map or a bake, and `gg.export_glb` writes them.
They're as fine as the mesh's `step`: give a face's parts a smaller one, or make them solids of their
own. Colors are `"#rrggbb"`, sRGB, as a look's palette holds them.
"""

import math

import bpy
import numpy as np

_AXES = {"x": 0, "y": 1, "z": 2}


def color(value):
    """`value`, `"#rrggbb"` or three linear numbers, as a linear RGB array."""
    if isinstance(value, str):
        if len(value) != 7 or value[0] != "#":
            raise ValueError(f"a color is '#rrggbb', not {value!r}")
        srgb = np.array([int(value[at : at + 2], 16) / 255 for at in (1, 3, 5)])
        return np.where(srgb <= 0.04045, srgb / 12.92, ((srgb + 0.055) / 1.055) ** 2.4)
    return np.asarray(value, dtype=np.float64)


def noise(p, scale=4.0, seed=0, octaves=3, period=None):
    """Smooth noise from -1 to 1 at points `p`, about `scale` bumps a metre, each octave half as
    strong as the last and twice as fine.

    With a `period` in metres it repeats across x and up z, for tiles and strips; `scale * period`
    is then rounded to a whole number of bumps.
    """
    x, y, z = (np.asarray(axis, dtype=np.float64) for axis in p)
    total, weight = 0.0, 0.0
    for octave in range(octaves):
        many = scale * 2**octave
        around = None
        if period:
            around = max(1, round(many * period))
            many = around / period
        share = 0.5**octave
        total = total + share * _lattice(x * many, y * many, z * many, seed + octave * 101, around)
        weight += share
    return total / weight


def _lattice(x, y, z, seed, around):
    """Value noise on whole numbers, its x and z indices wrapped after `around` of them."""
    corner = [np.floor(axis).astype(np.int64) for axis in (x, y, z)]
    part = [axis - whole for axis, whole in zip((x, y, z), corner)]
    part = [t * t * t * (t * (t * 6 - 15) + 10) for t in part]
    total = 0.0
    for i in (0, 1):
        for j in (0, 1):
            for k in (0, 1):
                across, up = corner[0] + i, corner[2] + k
                if around:
                    across, up = across % around, up % around
                value = _hash(across, corner[1] + j, up, seed)
                share = (part[0] if i else 1 - part[0]) * (part[1] if j else 1 - part[1])
                total = total + value * share * (part[2] if k else 1 - part[2])
    return total


def _hash(i, j, k, seed):
    """A number from -1 to 1 for each lattice point, the same on every machine."""
    mask = np.uint64(0xFFFFFFFFFFFFFFFF)
    value = (i * 73856093) ^ (j * 19349663) ^ (k * 83492791) ^ (seed * 2654435761)
    value = value.astype(np.uint64) & mask
    value = (value ^ (value >> np.uint64(30))) * np.uint64(0xBF58476D1CE4E5B9)
    value = (value ^ (value >> np.uint64(27))) * np.uint64(0x94D049BB133111EB)
    value = value ^ (value >> np.uint64(31))
    return (value >> np.uint64(40)).astype(np.float64) / float(1 << 24) * 2.0 - 1.0


class Shape:
    """A solid: `distance(p)` is below 0 inside, and near a distance in metres outside, for points
    `p` as three arrays that broadcast together. `low` and `high` are corners of a box that holds
    it."""

    def __init__(self, distance, low, high):
        self.distance = distance
        self.low = np.asarray(low, dtype=np.float64)
        self.high = np.asarray(high, dtype=np.float64)

    def __call__(self, p):
        return self.distance(p)

    def __or__(self, other):
        return self.blend(other, 0.0)

    def __and__(self, other):
        low, high = np.maximum(self.low, other.low), np.minimum(self.high, other.high)
        return Shape(lambda p: np.maximum(self(p), other(p)), low, high)

    def __sub__(self, other):
        return self.cut(other, 0.0)

    def blend(self, other, reach=0.05):
        """Both, melted together where they're within `reach` metres."""
        low, high = np.minimum(self.low, other.low), np.maximum(self.high, other.high)
        return Shape(lambda p: _join(self(p), other(p), reach), low - reach / 4, high + reach / 4)

    def cut(self, other, reach=0.02):
        """This without `other`, the edge rounded over `reach` metres."""
        return Shape(lambda p: -_join(-self(p), other(p), reach), self.low, self.high)

    def grown(self, by):
        """This `by` metres larger all round; below 0, smaller."""
        return Shape(lambda p: self(p) - by, self.low - max(by, 0), self.high + max(by, 0))

    def moved(self, x=0.0, y=0.0, z=0.0):
        by = np.array([x, y, z])
        distance = lambda p: self([axis - offset for axis, offset in zip(p, by)])
        return Shape(distance, self.low + by, self.high + by)

    def turned(self, axis, degrees, about=(0.0, 0.0, 0.0)):
        """This turned `degrees` counterclockwise about the line through `about` along `axis`,
        `"x"`, `"y"` or `"z"`, seen from the axis's far end."""
        u, v = [k for k in range(3) if k != _AXES[axis]]
        if axis == "y":
            u, v = v, u
        c, s = math.cos(math.radians(degrees)), math.sin(math.radians(degrees))

        def back(p):
            q = [np.asarray(value, dtype=np.float64) - about[k] for k, value in enumerate(p)]
            q[u], q[v] = q[u] * c + q[v] * s, q[v] * c - q[u] * s
            return [value + about[k] for k, value in enumerate(q)]

        corners = np.array(
            [[(self.low, self.high)[i][0], (self.low, self.high)[j][1], (self.low, self.high)[k][2]]
             for i in (0, 1) for j in (0, 1) for k in (0, 1)]
        ) - about
        turned = corners.copy()
        turned[:, u] = corners[:, u] * c - corners[:, v] * s
        turned[:, v] = corners[:, v] * c + corners[:, u] * s
        turned += about
        return Shape(lambda p: self(back(p)), turned.min(axis=0), turned.max(axis=0))

    def mirrored(self):
        """This and its mirror image across x = 0: a pair of eyes, arms or boots from one."""
        reach = np.maximum(np.abs(self.low), np.abs(self.high))[0]
        low, high = self.low.copy(), self.high.copy()
        low[0], high[0] = -reach, reach
        return Shape(lambda p: np.minimum(self(p), self([-p[0], p[1], p[2]])), low, high)

    def bumpy(self, amount=0.02, scale=6.0, seed=0, octaves=3, period=None):
        """This with its surface pushed in and out by up to `amount` metres of `noise`."""
        distance = lambda p: self(p) + amount * noise(p, scale, seed, octaves, period)
        return Shape(distance, self.low - amount, self.high + amount)


def _join(a, b, reach):
    if reach <= 0:
        return np.minimum(a, b)
    near = np.maximum(reach - np.abs(a - b), 0) / reach
    return np.minimum(a, b) - near * near * reach / 4


def sphere(at, radius):
    return ellipsoid(at, (radius, radius, radius))


def ellipsoid(at, radii):
    at, radii = np.asarray(at, float), np.asarray(radii, float)

    def distance(p):
        q = [(axis - centre) / radius for axis, centre, radius in zip(p, at, radii)]
        near = np.sqrt(q[0] ** 2 + q[1] ** 2 + q[2] ** 2)
        slope = np.sqrt(sum((part / radius) ** 2 for part, radius in zip(q, radii)))
        middle = -radii.min()
        return np.where(slope > 1e-9, near * (near - 1) / np.maximum(slope, 1e-9), middle)

    return Shape(distance, at - radii, at + radii)


def capsule(a, b, radius, end=None):
    """A rounded limb from `a` to `b`, `radius` thick at its start and `end` at its end."""
    return tube([(*a, radius), (*b, radius if end is None else end)], smooth=False)


def tube(points, smooth=True):
    """A limb through `points`, each (x, y, z, radius), curved through them if `smooth`: a tail, a
    branch, an arm."""
    points = np.asarray(points, dtype=np.float64)
    if smooth and len(points) > 2:
        points = _curve(points)
    reach = points[:, 3:4]

    def distance(p):
        nearest = None
        for a, b in zip(points, points[1:]):
            along = b[:3] - a[:3]
            length = max(float(along @ along), 1e-12)
            t = sum((axis - start) * d for axis, start, d in zip(p, a, along)) / length
            t = np.clip(t, 0, 1)
            away = sum((axis - start - t * d) ** 2 for axis, start, d in zip(p, a, along))
            here = np.sqrt(away) - (a[3] + (b[3] - a[3]) * t)
            nearest = here if nearest is None else np.minimum(nearest, here)
        return nearest

    return Shape(distance, (points[:, :3] - reach).min(axis=0), (points[:, :3] + reach).max(axis=0))


def _curve(points, steps=6):
    """`points` with `steps` along a Catmull-Rom curve between each two."""
    padded = np.vstack([2 * points[0] - points[1], points, 2 * points[-1] - points[-2]])
    along = []
    for at in range(1, len(padded) - 2):
        a, b, c, d = padded[at - 1 : at + 3]
        for t in np.arange(steps) / steps:
            along.append(
                0.5 * (2 * b + (c - a) * t + (2 * a - 5 * b + 4 * c - d) * t**2 + (3 * b - a - 3 * c + d) * t**3)
            )
    along.append(points[-1])
    along = np.array(along)
    along[:, 3] = np.maximum(along[:, 3], 1e-4)
    return along


def box(at, half, rounded=0.02):
    """A box reaching `half` (x, y, z) metres each way from `at`, its edges `rounded`."""
    at, half = np.asarray(at, float), np.asarray(half, float)
    rounded = min(rounded, float(half.min()))

    def distance(p):
        q = [np.abs(axis - centre) - side + rounded for axis, centre, side in zip(p, at, half)]
        outside = np.sqrt(sum(np.maximum(part, 0) ** 2 for part in q))
        return outside + np.minimum(np.maximum(np.maximum(q[0], q[1]), q[2]), 0) - rounded

    return Shape(distance, at - half, at + half)


def torus(at, radius, thick, axis="z"):
    """A ring `radius` round, of a tube `thick` in radius, its hole along `axis`."""
    at, along = np.asarray(at, float), _AXES[axis]

    def distance(p):
        q = [np.asarray(value) - centre for value, centre in zip(p, at)]
        across = [part for k, part in enumerate(q) if k != along]
        return np.hypot(np.hypot(*across) - radius, q[along]) - thick

    reach = np.full(3, radius + thick)
    reach[along] = thick
    return Shape(distance, at - reach, at + reach)


def lathe(profile, at=(0.0, 0.0, 0.0), rounded=0.0):
    """A closed outline turned round the vertical line through `at`: a bell, a bottle, a cap.

    `profile` is the outline's right half as (radius, height) points, in order. It closes from the
    last point back to the first.
    """
    at = np.asarray(at, float)
    points = [(float(radius), float(up)) for radius, up in profile]

    def distance(p):
        r, z = np.broadcast_arrays(np.hypot(p[0] - at[0], p[1] - at[1]), np.asarray(p[2]) - at[2])
        nearest = np.full(np.shape(r), np.inf)
        inside = np.zeros(np.shape(r), dtype=bool)
        for (ar, az), (br, bz) in zip(points, points[1:] + points[:1]):
            # A side along the axis is inside the solid, not on its surface.
            if ar > 1e-6 or br > 1e-6:
                er, ez = br - ar, bz - az
                t = np.clip(((r - ar) * er + (z - az) * ez) / max(er * er + ez * ez, 1e-12), 0, 1)
                nearest = np.minimum(nearest, np.hypot(r - ar - er * t, z - az - ez * t))
            crosses = (az > z) != (bz > z)
            inside ^= crosses & (r < (br - ar) * (z - az) / (bz - az if bz != az else 1e-12) + ar)
        return np.where(inside, -nearest, nearest) - rounded

    reach = max(radius for radius, _ in points) + rounded
    low, high = min(up for _, up in points) - rounded, max(up for _, up in points) + rounded
    return Shape(distance, at + (-reach, -reach, low), at + (reach, reach, high))


class Paint:
    """Colors over a surface: a base, then layers over it in the order they're added."""

    def __init__(self, base):
        self.base = color(base)
        self.layers = []

    def __call__(self, p, normals):
        """The colors at points `p`, three arrays, whose unit normals are `normals`, (n, 3)."""
        shown = np.broadcast_to(self.base, (len(p[0]), 3)).copy()
        for layer in self.layers:
            shown = layer(shown, p, normals)
        return np.clip(shown, 0, 1)

    def _over(self, value, share):
        paint, value = Paint(self.base), color(value)

        def layer(shown, p, normals):
            amount = np.clip(share(p, normals), 0, 1)[:, None]
            return shown + (value - shown) * amount

        paint.layers = [*self.layers, layer]
        return paint

    def fade(self, start, end, value, axis="z", flip=False):
        """Toward color `value` along `axis`, from none at `start` metres to whole at `end`; from
        whole to none with `flip`."""

        def share(p, _):
            t = _smooth((p[_AXES[axis]] - start) / (end - start))
            return 1 - t if flip else t

        return self._over(value, share)

    def where(self, shape, value, soft=0.01, amount=1.0):
        """`value` inside `shape`, its edge `soft` metres wide: a cheek, a stripe, an eye."""
        return self._over(value, lambda p, _: amount * _smooth(0.5 - shape(p) / max(soft, 1e-6)))

    def facing(self, value, x=0.0, y=0.0, z=1.0, start=0.3, end=0.8, amount=1.0):
        """`value` where the surface faces along (x, y, z), up by default: moss, snow, dust."""
        way = np.array([x, y, z]) / math.sqrt(x * x + y * y + z * z)
        turn = lambda normals: _smooth((normals @ way - start) / (end - start))
        return self._over(value, lambda _, normals: amount * turn(normals))

    def mottled(self, amount=0.12, scale=6.0, seed=0, octaves=3, period=None):
        """Lighter and darker by up to `amount` of itself, in `noise`: what keeps a surface from
        looking flat."""
        paint = Paint(self.base)
        layer = lambda shown, p, _: shown * (1 + amount * noise(p, scale, seed, octaves, period))[:, None]
        paint.layers = [*self.layers, layer]
        return paint

    def patched(self, value, scale=3.0, cover=0.5, soft=0.2, seed=0, octaves=3, period=None):
        """`value` in patches of `noise` that cover about `cover` of the surface."""
        cut = 1 - 2 * cover

        def share(p, _):
            return _smooth((noise(p, scale, seed, octaves, period) * 1.6 - cut) / max(soft, 1e-6) + 0.5)

        return self._over(value, share)

    def hazed(self, value, amount=0.5):
        """All of it `amount` toward `value`, as air fades what's far."""
        return self._over(value, lambda p, _: np.full(len(p[0]), amount))


def _smooth(t):
    t = np.clip(t, 0, 1)
    return t * t * (3 - 2 * t)


def surface(name, roughness=0.7, metallic=0.0, glow=0.0, glow_color=None):
    """A material that shows a solid's paint. `glow` is the light it gives off, in `glow_color`."""
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    tree = material.node_tree
    shader = next(n for n in tree.nodes if n.bl_idname == "ShaderNodeBsdfPrincipled")
    paint = tree.nodes.new("ShaderNodeVertexColor")
    paint.layer_name = "Paint"
    tree.links.new(paint.outputs["Color"], shader.inputs["Base Color"])
    shader.inputs["Roughness"].default_value = roughness
    shader.inputs["Metallic"].default_value = metallic
    if glow:
        shader.inputs["Emission Color"].default_value = (*color(glow_color or "#ffffff"), 1.0)
        shader.inputs["Emission Strength"].default_value = glow
    return material


def solid(name, shape, paint="#cccccc", material=None, step=None):
    """`shape` as a mesh object, colored by `paint`, a `Paint` or a color.

    `step` is the mesh's spacing in metres: a 90th of the shape's longest side unless given, and at
    least a 400th. Detail finer than it is lost. Normals are the shape's own, so it looks smooth at
    any step.
    """
    import openvdb

    size = shape.high - shape.low
    if not np.all(np.isfinite(size)) or size.min() <= 0:
        raise ValueError(f"{name!r}'s shape is empty: its box is {shape.low} to {shape.high}")
    step = max(step or size.max() / 90, size.max() / 400)
    low = shape.low - 2 * step
    axes = [np.arange(low[k], shape.high[k] + 3 * step, step) for k in range(3)]
    # Sparse axes, so what depends on one or two of them is worked out once along the rest.
    field = shape(np.meshgrid(*axes, indexing="ij", sparse=True))
    field = np.broadcast_to(field, [len(axis) for axis in axes]).astype(np.float32)
    if not (field < 0).any():
        raise ValueError(f"{name!r}'s shape is empty, or thinner than its step of {step:.4f} m")
    grid = openvdb.FloatGrid(1.0)
    grid.copyFromArray(np.ascontiguousarray(field))
    points, quads = grid.convertToQuads(isovalue=0.0)
    at = np.asarray(points, dtype=np.float64) * step + low
    # Onto the surface, which the grid's straight lines miss by a little.
    for _ in range(2):
        normals = _slope(shape, at, step)
        at -= normals * np.clip(shape(at.T), -step, step)[:, None]
    normals = _slope(shape, at, step)
    return mesh(name, at, quads, normals, paint, material)


def _slope(shape, at, step):
    """The unit gradient of `shape` at each of `at`."""
    away = step * 0.35
    slope = np.empty_like(at)
    for k in range(3):
        ahead, behind = at.copy(), at.copy()
        ahead[:, k] += away
        behind[:, k] -= away
        slope[:, k] = shape(ahead.T) - shape(behind.T)
    return slope / np.maximum(np.linalg.norm(slope, axis=1, keepdims=True), 1e-12)


def mesh(name, points, faces, normals, paint="#cccccc", material=None):
    """A mesh object of `points` (n, 3), `faces` of their indices, and a normal each, colored by
    `paint`. Faces are wound so their fronts face as their normals do."""
    points, normals = np.asarray(points, dtype=np.float64), np.asarray(normals, dtype=np.float64)
    faces = np.asarray(faces, dtype=np.int64)
    first, second, third = (points[faces[:, k]] for k in range(3))
    front = np.cross(second - first, third - first)
    away = np.einsum("ij,ij->i", front, normals[faces].sum(axis=1)) < 0
    faces = np.where(away[:, None], faces[:, ::-1], faces)
    data = bpy.data.meshes.new(name)
    data.from_pydata(points.tolist(), [], faces.tolist())
    data.polygons.foreach_set("use_smooth", np.ones(len(data.polygons), dtype=bool))
    paint = paint if isinstance(paint, Paint) else Paint(paint)
    colors = np.ones((len(points), 4), dtype=np.float32)
    colors[:, :3] = paint(points.T, normals)
    layer = data.color_attributes.new("Paint", "FLOAT_COLOR", "POINT")
    layer.data.foreach_set("color", colors.ravel())
    data.color_attributes.active_color = layer
    data.update()
    data.normals_split_custom_set_from_vertices(normals.tolist())
    data.materials.append(material or surface(f"{name}_surface"))
    ob = bpy.data.objects.new(name, data)
    bpy.context.scene.collection.objects.link(ob)
    return ob


def blades(name, roots, height=0.15, width=0.03, lean=0.3, paint="#5b8a3c", material=None, seed=0,
           soften=0.6, segments=4):
    """Tapered blades from `roots`, (n, 3) points, seen from the front (-Y): grass, reeds, fur.

    Each is up to `height` tall and `width` wide at its foot, bent sideways by up to `lean` of its
    height. Their normals turn `soften` of the way up, so a tuft lights as one soft mass. `paint` is
    colored by place, so fade it by height for dark feet and light tips.
    """
    rng = np.random.default_rng(seed)
    points, faces, normals = [], [], []
    for root in np.asarray(roots, dtype=np.float64):
        tall = height * rng.uniform(0.55, 1.0)
        bend = tall * lean * rng.uniform(-1.0, 1.0)
        wide = width * rng.uniform(0.7, 1.0)
        base = len(points)
        for level in range(segments + 1):
            t = level / segments
            middle = root + np.array([bend * t * t, -0.02 * t, tall * t])
            half = wide / 2 * (1 - t) ** 0.7
            for side in (-1, 1):
                points.append(middle + np.array([side * half, 0.0, 0.0]))
                normals.append(np.array([side * 0.35, -1.0, 0.25]) * (1 - soften) + np.array([0, -0.35, 1.0]) * soften)
        for level in range(segments):
            at = base + 2 * level
            faces.append((at, at + 1, at + 3, at + 2))
    normals = np.array(normals)
    normals /= np.linalg.norm(normals, axis=1, keepdims=True)
    return mesh(name, points, faces, normals, paint, material)


def leaves(name, shape, count=400, size=0.09, paint="#5b8a3c", material=None, seed=0, droop=0.35):
    """Leaves over the surface of `shape`, for a crown, a bush or a vine: pointed ovals lying along
    it and drooping by `droop`, about `size` metres long, `count` of them.

    Put them over a darker solid of the same shape, which shows between them. They light as the
    shape does, so the crown keeps its volume.
    """
    rng = np.random.default_rng(seed)
    size_of = shape.high - shape.low
    found = np.empty((0, 3))
    # Points near the surface, moved onto it.
    while len(found) < count:
        tried = shape.low + rng.random((count * 20, 3)) * size_of
        near = np.abs(shape(tried.T)) < size_of.max() * 0.05
        found = np.vstack([found, tried[near]])
    found = found[:count]
    for _ in range(3):
        slope = _slope(shape, found, size_of.max() / 90)
        found -= slope * shape(found.T)[:, None]
    points, faces, normals = [], [], []
    outline = [(0.0, 0.0), (0.3, 0.32), (0.65, 0.28), (1.0, 0.0), (0.65, -0.28), (0.3, -0.32)]
    for at, out in zip(found, slope):
        down = np.array([rng.uniform(-0.6, 0.6), rng.uniform(-0.3, 0.3), -1.0])
        along = down - out * (down @ out)
        along = along / max(np.linalg.norm(along), 1e-6) + out * rng.uniform(0.1, 0.5) - np.array([0, 0, droop])
        along /= np.linalg.norm(along)
        across = np.cross(out, along)
        across /= max(np.linalg.norm(across), 1e-6)
        long = size * rng.uniform(0.65, 1.15)
        base = len(points)
        for t, side in outline:
            points.append(at + out * 0.01 + along * t * long + across * side * long)
            normals.append(out + across * side * 0.6)
        faces += [(base, base + 1, base + 5), (base + 3, base + 4, base + 2)]
        faces += [(base + 1, base + 2, base + 4), (base + 1, base + 4, base + 5)]
    normals = np.array(normals)
    normals /= np.linalg.norm(normals, axis=1, keepdims=True)
    return mesh(name, points, faces, normals, paint, material)
