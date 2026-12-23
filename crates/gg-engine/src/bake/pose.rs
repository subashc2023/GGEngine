//! A model's clips posed for a bake: every frame of every clip as still parts and meshes.
//!
//! Skinned meshes are posed on the CPU, a copy a frame, because a bake frames its cells by where
//! every pose reaches before it draws any.

use gg_core::math::{Mat4, Vec3, Vec4};
use serde::{Deserialize, Serialize};

use super::Placed;
use crate::Transform;
use crate::gltf::{Imported, Primitive};
use crate::skeleton::{self, Clip, Path, Skin};

/// A clip as cells play it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Motion {
    /// The clip's name, or empty for a model without clips, drawn at rest.
    pub(super) name: String,
    pub(super) frames: u32,
    /// Frames a second that play the clip at its speed.
    pub(super) rate: f32,
    /// Whether its last pose is its first, so its frames leave the last out and play round. A
    /// `.model` file says so itself.
    pub(super) loops: bool,
    /// Metres a second it goes forward at, in place, or 0.
    pub(super) speed: f32,
}

impl Motion {
    /// A model without clips, or `still`.
    pub(super) fn still() -> Self {
        Self {
            name: String::new(),
            frames: 1,
            rate: 0.0,
            loops: false,
            speed: 0.0,
        }
    }
}

/// How much of a clip is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Drawn {
    /// About so many frames a second.
    Rate(f32),
    /// So many frames in all, 2 at least of a clip that plays once.
    Frames(u32),
}

/// How far a part's place, scale or turn may be from where it started for a clip to loop.
const LOOPS_WITHIN: f32 = 1e-3;

/// Poses `imported` at each frame of its clips, as many as `drawn` says of each by name, or once at
/// rest without clips. A `still` one stands once, as its [`idle`] starts, or at rest.
///
/// The poses are in the clips' order, each clip's frames together. Skinned primitives are added to
/// `imported` once a pose, posed; its skins and clips are taken.
pub(super) fn pose(
    imported: &mut Imported,
    drawn: impl Fn(&str) -> Drawn,
    still: bool,
) -> (Vec<Placed>, Vec<Motion>) {
    let clips = std::mem::take(&mut imported.clips);
    let skins = std::mem::take(&mut imported.skins);
    let mut poses = Vec::new();
    if still || clips.is_empty() {
        let stands = idle(&clips).map(|clip| (clip, 0.0));
        poses.push(placed(imported, &skins, stands));
        finish(imported);
        return (poses, vec![Motion::still()]);
    }
    let mut motions = Vec::with_capacity(clips.len());
    let said = std::mem::take(&mut imported.said);
    for (at, clip) in clips.iter().enumerate() {
        let motion = motion(clip, drawn(&clip.name), said.get(at).copied());
        for frame in 0..motion.frames {
            // A loop's frames divide its length; a clip played once ends on its last pose.
            let steps = motion.frames - u32::from(!motion.loops);
            let time = clip.duration * frame as f32 / steps.max(1) as f32;
            poses.push(placed(imported, &skins, Some((clip, time))));
        }
        motions.push(motion);
    }
    finish(imported);
    (poses, motions)
}

/// The clip of `clips` a character stands in: `idle`, or as others' models name it, `Idle_A` or
/// `Armature|Idle`. At rest most hold their arms straight out.
fn idle(clips: &[Clip]) -> Option<&Clip> {
    let after = |clip: &Clip| {
        let name = clip.name.rsplit('|').next().unwrap_or_default();
        Some(name.to_lowercase().strip_prefix("idle")?.to_owned())
    };
    let find =
        |is: fn(&str) -> bool| (clips.iter()).find(|clip| after(clip).is_some_and(|it| is(&it)));
    find(str::is_empty).or_else(|| find(|rest| !rest.starts_with(char::is_alphabetic)))
}

/// Clears what a posed model no longer is, so it's added as a still one.
fn finish(imported: &mut Imported) {
    for part in &mut imported.parts {
        part.skin = None;
    }
}

/// `clip`'s frames, as many as `drawn` says, `said` as [`Imported::said`] has it.
fn motion(clip: &Clip, drawn: Drawn, said: Option<(bool, f32)>) -> Motion {
    let whole = |value: f32| value.round().clamp(1.0, 4096.0) as u32;
    let long = clip.duration > 0.0 && clip.duration.is_finite();
    if !long || matches!(drawn, Drawn::Rate(rate) if rate <= 0.0) {
        return Motion {
            name: clip.name.clone(),
            frames: 1,
            rate: 0.0,
            loops: false,
            speed: 0.0,
        };
    }
    let round = || {
        clip.channels.iter().all(|channel| {
            let (start, end) = (channel.sample(0.0), channel.sample(clip.duration));
            let near = |end: Vec4| (end - start).abs().max_element() <= LOOPS_WITHIN;
            // A rotation and its negative are one turn.
            near(end) || (channel.path == Path::Rotation && near(-end))
        })
    };
    let (loops, speed) = said.unwrap_or_else(|| (round(), 0.0));
    let steps = match drawn {
        Drawn::Rate(rate) => whole(clip.duration * rate),
        Drawn::Frames(frames) => (frames - u32::from(!loops)).max(1),
    };
    Motion {
        name: clip.name.clone(),
        frames: if loops { steps } else { steps + 1 },
        rate: steps as f32 / clip.duration,
        loops,
        speed,
    }
}

/// `imported`'s parts at `at`, a clip and its seconds, or at rest, its skinned primitives posed
/// and added to it.
fn placed(imported: &mut Imported, skins: &[Skin], at: Option<(&Clip, f32)>) -> Placed {
    let mut locals: Vec<Transform> = (imported.parts.iter()).map(|part| part.transform).collect();
    if let Some((clip, time)) = at {
        for channel in &clip.channels {
            if let Some(local) = locals.get_mut(channel.part as usize) {
                channel.apply(local, channel.sample(time));
            }
        }
    }
    let parents: Vec<_> = imported.parts.iter().map(|part| part.parent).collect();
    let all: Vec<usize> = (0..locals.len()).collect();
    let mut places = vec![Mat4::IDENTITY; locals.len()];
    skeleton::place(&locals, &parents, &all, &mut places);
    let mut drawn = Vec::new();
    for (part, node) in imported.parts.iter().enumerate() {
        let Some(primitive) = node.primitive else {
            continue;
        };
        let read = &imported.primitives[primitive];
        match node.skin.and_then(|skin| skins.get(skin)) {
            Some(skin) if !read.joints.is_empty() => {
                let joints: Vec<Mat4> = (skin.joints.iter())
                    .zip(&skin.inverse_binds)
                    .map(|(&joint, bind)| {
                        (places.get(joint as usize)).map_or(Mat4::IDENTITY, |&place| place * *bind)
                    })
                    .collect();
                let posed = skinned(read, &joints);
                drawn.push((part, imported.primitives.len()));
                imported.primitives.push(posed);
            }
            _ => drawn.push((part, primitive)),
        }
    }
    // glTF ignores a skinned mesh's node: its joints place it.
    for (place, part) in places.iter_mut().zip(&imported.parts) {
        if part.skin.is_some() {
            *place = Mat4::IDENTITY;
        }
    }
    Placed { places, drawn }
}

/// `read` moved by `joints`, as a mesh without a skin.
fn skinned(read: &Primitive, joints: &[Mat4]) -> Primitive {
    let mut posed = read.clone();
    posed.joints = Vec::new();
    posed.weights = Vec::new();
    posed.reach = None;
    for (vertex, (on, weights)) in read.joints.iter().zip(&read.weights).enumerate() {
        let mut matrix = Mat4::ZERO;
        for (&joint, &weight) in on.iter().zip(weights) {
            if weight > 0.0
                && let Some(joint) = joints.get(usize::from(joint))
            {
                matrix += *joint * weight;
            }
        }
        let position = matrix.transform_point3(Vec3::from(read.positions[vertex]));
        posed.positions[vertex] = position.to_array();
        let [x, y, z] = [matrix.x_axis, matrix.y_axis, matrix.z_axis].map(Vec4::truncate);
        // The cofactor matrix, which keeps a normal square to a surface under any scale.
        let normal = Vec3::from(read.normals[vertex]);
        let turned = y.cross(z) * normal.x + z.cross(x) * normal.y + x.cross(y) * normal.z;
        posed.normals[vertex] = turned.normalize_or(normal).to_array();
        let [tx, ty, tz, sign] = read.tangents[vertex];
        let along = (x * tx + y * ty + z * tz).normalize_or(Vec3::new(tx, ty, tz));
        posed.tangents[vertex] = [along.x, along.y, along.z, sign];
    }
    posed
}

#[cfg(test)]
mod tests {
    use gg_core::math::Quat;

    use super::*;
    use crate::skeleton::{Channel, Interpolation};

    fn turned(turn: f32) -> Quat {
        Quat::from_rotation_y(turn)
    }

    /// A clip of `seconds` whose keys, evenly apart, turn a part by `values`.
    fn clip(seconds: f32, values: &[Quat]) -> Clip {
        let last = (values.len() - 1).max(1) as f32;
        let channel = Channel {
            part: 0,
            path: Path::Rotation,
            interpolation: Interpolation::Linear,
            times: (0..values.len())
                .map(|key| seconds * key as f32 / last)
                .collect(),
            values: values.iter().flat_map(|value| value.to_array()).collect(),
        };
        Clip::new("walk".into(), seconds, vec![channel])
    }

    /// A clip that ends as it starts loops, without its last pose; another plays once, to its end.
    #[test]
    fn a_clip_that_ends_where_it_starts_loops() {
        let round = clip(1.0, &[turned(0.0), turned(1.0), turned(0.0)]);
        assert_eq!(
            motion(&round, Drawn::Rate(12.0), None),
            Motion {
                name: "walk".into(),
                frames: 12,
                rate: 12.0,
                loops: true,
                speed: 0.0,
            }
        );
        // A whole turn comes back as the negative quaternion.
        let whole = clip(1.0, &[turned(0.0), turned(3.0), -turned(0.0)]);
        assert!(motion(&whole, Drawn::Rate(12.0), None).loops);
        let once = motion(
            &clip(1.0, &[turned(0.0), turned(1.0)]),
            Drawn::Rate(8.0),
            None,
        );
        assert_eq!((once.frames, once.loops), (9, false));
        let counted = |clip: &Clip| motion(clip, Drawn::Frames(4), None);
        assert_eq!((counted(&round).frames, counted(&round).rate), (4, 4.0));
        let once = counted(&clip(2.0, &[turned(0.0), turned(1.0)]));
        assert_eq!((once.frames, once.rate), (4, 1.5));
    }

    /// A model file says itself whether a clip plays round, such as a blow that ends as it started.
    #[test]
    fn a_files_word_on_a_clip_is_taken() {
        let round = clip(1.0, &[turned(0.0), turned(1.0), turned(0.0)]);
        let said = motion(&round, Drawn::Rate(12.0), Some((false, 2.0)));
        assert_eq!((said.loops, said.frames, said.speed), (false, 13, 2.0));
    }

    /// A character stands in its idle, however its maker names it, and not in another clip.
    #[test]
    fn an_idle_is_known_by_its_makers_name() {
        let found = |names: &[&str]| {
            let clips: Vec<Clip> = (names.iter())
                .map(|name| Clip::new((*name).into(), 1.0, Vec::new()))
                .collect();
            idle(&clips).map(|clip| clip.name.clone())
        };
        assert_eq!(found(&["Idle_B", "walk", "idle"]).as_deref(), Some("idle"));
        assert_eq!(
            found(&["Run", "Armature|Idle"]).as_deref(),
            Some("Armature|Idle")
        );
        assert_eq!(
            found(&["Idle_Combat", "Walk"]).as_deref(),
            Some("Idle_Combat")
        );
        assert_eq!(found(&["Walk", "Idler", "Unidle"]), None);
    }

    /// A clip whose length isn't whole frames still plays at its speed.
    #[test]
    fn a_motions_rate_plays_its_clips_length() {
        let short = clip(0.7, &[turned(0.0), turned(1.0), turned(0.0)]);
        let motion = motion(&short, Drawn::Rate(12.0), None);
        assert_eq!(motion.frames, 8);
        assert!((motion.frames as f32 / motion.rate - 0.7).abs() < 1e-5);
    }
}
