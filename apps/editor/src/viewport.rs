//! The editor's side of a game's viewport: the view settings the game keeps.
//!
//! The viewport's parts are the viewpoint, an outline, a grid, colliders' outlines, what the view
//! shows in place of its light, the passes it leaves out, the cap on its frame rate and its render
//! scale. Any client sets them part by part, and the last client to set a part wins. See the tool
//! API's `viewport`.
//!
//! A part goes to the game only when the user changes it, or when it follows a part the editor
//! took. For example, the grid follows the camera driving the view. Every answer is a read of the
//! viewport. The editor takes the parts another client set since, except those changed since it
//! asked. It sends those next. The editor talks to no game itself: the layer sends its asks and
//! hands it the answers.

use std::mem;
use std::num::NonZeroU32;

use gg_api::{By, Outline, Pass, Plane, ViewMode, Viewpoint, ViewportSettings, ViewportState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Viewpoint,
    Outline,
    Grid,
    Colliders,
    ViewMode,
    Skip,
    MaxFps,
    RenderScale,
}

/// The viewport's parts: what the editor wants, or what it knows the game holds.
/// Each part is `None` where it's the game's own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parts {
    pub viewpoint: Option<Viewpoint>,
    pub outline: Option<Outline>,
    pub grid: Option<Plane>,
    pub colliders: Option<bool>,
    pub view_mode: Option<ViewMode>,
    /// In [`Pass::ALL`]'s order, each pass once, never empty, like the game answers it.
    pub skip: Option<Vec<Pass>>,
    pub max_fps: Option<NonZeroU32>,
    pub render_scale: Option<f32>,
}

/// What the editor knows of a game's viewport, and asks of it.
pub struct ViewportSync {
    /// The editor's client name, which the game gives as a part's setter.
    client: &'static str,
    known: Parts,
    by: By,
    revision: u64,
    latest: u64,
    /// Per [`Part`], whether the part changed since the last ask, by the user or by following a
    /// part taken.
    changed: [bool; 8],
    /// The request asked for, until answered. A read sets no part.
    asked: Option<ViewportSettings>,
}

impl ViewportSync {
    /// Starts for a game the editor is `client` to, in the state [`reset`](Self::reset) leaves.
    pub fn new(client: &'static str) -> Self {
        Self {
            client,
            known: Parts::default(),
            by: By::default(),
            revision: 0,
            latest: 0,
            changed: [true; 8],
            asked: None,
        }
    }

    /// Forgets the viewport and what was asked.
    ///
    /// It's for a game that serves anew, whose run starts with no viewport, or for a game that
    /// goes. The parts the editor wants that aren't the game's own then go to the next game to
    /// serve.
    pub fn reset(&mut self) {
        *self = Self::new(self.client);
    }

    /// Sends the user's change of `part` to the game, unless the viewport holds it by the next
    /// [`ask`](Self::ask).
    pub fn change(&mut self, part: Part) {
        self.changed[part as usize] = true;
    }

    /// Sends `part` like [`change`](Self::change), because it follows another part the editor took.
    ///
    /// For example, the grid follows the camera driving the view. `part` isn't sent if another
    /// client set it last: the part stays theirs.
    pub fn follow(&mut self, part: Part) {
        let by = match part {
            Part::Viewpoint => &self.by.viewpoint,
            Part::Outline => &self.by.outline,
            Part::Grid => &self.by.grid,
            Part::Colliders => &self.by.colliders,
            Part::ViewMode => &self.by.view_mode,
            Part::Skip => &self.by.skip,
            Part::MaxFps => &self.by.max_fps,
            Part::RenderScale => &self.by.render_scale,
        };
        if by.as_deref().is_none_or(|by| by == self.client) {
            self.change(part);
        }
    }

    /// A newer viewport in a frame or status makes the editor read it.
    ///
    /// A late frame mustn't hide a change the status already saw.
    pub fn observed(&mut self, revision: u64) {
        self.latest = self.latest.max(revision);
    }

    /// Whether a frame drawn with viewport revision `drawn` drew through the game's own camera, as
    /// far as the editor knows.
    ///
    /// It did if all of these hold:
    ///
    /// - The viewport last read is the latest observed and the frame's, and it has no viewpoint.
    /// - The editor hasn't changed the viewpoint since.
    /// - The editor hasn't asked to set the viewpoint in a `viewport` request that awaits its
    ///   answer.
    ///
    /// A frame of a later viewport revision waits for the editor to read that revision.
    pub fn through_games_camera(&self, drawn: u64) -> bool {
        let asked = (self.asked.as_ref()).is_some_and(|viewport| viewport.viewpoint.is_some());
        drawn == self.revision
            && drawn >= self.latest
            && self.known.viewpoint.is_none()
            && !self.changed[Part::Viewpoint as usize]
            && !asked
    }

    /// The `viewport` request to send, while none awaits its answer.
    ///
    /// The request holds the parts changed since the last ask that the game's viewport doesn't hold
    /// as `wanted`, with their values as wanted now. If no part goes, a newer revision in a
    /// frame or status triggers a read, setting nothing.
    pub fn ask(&mut self, wanted: &Parts) -> Option<ViewportSettings> {
        if self.asked.is_some() {
            return None;
        }
        let [
            viewpoint,
            outline,
            grid,
            colliders,
            view_mode,
            skip,
            max_fps,
            render_scale,
        ] = mem::take(&mut self.changed);
        let known = &self.known;
        let viewport = ViewportSettings {
            viewpoint: sent(viewpoint, &wanted.viewpoint, &known.viewpoint),
            outline: sent(outline, &wanted.outline, &known.outline),
            grid: sent(grid, &wanted.grid, &known.grid),
            colliders: sent(colliders, &wanted.colliders, &known.colliders),
            view_mode: sent(view_mode, &wanted.view_mode, &known.view_mode),
            skip: sent(skip, &wanted.skip, &known.skip),
            max_fps: sent(max_fps, &wanted.max_fps, &known.max_fps),
            render_scale: sent(render_scale, &wanted.render_scale, &known.render_scale),
        };
        if viewport == ViewportSettings::default() && self.latest <= self.revision {
            return None;
        }
        self.asked = Some(viewport.clone());
        Some(viewport)
    }

    /// Reads `state`, the game's answer, and returns what the editor takes of it, as a
    /// [`ViewportSettings`] that sets parts.
    ///
    /// The editor takes each part another client set or gave back since the editor knew it. It
    /// doesn't take the parts the user changed since the request went out: those go next instead.
    /// The parts the editor set, in that request or before, are its own.
    pub fn read(&mut self, state: ViewportState) -> ViewportSettings {
        let asked = self.asked.take().unwrap_or_default();
        let ViewportState {
            viewpoint,
            outline,
            grid,
            colliders,
            view_mode,
            skip,
            max_fps,
            render_scale,
            by,
            revision,
            ..
        } = state;
        let changed = self.changed;
        let kept = |part: Part, sets: bool| sets || changed[part as usize];
        let (known, setters, client) = (&mut self.known, &mut self.by, self.client);
        let taken = ViewportSettings {
            viewpoint: take(
                (&mut known.viewpoint, &mut setters.viewpoint),
                (viewpoint, by.viewpoint),
                kept(Part::Viewpoint, asked.viewpoint.is_some()),
                client,
            ),
            outline: take(
                (&mut known.outline, &mut setters.outline),
                (outline, by.outline),
                kept(Part::Outline, asked.outline.is_some()),
                client,
            ),
            grid: take(
                (&mut known.grid, &mut setters.grid),
                (grid, by.grid),
                kept(Part::Grid, asked.grid.is_some()),
                client,
            ),
            colliders: take(
                (&mut known.colliders, &mut setters.colliders),
                (colliders, by.colliders),
                kept(Part::Colliders, asked.colliders.is_some()),
                client,
            ),
            view_mode: take(
                (&mut known.view_mode, &mut setters.view_mode),
                (view_mode, by.view_mode),
                kept(Part::ViewMode, asked.view_mode.is_some()),
                client,
            ),
            skip: take(
                (&mut known.skip, &mut setters.skip),
                (skip, by.skip),
                kept(Part::Skip, asked.skip.is_some()),
                client,
            ),
            max_fps: take(
                (&mut known.max_fps, &mut setters.max_fps),
                (max_fps, by.max_fps),
                kept(Part::MaxFps, asked.max_fps.is_some()),
                client,
            ),
            render_scale: take(
                (&mut known.render_scale, &mut setters.render_scale),
                (render_scale, by.render_scale),
                kept(Part::RenderScale, asked.render_scale.is_some()),
                client,
            ),
        };
        self.revision = revision;
        taken
    }

    /// Notes that the game refused the request, or answered with something that isn't a viewport
    /// state. The viewport stays as the editor knew it.
    pub fn failed(&mut self) {
        self.asked = None;
    }
}

/// The part to send, if the user `changed` it and the `known` viewport doesn't hold what's
/// `wanted`. A value sets the part, and `None` gives it back to the game.
fn sent<T: Clone + PartialEq>(
    changed: bool,
    wanted: &Option<T>,
    known: &Option<T>,
) -> Option<Option<T>> {
    (changed && wanted != known).then(|| wanted.clone())
}

/// What the editor takes of a part the game answered, in place of the `known` one.
///
/// The answer is `value`, set `by` a client. The editor takes the part if another client set it or
/// gave it back since. It doesn't take a part that is `kept`: set by the request asked for, or
/// changed by the user since. A part that `client`, the editor, set is its own.
fn take<T: Clone + PartialEq>(
    (known, setter): (&mut Option<T>, &mut Option<String>),
    (value, by): (Option<T>, Option<String>),
    kept: bool,
    client: &str,
) -> Option<Option<T>> {
    let theirs = by.as_deref() != Some(client) && (value != *known || by != *setter);
    let taken = (theirs && !kept).then(|| value.clone());
    (*known, *setter) = (value, by);
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: &str = "editor";

    /// The game's answer with the viewport of `parts`, set as `by` says, at `revision`.
    fn state(parts: &Parts, by: By, revision: u64) -> ViewportState {
        ViewportState {
            viewpoint: parts.viewpoint,
            outline: parts.outline.clone(),
            grid: parts.grid,
            colliders: parts.colliders,
            view_mode: parts.view_mode.clone(),
            skip: parts.skip.clone(),
            max_fps: parts.max_fps,
            render_scale: parts.render_scale,
            by,
            revision,
            run: 1,
            seen: None,
            tracer: None,
        }
    }

    /// Who set `viewpoint`, the outline, the grid and the colliders. No one set what the view
    /// shows, the passes it leaves out, the cap or the render scale.
    fn by(setters: [Option<&str>; 4]) -> By {
        let [viewpoint, outline, grid, colliders] = setters.map(|by| by.map(str::to_owned));
        By {
            viewpoint,
            outline,
            grid,
            colliders,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
        }
    }

    fn outline(id: &str) -> Outline {
        Outline {
            ids: vec![id.to_owned()],
            color: [1.0, 0.35, 0.02, 1.0],
            width: 3.0,
        }
    }

    /// A viewport sync for a game served anew, with colliders' outlines set as wanted and in the
    /// game's.
    fn served(wanted: &Parts) -> ViewportSync {
        let mut sync = ViewportSync::new(CLIENT);
        let sent = sync.ask(wanted).expect("the parts not the game's own");
        let colliders = ViewportSettings {
            colliders: Some(Some(true)),
            ..ViewportSettings::default()
        };
        assert_eq!(
            sent, colliders,
            "the parts the editor wants that aren't the game's own"
        );
        assert_eq!(sync.ask(wanted), None, "one at a time");
        let mine = by([None, None, None, Some(CLIENT)]);
        let taken = sync.read(state(wanted, mine, 1));
        assert_eq!(taken, ViewportSettings::default(), "its own");
        sync
    }

    /// A part goes only when the user changes it, and only while the viewport doesn't hold it.
    ///
    /// One request goes at a time. When the last is answered, the latest wanted value goes. While
    /// nothing goes, a frame drawn with a later viewport revision than known makes the editor read
    /// the viewport. A game serving anew again gets the parts wanted that aren't its own.
    #[test]
    fn a_part_goes_only_as_the_user_changes_it() {
        let mut wanted = Parts {
            colliders: Some(true),
            ..Parts::default()
        };
        let mut sync = served(&wanted);
        wanted.grid = Some(Plane::Xz);
        assert_eq!(sync.ask(&wanted), None, "unchanged by the user");
        sync.change(Part::Grid);
        let grid = sync.ask(&wanted).expect("changed");
        assert_eq!(grid.grid, Some(Some(Plane::Xz)));
        assert_eq!(
            (grid.viewpoint, grid.outline, grid.colliders),
            (None, None, None)
        );
        // Changed twice while it's asked, then answered: the latest goes.
        for plane in [Plane::Xy, Plane::Yz] {
            wanted.grid = Some(plane);
            sync.change(Part::Grid);
            assert_eq!(sync.ask(&wanted), None, "{plane:?} waits");
        }
        let mine = by([None, None, Some(CLIENT), Some(CLIENT)]);
        let answered = Parts {
            grid: Some(Plane::Xz),
            ..wanted.clone()
        };
        assert_eq!(
            sync.read(state(&answered, mine.clone(), 2)),
            ViewportSettings::default()
        );
        let latest = sync.ask(&wanted).expect("changed since");
        assert_eq!(latest.grid, Some(Some(Plane::Yz)));
        assert_eq!(
            sync.read(state(&wanted, mine, 3)),
            ViewportSettings::default()
        );
        // Changed back to what the viewport holds, and given back to the game: null goes, as the
        // user's own.
        sync.change(Part::Colliders);
        assert_eq!(sync.ask(&wanted), None, "the viewport holds it");
        wanted.grid = None;
        sync.change(Part::Grid);
        let back = sync.ask(&wanted).expect("given back");
        assert_eq!(back.grid, Some(None));
        let answered = state(&wanted, by([None, None, None, Some(CLIENT)]), 4);
        assert_eq!(
            sync.read(answered),
            ViewportSettings::default(),
            "the editor's own null"
        );
        // A frame drawn with the viewport at the revision known reads nothing; one drawn later
        // does.
        sync.observed(4);
        assert_eq!(sync.ask(&wanted), None);
        sync.observed(5);
        sync.observed(4);
        assert_eq!(
            sync.ask(&wanted),
            Some(ViewportSettings::default()),
            "a read even after a late frame"
        );
        assert_eq!(sync.ask(&wanted), None, "one at a time");
        sync.failed();
        assert_eq!(
            sync.ask(&wanted),
            Some(ViewportSettings::default()),
            "read again"
        );
        // Served anew: what it wants that isn't the game's own goes again.
        sync.reset();
        let again = sync.ask(&wanted).expect("served anew");
        assert_eq!(again.colliders, Some(Some(true)));
        assert_eq!(again.grid, None, "the game's own");
    }

    /// Every answer is a read: the editor takes each part another client set or gave back since.
    ///
    /// The viewpoint and the outline are taken like the grid and the colliders. A part isn't taken
    /// if it's unchanged since, if the editor set it, or if the user changed it since the request
    /// went out. The user's change goes next.
    #[test]
    fn the_parts_others_set_are_taken() {
        let wanted = Parts {
            colliders: Some(true),
            ..Parts::default()
        };
        let mut sync = served(&wanted);
        let viewpoint = Viewpoint {
            position: [1.0, 2.0, 3.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            projection: gg_api::Projection::Orthographic {
                height: 4.0,
                near: -1.0,
                far: 1.0,
            },
        };
        let theirs = Parts {
            viewpoint: Some(viewpoint),
            outline: Some(outline("0123456789abcdef")),
            grid: Some(Plane::Xy),
            colliders: Some(false),
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
        };
        let agent = by([Some("agent"); 4]);
        sync.observed(2);
        assert_eq!(
            sync.ask(&wanted),
            Some(ViewportSettings::default()),
            "a read"
        );
        let taken = sync.read(state(&theirs, agent.clone(), 2));
        let expected = ViewportSettings {
            viewpoint: Some(theirs.viewpoint),
            outline: Some(theirs.outline.clone()),
            grid: Some(theirs.grid),
            colliders: Some(theirs.colliders),
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
        };
        assert_eq!(taken, expected);
        // The editor's wanted parts follow what it took, so the agent's colliders are kept: the
        // editor wants none.
        let wanted = Parts {
            viewpoint: Some(viewpoint),
            outline: Some(outline("0123456789abcdef")),
            grid: Some(Plane::Xy),
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
        };
        assert_eq!(sync.ask(&wanted), None, "nothing the user changed");
        sync.observed(3);
        assert!(sync.ask(&wanted).is_some());
        let taken = sync.read(state(&theirs, agent.clone(), 3));
        assert_eq!(taken, ViewportSettings::default(), "unchanged since");
        // The agent gives back the grid and outlines another, while the user changes the grid.
        sync.observed(4);
        assert!(sync.ask(&wanted).is_some());
        sync.change(Part::Grid);
        let changed = Parts {
            outline: Some(outline("fedcba9876543210")),
            grid: None,
            ..theirs.clone()
        };
        let given_back = by([Some("agent"), Some("agent"), None, Some("agent")]);
        let taken = sync.read(state(&changed, given_back, 4));
        let expected = ViewportSettings {
            outline: Some(changed.outline.clone()),
            ..ViewportSettings::default()
        };
        assert_eq!(taken, expected, "but the grid the user changed");
        let grid = sync.ask(&wanted).expect("the user's grid");
        assert_eq!(grid.grid, Some(Some(Plane::Xy)));
        // A part the editor set stays its own, whoever answers.
        let mine = Parts {
            grid: Some(Plane::Xy),
            ..changed
        };
        let setters = by([Some("agent"), Some("agent"), Some(CLIENT), Some("agent")]);
        assert_eq!(
            sync.read(state(&mine, setters.clone(), 5)),
            ViewportSettings::default()
        );
        sync.observed(6);
        assert!(sync.ask(&wanted).is_some());
        let read = sync.read(state(&mine, setters, 6));
        assert_eq!(read, ViewportSettings::default(), "its own grid");
    }

    /// What the view shows goes like the other parts: once when the user picks it, null when they
    /// give it back.
    ///
    /// An agent's pick is taken, null too, except over the user's pick since. The user's pick goes
    /// next.
    #[test]
    fn what_the_view_shows_goes_and_is_taken_as_the_others_parts() {
        let mut wanted = Parts {
            colliders: Some(true),
            ..Parts::default()
        };
        let mut sync = served(&wanted);
        let setters = |view_mode: Option<&str>| By {
            view_mode: view_mode.map(str::to_owned),
            ..by([None, None, None, Some(CLIENT)])
        };
        let others = wanted.clone();
        let modes = |view_mode: Option<ViewMode>| Parts {
            view_mode,
            ..others.clone()
        };
        // The user picks one: it goes once, and the answer, its own, takes nothing.
        wanted.view_mode = Some(ViewMode::Normal);
        sync.change(Part::ViewMode);
        let sent = sync.ask(&wanted).expect("picked");
        let expected = ViewportSettings {
            view_mode: Some(Some(ViewMode::Normal)),
            ..ViewportSettings::default()
        };
        assert_eq!(sent, expected);
        assert_eq!(sync.ask(&wanted), None, "one at a time");
        let answer = state(&wanted, setters(Some(CLIENT)), 2);
        assert_eq!(sync.read(answer), ViewportSettings::default(), "its own");
        assert_eq!(sync.ask(&wanted), None, "sent once");
        // An agent sets another, which the editor takes.
        sync.observed(3);
        assert_eq!(
            sync.ask(&wanted),
            Some(ViewportSettings::default()),
            "a read"
        );
        let theirs = modes(Some(ViewMode::Roughness));
        let taken = sync.read(state(&theirs, setters(Some("agent")), 3));
        let expected = ViewportSettings {
            view_mode: Some(Some(ViewMode::Roughness)),
            ..ViewportSettings::default()
        };
        assert_eq!(taken, expected);
        wanted.view_mode = Some(ViewMode::Roughness);
        assert_eq!(sync.ask(&wanted), None, "taken, not the user's change");
        // The user picks one as an agent sets an image: the user's goes next.
        sync.observed(4);
        assert!(sync.ask(&wanted).is_some());
        wanted.view_mode = Some(ViewMode::Metallic);
        sync.change(Part::ViewMode);
        let image = modes(Some(ViewMode::Image("view depth".to_owned())));
        let taken = sync.read(state(&image, setters(Some("agent")), 4));
        assert_eq!(taken, ViewportSettings::default(), "but the user's");
        let sent = sync.ask(&wanted).expect("the user's");
        assert_eq!(sent.view_mode, Some(Some(ViewMode::Metallic)));
        let answer = state(&wanted, setters(Some(CLIENT)), 5);
        assert_eq!(sync.read(answer), ViewportSettings::default());
        // Given back: null goes.
        wanted.view_mode = None;
        sync.change(Part::ViewMode);
        let back = sync.ask(&wanted).expect("given back");
        assert_eq!(back.view_mode, Some(None));
        let answer = state(&wanted, setters(Some(CLIENT)), 6);
        assert_eq!(
            sync.read(answer),
            ViewportSettings::default(),
            "the editor's null"
        );
        // An agent sets an image, then gives it back: both are taken.
        sync.observed(7);
        assert!(sync.ask(&wanted).is_some());
        let theirs = modes(Some(ViewMode::Image("view ids".to_owned())));
        let taken = sync.read(state(&theirs, setters(Some("agent")), 7));
        assert_eq!(taken.view_mode, Some(theirs.view_mode));
        sync.observed(8);
        assert!(sync.ask(&wanted).is_some());
        let taken = sync.read(state(&wanted, setters(None), 8));
        assert_eq!(taken.view_mode, Some(None), "the agent's null");
    }

    /// The passes left out go like the other parts: once when the user changes them, null when
    /// every pass draws again. An agent's passes are taken, and its null too.
    #[test]
    fn the_passes_left_out_go_and_are_taken_as_the_others_parts() {
        let mut wanted = Parts {
            colliders: Some(true),
            ..Parts::default()
        };
        let mut sync = served(&wanted);
        let setters = |skip: Option<&str>| By {
            skip: skip.map(str::to_owned),
            ..by([None, None, None, Some(CLIENT)])
        };
        let skips = |skip: Option<Vec<Pass>>| ViewportSettings {
            skip: Some(skip),
            ..ViewportSettings::default()
        };
        // The user leaves reflections out: it goes once, and the answer, its own, takes nothing.
        wanted.skip = Some(vec![Pass::Reflections]);
        sync.change(Part::Skip);
        let sent = sync.ask(&wanted).expect("changed");
        assert_eq!(sent, skips(wanted.skip.clone()));
        let answer = state(&wanted, setters(Some(CLIENT)), 2);
        assert_eq!(sync.read(answer), ViewportSettings::default(), "its own");
        assert_eq!(sync.ask(&wanted), None, "sent once");
        // Drawn whole again: null goes.
        wanted.skip = None;
        sync.change(Part::Skip);
        assert_eq!(sync.ask(&wanted), Some(skips(None)));
        assert_eq!(
            sync.read(state(&wanted, setters(None), 3)),
            ViewportSettings::default()
        );
        // An agent leaves out others, which are taken, then gives them back, which is taken too.
        sync.observed(4);
        assert_eq!(
            sync.ask(&wanted),
            Some(ViewportSettings::default()),
            "a read"
        );
        let theirs = Parts {
            skip: Some(vec![Pass::Shadows, Pass::Fog]),
            ..wanted.clone()
        };
        let taken = sync.read(state(&theirs, setters(Some("agent")), 4));
        assert_eq!(taken, skips(theirs.skip.clone()));
        wanted.skip = theirs.skip;
        sync.observed(5);
        assert!(sync.ask(&wanted).is_some());
        wanted.skip = None;
        let taken = sync.read(state(&wanted, setters(None), 5));
        assert_eq!(taken, skips(None), "the agent's null");
    }
}
