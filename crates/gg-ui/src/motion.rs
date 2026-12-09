//! Moves what's shown to what styles ask for: transitions, `enter`, `leave`, pulses, loops and
//! highlights.
//!
//! What a node shows is worked out in layers, each over the one before:
//!
//! 1. Its `target`, each property on its way there by its transition.
//! 2. Its `loop`, its `enter` and its `leave`, each a look that it's partly at.
//! 3. Its pulses.
//!
//! Only the nodes that something moves have an [`Actor`]. Every other node shows its `target`, and
//! costs a step no more than a look at its `shows`.

use gg_core::math::{Vec2, Vec4};

use crate::host::Rect;
use crate::node::{Dirty, Follows, Going, Leaving, Life, Look, Node, Role, States, Tree, Widget};
use crate::style::{Event, Moved, Shift, Styling};
use crate::template::Template;
use crate::ui::{Held, HeldBy, UiState};
use crate::value::{Curve, LANES, Motion, Prop};
use crate::widgets;

mod run;
mod travel;

use run::{Run, Step, aim, go, smooth};
pub(crate) use travel::travel;

/// How a highlight comes and goes, and what's left of an `enter` or a `leave` that only moves, for
/// a player who wants less motion.
const FADE: Motion = Motion::Ease {
    seconds: 0.12,
    curve: Curve::Smooth,
};

/// How many children a `stagger` delays one after another. Those after them come with the last, so
/// a long list isn't still arriving as the player scrolls down it.
const MOST_PLACES: u32 = 16;

/// The band of light of a `sweep` on a node that has no `shine`: its half width, in shares of the
/// node's width, and its color.
const BAND: (f32, Vec4) = (0.18, Vec4::new(1.0, 1.0, 1.0, 0.35));

/// A node without an actor, in [`MotionState::slots`], or one that's gone or doesn't glide, in
/// [`MotionState::moved`].
const NONE: u32 = u32::MAX;

/// What motion keeps of a UI's nodes between frames.
///
/// It's by a node's index. [`take_up`](Self::take_up) finds each index again.
#[derive(Debug, Default)]
pub(crate) struct MotionState {
    /// The nodes marked for their style as [`input::states`](crate::input::states) ended. Of the
    /// nodes without an actor, only their targets can have changed.
    pub(crate) restyled: Vec<u32>,
    /// Whether any target can have changed: after a rebuild, or with the player's text size.
    all: bool,
    text_scale: f32,
    actors: Vec<Actor>,
    /// Each node's place in `actors`, or [`NONE`].
    slots: Vec<u32>,
    /// The properties on their way to a node's target, each with its actor.
    tracks: Vec<Track>,
    /// Every part that shows a [`Share`](Widget::Share), in the tree's order.
    shares: Vec<Moving>,
    /// Every scroll, in the tree's order.
    scrolls: Vec<Moving>,
    /// Every node that glides to where layout put it.
    glides: Vec<Glide>,
    /// As the tree's highlights, in their order.
    marks: Vec<Mark>,
    /// Whether each node came in this step, so layout moved it from nowhere.
    came: Vec<bool>,
    /// The view that layout last ran for.
    view: Vec2,
    /// Room for a step's work: what each node that comes gives its children.
    places: Vec<Place>,
    /// Room for what's looked up by node: in a rebuild, the index now of each node of the old tree,
    /// and as glides start, each node's place among them.
    moved: Vec<u32>,
    /// Room for a rebuild's work: the lists before.
    before: Vec<Moving>,
    marked: Vec<Mark>,
    /// Room for [`travel()`]'s work: how far the glides at and above each node move it, before and
    /// now.
    carried: Vec<[Vec2; 2]>,
}

/// A node that shows something other than its target.
#[derive(Clone, Debug)]
struct Actor {
    node: u32,
    /// The target its transitions go to.
    goal: Look,
    /// Where its transitions have it.
    rest: Look,
    /// The properties of it that are in [`MotionState::tracks`], each its [`bit`].
    moving: u64,
    /// How much of its `enter` it's at: from 1 to 0. It waits while the node leaves.
    enter: Option<Run<1>>,
    /// How much of its `leave` it's at: to 1 as it leaves, and back to 0 if it's shown again.
    leave: Option<Run<1>>,
    /// The seconds into its `loop`.
    looped: Option<f32>,
    /// By [`Event`].
    pulses: [Option<Pulse>; 4],
}

impl Actor {
    /// Node `node` at rest at `look`.
    fn new(node: u32, look: Look) -> Self {
        Self {
            node,
            goal: look,
            rest: look,
            moving: 0,
            enter: None,
            leave: None,
            looped: None,
            pulses: [None; 4],
        }
    }
}

/// A pulse that runs.
#[derive(Clone, Copy, Debug)]
struct Pulse {
    /// How much of its values the node is at: from 1 to 0.
    run: Run<1>,
    /// The seconds into its sweep.
    swept: f32,
}

/// A property of a node on its way to the node's target.
#[derive(Clone, Copy, Debug)]
struct Track {
    node: u32,
    prop: Prop,
    run: Run<LANES>,
}

/// A number that a node's widget holds and that's moved here.
#[derive(Clone, Copy, Debug)]
struct Moving {
    node: u32,
    /// What it was as last moved here. Another number is input's or the data's, to go on from.
    at: f32,
    run: Option<Run<1>>,
}

/// A node on its way to where layout put it.
#[derive(Clone, Copy, Debug)]
struct Glide {
    node: u32,
    run: Run<2>,
}

/// What a highlight's motion keeps.
#[derive(Clone, Copy, Debug)]
struct Mark {
    /// The highlight's top node.
    node: u32,
    /// The child it was at as it last moved.
    child: Option<u32>,
    /// How much of it shows, from 0 to 1.
    seen: f32,
    fade: Option<Run<1>>,
    /// Whether it wasn't seen before this step, so it starts at its child.
    appears: bool,
    /// How far it is from its child, left, top, width and height, on their way to none.
    slide: Option<Run<4>>,
}

/// What a node that comes gives its children.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    /// How long its own `enter` waits.
    delay: f32,
    /// How many of its children came so far.
    children: u32,
}

impl MotionState {
    /// After a rebuild: finds everything again in `tree`, whose node `i` was `came[i]` in the tree
    /// before ([`UiState::came`]).
    pub(crate) fn take_up(&mut self, tree: &Tree, came: &[Option<u32>]) {
        let count = tree.nodes.len();
        self.moved.clear();
        self.moved.resize(self.slots.len(), NONE);
        for (now, was) in came.iter().enumerate() {
            if let Some(was) = was {
                self.moved[*was as usize] = now as u32;
            }
        }
        let moved = &self.moved;
        let find = |node: &mut u32| {
            *node = moved[*node as usize];
            *node != NONE
        };
        self.tracks.retain_mut(|track| find(&mut track.node));
        self.actors.retain_mut(|actor| find(&mut actor.node));
        self.glides.retain_mut(|glide| find(&mut glide.node));
        self.slots.clear();
        self.slots.resize(count, NONE);
        for (slot, actor) in self.actors.iter().enumerate() {
            self.slots[actor.node as usize] = slot as u32;
        }
        for (list, of) in [
            (&mut self.shares, is_share as fn(&Widget) -> Option<f32>),
            (&mut self.scrolls, is_scroll),
        ] {
            std::mem::swap(list, &mut self.before);
            list.clear();
            for (at, node) in tree.nodes.iter().enumerate() {
                let Some(value) = of(&node.widget) else {
                    continue;
                };
                let was = came[at].and_then(|was| {
                    let found = self.before.binary_search_by_key(&was, |moving| moving.node);
                    found.ok().map(|found| self.before[found])
                });
                list.push(Moving {
                    node: at as u32,
                    at: was.map_or(value, |was| was.at),
                    run: was.and_then(|was| was.run),
                });
            }
        }
        std::mem::swap(&mut self.marks, &mut self.marked);
        self.marks.clear();
        for highlight in &tree.highlights {
            let was = came[highlight.node as usize];
            let was = was.and_then(|was| self.marked.iter().find(|mark| mark.node == was));
            let found = |child: u32| Some(self.moved[child as usize]).filter(|&at| at != NONE);
            self.marks.push(match was {
                Some(mark) => Mark {
                    node: highlight.node,
                    child: mark.child.and_then(found),
                    ..*mark
                },
                None => Mark {
                    node: highlight.node,
                    child: None,
                    seen: 0.0,
                    fade: None,
                    appears: false,
                    slide: None,
                },
            });
        }
        self.came.clear();
        self.came.resize(count, false);
        self.restyled.clear();
        self.all = true;
    }

    /// The actor of node `at`, made at `look` if it has none.
    fn actor(&mut self, at: usize, look: &Look) -> &mut Actor {
        if self.slots[at] == NONE {
            self.slots[at] = self.actors.len() as u32;
            self.actors.push(Actor::new(at as u32, *look));
        }
        &mut self.actors[self.slots[at] as usize]
    }

    /// Has node `at` show its target from now on.
    fn rest(&mut self, at: usize) {
        let slot = std::mem::replace(&mut self.slots[at], NONE);
        if slot == NONE {
            return;
        }
        let gone = self.actors.swap_remove(slot as usize);
        if let Some(moved) = self.actors.get(slot as usize) {
            self.slots[moved.node as usize] = slot;
        }
        if gone.moving != 0 {
            self.tracks.retain(|track| track.node != gone.node);
        }
    }
}

fn is_share(widget: &Widget) -> Option<f32> {
    match widget {
        Widget::Share(share) => Some(*share),
        _ => None,
    }
}

fn is_scroll(widget: &Widget) -> Option<f32> {
    match widget {
        Widget::Scroll { at, .. } => Some(*at),
        _ => None,
    }
}

/// Step 5: moves `shown` toward `target` for `dt` seconds, and [`Share`](Widget::Share)s toward
/// their widgets' values.
///
/// - It starts and moves on each node's `life`, from its `shows`.
/// - It takes [`UiState::pulses`].
/// - It moves the leaving tree's nodes from `target` to their `going`, and marks the departures
///   that ended.
///
/// It gives what changed: `LAYOUT` if a text's size or tracking did, or a node came or went, and
/// `PLACE` if a node moved, grew or faded.
pub(crate) fn step(ui: &mut UiState, dt: f32) -> Dirty {
    let UiState {
        compiled,
        handles,
        ambient,
        tree,
        motions,
        pulses,
        leaving,
        going,
        departures,
        ..
    } = ui;
    let mut stepping = Stepping {
        styling: Styling {
            sheet: &compiled.sheet,
            handles,
            ambient,
        },
        template: &compiled.template,
        tree,
        motions,
        calm: ambient.reduce_motion,
        by: Step::new(dt),
        shown: ui.shown,
        focus: ui.focus,
        held: ui.held,
        leaves: false,
        changed: Dirty::NONE,
    };
    stepping.lives();
    stepping.retarget();
    for &(node, event) in pulses.iter() {
        stepping.pulse(node, event);
    }
    pulses.clear();
    stepping.fade_highlights();
    stepping.move_shares();
    stepping.act();
    stepping.end_leaves();
    let changed = stepping.changed;
    depart(
        leaving,
        going,
        departures,
        ambient.reduce_motion,
        Step::new(dt),
    );
    changed
}

/// A step as it runs.
struct Stepping<'a> {
    styling: Styling<'a>,
    template: &'a Template,
    tree: &'a mut Tree,
    motions: &'a mut MotionState,
    /// Whether the player wants less motion.
    calm: bool,
    by: Step,
    /// Whether code shows the UI.
    shown: bool,
    focus: Option<u32>,
    held: Option<Held>,
    /// Whether any node is leaving.
    leaves: bool,
    changed: Dirty,
}

impl Stepping<'_> {
    /// Starts what each node that came or went since the last step does about it.
    fn lives(&mut self) {
        self.motions.came.fill(false);
        self.motions.places.clear();
        for at in 0..self.tree.nodes.len() {
            let node = &self.tree.nodes[at];
            let life = match (node.shows, node.life) {
                (true, Life::Gone) => self.come(at),
                (true, Life::Leaving { .. }) => self.turn_back(at),
                (false, Life::Alive | Life::Entering { .. }) => self.leave(at),
                (false, Life::Leaving { .. }) => {
                    self.leaves = true;
                    continue;
                }
                _ => continue,
            };
            self.tree.nodes[at].life = life;
            self.changed |= Dirty::LAYOUT;
        }
    }

    /// Starts node `at`, which wasn't there, at its `enter`.
    fn come(&mut self, at: usize) -> Life {
        let delay = self.delay(at);
        let target = self.tree.target[at];
        self.motions.rest(at);
        self.motions.came[at] = true;
        self.tree.shown[at] = target;
        let style = self.tree.nodes[at].style;
        if self.styling.sheet.looped(style).is_some() {
            self.motions.actor(at, &target).looped = Some(0.0);
        }
        let motion = self.styling.sheet.enter(style);
        let motion = motion.map_or(Motion::None, |enter| calmed(enter, self.calm));
        if motion == Motion::None {
            return Life::Alive;
        }
        self.motions.actor(at, &target).enter = Some(Run::new([1.0], [0.0], motion));
        Life::Entering { t: 0.0, delay }
    }

    /// How long node `at`, which comes now, waits: as long as its parent, and its place among the
    /// parent's children that come with it.
    fn delay(&mut self, at: usize) -> f32 {
        let places = &mut self.motions.places;
        places.resize(self.tree.nodes.len(), Place::default());
        let node = &self.tree.nodes[at];
        let Some(parent) = node.parent.map(|parent| parent as usize) else {
            return 0.0;
        };
        let above = &self.tree.nodes[parent];
        let mut delay = places[parent].delay;
        let written = !matches!(above.role, Role::Part(..));
        if written && !matches!(node.role, Role::Highlight(_)) {
            let place = places[parent].children.min(MOST_PLACES);
            delay += place as f32 * self.template.node(above.from).stagger;
            places[parent].children += 1;
        }
        places[at].delay = delay;
        delay
    }

    /// Starts node `at`'s `leave`, from where it is.
    fn leave(&mut self, at: usize) -> Life {
        self.leaves = true;
        let style = self.tree.nodes[at].style;
        if let Some(leave) = self.styling.sheet.leave(style) {
            let motion = calmed(leave, self.calm);
            let actor = self.motions.actor(at, &self.tree.shown[at]);
            let from = actor.leave.map_or([0.0], |leave| leave.at());
            actor.leave = Some(Run::new(from, [1.0], motion));
        }
        Life::Leaving { t: 0.0 }
    }

    /// Takes node `at`, shown again as it leaves, back from where it is.
    fn turn_back(&mut self, at: usize) -> Life {
        let slot = self.motions.slots[at];
        let Some(actor) = self.motions.actors.get_mut(slot as usize) else {
            return Life::Alive;
        };
        let sheet = self.styling.sheet;
        let style = self.tree.nodes[at].style;
        if let Some(leave) = &mut actor.leave {
            let back = sheet.enter(style).or_else(|| sheet.leave(style));
            let motion = back.map_or(Motion::None, |shift| calmed(shift, self.calm));
            // From rest: going on for a moment would look as if it hadn't heard.
            *leave = Run::new(leave.at(), [0.0], motion);
        }
        match (&actor.leave, &actor.enter) {
            (None, None) => Life::Alive,
            _ => Life::Entering { t: 0.0, delay: 0.0 },
        }
    }

    /// Sends each property whose target changed on its way there, from where it is.
    fn retarget(&mut self) {
        let scale = self.styling.ambient.text_scale;
        let all = std::mem::take(&mut self.motions.all) || self.motions.text_scale != scale;
        self.motions.text_scale = scale;
        let restyled = std::mem::take(&mut self.motions.restyled);
        if all {
            for at in 0..self.tree.nodes.len() {
                self.head(at);
                self.keep_loop(at);
            }
        } else {
            for slot in 0..self.motions.actors.len() {
                self.head(self.motions.actors[slot].node as usize);
            }
            for &at in &restyled {
                self.head(at as usize);
            }
        }
        self.motions.restyled = restyled;
        self.motions.restyled.clear();
    }

    /// Has node `at` loop if its style says, as one whose file was read again may newly do.
    fn keep_loop(&mut self, at: usize) {
        let node = &self.tree.nodes[at];
        if node.life != Life::Gone && self.styling.sheet.looped(node.style).is_some() {
            let actor = self.motions.actor(at, &self.tree.shown[at]);
            actor.looped.get_or_insert(0.0);
        }
    }

    /// Heads node `at` for its target, if that changed.
    fn head(&mut self, at: usize) {
        let target = self.tree.target[at];
        let slot = self.motions.slots[at];
        if self.tree.nodes[at].life == Life::Gone {
            if std::mem::replace(&mut self.tree.shown[at], target) != target {
                self.changed |= Dirty::PLACE;
            }
            return;
        }
        let (goal, rest, mut moving) = match self.motions.actors.get(slot as usize) {
            Some(actor) => (actor.goal, actor.rest, actor.moving),
            None => (self.tree.shown[at], self.tree.shown[at], 0),
        };
        if goal == target {
            return;
        }
        if placing(&goal) != placing(&target) {
            self.changed |= Dirty::PLACE;
        }
        let (node, sheet) = (&self.tree.nodes[at], self.styling.sheet);
        for &prop in Prop::ALL.iter().filter(|prop| prop.animates()) {
            let (mut to, _) = target.lanes(prop);
            if goal.lanes(prop).0 == to {
                continue;
            }
            let running = match moving & bit(prop) {
                0 => None,
                _ => (self.motions.tracks.iter())
                    .position(|track| track.node == at as u32 && track.prop == prop),
            };
            let motion = match self.calm && travels(prop) {
                true => Motion::None,
                false => sheet.transition(node.style, node.states, Moved::One(prop)),
            };
            if motion == Motion::None {
                if let Some(running) = running {
                    self.motions.tracks.swap_remove(running);
                }
                moving &= !bit(prop);
                continue;
            }
            let (mut from, _) = rest.lanes(prop);
            see_through(prop, &mut from, &mut to);
            match running.map(|running| &mut self.motions.tracks[running].run) {
                Some(run) => *run = run.turned(from, to, motion),
                None => self.motions.tracks.push(Track {
                    node: at as u32,
                    prop,
                    run: Run::new(from, to, motion),
                }),
            }
            moving |= bit(prop);
        }
        let shown = &self.tree.shown[at];
        let actor = self.motions.actor(at, shown);
        (actor.goal, actor.moving) = (target, moving);
    }

    /// Starts the pulses of `event`, which happened to `node`.
    ///
    /// They're those of the nodes in it that have the control's states, and of a highlight that's
    /// at it. A node outside every control has its own and its parts'.
    fn pulse(&mut self, node: u32, event: Event) {
        let Some(of) = self.tree.nodes.get(node as usize) else {
            return;
        };
        let (inside, control) = (node as usize..of.end as usize, of.kind.is_control());
        let from = of.from;
        for at in inside {
            let of = &self.tree.nodes[at];
            let has = match control {
                true => of.control == Some(node),
                false => {
                    at == node as usize || matches!(of.role, Role::Part(..)) && of.from == from
                }
            };
            if has {
                self.start_pulse(at, event);
            }
        }
        for nth in 0..self.tree.highlights.len() {
            let highlight = self.tree.highlights[nth];
            if highlight.child == Some(node) {
                let top = highlight.node as usize;
                for at in top..self.tree.nodes[top].end as usize {
                    self.start_pulse(at, event);
                }
            }
        }
    }

    fn start_pulse(&mut self, at: usize, event: Event) {
        let node = &self.tree.nodes[at];
        let Some(pulse) = self.styling.sheet.pulse(node.style, event) else {
            return;
        };
        if node.life == Life::Gone {
            return;
        }
        let actor = self.motions.actor(at, &self.tree.shown[at]);
        actor.pulses[event as usize] = Some(Pulse {
            run: Run::new([1.0], [0.0], pulse.motion),
            swept: 0.0,
        });
    }

    /// Fades each highlight in while its child has what it follows, and out when it hasn't.
    fn fade_highlights(&mut self) {
        for (nth, highlight) in self.tree.highlights.iter().enumerate() {
            let at = highlight.node as usize;
            let child = highlight.child.map(|child| child as usize);
            let child = child.and_then(|child| self.tree.nodes.get(child));
            let on = self.tree.nodes[at].shows
                && child.is_some_and(|child| {
                    child.shows
                        && match highlight.follows {
                            Follows::Focus => self.focus == highlight.child,
                            Follows::Selected => child.states.has(States::SELECTED),
                        }
                });
            let to = if on { 1.0 } else { 0.0 };
            let came = self.motions.came[at];
            let mark = &mut self.motions.marks[nth];
            // A UI that was hidden may have been gone before its highlight had faded.
            if came {
                (mark.seen, mark.fade) = (0.0, None);
            }
            mark.appears |= on && mark.seen == 0.0;
            aim(&mut mark.fade, [mark.seen], [to], FADE);
            [mark.seen] = go(&mut mark.fade, [to], self.by);
            if mark.seen < 1.0 {
                self.motions.actor(at, &self.tree.shown[at]);
            }
        }
    }

    /// Moves each part that shows how far a value is, by its `transition`.
    ///
    /// A slider's knob is under the pointer that drags it, at once.
    fn move_shares(&mut self) {
        for moving in &mut self.motions.shares {
            let at = moving.node as usize;
            let Some(owner) = owner(self.tree, at) else {
                continue;
            };
            let Some(to) = widgets::share(&self.tree.nodes[owner].widget) else {
                continue;
            };
            let part = &self.tree.nodes[at];
            let held = Held {
                node: owner as u32,
                by: HeldBy::Pointer,
            };
            let still = self.calm || self.held == Some(held) || part.life == Life::Gone;
            let motion = match still {
                true => Motion::None,
                false => (self.styling.sheet).transition(part.style, part.states, Moved::All),
            };
            let Widget::Share(share) = part.widget else {
                continue;
            };
            if share != moving.at {
                moving.run = None;
            }
            if share == to && moving.run.is_none() {
                moving.at = share;
                continue;
            }
            aim(&mut moving.run, [share], [to], motion);
            [moving.at] = go(&mut moving.run, [to], self.by);
            self.tree.nodes[at].widget = Widget::Share(moving.at);
            self.changed |= Dirty::PLACE;
        }
    }

    /// Moves every actor on, and works out what it shows.
    fn act(&mut self) {
        for actor in &mut self.motions.actors {
            actor.rest = actor.goal;
        }
        let MotionState {
            actors,
            slots,
            tracks,
            ..
        } = &mut *self.motions;
        let (by, calm) = (self.by, self.calm);
        tracks.retain_mut(|track| {
            let actor = &mut actors[slots[track.node as usize] as usize];
            track.run.step(by);
            if track.run.over() || (calm && travels(track.prop)) {
                actor.moving &= !bit(track.prop);
                return false;
            }
            actor.rest.set_lanes(track.prop, &track.run.at());
            true
        });
        // An actor that's done gives its slot to the last, which is then next.
        let mut slot = 0;
        while slot < self.motions.actors.len() {
            let at = self.motions.actors[slot].node as usize;
            match self.show(slot) {
                true => slot += 1,
                false => self.motions.rest(at),
            }
        }
    }

    /// Works out what the actor in `slot` shows. False if that's its target, from now on.
    fn show(&mut self, slot: usize) -> bool {
        let Styling { sheet, .. } = self.styling;
        let by = self.by;
        let actor = &mut self.motions.actors[slot];
        let at = actor.node as usize;
        let node = &mut self.tree.nodes[at];
        let mut look = actor.rest;
        let mut acts = actor.moving != 0;

        match (sheet.looped(node.style), &mut actor.looped) {
            (Some(looped), Some(t)) => {
                // There in half its period, and back in the other.
                *t = (*t + by.whole) % looped.period.max(0.05);
                let half = *t / looped.period.max(0.05) * 2.0;
                let there = smooth(if half > 1.0 { 2.0 - half } else { half });
                let to = shifted(&self.styling, looped, &look, Kept::Colors, self.calm);
                look = mix(&look, &to, there);
                acts = true;
            }
            (None, looped) => *looped = None,
            _ => {}
        }

        if let (Some(run), Life::Entering { t, delay }) = (&mut actor.enter, &mut node.life) {
            let takes = run.takes(by);
            let waited = delay.min(takes);
            *delay -= waited;
            run.pass(takes - waited);
            *t += takes - waited;
            if *delay <= 0.0 && run.over() {
                actor.enter = None;
            }
        }
        if let Some(run) = &actor.enter {
            match sheet.enter(node.style) {
                Some(enter) => {
                    let from = shifted(&self.styling, enter, &look, Kept::Opacity, self.calm);
                    look = mix(&look, &from, run.at()[0]);
                    acts = true;
                }
                None => actor.enter = None,
            }
        }

        if let Some(run) = &mut actor.leave {
            run.step(by);
            let back = run.to == [0.0];
            match sheet.leave(node.style) {
                Some(leave) if !(back && run.over()) => {
                    let to = shifted(&self.styling, leave, &look, Kept::Opacity, self.calm);
                    look = mix(&look, &to, run.at()[0]);
                    acts = true;
                }
                _ => actor.leave = None,
            }
        }
        match &mut node.life {
            Life::Entering { .. } if actor.enter.is_none() && actor.leave.is_none() => {
                node.life = Life::Alive;
            }
            Life::Leaving { t } => *t += by.whole,
            _ => {}
        }

        for (pulse, event) in actor.pulses.iter_mut().zip(EVENTS) {
            let Some(running) = pulse else {
                continue;
            };
            let Some(shift) = sheet.pulse(node.style, event) else {
                *pulse = None;
                continue;
            };
            let took = running.run.takes(by);
            running.run.pass(took);
            running.swept += took;
            let sweeps = !self.calm && running.swept < shift.sweep;
            if running.run.over() && !sweeps {
                *pulse = None;
                continue;
            }
            let to = shifted(&self.styling, shift, &look, Kept::Still, self.calm);
            if !running.run.over() {
                let at = running.run.at()[0];
                look = mix(&look, &to, at);
            }
            if sweeps {
                let given = if to.shine_color.w > 0.0 {
                    (to.shine.y, to.shine_color)
                } else {
                    BAND
                };
                let across = running.swept / shift.sweep;
                // From wholly off one side to wholly off the other.
                look.shine = Vec2::new(across * (1.0 + 4.0 * given.0) - 2.0 * given.0, given.0);
                look.shine_color = given.1;
            }
            acts = true;
        }

        if let Role::Highlight(nth) = node.role {
            let seen = self.motions.marks[nth as usize].seen;
            look.opacity *= seen;
            acts |= seen < 1.0;
        }

        let shown = &mut self.tree.shown[at];
        if !acts {
            look = self.tree.target[at];
        }
        if shown.text_size != look.text_size || shown.text.tracking != look.text.tracking {
            self.changed |= Dirty::LAYOUT;
        }
        // Colors and the like are read as they're painted.
        if placing(shown) != placing(&look) {
            self.changed |= Dirty::PLACE;
        }
        *shown = look;
        acts
    }

    /// Ends the leaving of each subtree whose last `leave` ended.
    ///
    /// A node without a `leave` waits for those around it, so a panel doesn't go from under its
    /// rows. In a UI that code hid, a top node with no `leave` in it waits for all the others.
    fn end_leaves(&mut self) {
        let count = if self.leaves {
            self.tree.nodes.len()
        } else {
            0
        };
        let leaves = |life: &Life| matches!(life, Life::Leaving { .. });
        // Whether there's a `leave` in some nodes, and whether one runs.
        let runs = |of: &Self, nodes: std::ops::Range<usize>| {
            let mut found = (false, false);
            for at in nodes.filter(|&at| leaves(&of.tree.nodes[at].life)) {
                let slot = of.motions.slots[at] as usize;
                let leave = of.motions.actors.get(slot).and_then(|actor| actor.leave);
                found.0 |= leave.is_some();
                found.1 |= leave.is_some_and(|leave| !leave.over());
            }
            found
        };
        let hidden = !self.shown && runs(self, 0..count).1;
        let mut at = 0;
        while at < count {
            let node = &self.tree.nodes[at];
            let whole = node.end as usize;
            if node.shows {
                at += 1;
                continue;
            }
            let (any, running) = runs(self, at..whole);
            if !(running || hidden && !any) {
                for at in at..whole {
                    if leaves(&self.tree.nodes[at].life) {
                        self.tree.nodes[at].life = Life::Gone;
                        self.motions.rest(at);
                    }
                }
            }
            at = whole.max(at + 1);
        }
    }
}

const EVENTS: [Event; 4] = [Event::Press, Event::Change, Event::Focus, Event::Deny];

/// Moves the nodes of the leaving tree on, and marks each subtree whose last `leave` ended.
///
/// A node there goes from `target`, the look it left with. One that wasn't leaving yet starts to,
/// and one that was gone stays so.
fn depart(leaving: &mut Tree, going: &[Going], departures: &mut [Leaving], calm: bool, by: Step) {
    for departure in departures.iter_mut().filter(|departure| !departure.done) {
        departure.done = true;
        for at in departure.first as usize..departure.end as usize {
            let (Some(node), Some(going)) = (leaving.nodes.get_mut(at), going.get(at)) else {
                continue;
            };
            let t = match node.life {
                Life::Gone => continue,
                Life::Leaving { t } if t > 0.0 => t + by.whole,
                _ => by.first,
            };
            node.life = Life::Leaving { t };
            let from = leaving.target[at];
            let (mut to, mut motion) = (going.to, going.motion);
            if calm && motion != Motion::None {
                let fades = going.to.opacity != from.opacity;
                to = from;
                to.opacity = if fades { going.to.opacity } else { 0.0 };
                motion = if fades { motion } else { FADE };
            }
            if motion == Motion::None {
                leaving.shown[at] = from;
                continue;
            }
            let (share, over) = run::along(motion, t);
            leaving.shown[at] = mix(&from, &to, share);
            departure.done &= over;
        }
    }
}

/// The widget that node `at` is a part of.
fn owner(tree: &Tree, mut at: usize) -> Option<usize> {
    while let Node {
        role: Role::Part(..),
        parent,
        control,
        ..
    } = &tree.nodes[at]
    {
        at = parent.or(*control)? as usize;
    }
    Some(at)
}

/// What of a look decides where its node and those in it draw, and how strongly.
fn placing(look: &Look) -> (Vec2, f32, f32) {
    (look.offset, look.scale, look.opacity)
}

/// `prop`'s place in a set of properties.
fn bit(prop: Prop) -> u64 {
    1 << prop as u8
}

/// Whether `prop` moves or resizes what it's of, which a player may want less of.
fn travels(prop: Prop) -> bool {
    matches!(prop, Prop::Offset | Prop::Scale | Prop::TextSize)
}

/// How an `enter` or a `leave` moves. One that doesn't fade does, where everything else of it is
/// left out.
fn calmed(shift: &Shift, calm: bool) -> Motion {
    match calm && !shift.props.has(Prop::Opacity) {
        true => FADE,
        false => shift.motion,
    }
}

/// What's left of a block for a player who wants less motion.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// Its opacity, or a fade from nothing: an `enter` or a `leave`.
    Opacity,
    /// Its opacity and colors: a `loop`.
    Colors,
    /// All but what moves and resizes: a pulse.
    Still,
}

/// `look` with what `shift` gives, or with what of that `kept` says if the player wants `calm`.
fn shifted(styling: &Styling<'_>, shift: &Shift, look: &Look, kept: Kept, calm: bool) -> Look {
    let mut whole = *look;
    styling.shift(shift, &mut whole);
    if !calm {
        return whole;
    }
    let mut calm = *look;
    if kept == Kept::Opacity {
        let fades = shift.props.has(Prop::Opacity);
        calm.opacity = if fades { whole.opacity } else { 0.0 };
        return calm;
    }
    for prop in shift.props.iter() {
        let (to, count) = whole.lanes(prop);
        let (mut lanes, _) = calm.lanes(prop);
        let taken = match kept {
            _ if travels(prop) => 0..0,
            Kept::Colors if prop != Prop::Opacity => colors(prop),
            _ => 0..count,
        };
        lanes[taken.clone()].copy_from_slice(&to[taken]);
        calm.set_lanes(prop, &lanes);
    }
    calm
}

/// Which of `prop`'s numbers are colors, four each.
fn colors(prop: Prop) -> std::ops::Range<usize> {
    match prop {
        Prop::Fill => 0..16,
        Prop::Tint | Prop::TextColor => 0..4,
        Prop::Border | Prop::TextOutline | Prop::TextGlow => 1..5,
        Prop::Shine => 2..6,
        Prop::Shadow | Prop::TextShadow => 3..7,
        _ => 0..0,
    }
}

/// Gives a color that's wholly clear at one end the hue of the other end.
///
/// No fill is clear black. Without this, a white fill would come through gray.
fn see_through(prop: Prop, from: &mut [f32; LANES], to: &mut [f32; LANES]) {
    for at in colors(prop).step_by(4) {
        let hue = at..at + 3;
        if from[at + 3] <= 0.0 {
            from[hue.clone()].copy_from_slice(&to[hue]);
        } else if to[at + 3] <= 0.0 {
            to[hue.clone()].copy_from_slice(&from[hue]);
        }
    }
}

/// The look `share` of the way from `a` to `b`.
fn mix(a: &Look, b: &Look, share: f32) -> Look {
    if share <= 0.0 {
        return *a;
    }
    // Not glam's `lerp`, which gives two equal vectors back a rounding off.
    let number = |a: f32, b: f32| a + (b - a) * share;
    let pair = |a: Vec2, b: Vec2| a + (b - a) * share;
    // As if drawn one over the other, so a clear color lends its hue to nothing.
    let color = |a: Vec4, b: Vec4| {
        let alpha = number(a.w, b.w);
        if a == b || alpha <= 0.0 {
            return b;
        }
        let hue = a.truncate() * (a.w * (1.0 - share)) + b.truncate() * (b.w * share);
        (hue / alpha).extend(alpha)
    };
    let mut look = *a;
    look.fill = std::array::from_fn(|corner| color(a.fill[corner], b.fill[corner]));
    look.border_color = color(a.border_color, b.border_color);
    look.text_color = color(a.text_color, b.text_color);
    look.tint = color(a.tint, b.tint);
    look.shine_color = color(a.shine_color, b.shine_color);
    look.shadow_color = color(a.shadow_color, b.shadow_color);
    look.shadow = a.shadow + (b.shadow - a.shadow) * share;
    look.radius = number(a.radius, b.radius);
    look.border = number(a.border, b.border);
    look.softness = number(a.softness, b.softness);
    look.opacity = number(a.opacity, b.opacity);
    look.scale = number(a.scale, b.scale);
    look.offset = pair(a.offset, b.offset);
    look.shine = pair(a.shine, b.shine);
    look.reveal = number(a.reveal, b.reveal);
    look.light = number(a.light, b.light);
    look.text_size = number(a.text_size, b.text_size);
    look.text.tracking = number(a.text.tracking, b.text.tracking);
    look.text.outline = number(a.text.outline, b.text.outline);
    look.text.outline_color = color(a.text.outline_color, b.text.outline_color);
    look.text.shadow = pair(a.text.shadow, b.text.shadow);
    look.text.shadow_softness = number(a.text.shadow_softness, b.text.shadow_softness);
    look.text.shadow_color = color(a.text.shadow_color, b.text.shadow_color);
    look.glow = number(a.glow, b.glow);
    look.glow_color = color(a.glow_color, b.glow_color);
    look
}

/// `rect` as the four numbers a highlight slides by.
fn numbers(rect: Rect) -> [f32; 4] {
    [rect.at.x, rect.at.y, rect.size.x, rect.size.y]
}

#[cfg(test)]
pub(crate) mod bench;
#[cfg(test)]
mod tests;
