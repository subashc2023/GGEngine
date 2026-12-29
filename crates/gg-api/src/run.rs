//! Run lifecycle, status, scene, stepping, cell streaming, snapshot, and hotpatch types.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What `ping` answers: frames run, and why frames are paused.
///
/// `frames` stops counting if the main thread hangs. `waiting` is one of:
///
/// - `minimized`: while the main window has no area;
/// - `dialog`: while a file dialog is open;
/// - `menu`: while Windows' window menu is open;
/// - `loading`: while the game loads a scene file or assets, or uploads new ones to the GPU, if
///   nothing else holds;
/// - `breakpoint`: while a script has stopped (`debug`). It comes first, because it holds the main
///   thread no matter what else frames wait for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pulse {
    pub frames: u64,
    pub waiting: Option<String>,
}

/// The game as the answering frame starts.
///
/// `status`, `pause`, `resume`, `play`, `stop`, `step` and a held `input` answer it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// The same context as a field read. Absent from older games.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<Observation>,
    /// The lockstep or rollback peer's comparisons, on `status` with `read` in newer games.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<PeerComparison>,
    /// The ticks run, which number the next tick.
    ///
    /// After a `stop` that brings back the world as edited, they are that world's ticks, so they
    /// may go back.
    pub ticks: u64,
    /// As `pause` and `step` leave it, across `stop` and `play`.
    pub paused: bool,
    /// As `stop` and `--stopped` leave it: the world is the world as edited until `play`.
    ///
    /// No tick changes the world as edited. False from an engine older than `stop`.
    #[serde(default)]
    pub stopped: bool,
    pub frames: u64,
    /// The world's living entities.
    pub entities: usize,
    /// The view's width and height in pixels, as the last frame handed it to the renderer.
    ///
    /// `None` while the view had no area.
    pub view: Option<[u32; 2]>,
    /// The size the game's window opens at, in points, as its app names it.
    ///
    /// It's what a player sees, so an editor frames the view at its shape. `None` from an engine
    /// older than this field.
    #[serde(default)]
    pub window: Option<[u32; 2]>,
    /// The open scene's file from the asset root, such as `scenes/arena.ron`.
    ///
    /// It's what `scene` acts on, of the world as edited. `None` while untitled, as after `new`, in
    /// a game that isn't a project's, and from an engine older than `scene`.
    #[serde(default)]
    pub scene: Option<String>,
    /// Whether the open scene, in the world as edited, differs from its file as `save` would write
    /// it.
    ///
    /// An untitled scene is unsaved when it holds entities. False from an engine older than
    /// `scene`. For a game playing from its start, without a copy, see `stop`.
    #[serde(default)]
    pub unsaved: bool,
    /// The scenes other than the open one with unsaved edits, by path from the asset root.
    ///
    /// Authors made them as a playing copy showed those scenes, having changed to them. `stop`
    /// keeps them, `save` writes them, and opening such a scene shows them. Left out when empty,
    /// and from an engine older than this field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_unsaved: Vec<String>,
    /// The scene the playing copy changed to, from the asset root, where it isn't the open scene.
    ///
    /// It's the scene that edits go to. Left out otherwise, and from an engine older than this
    /// field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playing_scene: Option<String>,
    /// Whether an author's edit has applied to the world as edited since the open scene was last
    /// saved, opened or made new, or its own file's save applied.
    ///
    /// - An author's edit is `apply`, `append`, `amend`, `undo` or `redo`, from a client or the
    ///   Inspector.
    /// - Ticks, scripts' reloads and other scene files' saves don't set it. A saved scene or prefab
    ///   file does where it drops a generator or a grid's shapes, because what they made is then
    ///   in no file. While any of that is left, only a save of the scene clears it.
    /// - A playing copy's edit passes through to the world as edited, setting it there.
    /// - A snapshot keeps it, as across `gg run`'s restarts.
    /// - An undo back to the saved state leaves it true.
    ///
    /// False from an engine older than this field.
    #[serde(default)]
    pub edited: bool,
    /// In a world of cells: how many cells are in, and how many out keep what they held.
    ///
    /// `Cells` cuts the world into scene files that come in around its streaming sources and go out
    /// as they leave. `None` where cells never came in, and from an engine older than cells.
    #[serde(default)]
    pub cells: Option<CellCounts>,
    /// Whether the game's layers want the cursor grabbed, as for looking about with the mouse.
    ///
    /// A grabbed cursor sends raw `motion`, not `cursor` moves. Headless runs have no cursor, and
    /// report what layers want. False from an engine older than this field.
    #[serde(default)]
    pub cursor_grabbed: bool,
    /// When the game last looked at the scene, script and asset files it watches, in ms since the
    /// Unix epoch.
    ///
    /// The files include UI files, prefabs, textures, models... Times are as `gg run`'s file gives
    /// them. Each file saved before then has applied, or warned why not. A scene or a prefab saved
    /// with an asset it names may be refused until a scan finds the asset, and a new prefab goes by
    /// its ID once a scan finds that. So while one waits, the last scan counts among the looks. A
    /// lockstep host's file applies at a tick the host offers.
    ///
    /// It's 0 before the first look. `None` in a game that watches none, and from an engine older
    /// than this field.
    #[serde(default)]
    pub files_looked: Option<u64>,
    /// What the API's `input`s hold down, as [`Handed::held`](crate::Handed::held) names it.
    ///
    /// Left out when nothing is held, and from an engine older than this field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
    /// What the last whole second's frames took, on `status`.
    ///
    /// Left out before a second of frames has run, and from an engine older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_times: Option<FrameTimes>,
}

/// What a second of a game's frames took, as means in milliseconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameTimes {
    /// How many frames it covers.
    pub frames: u64,
    /// From one frame's start to the next's.
    pub frame_ms: f64,
    /// On the GPU. `None` where it writes no timestamps.
    pub gpu_ms: Option<f64>,
    /// The parts of `gpu_ms`, in the order a frame runs them. On a GPU with a compute queue, whose
    /// parts come last, they add up to more, because its queues run side by side.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpu_stages: Vec<StageTime>,
}

/// The GPU time of one stage of a frame, such as `shadows`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StageTime {
    pub stage: String,
    pub ms: f64,
}

/// What this peer compared after both players' inputs arrived.
///
/// This covers the same state as `hash`, even when the simulation has predicted further.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerComparison {
    /// Whether the joiner has taken the host's world and the link is still up.
    pub connected: bool,
    /// Local to this run. Changes on a link change, resync or gap in comparisons.
    pub epoch: u64,
    /// Consecutive ticks with equal hashes in this epoch, inclusive.
    pub matched: Option<ComparedTicks>,
    /// The latest disagreement, kept through resync so a poll cannot mistake recovery for agreement.
    pub mismatch: Option<PeerMismatch>,
}

/// An inclusive range of settled ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparedTicks {
    pub first: u64,
    pub last: u64,
}

/// Where the peers' hashes first differed in an epoch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerMismatch {
    pub epoch: u64,
    /// The first consecutive comparison through `tick`. Equal to `tick` if it differed at once.
    pub first: u64,
    pub tick: u64,
    pub host: crate::Hash,
    pub joiner: crate::Hash,
}

/// The state a client observed between ticks.
///
/// Compare identities for equality. Stopping can restore an earlier generation and tick.
/// The frame has its own identity because drawing can lag behind a read or a viewport change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    /// The run from `logs` and `viewport`. Counts below are local to it.
    pub run: u64,
    pub world: WorldKind,
    /// The current world's serial, distinct for each playing copy.
    pub generation: u64,
    /// The edited world's serial, stable across play and stop.
    pub scene_generation: u64,
    /// The edited world's open file, if any.
    pub scene: Option<String>,
    pub ticks: u64,
    /// Successful changes of code in this run, including script reloads.
    pub code: u64,
    /// Revision of the world as edited. A play-only change leaves it alone.
    pub authored: u64,
    /// An opaque edit revision for [`Apply::if_revision`](crate::Apply::if_revision).
    ///
    /// It changes with the run, world, code and local edits. Simulation ticks and camera
    /// changes don't invalidate it. Guard moving fields with [`Expected`](crate::Expected) too.
    pub revision: String,
    /// Whether this run can check a revision at commit.
    pub guarded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reload: Option<SceneReload>,
    /// The requested viewport revision. Compare with the one in the frame.
    pub viewport: u64,
    /// The last handoff, on a read with `view` after the first frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<crate::Drawn>,
}

/// Which world answers reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorldKind {
    /// A playing copy, even when paused.
    Play,
    /// The world as edited, running no ticks.
    Stopped,
    /// A game running without a separate world as edited.
    Live,
}

/// The last attempt to reload a watched scene file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneReload {
    pub attempt: u64,
    pub path: String,
    /// The refusal's diagnostic code. Absent after a successful reload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// How many of a world's cells are in, and how many out keep what they held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellCounts {
    #[serde(rename = "in")]
    pub cells_in: usize,
    pub kept: usize,
}

/// What `cells` answers: the world's cells, `None` in a world without `Cells`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CellList {
    pub world: Option<WorldCells>,
}

/// A world of cells, as `cells` reads it.
///
/// - `entity`: the entity whose `Cells` the world streams by.
/// - `folder`: from the asset root.
/// - `size`: a cell's side.
/// - `sources`: each entity's with a `StreamingSource` and, while the game is stopped, the
///   viewport's viewpoint.
/// - `cells`: each cell in, coming in, keeping what it held, refused, holding a streamed root or
///   filed in the folder. They're ordered by x, then y, then z.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldCells {
    pub entity: String,
    pub folder: String,
    pub size: f32,
    pub sources: Vec<StreamingSourceAt>,
    pub cells: Vec<CellAt>,
}

/// A streaming source: its entity's ID, where it is, and how far from it cells come in.
///
/// The ID is `None` for the viewport's viewpoint. Where it is, is as the last tick left it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StreamingSourceAt {
    pub entity: Option<String>,
    pub position: [f64; 3],
    pub radius: f32,
}

/// A cell of a world's cells.
///
/// - `cell`: its place on the grid, as its file's name has it, `3_0_-2` for `[3, 0, -2]`.
/// - `file`: whether the folder holds its file, as last listed. Else the game's code `made` it.
/// - `in`, `coming` in as the next tick starts, or `refused` while a streaming source is near.
/// - `kept`: the scene texts it keeps, while out, of what it held.
/// - `roots`: the streamed roots in it.
/// - `unsaved`: whether `scene`'s `save` would write its file, or is refused it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellAt {
    pub cell: [i32; 3],
    pub file: bool,
    pub made: bool,
    #[serde(rename = "in")]
    pub is_in: bool,
    pub coming: bool,
    pub refused: bool,
    pub kept: usize,
    pub roots: usize,
    pub unsaved: bool,
}

/// What `scene` takes: the action, the file, and whether to lose what's there.
///
/// The file is the one to open or save as, absolute or from the asset root. `discard` is for
/// `open` and `new`, and discards unsaved edits. `replace` is for `save` with a path, and replaces
/// another file there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub action: SceneAction,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub discard: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SceneAction {
    Open,
    Save,
    New,
}

/// What `step` takes: the ticks to run, 1 by default and at most 10,000.
///
/// It runs a frame's worth of ticks each frame. The simulation stays paused after. `resume` runs it
/// again, dropping the steps not yet run and answering those waiting. `stop` drops them too, and
/// fails those waiting with `api.stopped`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default = "crate::wire::one")]
    pub ticks: u64,
    /// While paused locally, sample each tick and answer [`crate::Observed`] in place of the status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observe: Option<crate::Observe>,
}

/// What `snapshot` takes: a `path`, and whether to `quit`.
///
/// `path` is an absolute path in a directory that exists. Without it, the file goes in `snapshots`
/// beside the executable, named for the run, as `sandbox-4242-7.snapshot`. The newest 8 there are
/// kept, and older ones are removed as each is written. Those a client named stay, such as
/// `gg run`'s, in a directory of its own.
///
/// With `quit`, the run ends cleanly, like `quit` ends it, once the snapshot is written and
/// answered. Nothing applies between, so a run started again from the snapshot loses no edit
/// answered before.
///
/// With `prepare`, the run holds the frame after saving. An unkeyed `quit` next on that connection
/// commits the restart. A disconnect, another request or 75 seconds without a decision releases
/// the frame. This needs a path, the `quit` grant, no key and no `quit` flag.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quit: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prepare: bool,
}

/// What `snapshot` answers: its path, the ticks run as it was taken, its entities, and its size in
/// bytes.
///
/// A restored run goes on from those ticks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshotted {
    pub path: PathBuf,
    pub ticks: u64,
    pub entities: usize,
    pub bytes: u64,
    /// With `quit` or `prepare`, whether the scenes had unsaved edits at the instant of the snapshot.
    /// What only ticks changed isn't one, but a scene whose file no longer loads counts. Older games
    /// omit it. Keep that snapshot for recovery when in doubt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsaved: Option<bool>,
}

/// What `patch` takes: the jump table `dx tools hotpatch` printed, as printed.
///
/// The table names the patch's library, and maps each function it replaces to its new address.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub table: Value,
    /// Where to write a snapshot, if the game is to restart in place with the patch.
    ///
    /// It's for a patch whose types are laid out unlike the code the game runs. The game:
    ///
    /// - snapshots its world here with the code it runs;
    /// - ends its layers;
    /// - applies the patch;
    /// - builds itself again with the patch's code (`App::hot`);
    /// - restores the snapshot.
    ///
    /// Only for a game whose session says it can ([`Session::hot`](crate::Session::hot)). Lockstep
    /// peers each get their own path, and both restart before the same tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<PathBuf>,
}

/// What `patch` answers: the ticks run as the patch applied.
///
/// The next tick is the first to run the patched code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patched {
    pub ticks: u64,
    /// How the restart in place went, for a patch that asked for one ([`Patch::restart`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restarted: Option<Restarted>,
}

/// How long each stage of a restart in place took, in milliseconds ([`Patch::restart`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restarted {
    /// Writing the snapshot, with the code the game ran.
    pub snapshot_ms: u64,
    /// Ending the layers and dropping the world, the renderer and what else the run held.
    pub teardown_ms: u64,
    /// Loading the patch's library.
    pub apply_ms: u64,
    /// Building the game again with the patch's code.
    pub build_ms: u64,
    /// Starting a renderer, loading the layers and restoring the snapshot.
    pub restore_ms: u64,
    /// How far the process loaded the patch's library from the addresses its link gave, modulo
    /// 2^64.
    ///
    /// Added to an address in the library's symbols, it gives the process's address. The layers
    /// the restart built call `HotFn` with those addresses. `gg run` maps them in later patches by
    /// symbol name. `None` from an engine older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded: Option<u64>,
}
