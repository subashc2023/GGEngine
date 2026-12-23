# Names, signs and words in the world

A word in the world is part of its art. It takes a font of the game's own, and stands as **letters alone,
or on a sign that's a thing in the world**. A tinted box behind a name, or the engine's Inter, looks like a
debug label.

## Pick the font

The engine draws its own, as text. A `.font` file in the game cuts one, and a text names that file.

| Font | Looks like | For | File |
|---|---|---|---|
| `gg:round` | Even strokes, round ends | Names over people, counts, prompts, boards, in bright or cozy games | `(from: "gg:round")` |
| `gg:carved` | Strokes that swell to their ends, as cut in wood | Signs, places, titles, books | `(from: "gg:carved", weight: 14)` |
| `gg:punch` | Heavy squared capitals | Fighters, arcades, shouts, scores | `(from: "gg:punch", width: 0.92, slant: 9)` |
| `gg:arcade` | Pixel capitals, stems 2 across | Scores and names in pixel art | `(from: "gg:arcade")` |
| `gg:pixel` | Pixel capitals 5 by 7, and small letters | Longer words in pixel art | `(from: "gg:pixel")` |

- `weight` is how thick stems are, in hundredths of an em: 10 is regular, 14 bold and 20 heavy. Use bold for
  names, and 11 or 12 for lines of words. `width` squeezes it, `slant` leans it, `spacing` is
  the room between two stems, and `small: 0.8` draws small letters as small capitals.
- `gg art font fonts/names.font --over capture.png` shows it at the sizes games use.
- One game takes two fonts, or three: one for names and words, one for signs and titles.

## Names over people

Letters alone, in the round font's bold. Beside the entity's `Text`, a `TextEffects`:

| What | How much |
|---|---|
| Height | Capitals 2 to 2.5% of the view: a `size` of about 3% |
| Color | Cream, `#FFF9E6`, never pure white |
| Outline | 0.075, in a dark hue of the scene: `#3B2618` by day, `#2B2038` at dusk. Never pure black |
| Shadow | `(0, -0.06)`, crisp, in the outline's color, so the lower edge is heavier |
| Place | Its middle about one capital's height over the hair |

- Write a name as it's written, "Elder Oak". Capitals are for fighters and shouts.
- A color says one thing: a side, a role or a level. If it says nothing, use cream.
- Name few at once. In a crowd, show the nearest, or what the pointer is on.

## Buildings and places

A building's name is a sign: a model like any other, with a picture of what it names. The scene writes the
name on it with a `Text`.

- The board is pale in a dark frame, its ends shaped: scooped corners, a point, a fold.
- It's twice as tall as its capitals, with a capital's height clear at each end. Make a board for each
  name's width: one size for all leaves short names lost, and long ones run into the frame.
- The letters are the carved font, dark brown on pale wood: `#5B3A22`, and no outline. A shadow of
  `(0, -0.035)` in near white cuts them into the wood.
- One short word reads best beside its picture: "Willow" by a willow, "Shop" by a flask.

## Put the word in the middle

A `Text` with `align: [Center, Center]` has its capitals' middle at its entity, so the entity goes in the
middle of the room the word has. Work that out from the board. By eye it ends up low, or against a frame.

- The room is what the frame, a picture and its medal leave of the board, not the whole board. Their
  edges count too: a medal 0.4 across its frame takes 0.4.
- A board seen from above shows the top of its frame, so its face is a little lower than its middle.
- Measure it in a capture: `gg capture --rect X,Y,W,H`. The room at the word's left is the room at its right, and
  above its capitals as under them, within a pixel. Letters that hang, such as p, don't count.
- Every sign of one model takes the same offset. Write it in the model, for who names the next one.
- A row of a picture and words is centered as one.

## Fighters, arcades and pixel art

- A fighter's name: the punch font leaning 9 degrees, 0.08 of outline in the night's own dark.
- Pixel fonts: an em is 10 of the font's pixels, so `size` is 10 times one of the art's pixels in the
  world's units. Then a letter's pixels are the art's. Put its middle on a whole pixel. No outline: `(0,
  -0.1)` of shadow is one pixel.

## Never

- A box or a pill behind a name, or an outline and a box both.
- One plate stretched or tinted for every label.
- A word against its frame or its picture, or one that turns or grows past its board.
- White on a warm scene, or black round it.
- Thin letters in a thick outline, which fills them in.
- Smooth letters in pixel art, or pixels of two sizes.
- Every name on screen at once.
