//! A model's skins and clips, as glTF gives them.
//!
//! Skins hold the joints that move a skinned mesh's vertices. Clips hold the keys that move the
//! model's parts over time. The poses they make bound where a skinned mesh's vertices reach.

use gg_core::math::{DVec3, Mat4, Quat, Vec3, Vec4};

use crate::Transform;

/// The joints that move a skinned mesh's vertices. Each joint is a model part with an inverse bind
/// matrix, from the mesh's space to the joint's as the mesh was bound.
#[derive(Clone, Debug, PartialEq)]
pub struct Skin {
    /// Each joint's part, by its index among the model's parts.
    pub joints: Vec<u32>,
    /// Each joint's inverse bind matrix, as many as the joints.
    pub inverse_binds: Vec<Mat4>,
}

/// What a channel moves of its part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Path {
    Translation,
    Rotation,
    Scale,
}

/// How a channel's values go from key to key, as glTF's samplers say.
///
/// A value goes along a line (a rotation the shorter way at a steady rate), is held until the next
/// key, or goes along a cubic Hermite spline through each value with its tangents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interpolation {
    Linear,
    Step,
    CubicSpline,
}

/// A model's animation: channels that move its parts' transforms along their keys.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    /// The glTF animation's name, or its index as text for an animation without a name.
    pub name: String,
    /// Seconds the clip plays, up to its channels' last key.
    pub duration: f32,
    pub channels: Vec<Channel>,
    /// The channels' indices sorted by part, then path, then index, so
    /// [`moving`](Self::moving) searches in log time. [`Clip::new`] makes it from `channels`.
    order: Vec<u32>,
}

/// Keys that move one part's translation, rotation or scale.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    /// The part it moves, by its index among the model's parts.
    pub part: u32,
    pub path: Path,
    pub interpolation: Interpolation,
    /// Each key's time in seconds, from 0, ascending.
    pub times: Vec<f32>,
    /// Each key's value: three floats for a translation or scale, four (X, Y, Z, W; a unit
    /// quaternion) for a rotation. A cubic spline holds, per key, the in-tangent, value and
    /// out-tangent in turn.
    pub values: Vec<f32>,
}

impl Channel {
    /// Floats in a value.
    pub fn width(&self) -> usize {
        match self.path {
            Path::Rotation => 4,
            Path::Translation | Path::Scale => 3,
        }
    }

    /// The channel's value at `time`.
    ///
    /// Before the first key it's the first key's value, and after the last it's the last key's.
    /// Between keys it follows the interpolation. A translation or scale is X, Y, Z, and a rotation
    /// is a unit quaternion. A NaN time gives the first key's value.
    pub fn sample(&self, time: f32) -> Vec4 {
        let keys = self.times.len();
        let width = self.width();
        let cubic = self.interpolation == Interpolation::CubicSpline;
        // Key `k`'s value or in- or out-tangent, `width` floats each.
        let at = |k: usize, part: usize| {
            let start = if cubic {
                (3 * k + part) * width
            } else {
                k * width
            };
            let value = &self.values[start..start + width];
            match *value {
                [x, y, z] => Vec4::new(x, y, z, 0.0),
                [x, y, z, w] => Vec4::new(x, y, z, w),
                _ => unreachable!("a value is three floats or four"),
            }
        };
        let value = |k: usize| at(k, usize::from(cubic));
        // The first key past `time`.
        let next = self.times.partition_point(|&key| key <= time);
        if next == 0 || time.is_nan() {
            return value(0);
        }
        if next == keys {
            return value(keys - 1);
        }
        let (k, span) = (next - 1, self.times[next] - self.times[next - 1]);
        let s = (time - self.times[k]) / span;
        let rotation = self.path == Path::Rotation;
        match self.interpolation {
            Interpolation::Step => value(k),
            Interpolation::Linear if rotation => {
                let [a, b] = [value(k), value(next)].map(Quat::from_vec4);
                Vec4::from(a.slerp(b, s))
            }
            Interpolation::Linear => value(k).lerp(value(next), s),
            Interpolation::CubicSpline => {
                // Hermite's basis, with tangents scaled by the keys' span.
                let (s2, s3) = (s * s, s * s * s);
                let point = (2.0 * s3 - 3.0 * s2 + 1.0) * value(k)
                    + (s3 - 2.0 * s2 + s) * span * at(k, 2)
                    + (-2.0 * s3 + 3.0 * s2) * value(next)
                    + (s3 - s2) * span * at(next, 0);
                if rotation {
                    point.normalize_or(Vec4::W)
                } else {
                    point
                }
            }
        }
    }

    /// Sets the part of `transform` the channel moves to `value`, a [`sample`](Self::sample).
    pub fn apply(&self, transform: &mut Transform, value: Vec4) {
        match self.path {
            Path::Translation => transform.translation = value.truncate().as_dvec3(),
            Path::Rotation => transform.rotation = Quat::from_vec4(value),
            Path::Scale => transform.scale = value.truncate(),
        }
    }
}

impl Clip {
    /// A clip of `channels`, named `name`, `duration` seconds long.
    pub fn new(name: String, duration: f32, channels: Vec<Channel>) -> Self {
        let mut order: Vec<u32> = (0..channels.len() as u32).collect();
        // Stable, so the first channel that moves a part's path comes first.
        order.sort_by_key(|&i| {
            let channel = &channels[i as usize];
            (channel.part, channel.path)
        });
        Self {
            name,
            duration,
            channels,
            order,
        }
    }

    /// The first of its channels that moves `part`'s `path`.
    pub fn moving(&self, part: u32, path: Path) -> Option<&Channel> {
        let key = |i: &u32| {
            let channel = &self.channels[*i as usize];
            (channel.part, channel.path)
        };
        let at = self.order.partition_point(|i| key(i) < (part, path));
        let &i = self.order.get(at).filter(|i| key(i) == (part, path))?;
        Some(&self.channels[i as usize])
    }

    /// Keys in all its channels.
    pub fn keys(&self) -> usize {
        self.channels
            .iter()
            .map(|channel| channel.times.len())
            .sum()
    }

    /// The most times [`pose_times`](Self::pose_times) gives.
    pub fn most_poses(&self) -> usize {
        self.keys().min(MAX_POSES)
    }

    /// Sets `times` to where poses are found to bound a skinned mesh's reach.
    ///
    /// The times are each key's time once. Past `MAX_POSES` key times, they are that many times,
    /// evenly from start to end. `times` briefly holds all [`keys`](Self::keys)' times, so a
    /// `times` with room for them allocates nothing.
    pub fn pose_times(&self, times: &mut Vec<f32>) {
        times.clear();
        for channel in &self.channels {
            times.extend_from_slice(&channel.times);
        }
        // Unstable, because it needs no memory of its own and equal times are the same.
        times.sort_unstable_by(f32::total_cmp);
        times.dedup();
        if times.len() > MAX_POSES {
            let last = (MAX_POSES - 1) as f32;
            times.clear();
            times.extend((0..MAX_POSES).map(|i| self.duration * i as f32 / last));
        }
    }
}

/// The most poses of a clip that bound where a skinned mesh reaches.
const MAX_POSES: usize = 64;

/// Sets `placed` for the parts `needed`, in order, to the matrix from the part's space to the
/// model's.
///
/// The matrices come from `locals` and `parents`, where each parent comes before its child. Other
/// parts' entries stay. A part needed has its parent needed too.
pub fn place(
    locals: &[Transform],
    parents: &[Option<usize>],
    needed: &[usize],
    placed: &mut [Mat4],
) {
    for &part in needed {
        // A model's parts are near its root, where `f32` holds.
        let own = locals[part].matrix_from(DVec3::ZERO);
        placed[part] = parents[part].map_or(own, |parent| placed[parent] * own);
    }
}

/// Bounds a skinned mesh's vertices in any pose without revisiting each vertex.
///
/// The vertices each joint moves are parted into leaves of a few near vertices, such as [`LEAF`]. The
/// vertices are placed in the joint's space as the mesh was bound. Each leaf is held in a box and
/// in a sphere from the box's center. Boxes also hold the vertices no joint moves, and all vertices
/// as they are. The joints' spaces have four dimensions, because every row of an inverse bind
/// matrix is taken, like the skin pass takes them.
pub struct Influences {
    /// The leaves, each joint's together, in the skin's joint order.
    leaves: Vec<Leaf>,
    /// Box round the vertices no joint moves. Those vertices stay where bound.
    still: [Vec3; 2],
    /// Box round all vertices as they are.
    rest: [Vec3; 2],
}

/// Some of a joint's vertices, held by [`Influences`]. A leaf holds the joint (its index in its
/// skin), its box's center and half extents, and its sphere's radius.
#[derive(Clone, Copy)]
struct Leaf {
    joint: u32,
    center: Vec4,
    half: Vec4,
    radius: f32,
}

/// The most vertices of a joint in a leaf.
///
/// It's few enough that a box turned with its joint holds little more than the vertices reach. A
/// box of a whole limb's vertices wouldn't. It's enough that a pose costs a few of a mesh's
/// vertices.
pub const LEAF: usize = 16;

/// Like [`LEAF`], for a mesh of many vertices that plays many clips, whose poses would take long. Its box
/// is a few hundredths larger.
pub const LARGE_LEAF: usize = 256;

/// A box that holds nothing: growing it by any box gives that box.
const EMPTY: [Vec3; 2] = [Vec3::INFINITY, Vec3::NEG_INFINITY];

/// The box round `a` and `b`.
fn union([low, high]: [Vec3; 2], [l, h]: [Vec3; 2]) -> [Vec3; 2] {
    [low.min(l), high.max(h)]
}

/// Whether a joint moves a vertex by `weight`, like the skin pass decides. A weight that isn't
/// finite or is under 0 counts as 0.
fn moves(weight: f32) -> bool {
    weight.is_finite() && weight > 0.0
}

/// The `joints` that move a vertex by `weights` in a skin of `count` joints, like the skin pass.
///
/// No joint moves the vertex if the weights add up to 0 or more than a float holds, and then the
/// vertex stays where bound. A joint past the skin's joints counts as its last.
fn moved_by(joints: [u16; 4], weights: [f32; 4], count: usize) -> impl Iterator<Item = usize> {
    let total: f32 = weights.into_iter().filter(|&weight| moves(weight)).sum();
    let moved = total > 0.0 && total.is_finite();
    (joints.into_iter().zip(weights))
        .filter(move |&(_, weight)| moved && moves(weight))
        .map(move |(joint, _)| usize::from(joint).min(count - 1))
}

impl Influences {
    /// How many times a joint of a `count`-joint skin moves a vertex, over all vertices' `joints`
    /// and `weights`. [`bytes`](Self::bytes) takes this count.
    pub fn moved(count: usize, joints: &[[u16; 4]], weights: &[[f32; 4]]) -> usize {
        (joints.iter().zip(weights))
            .map(|(&joints, &weights)| moved_by(joints, weights, count).count())
            .sum()
    }

    /// The most bytes [`new`](Self::new) holds besides its own, for a `count`-joint skin moving
    /// vertices `moved` times. The bytes hold each joint's place of each vertex, and the leaves.
    pub fn bytes(count: usize, moved: usize, leaf: usize) -> usize {
        let leaves = Self::most_leaves(count, moved, leaf);
        moved * size_of::<(u32, Vec4)>() + leaves * size_of::<Leaf>()
    }

    /// The most leaves, of at most `leaf` vertices, a `count`-joint skin moving vertices `moved` times
    /// parts them into. A joint's leaves are each at least half of that, except that a joint's only leaf may be
    /// smaller.
    pub fn most_leaves(count: usize, moved: usize, leaf: usize) -> usize {
        moved / (leaf / 2) + count
    }

    /// Bounds `positions` as `skin`'s joints carry them, in leaves of at most `most` vertices.
    ///
    /// Each vertex is moved by `joints` and `weights`, like the skin pass moves it:
    ///
    /// - a weight that isn't finite or is under 0 counts as 0,
    /// - a vertex whose weights add up to 0 or more than a float holds stays where bound,
    /// - a joint past the skin's counts as its last.
    pub fn new(
        skin: &Skin,
        positions: &[[f32; 3]],
        joints: &[[u16; 4]],
        weights: &[[f32; 4]],
        most: usize,
    ) -> Self {
        let count = skin.joints.len();
        let moved = Self::moved(count, joints, weights);
        let mut bound: Vec<(u32, Vec4)> = Vec::with_capacity(moved);
        let mut still = EMPTY;
        let mut rest = EMPTY;
        for ((position, &joints), &weights) in positions.iter().zip(joints).zip(weights) {
            let position = Vec3::from_array(*position);
            rest = union(rest, [position; 2]);
            let before = bound.len();
            for joint in moved_by(joints, weights, count) {
                let at = skin.inverse_binds[joint] * position.extend(1.0);
                bound.push((joint as u32, at));
            }
            if bound.len() == before {
                still = union(still, [position; 2]);
            }
        }
        // Sorts each joint's places together. Like each sort here, it's unstable: it needs no
        // memory of its own, and it parts the same way every time a model is read.
        bound.sort_unstable_by_key(|&(joint, _)| joint);
        let mut leaves = Vec::with_capacity(Self::most_leaves(count, moved, most));
        for each in bound.chunk_by_mut(|a, b| a.0 == b.0) {
            leaf(each, most, &mut leaves);
        }
        Self {
            leaves,
            still,
            rest,
        }
    }

    /// The box (least corner, most corner) round the vertices as `skin`'s joints carry them.
    ///
    /// The model's parts are placed by `placed`, and part `mesh` draws the mesh. The box encloses
    /// each leaf's box and sphere as the leaf's joint carries them. Those boxes and spheres hold
    /// each vertex wherever its weights put it between joints. If the mesh part's matrix doesn't
    /// invert (scaled to nothing), the result is the box of the positions as they are.
    pub fn posed(&self, placed: &[Mat4], mesh: usize, skin: &Skin) -> [Vec3; 2] {
        let into_mesh = placed[mesh].inverse();
        let mut posed = self.still;
        // The last leaf's joint, its matrix, the matrix's absolute rows, and their lengths.
        let mut last: Option<(u32, Mat4, [Vec4; 3], Vec3)> = None;
        for leaf in &self.leaves {
            let (_, matrix, abs, lengths) = match last {
                Some(last) if last.0 == leaf.joint => last,
                _ => {
                    let matrix = into_mesh * placed[skin.joints[leaf.joint as usize] as usize];
                    if !matrix.is_finite() {
                        return self.rest;
                    }
                    // Each mesh-space axis is a matrix row. A box's corners reach as far as the
                    // row's absolute values take its half extents. A sphere reaches as far as the
                    // row's length takes its radius.
                    let rows = [0, 1, 2].map(|row| matrix.row(row));
                    let lengths = Vec3::from_array(rows.map(Vec4::length));
                    *last.insert((leaf.joint, matrix, rows.map(Vec4::abs), lengths))
                }
            };
            let corners = Vec3::from_array(abs.map(|row| row.dot(leaf.half)));
            let reach = corners.min(lengths * leaf.radius);
            let center = (matrix * leaf.center).truncate();
            posed = union(posed, [center - reach, center + reach]);
        }
        posed
    }
}

/// Adds to `leaves` the leaves of `bound`, a joint's vertex places. That's one leaf for at most
/// `most` places, else the leaves of each half, split along the box's longest axis.
fn leaf(bound: &mut [(u32, Vec4)], most: usize, leaves: &mut Vec<Leaf>) {
    let (low, high) = (bound.iter()).fold((Vec4::INFINITY, Vec4::NEG_INFINITY), |(l, h), p| {
        (l.min(p.1), h.max(p.1))
    });
    if bound.len() > most {
        let axis = (high - low).max_position();
        bound.sort_unstable_by(|a, b| a.1[axis].total_cmp(&b.1[axis]));
        let (first, second) = bound.split_at_mut(bound.len() / 2);
        leaf(first, most, leaves);
        leaf(second, most, leaves);
        return;
    }
    let center = (low + high) / 2.0;
    let radius = (bound.iter()).fold(0.0_f32, |radius, p| radius.max(p.1.distance(center)));
    leaves.push(Leaf {
        joint: bound[0].0,
        center,
        half: (high - low) / 2.0,
        radius,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the skin pass moves `position` by `joints` and `weights`.
    ///
    /// `skin`'s joints are placed by `placed`, and the mesh by part 0. Weights not finite or under
    /// 0 count as 0, and the rest are scaled to add up to 1. A vertex whose weights add up to 0
    /// stays.
    fn skinned(
        skin: &Skin,
        placed: &[Mat4],
        position: [f32; 3],
        joints: [u16; 4],
        weights: [f32; 4],
    ) -> Vec3 {
        let weights = weights.map(|w| if moves(w) { w } else { 0.0 });
        let total: f32 = weights.iter().sum();
        let position = Vec3::from_array(position);
        if !(total > 0.0 && total.is_finite()) {
            return position;
        }
        let into_mesh = placed[0].inverse();
        (joints.iter().zip(weights))
            .map(|(&joint, weight)| {
                let joint = usize::from(joint);
                let matrix =
                    into_mesh * placed[skin.joints[joint] as usize] * skin.inverse_binds[joint];
                (matrix * position.extend(1.0)).truncate() * (weight / total)
            })
            .sum()
    }

    /// Each vertex stays within the box its leaves bound in each pose, at any weights.
    ///
    /// The weights may be negative, NaN or infinite, or sum to over 1 or to 0. The poses turn and
    /// scale the joints unevenly, and one joint is bound by a non-affine matrix. A pose whose mesh
    /// matrix doesn't invert gives the box of the vertices as they are.
    #[test]
    fn a_skinned_meshs_leaves_hold_each_vertex_whatever_its_weights() {
        let mut projective = Mat4::from_rotation_y(0.3);
        projective.x_axis.w = 0.1;
        projective.z_axis.w = -0.05;
        let skin = Skin {
            joints: vec![1, 2],
            inverse_binds: vec![
                Mat4::from_scale(Vec3::splat(2.0)) * Mat4::from_translation(-Vec3::X),
                projective,
            ],
        };
        let kinds = [
            [1.0, 0.0, 0.0, 0.0],
            [-1.0, 2.0, 0.0, 0.0],
            [f32::NAN, 1.0, 0.0, 0.0],
            [3.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
            [-1.0, -1.0, 0.0, 0.0],
            [f32::INFINITY, 0.5, 0.0, 0.0],
            [0.5, 0.5, 0.0, 0.0],
        ];
        // Enough vertices to part each joint's into several leaves.
        let positions: Vec<[f32; 3]> = (0..80)
            .map(|i: u32| {
                let scattered = |by: u32, of: u32| (i * by % of) as f32 / of as f32 * 2.0 - 1.0;
                [scattered(37, 11) * 2.0, i as f32 * 0.05, scattered(53, 7)]
            })
            .collect();
        let weights: Vec<[f32; 4]> = (0..positions.len()).map(|i| kinds[i % 8]).collect();
        let joints = vec![[0, 1, 0, 0]; positions.len()];
        let influences = Influences::new(&skin, &positions, &joints, &weights, LEAF);
        assert!(
            influences.leaves.len() > 2,
            "{} leaves",
            influences.leaves.len()
        );
        for turn in 0..8 {
            let angle = turn as f32 * 0.8;
            let placed = [
                Mat4::from_rotation_x(angle * 0.5) * Mat4::from_translation(Vec3::Z),
                Mat4::from_scale_rotation_translation(
                    Vec3::new(0.5, 2.0, 1.0),
                    Quat::from_rotation_z(angle),
                    Vec3::new(1.0, 0.0, -1.0),
                ),
                Mat4::from_scale_rotation_translation(
                    Vec3::new(3.0, 1.0, 0.25),
                    Quat::from_rotation_x(angle) * Quat::from_rotation_y(0.4),
                    Vec3::Y,
                ),
            ];
            let [low, high] = influences.posed(&placed, 0, &skin);
            let within = 1e-4 * (high - low).max_element();
            for ((&position, &joints), &weights) in positions.iter().zip(&joints).zip(&weights) {
                let moved = skinned(&skin, &placed, position, joints, weights);
                assert!(
                    moved.cmpge(low - within).all() && moved.cmple(high + within).all(),
                    "pose {turn}: {moved} of weights {weights:?} in {low}..{high}"
                );
            }
        }
        let rest = (positions.iter()).fold(EMPTY, |rest, &p| union(rest, [Vec3::from_array(p); 2]));
        let flat = [
            Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0)),
            Mat4::IDENTITY,
            Mat4::IDENTITY,
        ];
        assert_eq!(influences.posed(&flat, 0, &skin), rest);
    }
}
