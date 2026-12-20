//! Animation players: a model's clips played on its parts, sampled, blended and cross-faded at the
//! ticks.

use std::mem;
use std::sync::Arc;

use gg_core::math::{Quat, Vec4};
use gg_core::{Error, Result};
use gg_diag::About;

use super::Playback;
use super::skeleton::{Clip, Path};
use crate::codes;
use crate::models::ModelNodes;
use crate::{AnimationStates, Component, Entity, ModelRoot, Reflect, Tick, Transform, World};

/// What a model's root plays on its parts: clips of its model, each at a weight.
///
/// Plays that move the same part blend by [`weight`](Play::weight), so a walk and a run make a jog.
/// They cross-fade as their weights ease ([`World::play`](crate::WorldAnimation::play)). A part no
/// play moves keeps its transform, as spawned or set by code. A part whose node has a skin's joints
/// moves the skinned mesh's vertices with it. An entity without a [`ModelRoot`] plays nothing.
#[derive(Debug, Default, PartialEq, Component)]
pub struct AnimationPlayer(pub Vec<Play>);

/// Copies play into play, so a copy of the world reuses the clips' names' memory.
impl Clone for AnimationPlayer {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    fn clone_from(&mut self, source: &Self) {
        self.0.clone_from(&source.0);
    }
}

/// What an [`AnimationPlayer`] without plays adds to the world's measure at most
/// ([`World::measure`]): its row and its list's length.
pub const PLAYER_BYTES: u64 = 64;

/// What a [`Play`] adds to the world's measure at most, beside its clip's name: its fields, as its
/// digest writes them.
pub const PLAY_BYTES: u64 = 96;

/// A clip an [`AnimationPlayer`] plays.
#[derive(Debug, PartialEq, Reflect)]
pub struct Play {
    /// The clip's name among its model's clips. It's the glTF animation's name, or for an
    /// animation without one, its index as text, such as `"0"`.
    pub clip: String,
    /// Seconds still to wait at the start before it plays. Each tick takes from it until 0, and
    /// the tick that ends the wait plays what it has left over. The weight eases meanwhile.
    #[reflect(min = 0.0)]
    pub delay: f32,
    /// Seconds played, into the clip. Each tick advances it by `speed`. Looping wraps it within a
    /// round, and playing once stops it at either end.
    #[reflect(min = 0.0)]
    pub time: f32,
    /// Playback rate: 1 as the clip goes, 2 twice as fast, backward below 0.
    #[reflect(default = 1.0)]
    pub speed: f32,
    /// Plays once and holds the last pose, loops, or goes back and forth.
    #[reflect(default = Playback::Loop)]
    pub playback: Playback,
    /// The play's share of the pose of each part it moves, among the plays that move that part.
    /// Two plays at 1 and 3 give a quarter and three quarters.
    #[reflect(min = 0.0, default = 1.0)]
    pub weight: f32,
    /// The weight it eases to, at a steady rate set by `fade`. A play that has eased to 0 leaves
    /// the animation player.
    #[reflect(min = 0.0, default = 1.0)]
    pub target: f32,
    /// Seconds its weight takes to ease from 0 to 1, or back. At 0 it's at `target` at once.
    #[reflect(min = 0.0)]
    pub fade: f32,
}

/// Copies the clip's name into the memory it holds.
impl Clone for Play {
    fn clone(&self) -> Self {
        Self {
            clip: self.clip.clone(),
            ..*self
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            clip,
            delay,
            time,
            speed,
            playback,
            weight,
            target,
            fade,
        } = source;
        self.clip.clone_from(clip);
        (self.delay, self.time, self.speed) = (*delay, *time, *speed);
        self.playback = *playback;
        (self.weight, self.target, self.fade) = (*weight, *target, *fade);
    }
}

impl Play {
    /// A play of `clip` from its start, at its speed, looping, at weight 1.
    pub fn new(clip: &str) -> Self {
        Self {
            clip: clip.to_owned(),
            delay: 0.0,
            time: 0.0,
            speed: 1.0,
            playback: Playback::Loop,
            weight: 1.0,
            target: 1.0,
            fade: 0.0,
        }
    }

    /// Takes `dt` seconds from its delay, then advances its time by the rest through a clip of
    /// `duration`. Eases its weight toward its target by all of `dt`.
    fn advance(&mut self, duration: f32, dt: f32) {
        let played = super::waited(&mut self.delay, dt);
        if self.speed.is_finite() {
            self.time += self.speed * played;
        }
        if duration.is_nan() || duration <= 0.0 {
            self.time = 0.0;
        } else {
            match self.playback {
                Playback::Once => self.time = self.time.clamp(0.0, duration),
                Playback::Loop if self.time >= duration || self.speed < 0.0 => {
                    self.time = self.time.rem_euclid(duration);
                }
                Playback::PingPong if self.time >= 2.0 * duration || self.speed < 0.0 => {
                    self.time = self.time.rem_euclid(2.0 * duration);
                }
                Playback::Loop | Playback::PingPong => {}
            }
        }
        if !self.time.is_finite() {
            self.time = 0.0;
        }
        let target = if self.target.is_finite() {
            self.target.max(0.0)
        } else {
            0.0
        };
        self.weight = if self.fade > 0.0 && self.weight.is_finite() {
            let step = dt / self.fade;
            if self.weight < target {
                (self.weight + step).min(target)
            } else {
                (self.weight - step).max(target)
            }
        } else {
            target
        };
    }

    /// The play's place in a clip of `duration` seconds. It counts back from the end on a
    /// ping-pong's way back.
    fn clip_time(&self, duration: f32) -> f32 {
        let time = self.time.max(0.0);
        match self.playback {
            Playback::PingPong if time > duration => 2.0 * duration - time,
            _ => time.min(duration),
        }
    }
}

/// Names for the plays state machines add, kept between ticks so adding a play allocates none.
///
/// So a blend's clip coming back from weight 0, or a state fading in, allocates no name once the
/// machines have run a tick. It's a [`Resource`](crate::Resource) that
/// [`step_animation`](super::step_animation) keeps.
///
/// - Each machine needs names for twice the clips of its largest state (those of the state it's in,
///   and of one it fades from), or for the most plays one machine has held, whichever is more. So
///   a machine fading through three states at once allocates only the first time any does.
/// - Names and machines' plays together are kept to that many.
/// - A machine's plays that leave give their names back. Other plays' names are dropped.
/// - Spares are made as long as the machines' longest clip name, so any name fits.
///
/// What it holds changes nothing played, so a copy starts without any and a restore keeps its own.
#[derive(Debug, Default)]
pub(super) struct SpareNames {
    names: Vec<String>,
    /// The names the machines need, and their longest clip name's bytes, as last stepped.
    need: usize,
    longest: usize,
    /// The most plays one machine has held once it stepped. It never shrinks.
    most: usize,
    /// A root's shown plays as [`step`] blends them: each clip's index, weight and place in the
    /// clip. Kept so a tick allocates nothing.
    shown: Vec<(u32, f32, f32)>,
}

impl Clone for SpareNames {
    fn clone(&self) -> Self {
        Self::default()
    }

    fn clone_from(&mut self, _: &Self) {}
}

impl SpareNames {
    /// Counts a machine whose largest state has `clips` clips, whose longest clip name is `longest`
    /// bytes, and that holds `held` plays once it stepped.
    ///
    /// The plays held then are the most names it has in use at once in the tick, because plays
    /// that leave give theirs back only after.
    pub(super) fn need(&mut self, clips: usize, longest: usize, held: usize) {
        self.most = self.most.max(held);
        self.need += (2 * clips).max(self.most);
        self.longest = self.longest.max(longest);
    }

    /// A string holding `name`: a spare with room for it, else any spare, else a new one.
    pub(super) fn named(&mut self, name: &str) -> String {
        let roomy = self
            .names
            .iter()
            .rposition(|spare| spare.capacity() >= name.len());
        let at = roomy.or_else(|| self.names.len().checked_sub(1));
        let mut spare = at.map_or_else(
            || String::with_capacity(self.longest.max(name.len())),
            |at| self.names.swap_remove(at),
        );
        spare.clear();
        spare.push_str(name);
        spare
    }

    /// Keeps as many spares as the machines need beyond the `held` plays they hold, with room for
    /// as many as they need. Then counts the machines afresh.
    fn settle(&mut self, held: usize) {
        let wanted = self.need.saturating_sub(held);
        self.names.truncate(wanted);
        self.names
            .reserve(self.need.saturating_sub(self.names.len()));
        while self.names.len() < wanted {
            self.names.push(String::with_capacity(self.longest));
        }
        (self.need, self.longest) = (0, 0);
    }
}

/// The first clip named `name`.
pub(super) fn named<'c>(clips: &'c [Clip], name: &str) -> Option<&'c Clip> {
    clips.iter().find(|clip| clip.name == name)
}

/// Steps each animation player one [`Tick::DT`].
///
/// Each play advances and eases its weight. A play of a clip its model lacks leaves with a warning
/// (`animation.no_clip`). A play eased to 0 leaves too.
///
/// Then each part a play moves takes the plays' poses blended by weight. Translation or scale is
/// their weighted mean. Rotation is their normalized sum, each the same way round as the first.
/// A part is written only where it changed. Its node comes from the world's slot-indexed
/// [`ModelNodes`] cache (invalidated by [`World::version`]), so steady ticks allocate nothing and
/// share resolutions with skinning. A state machine's plays that leave give their names to `spare`.
///
/// Each play's clip is found by name once a tick, and each channel by part and path in log time
/// ([`Clip::moving`]). So a root costs channels times plays, not channels squared.
pub(super) fn step(world: &mut World, spare: &mut SpareNames) {
    let dt = Tick::DT.as_secs_f32();
    // The plays state machines' players hold after the step.
    let mut held = 0;
    let mut roots = world.take_list();
    roots
        .extend((world.query::<(Entity, &AnimationPlayer, &ModelRoot)>()).map(|(root, _, _)| root));
    if roots.is_empty() {
        world.keep_list(roots);
        spare.settle(held);
        return;
    }
    if world.resource::<ModelNodes>().is_none() {
        world.insert_resource(ModelNodes::default());
    }
    world.resource_scope::<ModelNodes, _>(|world, model_nodes| {
        let cache = model_nodes.get_mut();
        cache.sync(world.version());
        for &root in &roots {
            let (Some(&ModelRoot(model)), Some(id)) =
                (world.get::<ModelRoot>(root), world.id(root))
            else {
                continue;
            };
            let Some((clips, parts_len)) = world
                .assets()
                .nodes(model)
                .map(|nodes| (Arc::clone(&nodes.clips), nodes.parts.len()))
            else {
                continue;
            };
            let mut plays = match world.get_mut::<AnimationPlayer>(root) {
                Some(player) => mem::take(&mut player.0),
                None => continue,
            };
            let machine = world.get::<AnimationStates>(root).is_some();
            plays.retain_mut(|play| match named(&clips, &play.clip) {
                Some(clip) => {
                    play.advance(clip.duration, dt);
                    let stays = play.weight > 0.0 || play.target > 0.0;
                    if !stays && machine {
                        spare.names.push(mem::take(&mut play.clip));
                    }
                    stays
                }
                None => {
                    tracing::warn!(
                        code = codes::ANIMATION_NO_CLIP.as_str(),
                        entity = %id,
                        clip = play.clip,
                        "Entity {id}'s animation player plays clip {:?}, which its model hasn't: it's left \
                         out",
                        play.clip
                    );
                    false
                }
            });
            if machine {
                held += plays.len();
            }
            // The shown plays' clips, weights and places in their clips, each clip found once.
            let shown = &mut spare.shown;
            shown.clear();
            shown.extend((plays.iter()).filter(|play| play.weight > 0.0).map(|play| {
                let at = (clips.iter()).position(|clip| clip.name == play.clip);
                let at = at.expect("kept for its clip");
                (at as u32, play.weight, play.clip_time(clips[at].duration))
            }));
            let shown = &spare.shown;
            if !shown.is_empty() {
                let resolved = cache.resolve(world, root, id, model, parts_len);
                for (i, &(clip, _, _)) in shown.iter().enumerate() {
                    for channel in &clips[clip as usize].channels {
                        let (part, path) = (channel.part, channel.path);
                        // The part is blended at the first play that moves it.
                        let earlier = &shown[..i];
                        let moves = |&(clip, _, _): &(u32, f32, f32)| {
                            clips[clip as usize].moving(part, path).is_some()
                        };
                        if earlier.iter().any(moves) {
                            continue;
                        }
                        let value = blend(&clips, &shown[i..], part, path);
                        let Some(node) = resolved.get(part as usize).copied().flatten() else {
                            continue;
                        };
                        let Some(&transform) = world.get::<Transform>(node) else {
                            continue;
                        };
                        let mut posed = transform;
                        channel.apply(&mut posed, value);
                        if posed != transform
                            && let Some(placed) = world.get_mut::<Transform>(node)
                        {
                            *placed = posed;
                        }
                    }
                }
            }
            if let Some(player) = world.get_mut::<AnimationPlayer>(root) {
                player.0 = plays;
            }
        }
    });
    world.keep_list(roots);
    spare.settle(held);
}

/// The pose of `part`'s `path`, blended by weight from the `plays` whose clips move it.
///
/// Each play is its clip's index in `clips`, its weight and its place in the clip. [`step`] says
/// how. A lone play's sample is used as it is.
fn blend(clips: &[Clip], plays: &[(u32, f32, f32)], part: u32, path: Path) -> Vec4 {
    let mut first: Option<Vec4> = None;
    let (mut sum, mut total, mut count) = (Vec4::ZERO, 0.0, 0);
    for &(clip, weight, time) in plays {
        let Some(channel) = clips[clip as usize].moving(part, path) else {
            continue;
        };
        let mut value = channel.sample(time);
        let first = *first.get_or_insert(value);
        if path == Path::Rotation && first.dot(value) < 0.0 {
            value = -value;
        }
        sum += value * weight;
        total += weight;
        count += 1;
    }
    let first = first.expect("the first play moves it");
    match (count, path) {
        (1, _) => first,
        (_, Path::Rotation) => {
            let unit = sum.try_normalize();
            Vec4::from(unit.map_or(Quat::IDENTITY, Quat::from_vec4))
        }
        _ => sum / total,
    }
}

/// [`WorldAnimation::play`](super::WorldAnimation::play)'s body.
pub(super) fn play(world: &mut World, entity: Entity, clip: &str, fade: f32) -> Result<()> {
    if fade.is_nan() || fade < 0.0 {
        return Err(Error::new(
            gg_world::codes::REFLECT_OUT_OF_RANGE,
            format!("a fade of {fade} seconds, where a fade is 0 or more"),
        ));
    }
    let model = world
        .get::<ModelRoot>(entity)
        .map(|&ModelRoot(model)| model);
    let clips = model.and_then(|model| world.assets().nodes(model));
    let clips = clips.map(|nodes| Arc::clone(&nodes.clips));
    if !clips
        .as_ref()
        .is_some_and(|clips| named(clips, clip).is_some())
    {
        let names: Vec<&str> = (clips.iter().flat_map(|clips| clips.iter()))
            .map(|clip| clip.name.as_str())
            .collect();
        let about =
            (world.id(entity)).map_or_else(About::default, |id| About::default().entity(id.get()));
        let id = world
            .id(entity)
            .map_or_else(|| "that's gone".to_owned(), |id| id.to_string());
        // A clip a script names shows by its first bytes.
        let clip = crate::reflect::shown(clip);
        return Err(Error::new(
            codes::ANIMATION_NO_CLIP,
            format!("entity {id} has no clip {clip:?} to play: its model's clips are {names:?}"),
        )
        .with_about(about));
    }
    if world.get::<AnimationPlayer>(entity).is_none() {
        world.insert(entity, AnimationPlayer::default())?;
    }
    let player = world.get_mut::<AnimationPlayer>(entity).expect("given one");
    for play in player.0.iter_mut().filter(|play| play.clip != clip) {
        play.target = 0.0;
        play.fade = fade;
    }
    match player.0.iter_mut().find(|play| play.clip == clip) {
        Some(play) => {
            play.target = 1.0;
            play.fade = fade;
        }
        None => player.0.push(Play {
            weight: if fade > 0.0 { 0.0 } else { 1.0 },
            fade,
            ..Play::new(clip)
        }),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeleton::{Channel, Interpolation};

    fn rotation_clip(name: &str, quat: [f32; 4]) -> Clip {
        Clip::new(
            name.to_owned(),
            1.0,
            vec![Channel {
                part: 0,
                path: Path::Rotation,
                interpolation: Interpolation::Step,
                times: vec![0.0],
                values: quat.to_vec(),
            }],
        )
    }

    /// Blending rotations whose weighted sum has zero or underflowing length falls back to
    /// identity without panicking or producing NaNs.
    #[test]
    fn rotation_blend_with_zero_sum_falls_back_to_identity() {
        let clips = [
            rotation_clip("a", [0.0, 0.0, 0.0, 0.0]),
            rotation_clip("b", [0.0, 0.0, 0.0, 0.0]),
        ];
        let blended = blend(&clips, &[(0, 1.0, 0.0), (1, 1.0, 0.0)], 0, Path::Rotation);
        assert_eq!(blended, Vec4::from(Quat::IDENTITY));

        // Orthogonal antipodal pair cancelling to zero alongside a tiny-weight first clip.
        let cancelling = [
            rotation_clip("first", [0.0, 0.0, 0.0, 1.0]),
            rotation_clip("pos", [1.0, 0.0, 0.0, 0.0]),
            rotation_clip("neg", [-1.0, 0.0, 0.0, 0.0]),
        ];
        let blended = blend(
            &cancelling,
            &[(0, 1.0e-40, 0.0), (1, 1.0, 0.0), (2, 1.0, 0.0)],
            0,
            Path::Rotation,
        );
        assert_eq!(blended, Vec4::from(Quat::IDENTITY));
    }
}
