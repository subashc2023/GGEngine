# SPDX-License-Identifier: GPL-3.0-or-later
"""A side view's ground: the dual grid's 16 pieces of earth, stone or snow, seen from the front.

A piece sits on each corner where four tiles meet, as a top-down ground's does (`gg.dual`, whose
module says how a piece's bits name its quadrants), with up on screen +Z. It stands on the origin, a
metre wide and tall, for `gg art bake --tile 1` in a level look.

Pieces meet because each is cut from one endless ground: near a side, its surface depends only on
the two quadrants beside that side, and its noise repeats every metre.
"""

import numpy as np

from .ground import DOWN_LEFT, DOWN_RIGHT, UP_LEFT, UP_RIGHT
from .kit import blank
from .shape import Shape, _join, blades, noise, solid

# How far past its square a piece goes on, so its neighbors' places are shaded as if they stood
# there. The baker cuts it off.
PAST = 0.3


def ledges(name, paint, top=None, material=None, cap=0.1, rough=0.045, rounded=0.16, depth=0.5,
           tufts=30, tuft=0.13, seed=0, step=1 / 72, stones=None, deep=None):
    """The 16 pieces of a side view's ground, `name_00` to `name_15`, a list of objects each: the
    earth, then its grass.

    `paint` colors the earth and `top` the cover on what faces up, `cap` metres thick, with `tufts`
    blades a metre along it, up to `tuft` tall. Without a `top` it's bare. `paint` may depend on place only
    as `gg.Paint`'s `mottled` and `patched` do with `period=1`, or pieces won't meet. Edges wander by
    `rough` metres and corners are `rounded`. `stones` colors stones set in the earth. `deep` is what
    the earth fades to away from its edges, which gives a mass depth and hides that it repeats every
    metre. Piece 0 is clear.
    """
    pieces = [[blank(f"{name}_00")]]
    for corners in range(1, 16):
        earth = _ground(corners, rough, rounded, depth, seed)
        label = f"{name}_{corners:02}"
        made = []
        color = paint
        if stones is not None:
            pebbles = _pebbles(seed)
            earth = Shape(_raised(earth, pebbles), earth.low, earth.high)
            color = paint.where(pebbles, stones, soft=0.02)
        if deep is not None:
            flat = _flat(corners, rough, rounded, seed)
            inner = Shape(lambda p, flat=flat: flat(p[0], p[2]) + 0.29, earth.low, earth.high)
            color = color.where(inner, deep, soft=0.42)
        made.append(solid(f"{label}_earth", earth, color, material, step))
        if top is not None and corners != UP_LEFT | UP_RIGHT | DOWN_LEFT | DOWN_RIGHT:
            made += _cover(label, corners, earth, top, cap, rough, rounded, depth, tufts, tuft, seed, step)
        pieces.append(made)
    return pieces


def _flat(corners, rough, rounded, seed):
    """The signed distance in the view's plane of quadrants `corners`, corners rounded and edges
    wandering by `rough`, from places across and up the piece."""

    def distance(x, z):
        if corners == UP_LEFT | UP_RIGHT | DOWN_LEFT | DOWN_RIGHT:
            return np.full(np.broadcast_shapes(np.shape(x), np.shape(z)), -0.5)
        # Quarters of the plane, which go on past the piece as their tiles do, and halves where two
        # meet: the quarters alone would leave a seam of no depth between them.
        away = np.inf
        for bits, side in (
            (UP_LEFT, np.maximum(x, -z)),
            (UP_RIGHT, np.maximum(-x, -z)),
            (DOWN_LEFT, np.maximum(x, z)),
            (DOWN_RIGHT, np.maximum(-x, z)),
            (UP_LEFT | DOWN_LEFT, x),
            (UP_RIGHT | DOWN_RIGHT, -x),
            (UP_LEFT | UP_RIGHT, -z),
            (DOWN_LEFT | DOWN_RIGHT, z),
        ):
            if corners & bits == bits:
                away = np.minimum(away, side)
        return away

    def soft(x, z):
        # Rounded by the mean over a small ring, which is straight on a straight edge.
        total = 0.0
        for turn in np.arange(8) * np.pi / 4:
            total = total + np.clip(
                distance(x + rounded * np.cos(turn), z - 0.5 + rounded * np.sin(turn)), -0.5, 0.5
            )
        return total / 8 + rough * noise((x, 0.0, z), 3.0, seed, 2, period=1)

    return soft


def _ground(corners, rough, rounded, depth, seed):
    flat = _flat(corners, rough, rounded, seed)

    def distance(p):
        x, y, z = p
        away = flat(x, z)
        # Its front bulges toward the viewer, and falls away at its edges.
        front = -y - depth / 2 + 0.03 * noise(p, 5.0, seed + 7, 2, period=1)
        near = _join(-away, -front, 0.12)
        return np.maximum(-near, y - depth / 2)

    half = 0.5 + PAST
    return Shape(distance, (-half, -depth / 2 - 0.05, -PAST), (half, depth / 2, 1 + PAST))


def _pebbles(seed):
    """Stones a metre of ground holds, the same in every metre."""
    rng = np.random.default_rng(seed + 5)
    stones = [
        (rng.uniform(-0.5, 0.5), rng.uniform(0.0, 1.0), rng.uniform(0.035, 0.085), rng.uniform(0.6, 0.9))
        for _ in range(7)
    ]

    def distance(p):
        nearest = np.full(np.shape(p[0]), 1.0)
        for x, z, wide, flat in stones:
            across = (p[0] - x + 0.5) % 1.0 - 0.5
            up = ((p[2] - z + 0.5) % 1.0 - 0.5) / flat
            nearest = np.minimum(nearest, np.hypot(across, up) - wide)
        return nearest

    return Shape(distance, (-1, -1, -1), (1, 1, 2))


def _raised(earth, pebbles, by=0.022):
    def distance(p):
        return earth(p) - by * np.clip(-pebbles(p) / 0.03, 0, 1)

    return distance


def _cover(label, corners, earth, top, cap, rough, rounded, depth, tufts, tuft, seed, step):
    """The grass on `earth`'s tops: a mat of it, hanging unevenly, and blades along its edge."""
    flat = _flat(corners, rough, rounded, seed)
    # Told by straight edges, so a wall that wanders grows none on its small shelves.
    straight = _flat(corners, 0.0, rounded, seed)

    def distance(p):
        x, y, z = p
        hang = cap * (1 + 0.5 * noise((x, 0.0, 0.0), 9.0, seed + 3, 2, period=1))
        # Open air within the cap's depth above it, and earth close below: so on tops, not on walls.
        above, below = straight(x, z + hang), straight(x, z - 0.1)
        return np.maximum(earth(p) - 0.03, np.maximum(-above, below))

    mat = Shape(distance, earth.low - 0.04, earth.high + 0.04)
    try:
        made = [solid(f"{label}_grass", mat, top, None, step)]
    except ValueError:
        # No top faces open air, as under a ceiling.
        return []
    if not tufts:
        return made
    rng = np.random.default_rng(seed + 11)
    # The same feet in every metre, so a blade across a side stands whole in both pieces.
    feet = (np.arange(tufts) + rng.uniform(0.1, 0.9, tufts)) / tufts - 0.5
    feet = np.concatenate([feet - 1, feet, feet + 1])
    heights = np.linspace(1, 0, 160)
    inside = flat(feet[:, None], heights[None, :]) < 0
    first = inside.argmax(axis=1)
    # A top lies halfway up the piece, under open air.
    under = straight(feet, 0.4) < 0
    tops = inside.any(axis=1) & under & (straight(feet, 0.6) > 0) & (np.abs(feet) < 0.5 + PAST)
    roots = [
        (foot, -depth / 2 + 0.05 * (at % 3) / 3, heights[high] - 0.02)
        for at, (foot, high, stands) in enumerate(zip(feet, first, tops))
        if stands
    ]
    if roots:
        made.append(blades(f"{label}_blades", roots, tuft, 0.03, 0.4, top, None, seed))
    return made
