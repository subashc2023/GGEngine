//! The file of a lab's scores, which a game keeps in its repository: the scenes the lab draws, then
//! a line a view, which a change's own scores are held to.
//!
//! ```text
//! # A comment, to the end of its line.
//! scenes sponza bistro
//! light typical   p75   p90  dark bright color  flip noise patches flicker crawl  view
//! 0.950   0.120 0.210 0.440 0.800  0.990 0.004 0.061 0.003   0.052   0.001 0.080  sponza/Height fog
//! ```

use std::fmt::Write as _;

use crate::Scores;

/// A view's scores, as a line of the file holds them.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// The scene and the view, as `sponza/Height fog`.
    pub view: String,
    pub scores: Scores,
    /// The mean FLIP of the two pictures as shown.
    pub flip: f32,
    /// What [`noise`](crate::score::noise) the reference had.
    pub noise: f32,
    /// How uneven its light is on [`Smooth`](crate::Smooth) surfaces.
    pub patches: f32,
    /// How much they [change](crate::Smooth::change) from one frame to the next, and over many, as
    /// the view stands still.
    pub flicker: f32,
    pub crawl: f32,
}

/// The scores of a part of a view's light.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: String,
    pub scores: Scores,
}

/// The numbers' names, in a line's order: a part has the first seven, its [`Scores`]'.
pub const COLUMNS: [&str; 12] = [
    "light", "typical", "p75", "p90", "dark", "bright", "color", "flip", "noise", "patches",
    "flicker", "crawl",
];

impl Part {
    /// Its numbers, in [`COLUMNS`]' order.
    pub fn numbers(&self) -> [f32; 7] {
        let Scores {
            light,
            typical,
            p75,
            p90,
            dark,
            bright,
            color,
        } = self.scores;
        [light, typical, p75, p90, dark, bright, color]
    }
}

impl Row {
    /// Its numbers, in [`COLUMNS`]' order.
    pub fn numbers(&self) -> [f32; 12] {
        let part = Part {
            name: String::new(),
            scores: self.scores,
        };
        let [light, typical, p75, p90, dark, bright, color] = part.numbers();
        [
            light,
            typical,
            p75,
            p90,
            dark,
            bright,
            color,
            self.flip,
            self.noise,
            self.patches,
            self.flicker,
            self.crawl,
        ]
    }

    fn of(numbers: [f32; 12], view: String) -> Self {
        let [
            light,
            typical,
            p75,
            p90,
            dark,
            bright,
            color,
            flip,
            noise,
            patches,
            flicker,
            crawl,
        ] = numbers;
        Self {
            view,
            scores: Scores {
                light,
                typical,
                p75,
                p90,
                dark,
                bright,
                color,
            },
            flip,
            noise,
            patches,
            flicker,
            crawl,
        }
    }
}

/// The lab's one number: the mean of the views' `typical`; 0 for none.
pub fn lab(rows: &[Row]) -> f32 {
    let sum: f32 = rows.iter().map(|row| row.scores.typical).sum();
    sum / rows.len().max(1) as f32
}

/// `rows` as lines of the file, their names over them.
pub fn lines(rows: &[Row]) -> String {
    let rows = rows.iter().map(|row| (row.numbers(), row.view.as_str()));
    aligned(COLUMNS, "view", rows)
}

/// `parts` as lines, their names over them.
pub fn part_lines(parts: &[Part]) -> String {
    let columns = std::array::from_fn(|at| COLUMNS[at]);
    let parts = parts.iter().map(|part| (part.numbers(), &*part.name));
    aligned::<7>(columns, "part", parts)
}

fn aligned<'a, const N: usize>(
    columns: [&str; N],
    named: &str,
    rows: impl Iterator<Item = ([f32; N], &'a str)>,
) -> String {
    let mut text = String::new();
    for name in columns {
        write!(text, "{name:>7} ").expect("a String takes it");
    }
    writeln!(text, " {named}").expect("a String takes it");
    for (numbers, name) in rows {
        for number in numbers {
            write!(text, "{number:>7.4} ").expect("a String takes it");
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
    for (at, line) in (1..).zip(text.lines()) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(COLUMNS[0]) {
            continue;
        }
        if let Some(named) = line.strip_prefix("scenes ") {
            scenes.extend(named.split_whitespace().map(str::to_owned));
            continue;
        }
        let mut rest = line;
        let mut numbers = [0.0; COLUMNS.len()];
        for (number, name) in numbers.iter_mut().zip(COLUMNS) {
            let (word, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            *number = (word.parse().ok())
                .filter(|number: &f32| number.is_finite())
                .ok_or_else(|| (at, format!("its `{name}` reads `{word}`, not a number")))?;
            rest = after.trim_start();
        }
        if rest.is_empty() {
            return Err((at, "it names no view after its numbers".to_owned()));
        }
        if rows.iter().any(|row| row.view == rest) {
            return Err((at, format!("it gives {rest}'s scores again")));
        }
        rows.push(Row::of(numbers, rest.to_owned()));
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

/// How much worse than the baseline a score may be before it's worse: some ten times what two runs
/// of one build differ by.
const MARGIN_LIGHT: f32 = 0.005;
/// And a share of what there was. When a scene's textures come, by how busy the CPU is, moves what
/// its light has settled to as it's captured: Bistro's `typical` by 2.5% and its `p90` by 4.5%.
const MARGIN_TYPICAL: [f32; 2] = [0.003, 0.03];
const MARGIN_P90: [f32; 2] = [0.01, 0.05];
/// About the least an eye finds, and a share of what there was. Which frames a run captures moves
/// patches by up to a tenth, flicker that comes in bursts by half, and crawl by a fifth.
const MARGIN_PATCHES: [f32; 2] = [0.005, 0.1];
const MARGIN_FLICKER: [f32; 2] = [0.005, 0.5];
const MARGIN_CRAWL: [f32; 2] = [0.01, 0.2];

/// How `new` is worse than `kept`, a sentence a score, or none.
///
/// - `light` is farther from 1, or `typical` or `p90` larger, by more than their margins and what
///   the references' noise may add.
/// - `patches`, `flicker` or `crawl` is larger by more than its margin.
pub fn worse(kept: &Row, new: &Row) -> Vec<String> {
    let off = |light: f32| (light - 1.0).abs();
    let noise = (kept.noise * kept.noise + new.noise * new.noise).sqrt();
    // Noise is apart from the error it adds to, so their squares add: it hides a small error, and
    // shows little beside a large one. A view's total has next to none.
    let noisy = |error: f32| (error * error + noise * noise).sqrt() - error;
    let scores = |row: &Row| {
        let Scores {
            light,
            typical,
            p90,
            ..
        } = row.scores;
        [light, typical, p90, row.patches, row.flicker, row.crawl]
    };
    let [was, is] = [kept, new].map(scores);
    let by = |at: usize| match at {
        0 => off(is[0]) - off(was[0]),
        _ => is[at] - was[at],
    };
    let shared = |[least, share]: [f32; 2], was: f32| least + share * was;
    let margins = [
        MARGIN_LIGHT,
        shared(MARGIN_TYPICAL, was[1]) + noisy(was[1]),
        shared(MARGIN_P90, was[2]) + noisy(was[2]),
        shared(MARGIN_PATCHES, was[3]),
        shared(MARGIN_FLICKER, was[4]),
        shared(MARGIN_CRAWL, was[5]),
    ];
    let names = ["light", "typical", "p90", "patches", "flicker", "crawl"];
    (names.into_iter().enumerate())
        .filter(|&(at, _)| by(at) > margins[at])
        .map(|(at, name)| {
            let (was, is, margin) = (was[at], is[at], margins[at]);
            let view = &new.view;
            format!("{view}: {name} went from {was:.4} to {is:.4}, past the margin of {margin:.4}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(view: &str, light: f32, typical: f32, p90: f32) -> Row {
        Row {
            view: view.to_owned(),
            scores: Scores {
                light,
                typical,
                p75: 0.25,
                p90,
                dark: 0.5,
                bright: 1.25,
                color: 0.0025,
            },
            flip: 0.125,
            noise: 0.002,
            patches: 0.0625,
            flicker: 0.0005,
            crawl: 0.1,
        }
    }

    #[test]
    fn rows_read_back_as_written() {
        let table = Table {
            scenes: ["sponza", "bistro"].map(str::to_owned).to_vec(),
            rows: vec![
                row("sponza/Height fog", 0.75, 0.125, 0.5),
                row("bistro", 1.5, 0.25, 12.5),
            ],
        };
        let text = write("Two lines\nof notes.", &table);
        assert!(text.starts_with("# Two lines\n# of notes.\nscenes sponza bistro\n"));
        assert_eq!(read(&text), Ok(table));
        assert_eq!(read(""), Ok(Table::default()));
    }

    #[test]
    fn lines_that_do_not_read_are_named() {
        let good = lines(&[row("a/b", 1.0, 0.0, 0.0)]);
        for (text, line, says) in [
            (
                "# Hi\n1 2 x 4 5 6 7 8 9 10 11 12 a/b",
                2,
                "its `p75` reads `x`",
            ),
            ("1 2 3", 1, "its `p90` reads ``"),
            ("1 2 3 4 5 6 7 8 9 a/b", 1, "its `patches` reads `a/b`"),
            ("1 2 3 4 5 6 7 8 9 10 11 12", 1, "names no view"),
            ("1 2 3 4 5 6 7 8 inf a", 1, "its `noise`"),
            (&good.repeat(2), 4, "a/b's scores again"),
        ] {
            let (at, why) = read(text).expect_err("a broken file");
            assert!(at == line && why.contains(says), "{at}: {why}");
        }
    }

    /// Scores of some views replace theirs and leave the rest, and the lab's number is the mean of
    /// all.
    #[test]
    fn new_scores_replace_their_own_views() {
        let kept = vec![row("a", 1.0, 0.1, 0.2), row("b", 1.0, 0.2, 0.2)];
        let new = [row("b", 1.0, 0.4, 0.2), row("c", 1.0, 0.7, 0.2)];
        let rows = merged(kept, &new);
        let views: Vec<_> = rows.iter().map(|row| row.view.as_str()).collect();
        assert_eq!(views, ["a", "b", "c"]);
        assert!((lab(&rows) - 0.4).abs() < 1e-6);
        assert!(lab(&[]).abs() < f32::EPSILON);
    }

    #[test]
    fn worse_is_past_the_margin_and_the_noise() {
        let kept = row("a", 0.9, 0.1, 0.3);
        assert_eq!(worse(&kept, &kept), [""; 0]);
        // Within the margins, or better.
        assert_eq!(worse(&kept, &row("a", 0.896, 0.102, 0.309)), [""; 0]);
        assert_eq!(worse(&kept, &row("a", 1.05, 0.01, 0.1)), [""; 0]);
        let told = worse(&kept, &row("a", 1.12, 0.12, 0.4));
        assert_eq!(told.len(), 3, "{told:?}");
        assert!(told[1].contains("a: typical went from 0.1000 to 0.1200"));

        // Noise of 0.03 in both hides 0.02 on a small error, and not on a large one.
        let noisy = |typical| Row {
            noise: 0.03,
            ..row("a", 1.0, typical, 0.3)
        };
        assert_eq!(worse(&noisy(0.01), &noisy(0.03)), [""; 0]);
        assert_eq!(worse(&noisy(0.3), &noisy(0.32)).len(), 1);
    }

    /// Seven runs of one build scored Bistro so, by when its textures came.
    #[test]
    fn what_runs_of_one_build_differ_by_is_no_worse() {
        let kept = row("bistro", 1.0763, 0.2425, 0.7847);
        assert_eq!(
            worse(&kept, &row("bistro", 1.0794, 0.2485, 0.8202)),
            [""; 0]
        );
        assert_eq!(
            worse(&kept, &row("bistro", 1.0763, 0.2555, 0.8402)).len(),
            2
        );
    }

    /// Patches, flicker and crawl have margins that grow with what there was.
    #[test]
    fn smooth_surfaces_get_no_worse() {
        let of = |patches, flicker, crawl| Row {
            patches,
            flicker,
            crawl,
            ..row("a", 1.0, 0.1, 0.3)
        };
        let kept = of(0.05, 0.001, 0.1);
        assert_eq!(worse(&kept, &of(0.059, 0.006, 0.125)), [""; 0]);
        assert_eq!(worse(&kept, &of(0.01, 0.0, 0.0)), [""; 0]);
        let told = worse(&kept, &of(0.061, 0.007, 0.135));
        assert_eq!(told.len(), 3, "{told:?}");
        for (told, name) in told.iter().zip(["patches", "flicker", "crawl"]) {
            assert!(told.starts_with(&format!("a: {name} went from")), "{told}");
        }
        let bursts = |flicker| of(0.05, flicker, 0.1);
        assert_eq!(worse(&bursts(0.02), &bursts(0.034)), [""; 0]);
        assert_eq!(worse(&bursts(0.02), &bursts(0.036)).len(), 1);
    }
}
