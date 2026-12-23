# Motion: how a character moves so that it reads

Distances are shares of the body's height, angles are degrees and times are seconds. The ready bodies' clips already
follow these rules: read them before you write a clip of your own.

## The rules, most important first

1. **Hold the coil and hold the end.** A blow is a fast coil, a hold, a strike and a second hold. The eye
   reads the holds, never the strike. Each hold lasts 0.1 or more, so that a sheet baked at 12 frames a
   second shows it at all.
2. **A hold drifts.** It goes on another tenth of the way it was going: 5 to 9 degrees more of the chest,
   a little more of the blade. A pose that stops dead looks broken.
3. **The strike takes a tenth of a second**, whatever the clip's length. It takes 0.10 to 0.13 for one
   hand, up to 0.25 for a heavy two-handed one.
4. **What follows the strike takes 40 to 70% of the clip.** The way back is the slowest part, with no pose worth looking at.
5. **The body swings the arm.** Hips and chest turn 40 to 65 degrees through a cut and lean 12 to 33. The
   hand stays near the body and the blade's tip goes six times as far as the hand.
6. **The weight lands after the blow.** The hips are at their lowest about 0.09 after the blade stops, and
   the head nods with them.
7. **The head keeps its eyes on the target.** It turns under 15 degrees while the chest turns 45.
8. **A foot that's down stays where it is.** A heel rises about the ball of the foot. A foot that must be
   elsewhere is lifted there: up in the coil, down just before the blow, up again on the way back.
9. **Parts follow each other.** Hips go first, then the chest, the hand and what it holds. Two or
   three hundredths of a second is enough in a blow, 0.05 to 0.1 in a fall or a loop. The head's
   turn keeps the chest's time, since it undoes it: 0.045 late, a chibi looked 76 degrees away as it struck.
10. **What's hit moves at once.** Its worst pose comes by 0.1, with no coil, and it springs a little past
    straight before it stands.

## Times to aim for

A turn over 0 is to the body's left. A player's blow lands within 0.4 of the button; an enemy's may take 0.6. A game times its damage by
the share in the table.

| Clip | Seconds | Coil done, held to | The blow lands | Held to |
|---|---|---|---|---|
| `slash` | 0.86 | 0.13, 0.27 | 0.37 (43%) | 0.58 |
| `stab` | 0.80 | 0.12, 0.26 | 0.35 (44%) | 0.52 |
| `smash` | 1.00 | 0.18, 0.36 | 0.46 (46%) | 0.68 |
| `punch` | 0.62 | 0.09, 0.19 | 0.27 (43%) | 0.40 |
| `cast` | 0.96 | 0.18, 0.38 | 0.47 (49%) | 0.70 |
| `bow` | 1.05 | 0.46, 0.68 | 0.70 (67%) | 0.84 |
| `hurt` | 0.50 | none | 0.07, at its worst | 0.17 |
| `die` | 1.15 | none | 0.58, on its back | |
| `land` | 0.50 | none | 0.15, at its lowest | 0.23 |

## Loops

- **A walk sinks once a foot has landed and rises before the next one does**: lowest 0.14 to 0.25 of the cycle after a foot is most
  ahead. Lowest just before the next foot lands, it glides.
- **A bounce is what a small sprite shows of a walk.** Hips rise and fall by 0.024 in a walk and 0.06 in a run. Under 0.02 it's lost.
- A foot is down for half of a walk's cycle and a third of a run's or less. A run leans 19 to 29, a walk 3.
- **An idle breathes with the whole body**, by 0.013 every 1.7, the hands an eighth of a loop later.
- **A seated body rocks**: its chest leans to and fro by 6 over 3.6, its head a little after.
- **Work waits at the top.** `dig` and `build` go up slowly, wait, and come down in 0.14 to 0.17.

## Falls, hits and jumps

- **A hit folds the body over the blow.** Hips go back 0.06, the chest curls 32 forward by 0.11, the head
  drops 0.06 later, and the arms are left out in front. At 0.33 it's 5 past straight.
- **A death leaves the ground.** It's struck by 0.08, 0.08 higher at 0.24, on its back at 0.5, and its
  head falls to the side last, at 0.6. Turn the chest and the head a little: a straight fall looks like a
  plank's.
- **A jump sinks 0.05 first and a landing sinks 0.06**, chest 17 to 19 forward. The arms come down after the body.

## Writing one

- A coil and a pose past the blow are a pose each at two times, the second a tenth further on. That's the drift.
- Put a pose in the middle of the strike, with the blade still behind the hand. Without it the blade cuts
  straight through the body instead of going round.
- Poses that go on the same way are passed at speed, and one that turns back is stopped at. So two poses a
  little apart make a hold, and one alone doesn't.
- **What's held and raised sets the size of every cell of a sheet.** A sword straight up in `cheer` made all
  of a hero's cells a tenth taller. Hold it out to the side.

## Checking one

- Look at it as a row of frames at 12 a second. Cover the strike: the coil and the end should still tell
  what happened.
- Look at a chibi and an ogre too. A chibi's head hides its hands overhead, and an ogre's belly its elbows.
- `gg art model` may say `view.jump` of a big body's coil or strike, as an ogre's `smash` or `dig`. There it's meant.

## Animals and monsters

A blow lands 42 to 48% through its attack, and 60% through `stomp`.

| Attack | Seconds | Held before | Strike | Held after |
|---|---|---|---|---|
| Wolf `bite` | 0.86 | 0.15 | 0.11 | 0.23, with a shake |
| Dragon `attack` | 1.58 | 0.27 | 0.20 | 0.33, with a shake |
| Spider, crab `attack` | 0.86 | 0.15 | 0.13 | 0.20 |
| Slime `attack` | 0.88 | 0.25 | 0.15 | 0.17 |
| Snake `attack` | 0.84 | 0.15 | 0.13 | 0.17 |

- **An animal strikes with its head.** Its coil draws the head back and the weight onto the haunches. Its jaws are
  widest halfway through the strike and shut as it ends. The hold after is a shake, 9 degrees each way.
- **What's hit is thrown aside, not only back.** The head turns 34 away, and one front foot leaves the ground.
- **A four-legged fall folds the legs first.** Straight legs under a body that rolls lift it up again as it falls.
- **A flyer's fall has its wings trail up, whichever way it lies.** On its back that is down in its own pose. Trunk,
  then wings, then head come to rest.
- **A landing takes the front feet first**, the hind feet 0.07 later, and the back sinks last.
- **A walk's rump is lowest 0.10 of the cycle after a hind foot lands**, and its chest a quarter of a cycle after that. A trot is lowest as a diagonal pair bears it, at 0.18.
- **The neck gives against the bounce.** A trotting head moved 0.12 of the height with it, and 0.06 against it.
- **A gallop arches its back in the air**, by 15 with all feet gathered, and is longest as the front feet reach out.
- **A wingbeat is 40% down and 60% up.** The elbow is 0.07 of the beat late and the tip 0.15. The hand draws in on
  the way up.
- **A snake's middle must swing aside too.** Pinned to a line, each part crossed the ground 0.10 of its length off the
  path.
- **A slime that hops stays put on the ground** and catches up in the air. Its base stays flat: nod its top, don't lean it.
- A body under half the usual size still takes 0.75 to 0.8 of the time, or its holds are lost at 12 frames.

**What makes a dragon**, in the order it reads: a wedge head as long as the neck is thick, brows over slit eyes, horns
swept back, a neck in an S, a chest 1.7 times as deep as the waist, wings shut like an umbrella with the wrist's claw
over the shoulder, a hock off the ground, claws, and a tail that dips and rises to a spade.
