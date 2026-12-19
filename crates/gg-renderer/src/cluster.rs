//! Clustered lighting: the frame's lights binned into clusters of the view on the GPU.
//!
//! The view is cut into tiles across and down, and into slices along its depth. Each lit fragment
//! then shades by its cluster's lights, not every light. `shaders/clusters.slang` bins the lights
//! and `shaders/model.slang` reads them.
//!
//! It follows Olsson, Billeter and Assarsson, "Clustered Deferred and Forward Shading", HPG 2012.
//! Slices grow exponentially with depth under perspective.

use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::label;
use gg_core::math::{Mat4, Vec3, Vec4, libm};
use gg_gpu::{BufferId, ComputePipeline, Device, Frame, Graph, PassId};

use crate::draws::too_many;
use crate::light::GpuLight;
use crate::{Projection, RenderLight, RenderLightKind, Viewpoint};

pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/clusters.spv"));

/// The view's tiles across and down, and its slices along its depth.
const ACROSS: u32 = 16;
const DOWN: u32 = 9;
const SLICES: u32 = 24;
const CLUSTERS: u32 = ACROSS * DOWN * SLICES;

/// The most lights a frame keeps.
///
/// It bounds the clusters' buffer to about 2 MiB, the binning to 14 million tests of a light
/// against a cluster, and a fragment's shading to as many lights. Past it, a frame keeps the
/// shadows' caster, then directional lights, then those nearest the view.
pub(crate) const MAX_LIGHTS: usize = 4096;

/// The shadows' caster: its index among the lights, its unit direction and its shadow distance, as
/// [`shadow::caster`](crate::shadow::caster) finds it.
pub(crate) type Caster = (usize, Vec3, f32);

/// The frame's lights as shaders read them, and the binning pipeline.
pub(crate) struct Lighting {
    binning: Option<ComputePipeline>,
    chosen: Chosen,
}

/// The frame's lights as shaders read them, chosen and ordered on the CPU.
///
/// Its lists are kept between frames, so a frame with no more lights than the last allocates
/// nothing.
#[derive(Default)]
struct Chosen {
    /// The lights kept that are [`RenderLight::everywhere`] first, then the rest, each in the
    /// frame's order.
    lights: Vec<GpuLight>,
    everywhere: u32,
    /// How far ahead of the view the farthest binned light reaches. A perspective's slices end
    /// there.
    reach: f32,
    /// The shadows' caster, by its index among `lights`.
    caster: Option<(u32, Vec3, f32)>,
    /// The kept lights' indices among the frame's, in order. Past [`MAX_LIGHTS`], it first holds
    /// each light's [`rank`] above its index.
    kept: Vec<u64>,
    /// Whether a frame past [`MAX_LIGHTS`] was warned of.
    capped: AtomicBool,
}

/// What orders `light` for keeping past [`MAX_LIGHTS`], least first.
///
/// The shadows' caster (`casts`) comes first, then directional lights. The rest follow by how far
/// `eye` is from where each reaches, nearest first: its range's sphere, or its position for a
/// light without a range. A distance that isn't a number counts as the farthest.
fn rank(light: &RenderLight, casts: bool, eye: Vec3) -> u32 {
    if casts {
        return 0;
    }
    if light.kind == RenderLightKind::Directional {
        return 1;
    }
    let reach = match light.range {
        Some(range) if !light.everywhere() => range,
        _ => 0.0,
    };
    let gap = (light.position - eye).length() - reach;
    // Written so a NaN never counts as near, as `f32::max` would make it.
    let gap = if gap.is_nan() {
        f32::INFINITY
    } else if gap > 0.0 {
        gap
    } else {
        0.0
    };
    // A float from 0 to infinity orders as its bits do, and 2 more fits.
    2 + gap.to_bits()
}

impl Chosen {
    /// Keeps at most [`MAX_LIGHTS`] of `lights`, and orders them as shaders read them. Finds how
    /// far ahead of `viewpoint` the binned ones reach, and where `caster` is among them.
    ///
    /// `caster` is among `lights`. Past the cap it warns `renderer.too_many_draws` once a run.
    ///
    /// # Panics
    ///
    /// - There are 2^32 lights or more.
    fn order(&mut self, lights: &[RenderLight], caster: Option<Caster>, viewpoint: &Viewpoint) {
        let count = u32::try_from(lights.len()).expect("fewer than 2^32 lights");
        let eye = viewpoint.position.as_vec3();
        let casts = caster.map(|(i, ..)| i);
        self.kept.clear();
        if lights.len() > MAX_LIGHTS {
            let ranked = (lights.iter().enumerate())
                .map(|(i, light)| u64::from(rank(light, casts == Some(i), eye)) << 32 | i as u64);
            self.kept.extend(ranked);
            self.kept.select_nth_unstable(MAX_LIGHTS - 1);
            self.kept.truncate(MAX_LIGHTS);
            for kept in &mut self.kept {
                *kept &= u64::from(u32::MAX);
            }
            self.kept.sort_unstable();
            let past = "it keeps the shadows' caster, directional lights, then the nearest";
            too_many(
                &self.capped,
                "lights",
                (MAX_LIGHTS as u64, count.into()),
                past,
            );
        } else {
            self.kept.extend(0..u64::from(count));
        }
        let ahead = viewpoint.rotation * Vec3::NEG_Z;
        self.lights.clear();
        self.caster = None;
        self.reach = f32::MIN;
        for everywhere in [true, false] {
            for &i in &self.kept {
                let (i, light) = (i as usize, &lights[i as usize]);
                if light.everywhere() != everywhere {
                    continue;
                }
                if let Some((cast, direction, distance)) = caster
                    && cast == i
                {
                    self.caster = Some((self.lights.len() as u32, direction, distance));
                }
                self.lights.push(GpuLight::new(light));
                if !everywhere {
                    let range = light.range.expect("a light that's binned has a range");
                    let reach = ahead.dot(light.position - eye) + range;
                    self.reach = self.reach.max(reach);
                }
            }
            if everywhere {
                self.everywhere = self.lights.len() as u32;
            }
        }
    }
}

/// The clusters' buffer in a frame's graph, and the pass that copies the lights to the buffer's
/// front and bins them.
pub(crate) struct ClusterPlan {
    pub(crate) buffer: BufferId,
    pass: PassId,
    /// Each cluster's words, a bit per binned light.
    words: u32,
    /// The light copies' words. The clusters start after them.
    bits: u32,
}

/// `Clusters` in `shaders/mesh.slang`, field for field. `Clusters` documents the fields.
///
/// The default has no clusters, so every fragment shades by every light.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct ClusterData {
    everywhere: u32,
    words: u32,
    bits: u32,
    x: Vec4,
    y: Vec4,
    w: Vec4,
    depth: Vec4,
    slice_scale: f32,
    slice_bias: f32,
    perspective: u32,
    across: u32,
    down: u32,
    slices: u32,
    unused: u32,
}

const _: () = {
    assert!(offset_of!(ClusterData, everywhere) == 0);
    assert!(offset_of!(ClusterData, x) == 12);
    assert!(offset_of!(ClusterData, y) == 28);
    assert!(offset_of!(ClusterData, w) == 44);
    assert!(offset_of!(ClusterData, depth) == 60);
    assert!(offset_of!(ClusterData, slice_scale) == 76);
    assert!(offset_of!(ClusterData, unused) == 100);
    assert!(size_of::<ClusterData>() == 104);
};

/// `BinPush` in `shaders/clusters.slang`.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct BinPush {
    right: Vec4,
    up: Vec4,
    ahead: Vec4,
    lights: u64,
    copies: u64,
    clusters: u64,
    first: u32,
    count: u32,
    words: u32,
    across: u32,
    down: u32,
    slices: u32,
    x_scale: f32,
    y_scale: f32,
    slice_scale: f32,
    slice_bias: f32,
    perspective: u32,
    light_words: u32,
}

const _: () = {
    assert!(offset_of!(BinPush, right) == 0);
    assert!(offset_of!(BinPush, up) == 16);
    assert!(offset_of!(BinPush, ahead) == 32);
    assert!(offset_of!(BinPush, lights) == 48);
    assert!(offset_of!(BinPush, copies) == 56);
    assert!(offset_of!(BinPush, clusters) == 64);
    assert!(offset_of!(BinPush, first) == 72);
    assert!(offset_of!(BinPush, light_words) == 116);
    assert!(size_of::<BinPush>() == 120);
    assert!(size_of::<BinPush>() <= 128);
};

impl Lighting {
    pub(crate) fn new() -> Self {
        Self {
            binning: None,
            chosen: Chosen::default(),
        }
    }

    pub(crate) fn has_pipeline(&self) -> bool {
        self.binning.is_some()
    }

    pub(crate) fn make_pipeline(device: &Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(device, "light clusters", SPIRV, c"bin_main")
    }

    pub(crate) fn install_pipeline(&mut self, binning: ComputePipeline) {
        self.binning = Some(binning);
    }

    /// Keeps at most [`MAX_LIGHTS`] of `lights` and orders them as shaders read them. Finds how far
    /// ahead of `viewpoint` the binned ones reach, and where the shadows' `caster` is among them.
    ///
    /// `caster` is among `lights`. Past the cap it warns `renderer.too_many_draws` once a run.
    ///
    /// # Panics
    ///
    /// - There are 2^32 lights or more.
    pub(crate) fn order(
        &mut self,
        lights: &[RenderLight],
        caster: Option<Caster>,
        viewpoint: &Viewpoint,
    ) {
        let _zone = gg_core::zone!();
        self.chosen.order(lights, caster, viewpoint);
    }

    pub(crate) fn lights(&self) -> &[GpuLight] {
        &self.chosen.lights
    }

    /// The shadows' caster among [`Lighting::lights`], as the last [`Lighting::order`] found it:
    /// its index as shaders read the lights, its unit direction and its shadow distance.
    pub(crate) fn caster(&self) -> Option<(u32, Vec3, f32)> {
        self.chosen.caster
    }

    /// Declares the clusters' buffer and their pass in `graph`, if a light is binned. The pass runs
    /// on the compute queue, beside the graphics passes declared between it and the first reader.
    ///
    /// # Panics
    ///
    /// - The light copies take 2^32 words or more.
    pub(crate) fn plan(&self, graph: &mut Graph) -> Option<ClusterPlan> {
        let binned = self.chosen.lights.len() as u32 - self.chosen.everywhere;
        if binned == 0 {
            return None;
        }
        let words = binned.div_ceil(32);
        let bits = size_of_val(self.chosen.lights.as_slice()) / 4;
        let bits = u32::try_from(bits).expect("the lights' copies take fewer than 2^32 words");
        let bytes = (u64::from(bits) + u64::from(CLUSTERS) * (2 + u64::from(words))) * 4;
        let buffer = graph.buffer("light clusters", bytes);
        let pass = (graph.compute(label!("light clusters")).on_compute_queue())
            .write_buffer(buffer)
            .add();
        Some(ClusterPlan {
            buffer,
            pass,
            words,
            bits,
        })
    }

    /// Records `plan`'s pass as the frame's next.
    ///
    /// The pass copies the lights from `lights`, where the frame uploaded them, to the buffer's
    /// front. It bins them for `viewpoint` at `aspect` (width over height). Returns the lights'
    /// address for the view's shaders (the copies) and the clusters' data. Without a plan, returns
    /// `lights` and no clusters.
    pub(crate) fn bin(
        &self,
        frame: &mut Frame<'_>,
        plan: Option<&ClusterPlan>,
        lights: u64,
        viewpoint: &Viewpoint,
        aspect: f32,
    ) -> (u64, ClusterData) {
        let Some(plan) = plan else {
            let data = ClusterData {
                everywhere: self.chosen.everywhere,
                ..ClusterData::default()
            };
            return (lights, data);
        };
        let mut pass = frame.compute(plan.pass);
        let copies = pass.address(plan.buffer);
        let data = ClusterData {
            words: plan.words,
            bits: plan.bits,
            ..clusters(self.chosen.everywhere, self.chosen.reach, viewpoint, aspect)
        };
        let projection = viewpoint.projection_matrix(aspect);
        let view =
            Mat4::from_rotation_translation(viewpoint.rotation, viewpoint.position.as_vec3())
                .inverse();
        let push = BinPush {
            right: view.row(0),
            up: view.row(1),
            ahead: data.depth,
            lights,
            copies,
            clusters: copies + u64::from(plan.bits) * 4,
            first: self.chosen.everywhere,
            count: self.chosen.lights.len() as u32 - self.chosen.everywhere,
            words: plan.words,
            across: ACROSS,
            down: DOWN,
            slices: SLICES,
            // Both projections are symmetric, so view-space X and Y are clip space's over these,
            // times the depth with perspective.
            x_scale: 1.0 / projection.x_axis.x,
            y_scale: 1.0 / projection.y_axis.y,
            slice_scale: data.slice_scale,
            slice_bias: data.slice_bias,
            perspective: data.perspective,
            light_words: plan.bits,
        };
        let binning = self
            .binning
            .as_ref()
            .expect("light cluster pipeline prepared before frame");
        pass.set_pipeline(binning);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([CLUSTERS, 1, 1]);
        (copies, data)
    }
}

/// Returns the clusters for `viewpoint` at `aspect`, without their words.
///
/// Tiles follow the projection. With perspective, slices grow exponentially from the near plane to
/// `reach`, or to twice the near distance if that's farther. Without perspective, slices are even
/// from near to far.
fn clusters(everywhere: u32, reach: f32, viewpoint: &Viewpoint, aspect: f32) -> ClusterData {
    let clip = viewpoint.view_projection(aspect);
    let [x, y, _, w] = [0, 1, 2, 3].map(|row| clip.row(row));
    let ahead = viewpoint.rotation * Vec3::NEG_Z;
    let slices = SLICES as f32;
    let (slice_scale, slice_bias, perspective) = match viewpoint.projection {
        Projection::Perspective { near, .. } => {
            let far = reach.max(2.0 * near);
            let scale = slices / libm::log2f(far / near);
            (scale, -libm::log2f(near) * scale, 1)
        }
        Projection::Orthographic { near, far, .. } => {
            let (near, far) = (near.min(far), near.max(far));
            let scale = slices / (far - near);
            (scale, -near * scale, 0)
        }
    };
    ClusterData {
        everywhere,
        words: 0,
        bits: 0,
        // Maps clip space's -1..1 onto 0..tiles across, and down, because its Y points down.
        x: (x + w) * (0.5 * ACROSS as f32),
        y: (y + w) * (0.5 * DOWN as f32),
        w,
        depth: ahead.extend(-ahead.dot(viewpoint.position.as_vec3())),
        slice_scale,
        slice_bias,
        perspective,
        across: ACROSS,
        down: DOWN,
        slices: SLICES,
        unused: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use gg_core::math::{DVec3, Quat};

    use super::*;

    /// Where `data` puts `p`: tile across, down, and slice. It finds them like `cluster` in
    /// `shaders/model.slang`.
    fn placed(data: &ClusterData, p: Vec3) -> [f32; 3] {
        let q = p.extend(1.0);
        let w = data.w.dot(q);
        let depth = data.depth.dot(q);
        let along = if data.perspective == 1 {
            libm::log2f(depth)
        } else {
            depth
        };
        [
            data.x.dot(q) / w,
            data.y.dot(q) / w,
            along * data.slice_scale + data.slice_bias,
        ]
    }

    fn near_to(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)
    }

    /// A point light at `position`, reaching `range`.
    fn point(position: Vec3, range: Option<f32>) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Point,
            position,
            direction: Vec3::NEG_Z,
            color: Vec3::ONE,
            range,
            shadow_distance: None,
        }
    }

    /// A directional light, casting shadows if `distance` is given.
    fn directional(distance: Option<f32>) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Directional,
            shadow_distance: distance,
            ..point(Vec3::ZERO, None)
        }
    }

    /// The caster found among `lights`, as the frame finds it.
    fn caster_of(lights: &[RenderLight]) -> Option<Caster> {
        crate::shadow::caster(lights)
    }

    /// Up to the cap, a frame keeps every light, as shaders read them, the caster where
    /// `shader_index` puts it.
    ///
    /// Past it, of 4,196 lights it keeps 4,096: the caster, the other directional lights, then the
    /// lights nearest the eye, each list in the frame's order. A light at NaN is never the nearest.
    /// The binned lights reach as far as the kept ones do. It warns once a run.
    #[test]
    fn a_frame_keeps_the_caster_directional_lights_then_the_nearest() {
        let viewpoint = Viewpoint {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: FRAC_PI_2,
                near: 0.1,
            },
        };
        let ahead = |i: usize| Vec3::new(0.0, 0.0, -(i as f32));
        let mut chosen = Chosen::default();
        let few = [
            point(ahead(3), Some(1.0)),
            directional(None),
            point(ahead(2), None),
            directional(Some(50.0)),
            point(ahead(4), Some(2.0)),
        ];
        chosen.order(&few, caster_of(&few), &viewpoint);
        for (i, light) in few.iter().enumerate() {
            let at = crate::light::shader_index(&few, i) as usize;
            assert_eq!(chosen.lights[at], GpuLight::new(light), "light {i}");
        }
        assert_eq!(chosen.everywhere, 3);
        let at = crate::light::shader_index(&few, 3);
        assert_eq!(chosen.caster, Some((at, Vec3::NEG_Z, 50.0)));
        assert_eq!(chosen.reach, 6.0, "the light at 4, reaching 2");
        assert!(!chosen.capped.load(std::sync::atomic::Ordering::Relaxed));

        // A light at NaN first, binned lights ever farther, then the caster last. Lights with no
        // range at 10 and a directional light at 50 light everywhere. The counts are the cap's,
        // written out, so a cap raised or dropped fails.
        const KEPT: usize = 4096;
        let count = KEPT + 100;
        let mut many: Vec<_> = (0..count).map(|i| point(ahead(i), Some(0.5))).collect();
        many[0].position = Vec3::NAN;
        many[10].range = None;
        many[50] = directional(None);
        many[count - 1] = directional(Some(50.0));
        chosen.order(&many, caster_of(&many), &viewpoint);
        let everywhere = [10, 50, count - 1].map(|i| GpuLight::new(&many[i]));
        assert_eq!(chosen.lights[..3], everywhere);
        assert_eq!(
            (chosen.everywhere, chosen.caster.map(|(at, ..)| at)),
            (3, Some(2))
        );
        let nearest: Vec<_> = (1..count - 1)
            .filter(|i| ![10, 50].contains(i))
            .take(KEPT - 3)
            .collect();
        let binned: Vec<_> = nearest.iter().map(|&i| GpuLight::new(&many[i])).collect();
        assert_eq!(chosen.lights.len(), KEPT);
        assert!(chosen.lights[3..] == binned[..], "the nearest, in order");
        let farthest = *nearest.last().expect("lights kept");
        assert_eq!(chosen.reach, farthest as f32 + 0.5);
        assert!(chosen.capped.load(std::sync::atomic::Ordering::Relaxed));
    }

    /// The clusters span the view: its top left is at the first tile, its bottom right past the
    /// last. With perspective, the near plane is at the first slice, and the lights' reach (at
    /// least twice the near distance) is past the last. Each doubling of distance gets the same
    /// number of slices. Without perspective, near to far is cut in even slices.
    #[test]
    fn clusters_span_the_view() {
        let aspect = 16.0 / 9.0;
        let viewpoint = Viewpoint {
            position: DVec3::new(1.0, 2.0, 3.0),
            rotation: Quat::from_rotation_y(0.5),
            projection: Projection::Perspective {
                fov: FRAC_PI_2,
                near: 0.5,
            },
        };
        let ahead = viewpoint.rotation * Vec3::NEG_Z;
        let right = viewpoint.rotation * Vec3::X;
        let up = viewpoint.rotation * Vec3::Y;
        // A quarter turn from bottom to top: at a distance ahead, the view reaches as far up, and
        // `aspect` times as far across.
        let seen = |depth: f32, across: f32, upward: f32| {
            let off = right * (across * depth * aspect) + up * (upward * depth);
            viewpoint.position.as_vec3() + ahead * depth + off
        };
        let data = clusters(3, 32.0, &viewpoint, aspect);
        assert_eq!(data.everywhere, 3);
        assert!(near_to(
            placed(&data, seen(0.5, -1.0, 1.0)),
            [0.0, 0.0, 0.0]
        ));
        assert!(near_to(
            placed(&data, seen(32.0, 1.0, -1.0)),
            [16.0, 9.0, 24.0]
        ));
        // Six doublings from 0.5 to 32, four slices each: twelve slices in, three doublings.
        assert!(near_to(
            placed(&data, seen(4.0, 0.0, 0.0)),
            [8.0, 4.5, 12.0]
        ));
        let short = clusters(0, 0.6, &viewpoint, aspect);
        assert!(near_to(
            placed(&short, seen(1.0, 0.0, 0.0)),
            [8.0, 4.5, 24.0]
        ));
        let orthographic = Viewpoint {
            projection: Projection::Orthographic {
                height: 4.0,
                near: -2.0,
                far: 10.0,
            },
            ..viewpoint
        };
        let seen = |depth: f32, across: f32, upward: f32| {
            let off = right * (across * 2.0 * aspect) + up * (upward * 2.0);
            viewpoint.position.as_vec3() + ahead * depth + off
        };
        let data = clusters(0, 32.0, &orthographic, aspect);
        assert!(near_to(
            placed(&data, seen(-2.0, -1.0, 1.0)),
            [0.0, 0.0, 0.0]
        ));
        assert!(near_to(
            placed(&data, seen(10.0, 1.0, -1.0)),
            [16.0, 9.0, 24.0]
        ));
        assert!(near_to(
            placed(&data, seen(4.0, 0.0, 0.0)),
            [8.0, 4.5, 12.0]
        ));
    }
}
