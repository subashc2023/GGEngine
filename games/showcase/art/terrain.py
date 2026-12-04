# SPDX-License-Identifier: GPL-3.0-or-later
"""The terrain scene's pieces, as models in `terrain.art`'s order: its legend's cells, 16 a row.

| Cells | What |
|---|---|
| 0-10 | Trees (3), then iron, copper, coal and stone, 2 each |
| 16-31 | Walls, by the sides they join |
| 32-47 | The bridge's deck, by the sides it joins |
| 48-63 | Cliffs, a dual-grid set |
| 64-67 | Ramps climbing up, right, down and left |
| 80-223 | Grounds, dual-grid sets: deep water's two frames, shallow water, sand, dirt, grass, paving, stone, slate |
| 224-239 | The deck's fronts: what of its rails stands in front of a walker on it |
| 240-271 | Grounds, dual-grid sets: a cave's floor, then a roof's shingles |

Cells left over are clear. Grounds and cliffs cut their edges from one seed and edge, so a cliff's
walls meet the ground above them.
"""

import os

out = os.path.join(args["assets"], "art", ".terrain")
gg.empty()

EDGE, SEED = 0.25, 7
models = []


def save(objects, stem):
    models.extend(gg.export_set(objects, out, stem))


def one(ob, stem):
    models.append(gg.export_glb(ob, os.path.join(out, f"{stem}.glb")))


blank = gg.blank("clear")


def pad():
    while len(models) % 16:
        one(blank, "clear")


# Row 0: what stands on a tile.
for k in range(3):
    tree = gg.tree(
        f"tree{k}", seed=11 + k, height=1.05 + 0.1 * k, crown=0.85, trunk=0.07,
        leaf=(0.015, 0.07, 0.04),
    )
    gg.finish(tree, f"tree{k}", size=128)
    one(tree, f"tree{k}")
ORES = {
    "iron": ((0.32, 0.12, 0.06), None),
    "copper": ((0.4, 0.2, 0.06), (0.05, 0.3, 0.2)),
    "coal": ((0.02, 0.02, 0.02), None),
    "stone": ((0.26, 0.25, 0.23), (0.06, 0.1, 0.03)),
}
for name, (color, moss) in ORES.items():
    for k in range(2):
        rock = gg.rock(f"{name}{k}", seed=21 + 2 * k, size=0.5 + 0.08 * k, color=color, moss=moss)
        gg.finish(rock, f"{name}{k}", size=64)
        one(rock, f"{name}{k}")
pad()

# Rows 1 and 2: walls and the bridge.
save(gg.walls("wall", gg.materials.stone("wall_stone", seed=3)), "wall")
trim = gg.materials.wood("deck_trim", color=(0.06, 0.03, 0.012), seed=5)
decks, fronts = gg.deck("deck", gg.materials.wood("deck_wood", seed=4), trim)
save(decks, "deck")

# Row 3: cliffs, then row 4: ramps.
top = gg.materials.ground("cliff_top", "dirt", seed=5)
side = gg.materials.stone("cliff_side", period=1.0, seed=6)
save(gg.cliffs("cliff", top, side, edge=EDGE, grid=64, seed=SEED, size=64), "cliff")
ramp = gg.ramp("ramp", gg.materials.ground("ramp_top", "dirt", seed=5), side, size=64)
for quarters in range(4):
    one(ramp if quarters == 0 else gg.turned(ramp, quarters, f"ramp{quarters}"), f"ramp{quarters}")
pad()

# Rows 5 to 13: grounds, in the legend's order.
GROUNDS = [
    ("deep0", "deep", 1),
    ("deep1", "deep", 2),
    ("shallow", "shallow", 3),
    ("sand", "sand", 4),
    ("dirt", "dirt", 5),
    ("grass", "grass", 6),
    ("paving", "paving", 7),
    ("stone", "stone", 8),
    ("slate", "slate", 9),
]
for stem, kind, seed in GROUNDS:
    material = gg.materials.ground(f"{stem}_ground", kind, seed=seed)
    save(gg.dual(material, stem, size=64, edge=EDGE, seed=SEED), stem)

# Row 14: the deck's fronts, which a tile world over the walkers draws.
save(fronts, "deck_front")

# Rows 15 and 16: grounds added after the fronts, so earlier cells keep their places.
for stem, kind, seed in [("cave", "cave", 10), ("roof", "roof", 11)]:
    material = gg.materials.ground(f"{stem}_ground", kind, seed=seed)
    save(gg.dual(material, stem, size=64, edge=EDGE, seed=SEED), stem)

result = [os.path.relpath(path, args["assets"]) for path in models]
