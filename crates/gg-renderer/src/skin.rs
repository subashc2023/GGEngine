//! Skinning: a compute pass before the frame draws (`shaders/skin.slang`).
//!
//! It moves the vertices of each skinned mesh in [`Draws::skin`] by its joints' matrices into the
//! frame's own buffer. The mesh's draws read them there instead. Each mesh moves into its own part,
//! with its header copied first, so draws read it like any mesh's buffer. Each separately posed
//! instance is a mesh of its own.
//!
//! A skinned mesh has no meshlets, because its joints would leave their bounds behind. So it draws
//! by its indices, outside the visibility buffer. Its motion is only its instance's, not its
//! joints'.

use std::mem::offset_of;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::label;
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

/// Each mesh's part of the buffer starts at a multiple of this many bytes.
const ALIGN: u64 = 16;

/// The most bytes of vertices a frame moves: 512 MiB, some 22 million vertices.
///
/// Each separately posed instance takes 24 bytes a vertex, so a world's skins could otherwise
/// take the buffer past the device's limit. The skins past it draw as bound.
const MOST_SKINNED: u64 = 512 << 20;

/// `Push` in `shaders/skin.slang`.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct SkinPush {
    source: u64,
    target: u64,
    joints: u64,
    vertices: u32,
    joint_count: u32,
    first: u32,
    unused: u32,
}

const _: () = {
    assert!(size_of::<SkinPush>() <= 128);
    assert!(size_of::<SkinPush>() == 40);
    assert!(offset_of!(SkinPush, source) == 0);
    assert!(offset_of!(SkinPush, target) == 8);
    assert!(offset_of!(SkinPush, joints) == 16);
    assert!(offset_of!(SkinPush, vertices) == 24);
    assert!(offset_of!(SkinPush, joint_count) == 28);
    assert!(offset_of!(SkinPush, first) == 32);
    assert!(offset_of!(SkinPush, unused) == 36);
};

/// A mesh the frame moves: its handle, buffer, vertex count, its joints' place among the frame's,
/// and its part's start in the frame's buffer.
struct Planned {
    mesh: u32,
    source: u64,
    vertices: u32,
    joints: (u32, u32),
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

/// The pipeline and the frame's plan, kept across frames so it allocates nothing once grown.
pub(crate) struct Skinning {
    pipeline: ComputePipeline,
    planned: Vec<Planned>,
    /// Whether skins past [`MOST_SKINNED`] were warned of.
    capped: AtomicBool,
}

impl Skinning {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        Ok(Self {
            pipeline: ComputePipeline::new(device, "skin", SPIRV, c"skin_main")?,
            planned: Vec::new(),
            capped: AtomicBool::new(false),
        })
    }

    /// Declares in `graph` the buffer and pass that move `draws`' skins of `meshes`' skinned,
    /// drawable meshes, in order, if any. The pass runs on the graphics queue before the passes
    /// that draw.
    ///
    /// Skins move while their vertices fit within [`MOST_SKINNED`]. From the first that doesn't
    /// fit on, skins draw as bound, warned of once a run (`renderer.too_many_draws`).
    pub(crate) fn plan(
        &mut self,
        graph: &mut Graph,
        draws: &Draws,
        meshes: &MeshPass,
    ) -> Option<SkinPlan> {
        let skinned = |mesh| meshes.skinned_mesh(mesh);
        let (bytes, asked) = plan_skins(&draws.skins, skinned, &mut self.planned);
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
        pass.set_pipeline(&self.pipeline);
        for planned in &self.planned {
            let (first_joint, joint_count) = planned.joints;
            let mut first = 0;
            while first < planned.vertices {
                let groups = (planned.vertices - first).div_ceil(GROUP).min(MOST_GROUPS);
                let push = SkinPush {
                    source: planned.source,
                    target: base + planned.offset,
                    joints: joints + u64::from(first_joint) * size_of::<[f32; 16]>() as u64,
                    vertices: planned.vertices,
                    joint_count,
                    first,
                    unused: 0,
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

/// Plans into `planned` each of `skins` whose mesh `skinned` gives as drawable, with its vertices
/// and their count, each moving into its own part of the frame's buffer.
///
/// It plans skins while the buffer stays within [`MOST_SKINNED`]. Returns the buffer's bytes, and
/// what every such skin would take.
fn plan_skins(
    skins: &[(u32, Range<usize>)],
    skinned: impl Fn(u32) -> Option<(u64, u32)>,
    planned: &mut Vec<Planned>,
) -> (u64, u64) {
    planned.clear();
    let (mut bytes, mut asked) = (0, 0);
    for (mesh, joints) in skins {
        let Some((source, vertices)) = skinned(*mesh) else {
            continue;
        };
        let offset = asked;
        let size = (HEADER_VERTICES + u64::from(vertices)) * size_of::<PackedVertex>() as u64;
        asked = (offset + size).next_multiple_of(ALIGN);
        // What's asked only grows, so the skins planned are those before the first past it.
        if asked > MOST_SKINNED {
            continue;
        }
        bytes = asked;
        let at = |index: usize| u32::try_from(index).expect("fewer than 2^32 joints a frame");
        planned.push(Planned {
            mesh: *mesh,
            source,
            vertices,
            joints: (at(joints.start), at(joints.end - joints.start)),
            offset,
        });
    }
    (bytes, asked)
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
        let mut planned = Vec::new();
        let (bytes, asked) = plan_skins(&skins, skinned, &mut planned);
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
        plan_skins(&dup, skinned, &mut planned);
        assert_eq!(find_planned(&planned, 0), Some((100, small, 10, 2..5)));
    }
}
