//! Skinning: a compute pass before the frame draws (`shaders/skin.slang`).
//!
//! It moves the vertices of each skinned mesh in [`Draws::skin`] by its joints' matrices into the
//! frame's own buffer. The mesh's draws read them there instead. Each mesh moves into its own part,
//! with its header copied first, so draws read it like any mesh's buffer. Each separately posed
//! instance is a mesh of its own.
//!
//! A skinned mesh has no meshlets, because its joints would leave their bounds behind. So it draws
//! by its indices, outside the visibility buffer. When the previous consecutive frame skinned the
//! same mesh with the same source buffer and joint count, the pass also packs each vertex's
//! previous-frame local position after its vertices so draws compute per-vertex limb motion.

use std::collections::HashMap;
use std::mem::offset_of;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::label;
use gg_core::math::Mat4;
use gg_gpu::{BufferId, ComputePipeline, Device, Frame, Graph, PassId};

use crate::draws::too_many;
use crate::mesh::MeshPass;
use crate::{Draws, PackedVertex};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/skin.spv"));

/// Threads per workgroup of `shaders/skin.slang`, a vertex each.
const GROUP: u32 = 64;

/// The most workgroups across a dispatch on every device. A mesh of more vertices moves in several
/// dispatches.
const MOST_GROUPS: u32 = 65_535;

/// How many vertices' room a mesh's header takes: `HEADER_VERTICES` in src/packed.rs.
const HEADER_VERTICES: u64 = 2;

/// Packed previous-frame local position bytes per vertex (two `u32` words: `xy` and `z`).
const PREV_POSITION_BYTES: u64 = 8;

/// Each mesh's part of the buffer starts at a multiple of this many bytes.
const ALIGN: u64 = 16;

/// The most bytes of vertices a frame moves: 512 MiB, some 16 to 22 million vertices.
///
/// Each separately posed instance takes 24 bytes a vertex, plus 8 bytes a vertex when its
/// previous-frame local positions are written, so a world's skins could otherwise take the buffer
/// past the device's limit. The skins past it draw as bound.
const MOST_SKINNED: u64 = 512 << 20;

/// `SkinPush` in `shaders/skin.slang`.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct SkinPush {
    source: u64,
    target: u64,
    joints: u64,
    prev_joints: u64,
    vertices: u32,
    joint_count: u32,
    first: u32,
    has_prev: u32,
}

const _: () = {
    assert!(size_of::<SkinPush>() <= 128);
    assert!(size_of::<SkinPush>() == 48);
    assert!(offset_of!(SkinPush, source) == 0);
    assert!(offset_of!(SkinPush, target) == 8);
    assert!(offset_of!(SkinPush, joints) == 16);
    assert!(offset_of!(SkinPush, prev_joints) == 24);
    assert!(offset_of!(SkinPush, vertices) == 32);
    assert!(offset_of!(SkinPush, joint_count) == 36);
    assert!(offset_of!(SkinPush, first) == 40);
    assert!(offset_of!(SkinPush, has_prev) == 44);
};

/// A mesh's skinning pose kept from the previous submitted frame.
struct PrevSkin {
    mesh: u32,
    source: u64,
    /// `(first, count)` into `Skinning::prev_joints`.
    joints: (u32, u32),
}

/// Read-only view of `Skinning`'s previous-frame pose state for planning.
#[derive(Clone, Copy)]
struct PrevRef<'a> {
    frame: Option<u64>,
    skins: &'a [PrevSkin],
    index: &'a HashMap<u32, u32>,
}

/// Mutable view of `Skinning`'s previous-frame pose state for committing.
struct PrevMut<'a> {
    frame: &'a mut Option<u64>,
    skins: &'a mut Vec<PrevSkin>,
    index: &'a mut HashMap<u32, u32>,
    joints: &'a mut Vec<Mat4>,
}

/// A mesh the frame moves: its handle, buffer, vertex count, its joints' place among the frame's,
/// its previous-frame joints' place if matched, and its part's start in the frame's buffer.
struct Planned {
    mesh: u32,
    source: u64,
    vertices: u32,
    joints: (u32, u32),
    prev_joints: Option<(u32, u32)>,
    offset: u64,
}

/// What the frame's skin pass moves: its buffer and its pass.
pub(crate) struct SkinPlan {
    pub(crate) buffer: BufferId,
    pass: PassId,
}

impl SkinPlan {
    /// The graph buffer holding this frame's skinned vertices, each mesh at its planned byte
    /// offset.
    pub(crate) fn buffer(&self) -> BufferId {
        self.buffer
    }
}

/// The pipeline, the frame's plan and previous-frame poses, kept across frames so they allocate
/// nothing once grown.
pub(crate) struct Skinning {
    pipeline: Option<ComputePipeline>,
    planned: Vec<Planned>,
    /// Whether skins past [`MOST_SKINNED`] were warned of.
    capped: AtomicBool,
    prev_frame: Option<u64>,
    prev_skins: Vec<PrevSkin>,
    prev_index: HashMap<u32, u32>,
    prev_joints: Vec<Mat4>,
    uses_prev: bool,
}

impl Skinning {
    pub(crate) fn new() -> Self {
        Self {
            pipeline: None,
            planned: Vec::new(),
            capped: AtomicBool::new(false),
            prev_frame: None,
            prev_skins: Vec::new(),
            prev_index: HashMap::new(),
            prev_joints: Vec::new(),
            uses_prev: false,
        }
    }

    pub(crate) fn has_pipeline(&self) -> bool {
        self.pipeline.is_some()
    }

    pub(crate) fn make_pipeline(device: &Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(device, "skin", SPIRV, c"skin_main")
    }

    pub(crate) fn install_pipeline(&mut self, pipeline: ComputePipeline) {
        self.pipeline = Some(pipeline);
    }

    /// Declares in `graph` the buffer and pass that move `draws`' skins of `meshes`' skinned,
    /// drawable meshes, in order, if any.
    ///
    /// The pass runs on the graphics queue before the passes that draw. Skins move while their
    /// vertices fit within [`MOST_SKINNED`]. From the first that doesn't fit on, skins draw as
    /// bound, warned of once a run (`renderer.too_many_draws`). Previous-frame pose history is
    /// read-only here and updated only by [`Self::commit`] after submission.
    pub(crate) fn plan(
        &mut self,
        graph: &mut Graph,
        draws: &Draws,
        meshes: &MeshPass,
        frame: u64,
    ) -> Option<SkinPlan> {
        let prev = PrevRef {
            frame: self.prev_frame,
            skins: &self.prev_skins,
            index: &self.prev_index,
        };
        let skinned = |mesh| meshes.skinned_mesh(mesh);
        let (bytes, asked, uses_prev) =
            plan_skins(frame, &draws.skins, skinned, prev, &mut self.planned);
        self.uses_prev = uses_prev;
        if asked > bytes {
            let (what, past) = (
                "bytes of skinned vertices",
                "the skins past it draw as bound",
            );
            too_many(&self.capped, what, (MOST_SKINNED, asked), past);
        }
        if self.planned.is_empty() {
            return None;
        }
        let buffer = graph.buffer("skinned vertices", bytes);
        let pass = graph.compute(label!("skin")).write_buffer(buffer).add();
        Some(SkinPlan { buffer, pass })
    }

    /// Bytes of previous-frame joint matrices uploaded by [`Self::record`] for the current plan.
    pub(crate) fn prev_joints_bytes(&self) -> usize {
        if self.uses_prev {
            size_of_val(self.prev_joints.as_slice())
        } else {
            0
        }
    }

    /// Commits the current frame's planned skins as the previous-frame poses for `frame + 1`.
    ///
    /// Call after `frame.submit()` for frames that ran [`Self::plan`]. Reuses existing capacities
    /// and copies joint matrices only for meshes that fit in `self.planned`.
    pub(crate) fn commit(&mut self, frame: u64, draws: &Draws) {
        commit_skins(
            frame,
            &self.planned,
            &draws.joints,
            PrevMut {
                frame: &mut self.prev_frame,
                skins: &mut self.prev_skins,
                index: &mut self.prev_index,
                joints: &mut self.prev_joints,
            },
        );
    }

    /// Drops previous-frame skinning history so the next frame writes no limb motion.
    pub(crate) fn forget(&mut self) {
        self.prev_frame = None;
    }

    /// The planned skin for `mesh` in this frame's buffer: its source vertex buffer address, its
    /// byte offset (starting at the mesh's header), its vertex count, and its joints' range in
    /// [`Draws::joints`].
    pub(crate) fn planned_skin(&self, mesh: u32) -> Option<(u64, u64, u32, Range<usize>)> {
        find_planned(&self.planned, mesh)
    }

    /// Records `plan`'s pass as the frame's next, moving each planned mesh by its joints' matrices
    /// in `draws`.
    ///
    /// `meshes`' draws then read each mesh where it moved. Without a plan, they read their own.
    pub(crate) fn record(
        &self,
        frame: &mut Frame<'_>,
        plan: Option<&SkinPlan>,
        draws: &Draws,
        meshes: &mut MeshPass,
    ) -> Result<()> {
        let Some(plan) = plan else {
            meshes.set_skinned(std::iter::empty());
            return Ok(());
        };
        let mut pass = frame.compute(plan.pass);
        let base = pass.address(plan.buffer);
        let joints = pass.upload(bytemuck::cast_slice(&draws.joints))?.address();
        let prev_joints = if self.uses_prev {
            pass.upload(bytemuck::cast_slice(&self.prev_joints))?
                .address()
        } else {
            0
        };
        let matrix_bytes = size_of::<Mat4>() as u64;
        let pipeline = self
            .pipeline
            .as_ref()
            .expect("skin pipeline prepared before frame");
        pass.set_pipeline(pipeline);
        for planned in &self.planned {
            let (first_joint, joint_count) = planned.joints;
            let (prev_joints_addr, has_prev) = match planned.prev_joints {
                Some((prev_first, _)) => (prev_joints + u64::from(prev_first) * matrix_bytes, 1),
                None => (0, 0),
            };
            let mut first = 0;
            while first < planned.vertices {
                let groups = (planned.vertices - first).div_ceil(GROUP).min(MOST_GROUPS);
                let push = SkinPush {
                    source: planned.source,
                    target: base + planned.offset,
                    joints: joints + u64::from(first_joint) * matrix_bytes,
                    prev_joints: prev_joints_addr,
                    vertices: planned.vertices,
                    joint_count,
                    first,
                    has_prev,
                };
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([groups, 1, 1]);
                first += groups * GROUP;
            }
        }
        drop(pass);
        meshes.set_skinned(
            (self.planned.iter()).map(|planned| (planned.mesh, base + planned.offset)),
        );
        Ok(())
    }
}

/// Looks up a matching previous-frame pose for `(mesh, source, joint_count)`.
fn find_prev(prev: PrevRef<'_>, mesh: u32, source: u64, joint_count: u32) -> Option<(u32, u32)> {
    let &slot = prev.index.get(&mesh)?;
    let entry = prev.skins.get(slot as usize)?;
    (entry.mesh == mesh
        && entry.source == source
        && entry.joints.1 == joint_count
        && joint_count > 0)
        .then_some(entry.joints)
}

/// Plans into `planned` each of `skins` whose mesh `skinned` gives as drawable, with its vertices
/// and their count, each moving into its own part of the frame's buffer.
///
/// When `prev` holds the immediately preceding frame (`prev.frame + 1 == frame`) and a matching
/// `(mesh, source, joint_count)`, the slice reserves an extra 8 bytes per vertex after the packed
/// vertices for previous-frame local positions. It plans skins while the buffer stays within
/// [`MOST_SKINNED`]. Returns `(bytes, asked, uses_prev)`.
fn plan_skins(
    frame: u64,
    skins: &[(u32, Range<usize>)],
    skinned: impl Fn(u32) -> Option<(u64, u32)>,
    prev: PrevRef<'_>,
    planned: &mut Vec<Planned>,
) -> (u64, u64, bool) {
    planned.clear();
    let consecutive = prev.frame.and_then(|f| f.checked_add(1)) == Some(frame);
    let (mut bytes, mut asked) = (0, 0);
    let mut uses_prev = false;
    for (mesh, joints) in skins {
        let Some((source, vertices)) = skinned(*mesh) else {
            continue;
        };
        let at = |index: usize| u32::try_from(index).expect("fewer than 2^32 joints a frame");
        let joint_count = at(joints.end - joints.start);
        let prev_joints = consecutive
            .then(|| find_prev(prev, *mesh, source, joint_count))
            .flatten();
        let offset = asked;
        let base_size = (HEADER_VERTICES + u64::from(vertices)) * size_of::<PackedVertex>() as u64;
        let prev_size = if prev_joints.is_some() {
            u64::from(vertices) * PREV_POSITION_BYTES
        } else {
            0
        };
        asked = (offset + base_size + prev_size).next_multiple_of(ALIGN);
        // What's asked only grows, so the skins planned are those before the first past it.
        if asked > MOST_SKINNED {
            continue;
        }
        bytes = asked;
        uses_prev |= prev_joints.is_some();
        planned.push(Planned {
            mesh: *mesh,
            source,
            vertices,
            joints: (at(joints.start), joint_count),
            prev_joints,
            offset,
        });
    }
    (bytes, asked, uses_prev)
}

/// Copies `planned` skins' joint matrices from `joints` into `prev`, reusing allocations.
fn commit_skins(frame: u64, planned: &[Planned], joints: &[Mat4], prev: PrevMut<'_>) {
    prev.skins.clear();
    prev.index.clear();
    prev.joints.clear();
    if planned.is_empty() {
        *prev.frame = None;
        return;
    }
    *prev.frame = Some(frame);
    for entry in planned {
        let first = entry.joints.0 as usize;
        let count = entry.joints.1 as usize;
        let prev_first = u32::try_from(prev.joints.len()).expect("fewer than 2^32 joints a frame");
        prev.joints.extend_from_slice(&joints[first..first + count]);
        let slot = u32::try_from(prev.skins.len()).expect("fewer than 2^32 skinned meshes a frame");
        prev.skins.push(PrevSkin {
            mesh: entry.mesh,
            source: entry.source,
            joints: (prev_first, entry.joints.1),
        });
        prev.index.insert(entry.mesh, slot);
    }
}

/// Looks up the last planned skin for `mesh` in `planned`, matching [`MeshPass::set_skinned`].
fn find_planned(planned: &[Planned], mesh: u32) -> Option<(u64, u64, u32, Range<usize>)> {
    let entry = planned.iter().rev().find(|entry| entry.mesh == mesh)?;
    let start = entry.joints.0 as usize;
    let end = start + entry.joints.1 as usize;
    Some((entry.source, entry.offset, entry.vertices, start..end))
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec3;

    use super::*;

    /// A frame moves skins while their vertices fit within [`MOST_SKINNED`], each from a multiple
    /// of [`ALIGN`]. From the first that doesn't fit on, skins draw as bound.
    #[test]
    fn skinning_stops_at_its_most_bytes() {
        // Meshes 0, 1 and 2 are skinned, of 10, 12 million and 12 million vertices. Mesh 3 isn't
        // drawable.
        let skinned = |mesh: u32| match mesh {
            0 => Some((100, 10)),
            1 | 2 => Some((200 + u64::from(mesh), 12_000_000)),
            _ => None,
        };
        let skins = [(0, 0..1), (3, 1..2), (1, 2..4), (2, 4..5), (0, 5..6)];
        let empty = HashMap::new();
        let no_prev = PrevRef {
            frame: None,
            skins: &[],
            index: &empty,
        };
        let mut planned = Vec::new();
        let (bytes, asked, uses_prev) = plan_skins(1, &skins, skinned, no_prev, &mut planned);
        assert!(!uses_prev);
        let [small, large] = [12, 12_000_002].map(|vertices| vertices * 24);
        let parts: Vec<_> = (planned.iter())
            .map(|planned| (planned.mesh, planned.source, planned.joints, planned.offset))
            .collect();
        assert_eq!(parts, [(0, 100, (0, 1), 0), (1, 201, (2, 2), small)]);
        assert_eq!(bytes, small + large);
        assert!(bytes <= MOST_SKINNED);
        assert_eq!(asked, small + 2 * large + small);
        assert_eq!(find_planned(&planned, 0), Some((100, 0, 10, 0..1)));
        assert_eq!(
            find_planned(&planned, 1),
            Some((201, small, 12_000_000, 2..4))
        );
        assert_eq!(find_planned(&planned, 2), None);
        assert_eq!(find_planned(&planned, 3), None);

        // When a mesh appears more than once and both fit, the last entry wins.
        let dup = [(0, 0..2), (0, 2..5)];
        plan_skins(1, &dup, skinned, no_prev, &mut planned);
        assert_eq!(find_planned(&planned, 0), Some((100, small, 10, 2..5)));
    }

    /// Previous-frame pose tracking reserves +8 bytes/vertex on consecutive frames, enforces
    /// frame continuity, cap exclusion, `forget()`, and source/joint-count invalidation.
    #[test]
    fn previous_poses_size_continuity_invalidation_and_forget() {
        let mut planned = Vec::new();
        let mut prev_frame = None;
        let mut prev_skins = Vec::new();
        let mut prev_index = HashMap::new();
        let mut prev_joints = Vec::new();

        let mat = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let frame1_joints = [mat(1.0), mat(2.0), mat(3.0), mat(4.0)];
        // Mesh 0: 10 vertices (even), Mesh 1: 11 vertices (odd, tests 16-byte alignment),
        // Mesh 2: 25M vertices (exceeds MOST_SKINNED even without previous-frame positions).
        let skinned = |mesh: u32| match mesh {
            0 => Some((1000, 10)),
            1 => Some((2000, 11)),
            2 => Some((3000, 25_000_000)),
            3 => Some((4000, 5)),
            _ => None,
        };
        let frame1_skins = [(0, 0..2), (1, 2..3), (2, 3..4)];
        let prev_ref = PrevRef {
            frame: prev_frame,
            skins: &prev_skins,
            index: &prev_index,
        };
        let (bytes1, _, uses_prev1) =
            plan_skins(10, &frame1_skins, skinned, prev_ref, &mut planned);
        assert!(!uses_prev1);
        // Mesh 0: (2 + 10) * 24 = 288 (aligned to 16).
        // Mesh 1: (2 + 11) * 24 = 312 -> aligned to 320.
        // Mesh 2: exceeds MOST_SKINNED, excluded.
        assert_eq!(bytes1, 288 + 320);
        assert_eq!(planned.len(), 2);
        assert_eq!(planned[0].prev_joints, None);
        assert_eq!(planned[1].prev_joints, None);

        // `plan_skins` is submit-atomic: uncommitted history stays empty.
        assert_eq!(prev_frame, None);
        assert!(prev_skins.is_empty());

        // Commit frame 10: only planned meshes (0 and 1, not capped mesh 2) are stored.
        commit_skins(
            10,
            &planned,
            &frame1_joints,
            PrevMut {
                frame: &mut prev_frame,
                skins: &mut prev_skins,
                index: &mut prev_index,
                joints: &mut prev_joints,
            },
        );
        assert_eq!(prev_frame, Some(10));
        assert_eq!(prev_skins.len(), 2);
        assert_eq!(prev_joints, [mat(1.0), mat(2.0), mat(3.0)]);

        // Consecutive frame 11: meshes 0 and 1 match prev (+8 B/v), mesh 3 is new (no prev),
        // and previously-capped mesh 2 has no prev either.
        let frame2_skins = [(0, 0..2), (1, 2..3), (3, 3..4)];
        let prev_ref = PrevRef {
            frame: prev_frame,
            skins: &prev_skins,
            index: &prev_index,
        };
        let (bytes2, _, uses_prev2) =
            plan_skins(11, &frame2_skins, skinned, prev_ref, &mut planned);
        assert!(uses_prev2);
        // Mesh 0: 288 + 10 * 8 = 368 (multiple of 16).
        // Mesh 1: 312 + 11 * 8 = 400 (multiple of 16).
        // Mesh 3: (2 + 5) * 24 = 168 -> aligned to 176.
        assert_eq!(bytes2, 368 + 400 + 176);
        assert_eq!(planned[0].offset, 0);
        assert_eq!(planned[0].prev_joints, Some((0, 2)));
        assert_eq!(planned[1].offset, 368);
        assert_eq!(planned[1].prev_joints, Some((2, 1)));
        assert_eq!(planned[2].offset, 368 + 400);
        assert_eq!(planned[2].prev_joints, None);

        // Non-consecutive frames (same frame 10, skipped frame 12, and u64::MAX wrap) do not use
        // previous poses.
        for non_consecutive in [10, 12] {
            let (bytes, _, uses_prev) = plan_skins(
                non_consecutive,
                &frame2_skins,
                skinned,
                prev_ref,
                &mut planned,
            );
            assert!(!uses_prev);
            assert_eq!(bytes, 288 + 320 + 176);
            assert!(planned.iter().all(|entry| entry.prev_joints.is_none()));
        }
        let max_prev = PrevRef {
            frame: Some(u64::MAX),
            skins: &prev_skins,
            index: &prev_index,
        };
        let (_, _, uses_prev_wrap) = plan_skins(0, &frame2_skins, skinned, max_prev, &mut planned);
        assert!(!uses_prev_wrap);

        // Source address change invalidates mesh 0; joint count change invalidates mesh 1.
        let changed_source = |mesh: u32| match mesh {
            0 => Some((9999, 10)),
            1 => Some((2000, 11)),
            _ => None,
        };
        let changed_joints = [(0, 0..2), (1, 2..4)];
        let (bytes_inv, _, uses_prev_inv) =
            plan_skins(11, &changed_joints, changed_source, prev_ref, &mut planned);
        assert!(!uses_prev_inv);
        assert_eq!(bytes_inv, 288 + 320);
        assert_eq!(planned[0].prev_joints, None);
        assert_eq!(planned[1].prev_joints, None);

        // `forget()` (`prev_frame = None`) drops history while keeping capacities.
        let cap_skins = prev_skins.capacity();
        let cap_joints = prev_joints.capacity();
        prev_frame = None;
        let forgotten = PrevRef {
            frame: prev_frame,
            skins: &prev_skins,
            index: &prev_index,
        };
        let (bytes_forgot, _, uses_prev_forgot) =
            plan_skins(11, &frame2_skins, skinned, forgotten, &mut planned);
        assert!(!uses_prev_forgot);
        assert_eq!(bytes_forgot, 288 + 320 + 176);
        assert_eq!(prev_skins.capacity(), cap_skins);
        assert_eq!(prev_joints.capacity(), cap_joints);

        // Cap exclusion when +8 B/v pushes a mesh past MOST_SKINNED: 18M vertices fits at 24 B/v
        // (432,000,048 <= 536,870,912) on frame 20, but with +8 B/v on frame 21 (576,000,048 >
        // 536,870,912) it is excluded and does not mark `uses_prev`.
        let huge = |mesh: u32| match mesh {
            0 => Some((100, 10)),
            1 => Some((200, 18_000_000)),
            _ => None,
        };
        let huge_skins = [(1, 0..1)];
        let (bytes_fit, _, uses_fit) = plan_skins(20, &huge_skins, huge, forgotten, &mut planned);
        assert!(!uses_fit);
        assert_eq!(bytes_fit, (2 + 18_000_000) * 24);
        commit_skins(
            20,
            &planned,
            &frame1_joints,
            PrevMut {
                frame: &mut prev_frame,
                skins: &mut prev_skins,
                index: &mut prev_index,
                joints: &mut prev_joints,
            },
        );
        let huge_prev = PrevRef {
            frame: prev_frame,
            skins: &prev_skins,
            index: &prev_index,
        };
        let (bytes_cap, asked_cap, uses_cap) =
            plan_skins(21, &[(0, 0..1), (1, 1..2)], huge, huge_prev, &mut planned);
        assert!(!uses_cap);
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].mesh, 0);
        assert_eq!(bytes_cap, 288);
        assert_eq!(asked_cap, 288 + (2 + 18_000_000) * 24 + 18_000_000 * 8);
        assert!(asked_cap > MOST_SKINNED);

        // Duplicate mesh in one frame: commit stores the last planned entry's joints.
        let dup_skins = [(0, 0..2), (0, 2..4)];
        let no_prev = PrevRef {
            frame: None,
            skins: &prev_skins,
            index: &prev_index,
        };
        plan_skins(30, &dup_skins, skinned, no_prev, &mut planned);
        commit_skins(
            30,
            &planned,
            &frame1_joints,
            PrevMut {
                frame: &mut prev_frame,
                skins: &mut prev_skins,
                index: &mut prev_index,
                joints: &mut prev_joints,
            },
        );
        let dup_prev = PrevRef {
            frame: prev_frame,
            skins: &prev_skins,
            index: &prev_index,
        };
        let (_, _, uses_dup) = plan_skins(31, &[(0, 0..2)], skinned, dup_prev, &mut planned);
        assert!(uses_dup);
        let (prev_first, prev_count) = planned[0].prev_joints.expect("matched duplicate");
        assert_eq!(prev_count, 2);
        assert_eq!(
            &prev_joints[prev_first as usize..prev_first as usize + 2],
            [mat(3.0), mat(4.0)].as_slice()
        );

        // Committing an empty plan clears history and `prev_frame`.
        planned.clear();
        commit_skins(
            32,
            &planned,
            &frame1_joints,
            PrevMut {
                frame: &mut prev_frame,
                skins: &mut prev_skins,
                index: &mut prev_index,
                joints: &mut prev_joints,
            },
        );
        assert_eq!(prev_frame, None);
        assert!(prev_skins.is_empty());
        assert!(prev_index.is_empty());
        assert!(prev_joints.is_empty());
    }
}
