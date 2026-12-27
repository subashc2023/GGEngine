//! Bones, poses and clips.
//!
//! Turns and moves are along the model's own axes, never a bone's: a leg of a model facing its
//! front swings about x. A bone may instead point a way, or a limb reach for a point, as a foot does
//! for the ground, and its two bones bend to it. So one clip fits bodies of any proportions.
//!
//! A loose bone, such as a cape's or a tail's, takes no poses. It swings after what holds it, as a
//! clip is sampled.

use std::sync::Arc;

use gg_core::math::{Affine3A, EulerRot, Mat3, Quat, Vec3, to_radians};

use crate::shape::other_side;

/// How many times a second clips are sampled.
pub const RATE: f32 = 30.0;

/// A model's bones as its file names them, in any order.
#[derive(Clone, Debug, Default)]
pub struct Rig {
    pub bones: Vec<Named>,
}

/// A bone as a file names it.
#[derive(Clone, Debug, PartialEq)]
pub struct Named {
    pub name: Arc<str>,
    /// Where it starts and ends.
    pub ends: [Vec3; 2],
    pub parent: Option<Arc<str>>,
    /// How loosely it hangs from its parent, from 0, stiff, to 1, limp.
    pub loose: f32,
    pub shows: Shows,
}

/// The clips that show what a bone and those it holds move, such as a tool in its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Shows {
    #[default]
    Always,
    /// In these, and not at rest.
    Only(Vec<Arc<str>>),
    /// At rest and in all but these.
    Without(Vec<Arc<str>>),
}

impl Shows {
    /// Whether it shows in `clip`, or at rest.
    fn within(&self, clip: Option<&str>) -> bool {
        let named = |names: &[Arc<str>]| names.iter().any(|name| clip == Some(name));
        match self {
            Self::Always => true,
            Self::Only(names) => named(names),
            Self::Without(names) => !named(names),
        }
    }
}

/// The size of a bone that doesn't show: too small to see, though not nothing, which has no inverse.
const GONE: f32 = 1e-3;

/// A bone at rest, its parent before it.
#[derive(Clone, Debug, PartialEq)]
pub struct Bone {
    pub name: Arc<str>,
    pub parent: Option<usize>,
    /// Where it starts, which it turns about, and where it ends.
    pub ends: [Vec3; 2],
    /// Its turn in the model's space, its own y along it.
    pub turn: Quat,
    /// As [`Named::loose`].
    pub loose: f32,
    pub shows: Shows,
}

impl Bone {
    /// Its size in its parent as nothing plays.
    pub fn size(&self) -> f32 {
        if self.shows.within(None) { 1.0 } else { GONE }
    }
}

/// Whether each of `bones` shows in every clip and at rest, with all that hold it, and whether it
/// shows at rest.
pub(crate) fn shown(bones: &[Bone]) -> Vec<[bool; 2]> {
    let mut shown: Vec<[bool; 2]> = Vec::with_capacity(bones.len());
    for bone in bones {
        let [always, rests] = bone.parent.map_or([true; 2], |parent| shown[parent]);
        shown.push([
            always && bone.shows == Shows::Always,
            rests && bone.shows.within(None),
        ]);
    }
    shown
}

/// How a bone stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    /// Degrees about the model's x, then y, then z, from its parent.
    pub turn: Vec3,
    /// Degrees about its own length, before its other turns.
    pub roll: f32,
    /// The way it points in the model, whatever its parent does.
    pub aim: Option<Vec3>,
    /// Metres along the model's axes, from its parent.
    pub shift: Vec3,
    /// Lengthens it, and thins it to keep its volume.
    pub stretch: f32,
    /// Sizes it. Near 0 hides what it moves.
    pub scale: f32,
    /// Where in the model its end goes: it and its parent bend to put it there. What hangs from it,
    /// such as a foot, then turns from the model's axes, not from its own.
    pub to: Option<Vec3>,
    /// The way the joint between them points as they bend. Without one, as at rest, or to the
    /// model's front if they're straight.
    pub bend: Option<Vec3>,
}

impl Default for Pose {
    fn default() -> Self {
        Self {
            turn: Vec3::ZERO,
            roll: 0.0,
            aim: None,
            shift: Vec3::ZERO,
            stretch: 1.0,
            scale: 1.0,
            to: None,
            bend: None,
        }
    }
}

/// How bones stand at a time in a clip, from 0 to 1 through it.
#[derive(Clone, Debug, Default)]
pub struct Key {
    pub when: f32,
    pub poses: Vec<(Arc<str>, Pose)>,
}

/// A movement: how bones stand at a few times, and what goes between.
#[derive(Clone, Debug)]
pub struct Clip {
    pub name: String,
    pub seconds: f32,
    pub keys: Vec<Key>,
    /// Whether it ends on its first pose, to go round.
    pub loops: bool,
    /// Whether it slows into poses, or goes at one speed between them.
    pub eases: bool,
    /// Whether its second half is its first with left and right changed over, as a walk's is.
    pub mirrored: bool,
    /// Metres a second the model goes forward at as it plays, in place, so that a foot on the ground
    /// goes back as fast. Loose bones trail by it.
    pub speed: f32,
    /// Whether the whole model is raised wherever a bone would go under the ground, as it falls or
    /// rolls over.
    pub grounded: bool,
}

impl Default for Clip {
    fn default() -> Self {
        Self {
            name: String::new(),
            seconds: 1.0,
            keys: Vec::new(),
            loops: true,
            eases: true,
            mirrored: false,
            speed: 0.0,
            grounded: false,
        }
    }
}

/// A clip sampled: every bone's place in its parent at each time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub name: String,
    /// As [`Clip::loops`].
    pub loops: bool,
    /// As [`Clip::speed`].
    pub speed: f32,
    pub times: Vec<f32>,
    /// By bone, then time: its place in its parent's space, its turn and its size.
    pub bones: Vec<Vec<(Vec3, Quat, Vec3)>>,
}

impl Rig {
    /// The bones, each after its parent.
    ///
    /// # Errors
    ///
    /// - Two of one name, one without length, one whose parent isn't there, or parents that go
    ///   round.
    pub(crate) fn bones(&self) -> Result<Vec<Bone>, String> {
        let mut found: Vec<Bone> = Vec::with_capacity(self.bones.len());
        let mut left: Vec<_> = self.bones.iter().collect();
        left.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(pair) = left.windows(2).find(|pair| pair[0].name == pair[1].name) {
            return Err(format!("two bones are named \"{}\"", pair[0].name));
        }
        while !left.is_empty() {
            let before = left.len();
            let mut waiting = Vec::new();
            for bone in left {
                let Named {
                    name,
                    ends,
                    parent,
                    loose,
                    shows,
                } = bone;
                let along = ends[1] - ends[0];
                if along.is_nan() || along.length() < 1e-4 {
                    return Err(format!(
                        "bone \"{name}\" has no length: its ends are one place"
                    ));
                }
                let parent = match parent {
                    Some(parent) => {
                        if !self.bones.iter().any(|bone| bone.name == *parent) {
                            return Err(format!(
                                "bone \"{name}\"'s parent \"{parent}\" isn't there"
                            ));
                        }
                        let Some(at) = found.iter().position(|bone| bone.name == *parent) else {
                            waiting.push(bone);
                            continue;
                        };
                        Some(at)
                    }
                    None => None,
                };
                found.push(Bone {
                    name: name.clone(),
                    parent,
                    ends: *ends,
                    turn: Quat::from_rotation_arc(Vec3::Y, along.normalize()),
                    loose: loose.clamp(0.0, 1.0),
                    shows: shows.clone(),
                });
            }
            left = waiting;
            if left.len() == before {
                return Err(format!(
                    "bone \"{}\"'s parents go round in a circle",
                    left[0].name
                ));
            }
        }
        if found.len() > usize::from(u16::MAX) {
            return Err("a model has at most 65,535 bones".to_owned());
        }
        Ok(found)
    }
}

impl Pose {
    /// The pose of the bone across from this one's.
    fn mirrored(self) -> Self {
        let across = |v: Vec3| Vec3::new(-v.x, v.y, v.z);
        Self {
            turn: Vec3::new(self.turn.x, -self.turn.y, -self.turn.z),
            roll: -self.roll,
            aim: self.aim.map(across),
            shift: across(self.shift),
            to: self.to.map(across),
            bend: self.bend.map(across),
            ..self
        }
    }
}

/// What a bone does through a clip, a run of keys for each part of its pose.
#[derive(Default)]
struct Moves {
    turn: Vec<(f32, Vec3)>,
    /// Its roll, in x.
    roll: Vec<(f32, Vec3)>,
    aim: Vec<(f32, Vec3)>,
    shift: Vec<(f32, Vec3)>,
    /// Stretch, then scale.
    size: Vec<(f32, Vec3)>,
    to: Vec<(f32, Vec3)>,
    bend: Option<Vec3>,
}

impl Clip {
    /// Every bone's place at each time.
    pub(crate) fn sample(&self, bones: &[Bone]) -> Result<Track, String> {
        let name = &self.name;
        if bones.is_empty() {
            return Err(format!(
                "clip \"{name}\" moves bones, but the model has none"
            ));
        }
        if !(self.seconds > 0.0 && self.seconds <= 120.0) {
            let long = self.seconds;
            return Err(format!(
                "clip \"{name}\" lasts over 0 and up to 120 seconds, not {long}"
            ));
        }
        let mut keys = self.keys.clone();
        keys.sort_by(|a, b| a.when.total_cmp(&b.when));
        let Some(last) = keys.last() else {
            return Err(format!("clip \"{name}\" has no poses"));
        };
        let most = if self.mirrored { 0.5 } else { 1.0 };
        if !(keys[0].when >= 0.0 && last.when <= most) || (self.mirrored && last.when == most) {
            return Err(format!(
                "clip \"{name}\"'s poses are from 0 to {most} through it{}",
                if self.mirrored {
                    ", whose second half is the first mirrored"
                } else {
                    ""
                }
            ));
        }
        if self.mirrored {
            let across: Vec<Key> = (keys.iter())
                .map(|key| Key {
                    when: key.when + 0.5,
                    poses: (key.poses.iter())
                        .map(|(name, pose)| (other_side(name), pose.mirrored()))
                        .collect(),
                })
                .collect();
            keys.extend(across);
        }
        let mut moves: Vec<Moves> = bones.iter().map(|_| Moves::default()).collect();
        for key in &keys {
            for (bone, pose) in &key.poses {
                let Some(at) = bones.iter().position(|known| known.name == *bone) else {
                    let known: Vec<&str> = bones.iter().map(|bone| &*bone.name).collect();
                    let known = known.join(", ");
                    return Err(format!(
                        "clip \"{name}\" poses \"{bone}\", which isn't a bone: it has {known}"
                    ));
                };
                let of = &mut moves[at];
                of.turn.push((key.when, pose.turn));
                of.roll.push((key.when, Vec3::X * pose.roll));
                of.aim.extend(pose.aim.map(|aim| (key.when, aim)));
                of.shift.push((key.when, pose.shift));
                let size = Vec3::new(pose.stretch.max(1e-2), pose.scale.max(GONE), 0.0);
                of.size.push((key.when, size));
                if let Some(to) = pose.to {
                    if bones[at].parent.is_none() {
                        return Err(format!(
                            "clip \"{name}\" has \"{bone}\" reach, which takes a parent to bend with"
                        ));
                    }
                    of.to.push((key.when, to));
                }
                of.bend = of.bend.or(pose.bend);
            }
        }
        // Whole frames, so a loop's last sample is its first pose.
        let frames = (self.seconds * RATE).round().max(1.0) as u32;
        let mut track = Track {
            name: name.clone(),
            loops: self.loops,
            speed: self.speed,
            times: (0..=frames).map(|frame| frame as f32 / RATE).collect(),
            bones: vec![Vec::with_capacity(frames as usize + 1); bones.len()],
        };
        let mut tips = vec![None; bones.len()];
        let mut stand =
            |frame: u32| self.stand(bones, &moves, frame as f32 / frames as f32, &mut tips);
        if self.loops && bones.iter().any(|bone| bone.loose > 0.0) {
            // Rounds until what's loose swings the same in each.
            let rounds = (SETTLED * RATE / frames as f32).ceil() as u32;
            for _ in 0..rounds {
                (0..frames).for_each(|frame| drop(stand(frame)));
            }
        }
        for frame in 0..=frames {
            for (held, place) in track.bones.iter_mut().zip(stand(frame)) {
                held.push(place);
            }
        }
        if self.loops {
            for (held, bone) in track.bones.iter_mut().zip(bones) {
                if bone.loose > 0.0 {
                    held[frames as usize] = held[0];
                }
            }
        }
        Ok(track)
    }

    /// Each bone's place in its parent at `when`, a frame after `tips`, where the loose bones' ends
    /// were.
    fn stand(
        &self,
        bones: &[Bone],
        moves: &[Moves],
        when: f32,
        tips: &mut [Option<Tip>],
    ) -> Vec<(Vec3, Quat, Vec3)> {
        let value = |keys: &[(f32, Vec3)], rest: Vec3| match keys {
            [] => rest,
            keys => between(keys, when, self.loops, self.eases),
        };
        // In the model's space, each bone's place whole and its turn alone.
        let mut whole: Vec<Affine3A> = Vec::with_capacity(bones.len());
        let mut turns: Vec<Quat> = Vec::with_capacity(bones.len());
        let mut places = Vec::with_capacity(bones.len());
        let reaches = |at: usize| !moves[at].to.is_empty();
        for (at, bone) in bones.iter().enumerate() {
            let of = &moves[at];
            let (above, turned, rest, from) = match bone.parent {
                Some(parent) => {
                    let to = &bones[parent];
                    (whole[parent], turns[parent], to.turn, to.ends[0])
                }
                None => (
                    Affine3A::IDENTITY,
                    Quat::IDENTITY,
                    Quat::IDENTITY,
                    Vec3::ZERO,
                ),
            };
            let shift = value(&of.shift, Vec3::ZERO);
            let place = rest.inverse() * (bone.ends[0] - from + shift);
            let head = above.transform_point3(place);
            let own = value(&of.turn, Vec3::ZERO);
            let along = bone.turn * Vec3::Y;
            let own = Quat::from_euler(
                EulerRot::ZYX,
                to_radians(own.z),
                to_radians(own.y),
                to_radians(own.x),
            ) * Quat::from_axis_angle(along, to_radians(value(&of.roll, Vec3::ZERO).x));
            // Its turn in the model: a limb's that reaches, one hung from such a limb, or its own
            // from its parent's.
            let limb = (at + 1..bones.len())
                .find(|&child| bones[child].parent == Some(at) && reaches(child));
            let turn = if let Some(child) = limb {
                let to = value(&moves[child].to, Vec3::ZERO);
                let held = turned * rest.inverse();
                bend(bone, &bones[child], head, to, moves[child].bend, held).0
            } else if reaches(at)
                && let Some(parent) = bone.parent
            {
                let to = value(&of.to, Vec3::ZERO);
                let above = bones[parent].parent;
                let held = above.map_or(Quat::IDENTITY, |above| {
                    turns[above] * bones[above].turn.inverse()
                });
                let start = whole[parent].translation.into();
                bend(&bones[parent], bone, start, to, of.bend, held).1
            } else {
                let held = match bone.parent.is_some_and(reaches) {
                    true => own * bone.turn,
                    false => turned * rest.inverse() * own * bone.turn,
                };
                let points = held * Vec3::Y;
                let aim = value(&of.aim, Vec3::ZERO).normalize_or(points);
                match of.aim.is_empty() {
                    true => held,
                    false => Quat::from_rotation_arc(points, aim) * held,
                }
            };
            let turn = match bone.loose > 0.0 {
                true => Tip::follow(&mut tips[at], bone, head, turn, self.speed),
                false => turn,
            };
            let size = value(&of.size, Vec3::new(1.0, 1.0, 0.0));
            let thin = 1.0 / size.x.sqrt();
            let size = match bone.shows.within(Some(&self.name)) {
                true => Vec3::new(thin, size.x, thin) * size.y,
                false => Vec3::splat(GONE),
            };
            let turn = turn.normalize();
            let local = (turned.inverse() * turn).normalize();
            whole.push(above * Affine3A::from_scale_rotation_translation(size, local, place));
            turns.push(turn);
            places.push((place, local, size));
        }
        if self.grounded {
            // What's loose finds the ground by itself.
            let own = whole
                .iter()
                .zip(bones)
                .filter(|(_, bone)| bone.loose == 0.0 && bone.shows.within(Some(&self.name)));
            let ends = own.map(|(place, bone)| {
                let long = (bone.ends[1] - bone.ends[0]).length();
                let end = place.transform_point3(Vec3::Y * long).z;
                end.min(place.translation.z)
            });
            let lowest = ends.fold(0.0, f32::min);
            for (place, bone) in places.iter_mut().zip(bones) {
                if bone.parent.is_none() {
                    place.0.z -= lowest;
                }
            }
        }
        places
    }
}

/// Seconds after which a loose bone has forgotten how it hung at first.
const SETTLED: f32 = 3.0;

/// A loose bone's end, on a spring to where it would be if it were stiff.
#[derive(Clone, Copy, Debug)]
struct Tip {
    at: Vec3,
    /// Metres a second.
    speed: Vec3,
    /// Where the bone starts, and the way it would point.
    head: Vec3,
    way: Vec3,
}

impl Tip {
    /// The turn of `bone`, starting at `head`, a frame after `tip`. `turn` is its turn if it were
    /// stiff, and `goes` how fast the model goes forward.
    fn follow(tip: &mut Option<Self>, bone: &Bone, head: Vec3, turn: Quat, goes: f32) -> Quat {
        /// Steps a frame, for a stiff spring to stay calm.
        const STEPS: u32 = 6;
        let loose = bone.loose;
        let long = (bone.ends[1] - bone.ends[0]).length();
        let stiff = turn * Vec3::Y;
        // What's limp hangs toward the ground as it did, however its parent turns.
        let hung = (bone.turn * Vec3::Y) * (loose * 0.6);
        let way = (stiff * (1.0 - loose * 0.6) + hung).normalize_or(stiff);
        let mut now = tip.unwrap_or(Self {
            at: head + way * long,
            speed: Vec3::ZERO,
            head,
            way,
        });
        let dt = 1.0 / (RATE * STEPS as f32);
        // Its swings a second, in radians, and how fast they die down.
        let rate = std::f32::consts::TAU * 1.1 / loose.max(0.05);
        let (pull, calm) = (rate * rate, rate * 0.7);
        // The air it meets, which carries it back.
        let air = Vec3::Y * goes * (5.0 * loose);
        // How far it swings, as a cosine: 25° for a stiff one, and 80° for a limp one.
        let most = 0.9 - 0.73 * loose;
        let moved = (head - now.head) * (RATE);
        for step in 1..=STEPS {
            let share = step as f32 / STEPS as f32;
            let from = now.head.lerp(head, share);
            let way = now.way.lerp(way, share).normalize_or(way);
            let pulled = (from + way * long - now.at) * pull - (now.speed - moved) * calm + air;
            now.speed += pulled * dt;
            now.at += now.speed * dt;
            let mut out = (now.at - from).normalize_or(way);
            let near = out.dot(way);
            if near < most {
                let side = (out - way * near).normalize_or(way.any_orthonormal_vector());
                out = way * most + side * (1.0 - most * most).sqrt();
            }
            now.at = from + out * long;
            // It lies on the ground instead of sinking through.
            let ground = (long * 0.06).min(bone.ends[1].z);
            if now.at.z < ground && from.z > ground {
                let side = Vec3::new(out.x, out.y, 0.0).normalize_or(Vec3::Y);
                let down = (from.z - ground).min(long);
                now.at = from + side * (long * long - down * down).sqrt() - Vec3::Z * down;
                out = (now.at - from) / long;
            }
            let own = now.speed - moved;
            now.speed = moved + own - out * own.dot(out);
        }
        (now.head, now.way) = (head, way);
        *tip = Some(now);
        let points = (now.at - head).normalize_or(way);
        Quat::from_rotation_arc(stiff, points) * turn
    }
}

/// The turns in the model of a limb's two bones, `upper` starting at `start`, that put `lower`'s end
/// at `to`, or as near as they reach. `held` is how what holds the limb is turned from rest.
fn bend(
    upper: &Bone,
    lower: &Bone,
    start: Vec3,
    to: Vec3,
    way: Option<Vec3>,
    held: Quat,
) -> (Quat, Quat) {
    let [hip, _] = upper.ends;
    let [knee, ankle] = lower.ends;
    let (long, short) = ((knee - hip).length().max(1e-5), (ankle - knee).length());
    let whole = (ankle - hip).normalize_or(Vec3::NEG_Z);
    // The way the joint points at rest.
    let out = |v: Vec3, along: Vec3| v - along * v.dot(along);
    let straight = out(knee - hip, whole);
    let way = match way {
        Some(way) => way,
        None if straight.length() > (long + short) * 0.02 => straight,
        None => Vec3::NEG_Y,
    };
    let reach = to - start;
    let least = (long - short).abs() + 1e-4;
    let most = (long + short) * 0.9995;
    let along = reach.normalize_or(held * whole);
    // Shared pivots or a very short segment leave no room to bend. Aim the whole limb.
    if least >= most {
        let turn = Quat::from_rotation_arc(held * whole, along) * held;
        return (turn * upper.turn, turn * lower.turn);
    }
    let far = reach.length().clamp(least, most);
    let mut side = out(held * way, along);
    if side.length() < 1e-4 {
        side = out(Vec3::NEG_Y, along);
    }
    let side = side.normalize_or(along.any_orthonormal_vector());
    // The joint is where circles round both ends meet.
    let forth = (long * long - short * short + far * far) / (2.0 * far);
    let up = (long * long - forth * forth).max(0.0).sqrt();
    let joint = start + along * forth + side * up;
    let end = start + along * far;
    // Each bone turns as a frame of its direction and the way the joint points does, so neither
    // twists.
    let frame = |along: Vec3, way: Vec3| {
        let along = along.normalize_or(Vec3::NEG_Z);
        let side = out(way, along).normalize_or(along.any_orthonormal_vector());
        Mat3::from_cols(along, side, along.cross(side))
    };
    let turn = |bone: &Bone, along: Vec3| {
        let rest = frame(bone.ends[1] - bone.ends[0], way);
        Quat::from_mat3(&(frame(along, side) * rest.transpose())) * bone.turn
    };
    // The upper bone may end short of the joint, so its line there is what turns.
    let first = {
        let rest = frame(knee - hip, way);
        Quat::from_mat3(&(frame(joint - start, side) * rest.transpose())) * upper.turn
    };
    (first, turn(lower, end - joint))
}

/// The value of `keys`, in order, at `when`. With `loops` the last goes on to the first.
fn between(keys: &[(f32, Vec3)], when: f32, loops: bool, eases: bool) -> Vec3 {
    let count = keys.len();
    if count == 1 {
        return keys[0].1;
    }
    // A key at 1 ends a loop as it says, such as a whole turn on from the first.
    let closed = loops && keys[count - 1].0 < 1.0;
    let key = |at: isize| -> Option<(f32, Vec3)> {
        if at >= 0 && (at as usize) < count {
            return Some(keys[at as usize]);
        }
        if closed {
            let round = at.div_euclid(count as isize);
            let (time, value) = keys[at.rem_euclid(count as isize) as usize];
            return Some((time + round as f32, value));
        }
        if loops {
            // Past a loop that ends as it says, its movement goes on.
            let (first, last) = (keys[0], keys[count - 1]);
            if at < 0 {
                let (time, value) = keys[count - 2];
                return Some((time - last.0 + first.0, value - last.1 + first.1));
            }
            let (time, value) = keys[1];
            return Some((time - first.0 + last.0, value - first.1 + last.1));
        }
        None
    };
    let after = keys.partition_point(|(time, _)| *time <= when) as isize;
    let (Some(a), Some(b)) = (key(after - 1), key(after)) else {
        return if after == 0 {
            keys[0].1
        } else {
            keys[count - 1].1
        };
    };
    let long = (b.0 - a.0).max(1e-6);
    let t = ((when - a.0) / long).clamp(0.0, 1.0);
    if !eases {
        return a.1 + (b.1 - a.1) * t;
    }
    // A cubic whose speed at a key lies between those on its sides, and is none where they turn
    // back. So it never passes a pose it's given.
    let speed = |before: Option<(f32, Vec3)>, at: (f32, Vec3), next: Option<(f32, Vec3)>| {
        let (Some(before), Some(next)) = (before, next) else {
            return Vec3::ZERO;
        };
        let one = (at.1 - before.1) / (at.0 - before.0).max(1e-6);
        let two = (next.1 - at.1) / (next.0 - at.0).max(1e-6);
        let each = |a: f32, b: f32| {
            if a * b <= 0.0 {
                0.0
            } else {
                2.0 * a * b / (a + b)
            }
        };
        Vec3::new(each(one.x, two.x), each(one.y, two.y), each(one.z, two.z))
    };
    let from = speed(key(after - 2), a, Some(b)) * long;
    let into = speed(Some(a), b, key(after + 1)) * long;
    let (t2, t3) = (t * t, t * t * t);
    a.1 * (2.0 * t3 - 3.0 * t2 + 1.0)
        + from * (t3 - 2.0 * t2 + t)
        + b.1 * (3.0 * t2 - 2.0 * t3)
        + into * (t3 - t2)
}
