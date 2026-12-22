//! Game-owned checks and the individual conditions a scoped wait can follow.

use std::fs;
use std::io::Read as _;
use std::path::Path;
use std::time::{Duration, Instant};

use gg_api::{Client, Failure, Status};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::game::{self, Pick};
use crate::{bad, codes};

mod loaded;
mod peers;
mod recipe;
mod ui;

const MOST_CASES: usize = 128;
const MOST_STEPS: usize = 32;
const MOST_BYTES: u64 = 32 * 1024;

pub(crate) enum Request {
    Named(Option<String>),
    Wait(Step),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    pub(crate) revision: Option<String>,
    pub(crate) recipe: Option<String>,
    pub(crate) loaded: Option<String>,
    pub(crate) peer_ticks: Option<u64>,
}

impl Scope {
    pub(crate) fn request(self) -> Result<Option<Request>, Failure> {
        let step = match (self.revision, self.recipe, self.loaded, self.peer_ticks) {
            (None, None, None, None) => return Ok(None),
            (Some(revision), None, None, None) if !revision.is_empty() => Step::Revision(revision),
            (None, Some(name), loaded, None) => Step::Recipe {name, loaded},
            (None, None, None, Some(ticks)) => Step::Peers(ticks),
            _ => return Err(bad("Choose one revision, recipe or peer tick count. Only a recipe takes a loaded path.".into())),
        };
        step.validate()?;
        Ok(Some(Request::Wait(step)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    goal: String,
    scene: Option<String>,
    steps: Vec<Step>,
}

impl Case {
    fn advances_play(&self) -> bool {
        self.steps
            .iter()
            .any(|s| matches!(s, Step::Advance(_) | Step::Press { .. }))
    }

    fn needs_local_play(&self) -> bool {
        self.advances_play() || self.steps.iter().any(|s| matches!(s, Step::Ui { .. }))
    }

    fn needs_peers(&self) -> bool {
        self.steps.iter().any(|s| matches!(s, Step::Peers(_)))
    }

    fn requires(&self) -> &'static str {
        if self.needs_local_play() {
            "paused_local_play"
        } else if self.needs_peers() {
            "connected_peers"
        } else if self.steps.iter().any(|s| {
            matches!(
                s,
                Step::Recipe {
                    loaded: Some(_),
                    ..
                }
            )
        }) {
            "running_game"
        } else {
            "files"
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Step {
    #[serde(rename = "step")]
    Advance(u64),
    Ui {
        name: String,
        field: String,
        equals: Value,
    },
    Press {
        ui: String,
        node: String,
        ticks: u64,
    },
    Peers(u64),
    Recipe {
        name: String,
        loaded: Option<String>,
    },
    // A revision belongs to one live run. Only wait can take it.
    #[serde(skip)]
    Revision(String),
}

impl Step {
    fn kind(&self) -> &'static str {
        match self {
            Self::Advance(_) => "step",
            Self::Ui { .. } => "ui",
            Self::Press { .. } => "press",
            Self::Peers(_) => "peers",
            Self::Recipe { .. } => "recipe",
            Self::Revision(_) => "revision",
        }
    }

    fn validate(&self) -> Result<(), Failure> {
        let valid = |name: &str| !name.trim().is_empty() && name.len() <= 512;
        let bounded = |ticks: &u64| (1..=10_000).contains(ticks);
        let ok = match self {
            Self::Press { ui, node, ticks } => valid(ui) && valid(node) && bounded(ticks),
            Self::Advance(ticks) | Self::Peers(ticks) => bounded(ticks),
            Self::Ui {
                name,
                field,
                equals,
            } => {
                valid(name)
                    && valid(field)
                    && matches!(equals, Value::Bool(_) | Value::Number(_) | Value::String(_))
            }
            Self::Recipe { name, loaded } => {
                gg_art::recipe::check_name(name)?;
                loaded.as_deref().is_none_or(|p| {
                    valid(p)
                        && p.split('/').all(|part| {
                            !matches!(part, "" | "." | "..") && !part.contains(['\\', ':'])
                        })
                })
            }
            Self::Revision(revision) => valid(revision),
        };
        if !ok {
            return Err(bad(format!(
                "Invalid {} check. Give nonempty names, scalar UI values and 1 to 10000 ticks.",
                self.kind()
            )));
        }
        Ok(())
    }

    fn grant(&self, pick: &Pick) -> Result<(), Failure> {
        let need = |cap| game::granted(pick, self.kind(), Some(cap));
        match self {
            Self::Recipe { .. } => need("files"),
            Self::Press { .. } => {
                need("input")?;
                need("play")
            }
            Self::Advance(_) => need("play"),
            Self::Revision(_) => need("view"),
            _ => Ok(()),
        }
    }
}

fn project(pick: &Pick) -> Result<&Path, Failure> {
    pick.project
        .as_deref()
        .and_then(Path::parent)
        .ok_or_else(|| bad("Run in the game's project or give --project.".into()))
}

fn read(dir: &Path, name: &str) -> Result<Case, Failure> {
    if !gg_api::is_folder_name(name) || name.len() > 128 || name.contains("..") {
        return Err(bad(
            "Choose a scenario by name, without a path or extension.".into(),
        ));
    }
    let path = dir.join(format!("{name}.json"));
    let io = |err| {
        Failure::new(
            codes::GG_IO,
            format!("Can't read {}: {err}", path.display()),
        )
    };
    let mut bytes = Vec::new();
    if !fs::symlink_metadata(&path).map_err(io)?.is_file() {
        return Err(bad(format!("{} must be a regular file", path.display())));
    }
    fs::File::open(&path)
        .map_err(io)?
        .take(MOST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    let invalid = |why: &str| bad(format!("{}: {why}", path.display()));
    if bytes.len() as u64 > MOST_BYTES {
        return Err(invalid("a scenario takes at most 32 KiB"));
    }
    let case: Case = serde_json::from_slice(&bytes).map_err(|e| invalid(&e.to_string()))?;
    if case.goal.trim().is_empty()
        || case.goal.len() > 256
        || !(1..=MOST_STEPS).contains(&case.steps.len())
    {
        return Err(invalid("give a goal up to 256 bytes and 1 to 32 steps"));
    }
    for (index, step) in case.steps.iter().enumerate() {
        step.validate()
            .map_err(|e| invalid(&format!("step {}: {}", index + 1, e.message)))?;
    }
    if case.advances_play() && case.scene.as_deref().is_none_or(str::is_empty) {
        return Err(invalid("a case that drives play needs its starting scene"));
    }
    if case.scene.is_some() && case.steps.iter().all(|s| matches!(s, Step::Recipe { .. })) {
        return Err(invalid(
            "a recipe checks files independently of the open scene",
        ));
    }
    if case.needs_peers() && case.needs_local_play() {
        return Err(invalid(
            "peer checks need connected peers and UI checks need paused local play",
        ));
    }
    Ok(case)
}

fn list(dir: &Path) -> Result<Value, Failure> {
    let io = |err| Failure::new(codes::GG_IO, format!("Can't list {}: {err}", dir.display()));
    let mut names = Vec::new();
    match fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let path = entry.map_err(io)?.path();
                if path.extension().is_some_and(|ext| ext == "json")
                    && let Some(name) = path.file_stem().and_then(|s| s.to_str())
                {
                    names.push(name.to_owned());
                    if names.len() > MOST_CASES {
                        return Err(bad(format!("List at most {MOST_CASES} scenarios.")));
                    }
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(io(error)),
    }
    names.sort_unstable();
    let mut cases = Vec::new();
    for name in names {
        let case = read(dir, &name)?;
        let steps: Vec<_> = case.steps.iter().map(Step::kind).collect();
        cases.push(json!({
            "name":name,"goal":case.goal,"scene":case.scene,"steps":steps,
            "requires":case.requires(),"advances_play":case.advances_play()
        }));
    }
    Ok(json!({"state":"ready","scenarios":cases}))
}

enum Verdict {
    Ready(Value),
    Failed(Value),
    Incomplete(Value),
    Superseded(Value),
}

impl Verdict {
    fn parts(self) -> (&'static str, Value) {
        match self {
            Self::Ready(details) => ("ready", details),
            Self::Failed(details) => ("failed", details),
            Self::Incomplete(details) => ("incomplete", details),
            Self::Superseded(details) => ("superseded", details),
        }
    }
}

struct Live<'a> {
    pick: &'a Pick,
    deadline: Instant,
    client: Option<Client>,
    scene: Option<&'a str>,
    /// A paused case may advance the ticks itself. A change by another caller breaks the trial.
    cursor: Option<(String, u64)>,
}

impl Live<'_> {
    fn connection(&mut self) -> Result<&mut Client, Failure> {
        if self.client.is_none() {
            self.client = Some(game::connect(self.pick)?);
        }
        let client = self.client.as_mut().expect("connected");
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Failure::new(
                codes::GG_TIMEOUT,
                "The check reached its deadline.",
            ));
        }
        client.set_timeout(Some(left))?;
        Ok(client)
    }

    fn status(&mut self) -> Result<Status, Failure> {
        self.connection()?.call_as("status", Value::Null)
    }

    fn pause(&self) -> bool {
        self.pause_for(Duration::from_millis(50))
    }

    fn pause_for(&self, interval: Duration) -> bool {
        let left = self.deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(left.min(interval));
        Instant::now() < self.deadline
    }

    fn check(&mut self, step: &Step) -> Result<Verdict, Failure> {
        match step {
            Step::Recipe { name, loaded } => {
                let result = recipe::check(self.pick, name, self.deadline)?;
                match (loaded, result) {
                    (Some(path), Verdict::Ready(mut details)) => {
                        match loaded::check(self, name, path, details.clone()) {
                            Ok(result) => Ok(result),
                            Err(error) => {
                                details["stage"] = json!("loaded");
                                details["path"] = json!(path);
                                details["error"] = json!(error);
                                Ok(Verdict::Incomplete(details))
                            }
                        }
                    }
                    (_, other) => Ok(other),
                }
            }
            Step::Peers(ticks) => peers::check(self, *ticks),
            Step::Revision(revision) => self.frame(revision),
            Step::Advance(_) | Step::Ui { .. } | Step::Press { .. } => ui::check(self, step),
        }
    }

    fn frame(&mut self, revision: &str) -> Result<Verdict, Failure> {
        let mut viewport = None;
        loop {
            let Some(now) = self.status()?.observation else {
                return Ok(Verdict::Incomplete(json!({"reason":"no_observation"})));
            };
            let expected = *viewport.get_or_insert(now.viewport);
            if now.revision != revision || now.viewport != expected {
                return Ok(Verdict::Superseded(
                    json!({"revision":revision,"current":now.revision,"viewport":expected,"current_viewport":now.viewport}),
                ));
            }
            let matching = now.frame.filter(|frame| {
                frame.revision == revision
                    && frame.viewport == expected
                    && matches!(
                        frame.source,
                        gg_api::FrameCamera::Game | gg_api::FrameCamera::Viewport
                    )
            });
            if let Some(frame) = &matching {
                match frame.output {
                    gg_api::FrameOutput::Rendered => return Ok(Verdict::Ready(json!(frame))),
                    gg_api::FrameOutput::Failed => return Ok(Verdict::Failed(json!(frame))),
                    _ => {}
                }
            }
            if !self.pause() {
                return Ok(Verdict::Incomplete(
                    json!({"reason":"deadline","revision":revision,"viewport":expected,"frame":matching}),
                ));
            }
        }
    }
}

/// Runs a case or checks one condition. Conditions don't consume the caller's ordinary wait cursor.
pub(crate) fn run(pick: &Pick, request: Request) -> Result<Value, Failure> {
    let start = Instant::now();
    let deadline = start
        .checked_add(pick.timeout)
        .ok_or_else(|| bad("Timeout too large.".into()))?;
    game::granted(pick, "check", Some("read"))?;
    let (mut report, scene, steps) = match request {
        Request::Named(name) => {
            game::granted(pick, "scenario", Some("files"))?;
            let dir = project(pick)?.join("scenarios");
            let Some(name) = name else { return list(&dir) };
            let case = read(&dir, &name)?;
            (
                json!({"scenario":name,"goal":case.goal}),
                case.scene,
                case.steps,
            )
        }
        Request::Wait(step) => (json!({}), None, vec![step]),
    };
    for step in &steps {
        step.grant(pick)?;
    }
    let mut live = Live {
        pick,
        deadline,
        client: None,
        scene: scene.as_deref(),
        cursor: None,
    };
    let mut verified = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let verdict = match live.check(step) {
            Ok(answer) => answer,
            Err(error) if error.code == gg_api::codes::API_UNGRANTED.as_str() => return Err(error),
            Err(error) => Verdict::Incomplete(json!({"reason":"unverified","error":error})),
        };
        let (state, details) = verdict.parts();
        report["state"] = json!(state);
        let check = json!({"step":index+1, "kind":step.kind(),"evidence":details});
        if state != "ready" {
            report["first"] = check;
            break;
        }
        verified.push(check);
    }
    report["verified"] = Value::Array(verified);
    report["ms"] = json!(crate::run::millis(start.elapsed()));
    Ok(report)
}
