# 1-bit: one color, 16×16, read by shape and holes

Every piece is one 16×16 frame, 16 pixels a metre, white on a dark ground. There is no outline and no shade. A file
has `uses: ["gg:onebit"]`, whose one color is `#`, and `.` is clear.

## Name the thing first

Pick the one feature a stranger knows it by, and give it a third of the piece or more: the wizard's brimmed hat,
the king's crown, the dragon's wing, the knight's plumed helm, the coin's `$`, the key's ring and teeth. A full
body with a small cue fails; for a thing, a close-up of the cue is fine. An object with a famous symbol takes it.
Exaggerate the cue (crown points, blade curve, wing fingers, battlements), then draw the rest in what's left.
A person is a whole figure, round-headed: points read as goblin ears, a lone helm as a helmet. A dragon needs a
long neck, a jaw and four low feet, or it's a griffin.

## Mass and size

- Solid white is the default. Fill 14 to 16 pixels of the longer side.
- A creature or item is one mass with cuts in it. Outline drawings are for openings: a door frame, a bow, a ring.
- Limbs and hafts are 2 wide. Strings, spider legs, wave crests and tongues may be 1.
- Mirror what is symmetric. Face profiles right. Lay long things diagonally, 1 across to 1 down.

## Gaps

- A 1-pixel gap parts an arm from a body, a brim from a face, a lid from a box, a head from a neck.
- Cut a gap along the whole join. A gap that stops short reads as a nick.
- Never leave a limb joined at one corner only, unless it is a spider's leg or a spark.
- Count the islands. More than about five loose bits read as noise.

## Faces

- Eyes are holes: 2×3 on a big face (ghost), 2×2 on a middle one (slime, skeleton), 1×1 or 1×2 on a small one.
- Leave 2 or more lit pixels between the eyes and 1 or more round each.
- A mouth is one flat hole. Most faces need none. Teeth and noses don't fit.
- A helm is a slit and a vertical bar. A skull is two square eyes and a row of teeth gaps.

## Tiles stay quieter than pieces

- A tile is line work, at most a third lit: a wall is 1-pixel mortar lines, a course every 4 rows.
- Floor is empty, with a 1 or 2 pixel crumb on 1 tile in 9. Water is two short wave marks a tile.
- Creatures are solid, so they stand out on lines and empty ground.
- A wall tile's joints are offset by 8 and meet both sides of the cell, so it tiles.

## Animating
Two frames that change the silhouette by 2 pixels or more, as a slime squashing 2 rows. The base stays put.

## Testing
Show each piece black on white at 3×, in a shuffled order, with no names. Ask what else it could be. A barred
door read as a jail, and a one-sided axe as a mallet. Redraw the silhouette; extra detail doesn't fix it.

## Worked example: a skeleton

The skull is half the piece: two 2×3 eyes, a row of teeth gaps. Ribs are bars parted by a gap row, arms hang
parted by a gap column, and the pelvis and feet are solid.

```text
. . . . . # # # # # # . . . . .
. . . . # # # # # # # # . . . .
. . . # # # # # # # # # # . . .
. . . # . . # # # # . . # . . .
. . . # . . # # # # . . # . . .
. . . # # # # . . # # # # . . .
. . . . # # # # # # # # . . . .
. . . . . # . # . # . # . . . .
. . . . . . . # # . . . . . . .
. . # # # # # # # # # # # # . .
. # # . # . . # # . . # . # # .
. # . . # # # # # # # # . . # .
. # . . # . . # # . . # . . # .
. . . . . # # # # # # . . . . .
. . . . # # . . . . # # . . . .
. . . # # # . . . . # # # . . .
```

## Mistakes
1. A cue too small: a full figure whose hat, weapon or wing is 3 pixels.
2. Parts floating free, or fused because the gap stopped short.
3. Bars or stripes across a whole shape, which read as a jail, a grille or a spring.
4. Solid brick tiles, which outshine every creature.
