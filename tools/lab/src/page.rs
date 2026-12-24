//! The lab's page: its scores against the baseline's, then each view's pictures side by side.

use std::fmt::Write as _;

use gg_core::math::linear_to_srgb;

use crate::show::{STOPS, map_color};
use crate::table::{COLUMNS, Part, Row, lab};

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
    /// Its realtime light, its traced light and the map of where they differ.
    pub pictures: [String; 3],
}

/// The names over each view's pictures.
const PICTURES: [&str; 3] = ["Realtime", "Path traced", "Too bright or too dark"];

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
         <p>The mean of the views' typical errors: how far realtime's light is from the path \
         tracer's in a view's median block of 8 by 8 pixels.</p>\n",
        lab(&rows)
    );
    for note in &page.notes {
        writeln!(out, "<p>{}</p>", escaped(note)).expect("a String takes it");
    }
    let scored = rows.iter().map(|row| {
        let was = page.baseline.iter().find(|kept| kept.view == row.view);
        (row.view.as_str(), row.numbers(), was.map(Row::numbers))
    });
    table(&mut out, "View", scored);
    out.push_str(
        "<p>Light, dark and bright are realtime's total over the traced one, of the whole view and \
         of its darkest and brightest quarters: 1 is right. The rest are errors: 0 is right. \
         Patches, flicker and crawl are of smooth surfaces alone, such as walls: how uneven \
         realtime's light is where the traced light is even, and how much what's shown changes \
         from one frame to the next and over many, as the view stands still.",
    );
    if !page.baseline.is_empty() {
        out.push_str(" Under each is its change from the baseline.");
    }
    out.push_str("</p>\n");
    for view in &page.views {
        let name = escaped(&view.row.view);
        writeln!(
            out,
            "<h2 id=\"{name}\">{name}</h2>\n<div class=\"pictures\">"
        )
        .expect("a String takes it");
        for (title, file) in PICTURES.iter().zip(&view.pictures) {
            let file = escaped(file);
            writeln!(
                out,
                "<figure><figcaption>{title}</figcaption><a href=\"{file}\"><img src=\"{file}\" \
                 alt=\"{name}: {title}\" loading=\"lazy\"></a></figure>"
            )
            .expect("a String takes it");
        }
        out.push_str("</div>\n");
        legend(&mut out);
        if !view.parts.is_empty() {
            let parts = view.parts.iter();
            table(
                &mut out,
                "Part",
                parts.map(|part| (&*part.name, part.numbers(), None)),
            );
        }
    }
    out.push_str("</html>\n");
    out
}

/// A table of `rows`, `first` over their names: each a name, its numbers, and what they were, whose
/// changes go under them.
fn table<'a, const N: usize>(
    out: &mut String,
    first: &str,
    rows: impl Iterator<Item = (&'a str, [f32; N], Option<[f32; N]>)>,
) {
    write!(out, "<div class=\"table\"><table>\n<tr><th>{first}</th>").expect("a String takes it");
    for name in &COLUMNS[..N] {
        write!(out, "<th>{name}</th>").expect("a String takes it");
    }
    out.push_str("</tr>\n");
    for (named, numbers, was) in rows {
        write!(out, "<tr><td>{}</td>", escaped(named)).expect("a String takes it");
        for (at, (number, name)) in numbers.into_iter().zip(COLUMNS).enumerate() {
            write!(out, "<td>{number:.4}").expect("a String takes it");
            if let Some(was) = was.map(|was| was[at]) {
                // How far each is from right.
                let ratio = matches!(name, "light" | "dark" | "bright");
                let off = |of: f32| if ratio { (of - 1.0).abs() } else { of };
                let by = off(number) - off(was);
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
        let row = |typical, light| Row {
            view: "a/<b>".to_owned(),
            scores: Scores {
                light,
                typical,
                ..Scores::default()
            },
            flip: 0.0,
            noise: 0.0,
            patches: 0.0625,
            flicker: 0.0,
            crawl: 0.0,
        };
        let page = html(&Page {
            notes: vec!["At 1280x720 & more.".to_owned()],
            views: vec![View {
                row: row(0.25, 0.9),
                parts: vec![Part {
                    name: "bounced".to_owned(),
                    scores: row(0.5, 1.0).scores,
                }],
                pictures: ["r.png", "t.png", "m.png"].map(str::to_owned),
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
            "<th>patches</th><th>flicker</th><th>crawl</th></tr>",
            "<td>0.0625<small",
            "<td>bounced</td>",
        ] {
            assert!(page.contains(part), "no {part} in {page}");
        }
        assert!(!page.contains("http"), "{page}");
    }
}
