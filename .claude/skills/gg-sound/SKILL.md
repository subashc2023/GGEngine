---
name: gg-sound
description: Making and checking a GGEngine game's sounds and music, which an agent can't hear. Read before writing or changing a `.sound` file, matching a recording, or checking what a game plays.
---

# Sounds an agent can't hear

- `gg spectrogram <SOUND>` shows a sound's file as a PNG and prints its levels, clipping, silences
  and spectrum. `--against <TARGET>` shows where the two differ and names the regions that differ
  most.
- `gg fit-sound <RECORDING> <PATH>` writes a sound file near a recording, to edit from.
  `gg refine-sound <SOUND> <RECORDING>` moves a sound file's numbers nearer it.
- A sound file, `sounds/<name>.sound`, holds tones, noise and recordings as text, which the engine
  renders as it loads. The engine's `crates/gg-engine/src/audio/synth.rs` describes the format.
- A sound that goes on and on (a fire, wind, an engine) is a `SoundLoop` on its entity, not a play
  each tick. Give its sound file `loops: true`, so its end meets its start.
- Each sound, loop or music started logs `Sound started`, `Sound loop started` or `Music started` at
  the debug level, with `silent` in a headless run. None starts while paused, as in the ticks
  `gg step` runs.
- The editor's spectrogram window paints sounds, and its Assets panel records them.
