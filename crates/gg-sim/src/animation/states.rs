//! Animation state machines: states (a clip, or clips blended along a parameter) and transitions
//! on parameters' values, which drive a model root's [`AnimationPlayer`] plays.

use std::fmt;
use std::mem;
use std::sync::Arc;

use gg_core::{Error, Result};
use gg_diag::About;
use gg_diag::Code;

use super::Playback;
use super::player::{AnimationPlayer, Play, SpareNames, named};
use super::skeleton::Clip;
use crate::codes;
use crate::{Component, Entity, EntityId, ModelRoot, Reflect, Tick, World, reflect};

/// A state machine driving a model root's [`AnimationPlayer`], before the animation player steps in
/// [`step_animation`](super::step_animation).
///
/// Parameters and transitions on them move between states. Code, scripts and tools set the
/// parameters. Each state is a clip, or clips blended along a parameter. Each tick, the transitions
/// from the current state and from any state are checked in order. The first that holds fires, and
/// the animation player cross-fades like [`World::play`](crate::WorldAnimation::play). Then the
/// state's plays take its motion's weights. Every other play eases to 0 and leaves, so a lone clip
/// plays exactly once its fade is done.
///
/// The state and its seconds are fields here, and the plays' times are the animation player's. So a
/// snapshot, replay or joining peer continues exactly. An entity without a [`ModelRoot`] steps no
/// machine. An entity without an animation player is given one.
///
/// On entering a state, each play of its clips the animation player holds eases to its weight from
/// where it is, keeping its time. A state that plays once differs: it starts each clip afresh (from
/// its end if backward), and held plays ease out with the rest. A clip the animation player lacks
/// joins from its start at weight 0, or at its weight for a fade of 0.
///
/// A blend's clips keep in step at the same fraction of their lengths. The fraction is the heaviest
/// held clip's (the first in blend order among equals). Each clip plays at the speed that brings it
/// round in the blend's length. The blend's length is the clips' lengths weighted as the blend
/// weights them, over the clips its model has of some length. A missing clip or one of no length (a still
/// pose) speeds up no other. So a walk and a run blend into a jog whose feet agree.
///
/// Names the machine lacks are warned of once per world, by name:
///
/// - a state (`animation.no_state`): a machine in a missing state leaves for the first state, and
///   no transition to a missing state fires;
/// - a parameter (`animation.no_param`): its conditions don't hold, and a blend along it blends as
///   at 0;
/// - a test or blend on a parameter of another kind (`animation.wrong_param`): likewise;
/// - a clip its model lacks (`animation.no_clip`): left out.
#[derive(Clone, Debug, Default, PartialEq, Component)]
pub struct AnimationStates {
    /// The values transitions test and blends blend along, by name. Code sets them with
    /// [`World::set_param`](crate::WorldAnimation::set_param), scripts with `gg.set_param`, and
    /// tools through these fields.
    pub params: Vec<AnimationParam>,
    /// The states, by name.
    pub states: Vec<AnimationState>,
    /// The transitions, in the order checked.
    pub transitions: Vec<StateTransition>,
    /// The current state's name.
    ///
    /// A scene starts it empty, and the machine enters the first state at its first tick. Set to
    /// another state, such as by a tool, the machine cuts to that state's clips at the next tick.
    /// The state's time continues from what it's given.
    pub state: String,
    /// Seconds in the current state, which an exit time measures.
    pub time: f32,
}

/// A parameter of an [`AnimationStates`]: a name and a value.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct AnimationParam {
    /// The name conditions, blends and setters use.
    pub name: String,
    /// Its value. A value set to it keeps its kind.
    pub value: ParamValue,
}

/// The value of an [`AnimationParam`], and its kind.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub enum ParamValue {
    /// A number, such as a speed. A blend blends along it, and a condition tests it above or below
    /// a value.
    Float(f32),
    /// A flag that stays as set.
    Bool(bool),
    /// A flag that a transition firing on it consumes, setting it back.
    Trigger(bool),
}

impl From<f32> for ParamValue {
    fn from(x: f32) -> Self {
        Self::Float(x)
    }
}

impl From<bool> for ParamValue {
    /// A bool sets a bool or a trigger alike.
    fn from(set: bool) -> Self {
        Self::Bool(set)
    }
}

impl ParamValue {
    fn kind(self) -> &'static str {
        match self {
            Self::Float(_) => "Float",
            Self::Bool(_) => "Bool",
            Self::Trigger(_) => "Trigger",
        }
    }
}

/// A state of an [`AnimationStates`]: what it plays, how fast, and what happens at the end.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct AnimationState {
    /// The name the machine's `state` and transitions use.
    pub name: String,
    /// The clip it plays, or the clips it blends.
    pub motion: StateMotion,
    /// Playback rate: 1 as its clips go, 2 twice as fast, backward below 0.
    #[reflect(default = 1.0)]
    pub speed: f32,
    /// Its clips play once and hold the last pose, loop, or go back and forth. Played once, each
    /// starts afresh as the state is entered, from its end if `speed` is below 0.
    #[reflect(default = Playback::Loop)]
    pub playback: Playback,
}

/// What an [`AnimationState`] plays.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub enum StateMotion {
    /// One clip, by its name among its model's.
    Clip(String),
    /// Clips blended along the float parameter `param`, each at its point. The two points nearest
    /// the value, either side, weigh by nearness. At a point, or past every point, only the
    /// nearest clip plays.
    Blend {
        param: String,
        points: Vec<BlendPoint>,
    },
}

/// A clip of a blend, at its point along the blend's parameter.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct BlendPoint {
    /// The clip's name among its model's.
    pub clip: String,
    /// The parameter's value at which it plays alone.
    pub at: f32,
}

/// A transition of an [`AnimationStates`] from a state, or any, to another, once all its
/// conditions hold.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct StateTransition {
    /// The state it leaves, by name. `None` means any state except the one it enters.
    pub from: Option<String>,
    /// The state it enters, by name.
    pub to: String,
    /// All must hold for it to fire. With none, it fires as soon as its exit time allows. Firing
    /// consumes each trigger tested as set.
    pub conditions: Vec<ParamCondition>,
    /// How much of its motion the state it leaves must have played first.
    ///
    /// It's seconds in the state times the size of its speed, over the clip's length or the
    /// blend's length (weighted as [`AnimationStates`] says). Past 1 is more than a loop's round.
    pub exit_time: Option<f32>,
    /// Seconds the animation player takes to cross-fade from the state it leaves, like
    /// [`World::play`](crate::WorldAnimation::play). At 0 it cuts.
    #[reflect(min = 0.0)]
    pub fade: f32,
}

/// What a [`StateTransition`] tests of a parameter.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct ParamCondition {
    /// The parameter's name.
    pub param: String,
    /// What must hold of its value.
    pub test: ParamTest,
}

/// What must hold of a parameter's value for a [`ParamCondition`] to hold.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub enum ParamTest {
    /// A float above this.
    Above(f32),
    /// A float below this.
    Below(f32),
    /// A bool that's true, or a trigger that's set (the transition consumes it as it fires).
    True,
    /// A bool that's false, or a trigger that isn't set.
    False,
}

impl ParamTest {
    /// What it tests, for a warning.
    fn tests(self) -> &'static str {
        match self {
            Self::Above(_) | Self::Below(_) => "against a number, as a float's value is",
            Self::True | Self::False => "as a flag, as a bool or a trigger is",
        }
    }
}

impl AnimationStates {
    /// The value of parameter `name`, if any.
    pub fn param(&self, name: &str) -> Option<ParamValue> {
        let mut params = self.params.iter();
        params
            .find(|param| param.name == name)
            .map(|param| param.value)
    }

    /// Sets parameter `name` to `value`, keeping its kind.
    ///
    /// A float takes a number, and a bool or trigger takes a bool. A trigger set stays set until a
    /// transition firing on it consumes it, or until it's set back.
    ///
    /// # Errors
    ///
    /// - `animation.no_param`, naming its parameters: no parameter `name`.
    /// - `animation.wrong_param`: `value` is of another kind than the parameter's.
    pub fn set_param(&mut self, name: &str, value: impl Into<ParamValue>) -> Result<()> {
        let value = value.into();
        let Some(param) = self.params.iter_mut().find(|param| param.name == name) else {
            let names = reflect::list(self.params.iter().map(|param| &param.name));
            // A parameter a script names shows by its first bytes.
            let name = reflect::shown(name);
            return Err(Error::new(
                codes::ANIMATION_NO_PARAM,
                format!("the state machine has no parameter {name:?}: its parameters are {names}"),
            ));
        };
        param.value = match (param.value, value) {
            (ParamValue::Float(_), ParamValue::Float(x)) => ParamValue::Float(x),
            (ParamValue::Bool(_), ParamValue::Bool(set) | ParamValue::Trigger(set)) => {
                ParamValue::Bool(set)
            }
            (ParamValue::Trigger(_), ParamValue::Bool(set) | ParamValue::Trigger(set)) => {
                ParamValue::Trigger(set)
            }
            (held, given) => {
                let takes = match held {
                    ParamValue::Float(_) => "a number",
                    ParamValue::Bool(_) | ParamValue::Trigger(_) => "a bool",
                };
                return Err(Error::new(
                    codes::ANIMATION_WRONG_PARAM,
                    format!(
                        "the state machine's parameter {name:?} is a {}, set to {takes}, not a {}",
                        held.kind(),
                        given.kind()
                    ),
                ));
            }
        };
        Ok(())
    }

    /// The most clips a state has, and the bytes of the longest clip name.
    fn clips(&self) -> (usize, usize) {
        let sizes = self.states.iter().map(|state| match &state.motion {
            StateMotion::Clip(clip) => (1, clip.len()),
            StateMotion::Blend { points, .. } => {
                let longest = points.iter().map(|point| point.clip.len()).max();
                (points.len(), longest.unwrap_or(0))
            }
        });
        sizes.fold((0, 0), |(most, longest), (clips, name)| {
            (most.max(clips), longest.max(name))
        })
    }

    /// The index of state `name`.
    fn position(&self, name: &str) -> Option<usize> {
        self.states.iter().position(|state| state.name == name)
    }

    /// Steps `dt` seconds over the animation player's `plays` of a model with `clips`.
    ///
    /// It fires the first transition that holds, then sets the plays for the state, as
    /// [`AnimationStates`] says. Missing names go to `warnings`. Plays that join take names from
    /// `spare`.
    fn step(
        &mut self,
        (clips, plays): (&[Clip], &mut Vec<Play>),
        dt: f32,
        spare: &mut SpareNames,
        warnings: &mut Warnings,
    ) {
        if self.states.is_empty() {
            return;
        }
        let (at, entered) = match self.position(&self.state) {
            Some(at) => match self.fired(at, clips, warnings) {
                Some((to, fade)) => (to, Some(fade)),
                None => (at, None),
            },
            None => {
                if !self.state.is_empty() {
                    let first = &self.states[0].name;
                    warnings.once(
                        codes::ANIMATION_NO_STATE,
                        &self.state,
                        format_args!(
                            "is in state {:?}, which it hasn't: it enters its first, {first:?}",
                            self.state
                        ),
                    );
                }
                (0, Some(0.0))
            }
        };
        if entered.is_some() {
            self.state.clone_from(&self.states[at].name);
            self.time = 0.0;
        }
        self.drive(at, (clips, plays), entered, spare, warnings);
        self.time += dt;
    }

    /// The first transition that holds in state `at`, as the state it enters and its fade's
    /// seconds. The transition's triggers are consumed.
    fn fired(
        &mut self,
        at: usize,
        clips: &[Clip],
        warnings: &mut Warnings,
    ) -> Option<(usize, f32)> {
        let name = &self.states[at].name;
        let mut fired = None;
        for (i, transition) in self.transitions.iter().enumerate() {
            match &transition.from {
                Some(from) if from != name => {
                    if self.position(from).is_none() {
                        warnings.once(
                            codes::ANIMATION_NO_STATE,
                            from,
                            format_args!("has a transition from state {from:?}, which it hasn't"),
                        );
                    }
                    continue;
                }
                None if transition.to == *name => continue,
                Some(_) | None => {}
            }
            let to = &transition.to;
            let Some(to) = self.position(to) else {
                warnings.once(
                    codes::ANIMATION_NO_STATE,
                    to,
                    format_args!(
                        "has a transition to state {to:?}, which it hasn't: it never fires"
                    ),
                );
                continue;
            };
            if (transition.exit_time).is_some_and(|exit| self.played(at, clips) < exit) {
                continue;
            }
            let mut conditions = transition.conditions.iter();
            if conditions.all(|condition| self.holds(condition, warnings)) {
                fired = Some((i, to));
                break;
            }
        }
        let (i, to) = fired?;
        let transition = &self.transitions[i];
        for condition in &transition.conditions {
            let param = (self.params.iter_mut()).find(|param| param.name == condition.param);
            if condition.test == ParamTest::True
                && let Some(AnimationParam {
                    value: ParamValue::Trigger(set),
                    ..
                }) = param
            {
                *set = false;
            }
        }
        Some((to, transition.fade))
    }

    /// Whether `condition` holds. A missing parameter, or one of another kind than the test's, is
    /// warned of, and then the condition doesn't hold.
    fn holds(&self, condition: &ParamCondition, warnings: &mut Warnings) -> bool {
        let name = &condition.param;
        let Some(value) = self.param(name) else {
            warnings.once(
                codes::ANIMATION_NO_PARAM,
                name,
                format_args!("tests parameter {name:?}, which it hasn't: the test doesn't hold"),
            );
            return false;
        };
        match (condition.test, value) {
            (ParamTest::Above(x), ParamValue::Float(value)) => value > x,
            (ParamTest::Below(x), ParamValue::Float(value)) => value < x,
            (ParamTest::True, ParamValue::Bool(set) | ParamValue::Trigger(set)) => set,
            (ParamTest::False, ParamValue::Bool(set) | ParamValue::Trigger(set)) => !set,
            (test, value) => {
                warnings.once(
                    codes::ANIMATION_WRONG_PARAM,
                    name,
                    format_args!(
                        "tests parameter {name:?}, a {}, {}: the test doesn't hold",
                        value.kind(),
                        test.tests()
                    ),
                );
                false
            }
        }
    }

    /// The float parameter `param` a blend blends along. A missing parameter, or one of another
    /// kind, counts as 0. It's warned of if `warnings` is given.
    fn along(&self, param: &str, warnings: Option<&mut Warnings>) -> f32 {
        let held = match self.param(param) {
            Some(ParamValue::Float(x)) => return x,
            held => held,
        };
        match (warnings, held) {
            (Some(warnings), Some(value)) => warnings.once(
                codes::ANIMATION_WRONG_PARAM,
                param,
                format_args!(
                    "blends along parameter {param:?}, a {}, where a blend takes a float: it \
                     blends as at 0",
                    value.kind()
                ),
            ),
            (Some(warnings), None) => warnings.once(
                codes::ANIMATION_NO_PARAM,
                param,
                format_args!(
                    "blends along parameter {param:?}, which it hasn't: it blends as at 0"
                ),
            ),
            (None, _) => {}
        }
        0.0
    }

    /// How much of state `at`'s motion has played, as an exit time measures it. It's infinite for
    /// a motion of no length.
    fn played(&self, at: usize, clips: &[Clip]) -> f32 {
        let state = &self.states[at];
        let length = match &state.motion {
            StateMotion::Clip(clip) => named(clips, clip).map_or(0.0, |clip| clip.duration),
            StateMotion::Blend { param, points } => {
                let between = between(points, self.along(param, None));
                blend_length(points, between, clips)
            }
        };
        if length > 0.0 {
            self.time * state.speed.abs() / length
        } else {
            f32::INFINITY
        }
    }

    /// Sets `plays` for state `at`. `entered` is the fade's seconds if the state was entered this
    /// tick.
    ///
    /// Each play of the state's clips takes its motion's weight, the state's speed and playback,
    /// and a blend's step. It also takes a fade that's done once the state's time passes it. Every
    /// other play goes to weight 0.
    ///
    /// An added play takes the name of a play leaving this tick, as a cut leaves each play. Else
    /// it takes a spare name from `spare`, and allocates only without one. So once the machine
    /// has run, a blend clip coming back from weight 0, or a state fading in, allocates nothing
    /// beyond the plays' room.
    fn drive(
        &self,
        at: usize,
        (clips, plays): (&[Clip], &mut Vec<Play>),
        entered: Option<f32>,
        spare: &mut SpareNames,
        warnings: &mut Warnings,
    ) {
        let state = &self.states[at];
        // Played once, a state's clips start afresh on entry, from their ends if backward.
        let once = state.playback == Playback::Once;
        let fresh = entered.is_some() && once;
        let start = if once && state.speed < 0.0 { 1.0 } else { 0.0 };
        let (count, between, length) = match &state.motion {
            StateMotion::Clip(_) => (1, None, None),
            StateMotion::Blend { param, points } => {
                let between = between(points, self.along(param, Some(&mut *warnings)));
                let length = blend_length(points, between, clips);
                (points.len(), between, Some(length))
            }
        };
        let blended = length.is_some();
        // Each clip's name, its motion's weight, and the clip if the model has it.
        let clip_of = |i: usize| {
            let (name, weight) = match &state.motion {
                StateMotion::Clip(clip) => (clip.as_str(), 1.0),
                StateMotion::Blend { points, .. } => (points[i].clip.as_str(), weight(between, i)),
            };
            (name, weight, named(clips, name))
        };
        for j in 0..plays.len() {
            match entered {
                Some(fade) => {
                    plays[j].target = 0.0;
                    plays[j].fade = fade;
                }
                None => {
                    let name = plays[j].clip.as_str();
                    let last = !plays[j + 1..].iter().any(|later| later.clip == name);
                    let ours =
                        (0..count).any(|i| matches!(clip_of(i), (of, _, Some(_)) if of == name));
                    if !(last && ours) {
                        plays[j].target = 0.0;
                    }
                }
            }
        }
        // Where a blend's clips are, as a fraction of their lengths. It's the heaviest held clip's
        // fraction (the first in blend order among equals), or a clip's start.
        let mut heaviest: Option<(f32, f32)> = None;
        if blended && !fresh {
            for i in 0..count {
                let (name, _, clip) = clip_of(i);
                let (Some(clip), Some(held)) = (clip, last_of(plays, name)) else {
                    continue;
                };
                let play = &plays[held];
                if clip.duration > 0.0 && heaviest.is_none_or(|(weight, _)| play.weight > weight) {
                    heaviest = Some((play.weight, play.time / clip.duration));
                }
            }
        }
        let phase = heaviest.map_or(start, |(_, phase)| phase);
        for i in 0..count {
            let (name, weight, clip) = clip_of(i);
            let Some(clip) = clip else {
                warnings.once(
                    codes::ANIMATION_NO_CLIP,
                    name,
                    format_args!(
                        "plays clip {name:?} in state {:?}, which its model hasn't: it's left out",
                        state.name
                    ),
                );
                continue;
            };
            let speed = match length {
                Some(length) if length > 0.0 => state.speed * clip.duration / length,
                _ => state.speed,
            };
            let time = phase * clip.duration;
            match (!fresh).then(|| last_of(plays, name)).flatten() {
                Some(held) => {
                    let play = &mut plays[held];
                    play.target = weight;
                    // Once the state has lasted its fade, the weight is the target.
                    if entered.is_none() && self.time >= play.fade {
                        play.fade = 0.0;
                    }
                    play.speed = speed;
                    play.playback = state.playback;
                    if blended {
                        play.time = time;
                    }
                }
                None if weight > 0.0 => {
                    let fade = entered.unwrap_or(0.0);
                    let play = Play {
                        clip: String::new(),
                        delay: 0.0,
                        time,
                        speed,
                        playback: state.playback,
                        weight: if fade > 0.0 { 0.0 } else { weight },
                        target: weight,
                        fade,
                    };
                    add(plays, name, play, spare);
                }
                None => {}
            }
        }
    }
}

/// The points `x` falls between, and how far `x` is from the first to the second, 0 to 1.
///
/// The points are the nearest at or below and the nearest at or above (the first, at the same
/// point). At a point, or past every point, it's the nearest point alone, at 0. A NaN value or NaN
/// points give the first point alone.
fn between(points: &[BlendPoint], x: f32) -> Option<(usize, usize, f32)> {
    let (mut below, mut above): (Option<usize>, Option<usize>) = (None, None);
    for (i, point) in points.iter().enumerate() {
        if point.at <= x && below.is_none_or(|below| point.at > points[below].at) {
            below = Some(i);
        }
        if point.at >= x && above.is_none_or(|above| point.at < points[above].at) {
            above = Some(i);
        }
    }
    match (below, above) {
        (Some(below), Some(above)) if points[above].at > points[below].at => {
            let (low, high) = (points[below].at, points[above].at);
            Some((below, above, (x - low) / (high - low)))
        }
        (Some(only), _) | (None, Some(only)) => Some((only, only, 0.0)),
        (None, None) => (!points.is_empty()).then_some((0, 0, 0.0)),
    }
}

/// The weight of blend point `i` where its value falls [`between`] points.
fn weight(between: Option<(usize, usize, f32)>, i: usize) -> f32 {
    match between {
        Some((low, _, t)) if i == low => 1.0 - t,
        Some((_, high, t)) if i == high => t,
        _ => 0.0,
    }
}

/// The length of a blend of `points` whose value falls [`between`] them, in a model with `clips`.
///
/// It's the lengths of the blend's clips of some length, weighted as the blend weights them, over
/// only those clips' weights. So a missing clip, or one of no length, has no share and speeds up
/// no other. It's 0 if no weighted clip has a length.
fn blend_length(
    points: &[BlendPoint],
    between: Option<(usize, usize, f32)>,
    clips: &[Clip],
) -> f32 {
    let (mut weighted, mut total) = (0.0, 0.0);
    for (i, point) in points.iter().enumerate() {
        let weight = weight(between, i);
        let duration = named(clips, &point.clip).map_or(0.0, |clip| clip.duration);
        if weight > 0.0 && duration > 0.0 {
            weighted += weight * duration;
            total += weight;
        }
    }
    if total > 0.0 { weighted / total } else { 0.0 }
}

/// The index of the newest (last) play of clip `name`.
fn last_of(plays: &[Play], name: &str) -> Option<usize> {
    plays.iter().rposition(|play| play.clip == name)
}

/// Whether `play` leaves its animation player at this tick's step, as its fields stand. It leaves
/// if its target is 0 and it has no weight or no fade.
fn leaves(play: &Play) -> bool {
    let kept = play.target > 0.0 || (play.fade > 0.0 && play.weight > 0.0);
    !kept
}

/// Adds `play`, as a play of clip `name`, after `plays`.
///
/// It reuses the name's allocation of a play that leaves this tick, if any. That play is at weight
/// 0 and can't show, so sampling goes as if the new play were added after them all. Else it takes
/// a name from `spare`.
fn add(plays: &mut Vec<Play>, name: &str, play: Play, spare: &mut SpareNames) {
    let clip = match plays.iter().position(leaves) {
        Some(at) => {
            let mut clip = plays.remove(at).clip;
            clip.clear();
            clip.push_str(name);
            clip
        }
        None => spare.named(name),
    };
    plays.push(Play { clip, ..play });
}

/// Warns of a machine's missing names, once per world. It holds the world, which keeps what it
/// warned of, and the machine's entity.
struct Warnings<'w> {
    world: &'w mut World,
    id: EntityId,
}

/// What a world's machines have been warned of, by entity ID, code and name.
///
/// Each warning goes out once rather than every tick. The entries are as few as a world's
/// machines' mistakes, so they are searched in turn. Snapshots copy it, so a restored world warns
/// like the original would.
#[derive(Clone, Debug, Default)]
struct Warned(Vec<(EntityId, Code, String)>);

impl Warnings<'_> {
    /// Warns with `code` that the machine `what`, about `name`, unless it has before.
    fn once(&mut self, code: Code, name: &str, what: fmt::Arguments<'_>) {
        let id = self.id;
        if self.world.resource::<Warned>().is_none() {
            self.world.insert_resource(Warned::default());
        }
        let Some(Warned(warned)) = self.world.resource_mut::<Warned>() else {
            return;
        };
        let before = |&(of, warned, ref about): &(EntityId, Code, String)| {
            of == id && warned == code && about == name
        };
        if warned.iter().any(before) {
            return;
        }
        warned.push((id, code, name.to_owned()));
        let code = code.as_str();
        tracing::warn!(code, entity = %id, name, "Entity {id}'s state machine {what}");
    }
}

/// Steps each state machine of a model's root one [`Tick::DT`] in query order, giving each root an
/// animation player if it has none.
///
/// Plays that join take names from `spare`.
pub(super) fn step(world: &mut World, spare: &mut SpareNames) {
    let dt = Tick::DT.as_secs_f32();
    let mut roots = world.take_list();
    let machines = world.query::<(Entity, &AnimationStates, &ModelRoot)>();
    roots.extend(machines.map(|(root, _, _)| root));
    for &root in &roots {
        let (Some(&ModelRoot(model)), Some(id)) = (world.get::<ModelRoot>(root), world.id(root))
        else {
            continue;
        };
        let Some(clips) = world
            .assets()
            .nodes(model)
            .map(|nodes| Arc::clone(&nodes.clips))
        else {
            continue;
        };
        if world.get::<AnimationPlayer>(root).is_none()
            && world.insert(root, AnimationPlayer::default()).is_err()
        {
            continue;
        }
        // The machine is taken out while it steps, then put back, like the animation player's
        // plays.
        let machine = world.get_mut::<AnimationStates>(root);
        let mut machine = mem::take(machine.expect("listed with one"));
        let AnimationPlayer(plays) = world.get_mut::<AnimationPlayer>(root).expect("given one");
        let mut plays = mem::take(plays);
        let warnings = &mut Warnings { world, id };
        machine.step((&clips, &mut plays), dt, spare, warnings);
        let (most, longest) = machine.clips();
        spare.need(most, longest, plays.len());
        world.get_mut::<AnimationPlayer>(root).expect("given one").0 = plays;
        *world
            .get_mut::<AnimationStates>(root)
            .expect("listed with one") = machine;
    }
    world.keep_list(roots);
}

/// [`WorldAnimation::set_param`](super::WorldAnimation::set_param)'s body.
pub(super) fn set_param(
    world: &mut World,
    entity: Entity,
    name: &str,
    value: impl Into<ParamValue>,
) -> Result<()> {
    let Some(id) = world.id(entity) else {
        return Err(Error::new(
            gg_world::codes::ECS_NO_ENTITY,
            "the entity isn't in the world: it was despawned, or is another world's",
        ));
    };
    let Some(machine) = world.get_mut::<AnimationStates>(entity) else {
        let about = About::default()
            .entity(id.get())
            .component("AnimationStates");
        return Err(Error::new(
            gg_world::codes::REFLECT_MISSING_COMPONENT,
            format!("entity {id} has no `AnimationStates`, whose parameters it would set"),
        )
        .with_about(about));
    };
    machine.set_param(name, value).map_err(|error| {
        let message = format!("entity {id}: {error}");
        error.with_message(message)
    })
}
