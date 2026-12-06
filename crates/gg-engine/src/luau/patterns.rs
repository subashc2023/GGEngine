//! Luau's string patterns and plain searches, run in Rust so that each pays for its work as it goes
//! ([`Matcher`], [`plain`]).
//!
//! Luau's own matcher steps along a repetition, a `%b` or a back-reference without an interrupt,
//! and its plain find compares a needle at every place. So the budget couldn't stop them, and
//! charging their worst first failed calls that do little. These count each step, and
//! [`hooks`](super::hooks) charges the steps to the running call's budget. They match exactly as
//! Luau's `lstrlib.cpp` does, its errors' messages included.

use std::borrow::Cow;

/// The most captures a pattern makes (Luau's `LUA_MAXCAPTURES`).
pub(super) const MOST_CAPTURES: usize = 32;

/// How deep a match may go into itself (Luau's `LUAI_MAXCCALLS`).
const DEPTH: u32 = 200;

/// A capture's length while it's open (Luau's `CAP_UNFINISHED`).
pub(super) const UNFINISHED: isize = -1;

/// A position capture's length (Luau's `CAP_POSITION`).
pub(super) const POSITION: isize = -2;

/// The steps a search counts before it pays for them. Every peer pays at the same steps.
pub(super) const BATCH: u64 = 1024;

/// The steps a place a match tries counts: Luau's `match` called. Also each call of the string
/// library a replacement makes, as for `%1`.
///
/// A step is about half a nanosecond of a release build's work. [`hooks`](super::hooks) prices it.
pub(super) const PLACE: u64 = 4;

/// The steps a call of a `string.gsub` replacement function counts, besides the interrupts the
/// function's own code pays: a call from C, made for each match. A read of a replacement table
/// counts a quarter of it.
pub(super) const CALL: u64 = 128;

/// The steps an item of a pattern stepped through counts, besides its byte's match.
const ITEM: u64 = 2;

/// The steps a back-reference (`%1` to `%9`) stepped through counts, besides the bytes it compares:
/// an item that looks its capture up and compares, even an empty one.
const REFERENCE: u64 = 7;

/// The steps a byte matched against a class counts, besides 1 for each byte of the class.
const BYTE: u64 = 2;

/// The steps each byte of a set counts as the match scans it for the set's end.
const SCANNED: u64 = 3;

/// The steps a copy of `bytes` counts: a capture pushed, or what `string.gsub` makes.
pub(super) fn copied(bytes: u64) -> u64 {
    bytes.div_ceil(4)
}

/// The bytes Luau's patterns treat as special. A pattern without them is found plainly.
const SPECIALS: &[u8] = b"^$*+?.([%-";

/// Why a search stopped short.
#[derive(Debug)]
pub(super) enum Failed {
    /// The pattern or a capture is malformed: Luau's message for it.
    Bad(Cow<'static, str>),
    /// The running call's budget ran out.
    Spent,
}

/// Whether `pattern` holds none of Luau's special characters, so that `string.find` finds it
/// plainly (Luau's `nospecials`).
pub(super) fn special_free(pattern: &[u8]) -> bool {
    !pattern.iter().any(|c| SPECIALS.contains(c))
}

/// A capture of a match: where it starts, and its length, or [`UNFINISHED`] or [`POSITION`].
#[derive(Clone, Copy)]
pub(super) struct Capture {
    pub(super) start: usize,
    pub(super) len: isize,
}

/// A match of a pattern in a text, as Luau's `MatchState`.
///
/// It counts steps as it works: [`PLACE`] for each place it tries, [`ITEM`] for each item of the
/// pattern it steps through, [`REFERENCE`] for a back-reference, [`SCANNED`] for each byte of a set
/// it scans for its end, [`BYTE`] and the class's bytes for each byte matched against a class, half
/// a step for each byte `%b` scans, and [`copied`] for the bytes a back-reference compares. It pays
/// for them in [`BATCH`]es through
/// `pay`, which takes the steps and says whether the budget held them, and before it fails on a
/// malformed pattern.
pub(super) struct Matcher<'a> {
    text: &'a [u8],
    pattern: &'a [u8],
    depth: u32,
    /// The captures made, open or closed.
    pub(super) level: usize,
    pub(super) captures: [Capture; MOST_CAPTURES],
    steps: u64,
    pay: &'a mut dyn FnMut(u64) -> bool,
}

impl<'a> Matcher<'a> {
    /// A match of `pattern`, without its anchor, in `text`.
    pub(super) fn new(
        text: &'a [u8],
        pattern: &'a [u8],
        pay: &'a mut dyn FnMut(u64) -> bool,
    ) -> Self {
        Self {
            text,
            pattern,
            depth: DEPTH,
            level: 0,
            captures: [Capture { start: 0, len: 0 }; MOST_CAPTURES],
            steps: 0,
            pay,
        }
    }

    /// Where a match starting at byte `at`, from 0, ends, or `None` if none does. Its captures are
    /// in [`captures`](Self::captures).
    ///
    /// A malformed pattern fails once the steps counted are paid for, so a loop of calls that
    /// fail pays for each.
    pub(super) fn at(&mut self, at: usize) -> Result<Option<usize>, Failed> {
        self.level = 0;
        match self.matched(at, 0) {
            Err(Failed::Bad(message)) => {
                self.settle()?;
                Err(Failed::Bad(message))
            }
            ended => ended,
        }
    }

    /// Counts `steps` more, such as the bytes the caller copies of a match.
    pub(super) fn count(&mut self, steps: u64) -> Result<(), Failed> {
        self.steps = self.steps.saturating_add(steps);
        if self.steps >= BATCH {
            self.settle()?;
        }
        Ok(())
    }

    /// Pays for the steps counted and not yet paid for.
    pub(super) fn settle(&mut self) -> Result<(), Failed> {
        let steps = std::mem::take(&mut self.steps);
        match steps == 0 || (self.pay)(steps) {
            true => Ok(()),
            false => Err(Failed::Spent),
        }
    }

    /// The pattern's byte at `p`, or 0 past its end, as Luau reads its terminator there.
    fn p(&self, p: usize) -> u8 {
        self.pattern.get(p).copied().unwrap_or(0)
    }

    /// The text's byte at `s`, or 0 past its end, as Luau reads its terminator there.
    fn s(&self, s: usize) -> u8 {
        self.text.get(s).copied().unwrap_or(0)
    }

    /// Luau's `match`: where the pattern from `p` matches the text from `s` to, if it does.
    fn matched(&mut self, mut s: usize, mut p: usize) -> Result<Option<usize>, Failed> {
        if self.depth == 0 {
            return Err(Failed::Bad(Cow::Borrowed("pattern too complex")));
        }
        self.depth -= 1;
        self.count(PLACE)?;
        let ended = loop {
            if p == self.pattern.len() {
                break Some(s);
            }
            match (self.pattern[p], self.p(p + 1)) {
                (b'(', b')') => break self.start_capture(s, p + 2, POSITION)?,
                (b'(', _) => break self.start_capture(s, p + 1, UNFINISHED)?,
                (b')', _) => break self.end_capture(s, p + 1)?,
                (b'$', _) if p + 1 == self.pattern.len() => {
                    break (s == self.text.len()).then_some(s);
                }
                (b'%', b'b') => match self.balanced(s, p + 2)? {
                    Some(end) => {
                        (s, p) = (end, p + 4);
                    }
                    None => break None,
                },
                (b'%', b'f') => {
                    p += 2;
                    if self.p(p) != b'[' {
                        let message = "missing '[' after '%f' in pattern";
                        return Err(Failed::Bad(Cow::Borrowed(message)));
                    }
                    let end = self.class_end(p)?;
                    let previous = if s == 0 { 0 } else { self.text[s - 1] };
                    self.count(2 * (end - p) as u64)?;
                    if !self.bracket(previous, p, end - 1) && self.bracket(self.s(s), p, end - 1) {
                        p = end;
                        continue;
                    }
                    break None;
                }
                (b'%', digit) if digit.is_ascii_digit() => match self.match_capture(s, digit)? {
                    Some(end) => (s, p) = (end, p + 2),
                    None => break None,
                },
                _ => {
                    self.count(ITEM)?;
                    let end = self.class_end(p)?;
                    let suffix = self.p(end);
                    if !self.single(s, p, end)? {
                        if matches!(suffix, b'*' | b'?' | b'-') {
                            p = end + 1;
                            continue;
                        }
                        break None;
                    }
                    match suffix {
                        b'?' => match self.matched(s + 1, end + 1)? {
                            Some(matched) => break Some(matched),
                            None => p = end + 1,
                        },
                        b'+' => break self.max_expand(s + 1, p, end)?,
                        b'*' => break self.max_expand(s, p, end)?,
                        b'-' => break self.min_expand(s, p, end)?,
                        _ => (s, p) = (s + 1, end),
                    }
                }
            }
        };
        self.depth += 1;
        Ok(ended)
    }

    /// Luau's `classend`: where the class at `p` ends. It counts a set's bytes, which it scans
    /// whether or not the text has a byte left to match.
    fn class_end(&mut self, mut p: usize) -> Result<usize, Failed> {
        let first = self.p(p);
        p += 1;
        match first {
            b'%' => {
                if p == self.pattern.len() {
                    let message = "malformed pattern (ends with '%')";
                    return Err(Failed::Bad(Cow::Borrowed(message)));
                }
                Ok(p + 1)
            }
            b'[' => {
                let start = p;
                if self.p(p) == b'^' {
                    p += 1;
                }
                loop {
                    if p == self.pattern.len() {
                        self.count(SCANNED * (p - start) as u64)?;
                        let message = "malformed pattern (missing ']')";
                        return Err(Failed::Bad(Cow::Borrowed(message)));
                    }
                    let c = self.pattern[p];
                    p += 1;
                    if c == b'%' && p < self.pattern.len() {
                        p += 1;
                    }
                    if self.p(p) == b']' {
                        self.count(SCANNED * (p - start) as u64)?;
                        return Ok(p + 1);
                    }
                }
            }
            _ => Ok(p),
        }
    }

    /// Luau's `singlematch`: whether the text's byte at `s` is of the class from `p` to `end`. It
    /// counts the class's bytes.
    fn single(&mut self, s: usize, p: usize, end: usize) -> Result<bool, Failed> {
        let Some(&c) = self.text.get(s) else {
            return Ok(false);
        };
        self.count(BYTE + (end - p) as u64)?;
        Ok(match self.pattern[p] {
            b'.' => true,
            b'%' => class(c, self.p(p + 1)),
            b'[' => self.bracket(c, p, end - 1),
            literal => literal == c,
        })
    }

    /// Luau's `matchbracketclass`: whether `c` is in the set from `p`, its `[`, to `end`, its `]`.
    fn bracket(&self, c: u8, mut p: usize, end: usize) -> bool {
        let mut is = true;
        if self.p(p + 1) == b'^' {
            is = false;
            p += 1;
        }
        loop {
            p += 1;
            if p >= end {
                return !is;
            }
            if self.pattern[p] == b'%' {
                p += 1;
                if class(c, self.p(p)) {
                    return is;
                }
            } else if self.p(p + 1) == b'-' && p + 2 < end {
                p += 2;
                if self.pattern[p - 2] <= c && c <= self.pattern[p] {
                    return is;
                }
            } else if self.pattern[p] == c {
                return is;
            }
        }
    }

    /// Luau's `matchbalance`: where the balanced run at `s` of the pair at `p` ends. It counts each
    /// byte it scans.
    fn balanced(&mut self, s: usize, p: usize) -> Result<Option<usize>, Failed> {
        if p + 1 >= self.pattern.len() {
            let message = "malformed pattern (missing arguments to '%b')";
            return Err(Failed::Bad(Cow::Borrowed(message)));
        }
        if self.s(s) != self.pattern[p] {
            return Ok(None);
        }
        let (open, close) = (self.pattern[p], self.pattern[p + 1]);
        let mut depth = 1;
        let mut at = s + 1;
        let mut ended = None;
        while at < self.text.len() {
            let c = self.text[at];
            at += 1;
            if c == close {
                depth -= 1;
                if depth == 0 {
                    ended = Some(at);
                    break;
                }
            } else if c == open {
                depth += 1;
            }
        }
        self.count(((at - s) as u64).div_ceil(2))?;
        Ok(ended)
    }

    /// Luau's `max_expand`: the longest run of the class from `p` to `end` at `s` after which the
    /// rest matches.
    fn max_expand(&mut self, s: usize, p: usize, end: usize) -> Result<Option<usize>, Failed> {
        let mut run = 0;
        while self.single(s + run, p, end)? {
            run += 1;
        }
        loop {
            if let Some(matched) = self.matched(s + run, end + 1)? {
                return Ok(Some(matched));
            }
            let Some(less) = run.checked_sub(1) else {
                return Ok(None);
            };
            run = less;
        }
    }

    /// Luau's `min_expand`: the shortest run of the class from `p` to `end` at `s` after which the
    /// rest matches.
    fn min_expand(&mut self, mut s: usize, p: usize, end: usize) -> Result<Option<usize>, Failed> {
        loop {
            if let Some(matched) = self.matched(s, end + 1)? {
                return Ok(Some(matched));
            }
            if !self.single(s, p, end)? {
                return Ok(None);
            }
            s += 1;
        }
    }

    /// Luau's `start_capture`.
    fn start_capture(&mut self, s: usize, p: usize, len: isize) -> Result<Option<usize>, Failed> {
        if self.level >= MOST_CAPTURES {
            return Err(Failed::Bad(Cow::Borrowed("too many captures")));
        }
        self.captures[self.level] = Capture { start: s, len };
        self.level += 1;
        let matched = self.matched(s, p)?;
        if matched.is_none() {
            self.level -= 1;
        }
        Ok(matched)
    }

    /// Luau's `end_capture`.
    fn end_capture(&mut self, s: usize, p: usize) -> Result<Option<usize>, Failed> {
        let Some(open) = (0..self.level)
            .rev()
            .find(|&at| self.captures[at].len == UNFINISHED)
        else {
            return Err(Failed::Bad(Cow::Borrowed("invalid pattern capture")));
        };
        self.captures[open].len = (s - self.captures[open].start) as isize;
        let matched = self.matched(s, p)?;
        if matched.is_none() {
            self.captures[open].len = UNFINISHED;
        }
        Ok(matched)
    }

    /// Luau's `match_capture`: where the text at `s` ends that repeats capture `digit` (`'1'` for
    /// the first). It counts [`REFERENCE`] each time it's stepped through, and the bytes it
    /// compares. So an empty capture repeated a million times, which moves along no text, still
    /// counts each.
    fn match_capture(&mut self, s: usize, digit: u8) -> Result<Option<usize>, Failed> {
        self.count(REFERENCE)?;
        let at = isize::from(digit) - isize::from(b'1');
        let capture = usize::try_from(at)
            .ok()
            .filter(|&at| at < self.level && self.captures[at].len != UNFINISHED);
        let Some(capture) = capture.map(|at| self.captures[at]) else {
            let message = format!("invalid capture index %{}", at + 1);
            return Err(Failed::Bad(Cow::Owned(message)));
        };
        // A position capture's length reads as a huge size in Luau, so it matches nothing.
        let Ok(len) = usize::try_from(capture.len) else {
            return Ok(None);
        };
        if self.text.len() - s < len {
            return Ok(None);
        }
        self.count(copied(len as u64))?;
        let repeated = self.text[capture.start..capture.start + len] == self.text[s..s + len];
        Ok(repeated.then_some(s + len))
    }
}

/// Luau's `match_class`: whether `c` is of class `%class`, as C's `ctype.h` reads bytes in the
/// "C" locale, which every run keeps.
fn class(c: u8, class: u8) -> bool {
    let is = match class.to_ascii_lowercase() {
        b'a' => c.is_ascii_alphabetic(),
        b'c' => c.is_ascii_control(),
        b'd' => c.is_ascii_digit(),
        b'g' => c.is_ascii_graphic(),
        b'l' => c.is_ascii_lowercase(),
        b'p' => c.is_ascii_punctuation(),
        // C's `isspace` holds the vertical tab, which Rust's `is_ascii_whitespace` doesn't.
        b's' => matches!(c, b' ' | b'\t'..=b'\r'),
        b'u' => c.is_ascii_uppercase(),
        b'w' => c.is_ascii_alphanumeric(),
        b'x' => c.is_ascii_hexdigit(),
        b'z' => c == 0,
        _ => return class == c,
    };
    if class.is_ascii_lowercase() { is } else { !is }
}

/// Where `needle` first appears in `text`, from 0, or `None`: Luau's plain `string.find`.
///
/// It searches in linear time, by Crochemore and Perrin's two-way algorithm, as Rust's own `str`
/// searches do. So unlike Luau's, whose comparisons at each place cost the needle's length, it
/// compares each byte of the text about twice at most. It counts a step for each byte of the
/// needle it reads to start, each comparison, and each place it moves to, whatever it skips. It
/// pays for them through `pay` in [`BATCH`]es, failing with [`Failed::Spent`] once the budget
/// doesn't hold them. A needle of one byte is sought as `memchr` seeks it ([`byte_at`]).
pub(super) fn plain(
    text: &[u8],
    needle: &[u8],
    pay: &mut dyn FnMut(u64) -> bool,
) -> Result<Option<usize>, Failed> {
    if needle.is_empty() {
        return Ok(Some(0));
    }
    if needle.len() > text.len() {
        return Ok(None);
    }
    let mut settle = |steps: &mut u64| match (pay)(std::mem::take(steps)) {
        true => Ok(()),
        false => Err(Failed::Spent),
    };
    if let [byte] = *needle {
        return byte_at(text, byte, &mut settle);
    }
    // Its factorization reads the needle about three times, paid for first.
    let mut steps = 3 * needle.len() as u64;
    settle(&mut steps)?;
    let two = TwoWay::new(needle);
    let last = needle.len() - 1;
    let mut at = 0;
    // For a needle of a short period: how much of its start is known to match at `at`.
    let mut memory = 0;
    'search: loop {
        if steps >= BATCH {
            settle(&mut steps)?;
        }
        steps += 1;
        let Some(&tail) = text.get(at + last) else {
            settle(&mut steps)?;
            return Ok(None);
        };
        if (two.bytes >> (tail & 0x3f)) & 1 == 0 {
            at += needle.len();
            memory = 0;
            continue;
        }
        let start = if two.long {
            two.critical
        } else {
            two.critical.max(memory)
        };
        for i in start..needle.len() {
            steps += 1;
            if needle[i] != text[at + i] {
                at += i - two.critical + 1;
                memory = 0;
                continue 'search;
            }
        }
        let start = if two.long { 0 } else { memory };
        for i in (start..two.critical).rev() {
            steps += 1;
            if needle[i] != text[at + i] {
                at += two.period;
                if !two.long {
                    memory = needle.len() - two.period;
                }
                continue 'search;
            }
        }
        settle(&mut steps)?;
        return Ok(Some(at));
    }
}

/// The bytes of the text `memchr` passes for a step of a search of one byte ([`byte_at`]).
const SOUGHT: u64 = 16;

/// The most bytes of a chunk [`byte_at`] looks through at once.
const CHUNK: usize = 4096;

/// Where `byte` first is in `text`, from 0, or `None`, for [`plain`], paying through `settle`.
///
/// It looks through the text a chunk at a time with `<[u8]>::contains`, which is `memchr` for
/// bytes, many bytes a step. Each chunk is twice the last, from 32 bytes to [`CHUNK`], so a byte
/// found early costs little. Then it finds the byte's place in its chunk a byte at a time. It
/// counts a step for each [`SOUGHT`] bytes of each chunk, and for each 2 bytes up to the place.
fn byte_at(
    text: &[u8],
    byte: u8,
    settle: &mut dyn FnMut(&mut u64) -> Result<(), Failed>,
) -> Result<Option<usize>, Failed> {
    let (mut at, mut size, mut steps) = (0, 32, 0);
    while at < text.len() {
        let chunk = &text[at..text.len().min(at + size)];
        steps += (chunk.len() as u64).div_ceil(SOUGHT);
        if chunk.contains(&byte)
            && let Some(place) = chunk.iter().position(|&c| c == byte)
        {
            steps += (place as u64 + 1).div_ceil(2);
            settle(&mut steps)?;
            return Ok(Some(at + place));
        }
        if steps >= BATCH {
            settle(&mut steps)?;
        }
        at += chunk.len();
        size = (size * 2).min(CHUNK);
    }
    settle(&mut steps)?;
    Ok(None)
}

/// A needle's critical factorization, for [`plain`].
struct TwoWay {
    /// Where the needle's right part starts.
    critical: usize,
    /// How far a mismatch in the left part moves the search.
    period: usize,
    /// Whether the needle's period is long, so that no match of its start is remembered.
    long: bool,
    /// The bytes of the needle, each as a bit of its low 6 bits.
    bytes: u64,
}

impl TwoWay {
    fn new(needle: &[u8]) -> Self {
        let (critical_less, period_less) = maximal_suffix(needle, false);
        let (critical_more, period_more) = maximal_suffix(needle, true);
        let (critical, period) = match critical_less > critical_more {
            true => (critical_less, period_less),
            false => (critical_more, period_more),
        };
        let bits = |bytes: &[u8]| bytes.iter().fold(0u64, |bits, &b| bits | 1 << (b & 0x3f));
        if needle[..critical] == needle[period..period + critical] {
            Self {
                critical,
                period,
                long: false,
                bytes: bits(&needle[..period]),
            }
        } else {
            Self {
                critical,
                period: critical.max(needle.len() - critical) + 1,
                long: true,
                bytes: bits(needle),
            }
        }
    }
}

/// The start of `needle`'s maximal suffix in one order of bytes, and its period.
fn maximal_suffix(needle: &[u8], greater: bool) -> (usize, usize) {
    let (mut left, mut right, mut offset, mut period) = (0, 1, 0, 1);
    while let Some(&a) = needle.get(right + offset) {
        let b = needle[left + offset];
        if (a < b && !greater) || (a > b && greater) {
            right += offset + 1;
            offset = 0;
            period = right - left;
        } else if a == b {
            if offset + 1 == period {
                right += offset + 1;
                offset = 0;
            } else {
                offset += 1;
            }
        } else {
            left = right;
            right += 1;
            offset = 0;
            period = 1;
        }
    }
    (left, period)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws numbers alike every run, for the cases below.
    struct Draws(u64);

    impl Draws {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            ((self.0 >> 33) % n as u64) as usize
        }
    }

    /// The plain search finds what a naive search finds, in texts and needles of few letters, where
    /// periods and near misses are common.
    #[test]
    fn a_plain_search_finds_the_first_place() {
        let mut draws = Draws(7);
        let mut free = |_| true;
        for _ in 0..20_000 {
            let text: Vec<u8> = (0..draws.below(40))
                .map(|_| b"ab"[draws.below(2)])
                .collect();
            let needle: Vec<u8> = (0..1 + draws.below(8))
                .map(|_| b"aab"[draws.below(3)])
                .collect();
            let naive = text.windows(needle.len()).position(|at| at == needle);
            let found = plain(&text, &needle, &mut free).expect("free");
            assert_eq!(found, naive, "{needle:?} in {text:?}");
        }
    }

    /// A plain search compares each byte of the text a few times at most, so its steps grow with
    /// the text, not with the text times the needle as Luau's comparisons do. A search of one byte
    /// passes many bytes a step.
    #[test]
    fn a_plain_search_s_steps_grow_with_its_text() {
        let text = vec![b'a'; 1 << 20];
        let mut needle = vec![b'a'; 1023];
        needle.push(b'b');
        let mut steps = 0;
        let mut counting = |paid| {
            steps += paid;
            true
        };
        assert_eq!(plain(&text, &needle, &mut counting).expect("free"), None);
        assert!(steps < 3 << 20, "{steps} steps");
        let mut steps = 0;
        let mut counting = |paid| {
            steps += paid;
            true
        };
        assert_eq!(plain(&text, b"b", &mut counting).expect("free"), None);
        assert!(steps <= (1 << 20) / SOUGHT + 16, "{steps} steps");
    }

    /// A search of one byte finds the first place it's at, in texts long enough for many chunks,
    /// where it's near a chunk's edge or past the last.
    #[test]
    fn a_search_of_a_byte_finds_the_first_place() {
        let mut draws = Draws(3);
        let mut free = |_| true;
        for _ in 0..2_000 {
            let mut text = vec![b'a'; draws.below(20_000)];
            for _ in 0..draws.below(3) {
                if !text.is_empty() {
                    let at = draws.below(text.len());
                    text[at] = b'b';
                }
            }
            let found = plain(&text, b"b", &mut free).expect("free");
            assert_eq!(
                found,
                text.iter().position(|&c| c == b'b'),
                "{}",
                text.len()
            );
        }
    }
}
