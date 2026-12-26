//! `gg render-lab`: how far the realtime raster is from the path tracer, in numbers and pictures.
//!
//! - It runs the release build of the game that keeps a [`BASELINE`], headless and paused
//!   ([`game`]), and captures each view's light twice: as the raster draws it 8 s after a cut to it,
//!   and as paths traced find it. Between the two it films the view standing still.
//! - Some views it plays too: at a player's render scale, moving, or in a world that moves
//!   ([`played`]). Others it times against another build ([`timed`]).
//! - Traced light is slow and changes seldom, so it's kept by what it depends on ([`mod@key`]).
//! - gg-lab scores the pairs, holds the scores to the file in the repository, and writes the page.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::Failure;
use gg_api::fetch::Fetch;
use gg_core::gpu_turn;
use gg_lab::played::settling;
use gg_lab::show::{self, Tonemapper};
use gg_lab::surface::Blocks;
use gg_lab::table::{self, Part, Row, Table};
use gg_lab::{Image, Surfaces, page, score_things};
use serde_json::{Value, json};

use crate::cli::{Parsed, bad};
use crate::game::Pick;
use crate::{build, codes};

mod game;
mod key;
mod played;
mod timed;
mod traced;

use game::{Exposure, Game, SCORED, TICKS, View};
use key::{Assets, Digests, key};
use played::{PLAYED, Played, Stood};

/// The view's size, and the paths a pixel of its reference, unless others are asked for. The
/// baseline's are of this size.
const SIZE: [u32; 2] = [1280, 720];
const PATHS: u32 = 4_096;

/// The most paths and pixels a side asked for.
const MOST_PATHS: u32 = 1 << 20;
const MOST_SIDE: u32 = 8_192;

/// The file beside a game's manifest that names the lab's scenes and holds their baseline. The game
/// that has one is the lab's.
const BASELINE: &str = "render_lab.scores";

/// The comments that start it.
const BASELINE_HEAD: &str = "\
The render lab's scenes, and how far the realtime raster is from the path tracer in each view.
`cargo gg render-lab --check` holds a change to it, and `--update` writes it. `cargo gg help
render-lab` says what each number is.
";

/// The passes left out of the raster: what follows the light, and what the tracer leaves out too.
const SKIPPED: [&str; 7] = [
    "auto_exposure",
    "bloom",
    "color_grading",
    "depth_of_field",
    "fog",
    "lens",
    "motion_blur",
];

/// The frames in a row whose changes are a view's flicker, or as many as the game holds of a large
/// view. Flicker comes in bursts, as probes wake, so a single change says little.
const FILMED: u32 = 17;

/// The frames a view stands still for its crawl: some 5 s of them, as long as an eye rests on it.
const STILL: u64 = 300;

/// The frames after a cut at which a view's light is captured besides, to tell when it has settled: 2 s
/// in, and 32 s in, by when it hardly moves.
const EARLY: u64 = 120;
const SETTLED: u64 = 1_920;

/// How many views draw at once, each in a run of its own.
const AT_ONCE: usize = if gpu_turn::ONE_AT_A_TIME { 1 } else { 3 };

/// How many of the things a view shows are named beside its scores, those with the largest `mean`.
const WORST: usize = 4;

/// Changes as what a key names, or how a reference is captured, does.
const VERSION: &str = "1";

/// What `gg render-lab` was asked.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    /// None are those the [`BASELINE`] names.
    scenes: Vec<String>,
    /// Only the views of this name, whatever its case.
    view: Option<String>,
    size: [u32; 2],
    paths: u32,
    references: Option<PathBuf>,
    /// The executable to run rather than build.
    game: Option<PathBuf>,
    fresh: bool,
    parts: bool,
    /// Whether to time views rather than score them, against this build's executable or, for none, the
    /// one kept.
    timed: Option<Option<PathBuf>>,
    held: Held,
    /// The game, if it's asked for in a project.
    project: Option<PathBuf>,
}

/// What happens with the baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Shown,
    Checked,
    Updated,
}

/// Reads `gg render-lab`'s arguments.
pub(crate) fn parse(parsed: &mut Parsed) -> Result<Asked, Failure> {
    parsed.positional(0, 0, "render-lab [--scene <NAME>]... [--view <NAME>]")?;
    let names = parsed.values("--scene");
    let scenes: Vec<String> = (names.iter().flat_map(|names| names.split(',')))
        .map(|name| name.trim().to_owned())
        .collect();
    let plain = |name: &String| {
        let mut bytes = name.bytes();
        !name.is_empty() && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    };
    if let Some(name) = scenes.iter().find(|name| !plain(name)) {
        return Err(bad(format!(
            "`--scene` takes the name of a file in the game's `scenes`, as `sponza`, not `{name}`"
        )));
    }
    let size = match parsed.value("--size") {
        None => SIZE,
        Some(given) => {
            let sides = given.split_once('x');
            let sides = sides.and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?]));
            sides
                .filter(|sides: &[u32; 2]| sides.iter().all(|side| (8..=MOST_SIDE).contains(side)))
                .ok_or_else(|| {
                    bad(format!(
                        "`--size` takes a width and height of 8 to {MOST_SIDE}, as `1280x720`, not \
                         `{given}`"
                    ))
                })?
        }
    };
    let paths = match parsed.value("--paths") {
        None => PATHS,
        Some(given) => (given.parse().ok())
            .filter(|paths| (2..=MOST_PATHS).contains(paths))
            .ok_or_else(|| {
                bad(format!(
                    "`--paths` takes a number from 2 to {MOST_PATHS}, not `{given}`"
                ))
            })?,
    };
    let absolute = |given: Option<String>| {
        let path = given.map(|given| {
            std::path::absolute(&given).map_err(|error| bad(format!("`{given}`: {error}")))
        });
        path.transpose()
    };
    let held = match (parsed.switch("--check"), parsed.switch("--update")) {
        (true, true) => {
            return Err(bad("`--check` and `--update` don't go together".to_owned()));
        }
        (true, false) => Held::Checked,
        (false, true) => Held::Updated,
        (false, false) => Held::Shown,
    };
    let (fresh, parts) = (parsed.switch("--fresh"), parsed.switch("--parts"));
    let against = absolute(parsed.value("--against"))?;
    let timed = match (parsed.switch("--time"), against) {
        (true, against) => Some(against),
        (false, None) => None,
        (false, Some(_)) => return Err(bad("`--against` goes with `--time`".to_owned())),
    };
    if timed.is_some() && (fresh || parts || size != SIZE || paths != PATHS) {
        return Err(bad(
            "`--time` scores nothing, so it takes no `--fresh`, `--parts`, `--paths` or `--size`"
                .to_owned(),
        ));
    }
    if held != Held::Shown && size != SIZE {
        return Err(bad(
            "the baseline is of views of 1280x720, so `--check` and `--update` take no other \
             `--size`"
                .to_owned(),
        ));
    }
    Ok(Asked {
        scenes,
        view: parsed.value("--view"),
        size,
        paths,
        references: absolute(parsed.value("--references"))?,
        game: absolute(parsed.value("--game"))?,
        fresh,
        parts,
        timed,
        held,
        project: parsed.scope()?.map(|scope| scope.dir().to_owned()),
    })
}

/// Why the lab can't go on.
fn failed(what: String) -> Failure {
    Failure::new(codes::GG_RENDER_LAB, what)
}

/// `result`'s error as one of doing `what` to the file at `path`.
fn filed<T>(result: std::io::Result<T>, what: &str, path: &Path) -> Result<T, Failure> {
    result.map_err(|error| failed(format!("can't {what} {}: {error}", path.display())))
}

/// Says on stderr how the lab goes.
fn told(line: &str) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stderr leaves nowhere to report to"
    )]
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Where a run finds and keeps things.
struct Lab<'a> {
    asked: &'a Asked,
    /// The game's directory.
    project: PathBuf,
    /// `target/render-lab`, where the page and its pictures go.
    out: PathBuf,
    references: PathBuf,
    exe: PathBuf,
    /// How gg reaches the game, but for its process.
    pick: Pick,
    /// Which views are played, and how.
    played: Played,
    /// Held while paths trace, which take the whole GPU.
    tracing: Mutex<()>,
}

/// Scores the views `asked` names, and prints them on stdout and in the page.
///
/// # Errors
///
/// - `gg.render_lab`: no game keeps a lab, no view is there to score, `--check` can't draw a scene
///   of the baseline's, or the game, the GPU or a file fails.
/// - `gg.render_lab_worse`: `--check` finds a view worse than the baseline, a view of its gone, or
///   with `--time` a slower one.
/// - Those of building the game and of its tool API.
pub(crate) fn lab(asked: &Asked) -> Result<(), Failure> {
    let metadata = build::metadata(false, asked.project.as_deref())?;
    let (package, project) = keeper(&metadata, asked.project.as_deref())?;
    let place = |key: &str| PathBuf::from(metadata[key].as_str().unwrap_or_default());
    let root = place("workspace_root");
    let out = place("target_directory").join("render-lab");
    let references = asked.references.clone();
    let references = references.unwrap_or_else(|| out.join("references"));
    for folder in [&out, &references] {
        filed(fs::create_dir_all(folder), "make", folder)?;
    }
    let baseline_path = project.join(BASELINE);
    let text = filed(fs::read_to_string(&baseline_path), "read", &baseline_path)?;
    let baseline = table::read(&text)
        .map_err(|(line, why)| failed(format!("{}:{line}: {why}", baseline_path.display())))?;

    let named = !asked.scenes.is_empty();
    let scenes = match named {
        true => &asked.scenes,
        false => &baseline.scenes,
    };
    // A game that fetches nothing has no list.
    let fetched = match project.join(Fetch::FILE).is_file() {
        true => Fetch::read(&project)?,
        false => Fetch(Vec::new()),
    };
    let mut there = Vec::new();
    // The scenes not drawn, and why.
    let mut undrawn = Vec::new();
    for scene in scenes {
        let path = project.join("scenes").join(format!("{scene}.ron"));
        match missing(&path, &fetched, &project) {
            None => there.push((scene.as_str(), path)),
            Some(why) if named => return Err(failed(format!("{scene}: {why}"))),
            Some(why) => undrawn.push((scene.as_str(), why)),
        }
    }
    // What isn't drawn can't be held to its scores. One view asked for by its name says nothing of
    // the other scenes.
    if asked.held == Held::Checked && asked.view.is_none() && !undrawn.is_empty() {
        let why = undrawn.iter().map(|(scene, why)| format!("{scene}: {why}"));
        let why: Vec<String> = why.collect();
        return Err(failed(format!(
            "`--check` can't draw every scene of the baseline's, and `--scene` names those to check \
             alone. {}",
            why.join("; ")
        )));
    }
    let skipped = undrawn
        .iter()
        .map(|(scene, why)| format!("{scene}: skipped, because {why}"));
    let skipped: Vec<String> = skipped.collect();
    for line in &skipped {
        told(line);
    }

    let exe = match &asked.game {
        Some(exe) => exe.clone(),
        None => {
            let package = build::package(&package, Some(&root))?;
            build::build(&package.binary, &["--release"], Some(&root))?.exe
        }
    };
    let pick = Pick {
        pid: None,
        app: None,
        timeout: Duration::from_secs(30),
        client: "render-lab".to_owned(),
        grant: None,
        project: None,
    };
    crate::ops::remove_if_present(&out.join("game.log"));
    let played_path = project.join(PLAYED);
    let played = match played_path.is_file() {
        true => filed(fs::read_to_string(&played_path), "read", &played_path)?,
        false => String::new(),
    };
    let played = Played::read(&played)
        .map_err(|(line, why)| failed(format!("{}:{line}: {why}", played_path.display())))?;
    let lab = Lab {
        asked,
        project,
        out,
        references,
        exe,
        pick,
        played,
        tracing: Mutex::new(()),
    };
    if let Some(against) = &asked.timed {
        return lab.time(&there, against.as_deref());
    }
    let views = lab.views(&there)?;
    if views.is_empty() {
        let of = asked.view.as_deref();
        let of = of.map_or_else(String::new, |view| format!(" named `{view}`"));
        return Err(failed(format!("the lab's scenes have no view{of} here")));
    }

    let rows: Vec<Row> = views.iter().map(|view| view.row.clone()).collect();
    let page = lab.out.join("index.html");
    let mut notes = vec![format!(
        "At {}x{}, {} paths a pixel, {TICKS} ticks into each scene.",
        asked.size[0], asked.size[1], asked.paths
    )];
    notes.extend(skipped);
    let shown = page::Page {
        notes,
        views,
        // Another size's scores aren't comparable.
        baseline: match asked.size == SIZE {
            true => baseline.rows.clone(),
            false => Vec::new(),
        },
    };
    filed(fs::write(&page, page::html(&shown)), "write", &page)?;
    let mut text = table::lines(&rows);
    for view in shown.views.iter().filter(|view| !view.parts.is_empty()) {
        text += &format!(
            "\n{}, by parts\n{}",
            view.row.view,
            table::part_lines(&view.parts)
        );
    }
    text += "\n";
    for view in &shown.views {
        // What to look at first.
        let worst = view.things.iter().take(WORST).map(|thing| {
            let Part { name, scores } = thing;
            format!("{name} {:.4}", scores.mean)
        });
        let worst: Vec<String> = worst.collect();
        text += &format!("worst in {}: {}\n", view.row.view, worst.join(", "));
    }
    let fogged = shown.views.iter().filter(|view| view.fogged);
    let fogged: Vec<&str> = fogged.map(|view| view.row.view.as_str()).collect();
    if !fogged.is_empty() {
        text += &format!("without the fog of play: {}\n", fogged.join(", "));
    }
    text += &format!("\nlab {:.4}", table::lab(&rows).unwrap_or_default());
    let kept: Vec<Row> = (shown.baseline.iter())
        .filter(|kept| rows.iter().any(|row| row.view == kept.view))
        .cloned()
        .collect();
    if kept.len() == rows.len()
        && let Some(kept) = table::lab(&kept)
    {
        text += &format!(", {kept:.4} in the baseline");
    }
    text += &format!("\npage {}", page.display());
    print(&text)?;
    let undrawn: Vec<&str> = undrawn.iter().map(|&(scene, _)| scene).collect();
    let lost = lost(asked, &baseline.rows, &rows, &undrawn);
    match asked.held {
        Held::Shown => Ok(()),
        Held::Updated => {
            // A baseline that takes a loss says which.
            let worse = worse(&baseline.rows, &rows);
            if !worse.is_empty() {
                print(&format!("the baseline takes a loss:\n{}", worse.join("\n")))?;
            }
            let mut kept = baseline.rows.clone();
            kept.retain(|row| !lost.contains(&row.view.as_str()));
            let updated = Table {
                rows: table::merged(kept, &rows),
                scenes: baseline.scenes.clone(),
            };
            let text = table::write(BASELINE_HEAD, &updated);
            filed(fs::write(&baseline_path, text), "write", &baseline_path)
        }
        Held::Checked => checked(&baseline.rows, &rows, &lost),
    }
}

/// The views of `baseline` that a run as `asked` meant to draw and that aren't in `rows`: their
/// scenes have them no more, or aren't the lab's. The `undrawn` scenes' views aren't among them.
fn lost<'a>(asked: &Asked, baseline: &'a [Row], rows: &[Row], undrawn: &[&str]) -> Vec<&'a str> {
    let meant = |view: &str| {
        let scene = view.split('/').next().unwrap_or(view);
        asked.view.is_none()
            && !undrawn.contains(&scene)
            && (asked.scenes.is_empty() || asked.scenes.iter().any(|named| named == scene))
    };
    let views = baseline.iter().map(|kept| kept.view.as_str());
    views
        .filter(|&view| meant(view) && rows.iter().all(|row| row.view != view))
        .collect()
}

/// The frames of `size` to film: `most`, or as many as one call holds.
fn filmed(size: [u32; 2], most: u32) -> u32 {
    let bytes = 4 * size.map(u64::from).iter().product::<u64>();
    most.min((gg_api::MOST_FRAMES_BYTES / bytes.max(1)) as u32)
}

/// What `traced` light is multiplied by to be shown as a view of `exposure` shows it.
fn brighter(exposure: Exposure, traced: &Image) -> f32 {
    match exposure {
        Exposure::Fixed => 1.0,
        Exposure::Adapts {
            compensation,
            percentiles,
        } => show::adapted(traced, percentiles, compensation),
    }
}

/// Prints `text` on stdout.
fn print(text: &str) -> Result<(), Failure> {
    writeln!(std::io::stdout(), "{text}").map_err(|error| failed(format!("can't print: {error}")))
}

/// How `rows` are worse than `baseline`'s of their views, a sentence each.
fn worse(baseline: &[Row], rows: &[Row]) -> Vec<String> {
    let mut worse = Vec::new();
    for row in rows {
        match baseline.iter().find(|kept| kept.view == row.view) {
            Some(kept) => worse.extend(table::worse(kept, row)),
            None => told(&format!("{}: the baseline has no scores of it", row.view)),
        }
    }
    worse
}

/// Fails with `gg.render_lab_worse` if any of `rows` is worse than `baseline`'s of its view, or if
/// views are `lost`, because a view that isn't drawn can't be held to anything.
fn checked(baseline: &[Row], rows: &[Row], lost: &[&str]) -> Result<(), Failure> {
    let lost = lost.iter().map(|view| {
        format!("{view}: the baseline has its scores, and the lab's scenes no such view")
    });
    let worse: Vec<String> = lost.chain(worse(baseline, rows)).collect();
    if worse.is_empty() {
        return Ok(());
    }
    Err(Failure::new(codes::GG_RENDER_LAB_WORSE, worse.join("; ")))
}

/// The game that keeps the lab, by its package's name and its directory: the one in `project`, else
/// the one of the workspace `metadata` describes that has a [`BASELINE`].
fn keeper(metadata: &Value, project: Option<&Path>) -> Result<(String, PathBuf), Failure> {
    let packages = metadata["packages"].as_array().into_iter().flatten();
    let keepers = packages.filter_map(|package| {
        let folder = Path::new(package["manifest_path"].as_str()?).parent()?;
        let same = |project: &Path| {
            let [ours, theirs] = [folder, project].map(fs::canonicalize);
            ours.is_ok_and(|ours| theirs.is_ok_and(|theirs| ours == theirs))
        };
        let keeps = folder.join(BASELINE).is_file() && project.is_none_or(same);
        keeps.then(|| Some((package["name"].as_str()?.to_owned(), folder.to_owned())))?
    });
    let keepers: Vec<_> = keepers.collect();
    match <[_; 1]>::try_from(keepers) {
        Ok([keeper]) => Ok(keeper),
        Err(keepers) if keepers.is_empty() => Err(failed(format!(
            "no game here keeps a render lab: a `{BASELINE}` beside its manifest, with a line \
             `scenes` and their names"
        ))),
        Err(keepers) => {
            let names: Vec<String> = keepers.into_iter().map(|(name, _)| name).collect();
            Err(failed(format!(
                "{} keep a render lab: `--project` says which",
                names.join(" and ")
            )))
        }
    }
}

/// Why the scene at `path` can't be drawn here, if it can't: its file or fetched files aren't
/// there.
fn missing(path: &Path, fetched: &Fetch, project: &Path) -> Option<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Some("the game has no such scene yet".to_owned());
    };
    let named = fetched.0.iter().filter(|source| {
        let mut ids = source.ids.values();
        ids.any(|id| text.contains(&format!("\"{id}\"")))
    });
    for source in named {
        let folder = project.join(&source.into);
        if let Some(file) = source
            .files
            .keys()
            .find(|file| !folder.join(file).is_file())
        {
            return Some(format!(
                "{}/{file} isn't here, which `gg --project {} fetch` fetches",
                source.into,
                project.display()
            ));
        }
    }
    None
}

impl Lab<'_> {
    /// Starts the game anew.
    ///
    /// Each view has a run of its own, because a view's settled light depends a little on what its run
    /// drew before: Bistro's bounce light settles 2% brighter after Sponza's than in a fresh run.
    fn game(&self) -> Result<Game, Failure> {
        let log = self.out.join("game.log");
        Game::start(&self.exe, self.asked.size, &log, &self.pick)
    }

    /// The views of the scene at `path`, kept by its text.
    fn views_of(&self, path: &Path) -> Result<Vec<View>, Failure> {
        let text = filed(fs::read(path), "read", path)?;
        let kept = format!("views-{}.json", &gg_sha256::sha256(&text)[..32]);
        let kept = self.out.join(kept);
        let read = fs::read_to_string(&kept).ok();
        if let Some(views) = read.and_then(|text| serde_json::from_str(&text).ok()) {
            return Ok(views);
        }
        let mut game = self.game()?;
        game.open(path)?;
        let views = game.views()?;
        let text = serde_json::to_string(&views).expect("views are JSON");
        filed(fs::write(&kept, text), "write", &kept)?;
        Ok(views)
    }

    /// The views asked for of `scenes`, each a name and its file: each view's name, its scene's file and
    /// itself.
    fn named<'a>(
        &self,
        scenes: &'a [(&str, PathBuf)],
    ) -> Result<Vec<(String, &'a Path, View)>, Failure> {
        let (mut there, mut asked) = (Vec::new(), Vec::new());
        for (scene, path) in scenes {
            for view in self.views_of(path)? {
                let named = view.named.as_ref().map(|(name, _)| name.as_str());
                let name = match named {
                    Some(named) => format!("{scene}/{named}"),
                    None => (*scene).to_owned(),
                };
                there.push(name.clone());
                let shown = named.unwrap_or(scene);
                let wanted = self.asked.view.as_deref();
                if wanted.is_none_or(|wanted| wanted.eq_ignore_ascii_case(shown)) {
                    asked.push((name, path.as_path(), view));
                }
            }
        }
        match self.played.gone(&there) {
            Some(gone) => Err(failed(format!(
                "{} plays {gone}, and its scene has no such view",
                self.project.join(PLAYED).display()
            ))),
            None => Ok(asked),
        }
    }

    /// Scores each view asked for of `scenes`, each a name and its file, [`AT_ONCE`] at a time.
    fn views(&self, scenes: &[(&str, PathBuf)]) -> Result<Vec<page::View>, Failure> {
        let assets = Assets::read(&self.project);
        let digests_file = self.out.join("digests");
        let mut digests = Digests::read(digests_file.clone());
        let mut asked = Vec::new();
        for (name, path, view) in self.named(scenes)? {
            let named = view.named.as_ref().map(|(name, _)| name.as_str());
            let digest = digests.scene(&assets, path, named);
            let digest = filed(digest, "read the files of", path)?;
            asked.push((name, path, digest, view));
        }
        filed(digests.write(), "write", &digests_file)?;

        // A run spends its time loading on the CPU, then drawing on the GPU, so runs overlap well.
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let scored: Vec<_> = thread::scope(|scope| {
            let workers = [(); AT_ONCE].map(|()| {
                scope.spawn(|| {
                    let mut scored = Vec::new();
                    while !failed.load(Ordering::Relaxed)
                        && let at = next.fetch_add(1, Ordering::Relaxed)
                        && let Some((name, path, digest, view)) = asked.get(at)
                    {
                        let pair = self.view(path, digest, name.clone(), view);
                        let view = pair.and_then(|pair| pair.scored(&self.out));
                        failed.fetch_or(view.is_err(), Ordering::Relaxed);
                        scored.push((at, view));
                    }
                    scored
                })
            });
            let workers = workers.into_iter();
            workers
                .flat_map(|worker| worker.join().expect("a view doesn't panic"))
                .collect()
        });
        let mut scored = scored;
        scored.sort_by_key(|&(at, _)| at);
        scored.into_iter().map(|(_, view)| view).collect()
    }

    /// Captures `view`, named `name`, of the scene at `path`, whose files' digest is
    /// `digest`.
    fn view(&self, path: &Path, digest: &str, name: String, view: &View) -> Result<Pair, Failure> {
        let started = Instant::now();
        let game = &mut self.game()?;
        let tracer = game.tracer()?;
        game.viewport(json!({"skip": SKIPPED}))?;
        game.open(path)?;
        game.show(view)?;
        // Its first light comes as meshes and textures load, so the clock starts at a cut once they have.
        game.lit()?;
        let cut = game.cut()?;
        game.lit()?;
        let shows = game.frames()? - cut;
        let mut course = vec![(shows, Blocks::of(&self.light(game, json!({}))?))];
        if shows < EARLY {
            game.reach(cut + EARLY)?;
            course.push((EARLY, Blocks::of(&self.light(game, json!({}))?)));
        }
        game.reach(cut + SCORED)?;
        let mut realtime = self.light(game, json!({}))?;
        // A capture of light that settles later than its frame is of when it did.
        course.push((SCORED.max(shows), Blocks::of(&realtime)));
        let drew = started.elapsed();
        let tonemapper = Tonemapper::named(&view.look.tonemapper).ok_or_else(|| {
            let named = &view.look.tonemapper;
            failed(format!("{name}: the lab knows no tonemapper `{named}`"))
        })?;
        let still = self.still(game, &realtime, tonemapper)?;
        game.reach(cut + SETTLED)?;
        let last = SETTLED.max(shows);
        course.push((last, Blocks::of(&self.light(game, json!({}))?)));
        // The parts of the light come last: a frame that shows a part leaves out passes that average
        // over frames, which then start over.
        let (surfaces, shown) = self.showing(game)?;
        if view.look.sky == "ClearColor" {
            gg_lab::blackened(&mut realtime, &shown);
        }
        let things = self.things(game, &surfaces)?;
        let stood = started.elapsed() - drew;
        let viewpoint = game.seen()?;
        let seen = serde_json::to_string(&viewpoint).unwrap_or_default();
        let subject = Subject {
            name: &name,
            digest,
            seen: &seen,
            tracer: &tracer,
        };
        let (traced, noise) = self.reference(game, &subject, &surfaces)?;
        let parts = match self.asked.parts {
            true => self.parts(game, &subject, view, &traced, &surfaces)?,
            false => Vec::new(),
        };
        let brighter = brighter(view.look.exposure, &traced);
        let plays = Instant::now();
        let mut found = self.play(
            game,
            Stood {
                name: &name,
                seen: viewpoint,
                surfaces: &surfaces,
                traced: &traced,
                brighter,
                tonemapper,
            },
        )?;
        let settled = settling(&surfaces, &course);
        found
            .scores
            .extend(settled.map_err(|why| failed(format!("{name}: {why}")))?);

        told(&format!(
            "{name}: drawn in {:.1} s, stood still for {:.1} and played for {:.1}, of {:.1}",
            drew.as_secs_f32(),
            stood.as_secs_f32(),
            plays.elapsed().as_secs_f32(),
            started.elapsed().as_secs_f32()
        ));
        Ok(Pair {
            name,
            realtime,
            traced,
            noise,
            surfaces,
            still,
            parts,
            things,
            found,
            tonemapper,
            brighter,
            fogged: view.look.fog,
        })
    }

    /// What the view shows, each thing by its name and its blocks, the largest first.
    fn things(
        &self,
        game: &mut Game,
        surfaces: &Surfaces,
    ) -> Result<Vec<(String, Vec<usize>)>, Failure> {
        let path = self.out.join(format!("ids-{}.png", game.pid()));
        game.capture(&path, json!({"view_mode": {"image": "view ids"}}))?;
        let ids = filed(fs::read(&path), "read", &path)?;
        crate::ops::remove_if_present(&path);
        let ids = show::read_png(&ids).map_err(failed)?;
        let mut things = Vec::new();
        for blocks in surfaces.things(&ids).map_err(failed)? {
            // One in the midst of its blocks says where to look, because things share names.
            let [x, y] = surfaces.middle(blocks[blocks.len() / 2]);
            if let Some(name) = game.shown_at([x, y])? {
                things.push((format!("{name} at {x},{y}"), blocks));
            }
        }
        Ok(things)
    }

    /// What the view shows as it stands still, `realtime` being its light just captured: the frames
    /// in a row first, so that they follow it.
    fn still(
        &self,
        game: &mut Game,
        realtime: &Image,
        tonemapper: Tonemapper,
    ) -> Result<Still, Failure> {
        let first = game.frames()?;
        let film = self.film(game, realtime.size)?;
        game.reach(first + STILL)?;
        let later = self.light(game, json!({}))?;
        let far = [realtime, &later].map(|light| Blocks::of(&show::shown(light, tonemapper)));
        Ok(Still { film, far })
    }

    /// The next [`FILMED`] frames in a row of a view of `size`.
    fn film(&self, game: &mut Game, size: [u32; 2]) -> Result<Vec<Blocks>, Failure> {
        let folder = self.out.join(format!("frames-{}", game.pid()));
        filed(fs::create_dir_all(&folder), "make", &folder)?;
        let film = game
            .film(&folder, filmed(size, FILMED), &[])
            .and_then(|frames| {
                let read = |path: PathBuf| {
                    let file = filed(fs::read(&path), "read", &path)?;
                    let shown = show::read_png(&file);
                    let shown =
                        shown.map_err(|why| failed(format!("{}: {why}", path.display())))?;
                    Ok(Blocks::of(&shown))
                };
                frames.into_iter().map(read).collect::<Result<Vec<_>, _>>()
            });
        let removed = filed(fs::remove_dir_all(&folder), "remove", &folder);
        let film = film?;
        removed?;
        Ok(film)
    }

    /// What the view shows, and what [`surfaces`](Self::surfaces) answers of it.
    fn showing(&self, game: &mut Game) -> Result<(Surfaces, [Image; 2]), Failure> {
        let shown = self.surfaces(game)?;
        let normal = self.light(game, json!({"view_mode": "normal"}))?;
        let surfaces = Surfaces::of(&shown[0], &normal, &shown[1]).map_err(failed)?;
        Ok((surfaces, shown))
    }

    /// What the view draws surfaces in: images black where it shows none, as where it shows its clear
    /// color, which isn't light, so paths find none there.
    fn surfaces(&self, game: &mut Game) -> Result<[Image; 2], Failure> {
        Ok([
            // Unlit things show no normal, and black ones no color.
            self.light(game, json!({"view_mode": "base_color"}))?,
            self.light(game, json!({"view_mode": "vertex_normal"}))?,
        ])
    }

    /// The view's light now, captured with `more` of a capture's parameters.
    fn light(&self, game: &mut Game, more: Value) -> Result<Image, Failure> {
        let path = self.out.join(format!("light-{}.pfm", game.pid()));
        game.capture(&path, more)?;
        let light = read_light(&path);
        crate::ops::remove_if_present(&path);
        light
    }
}

/// What a view shows as it stands still.
struct Still {
    /// Frames in a row.
    film: Vec<Blocks>,
    /// The picture scored, and the one [`STILL`] frames later.
    far: [Blocks; 2],
}

/// A view's light, realtime and traced.
struct Pair {
    name: String,
    realtime: Image,
    traced: Image,
    /// The score of the traced light's noise.
    noise: f32,
    surfaces: Surfaces,
    still: Still,
    parts: Vec<Part>,
    /// What it shows, by name, and each one's blocks.
    things: Vec<(String, Vec<usize>)>,
    /// How its light settled, and what playing it found.
    found: played::Found,
    tonemapper: Tonemapper,
    /// What its light is multiplied by to be shown.
    brighter: f32,
    fogged: bool,
}

impl Pair {
    /// Scores the two and writes their pictures in `out`, exposed as play shows them.
    fn scored(self, out: &Path) -> Result<page::View, Failure> {
        let Self {
            name,
            realtime,
            traced,
            noise,
            surfaces,
            still,
            parts,
            things,
            found,
            tonemapper,
            brighter,
            fogged,
        } = self;
        let compared = |why: String| failed(format!("{name}: {why}"));
        let shown = [&realtime, &traced].map(|light| {
            let light = gg_lab::mixed(&[(brighter, light)]);
            show::shown(&light, tonemapper)
        });
        let pair = table::Pair {
            realtime: &realtime,
            traced: &traced,
            shown: [&shown[0], &shown[1]],
            surfaces: &surfaces,
            film: &still.film,
            far: &still.far,
            noise,
        };
        let mut row = Row::of(name.clone(), &pair).map_err(compared)?;
        for &(score, number) in &found.scores {
            row.set(score, number);
        }
        let (names, blocks): (Vec<_>, Vec<_>) = things.into_iter().unzip();
        let scores = score_things(&realtime, &traced, &surfaces, &blocks).map_err(compared)?;
        let mut things: Vec<Part> = (names.into_iter().zip(scores))
            .map(|(name, scores)| Part { name, scores })
            .collect();
        things.sort_by(|a, b| b.scores.mean.total_cmp(&a.scores.mean));
        let map = show::map(&realtime, &traced);
        let slug = slug(&name);
        let written = |kind: &str, picture: &Image| {
            let file = format!("{slug}-{kind}.png");
            let path = out.join(&file);
            let png = show::png(picture).map_err(compared)?;
            filed(fs::write(&path, png), "write", &path)?;
            Ok::<_, Failure>(file)
        };
        let moved = match &found.moved {
            Some([moving, held]) => Some([written("moving", moving)?, written("held", held)?]),
            None => None,
        };
        Ok(page::View {
            pictures: [
                written("realtime", &shown[0])?,
                written("traced", &shown[1])?,
                written("map", &map)?,
            ],
            row,
            parts,
            things,
            moved,
            fogged,
        })
    }
}

/// What a reference is of, besides what the lab says of them all.
struct Subject<'a> {
    name: &'a str,
    /// The scene's files' digest.
    digest: &'a str,
    /// The viewpoint, as JSON.
    seen: &'a str,
    /// The digest of the tracer the game was built with.
    tracer: &'a str,
}

fn read_light(path: &Path) -> Result<Image, Failure> {
    let bytes = filed(fs::read(path), "read", path)?;
    gg_lab::read(&bytes).map_err(|why| failed(format!("{}: {why}", path.display())))
}

/// `name` as a file's: letters and digits, dashes between.
fn slug(name: &str) -> String {
    let words = name.split(|of: char| !of.is_ascii_alphanumeric());
    let words: Vec<String> = (words.filter(|word| !word.is_empty()))
        .map(str::to_ascii_lowercase)
        .collect();
    words.join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(args: &[&str]) -> Result<Asked, String> {
        let args: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
        let mut parsed = Parsed::new(&args).map_err(|failure| failure.message)?;
        parse(&mut parsed).map_err(|failure| failure.message)
    }

    /// The largest view asked for still has changes to score, in no more than a call holds.
    #[test]
    fn large_views_are_filmed_for_fewer_frames() {
        assert_eq!(filmed(SIZE, FILMED), FILMED);
        let most = filmed([MOST_SIDE; 2], FILMED);
        assert!((2..FILMED).contains(&most), "{most}");
        let bytes = u64::from(most) * u64::from(MOST_SIDE).pow(2) * 4;
        assert!(bytes <= gg_api::MOST_FRAMES_BYTES);
    }

    #[test]
    fn arguments_narrow_the_lab() {
        let all = asked(&[]).expect("the whole lab");
        assert_eq!(all.size, SIZE);
        assert_eq!((all.paths, all.held), (PATHS, Held::Shown));
        assert!(all.scenes.is_empty() && all.view.is_none() && !all.parts && !all.fresh);
        assert_eq!(all.timed, None);

        let some = asked(&[
            "--scene",
            "sponza,bistro",
            "--scene",
            "lab",
            "--view",
            "Height fog",
            "--parts",
            "--update",
            "--paths",
            "64",
        ])
        .expect("a part of it");
        assert_eq!(some.scenes, ["sponza", "bistro", "lab"]);
        assert_eq!(some.view.as_deref(), Some("Height fog"));
        assert_eq!((some.paths, some.held), (64, Held::Updated));
        assert!(some.parts);

        let timed = asked(&["--time", "--against", "other", "--check"]).expect("a build");
        let other = std::path::absolute("other").expect("a path");
        assert_eq!(timed.timed, Some(Some(other)));
        assert_eq!(timed.held, Held::Checked);
        assert_eq!(
            asked(&["--time"]).expect("the kept build").timed,
            Some(None)
        );

        for (args, says) in [
            (&["--scene", "../sponza"][..], "not `../sponza`"),
            (&["--size", "1280"], "as `1280x720`"),
            (&["--size", "4x4"], "as `1280x720`"),
            (&["--paths", "1"], "from 2"),
            (&["--check", "--update"], "don't go together"),
            (&["--check", "--size", "640x360"], "no other `--size`"),
            (&["--against", "other"], "goes with `--time`"),
            (&["--time", "--parts"], "scores nothing"),
        ] {
            let refused = asked(args).expect_err("refused");
            assert!(refused.contains(says), "{refused}");
        }
    }

    /// The lab's game is the one with a file of scores, or the project's.
    #[test]
    fn the_game_with_scores_keeps_the_lab() {
        let root = std::env::temp_dir().join(format!("gg-lab-keeper-{}", std::process::id()));
        let [one, two, three] = ["one", "two", "three"].map(|name| root.join(name));
        for folder in [&one, &two, &three] {
            fs::create_dir_all(folder).expect("a folder");
        }
        let packages = [("a", &one), ("b", &two), ("c", &three)];
        let packages = packages.map(
            |(name, folder)| json!({"name": name, "manifest_path": folder.join("Cargo.toml")}),
        );
        let metadata = json!({ "packages": packages });
        let kept = |project: Option<&Path>| {
            let kept = keeper(&metadata, project);
            kept.map_err(|failure| failure.message)
        };
        let none = kept(None).expect_err("no scores yet");
        assert!(none.contains("no game here keeps"), "{none}");

        fs::write(two.join(BASELINE), "scenes a\n").expect("scores");
        assert_eq!(kept(None), Ok(("b".to_owned(), two.clone())));
        assert!(kept(Some(&one)).is_err());

        fs::write(three.join(BASELINE), "scenes a\n").expect("scores");
        let both = kept(None).expect_err("two labs");
        assert!(both.contains("b and c keep"), "{both}");
        assert_eq!(kept(Some(&three)), Ok(("c".to_owned(), three)));
        fs::remove_dir_all(&root).expect("removed");
    }

    /// `--check` fails for a view gone, which it can't hold to its scores, and `--update` drops such
    /// a view's. A run narrowed to others, or without a scene's models, says nothing of them.
    #[test]
    fn views_gone_from_the_lab_fail_its_check() {
        let row = |view: &str| Row {
            view: view.to_owned(),
            numbers: [Some(1.0); table::COLUMNS.len()],
        };
        let baseline = ["hall/Day", "hall/Night", "yard"].map(row);
        let drawn = ["hall/Day", "hall/Dusk"].map(row);
        let lost = |args: &[&str], undrawn: &[&str]| {
            let asked = asked(args).expect("arguments");
            lost(&asked, &baseline, &drawn, undrawn)
        };
        assert_eq!(lost(&[], &[]), ["hall/Night", "yard"]);
        assert_eq!(lost(&[], &["yard"]), ["hall/Night"]);
        assert_eq!(lost(&["--scene", "hall"], &[]), ["hall/Night"]);
        assert_eq!(lost(&["--view", "Day"], &[]), [""; 0]);

        assert!(checked(&baseline, &drawn, &[]).is_ok());
        let gone = checked(&baseline, &drawn, &["hall/Night"]).expect_err("a view is gone");
        assert_eq!(gone.code, codes::GG_RENDER_LAB_WORSE.as_str());
        assert!(gone.message.starts_with("hall/Night: "), "{}", gone.message);
    }

    /// A scene whose fetched files aren't here says which, and one that needs none is drawn.
    #[test]
    fn scenes_without_their_fetched_files_are_missing() {
        let root = std::env::temp_dir().join(format!("gg-lab-missing-{}", std::process::id()));
        fs::create_dir_all(root.join("models/hall")).expect("a folder");
        let scene = root.join("hall.ron");
        fs::write(&scene, "(ModelRoot: (\"00112233445566aa\"))").expect("a scene");
        let digest = "0".repeat(64);
        let list = format!(
            "[(from: \"https://example.com/hall\", into: \"models/hall\", files: {{\"hall.gltf\": \
             \"{digest}\"}}, ids: {{\"hall.gltf\": \"00112233445566aa\"}})]"
        );
        let fetched = Fetch::parse(&list).expect("a list");
        let why = missing(&scene, &fetched, &root).expect("a missing file");
        assert!(why.starts_with("models/hall/hall.gltf isn't here"), "{why}");
        fs::write(root.join("models/hall/hall.gltf"), "{}").expect("a model");
        assert_eq!(missing(&scene, &fetched, &root), None);
        assert!(missing(&root.join("other.ron"), &fetched, &root).is_some());
        fs::remove_dir_all(&root).expect("removed");
    }

    #[test]
    fn views_names_make_files_names() {
        assert_eq!(slug("sponza/Height fog"), "sponza-height-fog");
        assert_eq!(slug("a//B: 2"), "a-b-2");
    }
}
