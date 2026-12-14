//! Script runs: text split where its script changes, as a shaper takes it.

use std::ops::Range;

use crate::{Bracket, Script, bracket, script};

/// The opening brackets [`script_runs`] holds to pair; past it, the oldest are dropped.
const OPENINGS: usize = 64;

/// Splits `text` into runs of one script each, in text order, calling `run` with each one's bytes
/// and script.
///
/// - COMMON, INHERITED and UNKNOWN characters are weak: they join the run they're in, and leading
///   ones take the first strong script after them. Text of weak characters only is one COMMON run.
/// - A closing paired bracket (BidiBrackets.txt) takes its opening bracket's script, as ICU's
///   script runs do, so that a pair around another script's text is shaped as one script. It
///   pairs as BD16 pairs, with the latest opening that matches it among the 64 latest.
/// - It allocates nothing.
pub fn script_runs(text: &str, mut run: impl FnMut(Range<usize>, Script)) {
    // The openings held, in a ring: each one's bracket, as `Bracket::opening` has it, and the
    // script of its run, `None` while that run has no strong script.
    let mut openings = [(0u32, None::<Script>); OPENINGS];
    // The slot of the next opening, and how many the ring holds.
    let mut next = 0;
    let mut held = 0;
    let mut start = 0;
    let mut current: Option<Script> = None;
    for (offset, character) in text.char_indices() {
        let found = bracket(character);
        let mut strong = Some(script(character)).filter(|script| !script.is_weak());
        if let Some(Bracket {
            opening,
            opens: false,
        }) = found
        {
            let slot = |depth: usize| (next + OPENINGS - 1 - depth) % OPENINGS;
            if let Some(depth) = (0..held).find(|&depth| openings[slot(depth)].0 == opening) {
                strong = openings[slot(depth)].1;
                // The opening, and those after it that nothing closed.
                next = (next + OPENINGS - (depth + 1)) % OPENINGS;
                held -= depth + 1;
            }
        }
        match (current, strong) {
            (_, None) => {}
            (None, Some(strong)) => {
                current = Some(strong);
                for (_, script) in &mut openings {
                    if script.is_none() {
                        *script = current;
                    }
                }
            }
            (Some(script), Some(strong)) if script == strong => {}
            (Some(script), Some(strong)) => {
                run(start..offset, script);
                start = offset;
                current = Some(strong);
            }
        }
        if let Some(Bracket {
            opening,
            opens: true,
        }) = found
        {
            openings[next] = (opening, current);
            next = (next + 1) % OPENINGS;
            held = (held + 1).min(OPENINGS);
        }
    }
    if start < text.len() {
        run(start..text.len(), current.unwrap_or(Script::COMMON));
    }
}
