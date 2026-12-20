//! UAX #9's rules from X1 to L2, over a paragraph's classes.
//!
//! The rules run on each character's class, so the conformance tests of classes alone run them as
//! text does. A character that X9 removes stays in the buffers, skipped by every later rule except
//! L1, which counts it as part of the whitespace around it.

use std::ops::Range;

use crate::{Class, Direction, bracket, first_strong};

/// The deepest embedding level the explicit rules reach, BD2's max_depth.
const MAX_DEPTH: u8 = 125;

/// The most entries the directional status stack holds, max_depth + 2, as X1 sizes it.
const STATUS_STACK: usize = MAX_DEPTH as usize + 2;

/// The opening brackets BD16 holds while it pairs them.
const BRACKET_STACK: usize = 63;

/// In [`Bidi::matches`]: no match.
const NONE: usize = usize::MAX;

/// A run of characters at one embedding level, in a paragraph's visual order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Its bytes in the text.
    pub bytes: Range<usize>,
    /// Its embedding level: even runs left to right, odd ones right to left.
    pub level: u8,
}

impl Run {
    /// Its direction, by its level: right to left where it's odd.
    pub fn direction(&self) -> Direction {
        if self.level % 2 == 1 {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        }
    }
}

/// Resolves paragraphs' embedding levels and orders their runs for display, by UAX #9.
///
/// Its buffers are cleared for each paragraph, never shrunk, and reserved for the paragraph's
/// bytes. So resolving a text no longer, in bytes, than one resolved before allocates nothing.
#[derive(Clone, Debug, Default)]
pub struct Bidi {
    /// Each character's class, from the tables.
    classes: Vec<Class>,
    /// Each character's paired bracket: 0 for none, else its pair's opening bracket, shifted left,
    /// with 1 for a closing one. Only characters of class ON have one.
    brackets: Vec<u32>,
    /// Each character's bytes in UTF-8.
    widths: Vec<u8>,
    /// Each character's starting byte offset in the resolved text, plus the total byte length.
    offsets: Vec<usize>,
    /// Each paragraph's character range and base embedding level.
    para_ranges: Vec<(Range<usize>, u8)>,
    /// A single wrapped line's levels after rule L1, copied from `levels`.
    line_levels: Vec<u8>,
    /// Each character's type, as the rules change it: its class, with each FSI as LRI or RLI.
    types: Vec<Class>,
    /// Each character's embedding level: the explicit rules', then the implicit ones', then L1's.
    levels: Vec<u8>,
    /// Each isolate initiator's matching PDI, and each PDI's initiator, by BD9; [`NONE`] elsewhere.
    matches: Vec<usize>,
    /// The isolate initiators open, while BD9 matches them.
    open: Vec<usize>,
    /// The paragraph's level runs, BD7's, by their first and last characters that X9 keeps.
    level_runs: Vec<(usize, usize)>,
    /// The characters of the isolating run sequence the rules are on, BD13's.
    sequence: Vec<usize>,
    /// Their types, as the weak and neutral rules change them.
    sequence_types: Vec<Class>,
    /// The sequence's bracket pairs, BD16's, by their positions in it.
    pairs: Vec<(usize, usize)>,
    /// What [`Bidi::runs`] returns.
    runs: Vec<Run>,
}

impl Bidi {
    /// Resolves the levels of `text`, a paragraph, and returns its direction.
    ///
    /// It applies rules X1 to I2, and L1 with the paragraph taken as one line. `direction` `None`
    /// finds the paragraph's by rules P2 and P3, as [`crate::direction`] does: left to right
    /// without a strong character.
    ///
    /// A paragraph separator before the end starts another paragraph of the same direction, where
    /// embeddings, isolates and bracket pairs start again.
    pub fn resolve(&mut self, text: &str, direction: Option<Direction>) -> Direction {
        let direction = self.resolve_paragraphs(text, direction);
        self.apply_l1_all();
        direction
    }

    /// Resolves the levels of `text` through rule I2, before rule L1, and returns its direction.
    ///
    /// Pair with [`Bidi::line_runs`] to reorder wrapped visual lines with rule L1 applied to each
    /// line independently while preserving whole-paragraph embeddings, isolates and bracket pairs.
    /// `direction` `None` finds the paragraph's by rules P2 and P3, left to right without a strong
    /// character.
    pub fn resolve_paragraphs(&mut self, text: &str, direction: Option<Direction>) -> Direction {
        self.clear(text.len());
        let mut offset = 0usize;
        for character in text.chars() {
            let class = crate::class(character);
            let bracket = if class == Class::ON {
                bracket(character).map_or(0, |found| found.opening << 1 | u32::from(!found.opens))
            } else {
                0
            };
            let width = character.len_utf8() as u8;
            self.classes.push(class);
            self.brackets.push(bracket);
            self.widths.push(width);
            self.offsets.push(offset);
            offset += usize::from(width);
        }
        self.offsets.push(offset);
        self.paragraphs_until_i2(direction)
    }

    /// Resolves a paragraph of `classes` alone, without brackets, as BidiTest.txt's cases are.
    #[cfg(test)]
    pub(crate) fn resolve_classes(
        &mut self,
        classes: &[Class],
        direction: Option<Direction>,
    ) -> Direction {
        self.clear(classes.len());
        self.classes.extend_from_slice(classes);
        self.brackets.resize(classes.len(), 0);
        self.widths.resize(classes.len(), 1);
        self.offsets.extend(0..=classes.len());
        let direction = self.paragraphs_until_i2(direction);
        self.apply_l1_all();
        direction
    }

    /// Each character's level, in text order, after rule L1 (or after rule I2 following
    /// [`Bidi::resolve_paragraphs`]).
    ///
    /// A character that rule X9 removes, such as an embedding's initiator, takes the level of the
    /// character before it, or the paragraph's at the start: so it never splits a run.
    pub fn levels(&self) -> &[u8] {
        &self.levels
    }

    /// The paragraph's runs as one line, in visual order from left to right, by rule L2.
    ///
    /// Each run is a longest stretch of characters at one level, by its bytes in the text: every
    /// byte is in exactly one run. A right-to-left run's characters display in reverse. Empty text
    /// has none.
    pub fn runs(&mut self) -> &[Run] {
        build_runs(&self.levels, &self.widths, 0, &mut self.runs);
        &self.runs
    }

    /// The runs of the visual line `bytes` in the last [`Bidi::resolve_paragraphs`] text, in
    /// visual order from left to right.
    ///
    /// Applies rule L1 to the slice without mutating the paragraph's resolved levels, then
    /// reorders runs by rule L2. Returned byte ranges are relative to the resolved text and stay
    /// within `bytes`, excluding any character straddling `bytes.start` or `bytes.end`. An empty
    /// range clears the runs buffer and returns `&[]`.
    pub fn line_runs(&mut self, bytes: Range<usize>) -> &[Run] {
        if bytes.is_empty() || self.levels.is_empty() {
            self.runs.clear();
            return &self.runs;
        }
        let len = self.levels.len();
        let c_start = self
            .offsets
            .binary_search(&bytes.start)
            .unwrap_or_else(|i| i)
            .min(len);
        let c_end = self
            .offsets
            .binary_search(&bytes.end)
            .unwrap_or_else(|i| i.saturating_sub(1))
            .min(len);
        if c_start >= c_end {
            self.runs.clear();
            return &self.runs;
        }
        self.line_levels.clear();
        self.line_levels
            .extend_from_slice(&self.levels[c_start..c_end]);
        let first_para = self
            .para_ranges
            .partition_point(|(range, _)| range.end <= c_start);
        for &(ref range, para_level) in &self.para_ranges[first_para..] {
            if range.start >= c_end {
                break;
            }
            let lo = range.start.max(c_start);
            let hi = range.end.min(c_end);
            let local = (lo - c_start)..(hi - c_start);
            apply_l1(
                &self.classes[lo..hi],
                &mut self.line_levels[local],
                para_level,
            );
        }
        build_runs(
            &self.line_levels,
            &self.widths[c_start..c_end],
            self.offsets[c_start],
            &mut self.runs,
        );
        &self.runs
    }

    /// Empties the buffers, with room for `length` characters.
    fn clear(&mut self, length: usize) {
        self.classes.clear();
        self.classes.reserve(length);
        self.brackets.clear();
        self.brackets.reserve(length);
        self.widths.clear();
        self.widths.reserve(length);
        self.offsets.clear();
        self.offsets.reserve(length + 1);
        self.para_ranges.clear();
        self.para_ranges.reserve(length);
        self.line_levels.clear();
        self.line_levels.reserve(length);
        self.types.clear();
        self.types.reserve(length);
        self.levels.clear();
        self.levels.reserve(length);
        self.matches.clear();
        self.matches.reserve(length);
        self.open.clear();
        self.open.reserve(length);
        self.level_runs.clear();
        self.level_runs.reserve(length);
        self.sequence.clear();
        self.sequence.reserve(length);
        self.sequence_types.clear();
        self.sequence_types.reserve(length);
        // Each pair takes two characters.
        self.pairs.clear();
        self.pairs.reserve(length / 2);
        self.runs.clear();
        self.runs.reserve(length);
    }

    /// Resolves the characters' levels through rule I2, each paragraph's apart, and returns their
    /// direction.
    fn paragraphs_until_i2(&mut self, direction: Option<Direction>) -> Direction {
        let direction = direction
            .or_else(|| first_strong(self.classes.iter().copied()))
            .unwrap_or(Direction::LeftToRight);
        let level = match direction {
            Direction::LeftToRight => 0,
            Direction::RightToLeft => 1,
        };
        let length = self.classes.len();
        self.types.extend_from_slice(&self.classes);
        self.levels.resize(length, level);
        self.matches.resize(length, NONE);
        let mut start = 0;
        while start < length {
            let separator = self.classes[start..]
                .iter()
                .position(|&class| class == Class::B);
            let end = separator.map_or(length, |separator| start + separator + 1);
            self.para_ranges.push((start..end, level));
            self.paragraph_until_i2(start..end, level);
            start = end;
        }
        direction
    }

    /// Applies rule L1 in place to every resolved paragraph.
    fn apply_l1_all(&mut self) {
        for index in 0..self.para_ranges.len() {
            let (ref range, level) = self.para_ranges[index];
            let range = range.clone();
            apply_l1(&self.classes[range.clone()], &mut self.levels[range], level);
        }
    }

    /// Resolves the levels of the paragraph of `characters` through rule I2, whose only paragraph
    /// separator can be its last character.
    fn paragraph_until_i2(&mut self, characters: Range<usize>, level: u8) {
        self.match_isolates(characters.clone());
        self.explicit(characters.clone(), level);
        self.find_level_runs(characters.clone());
        for run in 0..self.level_runs.len() {
            let (first, _) = self.level_runs[run];
            // A run that starts at a matched PDI continues its initiator's sequence.
            if self.classes[first] == Class::PDI && self.matches[first] != NONE {
                continue;
            }
            self.isolating_run_sequence(run, level);
        }
        self.implicit(characters);
    }

    /// Matches isolate initiators with PDIs, BD9, and takes each FSI as LRI or RLI, X5c.
    ///
    /// An FSI is RLI where the first strong character up to its matching PDI, or the paragraph's
    /// end, is R or AL, skipping nested isolates as P2 does. Each strong character counts for the
    /// innermost isolate open at it, so a paragraph takes one pass.
    fn match_isolates(&mut self, characters: Range<usize>) {
        self.open.clear();
        for index in characters.clone() {
            match self.classes[index] {
                Class::LRI | Class::RLI | Class::FSI => self.open.push(index),
                Class::PDI => {
                    if let Some(initiator) = self.open.pop() {
                        self.matches[initiator] = index;
                        self.matches[index] = initiator;
                    }
                }
                class @ (Class::L | Class::R | Class::AL) => {
                    if let Some(&initiator) = self.open.last()
                        && self.types[initiator] == Class::FSI
                    {
                        self.types[initiator] = if class == Class::L {
                            Class::LRI
                        } else {
                            Class::RLI
                        };
                    }
                }
                _ => {}
            }
        }
        // An FSI without a strong character before its matching PDI, or the paragraph's end, is
        // LRI.
        for index in characters {
            if self.types[index] == Class::FSI {
                self.types[index] = Class::LRI;
            }
        }
    }

    /// The explicit rules, X1 to X8: each character's embedding level, and its type under an
    /// override.
    fn explicit(&mut self, characters: Range<usize>, paragraph: u8) {
        let mut stack = [Status {
            level: paragraph,
            overridden: None,
            isolate: false,
        }; STATUS_STACK];
        let mut depth = 1;
        let mut overflow_isolates = 0usize;
        let mut overflow_embeddings = 0usize;
        let mut valid_isolates = 0usize;
        for index in characters {
            let top = stack[depth - 1];
            let class = self.types[index];
            match class {
                // X2 to X5.
                Class::RLE | Class::LRE | Class::RLO | Class::LRO => {
                    let level = if matches!(class, Class::RLE | Class::RLO) {
                        next_odd(top.level)
                    } else {
                        next_even(top.level)
                    };
                    let overridden = match class {
                        Class::RLO => Some(Class::R),
                        Class::LRO => Some(Class::L),
                        _ => None,
                    };
                    if level <= MAX_DEPTH
                        && overflow_isolates == 0
                        && overflow_embeddings == 0
                        && depth < STATUS_STACK
                    {
                        stack[depth] = Status {
                            level,
                            overridden,
                            isolate: false,
                        };
                        depth += 1;
                    } else if overflow_isolates == 0 {
                        overflow_embeddings += 1;
                    }
                    self.levels[index] = top.level;
                }
                // X5a to X5c: an FSI is LRI or RLI by now.
                Class::RLI | Class::LRI => {
                    self.levels[index] = top.level;
                    if let Some(overridden) = top.overridden {
                        self.types[index] = overridden;
                    }
                    let level = if class == Class::RLI {
                        next_odd(top.level)
                    } else {
                        next_even(top.level)
                    };
                    if level <= MAX_DEPTH
                        && overflow_isolates == 0
                        && overflow_embeddings == 0
                        && depth < STATUS_STACK
                    {
                        valid_isolates += 1;
                        stack[depth] = Status {
                            level,
                            overridden: None,
                            isolate: true,
                        };
                        depth += 1;
                    } else {
                        overflow_isolates += 1;
                    }
                }
                // X6a.
                Class::PDI => {
                    if overflow_isolates > 0 {
                        overflow_isolates -= 1;
                    } else if valid_isolates > 0 {
                        overflow_embeddings = 0;
                        while depth > 1 && !stack[depth - 1].isolate {
                            depth -= 1;
                        }
                        if depth > 1 {
                            depth -= 1;
                        }
                        valid_isolates -= 1;
                    }
                    let top = stack[depth - 1];
                    self.levels[index] = top.level;
                    if let Some(overridden) = top.overridden {
                        self.types[index] = overridden;
                    }
                }
                // X7: inside an isolate that overflowed, nothing.
                Class::PDF => {
                    if overflow_isolates == 0 && overflow_embeddings > 0 {
                        overflow_embeddings -= 1;
                    } else if overflow_isolates == 0 && !top.isolate && depth > 1 {
                        depth -= 1;
                    }
                    self.levels[index] = top.level;
                }
                // X8: the paragraph ends.
                Class::B => self.levels[index] = paragraph,
                // Removed by X9.
                Class::BN => self.levels[index] = top.level,
                // X6.
                _ => {
                    self.levels[index] = top.level;
                    if let Some(overridden) = top.overridden {
                        self.types[index] = overridden;
                    }
                }
            }
        }
    }

    /// The level runs of `characters`, BD7, by the characters X9 keeps.
    fn find_level_runs(&mut self, characters: Range<usize>) {
        self.level_runs.clear();
        let mut current: Option<(usize, usize)> = None;
        for index in characters {
            if removed(self.classes[index]) {
                continue;
            }
            current = match current {
                Some((first, last)) if self.levels[last] == self.levels[index] => {
                    Some((first, index))
                }
                Some(run) => {
                    self.level_runs.push(run);
                    Some((index, index))
                }
                None => Some((index, index)),
            };
        }
        self.level_runs.extend(current);
    }

    /// Resolves the types of the isolating run sequence that starts at level run `run`, X10: rules
    /// W1 to W7, N0, N1 and N2.
    fn isolating_run_sequence(&mut self, run: usize, paragraph: u8) {
        self.sequence.clear();
        let mut current = run;
        loop {
            let (first, last) = self.level_runs[current];
            let kept = (first..=last).filter(|&index| !removed(self.classes[index]));
            self.sequence.extend(kept);
            // A run that ends at an isolate initiator goes on at its matching PDI, which starts a
            // level run: the isolate between them is higher.
            if !initiator(self.classes[last]) || self.matches[last] == NONE {
                break;
            }
            let pdi = self.matches[last];
            match self
                .level_runs
                .binary_search_by_key(&pdi, |&(first, _)| first)
            {
                Ok(next) => current = next,
                Err(_) => break,
            }
        }
        let (first, _) = self.level_runs[run];
        let (_, last) = self.level_runs[current];
        let level = self.levels[first];
        // X10's sos and eos: by the higher of the sequence's level and its neighbors'.
        let before = match run.checked_sub(1) {
            Some(previous) => self.levels[self.level_runs[previous].1],
            None => paragraph,
        };
        let after = match self.level_runs.get(current + 1) {
            Some(&(next, _)) if !initiator(self.classes[last]) => self.levels[next],
            _ => paragraph,
        };
        let sos = direction_of(level.max(before));
        let eos = direction_of(level.max(after));
        let embedding = direction_of(level);

        let types = &mut self.sequence_types;
        types.clear();
        types.extend(self.sequence.iter().map(|&index| self.types[index]));
        weak(types, sos);
        // N0 reads the types before W1 from `self.types`, which this sequence's changes reach only
        // below.
        pair_brackets(types, &self.sequence, &self.brackets, &mut self.pairs);
        brackets(
            types,
            &self.sequence,
            &self.types,
            &self.pairs,
            sos,
            embedding,
        );
        neutral(types, sos, eos, embedding);
        for (&index, &resolved) in self.sequence.iter().zip(types.iter()) {
            self.types[index] = resolved;
        }
    }

    /// The implicit rules, I1 and I2: each character's level from its resolved type.
    fn implicit(&mut self, characters: Range<usize>) {
        for index in characters {
            if removed(self.classes[index]) {
                continue;
            }
            let level = self.levels[index];
            let raise = match (level % 2 == 1, self.types[index]) {
                (false, Class::R) => 1,
                (false, Class::AN | Class::EN) => 2,
                (true, Class::L | Class::EN | Class::AN) => 1,
                _ => 0,
            };
            self.levels[index] = level + raise;
        }
    }
}

/// Rule L1 over a single line slice, then the levels of the characters X9 removed.
///
/// Separators take `paragraph`, and so does whitespace before them and at the slice's end, by the
/// characters' classes. Characters X9 removed are part of that whitespace, and elsewhere take the
/// level of the character before them (or `paragraph` at the slice's start).
fn apply_l1(classes: &[Class], levels: &mut [u8], paragraph: u8) {
    let mut trailing = true;
    for index in (0..classes.len()).rev() {
        match classes[index] {
            Class::S | Class::B => {
                levels[index] = paragraph;
                trailing = true;
            }
            Class::WS | Class::LRI | Class::RLI | Class::FSI | Class::PDI => {
                if trailing {
                    levels[index] = paragraph;
                }
            }
            class if removed(class) => {}
            _ => trailing = false,
        }
    }
    for index in 0..classes.len() {
        if removed(classes[index]) {
            levels[index] = match index.checked_sub(1) {
                Some(before) => levels[before],
                None => paragraph,
            };
        }
    }
}

/// Groups `levels` into runs starting at `start_byte` and reorders them by rule L2.
fn build_runs(levels: &[u8], widths: &[u8], start_byte: usize, runs: &mut Vec<Run>) {
    runs.clear();
    let mut start = start_byte;
    let mut end = start_byte;
    for (index, (&level, &width)) in levels.iter().zip(widths).enumerate() {
        if index > 0 && level != levels[index - 1] {
            let level = levels[index - 1];
            runs.push(Run {
                bytes: start..end,
                level,
            });
            start = end;
        }
        end += usize::from(width);
    }
    if let Some(&level) = levels.last() {
        runs.push(Run {
            bytes: start..end,
            level,
        });
    }
    // L2: from the highest level to the lowest odd one, each stretch of runs at that level or
    // above reverses.
    let lowest = levels.iter().copied().min().unwrap_or(0);
    let highest = levels.iter().copied().max().unwrap_or(0);
    for level in ((lowest | 1)..=highest).rev() {
        let mut index = 0;
        while index < runs.len() {
            if runs[index].level < level {
                index += 1;
                continue;
            }
            let from = index;
            while index < runs.len() && runs[index].level >= level {
                index += 1;
            }
            runs[from..index].reverse();
        }
    }
}

/// An entry of the directional status stack, X1.
#[derive(Clone, Copy)]
struct Status {
    level: u8,
    /// The override's type, L or R, if it's an override's.
    overridden: Option<Class>,
    isolate: bool,
}

/// The least odd level above `level`.
fn next_odd(level: u8) -> u8 {
    (level + 1) | 1
}

/// The least even level above `level`.
fn next_even(level: u8) -> u8 {
    (level + 2) & !1
}

/// L or R, by the parity of `level`.
fn direction_of(level: u8) -> Class {
    if level % 2 == 1 { Class::R } else { Class::L }
}

/// Whether X9 removes characters of `class`: embeddings' and overrides' formatting characters, and
/// boundary neutrals.
pub(crate) fn removed(class: Class) -> bool {
    matches!(
        class,
        Class::RLE | Class::LRE | Class::RLO | Class::LRO | Class::PDF | Class::BN
    )
}

/// Whether `class` is an isolate initiator's.
fn initiator(class: Class) -> bool {
    matches!(class, Class::LRI | Class::RLI | Class::FSI)
}

/// The strong direction `class` counts as for N0 to N2, which take numbers as R.
fn strong(class: Class) -> Option<Class> {
    match class {
        Class::L => Some(Class::L),
        Class::R | Class::AL | Class::EN | Class::AN => Some(Class::R),
        _ => None,
    }
}

/// Whether N1 and N2 resolve `class`: separators, whitespace, other neutrals and isolates.
fn neutral_class(class: Class) -> bool {
    matches!(
        class,
        Class::B
            | Class::S
            | Class::WS
            | Class::ON
            | Class::LRI
            | Class::RLI
            | Class::FSI
            | Class::PDI
    )
}

/// The weak rules, W1 to W7, over a sequence's `types`.
fn weak(types: &mut [Class], sos: Class) {
    // W1: a mark takes the type before it, ON after an isolate's initiator or PDI.
    let mut previous = sos;
    for class in types.iter_mut() {
        if *class == Class::NSM {
            *class = match previous {
                Class::LRI | Class::RLI | Class::FSI | Class::PDI => Class::ON,
                previous => previous,
            };
        }
        previous = *class;
    }
    // W2: a European number after an Arabic letter is an Arabic number. W3: Arabic letters are R.
    let mut last_strong = sos;
    for class in types.iter_mut() {
        match *class {
            Class::L | Class::R => last_strong = *class,
            Class::AL => {
                last_strong = Class::AL;
                *class = Class::R;
            }
            Class::EN if last_strong == Class::AL => *class = Class::AN,
            _ => {}
        }
    }
    // W4: one separator between two numbers of a type takes it. A change here never makes the
    // next character a separator between numbers, so one pass does.
    for index in 1..types.len().saturating_sub(1) {
        let (before, after) = (types[index - 1], types[index + 1]);
        match types[index] {
            Class::ES if before == Class::EN && after == Class::EN => types[index] = Class::EN,
            Class::CS if before == after && matches!(before, Class::EN | Class::AN) => {
                types[index] = before;
            }
            _ => {}
        }
    }
    // W5: terminators beside a European number are European numbers.
    let mut index = 0;
    while index < types.len() {
        if types[index] != Class::ET {
            index += 1;
            continue;
        }
        let from = index;
        while index < types.len() && types[index] == Class::ET {
            index += 1;
        }
        let before = from.checked_sub(1).map(|before| types[before]);
        let after = types.get(index).copied();
        if before == Some(Class::EN) || after == Some(Class::EN) {
            types[from..index].fill(Class::EN);
        }
    }
    // W6: other separators and terminators are neutral.
    for class in types.iter_mut() {
        if matches!(*class, Class::ES | Class::ET | Class::CS) {
            *class = Class::ON;
        }
    }
    // W7: a European number after L is L.
    let mut last_strong = sos;
    for class in types.iter_mut() {
        match *class {
            Class::L | Class::R => last_strong = *class,
            Class::EN if last_strong == Class::L => *class = Class::L,
            _ => {}
        }
    }
}

/// BD16: a sequence's bracket pairs, by their positions in it, sorted by their opening brackets.
///
/// A bracket counts while its type is ON, as BD14 and BD15 say: not under an override. Pairing
/// stops at an opening bracket that finds the stack full, keeping the pairs found before it.
fn pair_brackets(
    types: &[Class],
    sequence: &[usize],
    brackets: &[u32],
    pairs: &mut Vec<(usize, usize)>,
) {
    pairs.clear();
    let mut stack = [(0u32, 0usize); BRACKET_STACK];
    let mut depth = 0;
    for (position, &index) in sequence.iter().enumerate() {
        let bracket = brackets[index];
        if bracket == 0 || types[position] != Class::ON {
            continue;
        }
        let opening = bracket >> 1;
        if bracket & 1 == 0 {
            if depth == BRACKET_STACK {
                break;
            }
            stack[depth] = (opening, position);
            depth += 1;
        } else if let Some(found) = stack[..depth]
            .iter()
            .rposition(|&(open, _)| open == opening)
        {
            pairs.push((stack[found].1, position));
            depth = found;
        }
    }
    pairs.sort_unstable();
}

/// N0: each bracket pair takes the direction of the strong types inside it, by its context where
/// they oppose the embedding's.
///
/// `explicit` holds each character's type before W1, for the marks after a bracket.
fn brackets(
    types: &mut [Class],
    sequence: &[usize],
    explicit: &[Class],
    pairs: &[(usize, usize)],
    sos: Class,
    embedding: Class,
) {
    for &(open, close) in pairs {
        let mut inside = None;
        for &class in &types[open + 1..close] {
            match strong(class) {
                Some(found) if found == embedding => {
                    inside = Some(found);
                    break;
                }
                Some(found) => inside = Some(found),
                None => {}
            }
        }
        let direction = match inside {
            None => continue,
            Some(found) if found == embedding => embedding,
            Some(opposite) => {
                let before = types[..open].iter().rev().find_map(|&class| strong(class));
                if before.unwrap_or(sos) == opposite {
                    opposite
                } else {
                    embedding
                }
            }
        };
        for bracket in [open, close] {
            types[bracket] = direction;
            // Marks after a bracket that changed take its type.
            for position in bracket + 1..types.len() {
                if explicit[sequence[position]] != Class::NSM {
                    break;
                }
                types[position] = direction;
            }
        }
    }
}

/// N1 and N2: each stretch of neutrals takes the direction on both its sides where they agree,
/// else the embedding's.
fn neutral(types: &mut [Class], sos: Class, eos: Class, embedding: Class) {
    let mut index = 0;
    while index < types.len() {
        if !neutral_class(types[index]) {
            index += 1;
            continue;
        }
        let from = index;
        while index < types.len() && neutral_class(types[index]) {
            index += 1;
        }
        let before = match from.checked_sub(1) {
            Some(before) => strong(types[before]).unwrap_or(embedding),
            None => sos,
        };
        let after = match types.get(index) {
            Some(&after) => strong(after).unwrap_or(embedding),
            None => eos,
        };
        let direction = if before == after { before } else { embedding };
        types[from..index].fill(direction);
    }
}
