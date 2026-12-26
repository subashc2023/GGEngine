//! The lab's page: its scores against the baseline's, then each view's pictures side by side.

use std::fmt::Write as _;

use gg_core::math::linear_to_srgb;

use crate::show::{STOPS, map_color};
use crate::table::{COLUMNS, Column, Part, Row, SCORES, STILL, lab};

/// What a page shows.
#[derive(Clone, Debug, Default)]
pub struct Page {
    /// How the scores were taken, a sentence each.
    pub notes: Vec<String>,
    pub views: Vec<View>,
    /// The baseline's rows, of these views and others.
    pub baseline: Vec<Row>,
}

/// A view's scores, its parts' and its pictures' files, beside the page.
#[derive(Clone, Debug)]
pub struct View {
    pub row: Row,
    pub parts: Vec<Part>,
    /// The scores of each thing it shows, in the order the page has them.
    pub things: Vec<Part>,
    /// Its realtime light, its traced light and the map of where they differ.
    pub pictures: [String; 3],
    /// As it moves, and as it's held still at the same place, if it was moved.
    pub moved: Option<[String; 2]>,
    /// Whether it's drawn without the fog it has in play.
    pub fogged: bool,
}

/// The names over each view's pictures.
const PICTURES: [&str; 3] = ["Realtime", "Path traced", "Too bright or too dark"];
const MOVED: [&str; 2] = ["Moving", "Held still there"];

const STYLE: &str = "\
:root { color-scheme: light dark; --edge: #8884; --good: #187a3a; --bad: #b3261e; }
@media (prefers-color-scheme: dark) { :root { --good: #6fd08c; --bad: #ff8a80; } }
body { font: 15px/1.5 system-ui, sans-serif; margin: 2rem; background: Canvas; color: CanvasText; }
h1 { font-size: 1.5rem; margin: 0 0 .25rem; } h2 { font-size: 1.1rem; margin: 2.5rem 0 .5rem; }
p { margin: .25rem 0; max-width: 70ch; }
.table { overflow-x: auto; }
table { border-collapse: collapse; margin: 1rem 0; font-variant-numeric: tabular-nums; }
th, td { padding: .3rem .7rem; text-align: right; border-bottom: 1px solid var(--edge); white-space: nowrap; }
th:first-child, td:first-child { text-align: left; padding-left: 0; }
small { display: block; opacity: .75; } .better { color: var(--good); opacity: 1; } .worse { color: var(--bad); opacity: 1; }
.pictures { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 26rem), 1fr)); gap: .75rem; }
figure { margin: 0; } figcaption { margin-bottom: .25rem; } img { width: 100%; height: auto; display: block; }
.legend { display: flex; align-items: center; gap: .6rem; margin: .5rem 0 0; }
.legend i { flex: 0 1 20rem; height: .8rem; }
";

/// `page` as an HTML file.
pub fn html(page: &Page) -> String {
    let rows: Vec<Row> = page.views.iter().map(|view| view.row.clone()).collect();
    let mut out = format!(
        "<!doctype html>\n<html lang=\"en\"><meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width\">\n<title>Render lab</title>\n\
         <style>\n{STYLE}</style>\n<h1>Render lab: {:.4}</h1>\n\
         <p>The mean of the views' mean errors: about the share that realtime's light is off by from \
         the path tracer's, in blocks of 8 by 8 pixels that show a surface.</p>\n",
        lab(&rows).unwrap_or_default()
    );
    for note in &page.notes {
        writeln!(out, "<p>{}</p>", escaped(note)).expect("a String takes it");
    }
    let scored = |columns: std::ops::Range<usize>| {
        let baseline = &page.baseline;
        rows.iter().map(move |row| {
            let was = baseline.iter().find(|kept| kept.view == row.view);
            let was = was.map(|was| &was.numbers[columns.clone()]);
            (row.view.as_str(), &row.numbers[columns.clone()], was)
        })
    };
    table(&mut out, "View", &COLUMNS[..STILL], scored(0..STILL));
    out.push_str(
        "<p>Light, dark and bright are realtime's total over the traced one, of all that shows a \
         surface and of its darkest and brightest quarters: 1 is right. The rest are errors: 0 is \
         right. Past10 and past25 are the shares of blocks off by over a tenth and a quarter. Sparks \
         are lone bright pixels, in 10,000, and grain is how much pixels differ on smooth surfaces. \
         Patches are how unevenly realtime's light is off. Flicker, flash and crawl are how much \
         what's shown changes from one frame to the next, at worst, and over many, as the view stands \
         still. A plain name is of smooth surfaces such as walls, t. of textured ones and e. of \
         edges; a dash stands for a view without them.",
    );
    if !page.baseline.is_empty() {
        out.push_str(" Under each is its change from the baseline.");
    }
    out.push_str("</p>\n");
    let played =
        scored(STILL..COLUMNS.len()).filter(|(_, numbers, _)| numbers.iter().any(Option::is_some));
    table(&mut out, "As played", &COLUMNS[STILL..], played);
    out.push_str(
        "<p>Shows is the seconds from a cut until the engine calls the light settled, at 60 frames a \
         second, drift how far the light then is from where it ends, and settles the seconds until it \
         stays near there. s.flip is of the view at a render scale of 0.75. The next three hold its \
         last moving frame to the same place held still, and h. 32 frames after it stopped: detail is \
         how sharp it is, 1 being as sharp. l. is of a world where something always moves.</p>\n",
    );
    for view in &page.views {
        let name = escaped(&view.row.view);
        writeln!(
            out,
            "<h2 id=\"{name}\">{name}</h2>\n<div class=\"pictures\">"
        )
        .expect("a String takes it");
        let moved = view.moved.iter().flatten();
        let pictures = PICTURES.iter().zip(&view.pictures);
        for (title, file) in pictures.chain(MOVED.iter().zip(moved)) {
            let file = escaped(file);
            writeln!(
                out,
                "<figure><figcaption>{title}</figcaption><a href=\"{file}\"><img src=\"{file}\" \
                 alt=\"{name}: {title}\" loading=\"lazy\"></a></figure>"
            )
            .expect("a String takes it");
        }
        out.push_str("</div>\n");
        if view.fogged {
            out.push_str("<p>Drawn without the fog of play, which the paths leave out.</p>\n");
        }
        legend(&mut out);
        for (first, parts) in [("Part", &view.parts), ("Thing", &view.things)] {
            if parts.is_empty() {
                continue;
            }
            let parts = parts
                .iter()
                .map(|part| (&*part.name, part.scores.numbers().map(Some), None));
            table(&mut out, first, &COLUMNS[..SCORES], parts);
        }
    }
    out.push_str("</html>\n");
    out
}

/// A table of `rows`, `first` over their names: each a name, its numbers, and what they were, whose
/// changes go under them. The numbers are of `columns`.
fn table<'a, N: AsRef<[Option<f32>]>>(
    out: &mut String,
    first: &str,
    columns: &[Column],
    rows: impl Iterator<Item = (&'a str, N, Option<N>)>,
) {
    write!(out, "<div class=\"table\"><table>\n<tr><th>{first}</th>").expect("a String takes it");
    for column in columns {
        write!(out, "<th>{}</th>", column.name).expect("a String takes it");
    }
    out.push_str("</tr>\n");
    for (named, numbers, was) in rows {
        write!(out, "<tr><td>{}</td>", escaped(named)).expect("a String takes it");
        for (at, (&number, column)) in numbers.as_ref().iter().zip(columns).enumerate() {
            match number {
                Some(number) => write!(out, "<td>{number:.4}"),
                None => write!(out, "<td>-"),
            }
            .expect("a String takes it");
            if let Some((number, was)) = number.zip(was.as_ref().and_then(|was| was.as_ref()[at])) {
                // How far each is from right.
                let by = column.off(number) - column.off(was);
                // A change that doesn't show in the four digits is none.
                let class = match by {
                    _ if by.abs() < 0.000_05 => "same",
                    _ if by > 0.0 => "worse",
                    _ => "better",
                };
                write!(out, "<small class=\"{class}\">{:+.4}</small>", number - was)
                    .expect("a String takes it");
            }
            out.push_str("</td>");
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</table></div>\n");
}

/// What the map's colors stand for, darkest realtime first.
fn legend(out: &mut String) {
    const STEPS: i32 = 16;
    let colors: Vec<String> = (-STEPS..=STEPS)
        .map(|step| {
            let light = map_color(step as f32 / STEPS as f32 * STOPS).to_array();
            let [r, g, b] = light.map(|of| (linear_to_srgb(of) * 255.0).round() as u8);
            format!("rgb({r} {g} {b})")
        })
        .collect();
    let most = 1 << STOPS as u32;
    writeln!(
        out,
        "<p class=\"legend\"><span>1/{most} of the traced light</span><i style=\"background: \
         linear-gradient(to right, {})\"></i><span>{most} times it</span></p>",
        colors.join(", ")
    )
    .expect("a String takes it");
}

/// `text` as HTML shows it, in an attribute too.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Scores;

    /// The page names each view and its pictures, marks what changed for better and worse, and
    /// takes nothing from elsewhere.
    #[test]
    fn a_page_shows_its_views_against_the_baseline() {
        let scores = |mean, light| Scores {
            light,
            mean,
            ..Scores::default()
        };
        let row = |mean, light| {
            let mut rest = [None; STILL - SCORES];
            rest[0] = Some(0.0625);
            let mut row = Row::new("a/<b>".to_owned(), &scores(mean, light), rest);
            row.set("m.detail", Some(light));
            row
        };
        let page = html(&Page {
            notes: vec!["At 1280x720 & more.".to_owned()],
            views: vec![View {
                row: row(0.25, 0.9),
                parts: vec![Part {
                    name: "bounced".to_owned(),
                    scores: scores(0.5, 1.0),
                }],
                things: vec![Part {
                    name: "Vase".to_owned(),
                    scores: scores(0.75, 1.0),
                }],
                pictures: ["r.png", "t.png", "m.png"].map(str::to_owned),
                moved: Some(["w.png", "h.png"].map(str::to_owned)),
                fogged: true,
            }],
            baseline: vec![row(0.125, 0.8)],
        });
        for part in [
            "<h1>Render lab: 0.2500</h1>",
            "At 1280x720 &amp; more.",
            "<td>a/&lt;b&gt;</td>",
            "0.2500<small class=\"worse\">+0.1250</small>",
            "0.9000<small class=\"better\">+0.1000</small>",
            "src=\"m.png\"",
            "<figcaption>Moving</figcaption><a href=\"w.png\">",
            "<th>As played</th><th>shows</th>",
            "without the fog of play",
            "<th>t.crawl</th><th>e.crawl</th></tr>",
            "<td>-</td></tr>",
            "<td>0.0625<small",
            "<td>bounced</td>",
            "<th>Thing</th>",
            "<td>Vase</td><td>1.0000</td><td>0.7500</td>",
        ] {
            assert!(page.contains(part), "no {part} in {page}");
        }
        assert!(!page.contains("http"), "{page}");
    }
}
