//! Reads a request into the main loop's call, checking its parameters.

use std::fmt::Display;
use std::num::NonZeroU32;
use std::path::PathBuf;

use gg_api::asset::AssetKind;
use gg_api::{
    Apply, Capture, Failure, Field, Input, InputEvent, Request, SavePrefab, Scene, SceneAction,
    Step, View,
};
use gg_core::math::Vec2;
use serde::de::DeserializeOwned;
use serde_json::Value;
use subsecond::JumpTable;

use super::view::{checked_view_mode, checked_viewpoint, checked_viewport, is_light};
use super::world::Subject;
use crate::Key;
use crate::codes;

/// Listed by `api.unknown_method`.
pub(super) use gg_api::METHODS;

/// The most ticks a `step` runs.
pub(super) const MOST_STEPS: u64 = 10_000;

/// The most items a page of `entities` or `assets` lists.
const MOST_LISTED: usize = 10_000;

/// Requests the main loop answers.
#[derive(Debug, PartialEq)]
pub(super) enum Call {
    Status,
    Pause,
    Resume,
    Play,
    Stop,
    Step(u64),
    /// A sampled `step`, or an `input` holding its presses for at most `ticks`.
    Observe {
        events: Option<Vec<InputEvent>>,
        ticks: u64,
        observe: gg_api::Observe,
    },
    /// An action on the open scene, its path (a checked `.ron`) and whether to discard unsaved
    /// edits.
    Scene(Scene),
    Capture {
        path: Option<PathBuf>,
        /// A view pixel to answer the bytes of. Finite, not negative.
        at: Option<[f64; 2]>,
        probe: Option<gg_api::pixel::Probe>,
        own: bool,
        view_mode: Option<gg_api::ViewMode>,
        /// The part kept (nonzero area), and the most pixels of the longer side (from 1).
        rect: Option<[u32; 4]>,
        most_side: Option<u32>,
        /// The paths a pixel to wait for, and the most each bounces, which only a `view_mode` of
        /// paths traced gives.
        paths: Option<u32>,
        bounces: Option<u32>,
    },
    /// Consecutive frames.
    ///
    /// It holds their PNGs' directory, count, viewpoints (checked, rotations normalized), the part
    /// kept (nonzero area) and what they show.
    Frames {
        dir: PathBuf,
        count: u32,
        viewpoints: Vec<gg_api::Viewpoint>,
        rect: Option<[u32; 4]>,
        view_mode: Option<gg_api::ViewMode>,
    },
    /// The shared memory to publish the view to. `None` stops.
    View(Option<String>),
    /// Events to hand the layers at once, and what to hand after waits or let go of after a hold.
    ///
    /// Each key event names a real key. The second part is there only if waits or a hold follow.
    Input(Vec<InputEvent>, Option<Hold>),
    /// The layers' actions to list.
    Actions,
    /// A UI's node to click, by name.
    ///
    /// It holds the node's name, the UI's name if given, and the ticks to run after, from 1 to
    /// [`MOST_STEPS`].
    Press {
        node: String,
        ui: Option<String>,
        ticks: Option<u64>,
    },
    /// The viewport's parts to set, checked, with the viewpoint's rotation normalized.
    Viewport(gg_api::ViewportSettings),
    /// The debug overlays to turn on and off, and the Render menu's choices, checked.
    Overlays(gg_api::Overlays),
    /// The view pixel to pick at, and optionally the entity whose model to pick within.
    Pick([f64; 2], Option<Subject>),
    /// What to cast along, and the entity whose colliders the cast skips.
    Cast(CastAlong, Option<Subject>),
    /// An entity, or a finite world point, to find in the view.
    WorldToScreen(WorldToScreenTarget),
    Images,
    /// A sound's file to draw the spectrogram of, and one to compare it with, as given; what of
    /// it to draw; and where its PNG goes, how large.
    Spectrogram {
        sound: PathBuf,
        against: Option<PathBuf>,
        seconds: Option<[f64; 2]>,
        hz: Option<[f32; 2]>,
        path: Option<PathBuf>,
        size: [u32; 2],
    },
    /// A recording to fit and the sound file to write, as given, and the most tones and bands of
    /// noise.
    FitSound {
        sound: PathBuf,
        path: PathBuf,
        tones: u32,
        bands: u32,
    },
    /// A sound file to refine toward a recording and where it goes, as given, and the most tries.
    RefineSound {
        sound: PathBuf,
        against: PathBuf,
        path: PathBuf,
        tries: u32,
    },
    Entities {
        with: Option<String>,
        skip: usize,
        take: usize,
        /// Each field's component type and path, split at the first `.`.
        fields: Vec<(String, String)>,
        /// Roots only, or the children of this entity only, never both.
        from: Among,
        /// Text the names hold, lowercase.
        name: Option<String>,
        /// An earlier list revision: short-circuits with `unchanged: true` when it matches.
        since: Option<u64>,
        /// At most this many child IDs per entity; `None` lists all children.
        children: Option<usize>,
    },
    Entity(Subject, Option<usize>),
    Get {
        context: bool,
        id: Subject,
        component: String,
        path: String,
    },
    Explain {
        id: Subject,
        component: String,
        path: String,
    },
    Types(gg_api::Describe),
    Hash,
    Cells,
    Assets {
        kind: Option<AssetKind>,
        skip: usize,
        take: usize,
    },
    Ui,
    /// A snapshot at the optional path, and whether the run ends once it's written.
    Snapshot {
        path: Option<PathBuf>,
        quit: bool,
        prepare: bool,
    },
    /// A patch, and where to snapshot the world to restart in place with it, if the patch
    /// restarts.
    Patch(JumpTable, Option<PathBuf>),
    /// An edit with its field paths split and any guard checked to cover one set.
    Apply(Apply),
    /// The entity to save as a prefab and link, and the prefab's path (a checked `.prefab`).
    SavePrefab {
        id: Subject,
        path: Option<PathBuf>,
    },
    /// Undoes or redoes the named author's edits, else the client's. If `force`d, it does so over
    /// other authors' later sets.
    Undo {
        author: Option<String>,
        redo: bool,
        force: bool,
    },
    /// Whose edits, or every author's, and how many of each list's last.
    Edits(Option<String>, Option<usize>),
    Quit,
}

/// Which entities `entities` lists, before its other filters.
#[derive(Debug, PartialEq)]
pub(super) enum Among {
    All,
    Roots,
    Children(Subject),
}

/// What `world_to_screen` finds in the view.
#[derive(Debug, PartialEq)]
pub(super) enum WorldToScreenTarget {
    Entity(Subject),
    Point([f64; 3]),
}

/// What a `cast` goes along.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CastAlong {
    /// The camera's ray through a pixel of the view, else through its middle.
    View(Option<[f64; 2]>),
    /// A line of the XY plane, between two finite points apart.
    Line([f64; 2], [f64; 2]),
}

/// What an `input` hands after its first events, and when, as the ticks run.
#[derive(Debug, PartialEq)]
pub(super) struct Hold {
    /// Each wait's ticks with the events after it, in order. Then a `hold`'s ticks, with no
    /// events. The ticks together are from 1 to [`MOST_STEPS`].
    pub(super) runs: Vec<(u64, Vec<InputEvent>)>,
    /// Whether to let go of what the events leave down once the runs are done. A `hold` lets go.
    pub(super) lets_go: bool,
}

/// A release of each key and button `events` press and leave down, and a return to rest of each
/// stick and trigger they leave away from rest.
///
/// They come in the order pressed. A click's events give none.
pub(super) fn releases(events: &[InputEvent]) -> Vec<InputEvent> {
    let mut down = Vec::new();
    hold(&mut down, events);
    down
}

/// Notes in `down` what `events` press or move and leave so, and takes out what they let go of.
///
/// `down` holds releases, in the form [`releases`] gives them. Returns the presses of a key or
/// button that `down` held already. Such presses change nothing: a second press of an action, say,
/// with no release between.
pub(super) fn hold(down: &mut Vec<InputEvent>, events: &[InputEvent]) -> Vec<InputEvent> {
    let mut already = Vec::new();
    for given in events {
        let (release, pressed) = match *given {
            // A repeat is a held key's own.
            InputEvent::Key { repeat: true, .. } => continue,
            InputEvent::Key {
                ref key, pressed, ..
            } => {
                let key = key.clone();
                let release = InputEvent::Key {
                    key,
                    pressed: false,
                    repeat: false,
                };
                (release, pressed)
            }
            InputEvent::Button { button, pressed } => {
                let release = InputEvent::Button {
                    button,
                    pressed: false,
                };
                (release, pressed)
            }
            InputEvent::PadButton {
                pad,
                button,
                pressed,
            } => {
                let release = InputEvent::PadButton {
                    pad,
                    button,
                    pressed: false,
                };
                (release, pressed)
            }
            InputEvent::PadStick { pad, stick, value } => {
                let rest = InputEvent::PadStick {
                    pad,
                    stick,
                    value: [0.0; 2],
                };
                (rest, value != [0.0; 2])
            }
            InputEvent::PadTrigger {
                pad,
                trigger,
                value,
            } => {
                let rest = InputEvent::PadTrigger {
                    pad,
                    trigger,
                    value: 0.0,
                };
                (rest, value != 0.0)
            }
            _ => continue,
        };
        let moved = matches!(
            given,
            InputEvent::PadStick { .. } | InputEvent::PadTrigger { .. }
        );
        if pressed && down.contains(&release) {
            if !moved {
                already.push(release);
            }
            continue;
        }
        down.retain(|held| *held != release);
        if pressed {
            down.push(release);
        }
    }
    already
}

/// The name of what `release` lets go of, as `held` and `already_down` name it.
///
/// `release` is one that [`releases`] gives. Names are: a key by its code, as `KeyR`;
/// `mouse left`; `pad 0 south`; `pad 0 left stick`; `pad 0 right trigger`.
pub(super) fn held_name(release: &InputEvent) -> String {
    // `value` as the API spells it: `south`, or `{"other":9}` for a button known only by its
    // number.
    fn named(value: &impl serde::Serialize) -> String {
        let value = serde_json::to_value(value).unwrap_or_default();
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned)
    }
    match release {
        InputEvent::Key { key, .. } => key.clone(),
        InputEvent::Button { button, .. } => format!("mouse {}", named(button)),
        InputEvent::PadButton { pad, button, .. } => format!("pad {pad} {}", named(button)),
        InputEvent::PadStick { pad, stick, .. } => format!("pad {pad} {} stick", named(stick)),
        InputEvent::PadTrigger { pad, trigger, .. } => {
            format!("pad {pad} {} trigger", named(trigger))
        }
        other => format!("{other:?}"),
    }
}

/// The main loop's call for `request`.
///
/// Fails with:
///
/// - `api.unknown_method`.
/// - `api.bad_params`: parameters the method doesn't take.
/// - `api.bad_params`: an invalid `viewport` ([`checked_viewport`]).
/// - `api.bad_params`: an `input` with an unknown key, a stick past 1 or a trigger outside 0 to 1,
///   a `hold` or wait of 0, or the two past [`MOST_STEPS`] ticks together.
/// - `api.bad_params`: a `step` or `press` of 0 or past [`MOST_STEPS`] ticks.
/// - `api.bad_params`: a `world_to_screen` of neither or both of an entity and a finite point.
/// - `api.bad_params`: an `entities` field without a type, both `roots` and a `parent`, or a
///   `take` past [`MOST_LISTED`].
/// - `api.bad_params`: an `assets` `take` past [`MOST_LISTED`].
/// - `api.bad_params`: a `snapshot` path that isn't absolute.
/// - `api.bad_params`: a `patch` `table` that isn't a jump table, or whose `lib`, or a `restart`
///   path, isn't absolute.
/// - `api.bad_params`: an `apply` with a `gesture` and `play`, or with a `gesture` whose
///   operations aren't sets of one component's one field with no two on one entity.
/// - `api.bad_params`: an `apply` with `expect` outside a single set or `expect.authored` with `play`.
/// - `api.bad_params`: an `overlays` request [`crate::debug_overlays::state::check`] refuses.
/// - `api.bad_params`: a `capture` path that isn't absolute, an `at` not finite or negative, a
///   `view_mode` [`checked_view_mode`] refuses, a `rect` of no area, or a `most_side` of 0.
/// - `api.bad_params`: a `spectrogram` `seconds` or `hz` that isn't two finite numbers in
///   increasing order (`hz` above 0), a path that isn't absolute, or a width or height outside
///   [`gg_api::MOST_SPECTROGRAM`].
/// - `api.bad_params`: a `fit_sound` `path` not `.sound`, or `tones` and `bands` past
///   [`gg_api::MOST_FIT_LAYERS`] together.
/// - `api.bad_params`: a `refine_sound` `sound` or `path` not `.sound`, or `tries` outside 1 to
///   [`gg_api::MOST_REFINE_TRIES`].
/// - `api.bad_params`: a `scene` path missing, unwanted or not `.ron`, or `discard` given to
///   `save`.
/// - `api.bad_params`: a `save_prefab` path not `.prefab`.
/// - `api.bad_params`: a `frames` `dir` not an absolute directory path, a `count` of 0 or past
///   [`gg_api::MOST_FRAMES`], invalid viewpoints, a `rect` of no area, or a `view_mode`
///   [`checked_view_mode`] refuses.
/// - `api.bad_request`: a `hello` or `prove` after a connection's first two requests.
pub(super) fn parse(request: &Request) -> Result<Call, Failure> {
    let method = request.method.as_str();
    let params = &request.params;
    let call = match method {
        "status" => none(method, params).map(|()| Call::Status)?,
        "pause" => none(method, params).map(|()| Call::Pause)?,
        "resume" => none(method, params).map(|()| Call::Resume)?,
        "play" => none(method, params).map(|()| Call::Play)?,
        "stop" => none(method, params).map(|()| Call::Stop)?,
        "types" => Call::Types(take(method, params)?),
        "hash" => none(method, params).map(|()| Call::Hash)?,
        "cells" => none(method, params).map(|()| Call::Cells)?,
        "ui" => none(method, params).map(|()| Call::Ui)?,
        "actions" => none(method, params).map(|()| Call::Actions)?,
        "snapshot" => {
            let gg_api::Snapshot {
                path,
                quit,
                prepare,
            } = take(method, params)?;
            if prepare && (path.is_none() || request.key.is_some() || quit) {
                return Err(bad_params(
                    method,
                    "`prepare` needs a path, no key and no `quit`",
                ));
            }
            if path.as_deref().is_some_and(|path| !path.is_absolute()) {
                let what = "takes an absolute path, since the game's working directory may not be \
                            the tool's";
                return Err(bad_params(method, what));
            }
            Call::Snapshot {
                path,
                quit,
                prepare,
            }
        }
        "patch" => {
            let gg_api::Patch { table, restart } = take(method, params)?;
            let table: JumpTable = serde_json::from_value(table).map_err(|error| {
                let what = "takes as its `table` the jump table that `dx tools hotpatch` printed";
                bad_params(method, format!("{what}: {error}"))
            })?;
            if !table.lib.is_absolute() {
                let what = "takes a table whose `lib` is an absolute path, since the OS would look \
                            for a library named so where it finds any";
                return Err(bad_params(method, what));
            }
            if restart.as_deref().is_some_and(|path| !path.is_absolute()) {
                let what = "takes an absolute `restart` path, since the game's working directory \
                            may not be the tool's";
                return Err(bad_params(method, what));
            }
            Call::Patch(table, restart)
        }
        "apply" => {
            let mut apply: Apply = take(method, params)?;
            let operations = &mut apply.operations;
            if apply.preview && apply.gesture.is_some() {
                return Err(bad_params(method, "takes no gesture with a preview"));
            }
            if apply
                .if_revision
                .as_ref()
                .is_some_and(|r| r.is_empty() || r.len() > 80)
            {
                return Err(bad_params(method, "takes a revision of 1 to 80 bytes"));
            }
            if (apply.preview || apply.if_revision.is_some()) && operations.is_empty() {
                return Err(bad_params(method, "needs operations to preview or guard"));
            }
            if let Some(expected) = &apply.expect {
                if !matches!(&operations[..], [gg_api::Operation::Set { .. }]) {
                    return Err(bad_params(method, "takes exactly one `set` with `expect`"));
                }
                if apply.play && expected.authored.is_some() {
                    return Err(bad_params(method, "takes no `expect.authored` with `play`"));
                }
            }
            if apply.play && apply.gesture.is_some() {
                let what = "takes no gesture with `play`: a gesture's sets join the client's \
                            last edit, which may be one of the world as edited";
                return Err(bad_params(method, what));
            }
            for operation in operations.iter_mut() {
                if let gg_api::Operation::Set {
                    component, path, ..
                }
                | gg_api::Operation::Revert {
                    component, path, ..
                } = operation
                {
                    split_field(component, path);
                }
            }
            let mut seen = Vec::new();
            let mut field = None;
            let one_field = operations.iter().all(|operation| match operation {
                gg_api::Operation::Set {
                    id,
                    component,
                    path,
                    ..
                } => {
                    let of = *field.get_or_insert((component, path));
                    let new = !seen.contains(&id);
                    seen.push(id);
                    of == (component, path) && new
                }
                _ => false,
            });
            if apply.gesture.is_some() && !(one_field && !operations.is_empty()) {
                let what = "takes sets of one component's one field, no two of one entity, as a \
                            gesture's";
                return Err(bad_params(method, what));
            }
            Call::Apply(apply)
        }
        "save_prefab" => {
            let SavePrefab { id, path } = take(method, params)?;
            let prefab = |ext: &std::ffi::OsStr| ext.eq_ignore_ascii_case("prefab");
            if path
                .as_deref()
                .is_some_and(|path| !path.extension().is_some_and(prefab))
            {
                let what = "takes the path of a prefab's `.prefab` file";
                return Err(bad_params(method, what));
            }
            Call::SavePrefab {
                id: Subject::of(&id),
                path,
            }
        }
        "undo" | "redo" => {
            let undo: gg_api::Undo = take(method, params)?;
            Call::Undo {
                author: undo.author,
                redo: method == "redo",
                force: undo.force,
            }
        }
        "edits" => {
            let gg_api::Edits { author, last } = take(method, params)?;
            Call::Edits(author, last)
        }
        "scene" => {
            let scene: Scene = take(method, params)?;
            let what = match (scene.action, &scene.path) {
                (SceneAction::Open, None) => Some("takes a `path` to open"),
                (SceneAction::New, Some(_)) => Some("takes no `path` to empty the open scene"),
                (SceneAction::Save, _) if scene.discard => {
                    Some("takes `discard` to open a file or empty the open scene alone")
                }
                (SceneAction::Open | SceneAction::New, _) | (_, None) if scene.replace => {
                    Some("takes `replace` to save to a `path` alone")
                }
                _ => None,
            };
            if let Some(what) = what {
                return Err(bad_params(method, what));
            }
            let ron = |ext: &std::ffi::OsStr| ext.eq_ignore_ascii_case("ron");
            if scene
                .path
                .as_deref()
                .is_some_and(|path| !path.extension().is_some_and(ron))
            {
                let what = "takes the path of a scene's `.ron` file";
                return Err(bad_params(method, what));
            }
            Call::Scene(scene)
        }
        "quit" => none(method, params).map(|()| Call::Quit)?,
        "step" => {
            let Step { ticks, observe } = take(method, params)?;
            if !(1..=MOST_STEPS).contains(&ticks) {
                let what = format!("runs from 1 to {MOST_STEPS} ticks, not {ticks}");
                return Err(bad_params(method, what));
            }
            match observe {
                Some(observe) => {
                    observe
                        .validate()
                        .map_err(|what| bad_params(method, what))?;
                    Call::Observe {
                        events: None,
                        ticks,
                        observe,
                    }
                }
                None => Call::Step(ticks),
            }
        }
        "capture" => {
            let Capture {
                path,
                at,
                probe,
                own,
                view_mode,
                rect,
                most_side,
                paths,
                bounces,
            } = take(method, params)?;
            if path.as_deref().is_some_and(|path| !path.is_absolute()) {
                let what = "takes an absolute path, since the game's working directory may not be \
                            the tool's";
                return Err(bad_params(method, what));
            }
            if at.is_some_and(|at| at.iter().any(|axis| !axis.is_finite() || *axis < 0.0)) {
                let what = "takes an `at` of finite numbers that aren't negative";
                return Err(bad_params(method, what));
            }
            if probe.is_some()
                && (at.is_none() || path.is_some() || rect.is_some() || most_side.is_some())
            {
                return Err(bad_params(
                    method,
                    "takes a `probe` only with `at` and without `path`, `rect` or `most_side`",
                ));
            }
            if let Some(view_mode) = &view_mode {
                checked_view_mode(method, view_mode)?;
            }
            if let Some([.., width, height]) = rect
                && (width == 0 || height == 0)
            {
                return Err(bad_params(method, "takes a `rect` with an area"));
            }
            if most_side == Some(0) {
                return Err(bad_params(method, "takes a `most_side` of 1 pixel or more"));
            }
            if path.as_deref().is_some_and(is_light) {
                if at.is_some() || rect.is_some() || most_side.is_some() {
                    let what = "takes a `.pfm` path without `at`, `rect` or `most_side`";
                    return Err(bad_params(method, what));
                }
                if matches!(view_mode, Some(gg_api::ViewMode::Image(_))) {
                    let what = "takes a `.pfm` path with any `view_mode` but an image";
                    return Err(bad_params(method, what));
                }
            }
            if let Some(bounces) = bounces {
                if view_mode != Some(gg_api::ViewMode::PathTraced) {
                    let what = "takes `bounces` only with a `view_mode` of `path_traced`";
                    return Err(bad_params(method, what));
                }
                if bounces > gg_api::MOST_BOUNCES {
                    let what = format!("takes `bounces` of at most {}", gg_api::MOST_BOUNCES);
                    return Err(bad_params(method, what));
                }
            }
            Call::Capture {
                path,
                at,
                probe,
                own,
                view_mode,
                rect,
                most_side,
                paths: paths.map(NonZeroU32::get),
                bounces,
            }
        }
        "spectrogram" => {
            let gg_api::Spectrogram {
                sound,
                against,
                seconds,
                hz,
                path,
                width,
                height,
            } = take(method, params)?;
            if seconds.is_some_and(|[from, to]| !(from.is_finite() && to.is_finite() && from < to))
            {
                let what = "takes `seconds` as two finite numbers, the first the smaller";
                return Err(bad_params(method, what));
            }
            if hz.is_some_and(|[low, high]| !(low > 0.0 && high.is_finite() && low < high)) {
                let what = "takes `hz` as two finite numbers above 0, the first the smaller";
                return Err(bad_params(method, what));
            }
            if path.as_deref().is_some_and(|path| !path.is_absolute()) {
                let what = "takes an absolute path, since the game's working directory may not be \
                            the tool's";
                return Err(bad_params(method, what));
            }
            let size = [width.unwrap_or(512), height.unwrap_or(256)];
            let most = gg_api::MOST_SPECTROGRAM;
            if (size.iter().zip(most)).any(|(&side, most)| !(1..=most).contains(&side)) {
                let what = format!(
                    "takes a width from 1 to {} and a height from 1 to {}, not {}x{}",
                    most[0], most[1], size[0], size[1]
                );
                return Err(bad_params(method, what));
            }
            Call::Spectrogram {
                sound,
                against,
                seconds,
                hz,
                path,
                size,
            }
        }
        "fit_sound" => {
            let gg_api::FitSound {
                sound,
                path,
                tones,
                bands,
            } = take(method, params)?;
            let named = path.extension();
            if !named.is_some_and(|named| named.eq_ignore_ascii_case("sound")) {
                return Err(bad_params(method, "takes a `path` ending `.sound`"));
            }
            let [tones, bands] = [tones.unwrap_or(16), bands.unwrap_or(6)];
            let most = gg_api::MOST_FIT_LAYERS;
            if tones.saturating_add(bands) > most {
                let what = format!(
                    "takes `tones` and `bands` of at most {most} together, a sound file's layers, \
                     not {tones} and {bands}"
                );
                return Err(bad_params(method, what));
            }
            Call::FitSound {
                sound,
                path,
                tones,
                bands,
            }
        }
        "refine_sound" => {
            let gg_api::RefineSound {
                sound,
                against,
                path,
                tries,
            } = take(method, params)?;
            let path = path.unwrap_or_else(|| sound.clone());
            let sound_file = |path: &PathBuf| {
                (path.extension()).is_some_and(|named| named.eq_ignore_ascii_case("sound"))
            };
            if !sound_file(&sound) || !sound_file(&path) {
                return Err(bad_params(
                    method,
                    "takes a `sound` and `path` ending `.sound`",
                ));
            }
            let tries = tries.unwrap_or(1_000);
            let most = gg_api::MOST_REFINE_TRIES;
            if !(1..=most).contains(&tries) {
                let what = format!("takes `tries` from 1 to {most}, not {tries}");
                return Err(bad_params(method, what));
            }
            Call::RefineSound {
                sound,
                against,
                path,
                tries,
            }
        }
        "frames" => {
            let gg_api::Frames {
                dir,
                count,
                mut viewpoints,
                rect,
                view_mode,
            } = take(method, params)?;
            if !dir.is_absolute() {
                let what = "takes an absolute `dir`, since the game's working directory may not be \
                            the tool's";
                return Err(bad_params(method, what));
            }
            // Checked before capture, not when the PNGs fail to write.
            if !dir.is_dir() {
                let what = format!(
                    "takes a `dir` that's a directory, as {} isn't",
                    dir.display()
                );
                return Err(bad_params(method, what));
            }
            if !(1..=gg_api::MOST_FRAMES).contains(&count) {
                let what = format!(
                    "captures from 1 to {} frames, not {count}",
                    gg_api::MOST_FRAMES
                );
                return Err(bad_params(method, what));
            }
            for viewpoint in &mut viewpoints {
                checked_viewpoint(method, viewpoint)?;
            }
            if let Some([.., width, height]) = rect
                && (width == 0 || height == 0)
            {
                return Err(bad_params(method, "takes a `rect` with an area"));
            }
            if let Some(view_mode) = &view_mode {
                checked_view_mode(method, view_mode)?;
            }
            Call::Frames {
                dir,
                count,
                viewpoints,
                rect,
                view_mode,
            }
        }
        "viewport" => Call::Viewport(checked_viewport(method, take(method, params)?)?),
        "overlays" => {
            let asked: gg_api::Overlays = take(method, params)?;
            if let Some(problem) = crate::debug_overlays::state::check(&asked) {
                return Err(bad_params(method, problem));
            }
            Call::Overlays(asked)
        }
        "pick" => {
            let gg_api::Pick { at, within } = take(method, params)?;
            Call::Pick(at, within.as_deref().map(Subject::of))
        }
        "cast" => {
            let along = match take(method, params)? {
                gg_api::Cast {
                    at,
                    from: None,
                    to: None,
                    exclude,
                } => (CastAlong::View(at), exclude),
                gg_api::Cast {
                    at: None,
                    from: Some(from),
                    to: Some(to),
                    exclude,
                } if from != to && from.iter().chain(&to).all(|x| x.is_finite()) => {
                    (CastAlong::Line(from, to), exclude)
                }
                _ => {
                    let what = "takes a pixel `at`, or a line `from` one `[x, y]` `to` another";
                    return Err(bad_params(method, what));
                }
            };
            Call::Cast(along.0, along.1.as_deref().map(Subject::of))
        }
        "world_to_screen" => match take(method, params)? {
            gg_api::WorldToScreen {
                entity: Some(entity),
                point: None,
            } => Call::WorldToScreen(WorldToScreenTarget::Entity(Subject::of(&entity))),
            gg_api::WorldToScreen {
                entity: None,
                point: Some(point),
            } if point.iter().all(|x| x.is_finite()) => {
                Call::WorldToScreen(WorldToScreenTarget::Point(point))
            }
            _ => {
                let what = "takes an `entity`, or a finite `point`, `[x, y, z]`, one of them";
                return Err(bad_params(method, what));
            }
        },
        "images" => none(method, params).map(|()| Call::Images)?,
        "view" => {
            let View { memory } = take(method, params)?;
            Call::View(memory)
        }
        "input" => {
            let Input {
                events,
                hold,
                observe,
            } = take(method, params)?;
            let refused = events.iter().find_map(|given| match *given {
                InputEvent::Key { ref key, .. } if Key::from_name(key).is_none() => Some(format!(
                    "names keys by their W3C `code`, as `KeyW`, and `{key}` is none"
                )),
                // A length past 1 by a rounding's width, as [0.70711, 0.70711], is treated as 1.
                InputEvent::PadStick { value, .. }
                    if Vec2::from(value).is_nan() || Vec2::from(value).length() > 1.001 =>
                {
                    let [x, y] = value;
                    Some(format!(
                        "moves a stick to `[x, y]` of length at most 1, not [{x}, {y}]"
                    ))
                }
                InputEvent::PadTrigger { value, .. } if !(0.0..=1.0).contains(&value) => {
                    Some(format!("moves a trigger from 0 to 1, not {value}"))
                }
                _ => None,
            });
            if let Some(what) = refused {
                return Err(bad_params(method, what));
            }
            if hold == Some(0) {
                return Err(bad_params(method, "holds at least 1 tick, not 0"));
            }
            // The events up to the first wait go at once. Each wait's events go after its ticks.
            let mut first = Vec::new();
            let mut runs: Vec<(u64, Vec<InputEvent>)> = Vec::new();
            for given in events {
                match (given, runs.last_mut()) {
                    // A computed wait may come to 0, which waits for nothing.
                    (InputEvent::Wait(0), _) => {}
                    (InputEvent::Wait(ticks), _) => runs.push((ticks, Vec::new())),
                    (given, Some((_, run))) => run.push(given),
                    (given, None) => first.push(given),
                }
            }
            runs.extend(hold.map(|ticks| (ticks, Vec::new())));
            let ticks = (runs.iter()).try_fold(0, |sum: u64, &(ticks, _)| sum.checked_add(ticks));
            if ticks.is_none_or(|ticks| ticks > MOST_STEPS) {
                let what = format!("waits and holds {MOST_STEPS} ticks at most together");
                return Err(bad_params(method, what));
            }
            if let Some(observe) = observe {
                observe
                    .validate()
                    .map_err(|what| bad_params(method, what))?;
                let Some(ticks) = hold.filter(|_| runs.len() == 1 && !first.is_empty()) else {
                    return Err(bad_params(
                        method,
                        "needs presses, a hold and no waits with `observe`",
                    ));
                };
                return Ok(Call::Observe {
                    events: Some(first),
                    ticks,
                    observe,
                });
            }
            let hold = (!runs.is_empty()).then_some(Hold {
                runs,
                lets_go: hold.is_some(),
            });
            Call::Input(first, hold)
        }
        "press" => {
            let gg_api::Press { node, ui, ticks } = take(method, params)?;
            if let Some(ticks) = ticks.filter(|ticks| !(1..=MOST_STEPS).contains(ticks)) {
                let what = format!("runs from 1 to {MOST_STEPS} ticks, not {ticks}");
                return Err(bad_params(method, what));
            }
            Call::Press { node, ui, ticks }
        }
        "entities" => {
            let gg_api::Entities {
                with,
                skip,
                take,
                fields,
                roots,
                parent,
                name,
                since,
                children,
            } = self::take(method, params)?;
            let from = match (roots, parent) {
                (false, None) => Among::All,
                (true, None) => Among::Roots,
                (false, Some(parent)) => Among::Children(Subject::of(&parent)),
                (true, Some(_)) => {
                    return Err(bad_params(method, "takes `roots` or a `parent`, not both"));
                }
            };
            if since.is_some()
                && (with.is_some()
                    || !matches!(from, Among::All)
                    || name.is_some()
                    || !fields.is_empty())
            {
                return Err(bad_params(
                    method,
                    "takes `since` without filters or `fields`",
                ));
            }
            if take > MOST_LISTED {
                let what = format!("lists at most {MOST_LISTED} entities a page, not {take}");
                return Err(bad_params(method, what));
            }
            let fields = fields.iter().map(|field| {
                let (component, path) = field.split_once('.').unwrap_or((field, ""));
                if component.is_empty() || (path.is_empty() && field.ends_with('.')) {
                    let what = format!(
                        "takes fields of a component's type, then `.` and a path if any, as \
                         `Transform.translation`, not `{field}`"
                    );
                    return Err(bad_params(method, what));
                }
                Ok((component.to_owned(), path.to_owned()))
            });
            let fields = fields.collect::<Result<_, _>>()?;
            Call::Entities {
                with,
                skip,
                take,
                fields,
                from,
                name: name.map(|name| name.to_lowercase()),
                since,
                children,
            }
        }
        "entity" => {
            let gg_api::Entity { id, children } = take(method, params)?;
            Call::Entity(Subject::of(&id), children)
        }
        "assets" => {
            let gg_api::Assets { kind, skip, take } = self::take(method, params)?;
            if take > MOST_LISTED {
                let what = format!("lists at most {MOST_LISTED} assets a page, not {take}");
                return Err(bad_params(method, what));
            }
            Call::Assets { kind, skip, take }
        }
        "get" | "explain" => {
            let Field {
                context,
                id,
                mut component,
                mut path,
            } = take(method, params)?;
            split_field(&mut component, &mut path);
            let id = Subject::of(&id);
            if method == "explain" {
                if context {
                    return Err(bad_params(method, "always includes context"));
                }
                Call::Explain {
                    id,
                    component,
                    path,
                }
            } else {
                Call::Get {
                    context,
                    id,
                    component,
                    path,
                }
            }
        }
        "hello" | "prove" => {
            let message = "`hello` and `prove` come once, as a connection's first two requests";
            return Err(Failure::new(codes::API_BAD_REQUEST, message));
        }
        _ => {
            let message = format!(
                "there's no method `{method}`; the methods are {}",
                METHODS.join(", ")
            );
            return Err(Failure::new(gg_api::codes::API_UNKNOWN_METHOD, message));
        }
    };
    Ok(call)
}

/// Moves a path given in `component`, as `Transform.translation`, to the front of `path`.
///
/// `entities` takes its fields this way, because a type's name has no `.`.
fn split_field(component: &mut String, path: &mut String) {
    if let Some((of, rest)) = component.split_once('.') {
        *path = if path.is_empty() {
            rest.to_owned()
        } else {
            format!("{rest}.{path}")
        };
        component.truncate(of.len());
    }
}

/// `params` as a `T`. Defaults fill what isn't given.
pub(super) fn take<T: DeserializeOwned>(method: &str, params: &Value) -> Result<T, Failure> {
    let params = match params {
        Value::Null => Value::Object(serde_json::Map::new()),
        given => given.clone(),
    };
    serde_json::from_value(params).map_err(|error| bad_params(method, format!("takes {error}")))
}

/// Checks a method that takes nothing got no parameters, `null` or `{}`.
fn none(method: &str, params: &Value) -> Result<(), Failure> {
    match params {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        _ => Err(bad_params(method, "takes nothing")),
    }
}

pub(super) fn bad_params(method: &str, what: impl Display) -> Failure {
    Failure::new(gg_api::codes::API_BAD_PARAMS, format!("`{method}` {what}"))
}
