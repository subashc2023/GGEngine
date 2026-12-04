//! Refining a sound file: a search over its numbers that brings it nearer a recording. Development
//! builds only.
//!
//! Nearness is the distance `gg spectrogram --against` measures at 512 by 256 pixels, between the
//! file's take 0 and the recording. A try renders the file with some numbers moved and measures it.
//!
//! - **What moves**: frequencies (a tone's `hz`, a filter's `hz`, `low` and `high`), levels
//!   (`level`, an envelope's `peak` and `sustain`, `fm`'s `depth`), times (`at`, a layer's
//!   `seconds`, a curve's points, an envelope's times), a filter's `q`, `fm`'s `ratio` and a
//!   recording's `pitch`. Ranges, pans and the sound's own length stay.
//! - **Steps**: frequencies and ratios move in cents, from 50 down to 1; levels and `q` in dB, from
//!   3 down to 0.1; times in ms, from 8 down to 0.25.
//! - **A round** tries each number a step up and a step down, and each value's points of level or
//!   frequency all together. The moves that bring the file nearer are kept together if that's
//!   nearest, else the nearest alone. A move that brings it no nearer halves its step.
//! - **It ends** when every step is at its finest and brings it no nearer, or the tries run out.
//!
//! A round's tries run on every core but one. What's kept depends only on their distances, so a
//! refine comes out the same on every machine. The text changes only where a number moved, so its
//! comments, layout and other values stay as written.

use std::ops::Range;
use std::panic;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use gg_core::Result;
use gg_core::math::libm::powf;

use super::fit::{COMPARED, number, significant};
use super::lines::{Node, field, parsed};
use super::spectrogram::Drawn;
use super::{DecodedSound, SoundNumber};

/// How much nearer a move brings the file, in dB of distance, to be kept.
const NEARER_DB: f32 = 0.001;

/// A sound file refined: its text, and how near it came.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundRefined {
    /// The sound file, RON.
    pub text: String,
    /// Its distance from the recording before and after, in dB.
    pub before_db: f32,
    pub after_db: f32,
    /// How many numbers the search could move, and how many it moved.
    pub numbers: usize,
    pub changed: usize,
    /// How many times it rendered the file, the first included.
    pub tries: u32,
}

/// Refines the sound file `text`, at `path`, toward `recording`, rendering it at most `tries`
/// times. The module's docs say how.
///
/// # Errors
///
/// - `engine.bad_sound`: the file doesn't render as written.
pub fn refine_sound(
    path: &Path,
    text: &str,
    recording: &DecodedSound,
    tries: u32,
) -> Result<SoundRefined> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let first = DecodedSound::decode(path, text.as_bytes().to_vec())?;
    let drawn = recording.drawn(&first, COMPARED);
    let (_, compared) = first.compared(&drawn);
    let before_db = compared.distance_db;
    let mut text = text.to_owned();
    let mut numbers = searched(&text);
    let written: Vec<String> = (numbers.iter())
        .map(|searched| text[searched.number.at.clone()].to_owned())
        .collect();
    let moves = moves(&numbers);
    let mut steps: Vec<f32> = moves.iter().map(|each| each.kind.steps()[0]).collect();
    let mut nearest = before_db;
    let mut used = 1;
    while used < tries {
        let mut candidates: Vec<(usize, Vec<Change>)> = Vec::new();
        for (index, each) in moves.iter().enumerate() {
            if steps[index] < each.kind.steps()[1] {
                continue;
            }
            let mut any = false;
            for sign in [1.0, -1.0] {
                let changes = each.changes(&text, &numbers, sign * steps[index]);
                if !changes.is_empty() {
                    candidates.push((index, changes));
                    any = true;
                }
            }
            // Its step no longer changes the text as written.
            if !any {
                steps[index] *= 0.5;
            }
        }
        if candidates.is_empty() {
            break;
        }
        candidates.truncate((tries - used) as usize);
        let distances = tried(path, &text, &numbers, &candidates, &drawn);
        used += candidates.len() as u32;
        // Each move's nearest try, if nearer.
        let mut best: Vec<Option<(f32, usize)>> = vec![None; moves.len()];
        let mut tried = vec![false; moves.len()];
        for (at, ((index, _), distance)) in candidates.iter().zip(&distances).enumerate() {
            tried[*index] = true;
            if let Some(distance) = *distance
                && distance < nearest - NEARER_DB
                && best[*index].is_none_or(|(least, _)| distance < least)
            {
                best[*index] = Some((distance, at));
            }
        }
        for ((step, tried), best) in steps.iter_mut().zip(&tried).zip(&best) {
            if *tried && best.is_none() {
                *step *= 0.5;
            }
        }
        let mut nearer: Vec<(f32, usize)> = best.into_iter().flatten().collect();
        nearer.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let Some(&(least, at)) = nearer.first() else {
            continue;
        };
        // The nearer moves together, each number moved by the nearest move that moves it.
        let mut taken = vec![false; numbers.len()];
        let mut together = Vec::new();
        for &(_, at) in &nearer {
            let changes = &candidates[at].1;
            if changes.iter().all(|change| !taken[change.number]) {
                for change in changes {
                    taken[change.number] = true;
                }
                together.extend(changes.iter().cloned());
            }
        }
        let mut kept = (least, candidates[at].1.clone());
        if together.len() > kept.1.len() && used < tries {
            used += 1;
            let distance = distance(path, &applied(&text, &numbers, &together), &drawn);
            if let Some(distance) = distance
                && distance < least
            {
                kept = (distance, together);
            }
        }
        text = applied(&text, &numbers, &kept.1);
        nearest = kept.0;
        numbers = searched(&text);
    }
    let changed = (numbers.iter().zip(&written))
        .filter(|(searched, written)| text[searched.number.at.clone()] != ***written)
        .count();
    Ok(SoundRefined {
        text,
        before_db,
        after_db: nearest,
        numbers: numbers.len(),
        changed,
        tries: used,
    })
}

/// What a number is, which says how it steps and is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Hz,
    Level,
    Seconds,
    Q,
    Ratio,
}

impl Kind {
    /// Its first and finest steps: cents, dB or ms.
    fn steps(self) -> [f32; 2] {
        match self {
            Self::Hz | Self::Ratio => [50.0, 1.0],
            Self::Level | Self::Q => [3.0, 0.1],
            Self::Seconds => [8.0, 0.25],
        }
    }

    /// `value` moved `step` of its units up, or down for a negative step. A frequency, level or
    /// ratio of 0 stays 0, and a time stays at 0 or after.
    fn moved(self, value: f32, step: f32) -> f32 {
        match self {
            Self::Hz | Self::Ratio => value * powf(2.0, step / 1_200.0),
            Self::Level | Self::Q => value * powf(10.0, step / 20.0),
            Self::Seconds => (value + step / 1_000.0).max(0.0),
        }
    }

    /// `value` as the file writes it: a tenth of a Hz, a tenth of a millisecond, or 4 significant
    /// digits.
    fn written(self, value: f32) -> String {
        match self {
            Self::Hz => number(value, 1),
            Self::Seconds => number(value, 4),
            Self::Level | Self::Q | Self::Ratio => significant(value),
        }
    }
}

/// A number the search may move.
#[derive(Debug)]
struct Searched {
    number: SoundNumber,
    kind: Kind,
    /// The value it's a point of, for a value's levels or frequencies, which also move together.
    value: Option<usize>,
}

/// A number written anew: its index among the [`Searched`], and its text.
#[derive(Clone, Debug)]
struct Change {
    number: usize,
    written: String,
}

/// A move of the search: one number, or a value's points together.
struct Move {
    numbers: Vec<usize>,
    kind: Kind,
}

impl Move {
    /// The changes moving its numbers `step` makes to `text`: none where a number is written the
    /// same.
    fn changes(&self, text: &str, numbers: &[Searched], step: f32) -> Vec<Change> {
        (self.numbers.iter())
            .filter_map(|&at| {
                let searched = &numbers[at];
                let value = self.kind.moved(searched.number.value, step);
                let written = self.kind.written(value);
                (text[searched.number.at.clone()] != *written).then_some(Change {
                    number: at,
                    written,
                })
            })
            .collect()
    }
}

/// The moves over `numbers`: each value's points of level or frequency together where there are
/// two or more, then each number alone.
fn moves(numbers: &[Searched]) -> Vec<Move> {
    let mut values: Vec<Move> = Vec::new();
    let mut of: Vec<Option<usize>> = Vec::new();
    for (at, searched) in numbers.iter().enumerate() {
        let Some(value) = searched.value else {
            continue;
        };
        if of.len() <= value {
            of.resize(value + 1, None);
        }
        let index = *of[value].get_or_insert_with(|| {
            values.push(Move {
                numbers: Vec::new(),
                kind: searched.kind,
            });
            values.len() - 1
        });
        values[index].numbers.push(at);
    }
    values.retain(|value| value.numbers.len() > 1);
    let alone = (numbers.iter().enumerate()).map(|(at, searched)| Move {
        numbers: vec![at],
        kind: searched.kind,
    });
    values.into_iter().chain(alone).collect()
}

/// `text` with `changes` written over its `numbers`.
fn applied(text: &str, numbers: &[Searched], changes: &[Change]) -> String {
    let mut spans: Vec<(Range<usize>, &str)> = (changes.iter())
        .map(|change| {
            (
                numbers[change.number].number.at.clone(),
                change.written.as_str(),
            )
        })
        .collect();
    // The last first, so the earlier spans stay where they were.
    spans.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
    let mut text = text.to_owned();
    for (span, written) in spans {
        text.replace_range(span, written);
    }
    text
}

/// How far the sound file `text` at `path` renders from `against`, or `None` if it doesn't render.
fn distance(path: &Path, text: &str, against: &Drawn) -> Option<f32> {
    let sound = DecodedSound::decode(path, text.as_bytes().to_vec()).ok()?;
    let (_, compared) = sound.compared(against);
    Some(compared.distance_db)
}

/// The distance of each of `candidates`' changes to `text`, tried on every core but one.
fn tried(
    path: &Path,
    text: &str,
    numbers: &[Searched],
    candidates: &[(usize, Vec<Change>)],
    against: &Drawn,
) -> Vec<Option<f32>> {
    let cores = thread::available_parallelism().map_or(1, |cores| cores.get());
    let threads = cores.saturating_sub(1).clamp(1, candidates.len().max(1));
    let next = AtomicUsize::new(0);
    let mut distances = vec![None; candidates.len()];
    thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut found = Vec::new();
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let Some((_, changes)) = candidates.get(at) else {
                            break found;
                        };
                        let moved = applied(text, numbers, changes);
                        found.push((at, distance(path, &moved, against)));
                    }
                })
            })
            .collect();
        for handle in handles {
            let found = handle
                .join()
                .unwrap_or_else(|payload| panic::resume_unwind(payload));
            for (at, distance) in found {
                distances[at] = distance;
            }
        }
    });
    distances
}

/// The numbers of the sound file in `text` the search may move, in the text's order; none for
/// what doesn't read as a sound file.
fn searched(text: &str) -> Vec<Searched> {
    let mut found = Finder::default();
    let Node::Named { fields, .. } = parsed(text) else {
        return found.numbers;
    };
    if let Some(level) = field(&fields, "level") {
        found.value(level, Kind::Level);
    }
    let Some(Node::List(layers)) = field(&fields, "layers") else {
        return found.numbers;
    };
    for layer in layers {
        let Node::Named { fields, .. } = layer else {
            continue;
        };
        for (name, node) in fields {
            match name.as_str() {
                "at" | "seconds" => found.number(node, Kind::Seconds, None),
                "level" => found.value(node, Kind::Level),
                "hz" => found.value(node, Kind::Hz),
                "pitch" => found.number(node, Kind::Ratio, None),
                "fm" | "filter" => {
                    let Node::Named { fields, .. } = node else {
                        continue;
                    };
                    for (name, node) in fields {
                        match name.as_str() {
                            "ratio" => found.number(node, Kind::Ratio, None),
                            "depth" => found.value(node, Kind::Level),
                            "hz" | "low" | "high" => found.value(node, Kind::Hz),
                            "q" => found.number(node, Kind::Q, None),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    found.numbers
}

/// The numbers found so far, and the values they're points of.
#[derive(Default)]
struct Finder {
    numbers: Vec<Searched>,
    values: usize,
}

impl Finder {
    /// `node`, if it's a number.
    fn number(&mut self, node: &Node, kind: Kind, value: Option<usize>) {
        if let Node::Number(number) = node {
            self.numbers.push(Searched {
                number: number.clone(),
                kind,
                value,
            });
        }
    }

    /// A value of `kind`: a number, a curve's points or an envelope's fields, its times as
    /// [`Kind::Seconds`]. A range stays.
    fn value(&mut self, node: &Node, kind: Kind) {
        let value = Some(self.values);
        self.values += 1;
        match node {
            Node::Number(_) => self.number(node, kind, value),
            Node::Named { name, items, .. } if name == "Curve" => {
                let [Node::List(points)] = items.as_slice() else {
                    return;
                };
                for point in points {
                    if let Node::Named { name, items, .. } = point
                        && name.is_empty()
                        && let [seconds, at] = items.as_slice()
                    {
                        self.number(seconds, Kind::Seconds, None);
                        self.number(at, kind, value);
                    }
                }
            }
            Node::Named { name, fields, .. } if name == "Envelope" => {
                for (name, node) in fields {
                    match name.as_str() {
                        "attack" | "hold" | "decay" | "release" => {
                            self.number(node, Kind::Seconds, None);
                        }
                        "peak" | "sustain" => self.number(node, kind, value),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
