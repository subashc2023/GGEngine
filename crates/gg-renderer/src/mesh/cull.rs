//! GPU culling of a frame's batched runs, opaque and glass, per view.
//!
//! It culls the draws' runs and the scene's runs. The views are the game's view's two passes, the
//! shadow cascades the frame draws, and the fog's cover. A cascade takes one for its map of what
//! holds still, and one for what moves over it. The second pass also tests the depth pyramid of the
//! first pass's depth.
//! Glass, which writes no depth, draws what both passes kept, with what blends.
//!
//! `shaders/gather.slang` gathers the instances, `shaders/cull.slang` culls them and picks their
//! levels of detail, and `shaders/meshlets.slang` culls kept instances' meshlets. Each view draws
//! what it keeps indirectly: a draw per run and level, or one of a run's kept meshlets.

use std::mem::offset_of;
use std::ops::Range;
use std::sync::atomic::AtomicBool;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::label;
use gg_core::math::{Mat3, Mat4, Vec2, Vec3, Vec4};
use gg_gpu::{
    BufferId, Compute, ComputePass, ComputePipeline, Device, Faces, Frame, Graph, ImageId, Pass,
    PassId, RenderPass,
};

use super::casters::Moves;
use super::draw::{Casting, LodView, Uploaded};
use super::scene::SceneRun;
use super::{GpuMesh, GpuShader, Held, MAX_LEVELS, MeshPass, PlacedMeshlets, Push, Way, drawable};
use crate::draws::too_many;
use crate::shadow::{OUTLINE, TILES, Tiles};
use crate::{Draws, halves};

pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cull.spv"));
pub(crate) static GATHER_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gather.spv"));
pub(crate) static PYRAMID_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/pyramid.spv"));
pub(crate) static MESHLETS_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/meshlets.spv"));

/// A run drawn by indices has this first meshlet: `NO_MESHLETS` in `shaders/culling.slang`.
const NO_MESHLETS: u32 = u32::MAX;

/// Workgroups across a mesh-shader meshlet draw, rows as needed: `ACROSS` in
/// `shaders/meshlets.slang` and `shaders/model.slang`.
const MESHLET_ACROSS: u64 = 32_768;

/// The most meshlets a run's draw takes per view.
///
/// It is `VK_EXT_mesh_shader`'s least `maxMeshWorkGroupTotalCount`: `MESHLET_ACROSS` by 128 rows.
/// Kept meshlets past it are dropped.
const MOST_MESHLETS: u64 = 1 << 22;

/// Most LOD-0 meshlets a large-triangle mesh can have and still route to forward rasterization.
const MAX_FORWARD_MESHLETS: u32 = 8;

/// Mean screen-space triangle area (in rendered pixels) at or above which a few-meshlet opaque
/// run routes to forward rasterization instead of the visibility buffer.
const LARGE_TRI_PIXELS: f32 = 8192.0;

/// Most instances sampled per run when estimating mean screen-space triangle area.
const LARGE_TRI_SAMPLES: usize = 64;

/// The most meshlets a run's indexed draw takes per view.
///
/// Packed vertex indices carry the kept meshlet index in their top 19 bits (`kept << 13`), beside
/// a 7-bit triangle index and a 6-bit local vertex index. Kept meshlets past it are dropped.
const MOST_INDEXED_MESHLETS: u64 = (1 << 19) - 1;

/// The most triangle indices a frame plans per view for indexed meshlet draws.
///
/// Exact multiple of 3 (~64 MiB per view). Runs past it draw by their levels' indices.
const MOST_MESHLET_INDICES: u64 = ((1 << 24) / 3) * 3;

// Within `VK_EXT_mesh_shader`'s least `maxMeshWorkGroupCount` each way.
const _: () = assert!(MESHLET_ACROSS <= 65_535 && MOST_MESHLETS / MESHLET_ACROSS <= 65_535);
const _: () = assert!(MOST_MESHLET_INDICES.is_multiple_of(3));

/// Words of a run's meshlet draw before its kept meshlets.
///
/// See `offsets_main` in `shaders/cull.slang`. Through mesh shaders they hold a
/// `VkDrawMeshTasksIndirectCommandEXT`, the drawn count and the kept count; without mesh shaders
/// they hold a `VkDrawIndexedIndirectCommand`, a triangle counter and the kept count. Each kept
/// meshlet then takes two words.
const MESHLET_DRAW: u64 = 8;

/// A run's meshlet room per view: every meshlet of its largest level, per instance, up to
/// [`MOST_INDEXED_MESHLETS`] for indexed meshlet draws or [`MOST_MESHLETS`] for mesh shaders.
fn meshlet_room(placed: &PlacedMeshlets, count: u64, indexed: bool) -> u64 {
    let cap = if indexed {
        MOST_INDEXED_MESHLETS
    } else {
        MOST_MESHLETS
    };
    (count * u64::from(placed.most)).min(cap)
}

/// A run's meshlet words per view: its draw and its [`meshlet_room`].
fn meshlet_words(placed: &PlacedMeshlets, count: u64, indexed: bool) -> u64 {
    MESHLET_DRAW + 2 * meshlet_room(placed, count, indexed)
}

/// The workgroups that share the meshlets of a block of `held` instances: about one for each two
/// rounds of its largest level's, up to [`MOST_SHARES`].
fn block_shares(placed: &PlacedMeshlets, held: u64) -> u64 {
    (held * u64::from(placed.most) / (2 * BLOCK)).clamp(1, MOST_SHARES)
}

/// The [`block_shares`] of all blocks of a run of `count` instances.
fn run_shares(placed: &PlacedMeshlets, count: u64) -> u64 {
    let (whole, rest) = (count / BLOCK, count % BLOCK);
    let last = if rest > 0 {
        block_shares(placed, rest)
    } else {
        0
    };
    whole * block_shares(placed, BLOCK) + last
}

/// A run's culled index room per view: every triangle index of its largest level, per instance, up
/// to [`MOST_MESHLET_INDICES`].
fn meshlet_indices(placed: &PlacedMeshlets, count: u64) -> u64 {
    debug_assert!(placed.most_indices.is_multiple_of(3));
    (count * u64::from(placed.most_indices)).min(MOST_MESHLET_INDICES)
}

/// The most meshlet words a frame plans per view.
///
/// Runs past it draw by their levels' indices, without meshlet culling or a visibility buffer. It
/// fits one run's largest draw: 32 MiB a view, 64 MiB for the game's view's two passes, and 32 MiB
/// more for each view of a cascade or the fog's cover drawn through mesh shaders. A frame has up
/// to ten of those: one for each still map it draws, one for what moves over each cascade's, and
/// the cover's.
///
/// Room is planned per meshlet of every instance. Without a ceiling, a few runs of many instances
/// (foliage) outgrow GPU memory, and a frame that can't make its buffers ends the renderer. Room
/// for a second such run would cost 8 bytes per meshlet per view. The graph's power-of-two
/// rounding takes six views from 256 MiB to 512 MiB.
const MOST_MESHLET_WORDS: u64 = MESHLET_DRAW + 2 * MOST_MESHLETS;

/// The most instances a frame culls.
///
/// The scene's runs come first, then the draws', each taking what the runs before it left
/// ([`Budget`]). A scene's run is culled as far as it fits, and its instances past that draw
/// nothing. A draws' run is culled whole if it fits, and otherwise draws unculled, after what's
/// culled.
///
/// With [`MOST_CULLED_BYTES`], it keeps each of the culling's buffers within any device's limit
/// in a frame of up to eight views: the game's view's two passes, a view for each still map or for
/// what moves over it, and the fog's cover. "culled instances" then takes at most 608 MiB, which
/// the graph rounds to 1 GiB. "culled draws" takes at most 896 MiB, for runs of an instance each,
/// which the graph rounds to 1 GiB too. A frame that draws a cascade's still map and what moves
/// over it has up to twelve views, and past eight its buffers hold that much only below these
/// limits.
const MOST_CULLED: u64 = 1 << 19;

/// The most bytes a view keeps of the instances a frame culls: their transforms, IDs and
/// parameters. It's [`MOST_CULLED`] instances of a [`MeshDraw`](crate::MeshDraw)'s most
/// parameters, 68 MiB.
///
/// A game's shader may take larger parameters, so fewer of its instances fit.
const MOST_CULLED_BYTES: u64 = MOST_CULLED * (TRANSFORM + ID + crate::MeshDraw::MAX_PARAMS as u64);

/// What a frame's culling has taken of [`MOST_CULLED`] and [`MOST_CULLED_BYTES`], as runs come in
/// the order culled.
///
/// [`MeshPass::cull_bounds`] and [`MeshPass::cull`] take runs alike, so the culling stays within
/// what was planned. Only runs whose shader the culling counts take any ([`culled_shader`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Budget {
    taken: u64,
    bytes: u64,
    /// Instances it had no room for, and their bytes.
    refused: u64,
    refused_bytes: u64,
}

impl Budget {
    /// How many of a run's first `count` instances, of `params` bytes of parameters each, fit
    /// after those taken. It takes them.
    ///
    /// It refuses the others: all of them if `whole` and they don't all fit.
    fn take(&mut self, count: u64, params: u64, whole: bool) -> u64 {
        let each = (TRANSFORM + ID).saturating_add(params);
        let room = (MOST_CULLED - self.taken).min((MOST_CULLED_BYTES - self.bytes) / each);
        let taken = match count.min(room) {
            fit if whole && fit < count => 0,
            fit => fit,
        };
        self.taken += taken;
        self.bytes += taken * each;
        self.refused += count - taken;
        let refused = (count - taken).saturating_mul(each);
        self.refused_bytes = self.refused_bytes.saturating_add(refused);
        taken
    }

    /// Warns once a run, through `capped`, of each cap a frame's culling asked past.
    fn warn(&self, capped: &[AtomicBool; 2]) {
        let past = "the draws' runs past it draw unculled, and the scene's instances past it draw \
                    nothing";
        let asked = self.taken + self.refused;
        if asked > MOST_CULLED {
            too_many(&capped[0], "culled instances", (MOST_CULLED, asked), past);
        }
        let asked = self.bytes.saturating_add(self.refused_bytes);
        if asked > MOST_CULLED_BYTES {
            let what = "bytes of culled instances a view keeps";
            too_many(&capped[1], what, (MOST_CULLED_BYTES, asked), past);
        }
    }

    /// How many of a run's `count` instances, of shader `shader` of `shaders`, it culls: a scene's
    /// run as far as they fit, and a draws' run whole or not at all ([`MOST_CULLED`]). `None` for
    /// none, as for a shader the culling doesn't count.
    fn culls(
        &mut self,
        shaders: &[Option<GpuShader>],
        shader: u32,
        count: usize,
        scene: bool,
    ) -> Option<usize> {
        let params = culled_shader(shaders, shader)?.params_size as u64;
        let taken = self.take(count as u64, params, !scene);
        (taken > 0).then_some(taken as usize)
    }
}

/// Shader `shader` of `shaders`, if it's there and culled ([`GpuShader::culled`]): a shader whose
/// runs the culling counts.
pub(super) fn culled_shader(shaders: &[Option<GpuShader>], shader: u32) -> Option<&GpuShader> {
    (shaders.get(shader as usize)?.as_ref()).filter(|shader| shader.culled())
}

/// Shader `shader` of `shaders`, if it's culled and writes depth: a shader whose runs cast
/// shadows. Glass is culled, and casts none.
pub(super) fn casting_shader(shaders: &[Option<GpuShader>], shader: u32) -> Option<&GpuShader> {
    culled_shader(shaders, shader).filter(|shader| shader.writes_depth)
}

/// `source_params` of a copy from the scene: `SCENE` in `shaders/gather.slang`.
const SCENE: u32 = u32::MAX;

/// Instances per workgroup: `BLOCK` in `shaders/cull.slang`.
const BLOCK: u64 = 64;

/// The most workgroups that share a block's meshlets, by rounds of [`BLOCK`] in turn. So one dense
/// mesh doesn't hold up the pass.
const MOST_SHARES: u64 = 16;

/// The most workgroups across a dispatch: Vulkan's least `maxComputeWorkGroupCount`.
///
/// Past it, each workgroup takes blocks that many apart. See `MOST_GROUPS` in `shaders/cull.slang`.
const MOST_GROUPS: u64 = 65_535;

/// Bytes of a `VkDrawIndexedIndirectCommand`.
const COMMAND: u64 = 20;

/// Bytes of an instance's transform and ID.
const TRANSFORM: u64 = size_of::<Mat4>() as u64;
const ID: u64 = size_of::<[u32; 2]>() as u64;

/// Pyramid workgroups' side, a texel per thread: `numthreads` in `shaders/pyramid.slang`.
const PYRAMID_GROUP: u32 = 8;

/// One per halving of a side of up to 2^32 pixels.
const MOST_PYRAMID_LEVELS: usize = 32;

/// The game's view's first pass's slot: `FIRST` in `shaders/cull.slang`.
///
/// The cascades' views follow from slot 1: those of the still maps the frame draws, nearest
/// first, then those of what moves. The fog's cover's view follows, if the frame draws it. The
/// second pass ([`CullPlan::second`]) comes last.
pub(crate) const FIRST: usize = 0;

/// What a view keeps inside its planes: the `KEEP_` constants in `shaders/culling.slang`.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Keep {
    /// A cascade's: all.
    All = 0,
    /// The first pass's: what the last frame found unhidden.
    Shown = 1,
    /// The second pass's: what the first didn't keep and its depth doesn't hide.
    Unhidden = 2,
    /// A cascade's: what holds still.
    Still = 3,
    /// A cascade's: what moves.
    Moving = 4,
    /// The cascades' maps of what passes of the shadows' light: glass, which no other cascade
    /// view draws.
    Passing = 5,
}

/// The six core culling and depth-pyramid compute pipelines, built lazily on the first frame that
/// culls runs.
pub(crate) struct CullBase {
    gather: ComputePipeline,
    choose: ComputePipeline,
    offsets: ComputePipeline,
    write: ComputePipeline,
    /// Builds the pyramid's first level from depth; `pyramid_reduce` builds the rest.
    pyramid_depth: ComputePipeline,
    pyramid_reduce: ComputePipeline,
}

/// Where a frame draw run landed during GPU culling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunSlot {
    /// Not culled (non-culled shader, unready/invalid run, or past culling budget).
    Unculled,
    /// Leader of a culled [`GpuRun`] at this index in [`Culling::runs`].
    Culled(u32),
    /// Coalesced into an earlier leader run's [`GpuRun`]; skipped when drawing.
    Merged,
}

/// Key identifying frame opaque runs that can coalesce into one culled [`GpuRun`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    mesh: u32,
    shader: u32,
    faces: u8,
    clip: Option<[u32; 4]>,
}

fn faces_key(faces: Faces) -> u8 {
    match faces {
        Faces::Both => 0,
        Faces::CounterClockwise => 1,
        Faces::Clockwise => 2,
    }
}

fn clip_bits(clip: Option<[Vec2; 2]>) -> Option<[u32; 4]> {
    clip.map(|[a, b]| [a.x.to_bits(), a.y.to_bits(), b.x.to_bits(), b.y.to_bits()])
}

/// One frame entry processed by [`MeshPass::cull_bounds`] and [`MeshPass::cull`] in leader order.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FrameEntry {
    /// One or more opaque/masked runs sharing `(mesh, shader, faces, clip)` coalesced into one
    /// culled [`GpuRun`].
    Group {
        /// Lowest draw index among `members`, which becomes the [`RunSlot::Culled`] leader.
        leader: usize,
        /// Slice range inside [`Culling::group_members`] (in ascending draw-index order).
        members: Range<usize>,
        /// Total instances across all `members`.
        instances: usize,
        /// Total [`GpuCopy`] chunks needed by `gather` across all `members`.
        copies: u64,
        /// Whether this group routes to forward rasterization instead of the visibility buffer.
        forward: bool,
    },
    /// A single non-coalesced culled run (glass, or an opaque run with empty/mismatched params).
    Single { index: usize },
}

impl FrameEntry {
    fn leader(&self) -> usize {
        match *self {
            Self::Group { leader, .. } => leader,
            Self::Single { index } => index,
        }
    }
}

/// The culling and pyramid pipelines, and what a frame culls.
///
/// They are kept so that a frame culling no more than the last frame allocates nothing.
pub(crate) struct Culling {
    base: Option<CullBase>,
    meshlets: Option<ComputePipeline>,
    runs: Vec<GpuRun>,
    blocks: Vec<[u32; 2]>,
    /// The meshlet culling's workgroups: a block of a run drawn by meshlets, then which share of
    /// its rounds and, from bit 16, of how many ([`block_shares`]).
    shares: Vec<[u32; 2]>,
    /// Gather copy descriptors: one per block for single/scene runs, or per member chunk for
    /// coalesced opaque groups.
    copies: Vec<GpuCopy>,
    levels: Vec<GpuLevel>,
    /// In slot order, with the second pass's last.
    views: Vec<GpuView>,
    /// The views as the frame uploads them, in words: `views`, then the tiles of each view that
    /// draws only some ([`CullView::tiles`]), a word a row.
    view_words: Vec<u32>,
    /// Where each frame draw run landed: unculled, culled leader, or merged into an earlier
    /// leader.
    of_run: Vec<RunSlot>,
    /// The index in `runs` of each of the scene's runs, if culled.
    of_scene: Vec<Option<u32>>,
    /// Per scene run: whether large-triangle forward routing suppressed meshlets this frame.
    scene_forward: Vec<bool>,
    /// Per frame draw run: whether large-triangle forward routing suppressed meshlets this frame.
    run_forward: Vec<bool>,
    /// Reusable sort scratch for coalescing frame opaque runs by [`GroupKey`].
    group_sort: Vec<(GroupKey, usize)>,
    /// Reusable flattened member run indices for [`FrameEntry::Group`].
    group_members: Vec<usize>,
    /// Reusable ordered frame culling plan shared between `cull_bounds` and `cull`.
    frame_entries: Vec<FrameEntry>,
    /// Instances and parameter words of `runs`: each view's room.
    instances: u32,
    params_words: u32,
    /// The first pass's push. `None` if no run is culled.
    ///
    /// The second pass's push differs only in view. `meshlets_pushed` is the push for meshlets, and
    /// is `None` unless a run is culled by meshlets. Both leave out the graph's own buffers, which
    /// each pass gives by what it declared.
    pushed: Option<CullPush>,
    meshlets_pushed: Option<MeshletPush>,
    /// Meshlet words per view that the frame planned.
    ///
    /// Runs past them draw by indices. Such runs are a mesh drawable only since the plan, or runs
    /// past [`MOST_MESHLET_WORDS`].
    meshlet_budget: u64,
    /// Culled triangle indices per view that the frame planned for indexed meshlet draws.
    meshlet_index_budget: u64,
    /// Workgroups' shares that the frame planned ([`Bounds::shares`]).
    share_budget: u64,
    /// Whether this frame's meshlets draw indexed through vertex shaders rather than mesh shaders.
    indexed_meshlets: bool,
    /// Whether runs past [`MOST_CULLED`], then [`MOST_CULLED_BYTES`], were warned of.
    capped: [AtomicBool; 2],
}

impl Culling {
    pub(crate) fn new() -> Self {
        Self {
            base: None,
            meshlets: None,
            runs: Vec::new(),
            blocks: Vec::new(),
            shares: Vec::new(),
            copies: Vec::new(),
            levels: Vec::new(),
            views: Vec::new(),
            view_words: Vec::new(),
            of_run: Vec::new(),
            of_scene: Vec::new(),
            scene_forward: Vec::new(),
            run_forward: Vec::new(),
            group_sort: Vec::new(),
            group_members: Vec::new(),
            frame_entries: Vec::new(),
            instances: 0,
            params_words: 0,
            pushed: None,
            meshlets_pushed: None,
            meshlet_budget: 0,
            meshlet_index_budget: 0,
            share_budget: 0,
            indexed_meshlets: false,
            capped: Default::default(),
        }
    }

    pub(crate) fn has_base(&self) -> bool {
        self.base.is_some()
    }

    pub(crate) fn has_meshlets(&self) -> bool {
        self.meshlets.is_some()
    }

    pub(crate) fn make_base(device: &std::sync::Arc<Device>) -> Result<CullBase> {
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        let pyramid = |name, entry| ComputePipeline::new(device, name, PYRAMID_SPIRV, entry);
        Ok(CullBase {
            gather: ComputePipeline::new(device, "cull gather", GATHER_SPIRV, c"gather_main")?,
            choose: pipeline("cull choose", c"choose_main")?,
            offsets: pipeline("cull offsets", c"offsets_main")?,
            write: pipeline("cull write", c"write_main")?,
            pyramid_depth: pyramid("depth pyramid", c"depth_main")?,
            pyramid_reduce: pyramid("depth pyramid levels", c"reduce_main")?,
        })
    }

    pub(crate) fn make_meshlets(device: &std::sync::Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(device, "cull meshlets", MESHLETS_SPIRV, c"meshlets_main")
    }

    pub(crate) fn install_base(&mut self, base: CullBase) {
        self.base = Some(base);
    }

    pub(crate) fn install_meshlets(&mut self, meshlets: ComputePipeline) {
        self.meshlets = Some(meshlets);
    }

    pub(super) fn run_slot(&self, run: usize) -> RunSlot {
        self.of_run.get(run).copied().unwrap_or(RunSlot::Unculled)
    }

    pub(super) fn of_scene(&self, run: usize) -> Option<usize> {
        Some((*self.of_scene.get(run)?)? as usize)
    }

    pub(super) fn scene_forward(&self, run: usize) -> bool {
        self.scene_forward.get(run).copied().unwrap_or(false)
    }

    pub(super) fn run_forward(&self, run: usize) -> bool {
        self.run_forward.get(run).copied().unwrap_or(false)
    }

    pub(super) fn by_meshlets(&self, run: usize) -> bool {
        self.runs[run].meshlets != NO_MESHLETS
    }

    /// Coalesces frame opaque/masked runs sharing `(mesh, shader, faces, clip)` into
    /// [`Self::frame_entries`], ordered by lowest member draw index.
    fn build_frame_entries(&mut self, shaders: &[Option<GpuShader>], draws: &Draws) {
        self.build_frame_entries_with(draws, |shader| {
            let shader = culled_shader(shaders, shader)?;
            Some((shader.writes_depth, shader.params_size))
        });
    }

    fn build_frame_entries_with(
        &mut self,
        draws: &Draws,
        mut culled_info: impl FnMut(u32) -> Option<(bool, usize)>,
    ) {
        self.group_sort.clear();
        self.group_members.clear();
        self.frame_entries.clear();
        for (index, run) in draws.runs.iter().enumerate() {
            let Some((writes_depth, params_size)) = culled_info(run.shader) else {
                continue;
            };
            let count = run.instances.len();
            let valid_params = run.params.len() == count.saturating_mul(params_size);
            if writes_depth && count > 0 && valid_params {
                let key = GroupKey {
                    mesh: run.mesh,
                    shader: run.shader,
                    faces: faces_key(run.faces),
                    clip: clip_bits(run.clip),
                };
                self.group_sort.push((key, index));
            } else {
                self.frame_entries.push(FrameEntry::Single { index });
            }
        }
        // `(GroupKey, usize)` sorts identical keys with member indices in ascending draw order.
        self.group_sort.sort_unstable();
        for chunk in self.group_sort.chunk_by(|a, b| a.0 == b.0) {
            let leader = chunk[0].1;
            let start = self.group_members.len();
            let mut instances = 0usize;
            let mut copies = 0u64;
            for &(_, index) in chunk {
                self.group_members.push(index);
                let len = draws.runs[index].instances.len();
                instances += len;
                copies += (len as u64).div_ceil(BLOCK);
            }
            let end = self.group_members.len();
            self.frame_entries.push(FrameEntry::Group {
                leader,
                members: start..end,
                instances,
                copies,
                forward: false,
            });
        }
        self.frame_entries.sort_unstable_by_key(FrameEntry::leader);
    }

    /// Addresses of `views` views' kept instance arrays, in the graph buffer at `buffer`.
    ///
    /// The arrays are transforms, then `previous` arrays of last frame's transforms, then IDs, then
    /// parameters. Each array holds one view after another.
    fn kept(&self, buffer: u64, views: u64, previous: u64) -> [u64; 3] {
        let ids = buffer + (views + previous) * u64::from(self.instances) * TRANSFORM;
        [buffer, ids, ids + views * u64::from(self.instances) * ID]
    }
}

/// Last-frame transform arrays kept past the views' own: the first pass's, then the second's.
const PREVIOUS: u64 = 2;

/// Index of pass `slot`'s last-frame transforms among `views` views' transform arrays.
fn previous_of(slot: usize, views: usize) -> u32 {
    (views + usize::from(slot != FIRST)) as u32
}

/// The most a frame's culling takes: runs, instances, blocks of [`BLOCK`], gather copies, and
/// parameter words.
///
/// Each run's blocks are apart from other runs'. Coalesced opaque groups can emit more gather
/// copies than blocks because each member run copies its own slice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Bounds {
    runs: u64,
    instances: u64,
    blocks: u64,
    copies: u64,
    params_words: u64,
    /// Per view, [`meshlet_words`] of each run drawn by them, up to [`MOST_MESHLET_WORDS`].
    meshlet_words: u64,
    /// Per view, [`meshlet_indices`] of each run drawn by indexed meshlets, up to
    /// [`MOST_MESHLET_INDICES`].
    meshlet_indices: u64,
    /// [`run_shares`] of each run with meshlets.
    shares: u64,
    /// Runs writing depth drawn by indices: those without meshlets or past the meshlet or index
    /// room.
    by_indices: u64,
    /// Whether any culled `by_indices` run participates in early depth prepass without a normals
    /// entry point (`shader.prepass_depth() && !shader.has_normals`).
    by_indices_without_normals: bool,
    /// Whether meshlets draw indexed through vertex shaders (when the device lacks mesh shaders).
    indexed_meshlets: bool,
    /// Whether the cascades also cull and draw by meshlets, which they do through mesh shaders.
    ///
    /// Without mesh shaders, shadow cascades draw depth-only via native LOD indices without extra
    /// index-generation memory or compute work, because depth-only draws need no meshlet IDs.
    cascade_meshlets: bool,
    /// Whether any run exceeded the culling instance or byte budget and must draw unculled.
    has_unculled: bool,
    /// Whether any run drawn by its meshlets has a shader for materials with layers, unless they
    /// shade as if they had none ([`MeshPass::stand_in_for_layers`]).
    pub(super) layered: bool,
}

impl Bounds {
    /// Adds a run of `count` instances (`copies` gather descriptors) of `params_words` words each.
    ///
    /// A run that `writes_depth` draws by `placed` meshlets as far as [`MOST_MESHLET_WORDS`] (and
    /// [`MOST_MESHLET_INDICES`] when [`Self::indexed_meshlets`]) holds, else by indices. Glass
    /// draws by indices, with what blends.
    fn add(
        &mut self,
        count: u64,
        copies: u64,
        params_words: u64,
        placed: Option<&PlacedMeshlets>,
        writes_depth: bool,
        prepass_without_normals: bool,
    ) {
        self.runs += 1;
        self.instances += count;
        self.blocks += count.div_ceil(BLOCK);
        self.copies += copies;
        self.params_words += count * params_words;
        self.shares += placed.map_or(0, |placed| run_shares(placed, count));
        match placed {
            Some(placed) if self.indexed_meshlets => {
                let run_words = meshlet_words(placed, count, true);
                let run_indices = meshlet_indices(placed, count);
                if self.meshlet_words + run_words <= MOST_MESHLET_WORDS
                    && self.meshlet_indices + run_indices <= MOST_MESHLET_INDICES
                {
                    self.meshlet_words += run_words;
                    self.meshlet_indices += run_indices;
                } else {
                    self.by_indices += 1;
                    self.by_indices_without_normals |= prepass_without_normals;
                }
            }
            Some(placed) => {
                let words = self.meshlet_words + meshlet_words(placed, count, false);
                if words > MOST_MESHLET_WORDS {
                    self.by_indices += 1;
                    self.by_indices_without_normals |= prepass_without_normals;
                }
                self.meshlet_words = words.min(MOST_MESHLET_WORDS);
            }
            None => {
                if writes_depth {
                    self.by_indices += 1;
                    self.by_indices_without_normals |= prepass_without_normals;
                }
            }
        }
    }

    /// What a frame's culling uploads to its arena, at most: each run and its levels, each
    /// block and workgroup's share, each gather copy, and `views` views.
    fn upload_bytes(&self, views: u64) -> u64 {
        let run = size_of::<GpuRun>() + MAX_LEVELS * size_of::<GpuLevel>();
        // Six uploads, each from a multiple of 16. Each view's tiles follow the views.
        self.runs * run as u64
            + (self.blocks + self.shares) * size_of::<[u32; 2]>() as u64
            + self.copies * size_of::<GpuCopy>() as u64
            + views * (size_of::<GpuView>() + TILE_WORDS * 4) as u64
            + 6 * 16
    }

    /// Per view: kept transforms, IDs and parameters.
    fn kept_bytes(&self) -> u64 {
        self.instances * (TRANSFORM + ID) + self.params_words * 4
    }

    /// Per view: a command per run and level, up to [`MAX_LEVELS`].
    fn commands_bytes(&self) -> u64 {
        self.runs * MAX_LEVELS as u64 * COMMAND
    }

    /// Where the `index`th view with meshlet room has its meshlets, in words.
    ///
    /// The meshlets follow all `views` views' commands, view after view.
    fn meshlets_at(&self, views: u64, index: u64) -> u64 {
        views * self.commands_bytes() / 4 + index * self.meshlet_words
    }

    /// Per view: instances' places, then blocks' counts per level.
    fn scratch_bytes(&self) -> u64 {
        self.instances * 4 + self.blocks * MAX_LEVELS as u64 * 4
    }
}

/// Levels and total texels of a `size` view's depth pyramid.
///
/// Each level halves, rounded up, from half the view down to a texel. `shaders/pyramid.slang`
/// builds the pyramid this way, and `shaders/cull.slang` reads it this way.
fn pyramid(size: [u32; 2]) -> (usize, u64) {
    let mut texels = size.map(|side| side.div_ceil(2));
    let (mut levels, mut total) = (1, 0);
    loop {
        total += u64::from(texels[0]) * u64::from(texels[1]);
        if texels == [1, 1] {
            return (levels, total);
        }
        texels = texels.map(|side| side.div_ceil(2));
        levels += 1;
    }
}

/// A frame's culling in its graph: buffers, readback and passes.
///
/// The buffers hold a view's room per view. The first culling pass, for the view's first pass and
/// the cascades, precedes their draws. The pyramid's passes and the second culling pass follow the
/// view's first pass, before its second.
pub(crate) struct CullPlan {
    views: usize,
    /// Views with meshlet room: all views, or only the game's view's two passes if the cascades
    /// draw by indices ([`Bounds::cascade_meshlets`]).
    meshlet_views: usize,
    bounds: Bounds,
    /// Culled instances, gathered as one view's are kept.
    gathered: BufferId,
    /// Each view's kept instances, laid out by [`Culling::kept`].
    instances: BufferId,
    /// Each view's commands, then each meshlet view's meshlets: each run's draw and those kept.
    commands: BufferId,
    /// Each meshlet view's culled triangle indices, when drawing meshlets through vertex shaders.
    indices: Option<BufferId>,
    /// Whether each instance was unhidden, kept across frames. Each view's places and block counts
    /// follow.
    scratch: BufferId,
    /// What the game's view drew, as `shaders/cull.slang` counts it.
    counts: BufferId,
    gather: PassId,
    choose: PassId,
    offsets: PassId,
    write: PassId,
    meshlets: PassId,
    /// Declared by [`CullPlan::second_pass`].
    second: Option<SecondPass>,
}

/// The game's view's depth pyramid and second culling pass.
struct SecondPass {
    /// The view's depth, and its size.
    depth: ImageId,
    size: [u32; 2],
    pyramid: BufferId,
    /// The passes building the pyramid's levels, in order.
    levels: [Option<PassId>; MOST_PYRAMID_LEVELS],
    choose: PassId,
    offsets: PassId,
    write: PassId,
    meshlets: PassId,
    read: PassId,
}

impl CullPlan {
    /// The most bytes the culling takes of the frame's arena.
    pub(crate) fn upload_bytes(&self) -> u64 {
        self.bounds.upload_bytes(self.views as u64)
    }

    /// Declares the culling of runs within `bounds` for the view's two passes, and for
    /// `cascades` more views: of the cascades the frame draws, then of the fog's cover, if it
    /// draws one.
    ///
    /// The first pass runs on the compute queue, before the draws that take it through
    /// [`CullPlan::drawn`]. The second pass ([`CullPlan::second_pass`]) follows the view's first
    /// pass on the graphics queue, because it samples depth.
    pub(crate) fn new(graph: &mut Graph, bounds: Bounds, cascades: usize) -> Self {
        let views = 2 + cascades;
        let meshlet_views = if bounds.cascade_meshlets { views } else { 2 };
        let count = views as u64;
        // Last frame's transforms, of the gathered instances and the view's passes' kept ones.
        let previous = bounds.instances * TRANSFORM;
        // Past the gathered instances, a word each for whether it moves.
        let moving = bounds.instances * 4;
        let gathered = graph.buffer(
            "gathered instances",
            bounds.kept_bytes() + previous + moving,
        );
        let kept = count * bounds.kept_bytes() + PREVIOUS * previous;
        let instances = graph.buffer("culled instances", kept);
        let meshlet_bytes = meshlet_views as u64 * bounds.meshlet_words * 4;
        let commands = graph.buffer(
            "culled draws",
            count * bounds.commands_bytes() + meshlet_bytes,
        );
        let indices = (bounds.indexed_meshlets && bounds.meshlet_indices > 0).then(|| {
            graph.buffer(
                "culled indices",
                meshlet_views as u64 * bounds.meshlet_indices * 4,
            )
        });
        let scratch = graph.buffer(
            "culling",
            bounds.instances * 4 + count * bounds.scratch_bytes(),
        );
        let counts = graph.buffer(COUNTS, 16);
        let gather = (graph.compute(label!("cull gather")).on_compute_queue())
            .write_buffer(gathered)
            .add();
        let choose = (graph.compute(label!("cull choose")).on_compute_queue())
            .read_buffer(gathered)
            .write_buffer(scratch)
            .write_buffer(counts)
            .add();
        let offsets = (graph.compute(label!("cull offsets")).on_compute_queue())
            .write_buffer(scratch)
            .write_buffer(commands)
            .write_buffer(counts)
            .add();
        let write = (graph.compute(label!("cull write")).on_compute_queue())
            .read_buffer(gathered)
            .read_buffer(scratch)
            .write_buffer(instances)
            .add();
        let meshlets = (graph.compute(label!("cull meshlets")).on_compute_queue())
            .read_buffer(gathered)
            .read_buffer(scratch)
            .write_buffer(commands)
            .write_buffer(counts);
        let meshlets = match indices {
            Some(indices) => meshlets.write_buffer(indices),
            None => meshlets,
        }
        .add();
        Self {
            views,
            meshlet_views,
            bounds,
            gathered,
            instances,
            commands,
            indices,
            scratch,
            counts,
            gather,
            choose,
            offsets,
            write,
            meshlets,
            second: None,
        }
    }

    /// Declares the pyramid, the second culling pass and a readback, after the view's first pass.
    ///
    /// The pyramid is built from `depth` (`size` pixels), and the second culling pass tests against
    /// it. The readback reads what the view drew. The view's second pass takes the second culling
    /// pass through [`CullPlan::drawn`].
    ///
    /// # Panics
    ///
    /// - If it's already declared.
    pub(crate) fn second_pass(&mut self, graph: &mut Graph, depth: ImageId, size: [u32; 2]) {
        assert!(self.second.is_none(), "a culling has one second pass");
        let (count, texels) = pyramid(size);
        let pyramid = graph.buffer("depth pyramid", texels * 4);
        let mut levels = [None; MOST_PYRAMID_LEVELS];
        for (i, level) in levels.iter_mut().take(count).enumerate() {
            let pass = graph.compute(label!("depth pyramid"));
            let pass = if i == 0 { pass.sample(depth) } else { pass };
            *level = Some(pass.write_buffer(pyramid).add());
        }
        let choose = (graph.compute(label!("cull choose second")))
            .read_buffer(self.gathered)
            .read_buffer(pyramid)
            .write_buffer(self.scratch)
            .write_buffer(self.counts)
            .add();
        let offsets = (graph.compute(label!("cull offsets second")))
            .write_buffer(self.scratch)
            .write_buffer(self.commands)
            .write_buffer(self.counts)
            .add();
        let write = (graph.compute(label!("cull write second")))
            .read_buffer(self.gathered)
            .read_buffer(self.scratch)
            .write_buffer(self.instances)
            .add();
        let meshlets = (graph.compute(label!("cull meshlets second")))
            .read_buffer(self.gathered)
            .read_buffer(self.scratch)
            .read_buffer(pyramid)
            .write_buffer(self.commands)
            .write_buffer(self.counts);
        let meshlets = match self.indices {
            Some(indices) => meshlets.write_buffer(indices),
            None => meshlets,
        }
        .add();
        let read = graph.read_back(label!("read culled counts"), self.counts);
        self.second = Some(SecondPass {
            depth,
            size,
            pyramid,
            levels,
            choose,
            offsets,
            write,
            meshlets,
            read,
        });
    }

    /// The second pass's slot: the last.
    pub(crate) fn second(&self) -> usize {
        self.views - 1
    }

    /// `pass`, reading the kept instances, commands, meshlets, and any culled indices.
    pub(crate) fn drawn<'g>(&self, pass: RenderPass<'g>) -> RenderPass<'g> {
        let pass = pass.read_buffer(self.instances).indirect(self.commands);
        match self.indices {
            Some(indices) => pass.index_buffer(indices),
            None => pass,
        }
    }

    /// The index of view `slot` among the views with meshlet room, if it has any.
    fn meshlet_view_index(&self, slot: usize) -> Option<usize> {
        if self.meshlet_views == self.views {
            Some(slot)
        } else if slot == FIRST {
            Some(0)
        } else if slot == self.second() {
            Some(1)
        } else {
            None
        }
    }

    /// Where view `slot`'s meshlets start among the commands, in words.
    ///
    /// `None` for a cascade without meshlet room. Such a cascade draws only by indices.
    fn meshlets_at(&self, slot: usize) -> Option<u64> {
        let index = self.meshlet_view_index(slot)?;
        Some(self.bounds.meshlets_at(self.views as u64, index as u64))
    }

    /// Where view `slot`'s culled triangle indices start in [`Self::indices`], in indices.
    ///
    /// `None` on mesh-shader GPUs, when no indexed meshlet indices are planned, or for a cascade
    /// without meshlet room.
    fn meshlet_indices_at(&self, slot: usize) -> Option<u32> {
        if !self.bounds.indexed_meshlets || self.indices.is_none() {
            return None;
        }
        let index = self.meshlet_view_index(slot)?;
        Some((index as u64 * self.bounds.meshlet_indices) as u32)
    }

    /// Whether view `slot` draws culled run `run` of `culling` by its kept meshlets.
    ///
    /// It does if the view has meshlet room and the culling kept the run's meshlets.
    pub(super) fn draws_meshlets(&self, slot: usize, culling: &Culling, run: usize) -> bool {
        self.meshlets_at(slot).is_some() && culling.by_meshlets(run)
    }

    /// Whether it culls runs by their meshlets, into a visibility buffer.
    pub(crate) fn by_meshlets(&self) -> bool {
        self.bounds.meshlet_words > 0
    }

    /// Whether it may cull runs by indices, outside a visibility buffer.
    ///
    /// Such runs are meshes without meshlets, meshes not drawable when planned, large-triangle
    /// runs routed forward, or meshlets past the frame's room.
    pub(crate) fn by_indices(&self) -> bool {
        self.bounds.by_indices > 0
    }

    /// Whether any culled `by_indices` run participates in early depth prepasses without a normals
    /// entry point.
    pub(crate) fn by_indices_without_normals(&self) -> bool {
        self.bounds.by_indices_without_normals
    }

    /// Whether the visibility buffer may show materials with layers, whose pixels shade apart.
    pub(crate) fn layered(&self) -> bool {
        self.bounds.layered
    }

    /// Whether any run exceeded the culling budget and will draw unculled.
    pub(crate) fn has_unculled(&self) -> bool {
        self.bounds.has_unculled
    }

    /// `pass`, reading the kept instances and meshlets to shade the view from its visibility buffer
    /// ([`MeshPass::shade`]).
    pub(crate) fn shaded<'g>(&self, pass: ComputePass<'g>) -> ComputePass<'g> {
        pass.read_buffer(self.instances).read_buffer(self.commands)
    }
}

/// What shading the view from its visibility buffer reads of the culling.
///
/// - Addresses of its runs, commands, and kept transforms and parameters.
/// - Each view's instance and parameter-word room.
/// - Per pass of the view: its slot, its meshlets' start in words, and its last-frame transforms'
///   array index.
pub(super) struct Kept {
    pub(super) runs: u64,
    pub(super) commands: u64,
    pub(super) transforms: u64,
    pub(super) params: u64,
    pub(super) instances: u32,
    pub(super) params_words: u32,
    pub(super) slots: [u32; 2],
    pub(super) meshlets: [u32; 2],
    pub(super) previous: [u32; 2],
}

impl MeshPass {
    /// What `pass` ([`CullPlan::shaded`]) reads of `plan`'s kept instances.
    ///
    /// No runs if the culling ran none, because the visibility buffer is then empty.
    pub(super) fn kept(&self, plan: &CullPlan, pass: &Compute<'_, '_>) -> Kept {
        let culling = &self.culling;
        let views = plan.views as u64;
        let [transforms, _, params] = culling.kept(pass.address(plan.instances), views, PREVIOUS);
        let slots = [FIRST, plan.second()];
        Kept {
            runs: culling.pushed.map_or(0, |push| push.runs),
            commands: pass.address(plan.commands),
            transforms,
            params,
            instances: culling.instances,
            params_words: culling.params_words,
            slots: slots.map(|slot| slot as u32),
            meshlets: slots.map(|slot| {
                let at = plan.meshlets_at(slot);
                at.expect("the game's view's passes have meshlet room") as u32
            }),
            previous: slots.map(|slot| previous_of(slot, plan.views)),
        }
    }
}

/// A view a frame culls for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CullView {
    pub(crate) clip_from_world: Mat4,
    /// In pixels, across then down. It picks levels of detail.
    pub(crate) size: [u32; 2],
    /// Whether depth clamps at its near side, as a cascade's does.
    ///
    /// Nearer things then draw at the near side, unculled.
    pub(crate) clamped: bool,
    /// More planes that what the view keeps reaches inside, laid out like [`planes`].
    ///
    /// They are a cascade's [`casters`](crate::shadow::Cascades::casters). [`Vec4::W`] holds all.
    pub(crate) casters: [Vec4; OUTLINE],
    /// The least radius in pixels of the bounding spheres it keeps, for a view without perspective.
    /// 0 keeps all.
    pub(crate) least: f32,
    /// For a cascade that draws only some of its map's tiles: those tiles, and the map's texel
    /// that holds its first pixel, across and down ([`Redraw`](crate::shadow::Redraw)). It keeps
    /// only what casts over them. `None` keeps all.
    ///
    /// The view is square, [`TILES`] tiles a side, each a power of two of pixels up to 128.
    pub(crate) tiles: Option<(Tiles, [u32; 2])>,
    /// For a cascade: which casters it keeps, moving or still.
    pub(crate) casting: Casting,
}

/// The buffer the game's view's drawn counts go in. Frames read it back.
pub(crate) const COUNTS: &str = "culled counts";

/// What the game's view drew, as `shaders/cull.slang` counts it: draws, instances, and the
/// triangles' low and high words.
pub(crate) fn counts(read: &[u8]) -> Option<crate::DrawCounts> {
    let (words, _) = read.as_chunks::<4>();
    let [draws, instances, low, high] = *words.first_chunk::<4>()?;
    let word = |bytes: [u8; 4]| u64::from(u32::from_ne_bytes(bytes));
    Some(crate::DrawCounts {
        draws: word(draws) as usize,
        instances: word(instances) as usize,
        triangles: (word(high) << 32 | word(low)) as usize,
    })
}

/// `Run` in `shaders/runs.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct GpuRun {
    first: u32,
    count: u32,
    params: u32,
    params_words: u32,
    sphere: Vec4,
    levels: u32,
    level_count: u32,
    output: u32,
    params_output: u32,
    commands: u32,
    blocks: u32,
    block_count: u32,
    meshlets: u32,
    meshlet_draw: u32,
    meshlet_room: u32,
    cones: u32,
    /// How much of it moves ([`Moves`]).
    moving: u32,
    /// Its mesh buffer's address, low and high words.
    vertices: [u32; 2],
    /// 1 if its shader casts what passes of the shadows' light, as glass's do, else 0.
    passes: u32,
    /// First culled index in each view's culled index buffer, and how many indices it has room for.
    index_first: u32,
    index_room: u32,
    /// 1 if its shader is for materials with layers ([`GpuShader`]'s `layered`), else 0.
    layered: u32,
}

const _: () = {
    assert!(offset_of!(GpuRun, first) == 0);
    assert!(offset_of!(GpuRun, sphere) == 16);
    assert!(offset_of!(GpuRun, levels) == 32);
    assert!(offset_of!(GpuRun, vertices) == 80);
    assert!(offset_of!(GpuRun, passes) == 88);
    assert!(offset_of!(GpuRun, index_first) == 92);
    assert!(offset_of!(GpuRun, index_room) == 96);
    assert!(offset_of!(GpuRun, layered) == 100);
    assert!(size_of::<GpuRun>() == 104);
};

/// `Copy` in `shaders/gather.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct GpuCopy {
    dest: u32,
    dest_params: u32,
    count: u32,
    params_words: u32,
    source: u32,
    source_params: u32,
}

const _: () = {
    assert!(offset_of!(GpuCopy, dest) == 0);
    assert!(offset_of!(GpuCopy, dest_params) == 4);
    assert!(offset_of!(GpuCopy, count) == 8);
    assert!(offset_of!(GpuCopy, params_words) == 12);
    assert!(offset_of!(GpuCopy, source) == 16);
    assert!(offset_of!(GpuCopy, source_params) == 20);
    assert!(size_of::<GpuCopy>() == 24);
};

/// `Push` in `shaders/gather.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct GatherPush {
    copies: u64,
    frame_transforms: u64,
    frame_ids: u64,
    frame_params: u64,
    scene: u64,
    order: u64,
    transforms: u64,
    ids: u64,
    params: u64,
    copy_count: u32,
    groups: u32,
    /// The frame number, low and high words, compared with a record's last change.
    frame: [u32; 2],
    instances: u32,
    params_words: u32,
}

const _: () = {
    assert!(offset_of!(GatherPush, copies) == 0);
    assert!(offset_of!(GatherPush, frame_transforms) == 8);
    assert!(offset_of!(GatherPush, frame_ids) == 16);
    assert!(offset_of!(GatherPush, frame_params) == 24);
    assert!(offset_of!(GatherPush, scene) == 32);
    assert!(offset_of!(GatherPush, order) == 40);
    assert!(offset_of!(GatherPush, transforms) == 48);
    assert!(offset_of!(GatherPush, ids) == 56);
    assert!(offset_of!(GatherPush, params) == 64);
    assert!(offset_of!(GatherPush, copy_count) == 72);
    assert!(offset_of!(GatherPush, frame) == 80);
    assert!(offset_of!(GatherPush, params_words) == 92);
    assert!(size_of::<GatherPush>() == 96);
    assert!(size_of::<GatherPush>() <= 128);
};

/// `Level` in `shaders/culling.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct GpuLevel {
    start: u32,
    count: u32,
    error: f32,
    meshlet_first: u32,
    meshlet_count: u32,
}

const _: () = {
    assert!(offset_of!(GpuLevel, start) == 0);
    assert!(offset_of!(GpuLevel, count) == 4);
    assert!(offset_of!(GpuLevel, error) == 8);
    assert!(offset_of!(GpuLevel, meshlet_first) == 12);
    assert!(offset_of!(GpuLevel, meshlet_count) == 16);
    assert!(size_of::<GpuLevel>() == 20);
};

/// `View` in `shaders/culling.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct GpuView {
    /// [`planes`], then [`CullView::casters`].
    planes: [Vec4; PLANES],
    w: Vec4,
    x: Vec4,
    y: Vec4,
    z: Vec4,
    w_slope: f32,
    pixels_per_unit: f32,
    slot: u32,
    keep: u32,
    width: u32,
    height: u32,
    pyramid_levels: u32,
    meshlets: u32,
    eye: Vec4,
    /// For the view's passes, where last frame's kept transforms go ([`previous_of`]).
    /// [`NO_PREVIOUS`] for a cascade.
    previous: u32,
    /// [`CullView::least`], in world units.
    least: f32,
    /// Where its tiles are, in words from the first view's start. 0 for a view that draws all.
    tiles: u32,
    /// Of [`CullView::tiles`]: the map's texel holding its first pixel, X in the low 12 bits and
    /// Y in the next 12; from bit 24, the power of two of pixels a tile is wide.
    placed: u32,
    /// Start of this view's culled triangle indices in `culled indices`, or [`NO_MESHLETS`] on
    /// mesh-shader GPUs or views that cull no indexed meshlets.
    meshlet_indices: u32,
    _pad: [u32; 3],
}

const _: () = {
    assert!(offset_of!(GpuView, planes) == 0);
    assert!(offset_of!(GpuView, w) == 192);
    assert!(offset_of!(GpuView, x) == 208);
    assert!(offset_of!(GpuView, y) == 224);
    assert!(offset_of!(GpuView, z) == 240);
    assert!(offset_of!(GpuView, w_slope) == 256);
    assert!(offset_of!(GpuView, eye) == 288);
    assert!(offset_of!(GpuView, previous) == 304);
    assert!(offset_of!(GpuView, placed) == 316);
    assert!(offset_of!(GpuView, meshlet_indices) == 320);
    assert!(size_of::<GpuView>() == 336);
};

/// Words in a view's tiles, and in a [`GpuView`].
const TILE_WORDS: usize = TILES;
const VIEW_WORDS: usize = size_of::<GpuView>() / 4;

/// A view's planes: `PLANES` in `shaders/culling.slang`.
const PLANES: usize = 6 + OUTLINE;

/// `NO_PREVIOUS` in `shaders/culling.slang`.
const NO_PREVIOUS: u32 = u32::MAX;

impl GpuView {
    fn new(view: &CullView, plan: &CullPlan, slot: usize, keep: Keep) -> Self {
        let clip = &view.clip_from_world;
        let lod = LodView::new(clip, view.size);
        let [width, height] = view.size;
        Self {
            planes: {
                let mut all = [Vec4::W; PLANES];
                let (sides, casters) = all.split_at_mut(6);
                sides.copy_from_slice(&planes(clip, view.clamped));
                casters.copy_from_slice(&view.casters);
                all
            },
            w: lod.w,
            x: clip.row(0),
            y: clip.row(1),
            z: clip.row(2),
            w_slope: lod.w_slope,
            pixels_per_unit: lod.pixels_per_unit,
            slot: slot as u32,
            keep: keep as u32,
            width,
            height,
            pyramid_levels: pyramid(view.size).0 as u32,
            meshlets: plan.meshlets_at(slot).map_or(NO_MESHLETS, |at| at as u32),
            eye: eye(clip),
            previous: match keep {
                Keep::All | Keep::Still | Keep::Moving | Keep::Passing => NO_PREVIOUS,
                Keep::Shown | Keep::Unhidden => previous_of(slot, plan.views),
            },
            least: view.least / lod.pixels_per_unit,
            // Set once every view is there, because the tiles follow them all.
            tiles: 0,
            placed: view.tiles.map_or(0, |(_, origin)| {
                let tile = width / TILES as u32;
                assert!(
                    width == height && tile.is_power_of_two() && tile <= 128 && width <= 4096,
                    "a view drawing tiles is square, with tiles a power of two wide: {:?}",
                    view.size
                );
                origin[0] | origin[1] << 12 | tile.trailing_zeros() << 24
            }),
            meshlet_indices: plan.meshlet_indices_at(slot).unwrap_or(NO_MESHLETS),
            _pad: [0; 3],
        }
    }
}

/// The eye of `clip_from_world`.
///
/// Under perspective, the eye is the camera, where clip W is 0, with a W of 1. Otherwise, the eye
/// is the way the view looks, with a W of 0. Along that way, clip X and Y stay put and depth falls,
/// because reversed depth falls away from the camera.
fn eye(clip_from_world: &Mat4) -> Vec4 {
    let [x, y, z, w] = [0, 1, 2, 3].map(|row| clip_from_world.row(row));
    if w.truncate() != Vec3::ZERO {
        // Where clip X, Y and W are all 0.
        let rows = Mat3::from_cols(x.truncate(), y.truncate(), w.truncate()).transpose();
        let at = rows.inverse() * -Vec3::new(x.w, y.w, w.w);
        return at.extend(1.0);
    }
    let way = x.truncate().cross(y.truncate()).normalize_or_zero();
    let way = if way.dot(z.truncate()) > 0.0 {
        -way
    } else {
        way
    };
    way.extend(0.0)
}

/// `Push` in `shaders/meshlets.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct MeshletPush {
    runs: u64,
    blocks: u64,
    levels: u64,
    views: u64,
    transforms: u64,
    scratch: u64,
    counts: u64,
    pyramid: u64,
    bounds: u64,
    commands: u64,
    indices: u64,
    shares: u64,
    run_count: u32,
    block_count: u32,
    instances: u32,
    share_count: u32,
}

const _: () = {
    assert!(offset_of!(MeshletPush, runs) == 0);
    assert!(offset_of!(MeshletPush, blocks) == 8);
    assert!(offset_of!(MeshletPush, levels) == 16);
    assert!(offset_of!(MeshletPush, views) == 24);
    assert!(offset_of!(MeshletPush, transforms) == 32);
    assert!(offset_of!(MeshletPush, scratch) == 40);
    assert!(offset_of!(MeshletPush, counts) == 48);
    assert!(offset_of!(MeshletPush, pyramid) == 56);
    assert!(offset_of!(MeshletPush, bounds) == 64);
    assert!(offset_of!(MeshletPush, commands) == 72);
    assert!(offset_of!(MeshletPush, indices) == 80);
    assert!(offset_of!(MeshletPush, shares) == 88);
    assert!(offset_of!(MeshletPush, run_count) == 96);
    assert!(offset_of!(MeshletPush, share_count) == 108);
    assert!(size_of::<MeshletPush>() == 112);
    assert!(size_of::<MeshletPush>() <= 128);
};

/// `Push` in `shaders/cull.slang`, which says why it takes each address.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct CullPush {
    runs: u64,
    blocks: u64,
    levels: u64,
    views: u64,
    transforms: u64,
    ids: u64,
    params: u64,
    kept_transforms: u64,
    kept_ids: u64,
    kept_params: u64,
    commands: u64,
    scratch: u64,
    counts: u64,
    pyramid: u64,
    run_count: u32,
    block_count: u32,
    instances: u32,
    params_words: u32,
}

const _: () = {
    assert!(offset_of!(CullPush, runs) == 0);
    assert!(offset_of!(CullPush, blocks) == 8);
    assert!(offset_of!(CullPush, levels) == 16);
    assert!(offset_of!(CullPush, views) == 24);
    assert!(offset_of!(CullPush, transforms) == 32);
    assert!(offset_of!(CullPush, ids) == 40);
    assert!(offset_of!(CullPush, params) == 48);
    assert!(offset_of!(CullPush, kept_transforms) == 56);
    assert!(offset_of!(CullPush, kept_ids) == 64);
    assert!(offset_of!(CullPush, kept_params) == 72);
    assert!(offset_of!(CullPush, commands) == 80);
    assert!(offset_of!(CullPush, scratch) == 88);
    assert!(offset_of!(CullPush, counts) == 96);
    assert!(offset_of!(CullPush, pyramid) == 104);
    assert!(offset_of!(CullPush, run_count) == 112);
    assert!(offset_of!(CullPush, params_words) == 124);
    assert!(size_of::<CullPush>() == 128);
    assert!(size_of::<CullPush>() <= 128);
};

/// `Push` in `shaders/pyramid.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct PyramidPush {
    pyramid: u64,
    source: u32,
    source_width: u32,
    source_height: u32,
    target: u32,
    target_width: u32,
    target_height: u32,
    depth: u32,
    unused: u32,
}

const _: () = {
    assert!(offset_of!(PyramidPush, pyramid) == 0);
    assert!(offset_of!(PyramidPush, source) == 8);
    assert!(offset_of!(PyramidPush, target) == 20);
    assert!(offset_of!(PyramidPush, depth) == 32);
    assert!(offset_of!(PyramidPush, unused) == 36);
    assert!(size_of::<PyramidPush>() == 40);
    assert!(size_of::<PyramidPush>() <= 128);
};

/// The planes of `clip_from_world`'s view in Vulkan's clip space.
///
/// A point is inside where its dot product with a plane's XYZ, plus W, is at least 0. The planes
/// are the sides, then the near (depth 1; none if `clamped`), then the far (depth 0). The far plane
/// holds everything when seeing to infinity. From Gribb and Hartmann, "Fast Extraction of Viewing
/// Frustum Planes from the World-View-Projection Matrix".
fn planes(clip_from_world: &Mat4, clamped: bool) -> [Vec4; 6] {
    let [x, y, z, w] = [0, 1, 2, 3].map(|row| clip_from_world.row(row));
    let near = if clamped { Vec4::W } else { w - z };
    [w + x, w - x, w + y, w - y, near, z]
}

/// Returns whether a meshlet-eligible mesh and shader can qualify for large-triangle forward
/// routing, yielding its mean LOD-0 triangle area in mesh space if so.
fn forward_candidate_area(mesh: &GpuMesh, shader: &GpuShader) -> Option<f32> {
    if !shader.writes_depth || !shader.has_meshlets {
        return None;
    }
    let mean_area = mesh.mean_tri_area();
    if mean_area <= 0.0 {
        return None;
    }
    let placed = mesh.meshlets.as_ref()?;
    let lod0_meshlets = placed.levels.first().map_or(0, |level| level[1]);
    (1..=MAX_FORWARD_MESHLETS)
        .contains(&lod0_meshlets)
        .then_some(mean_area)
}

/// Whether a scene run's mean positive screen-space triangle area meets [`LARGE_TRI_PIXELS`].
fn route_forward_scene(
    mesh: &GpuMesh,
    shader: &GpuShader,
    lod: &LodView,
    transforms: impl Iterator<Item = Mat4>,
    count: usize,
) -> bool {
    let Some(mean_area) = forward_candidate_area(mesh, shader) else {
        return false;
    };
    if count == 0 {
        return false;
    }
    let stride = (count / LARGE_TRI_SAMPLES).max(1);
    let mut sum = 0.0f64;
    let mut seen = 0u32;
    for transform in transforms
        .take(count)
        .step_by(stride)
        .take(LARGE_TRI_SAMPLES)
    {
        let area = lod.tri_screen_area(&mesh.lods, mean_area, &transform);
        if area > 0.0 {
            sum += f64::from(area);
            seen += 1;
        }
    }
    seen > 0 && sum / f64::from(seen) >= f64::from(LARGE_TRI_PIXELS)
}

/// Whether a coalesced frame group's mean positive screen-space triangle area meets
/// [`LARGE_TRI_PIXELS`].
fn route_forward_group(
    mesh: &GpuMesh,
    shader: &GpuShader,
    lod: &LodView,
    draws: &Draws,
    members: &[usize],
    total: usize,
) -> bool {
    let Some(mean_area) = forward_candidate_area(mesh, shader) else {
        return false;
    };
    if total == 0 {
        return false;
    }
    let stride = (total / LARGE_TRI_SAMPLES).max(1);
    let mut sum = 0.0f64;
    let mut seen = 0u32;
    let mut sampled = 0usize;
    let mut skip = 0usize;
    'members: for &index in members {
        let mut slice = &draws.transforms[draws.runs[index].instances.clone()];
        while skip < slice.len() {
            let area = lod.tri_screen_area(&mesh.lods, mean_area, &slice[skip]);
            if area > 0.0 {
                sum += f64::from(area);
                seen += 1;
            }
            sampled += 1;
            if sampled == LARGE_TRI_SAMPLES {
                break 'members;
            }
            slice = &slice[skip + 1..];
            skip = stride - 1;
        }
        skip -= slice.len();
    }
    seen > 0 && sum / f64::from(seen) >= f64::from(LARGE_TRI_PIXELS)
}

impl MeshPass {
    /// The most culling that `draws` and the scene take ([`Bounds::add`]).
    ///
    /// It coalesces frame opaque runs sharing `(mesh, shader, faces, clip)`, classifies
    /// large-triangle few-meshlet runs for forward rasterization against `lod`, and counts all
    /// culled runs (the scene's first) within [`MOST_CULLED`] and [`MOST_CULLED_BYTES`]
    /// ([`Budget`]). What's past them is warned of once a run (`renderer.too_many_draws`). `None`
    /// if no run is counted.
    pub(crate) fn cull_bounds(&mut self, draws: &Draws, lod: &LodView) -> Option<Bounds> {
        let mut bounds = Bounds {
            indexed_meshlets: !self.device.mesh_shaders(),
            cascade_meshlets: self.device.mesh_shaders(),
            ..Bounds::default()
        };
        let mut budget = Budget::default();
        self.culling.build_frame_entries(&self.shaders, draws);
        self.culling.scene_forward.clear();
        self.culling
            .scene_forward
            .resize(self.scene.runs().len(), false);
        self.culling.run_forward.clear();
        self.culling.run_forward.resize(draws.runs.len(), false);
        // Scene runs first, in the exact order `cull` takes them.
        for (i, run) in self.scene.runs().iter().enumerate() {
            let Some(shader) = culled_shader(&self.shaders, run.shader) else {
                continue;
            };
            let count = budget.take(u64::from(run.count), shader.params_size as u64, false);
            if count > 0 {
                let mesh = self.meshes.get(run.mesh as usize).and_then(Held::ready);
                let forward = mesh.is_some_and(|mesh| {
                    route_forward_scene(
                        mesh,
                        shader,
                        lod,
                        self.scene.transforms(run),
                        count as usize,
                    )
                });
                self.culling.scene_forward[i] = forward;
                let placed = mesh
                    .and_then(|mesh| mesh.meshlets.as_ref())
                    .filter(|_| shader.has_meshlets && !forward);
                bounds.add(
                    count,
                    count.div_ceil(BLOCK),
                    (shader.params_size / 4) as u64,
                    placed,
                    shader.writes_depth,
                    shader.prepass_depth() && !shader.has_normals,
                );
                bounds.layered |= shader.layered && placed.is_some();
            }
        }
        // Frame entries next, in leader draw-index order.
        for entry in &mut self.culling.frame_entries {
            match entry {
                FrameEntry::Group {
                    leader,
                    members,
                    instances,
                    copies,
                    forward,
                } => {
                    let run = &draws.runs[*leader];
                    let Some(shader) = culled_shader(&self.shaders, run.shader) else {
                        continue;
                    };
                    let count = budget.take(*instances as u64, shader.params_size as u64, true);
                    if count > 0 {
                        let mesh = self.meshes.get(run.mesh as usize).and_then(Held::ready);
                        let member_slice = &self.culling.group_members[members.clone()];
                        let is_forward = mesh.is_some_and(|mesh| {
                            route_forward_group(mesh, shader, lod, draws, member_slice, *instances)
                        });
                        *forward = is_forward;
                        if is_forward {
                            for &member in member_slice {
                                self.culling.run_forward[member] = true;
                            }
                        }
                        let placed = mesh
                            .and_then(|mesh| mesh.meshlets.as_ref())
                            .filter(|_| shader.has_meshlets && !is_forward);
                        bounds.add(
                            count,
                            *copies,
                            (shader.params_size / 4) as u64,
                            placed,
                            shader.writes_depth,
                            shader.prepass_depth() && !shader.has_normals,
                        );
                        bounds.layered |= shader.layered && placed.is_some();
                    } else {
                        *forward = false;
                    }
                }
                FrameEntry::Single { index } => {
                    let run = &draws.runs[*index];
                    let Some(shader) = culled_shader(&self.shaders, run.shader) else {
                        continue;
                    };
                    let count =
                        budget.take(run.instances.len() as u64, shader.params_size as u64, true);
                    if count > 0 {
                        let mesh = self.meshes.get(run.mesh as usize).and_then(Held::ready);
                        let placed = mesh
                            .and_then(|mesh| mesh.meshlets.as_ref())
                            .filter(|_| shader.has_meshlets);
                        bounds.add(
                            count,
                            count.div_ceil(BLOCK),
                            (shader.params_size / 4) as u64,
                            placed,
                            shader.writes_depth,
                            shader.prepass_depth() && !shader.has_normals,
                        );
                        bounds.layered |= shader.layered && placed.is_some();
                    }
                }
            }
        }
        bounds.has_unculled = budget.refused > 0;
        budget.warn(&self.culling.capped);
        (bounds.runs > 0).then_some(bounds)
    }

    /// Whether any run of `draws` or the scene writes depth, so that it can cast a shadow.
    pub(crate) fn casts(&self, draws: &Draws) -> bool {
        let scene = self.scene.runs().iter().map(|run| run.shader);
        let mut shaders = scene.chain(draws.runs.iter().map(|run| run.shader));
        shaders.any(|shader| casting_shader(&self.shaders, shader).is_some())
    }

    /// Culls the runs of `draws` and the scene for the first pass, as `plan` declared.
    ///
    /// It culls the runs with drawable meshes and culled shaders, for the view (`seen`) and
    /// `cascades`, the views of the cascades and the fog's cover in their slots' order
    /// ([`FIRST`]), within the [`Budget`] as [`MeshPass::cull_bounds`] counted them. It first
    /// gathers their instances: `uploaded` for the draws, and the scene's table for the scene's
    /// own. It records the frame's next passes. Returns whether it culled any run. If it culled
    /// none, the readback counts nothing. [`MeshPass::cull_second`] culls for the second pass.
    ///
    /// # Panics
    ///
    /// - If `cascades` aren't as many as `plan` was declared for.
    /// - If `draws` aren't what bounded it.
    pub(crate) fn cull(
        &mut self,
        frame: &mut Frame<'_>,
        plan: &CullPlan,
        draws: &Draws,
        uploaded: Uploaded,
        seen: CullView,
        cascades: &[CullView],
    ) -> Result<bool> {
        let _zone = gg_core::zone!();
        assert_eq!(
            2 + cascades.len(),
            plan.views,
            "a culling's views are those it was planned for"
        );
        let culling = &mut self.culling;
        culling.runs.clear();
        culling.blocks.clear();
        culling.shares.clear();
        culling.copies.clear();
        culling.levels.clear();
        culling.views.clear();
        culling.of_run.clear();
        culling.of_run.resize(draws.runs.len(), RunSlot::Unculled);
        culling.of_scene.clear();
        culling.pushed = None;
        culling.meshlets_pushed = None;
        culling.meshlet_budget = plan.bounds.meshlet_words;
        culling.meshlet_index_budget = plan.bounds.meshlet_indices;
        culling.share_budget = plan.bounds.shares;
        culling.indexed_meshlets = plan.bounds.indexed_meshlets;
        let mut totals = Totals::default();
        let (registered, warned) = ((&*self.meshes, &*self.shaders), &self.misfit_warned);
        // As `cull_bounds` took them, so what's culled here is what it counted.
        let mut budget = Budget::default();
        // The scene's runs come first, so that its instances' gathered places don't move as the
        // draws change. Those places keep what was unhidden.
        for (i, run) in self.scene.runs().iter().enumerate() {
            let source = Source::Scene { first: run.first };
            let count = budget.culls(&self.shaders, run.shader, run.count as usize, true);
            let moves = self.casters.moves(true, i);
            let forward = culling.scene_forward(i);
            let culled = count.and_then(|count| {
                culling.add(
                    registered,
                    warned,
                    (run, moves),
                    (count, forward),
                    source,
                    &mut totals,
                )
            });
            culling.of_scene.push(culled);
        }
        for entry_idx in 0..culling.frame_entries.len() {
            match culling.frame_entries[entry_idx].clone() {
                FrameEntry::Group {
                    leader,
                    members,
                    instances,
                    forward,
                    ..
                } => {
                    let run = &draws.runs[leader];
                    let count = budget.culls(&self.shaders, run.shader, instances, false);
                    let moves = self.casters.moves(false, leader);
                    let source = Source::Group {
                        draws,
                        members: members.clone(),
                    };
                    if let Some(run_index) = count.and_then(|count| {
                        culling.add(
                            registered,
                            warned,
                            (run, moves),
                            (count, forward),
                            source,
                            &mut totals,
                        )
                    }) {
                        culling.of_run[leader] = RunSlot::Culled(run_index);
                        for &idx in &culling.group_members[members] {
                            if idx != leader {
                                culling.of_run[idx] = RunSlot::Merged;
                            }
                        }
                    }
                }
                FrameEntry::Single { index } => {
                    let run = &draws.runs[index];
                    let source = Source::Frame {
                        first: run.instances.start as u32,
                        params: (run.params.start / 4) as u32,
                    };
                    let count = budget.culls(&self.shaders, run.shader, run.instances.len(), false);
                    let moves = self.casters.moves(false, index);
                    if let Some(culled) = count.and_then(|count| {
                        culling.add(
                            registered,
                            warned,
                            (run, moves),
                            (count, false),
                            source,
                            &mut totals,
                        )
                    }) {
                        culling.of_run[index] = RunSlot::Culled(culled);
                    }
                }
            }
        }
        let Totals {
            instances,
            params_words,
            meshlet_words,
            meshlet_indices,
            ..
        } = totals;
        // What the GPU writes stays within what the graph's buffers were made for.
        let bounds = plan.bounds;
        assert!(
            culling.runs.len() as u64 <= bounds.runs
                && u64::from(instances) <= bounds.instances
                && culling.blocks.len() as u64 <= bounds.blocks
                && culling.copies.len() as u64 <= bounds.copies
                && u64::from(params_words) <= bounds.params_words
                && u64::from(meshlet_words) <= bounds.meshlet_words
                && u64::from(meshlet_indices) <= bounds.meshlet_indices,
            "a culling's draws are those it was planned for"
        );
        (culling.instances, culling.params_words) = (instances, params_words);
        let (run_count, block_count) = (culling.runs.len() as u64, culling.blocks.len() as u64);
        if run_count == 0 {
            // Its passes are the frame's all the same.
            drop(frame.compute(plan.gather));
            drop(frame.compute(plan.choose));
            drop(frame.compute(plan.offsets));
            drop(frame.compute(plan.write));
            drop(frame.compute(plan.meshlets));
            return Ok(false);
        }
        // In slot order: the view's first pass, the cascades, then its second.
        culling
            .views
            .push(GpuView::new(&seen, plan, FIRST, Keep::Shown));
        let views = cascades.iter().enumerate();
        culling.views.extend(views.map(|(i, cascade)| {
            let keep = match cascade.casting {
                Casting::All => Keep::All,
                Casting::Still => Keep::Still,
                Casting::Moving => Keep::Moving,
                Casting::Passing => Keep::Passing,
            };
            GpuView::new(cascade, plan, 1 + i, keep)
        }));
        let second = GpuView::new(&seen, plan, plan.second(), Keep::Unhidden);
        culling.views.push(second);
        // Each view's tiles follow the views, in the upload that holds them.
        let mut tiles_at = culling.views.len() * VIEW_WORDS;
        let tiled = cascades.iter().enumerate();
        let tiled = tiled.filter_map(|(i, cascade)| Some((1 + i, cascade.tiles?.0)));
        culling.view_words.clear();
        for (slot, _) in tiled.clone() {
            culling.views[slot].tiles = tiles_at as u32;
            tiles_at += TILE_WORDS;
        }
        (culling.view_words).extend_from_slice(bytemuck::cast_slice(&culling.views));
        for (_, tiles) in tiled {
            culling.view_words.extend_from_slice(&tiles);
        }
        let [scene, order] = self.scene.addresses();
        let number = frame.number();
        let mut address = |bytes: &[u8]| -> Result<u64> { Ok(frame.upload(bytes)?.address()) };
        let copy_count = culling.copies.len() as u64;
        let gather_groups = copy_count.min(MOST_GROUPS) as u32;
        let gather = GatherPush {
            copies: address(bytemuck::cast_slice(&culling.copies))?,
            frame_transforms: uploaded.transforms,
            frame_ids: uploaded.ids,
            frame_params: uploaded.params,
            scene,
            order,
            // The gather's pass gives the graph's own.
            transforms: 0,
            ids: 0,
            params: 0,
            copy_count: copy_count as u32,
            groups: gather_groups,
            frame: halves(number),
            instances,
            params_words,
        };
        let push = CullPush {
            runs: address(bytemuck::cast_slice(&culling.runs))?,
            blocks: address(bytemuck::cast_slice(&culling.blocks))?,
            levels: address(bytemuck::cast_slice(&culling.levels))?,
            views: address(bytemuck::cast_slice(&culling.view_words))?,
            // Each pass gives the graph's own (`Culling::dispatch`).
            transforms: 0,
            ids: 0,
            params: 0,
            kept_transforms: 0,
            kept_ids: 0,
            kept_params: 0,
            commands: 0,
            scratch: 0,
            counts: 0,
            pyramid: 0,
            run_count: run_count as u32,
            block_count: block_count as u32,
            instances,
            params_words,
        };
        let shares = match culling.shares.as_slice() {
            [] => 0,
            shares => address(bytemuck::cast_slice(shares))?,
        };
        let base = culling
            .base
            .as_ref()
            .expect("cull base pipelines prepared before frame");
        let mut pass = frame.compute(plan.gather);
        let [transforms, ids, params] = culling.gathered(plan, &pass);
        pass.set_pipeline(&base.gather);
        pass.push_constants(bytemuck::bytes_of(&GatherPush {
            transforms,
            ids,
            params,
            ..gather
        }));
        pass.dispatch([gather_groups, 1, 1]);
        drop(pass);
        // Every view except the second pass's, which is the last.
        culling.dispatch(
            frame,
            plan,
            [plan.choose, plan.offsets, plan.write],
            None,
            &push,
            plan.views - 1,
        );
        culling.pushed = Some(push);
        let mut pass = frame.compute(plan.meshlets);
        // The view's first pass, then the cascades with meshlet room.
        let meshlet_views = plan.meshlet_views - 1;
        if meshlet_words > 0 {
            let meshlets = MeshletPush {
                runs: push.runs,
                blocks: push.blocks,
                levels: push.levels,
                views: push.views,
                // The pass gives the graph's own (`Culling::meshlets_dispatch`).
                transforms: 0,
                scratch: 0,
                counts: 0,
                pyramid: 0,
                bounds: self.meshlet_table.address(),
                commands: 0,
                indices: 0,
                shares,
                run_count: push.run_count,
                block_count: push.block_count,
                instances,
                share_count: culling.shares.len() as u32,
            };
            culling.meshlets_dispatch(&mut pass, plan, None, &meshlets, meshlet_views);
            culling.meshlets_pushed = Some(meshlets);
        }
        Ok(true)
    }

    /// Culls the runs [`MeshPass::cull`] culled again, for the second pass, as `plan` declared.
    ///
    /// It builds the view's depth pyramid from its first pass's depth, and culls against the
    /// pyramid. It records the frame's next passes and the readback of what the view drew.
    ///
    /// # Panics
    ///
    /// - If `plan` has no second pass declared.
    pub(crate) fn cull_second(&self, frame: &mut Frame<'_>, plan: &CullPlan) -> Result<()> {
        let _zone = gg_core::zone!();
        let second = (plan.second.as_ref()).expect("a culling's second pass, declared");
        let culling = &self.culling;
        let levels = second.levels.iter().map_while(|&level| level);
        let Some(push) = culling.pushed else {
            // Its passes are the frame's all the same.
            for level in levels {
                drop(frame.compute(level));
            }
            drop(frame.compute(second.choose));
            drop(frame.compute(second.offsets));
            drop(frame.compute(second.write));
            drop(frame.compute(second.meshlets));
            frame.read_back(second.read)?;
            return Ok(());
        };
        let base = culling
            .base
            .as_ref()
            .expect("cull base pipelines prepared before frame");
        let (mut source, mut source_size) = (0, second.size);
        let mut target = 0;
        for (i, level) in levels.enumerate() {
            let mut pass = frame.compute(level);
            let target_size = source_size.map(|side| side.div_ceil(2));
            let depth = if i == 0 {
                pass.set_pipeline(&base.pyramid_depth);
                pass.sampled(second.depth)
            } else {
                pass.set_pipeline(&base.pyramid_reduce);
                0
            };
            let built = PyramidPush {
                pyramid: pass.address(second.pyramid),
                source,
                source_width: source_size[0],
                source_height: source_size[1],
                target,
                target_width: target_size[0],
                target_height: target_size[1],
                depth,
                unused: 0,
            };
            pass.push_constants(bytemuck::bytes_of(&built));
            let [across, down] = target_size.map(|side| side.div_ceil(PYRAMID_GROUP));
            pass.dispatch([across, down, 1]);
            (source, source_size) = (target, target_size);
            target += target_size[0] * target_size[1];
        }
        // Only the second pass's view, which is the last.
        let view = (plan.second() * size_of::<GpuView>()) as u64;
        let push = CullPush {
            views: push.views + view,
            ..push
        };
        let passes = [second.choose, second.offsets, second.write];
        culling.dispatch(frame, plan, passes, Some(second.pyramid), &push, 1);
        let mut pass = frame.compute(second.meshlets);
        if let Some(meshlets) = culling.meshlets_pushed {
            let meshlets = MeshletPush {
                views: meshlets.views + view,
                ..meshlets
            };
            culling.meshlets_dispatch(&mut pass, plan, Some(second.pyramid), &meshlets, 1);
        }
        drop(pass);
        frame.read_back(second.read)?;
        Ok(())
    }

    /// Draws what view `slot` of `plan` kept of culled run `run`, with `push`'s mesh, as `way`
    /// draws.
    ///
    /// It draws each level as its command says, all in one call, or the run's kept meshlets
    /// ([`MeshPass::by_meshlets`]).
    pub(super) fn draw_culled(
        &self,
        pass: &mut Pass<'_, '_>,
        mesh: &GpuMesh,
        push: Push,
        (plan, slot): (&CullPlan, usize),
        run: usize,
        way: Way,
    ) {
        let culling = &self.culling;
        let (index, by_meshlets) = (run as u32, self.by_meshlets((plan, slot), run, way));
        let run = &culling.runs[run];
        let [transforms, ids, params] =
            culling.kept(pass.address(plan.instances), plan.views as u64, PREVIOUS);
        // The view's passes read their last-frame transforms past every view's transforms,
        // `previous` transforms on. A cascade reads its own.
        let previous = if slot == FIRST || slot == plan.second() {
            (previous_of(slot, plan.views) - slot as u32) * culling.instances
        } else {
            0
        };
        let slot = slot as u64;
        let first = slot * u64::from(culling.instances) + u64::from(run.output);
        let params = if run.params_words == 0 {
            0
        } else {
            params + (slot * u64::from(culling.params_words) + u64::from(run.params_output)) * 4
        };
        let push = Push {
            transforms: transforms + first * TRANSFORM,
            ids: ids + first * ID,
            params,
            previous,
            ..push
        };
        if by_meshlets {
            // Its draw's eight words, then the meshlets it keeps, which the shader reads.
            let at = plan
                .meshlets_at(slot as usize)
                .expect("a view drawing meshlets has room");
            let draw = (at + u64::from(run.meshlet_draw)) * 4;
            // Which run, and which of the game's view's passes, as `Push::draw` says.
            let second = slot as usize == plan.second();
            let push = Push {
                meshlets: pass.address(plan.commands) + draw,
                draw: if way == Way::Visibility {
                    1 + 2 * index + u32::from(second)
                } else {
                    0
                },
                ..push
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            if self.device.mesh_shaders() {
                pass.draw_mesh_tasks_indirect(plan.commands, draw + 16);
            } else {
                let indices = plan
                    .indices
                    .expect("indexed meshlets declare an index buffer");
                pass.draw_indexed_indirect_buffer(indices, plan.commands, draw, 1);
            }
            return;
        }
        pass.push_constants(bytemuck::bytes_of(&push));
        let runs = culling.runs.len() as u64;
        let commands = (slot * runs * MAX_LEVELS as u64 + u64::from(run.commands)) * COMMAND;
        // Its levels' commands, one after another.
        pass.draw_indexed_indirect(&mesh.indices, plan.commands, commands, run.level_count);
    }
}

/// Where the gather copies a culled run's instances from: a single frame run, a scene run, or a
/// coalesced group of frame opaque runs.
enum Source<'a> {
    Frame {
        first: u32,
        params: u32,
    },
    Scene {
        first: u32,
    },
    Group {
        draws: &'a Draws,
        members: Range<usize>,
    },
}

/// Running totals of the culled runs.
#[derive(Default)]
struct Totals {
    instances: u32,
    params_words: u32,
    commands: u32,
    meshlet_words: u32,
    meshlet_indices: u32,
}

impl Totals {
    /// Takes a run's meshlet words (and culled indices when `indexed`) per view, if they fit
    /// within the planned budgets.
    ///
    /// Returns `(meshlet_draw, meshlet_room, index_first, index_room)`. Past either budget it
    /// takes nothing, and the run draws by indices.
    fn take_meshlets(
        &mut self,
        placed: &PlacedMeshlets,
        count: u32,
        word_budget: u64,
        index_budget: u64,
        indexed: bool,
    ) -> Option<(u32, u32, u32, u32)> {
        let room = meshlet_room(placed, u64::from(count), indexed);
        let words = MESHLET_DRAW + 2 * room;
        let taken_words = u64::from(self.meshlet_words) + words;
        if taken_words > word_budget {
            return None;
        }
        let (index_first, index_room) = if indexed {
            let indices = meshlet_indices(placed, u64::from(count));
            let taken_indices = u64::from(self.meshlet_indices) + indices;
            if taken_indices > index_budget {
                return None;
            }
            let first = std::mem::replace(&mut self.meshlet_indices, taken_indices as u32);
            (first, indices as u32)
        } else {
            (0, 0)
        };
        // Within the budget, which is within `MOST_MESHLET_WORDS`.
        let draw = std::mem::replace(&mut self.meshlet_words, taken_words as u32);
        Some((draw, room as u32, index_first, index_room))
    }
}

/// A run that may be culled.
trait Culled {
    fn mesh(&self) -> u32;
    fn shader(&self) -> u32;
    fn faces(&self) -> Faces;
    /// Its bytes of parameters and its instances, as [`drawable`] takes them.
    fn params(&self) -> Option<(usize, usize)>;
}

impl Culled for crate::draws::Run {
    fn mesh(&self) -> u32 {
        self.mesh
    }

    fn shader(&self) -> u32 {
        self.shader
    }

    fn faces(&self) -> Faces {
        self.faces
    }

    fn params(&self) -> Option<(usize, usize)> {
        Some((self.params.len(), self.instances.len()))
    }
}

impl Culled for SceneRun {
    fn mesh(&self) -> u32 {
        self.mesh
    }

    fn shader(&self) -> u32 {
        self.shader
    }

    fn faces(&self) -> Faces {
        self.faces
    }

    fn params(&self) -> Option<(usize, usize)> {
        None
    }
}

impl Culling {
    /// Addresses of `plan`'s gathered instances, for `pass`: laid out as one view's kept
    /// instances, each run's at its `output`, with last frame's transforms.
    fn gathered(&self, plan: &CullPlan, pass: &Compute<'_, '_>) -> [u64; 3] {
        self.kept(pass.address(plan.gathered), 1, 1)
    }

    /// Records a culling pass's `passes` (choose, offsets, write) of `plan`, each pushing `push`,
    /// for its first `views` views. They test against `pyramid`, if any.
    ///
    /// Each pushes the buffers it declared, which [`Compute::address`] checks, and 0 for those it
    /// doesn't read: validation can't see what shaders reach by address.
    fn dispatch(
        &self,
        frame: &mut Frame<'_>,
        plan: &CullPlan,
        passes: [PassId; 3],
        pyramid: Option<BufferId>,
        push: &CullPush,
        views: usize,
    ) {
        let base = self
            .base
            .as_ref()
            .expect("cull base pipelines prepared before frame");
        let groups = u64::from(push.block_count).min(MOST_GROUPS) as u32;
        let runs = u64::from(push.run_count).min(MOST_GROUPS) as u32;
        let [choose, offsets, write] = passes;
        let views = views as u32;

        let mut pass = frame.compute(choose);
        let [transforms, _, params] = self.gathered(plan, &pass);
        let chosen = CullPush {
            transforms,
            params,
            scratch: pass.address(plan.scratch),
            counts: pass.address(plan.counts),
            pyramid: pyramid.map_or(0, |pyramid| pass.address(pyramid)),
            ..*push
        };
        pass.set_pipeline(&base.choose);
        pass.push_constants(bytemuck::bytes_of(&chosen));
        pass.dispatch([groups, views, 1]);
        drop(pass);

        let mut pass = frame.compute(offsets);
        let placed = CullPush {
            commands: pass.address(plan.commands),
            scratch: pass.address(plan.scratch),
            counts: pass.address(plan.counts),
            ..*push
        };
        pass.set_pipeline(&base.offsets);
        pass.push_constants(bytemuck::bytes_of(&placed));
        pass.dispatch([runs, views, 1]);
        drop(pass);

        let mut pass = frame.compute(write);
        let [transforms, ids, params] = self.gathered(plan, &pass);
        let [kept_transforms, kept_ids, kept_params] =
            self.kept(pass.address(plan.instances), plan.views as u64, PREVIOUS);
        let written = CullPush {
            transforms,
            ids,
            params,
            kept_transforms,
            kept_ids,
            kept_params,
            scratch: pass.address(plan.scratch),
            ..*push
        };
        pass.set_pipeline(&base.write);
        pass.push_constants(bytemuck::bytes_of(&written));
        pass.dispatch([groups, views, 1]);
    }

    /// Records a culling pass's meshlet culling of `plan`, pushing `push` with the buffers `pass`
    /// declared, for its first `views` views. It tests against `pyramid`, if any.
    fn meshlets_dispatch(
        &self,
        pass: &mut Compute<'_, '_>,
        plan: &CullPlan,
        pyramid: Option<BufferId>,
        push: &MeshletPush,
        views: usize,
    ) {
        let meshlets = self
            .meshlets
            .as_ref()
            .expect("cull meshlets pipeline prepared before frame");
        let groups = u64::from(push.share_count).min(MOST_GROUPS) as u32;
        let [transforms, ..] = self.gathered(plan, pass);
        let push = MeshletPush {
            transforms,
            scratch: pass.address(plan.scratch),
            counts: pass.address(plan.counts),
            pyramid: pyramid.map_or(0, |pyramid| pass.address(pyramid)),
            commands: pass.address(plan.commands),
            indices: plan.indices.map_or(0, |indices| pass.address(indices)),
            ..*push
        };
        pass.set_pipeline(meshlets);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([groups, views as u32, 1]);
    }

    /// Adds `run` to the culled runs, with its blocks and copies, and returns its index.
    ///
    /// The run has `count` instances at `source`, of which `moves` move. It's added only if it's
    /// [`drawable`] (warning through `warned`) and its shader culled; else this returns `None`. If
    /// its mesh has meshlets, its shader draws them, and `!forward`, the run is drawn by meshlets
    /// given room the frame planned.
    ///
    /// # Panics
    ///
    /// - If its instances don't fit Vulkan's 32-bit count.
    fn add(
        &mut self,
        registered: (&[Held<GpuMesh>], &[Option<GpuShader>]),
        warned: &AtomicBool,
        (run, moves): (&impl Culled, Moves),
        (count, forward): (usize, bool),
        source: Source<'_>,
        totals: &mut Totals,
    ) -> Option<u32> {
        let parts = (run.mesh(), run.shader());
        let (mesh, shader) = drawable(registered, warned, parts, run.params())?;
        if !shader.culled() {
            return None;
        }
        let GpuMesh { lods, .. } = mesh;
        let count =
            u32::try_from(count).expect("a run's instances fit the 32-bit count Vulkan takes");
        // Drawn by meshlets where room was planned and not routed forward: its draw's start among
        // each view's meshlets, and its room.
        let placed = (mesh.meshlets.as_ref()).filter(|placed| {
            let shares = self.shares.len() as u64 + run_shares(placed, u64::from(count));
            shader.has_meshlets && !forward && shares <= self.share_budget
        });
        let drawn = placed.and_then(|placed| {
            totals.take_meshlets(
                placed,
                count,
                self.meshlet_budget,
                self.meshlet_index_budget,
                self.indexed_meshlets,
            )
        });
        let placed = placed.filter(|_| drawn.is_some());
        let words = (shader.params_size / 4) as u32;
        let (first_block, block_count) = (self.blocks.len(), count.div_ceil(BLOCK as u32));
        let run_index = self.runs.len() as u32;
        let Totals {
            instances,
            params_words,
            commands,
            meshlet_words,
            meshlet_indices,
        } = *totals;
        for block in 0..block_count {
            let first = block * BLOCK as u32;
            if let Some(placed) = placed {
                let held = u64::from(count - first).min(BLOCK);
                let (block, of) = (self.blocks.len() as u32, block_shares(placed, held) as u32);
                self.shares
                    .extend((0..of).map(|share| [block, share | of << 16]));
            }
            self.blocks.push([run_index, first]);
        }
        match source {
            Source::Frame { first: at, params } => {
                for block in 0..block_count {
                    let first = block * BLOCK as u32;
                    self.copies.push(GpuCopy {
                        dest: instances + first,
                        dest_params: params_words + first * words,
                        count: (count - first).min(BLOCK as u32),
                        params_words: words,
                        source: at + first,
                        source_params: params + first * words,
                    });
                }
            }
            Source::Scene { first: at } => {
                for block in 0..block_count {
                    let first = block * BLOCK as u32;
                    self.copies.push(GpuCopy {
                        dest: instances + first,
                        dest_params: params_words + first * words,
                        count: (count - first).min(BLOCK as u32),
                        params_words: words,
                        // Its shader takes no more than an instance holds, as `drawable` checked.
                        source: at + first,
                        source_params: SCENE,
                    });
                }
            }
            Source::Group { draws, members } => {
                let mut dest = instances;
                let mut dest_params = params_words;
                for &idx in &self.group_members[members] {
                    let member = &draws.runs[idx];
                    let member_count = u32::try_from(member.instances.len())
                        .expect("a run's instances fit the 32-bit count Vulkan takes");
                    let src_first = member.instances.start as u32;
                    let src_params = (member.params.start / 4) as u32;
                    let chunks = member_count.div_ceil(BLOCK as u32);
                    for chunk in 0..chunks {
                        let first = chunk * BLOCK as u32;
                        self.copies.push(GpuCopy {
                            dest: dest + first,
                            dest_params: dest_params + first * words,
                            count: (member_count - first).min(BLOCK as u32),
                            params_words: words,
                            source: src_first + first,
                            source_params: src_params + first * words,
                        });
                    }
                    dest += member_count;
                    dest_params += member_count * words;
                }
            }
        }
        let first_level = self.levels.len();
        let meshlets_of = |level: usize| placed.map_or([0, 0], |placed| placed.levels[level]);
        self.levels
            .extend(lods.levels.iter().enumerate().map(|(i, lod)| {
                let [meshlet_first, meshlet_count] = meshlets_of(i);
                GpuLevel {
                    start: lod.start,
                    count: lod.count,
                    error: lod.error,
                    meshlet_first,
                    meshlet_count,
                }
            }));
        // A run drawn by its levels' indices reads none of these.
        let (meshlet_draw, room, index_first, index_room) =
            drawn.unwrap_or((meshlet_words, 0, 0, 0));
        // Gathered as one view's are kept: each run's at its `output`.
        self.runs.push(GpuRun {
            first: instances,
            count,
            params: params_words,
            params_words: words,
            sphere: lods.center.extend(lods.radius),
            levels: first_level as u32,
            level_count: lods.levels.len() as u32,
            output: instances,
            params_output: params_words,
            commands,
            blocks: first_block as u32,
            block_count,
            meshlets: placed.map_or(NO_MESHLETS, |placed| placed.first),
            meshlet_draw,
            meshlet_room: room,
            cones: u32::from(run.faces() != Faces::Both),
            moving: moves as u32,
            vertices: crate::halves(mesh.vertices.address()),
            passes: u32::from(shader.passes_light()),
            index_first,
            index_room,
            layered: u32::from(shader.layered),
        });
        // Its meshlets' words and indices were taken above.
        *totals = Totals {
            instances: instances + count,
            params_words: params_words + count * words,
            commands: commands + lods.levels.len() as u32,
            meshlet_words,
            meshlet_indices,
        };
        Some(run_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Projection, Viewpoint};
    use gg_core::math::{DVec3, Quat, Vec3};

    fn inside(planes: &[Vec4; 6], point: Vec3) -> bool {
        planes
            .iter()
            .all(|plane| plane.truncate().dot(point) + plane.w >= 0.0)
    }

    /// A perspective's planes hold what's ahead within its angle, at any distance.
    ///
    /// They hold nothing behind or nearer than its near plane. A clamped view's planes also hold
    /// what's nearer.
    #[test]
    fn a_views_planes_hold_what_it_sees() {
        let viewpoint = Viewpoint {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: std::f32::consts::FRAC_PI_2,
                near: 0.1,
            },
        };
        let clip = viewpoint.view_projection(1.0);
        let seen = planes(&clip, false);
        assert!(inside(&seen, Vec3::new(0.0, 0.0, -1.0)));
        assert!(
            inside(&seen, Vec3::new(0.0, 0.0, -1.0e6)),
            "seen to infinity"
        );
        assert!(
            inside(&seen, Vec3::new(0.9, -0.9, -1.0)),
            "within its angle"
        );
        assert!(!inside(&seen, Vec3::new(1.1, 0.0, -1.0)), "past its side");
        assert!(!inside(&seen, Vec3::new(0.0, 0.0, 1.0)), "behind");
        assert!(
            !inside(&seen, Vec3::new(0.0, 0.0, -0.05)),
            "nearer than its near plane"
        );
        let clamped = planes(&clip, true);
        assert_eq!(clamped[4], Vec4::W, "no plane at its near side");
    }

    /// A perspective view's eye is its camera. An orthographic view's eye is the way it faces, at
    /// any turn.
    #[test]
    fn a_view_sees_from_its_camera_or_looks_its_way() {
        let rotation = Quat::from_euler(gg_core::math::EulerRot::YXZ, 0.7, -0.4, 0.2);
        let position = Vec3::new(3.0, -2.0, 5.5);
        let seen = |projection| {
            let viewpoint = Viewpoint {
                position: position.as_dvec3(),
                rotation,
                projection,
            };
            eye(&viewpoint.view_projection(1.5))
        };
        let perspective = seen(Projection::Perspective {
            fov: std::f32::consts::FRAC_PI_3,
            near: 0.1,
        });
        assert!(perspective.w == 1.0, "{perspective}");
        assert!(
            perspective.truncate().distance(position) < 1e-4,
            "{perspective}"
        );
        let orthographic = seen(Projection::Orthographic {
            height: 4.0,
            near: -10.0,
            far: 10.0,
        });
        let ahead = rotation * Vec3::NEG_Z;
        assert!(orthographic.w == 0.0, "{orthographic}");
        assert!(
            orthographic.truncate().distance(ahead) < 1e-5,
            "{orthographic}"
        );
    }

    /// Meshlet room is planned per view, up to [`MOST_MESHLET_WORDS`].
    ///
    /// Culling draws the runs that fit by meshlets, in turn. It draws the rest by indices, and they
    /// take no room. The plan counts the runs without meshlets, and each run past the full room, as
    /// drawn by indices.
    #[test]
    fn runs_past_a_views_room_for_meshlets_are_drawn_by_their_indices() {
        let placed = |most| PlacedMeshlets {
            first: 0,
            levels: vec![[0, most]],
            most,
            most_indices: most * 3,
        };
        let (small, large) = (placed(2), placed(64));
        // Each run takes a draw, and 2 words for each of 3 instances' 2 meshlets.
        let small_words = MESHLET_DRAW + 2 * 6;
        let mut bounds = Bounds::default();
        bounds.add(3, 1, 1, Some(&small), true, false);
        bounds.add(3, 1, 1, Some(&small), true, false);
        assert_eq!(bounds.by_indices, 0);
        bounds.add(5, 1, 1, None, true, true);
        assert_eq!(bounds.meshlet_words, 2 * small_words, "each run's own");
        assert_eq!(bounds.by_indices, 1, "the run without meshlets");
        assert!(bounds.by_indices_without_normals);
        // Glass draws by indices with what blends, outside the view's opaque passes.
        bounds.add(4, 1, 1, None, false, false);
        assert_eq!((bounds.runs, bounds.by_indices), (4, 1));
        // Instances enough of the large mesh for the most meshlets a draw takes.
        let many = (MOST_MESHLETS / 64) as u32;
        let runs = [(&small, 3), (&large, many), (&small, 3), (&large, many)];
        let mut bounds = Bounds::default();
        for &(placed, count) in &runs {
            let count = u64::from(count);
            bounds.add(count, count.div_ceil(BLOCK), 1, Some(placed), true, false);
        }
        assert_eq!(bounds.meshlet_words, MOST_MESHLET_WORDS);
        assert_eq!(bounds.by_indices, 3, "each run once the room is full");
        assert!(!bounds.by_indices_without_normals);
        let mut totals = Totals::default();
        let drawn = runs.map(|(placed, count)| {
            totals.take_meshlets(placed, count, bounds.meshlet_words, 0, false)
        });
        let first = small_words as u32;
        assert_eq!(
            drawn,
            [Some((0, 6, 0, 0)), None, Some((first, 6, 0, 0)), None]
        );
        assert_eq!(u64::from(totals.meshlet_words), 2 * small_words);
    }

    /// A block's meshlets are shared among workgroups, one for each two rounds of 64 it may have,
    /// up to [`MOST_SHARES`].
    #[test]
    fn a_dense_meshs_meshlets_are_shared_among_workgroups() {
        let placed = |most| PlacedMeshlets {
            first: 0,
            levels: vec![[0, most]],
            most,
            most_indices: most * 3,
        };
        assert_eq!(run_shares(&placed(34), 1), 1);
        assert_eq!(run_shares(&placed(1_000), 1), 7);
        assert_eq!(run_shares(&placed(10_000), 1), MOST_SHARES);
        // Two whole blocks of 256 meshlets each, and one of 40.
        assert_eq!(run_shares(&placed(4), 2 * BLOCK + 10), 2 + 2 + 1);
    }

    /// Indexed meshlet runs check both meshlet-word room and culled index room per view.
    ///
    /// A run exceeding either `MOST_MESHLET_WORDS` or `MOST_MESHLET_INDICES` falls back to its
    /// levels' indices, while later runs that still fit both caps keep drawing by meshlets.
    #[test]
    fn indexed_meshlet_runs_past_index_or_meshlet_room_fall_back_to_indices() {
        let placed = |most, most_indices| PlacedMeshlets {
            first: 0,
            levels: vec![[0, most]],
            most,
            most_indices,
        };
        // Small mesh: 2 meshlets, 18 indices (6 triangles) per instance.
        let small = placed(2, 18);
        // Dense mesh: 100 meshlets, 30_000 indices (10_000 triangles) per instance.
        let dense = placed(100, 30_000);
        // Tiny-triangle mesh: 1_000 meshlets, 3_000 indices (1 triangle/meshlet) per instance.
        let many_meshlets = placed(1_000, 3_000);

        // 1. Overflowing `MOST_MESHLET_INDICES`: run 1 takes a small slice, run 2 asks for
        // `MOST_MESHLET_INDICES` and falls back, run 3 still fits both caps.
        let full_indices_count = (MOST_MESHLET_INDICES / 30_000 + 1) as u32;
        let runs = [(&small, 3), (&dense, full_indices_count), (&small, 4)];
        let mut bounds = Bounds {
            indexed_meshlets: true,
            ..Bounds::default()
        };
        for &(placed, count) in &runs {
            let count = u64::from(count);
            bounds.add(count, count.div_ceil(BLOCK), 1, Some(placed), true, false);
        }
        let w0 = MESHLET_DRAW + 2 * 6;
        let w2 = MESHLET_DRAW + 2 * 8;
        assert_eq!(bounds.meshlet_words, w0 + w2);
        assert_eq!(bounds.meshlet_indices, 3 * 18 + 4 * 18);
        assert_eq!(bounds.by_indices, 1, "dense run past index budget");
        let mut totals = Totals::default();
        let drawn = runs.map(|(placed, count)| {
            totals.take_meshlets(
                placed,
                count,
                bounds.meshlet_words,
                bounds.meshlet_indices,
                true,
            )
        });
        assert_eq!(
            drawn,
            [Some((0, 6, 0, 54)), None, Some((w0 as u32, 8, 54, 72))]
        );
        assert_eq!(u64::from(totals.meshlet_words), bounds.meshlet_words);
        assert_eq!(u64::from(totals.meshlet_indices), bounds.meshlet_indices);

        // 2. Single run exceeding `MOST_INDEXED_MESHLETS` caps its per-run room to
        // `MOST_INDEXED_MESHLETS` (19-bit kept IDs); repeating it overflows `MOST_MESHLET_WORDS`.
        let cap_count = (MOST_INDEXED_MESHLETS / 1_000 + 2) as u32;
        let mut bounds = Bounds {
            indexed_meshlets: true,
            ..Bounds::default()
        };
        // Each capped run takes `MESHLET_DRAW + 2 * MOST_INDEXED_MESHLETS` (~1 Mi words).
        // `MOST_MESHLET_WORDS` (~8 Mi words) holds 8 such runs, and the 9th falls back.
        let mut fitted = 0u64;
        for _ in 0..10 {
            let before = bounds.by_indices;
            let count = u64::from(cap_count);
            bounds.add(
                count,
                count.div_ceil(BLOCK),
                1,
                Some(&many_meshlets),
                true,
                false,
            );
            if bounds.by_indices == before {
                fitted += 1;
            }
        }
        assert!(fitted > 0 && fitted < 10, "fitted {fitted} runs");
        assert_eq!(bounds.by_indices, 10 - fitted);
        assert!(bounds.meshlet_words <= MOST_MESHLET_WORDS);
        assert!(bounds.meshlet_indices <= MOST_MESHLET_INDICES);
        assert_eq!(bounds.meshlet_indices % 3, 0);
        let mut totals = Totals::default();
        let mut taken = 0u64;
        for _ in 0..10 {
            if let Some((_, room, _, idx_room)) = totals.take_meshlets(
                &many_meshlets,
                cap_count,
                bounds.meshlet_words,
                bounds.meshlet_indices,
                true,
            ) {
                assert_eq!(u64::from(room), MOST_INDEXED_MESHLETS);
                assert_eq!(idx_room % 3, 0);
                taken += 1;
            }
        }
        assert_eq!(taken, fitted);
    }

    /// The culling takes a draws' run whole if it fits what the runs before it left, and a scene's
    /// run as far as it fits. Instances count against [`MOST_CULLED`], and their bytes against
    /// [`MOST_CULLED_BYTES`]. Each cap asked past is warned of.
    #[test]
    fn culling_takes_runs_as_far_as_its_budget_holds() {
        // A model's 32 bytes of parameters, a `MeshDraw`'s most, and a game shader's 1 KiB.
        let (model, most, wide) = (32, 64, 1024);
        let mut budget = Budget::default();
        assert_eq!(budget.take(MOST_CULLED - 10, model, true), MOST_CULLED - 10);
        assert_eq!(budget.take(11, model, true), 0, "a draws' run past it");
        assert_eq!(budget.take(10, model, true), 10, "what's left");
        assert_eq!(budget.take(1, model, true), 0, "full");
        assert_eq!(budget.take(5, model, false), 0, "a scene's run, when full");
        assert_eq!((budget.taken, budget.refused), (MOST_CULLED, 17));
        let warned = |budget: &Budget| {
            let capped: [AtomicBool; 2] = Default::default();
            budget.warn(&capped);
            capped.map(AtomicBool::into_inner)
        };
        assert_eq!(warned(&budget), [true, false]);

        // Bytes hold 2^19 instances of a `MeshDraw`'s most parameters, and fewer of more.
        assert_eq!(Budget::default().take(MOST_CULLED, most, true), MOST_CULLED);
        assert_eq!(Budget::default().take(MOST_CULLED, most + 4, true), 0);
        let mut budget = Budget::default();
        let fit = MOST_CULLED_BYTES / (TRANSFORM + ID + wide);
        // A draws' run past them, then a scene's run as far as it fits.
        assert_eq!(budget.take(fit + 1, wide, true), 0);
        assert_eq!(budget.take(fit + 1, wide, false), fit);
        // What's left holds a few instances of no parameters.
        let left = (MOST_CULLED_BYTES - fit * (TRANSFORM + ID + wide)) / (TRANSFORM + ID);
        assert_eq!(budget.take(left + 1, 0, false), left);
        assert_eq!(budget.refused, fit + 1 + 1 + 1);
        assert_eq!(warned(&budget), [false, true], "only the bytes");
    }

    /// The readback splits into draws, instances and 64-bit triangles.
    #[test]
    fn counts_read_back_hold_triangles_past_32_bits() {
        let words = [3u32, 40, 5, 1].map(u32::to_ne_bytes).concat();
        let counts = counts(&words).expect("four words");
        assert_eq!(
            (counts.draws, counts.instances, counts.triangles),
            (3, 40, (1 << 32) + 5)
        );
        assert_eq!(super::counts(&words[..12]), None, "too few");
    }

    /// A depth pyramid halves the view, rounding up, down to a texel, and counts all levels'
    /// texels.
    #[test]
    fn a_depth_pyramid_halves_the_view_down_to_a_texel() {
        // 640 by 360, 320 by 180, ..., 3 by 2, 2 by 1, 1 by 1: 11 levels.
        let texels = [
            640 * 360,
            320 * 180,
            160 * 90,
            80 * 45,
            40 * 23,
            20 * 12,
            10 * 6,
            5 * 3,
            3 * 2,
            2,
            1,
        ];
        assert_eq!(pyramid([1280, 720]), (11, texels.iter().sum()));
        assert_eq!(pyramid([1, 1]), (1, 1), "a texel already");
        assert_eq!(pyramid([2, 1]), (1, 1));
        assert_eq!(pyramid([3, 1]), (2, 2 + 1));
        assert_eq!(
            pyramid([u32::MAX; 2]).0,
            MOST_PYRAMID_LEVELS,
            "the most levels a view's sides make"
        );
    }

    /// Interleaved opaque frame runs sharing `(mesh, shader, faces, clip)` coalesce into single
    /// groups in leader order, while glass, non-culled, clip-differing, and over-budget runs stay
    /// separate or fall back cleanly.
    #[test]
    fn frame_entries_coalesce_mirrored_opaque_runs_and_respect_clips_glass_and_budget() {
        let mut draws = Draws::default();
        let mut push_run = |shader: u32, faces: Faces, clip: Option<[Vec2; 2]>, count: usize| {
            let inst_start = draws.transforms.len();
            draws.transforms.resize(inst_start + count, Mat4::IDENTITY);
            draws.ids.resize(inst_start + count, [0, 0]);
            let param_start = draws.params.len();
            draws.params.resize(param_start + count * 32, 0);
            draws.runs.push(crate::draws::Run {
                mesh: 0,
                shader,
                faces,
                clip,
                instances: inst_start..inst_start + count,
                params: param_start..param_start + count * 32,
                particles: None,
                slots: None,
            });
        };
        let clip_a = Some([Vec2::ZERO, Vec2::ONE]);
        // 0: opaque CCW (2)
        push_run(0, Faces::CounterClockwise, None, 2);
        // 1: opaque CW (3)
        push_run(0, Faces::Clockwise, None, 3);
        // 2: glass CCW (1) — must not coalesce
        push_run(1, Faces::CounterClockwise, None, 1);
        // 3: non-culled blended (1) — ignored by culling
        push_run(2, Faces::Both, None, 1);
        // 4: opaque CCW (4) — coalesces with run 0
        push_run(0, Faces::CounterClockwise, None, 4);
        // 5: opaque CW (5) — coalesces with run 1
        push_run(0, Faces::Clockwise, None, 5);
        // 6: opaque CCW clipped (2)
        push_run(0, Faces::CounterClockwise, clip_a, 2);
        // 7: opaque CCW clipped (65) — coalesces with run 6 (3 gather copies, 2 cull blocks)
        push_run(0, Faces::CounterClockwise, clip_a, 65);
        // 8: glass CCW (1) — must stay separate from run 2
        push_run(1, Faces::CounterClockwise, None, 1);

        let mut culling = Culling::new();
        culling.build_frame_entries_with(&draws, |shader| match shader {
            0 => Some((true, 32)),
            1 => Some((false, 32)),
            _ => None,
        });
        assert_eq!(culling.frame_entries.len(), 5);
        match &culling.frame_entries[0] {
            FrameEntry::Group {
                leader,
                members,
                instances,
                copies,
                ..
            } => {
                assert_eq!(*leader, 0);
                assert_eq!(&culling.group_members[members.clone()], &[0, 4]);
                assert_eq!((*instances, *copies), (6, 2));
            }
            other @ FrameEntry::Single { .. } => panic!("expected CCW group at 0, got {other:?}"),
        }
        match &culling.frame_entries[1] {
            FrameEntry::Group {
                leader,
                members,
                instances,
                copies,
                ..
            } => {
                assert_eq!(*leader, 1);
                assert_eq!(&culling.group_members[members.clone()], &[1, 5]);
                assert_eq!((*instances, *copies), (8, 2));
            }
            other @ FrameEntry::Single { .. } => panic!("expected CW group at 1, got {other:?}"),
        }
        assert_eq!(culling.frame_entries[2], FrameEntry::Single { index: 2 });
        match &culling.frame_entries[3] {
            FrameEntry::Group {
                leader,
                members,
                instances,
                copies,
                ..
            } => {
                assert_eq!(*leader, 6);
                assert_eq!(&culling.group_members[members.clone()], &[6, 7]);
                assert_eq!((*instances, *copies), (67, 3));
            }
            other @ FrameEntry::Single { .. } => {
                panic!("expected clipped CCW group at 6, got {other:?}")
            }
        }
        assert_eq!(culling.frame_entries[4], FrameEntry::Single { index: 8 });

        // `Bounds::upload_bytes` prices gather copies separately from cull blocks.
        let mut single_copy = Bounds::default();
        single_copy.add(4, 1, 8, None, true, false);
        let mut four_copies = Bounds::default();
        four_copies.add(4, 4, 8, None, true, false);
        assert_eq!(
            four_copies.upload_bytes(2) - single_copy.upload_bytes(2),
            3 * size_of::<GpuCopy>() as u64
        );

        // A coalesced group exceeding remaining `Budget` is refused whole so all members fall back
        // to unculled, while a smaller following entry still fits.
        let mut budget = Budget::default();
        assert_eq!(budget.take(MOST_CULLED - 10, 32, true), MOST_CULLED - 10);
        assert_eq!(budget.take(67, 32, true), 0);
        assert_eq!(budget.take(6, 32, true), 6);
        assert_eq!(budget.refused, 67);
    }
}
