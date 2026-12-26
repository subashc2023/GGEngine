//! The file of a lab's scores, which a game keeps in its repository: the scenes the lab draws, then
//! a line a view, which a change's own scores are held to.
//!
//! ```text
//! # A comment, to the end of its line.
//! scenes sponza bistro
//!   light    mean ... flicker  view
//!  0.9500  0.1200 ...       -  sponza/Height fog
//! ```
//!
//! - The line of names says what each number is, and `-` stands for a score a view doesn't have.
//! - The scores of the view as it's played come in a second table, with names of its own.
//! - A name that isn't one of [`COLUMNS`] is read past, and a column no line names has no numbers:
//!   so a file outlives a score that comes or goes.

use std::fmt::Write as _;

use gg_core::math::libm;

use crate::surface::{Blocks, Kind};
use crate::{Image, Scores, Surfaces, flip, score, sparks};

/// A score, as a column of the file and the page.
#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub name: &'static str,
    /// Whether it's a ratio, which is right at 1, rather than an error, which is right at 0.
    pub ratio: bool,
    /// How much worse than the baseline it may be before it's worse. None isn't held.
    held: Option<Margin>,
}

/// The most a score may worsen: `least`, a `share` of what it was off by, and, if it's `noisy`,
/// what the references' noise may add.
#[derive(Clone, Copy, Debug)]
struct Margin {
    least: f32,
    share: f32,
    noisy: bool,
}

const fn column(name: &'static str, held: Option<Margin>) -> Column {
    let ratio = false;
    Column { name, ratio, held }
}

const fn ratio(name: &'static str, least: f32, share: f32) -> Column {
    Column {
        ratio: true,
        ..column(name, margin(least, share))
    }
}

const fn margin(least: f32, share: f32) -> Option<Margin> {
    let noisy = false;
    Some(Margin {
        least,
        share,
        noisy,
    })
}

const fn noisy(least: f32, share: f32) -> Option<Margin> {
    let noisy = true;
    Some(Margin {
        least,
        share,
        noisy,
    })
}

/// The scores, in a line's order: a part of a view's light has the first [`SCORES`], and a view as it's
/// played those from [`STILL`] on.
///
/// - `t.` and `e.` are of textured surfaces and of edges ([`Kind`]), and the plain names beside them of
///   smooth surfaces.
/// - `s.` is of the view at a player's render scale, `m.` of it as it moves, `h.` of it held still after,
///   and `l.` of it in a live world ([`played`](crate::played)).
/// - `cycles` is of the traced light alone, against Cycles' still of the view ([`score::cycles`]).
/// - The margins are at least ten times what two runs of one build differ by: at most 0.0001, but 0.02
///   for `sparks`. Those of flicker, `flash` and crawl are wider, because these move with the frames
///   a run happens to capture. So do a moving view's scores, `m.` and `h.`, by up to 7%, and their
///   margins are at least twice that.
pub const COLUMNS: [Column; 36] = [
    ratio("light", 0.005, 0.0),
    column("mean", noisy(0.002, 0.02)),
    column("typical", None),
    column("p90", noisy(0.005, 0.03)),
    column("past10", None),
    column("past25", margin(0.003, 0.03)),
    ratio("dark", 0.01, 0.05),
    ratio("bright", 0.005, 0.0),
    column("color", margin(0.0005, 0.04)),
    column("flip", margin(0.001, 0.03)),
    column("noise", None),
    column("sparks", margin(0.3, 0.15)),
    column("grain", margin(0.002, 0.1)),
    column("patches", margin(0.003, 0.05)),
    column("patches99", margin(0.01, 0.1)),
    column("t.patches", margin(0.003, 0.05)),
    column("flicker", margin(0.002, 0.25)),
    column("t.flicker", margin(0.002, 0.25)),
    column("e.flicker", margin(0.002, 0.25)),
    column("flash", margin(0.01, 0.5)),
    column("crawl", margin(0.01, 0.2)),
    column("t.crawl", margin(0.01, 0.2)),
    column("e.crawl", margin(0.01, 0.2)),
    column("cycles", noisy(0.003, 0.05)),
    column("shows", margin(0.05, 0.1)),
    column("drift", margin(0.003, 0.1)),
    column("settles", margin(0.5, 0.15)),
    column("s.flip", margin(0.001, 0.03)),
    column("m.p90", margin(0.005, 0.1)),
    column("m.flip", margin(0.002, 0.05)),
    ratio("m.detail", 0.05, 0.1),
    column("h.p90", margin(0.005, 0.15)),
    ratio("h.detail", 0.02, 0.05),
    column("l.mean", noisy(0.002, 0.02)),
    column("l.patches", margin(0.003, 0.05)),
    column("l.flicker", margin(0.002, 0.25)),
];

/// How many of [`COLUMNS`] are [`Scores`]' own.
pub const SCORES: usize = 9;

/// How many of [`COLUMNS`] are of the view standing still. The rest are of it as it's played.
pub const STILL: usize = 24;

impl Column {
    /// How far `number` is from right: twice as much counts like half as much.
    pub fn off(&self, number: f32) -> f32 {
        match self.ratio {
            true => libm::logf(number.max(f32::MIN_POSITIVE)).abs(),
            false => number,
        }
    }
}

impl Scores {
    /// Its numbers, in [`COLUMNS`]' order.
    pub fn numbers(&self) -> [f32; SCORES] {
        let Self {
            light,
            mean,
            typical,
            p90,
            past10,
            past25,
            dark,
            bright,
            color,
        } = *self;
        [
            light, mean, typical, p90, past10, past25, dark, bright, color,
        ]
    }
}

/// A view's scores, as a line of the file holds them.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// The scene and the view, as `sponza/Height fog`.
    pub view: String,
    /// In [`COLUMNS`]' order.
    pub numbers: [Option<f32>; COLUMNS.len()],
}

/// A view as both renderers draw it, which a [`Row`] scores.
#[derive(Clone, Copy, Debug)]
pub struct Pair<'a> {
    pub realtime: &'a Image,
    pub traced: &'a Image,
    /// The two as a display shows them, in that order.
    pub shown: [&'a Image; 2],
    pub surfaces: &'a Surfaces,
    /// Frames in a row as realtime stands still.
    pub film: &'a [Blocks],
    /// Two of it standing still, some seconds apart.
    pub far: &'a [Blocks; 2],
    /// What [`noise`](score::noise) the traced light has.
    pub noise: f32,
    /// The still Cycles rendered of the view, a pixel for each block of the traced light, if there is
    /// one.
    pub cycles: Option<&'a Image>,
}

impl Row {
    /// Scores `pair`, the view `view`'s, or says why it can't be compared: a size differs, no light
    /// was traced or nothing is drawn.
    pub fn of(view: String, pair: &Pair<'_>) -> Result<Self, String> {
        let &Pair {
            realtime,
            traced,
            shown,
            surfaces,
            film,
            far,
            noise,
            cycles,
        } = pair;
        let scores = score::score(realtime, traced, surfaces)?;
        let [smooth, textured] =
            [Kind::Smooth, Kind::Textured].map(|kind| surfaces.patches(kind, realtime, traced));
        let (smooth, textured) = (smooth?, textured?);
        let (mut flicker, mut crawl, mut flash) = ([None; 3], [None; 3], None);
        for (at, kind) in [Kind::Smooth, Kind::Textured, Kind::Edge]
            .into_iter()
            .enumerate()
        {
            if let Some(change) = surfaces.change(kind, film)? {
                flicker[at] = Some(change.mean);
                flash = Some(change.worst.max(flash.unwrap_or_default()));
            }
            crawl[at] = surfaces.change(kind, far)?.map(|change| change.worst);
        }
        let rest = [
            Some(flip::mean(shown[1], shown[0], surfaces)?),
            Some(noise),
            Some(sparks::sparks(realtime, traced, surfaces)?),
            surfaces.grain(realtime)?,
            smooth.map(|[most, _]| most),
            smooth.map(|[_, worst]| worst),
            textured.map(|[most, _]| most),
            flicker[0],
            flicker[1],
            flicker[2],
            flash,
            crawl[0],
            crawl[1],
            crawl[2],
            (cycles.map(|still| score::cycles(traced, still, surfaces))).transpose()?,
        ];
        Ok(Self::new(view, &scores, rest))
    }

    /// `view`'s, of its light's `scores` and the `rest` of what [`COLUMNS`] has of it standing still.
    pub(crate) fn new(view: String, scores: &Scores, rest: [Option<f32>; STILL - SCORES]) -> Self {
        let mut numbers = [None; COLUMNS.len()];
        numbers[..SCORES].copy_from_slice(&scores.numbers().map(Some));
        numbers[SCORES..STILL].copy_from_slice(&rest);
        Self { view, numbers }
    }

    /// Gives it the score `name`.
    ///
    /// # Panics
    ///
    /// - [`COLUMNS`] has no `name`.
    pub fn set(&mut self, name: &str, number: Option<f32>) {
        let at = COLUMNS.iter().position(|column| column.name == name);
        self.numbers[at.expect("a column of the file")] = number;
    }

    /// The score `name`, one of [`COLUMNS`]', if the view has it.
    pub fn number(&self, name: &str) -> Option<f32> {
        let at = COLUMNS.iter().position(|column| column.name == name)?;
        self.numbers[at]
    }
}

/// The scores of a part of a view's light, or of a thing it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: String,
    pub scores: Scores,
}

/// The lab's one number: the mean of the views' `mean`. None for no views, or for one without it.
pub fn lab(rows: &[Row]) -> Option<f32> {
    let means = rows.iter().map(|row| row.number("mean"));
    let sum: f32 = means.sum::<Option<f32>>()?;
    (!rows.is_empty()).then(|| sum / rows.len() as f32)
}

/// `rows` as lines of the file, their names over them: those of the view standing still, then those of
/// it as it's played, if any was.
pub fn lines(rows: &[Row]) -> String {
    let still = rows.iter().map(|row| (&row.numbers[..STILL], &*row.view));
    let still = aligned(&COLUMNS[..STILL], "view", still);
    let played = rows.iter().map(|row| (&row.numbers[STILL..], &*row.view));
    let played: Vec<_> = played
        .filter(|(numbers, _)| numbers.iter().any(Option::is_some))
        .collect();
    match played.is_empty() {
        true => still,
        false => still + "\n" + &aligned(&COLUMNS[STILL..], "view", played.into_iter()),
    }
}

/// `parts` as lines, their names over them.
pub fn part_lines(parts: &[Part]) -> String {
    let parts = parts
        .iter()
        .map(|part| (part.scores.numbers().map(Some), &*part.name));
    aligned(&COLUMNS[..SCORES], "part", parts)
}

fn aligned<'a>(
    columns: &[Column],
    named: &str,
    rows: impl Iterator<Item = (impl AsRef<[Option<f32>]>, &'a str)>,
) -> String {
    let mut text = String::new();
    for name in columns.iter().map(|column| column.name) {
        write!(text, "{name:>7} ").expect("a String takes it");
    }
    writeln!(text, " {named}").expect("a String takes it");
    for (numbers, name) in rows {
        for (number, column) in numbers.as_ref().iter().zip(columns) {
            let width = column.name.len().max(7);
            match number {
                Some(number) => write!(text, "{number:>width$.4} "),
                None => write!(text, "{:>width$} ", "-"),
            }
            .expect("a String takes it");
        }
        writeln!(text, " {name}").expect("a String takes it");
    }
    text
}

/// What a lab's file holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// The scenes the lab draws, by their files' names.
    pub scenes: Vec<String>,
    pub rows: Vec<Row>,
}

/// `table` as a file's text, under comments of `head`'s lines.
pub fn write(head: &str, table: &Table) -> String {
    let mut text: String = head.lines().map(|line| format!("# {line}\n")).collect();
    writeln!(text, "scenes {}", table.scenes.join(" ")).expect("a String takes it");
    text + &lines(&table.rows)
}

/// The table of a file's `text`, or its first line that doesn't read and why.
pub fn read(text: &str) -> Result<Table, (usize, String)> {
    let mut scenes = Vec::new();
    let mut rows: Vec<Row> = Vec::new();
    // Each number's name, and its place in `COLUMNS`.
    let mut named: Vec<(&str, Option<usize>)> = Vec::new();
    for (at, line) in (1..).zip(text.lines()) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(names) = line.strip_prefix("scenes ") {
            scenes.extend(names.split_whitespace().map(str::to_owned));
            continue;
        }
        let first = line.split_whitespace().next();
        if [0, STILL].map(|at| Some(COLUMNS[at].name)).contains(&first) {
            let names = line.split_whitespace().filter(|&name| name != "view");
            let place = |name| COLUMNS.iter().position(|column| column.name == name);
            named = names.map(|name| (name, place(name))).collect();
            continue;
        }
        if named.is_empty() {
            return Err((at, "no line before it names its numbers".to_owned()));
        }
        let mut rest = line;
        let mut numbers = [None; COLUMNS.len()];
        for &(name, place) in &named {
            let (word, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let number = (word.parse().ok()).filter(|number: &f32| number.is_finite());
            if number.is_none() && word != "-" {
                return Err((at, format!("its `{name}` reads `{word}`, not a number")));
            }
            if let Some(place) = place {
                numbers[place] = number;
            }
            rest = after.trim_start();
        }
        if rest.is_empty() {
            return Err((at, "it names no view after its numbers".to_owned()));
        }
        // A view has a line in each table.
        let Some(row) = rows.iter_mut().find(|row| row.view == rest) else {
            rows.push(Row {
                view: rest.to_owned(),
                numbers,
            });
            continue;
        };
        for (held, number) in row.numbers.iter_mut().zip(numbers) {
            if held.is_some() && number.is_some() {
                return Err((at, format!("it gives {rest}'s scores again")));
            }
            *held = held.or(number);
        }
    }
    Ok(Table { scenes, rows })
}

/// `kept` with `new`'s rows in place of its own of the same views, and the rest of `new`'s after
/// them.
pub fn merged(kept: Vec<Row>, new: &[Row]) -> Vec<Row> {
    let mut rows = kept;
    for row in new {
        match rows.iter_mut().find(|held| held.view == row.view) {
            Some(held) => *held = row.clone(),
            None => rows.push(row.clone()),
        }
    }
    rows
}

/// How `new` is worse than `kept`, a sentence a score that's held, or none.
///
/// A score is worse once it's farther from right by more than its margin. One the baseline doesn't
/// have holds nothing, and one that `new` lost is worse.
pub fn worse(kept: &Row, new: &Row) -> Vec<String> {
    let noise = [kept, new].map(|row| row.number("noise").unwrap_or_default());
    let noise = libm::hypotf(noise[0], noise[1]);
    // Noise is apart from the error it adds to, so their squares add: it hides a small error, and
    // shows little beside a large one.
    let noise = |error: f32| libm::hypotf(error, noise) - error;
    let view = &new.view;
    let mut worse = Vec::new();
    for ((column, was), is) in COLUMNS.iter().zip(kept.numbers).zip(new.numbers) {
        let (Some(margin), Some(was)) = (column.held, was) else {
            continue;
        };
        let name = column.name;
        let Some(is) = is else {
            worse.push(format!("{view}: {name} was {was:.4}, and has no score now"));
            continue;
        };
        let (was_off, is_off) = (column.off(was), column.off(is));
        let noise = if margin.noisy { noise(was_off) } else { 0.0 };
        let margin = margin.least + margin.share * was_off + noise;
        if is_off - was_off > margin {
            worse.push(format!(
                "{view}: {name} went from {was:.4} to {is:.4}, past the margin of {margin:.4}"
            ));
        }
    }
    worse
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row of `view` whose scores are right but for those `named`.
    fn row(view: &str, named: &[(&str, f32)]) -> Row {
        let mut numbers = COLUMNS.map(|column| Some(if column.ratio { 1.0 } else { 0.0 }));
        for &(name, number) in named {
            let at = COLUMNS.iter().position(|column| column.name == name);
            numbers[at.expect("a column")] = Some(number);
        }
        Row {
            view: view.to_owned(),
            numbers,
        }
    }

    #[test]
    fn rows_read_back_as_written() {
        let mut lacking = row("bistro", &[("light", 1.5), ("p90", 12.5)]);
        lacking.numbers[STILL - 1..].fill(None);
        let table = Table {
            scenes: ["sponza", "bistro"].map(str::to_owned).to_vec(),
            rows: vec![row("sponza/Height fog", &[("mean", 0.125)]), lacking],
        };
        let text = write("Two lines\nof notes.", &table);
        assert!(text.starts_with("# Two lines\n# of notes.\nscenes sponza bistro\n"));
        assert_eq!(read(&text), Ok(table));
        assert_eq!(read(""), Ok(Table::default()));
    }

    /// A file of other scores gives those that are still scored, and holds nothing else.
    #[test]
    fn a_file_outlives_its_columns() {
        let table = read("light p75 mean  view\n0.5 0.25 0.125  a/b c\n").expect("a table");
        let [kept] = &table.rows[..] else {
            panic!("one row: {table:?}");
        };
        assert_eq!(kept.view, "a/b c");
        assert_eq!(kept.number("mean"), Some(0.125));
        assert_eq!(kept.number("p90"), None);
        let worst = [("light", 0.5), ("mean", 0.125), ("p90", 9.0)];
        assert_eq!(worse(kept, &row("a/b c", &worst)), [""; 0]);
    }

    #[test]
    fn lines_that_do_not_read_are_named() {
        let good = lines(&[row("a/b", &[])]);
        for (text, line, says) in [
            ("# Hi\nlight mean  view\n1 x a/b", 3, "its `mean` reads `x`"),
            ("light mean  view\n1", 2, "its `mean` reads ``"),
            ("light mean  view\n1 2", 2, "names no view"),
            ("light mean  view\n1 inf a", 2, "its `mean`"),
            ("1 2 a", 1, "names its numbers"),
            (&good.repeat(2), 7, "a/b's scores again"),
        ] {
            let (at, why) = read(text).expect_err("a broken file");
            assert!(at == line && why.contains(says), "{at}: {why}");
        }
    }

    /// Scores of some views replace theirs and leave the rest, and the lab's number is the mean of
    /// all.
    #[test]
    fn new_scores_replace_their_own_views() {
        let kept = vec![row("a", &[("mean", 0.1)]), row("b", &[("mean", 0.2)])];
        let new = [row("b", &[("mean", 0.4)]), row("c", &[("mean", 0.7)])];
        let rows = merged(kept, &new);
        let views: Vec<_> = rows.iter().map(|row| row.view.as_str()).collect();
        assert_eq!(views, ["a", "b", "c"]);
        assert!((lab(&rows).expect("a number") - 0.4).abs() < 1e-6);
        assert_eq!(lab(&[]), None);
    }

    /// Each score that's held fails past its margin and not within it, on either side of 1 for a
    /// ratio, and one that's gone fails.
    #[test]
    fn worse_is_past_the_margin() {
        let kept = row("a", &[("light", 0.9), ("mean", 0.1)]);
        assert_eq!(worse(&kept, &kept), [""; 0]);
        let within = [("light", 0.897), ("mean", 0.103)];
        assert_eq!(worse(&kept, &row("a", &within)), [""; 0]);
        assert_eq!(worse(&kept, &row("a", &[("light", 1.1)])), [""; 0]);
        let told = worse(&kept, &row("a", &[("light", 1.12), ("mean", 0.107)]));
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told[1].contains("a: mean went from 0.1000 to 0.1070"));

        for (at, column) in COLUMNS.iter().enumerate() {
            let kept = row("a", &[]);
            let mut new = kept.clone();
            new.numbers[at] = Some(if column.ratio { 0.5 } else { 30.0 });
            let told = worse(&kept, &new);
            assert_eq!(told.len(), usize::from(column.held.is_some()), "{told:?}");
            new.numbers[at] = None;
            assert_eq!(worse(&kept, &new).len(), told.len(), "{}", column.name);
        }
    }

    /// Noise of 0.03 in both hides 0.02 on a small error, and not on a large one.
    #[test]
    fn noise_hides_small_errors() {
        let noisy = |mean| row("a", &[("noise", 0.03), ("mean", mean)]);
        assert_eq!(worse(&noisy(0.01), &noisy(0.03)), [""; 0]);
        assert_eq!(worse(&noisy(0.3), &noisy(0.32)).len(), 1);
    }
}
