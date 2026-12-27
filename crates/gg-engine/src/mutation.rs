//! Seeded mutations of valid inputs, for tests that feed a parser what a hostile run would send.
//!
//! [`fuzz`] draws each mutation from the engine's [`Rng`], so a seed gives the same inputs on every
//! machine, and a failure names the input that made it. It checks that the parser returns without
//! a panic, within [`SLOWEST`], allocating on its thread within a bound the test gives. A length or
//! count field that drives a reservation passes that bound.
//!
//! The edits suit text formats and binary ones: bits flipped, bytes set to delimiters, numbers set
//! to the edges of their widths, binary fields set alike, inputs cut short, ranges and lines taken
//! out or repeated, and splices of other inputs.
//!
//! `GG_MUTATIONS=N` runs N times as many mutations of each corpus, for a longer search than the
//! tests' few seconds.

use std::panic::{self, AssertUnwindSafe};
use std::time::{Duration, Instant};

use crate::Rng;

/// The longest one input may take to parse, each of three times, before it counts as a hang.
///
/// A parse of these inputs takes well under a millisecond, even in a debug build. A busy machine
/// can stall any one of them for seconds, but not the same one again and again. A loop on a length
/// field takes seconds each time or never ends.
const SLOWEST: Duration = Duration::from_secs(2);

/// What a number's digits become: the edges of the integers' widths and of the engine's bounds,
/// such as `TICKS` and `MAX_WORLD`, and numbers no integer holds.
const NUMBERS: &[&str] = &[
    "0",
    "1",
    "-1",
    "2",
    "16",
    "255",
    "256",
    "65535",
    "65536",
    "1048576",
    "16777216",
    "67108864",
    "1073741823",
    "1073741824",
    "2147483647",
    "2147483648",
    "4294967295",
    "4294967296",
    "140737488355327",
    "140737488355328",
    "9223372036854775807",
    "9223372036854775808",
    "18446744073709551615",
    "18446744073709551616",
    "-9223372036854775808",
    "340282366920938463463374607431768211456",
    "1e308",
    "NaN",
];

/// What a byte becomes: the delimiters of the engine's texts, and edges of UTF-8 and of a byte.
const BYTES: &[u8] = b"\0\n\r\t \"\\-+.,:;()[]{}0129afz\x7f\x80\xbf\xc0\xe2\xf0\xff";

/// What a binary field of 1, 2, 4 or 8 bytes becomes, cut to its width.
const FIELDS: &[u64] = &[
    0,
    1,
    0x7f,
    0x80,
    0xff,
    0x7fff,
    0xffff,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    1 << 32,
    1 << 47,
    i64::MAX as u64,
    u64::MAX,
];

/// The longest a mutation grows past its input, in bytes, beside doubling it.
const GROWTH: usize = 4096;

/// Mutations of inputs, drawn from a seed.
pub(crate) struct Mutator {
    rng: Rng,
}

impl Mutator {
    pub(crate) fn new(seed: u64) -> Self {
        Self {
            rng: Rng::new(seed),
        }
    }

    /// A mutation of `input`: one to four edits, where a splice takes from `corpus` or `input`.
    ///
    /// It holds at most twice `input`'s bytes and [`GROWTH`] more.
    pub(crate) fn mutate(&mut self, input: &[u8], corpus: &[&[u8]]) -> Vec<u8> {
        let mut out = input.to_vec();
        let most = 2 * input.len() + GROWTH;
        for _ in 0..=self.rng.below(4) {
            self.edit(&mut out, corpus);
            out.truncate(most);
        }
        out
    }

    fn edit(&mut self, out: &mut Vec<u8>, corpus: &[&[u8]]) {
        let len = out.len();
        if len == 0 {
            out.push(*self.rng.pick(BYTES).expect("bytes"));
            return;
        }
        let at = self.rng.below(len);
        match self.rng.below(10) {
            0 => out[at] ^= 1 << self.rng.below(8),
            1 => out[at] = *self.rng.pick(BYTES).expect("bytes"),
            2 => out.insert(at, *self.rng.pick(BYTES).expect("bytes")),
            3 | 4 => self.number(out),
            5 => self.field(out, at),
            6 => out.truncate(at),
            7 => {
                let end = (at + 1 + self.rng.below(64)).min(len);
                out.drain(at..end);
            }
            8 => self.line(out),
            _ => {
                let own;
                let from: &[u8] = match self.rng.pick(corpus) {
                    Some(&from) if self.rng.chance(0.75) => from,
                    _ => {
                        own = out.clone();
                        &own
                    }
                };
                if from.is_empty() {
                    return;
                }
                let start = self.rng.below(from.len());
                let end = (start + 1 + self.rng.below(256)).min(from.len());
                let piece = from[start..end].to_vec();
                // Over what was there, or between.
                let over = if self.rng.chance(0.5) {
                    (at + piece.len()).min(len)
                } else {
                    at
                };
                out.splice(at..over, piece);
            }
        }
    }

    /// Sets a run of digits to one of [`NUMBERS`], or to one more or less, or adds a number where
    /// there is none.
    fn number(&mut self, out: &mut Vec<u8>) {
        let mut runs = Vec::new();
        let mut at = 0;
        while at < out.len() {
            if out[at].is_ascii_digit() {
                let start = at;
                while at < out.len() && out[at].is_ascii_digit() {
                    at += 1;
                }
                runs.push(start..at);
            } else {
                at += 1;
            }
        }
        let Some(run) = self.rng.pick(&runs).cloned() else {
            let at = self.rng.below(out.len() + 1);
            let number = self.rng.pick(NUMBERS).expect("numbers");
            out.splice(at..at, number.bytes());
            return;
        };
        let number = match self.rng.below(3) {
            0 => {
                let digits = std::str::from_utf8(&out[run.clone()]).expect("ASCII digits");
                match digits.parse::<u128>() {
                    Ok(number) => (number + 1).to_string(),
                    Err(_) => digits.to_owned(),
                }
            }
            1 => {
                let digits = std::str::from_utf8(&out[run.clone()]).expect("ASCII digits");
                match digits.parse::<u128>() {
                    Ok(number) => number.saturating_sub(1).to_string(),
                    Err(_) => digits.to_owned(),
                }
            }
            _ => (*self.rng.pick(NUMBERS).expect("numbers")).to_owned(),
        };
        out.splice(run, number.into_bytes());
    }

    /// Sets the 1, 2, 4 or 8 bytes at `at`, or fewer at the end, to one of [`FIELDS`], in either
    /// order: a binary length, count or tag.
    fn field(&mut self, out: &mut [u8], at: usize) {
        let width = 1 << self.rng.below(4);
        let value = *self.rng.pick(FIELDS).expect("fields");
        let bytes = if self.rng.chance(0.5) {
            value.to_le_bytes()
        } else {
            let mut bytes = value.to_be_bytes();
            bytes.rotate_left(8 - width);
            bytes
        };
        let end = (at + width).min(out.len());
        out[at..end].copy_from_slice(&bytes[..end - at]);
    }

    /// Takes a line out, or repeats it, or swaps it with the next.
    fn line(&mut self, out: &mut Vec<u8>) {
        let mut starts = vec![0];
        starts
            .extend((out.iter().enumerate()).filter_map(|(at, &b)| (b == b'\n').then_some(at + 1)));
        starts.retain(|&start| start < out.len());
        let line = self.rng.below(starts.len());
        let start = starts[line];
        let end = starts.get(line + 1).copied().unwrap_or(out.len());
        match self.rng.below(3) {
            0 => {
                out.drain(start..end);
            }
            1 => {
                let repeated = out[start..end].to_vec();
                out.splice(start..start, repeated);
            }
            _ => {
                let after = starts.get(line + 2).copied().unwrap_or(out.len());
                out[start..after].rotate_left(end - start);
            }
        }
    }
}

/// Runs `parse` on each of `corpus`'s inputs as it is, then on `iterations` mutations of them drawn
/// from `seed`.
///
/// # Panics
///
/// Naming the seed, the iteration and the input, where `parse`:
///
/// - panics;
/// - takes past [`SLOWEST`];
/// - allocates on its thread past `most` bytes, given the input's length.
pub(crate) fn fuzz(
    seed: u64,
    corpus: &[&[u8]],
    iterations: usize,
    most: impl Fn(usize) -> u64,
    mut parse: impl FnMut(&[u8]),
) {
    assert!(!corpus.is_empty(), "a corpus to mutate");
    let times = std::env::var("GG_MUTATIONS").ok();
    let times = times.and_then(|times| times.parse::<usize>().ok());
    let iterations = iterations * times.unwrap_or(1);
    let mut mutator = Mutator::new(seed);
    for iteration in 0..corpus.len() + iterations {
        let input = match corpus.get(iteration) {
            Some(input) => input.to_vec(),
            None => {
                let input = *mutator.rng.pick(corpus).expect("a corpus");
                mutator.mutate(input, corpus)
            }
        };
        let start = Instant::now();
        let parsed = panic::catch_unwind(AssertUnwindSafe(|| {
            crate::allocations::bytes(|| parse(&input))
        }));
        let mut took = start.elapsed();
        let shown = || shown(&input);
        let bytes = match parsed {
            Ok((bytes, ())) => bytes,
            Err(panic) => {
                let why = (panic.downcast_ref::<String>().map(String::as_str))
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("a panic");
                panic!(
                    "input {iteration} of seed {seed} panicked: {why}\nthe input: {}",
                    shown()
                );
            }
        };
        for _ in 0..2 {
            if took < SLOWEST {
                break;
            }
            let start = Instant::now();
            parse(&input);
            took = took.min(start.elapsed());
        }
        assert!(
            took < SLOWEST,
            "input {iteration} of seed {seed} took {took:?}\nthe input: {}",
            shown()
        );
        let most = most(input.len());
        assert!(
            bytes <= most,
            "input {iteration} of seed {seed}, of {} bytes, allocated {bytes} bytes, past {most}\n\
             the input: {}",
            input.len(),
            shown()
        );
    }
}

/// `input` as escaped ASCII, cut at 4 KiB.
fn shown(input: &[u8]) -> String {
    let cut = &input[..input.len().min(4096)];
    let mut shown = cut.escape_ascii().to_string();
    if cut.len() < input.len() {
        shown.push_str(&format!("... ({} bytes)", input.len()));
    }
    shown
}

#[cfg(test)]
mod tests {
    use gg_core::math::DVec3;

    use super::*;
    use crate::Context;
    use crate::ecs::Budget;

    /// A seed gives the same mutations each time, and each keeps within its bound.
    #[test]
    fn a_seed_mutates_alike_each_time_within_its_bound() {
        let corpus: [&[u8]; 2] = [b"world 12 16 0 5000 345\nend\n", b"\x00\x01\x02\x03"];
        let draw = |seed| {
            let mut mutator = Mutator::new(seed);
            let mutated: Vec<Vec<u8>> = (0..1000)
                .map(|n| mutator.mutate(corpus[n % 2], &corpus))
                .collect();
            mutated
        };
        let (first, again) = (draw(7), draw(7));
        assert_eq!(first, again);
        assert_ne!(first, draw(8));
        for (n, mutated) in first.iter().enumerate() {
            assert!(mutated.len() <= 2 * corpus[n % 2].len() + GROWTH);
        }
        // Most differ from their inputs.
        let same = (first.iter().enumerate()).filter(|(n, mutated)| **mutated == corpus[n % 2]);
        assert!(same.count() < 100);
    }

    /// A parse that panics, or that allocates past its bound, fails naming its input.
    #[test]
    fn a_failure_names_its_input() {
        let corpus: [&[u8]; 1] = [b"7"];
        let panicked = panic::catch_unwind(|| {
            fuzz(
                1,
                &corpus,
                10,
                |_| u64::MAX,
                |input| {
                    assert!(input != b"7", "no seven");
                },
            );
        });
        let panic = panicked.expect_err("it panicked");
        let message = panic.downcast_ref::<String>().expect("a message");
        assert!(message.contains("input 0 of seed 1 panicked"), "{message}");
        let allocated = panic::catch_unwind(|| {
            fuzz(
                1,
                &corpus,
                10,
                |_| 1024,
                |_| {
                    std::hint::black_box(vec![0u8; 1 << 20]);
                },
            );
        });
        let panic = allocated.expect_err("it allocated past its bound");
        let message = panic.downcast_ref::<String>().expect("a message");
        assert!(message.contains("past 1024"), "{message}");
    }

    /// A world of sprites, some under a parent, and 2D bodies, as a host sends it.
    fn sent_world() -> Context {
        use crate::{BodyType, BoxCollider2D, RigidBody2D, Sprite, Transform};

        let mut saved = Context::seeded(1);
        let world = saved.world_mut();
        let parent = world.spawn((Transform::IDENTITY, Sprite::default()));
        for n in 0..6 {
            let at = Transform::from_translation(DVec3::splat(f64::from(n)));
            let child = world.spawn((at, Sprite::default()));
            if n % 2 == 0 {
                world.set_parent(child, Some(parent)).expect("no cycle");
            }
        }
        let body = RigidBody2D {
            body_type: BodyType::Dynamic,
            ..RigidBody2D::default()
        };
        for n in 0..3 {
            let at = Transform::from_translation(DVec3::splat(f64::from(n) * 2.0));
            world.spawn((at, body, BoxCollider2D::default()));
        }
        saved
    }

    /// A snapshot another run sent is read and restored, or refused, without a panic at any bytes.
    ///
    /// Its world loads within the budget of a world from another run, and allocates in proportion
    /// to its bytes, whatever counts and lengths they name.
    #[test]
    fn hostile_snapshots_fail_without_a_panic() {
        use crate::luau::ModText;
        use crate::scene_files::{Open, SceneFile};
        use crate::snapshot::{Of, Run, Snapshot};

        let saved = sent_world();
        let author = "scenes/a.ron".to_owned();
        let scene = SceneFile::new(
            author.clone().into(),
            author,
            "(entities: {\n})\n".to_owned(),
        );
        let scripts = [(
            "scripts/spin.luau".to_owned(),
            "return gg.declare(\"Spin\", {})\n".to_owned(),
        )];
        let mods = [ModText {
            manifest: "(name: \"rainbow\")\n".to_owned(),
            files: vec![("a.luau".to_owned(), "return 1\n".to_owned())],
        }];
        let open = Open::default();
        let of = Of {
            world: saved.world(),
            scenes: std::slice::from_ref(&scene),
            cached: &[],
            open: &open,
            scripts: &scripts,
            mods: &mods,
            seen: None,
            took: false,
            sent: true,
            exposure: None,
        };
        let file = crate::snapshot::write(&of, &Run::Playing, "Tested", &[], 9).expect("written");
        let empty = Context::seeded(2).world().clone();
        let mut restored = 0;
        let most = |len: usize| (16 << 20) + 4096 * len as u64;
        fuzz(12, &[&file], 4000, most, |input| {
            let from = "a test".to_owned();
            let Ok(snapshot) = Snapshot::sent(input.to_vec(), from, "Tested") else {
                return;
            };
            let mut world = empty.clone();
            restored += usize::from(snapshot.restore(&mut world, &[]).is_ok());
        });
        assert!(restored > 50, "{restored} restored");
    }

    /// A world's text from another run, as a joiner reads its host's parted world and a client its
    /// server's state, loads or is refused without a panic at any bytes.
    ///
    /// It loads within the budget of a world from another run, and allocates in proportion to its
    /// bytes, whatever counts and lengths they name.
    #[test]
    fn hostile_world_texts_fail_without_a_panic() {
        let saved = sent_world();
        let mut text = String::new();
        saved.world().save_whole(&mut text).expect("saved");
        let empty = Context::seeded(2).world().clone();
        let mut loaded = 0;
        let most = |len: usize| (16 << 20) + 4096 * len as u64;
        fuzz(13, &[text.as_bytes()], 2000, most, |input| {
            let Ok(text) = std::str::from_utf8(input) else {
                return;
            };
            let mut world = empty.clone();
            let lines = (1..).zip(text.lines());
            let budget = Budget::another_run();
            if world.load_whole_within(lines, true, &budget).is_ok() {
                loaded += 1;
                let _ = world.difference(saved.world());
            }
        });
        assert!(loaded > 50, "{loaded} loaded");
    }
}
