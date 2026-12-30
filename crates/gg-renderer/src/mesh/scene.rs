//! The world's batched meshes, opaque and glass: [`Scene`], the changes the engine fills, and
//! [`Kept`], what a renderer keeps of them on the GPU.

use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bytemuck::{Pod, Zeroable};
use gg_core::Result;
use gg_core::math::{Mat3, Mat4, Vec3};
use gg_gpu::{Device, Faces, Frame};

use super::StagedTable;
use super::casters::STILL_AFTER;
use crate::draws::too_many;
use crate::{MeshDraw, halves, model};

/// The world's batched meshes, as changes since
/// [`Uploads::take_scene`](crate::Uploads::take_scene) last took them.
///
/// Renderers keep them on the GPU. Each is an instance of a mesh with a batched shader
/// ([`MeshDraw::batch`]): one writing depth, or the engine's glass shader. Each has a transform,
/// parameters and ID, in a slot its caller picks. Frames draw them at
/// [`Draws::draw_scene`](crate::Draws::draw_scene), culled and batched like other such runs: by
/// shader, mesh, faces and ID. A frame without changes writes nothing, and one changing no more
/// than the last allocates nothing.
#[derive(Debug, Default)]
pub struct Scene {
    pub(crate) changes: Vec<Change>,
}

/// A slot's instance, as [`Scene::changes`] gives it: its transform, ID and draw.
type Set = (Mat4, u64, MeshDraw);

/// A change [`Uploads::take_scene`](crate::Uploads::take_scene) carries to a renderer.
#[derive(Debug)]
pub(crate) enum Change {
    Set {
        slot: u32,
        transform: Mat4,
        id: u64,
        draw: MeshDraw,
    },
    Remove(u32),
    Clear,
}

impl Scene {
    /// Puts in `slot` an instance of `draw` at `transform` with ID `id`, replacing what it held.
    ///
    /// If `draw` culls, the instance draws only its mesh's fronts, like
    /// [`Draws::push_draw`](crate::Draws::push_draw). A renderer keeps 2^21 slots: an instance in a
    /// slot past 2,097,151 doesn't draw, and the renderer warns `renderer.too_many_draws` once a
    /// run.
    ///
    /// # Panics
    ///
    /// - If `draw` isn't batched.
    pub fn set(&mut self, slot: u32, transform: Mat4, draw: &MeshDraw, id: u64) {
        assert!(
            draw.batch().is_some(),
            "a scene's meshes draw with batched shaders"
        );
        self.changes.push(Change::Set {
            slot,
            transform,
            id,
            draw: *draw,
        });
    }

    /// Empties `slot`, if it holds an instance.
    pub fn remove(&mut self, slot: u32) {
        self.changes.push(Change::Remove(slot));
    }

    /// Empties every slot, forgetting earlier changes.
    pub fn clear(&mut self) {
        self.changes.clear();
        self.changes.push(Change::Clear);
    }

    /// What's changed, in order, for tests.
    ///
    /// It gives each slot set (transform, ID and draw) or emptied, and `None` for a clear.
    #[doc(hidden)]
    pub fn changes(&self) -> impl Iterator<Item = Option<(u32, Option<Set>)>> {
        self.changes.iter().map(|change| match *change {
            Change::Set {
                slot,
                transform,
                id,
                draw,
            } => Some((slot, Some((transform, id, draw)))),
            Change::Remove(slot) => Some((slot, None)),
            Change::Clear => None,
        })
    }
}

/// What orders an instance's batch: its shader, mesh and faces (numbered by [`faces`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Batch {
    shader: u32,
    mesh: u32,
    faces: u8,
}

/// An instance in draw order: its batch, ID and slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Member {
    batch: Batch,
    id: u64,
    slot: u32,
}

/// An instance's record: `Record` in `shaders/gather.slang`.
///
/// - Its transform, column-major.
/// - Its transform as of the frame it changed in. Its own transform if new to its slot.
/// - Its ID's low and high halves.
/// - The frame its transform last changed in, low and high words. The gather takes the earlier
///   transform only in that frame, and the current one after.
/// - Its parameters, up to [`MeshDraw::MAX_PARAMS`] bytes, zero-padded.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct Record {
    transform: [f32; 16],
    previous: [f32; 16],
    id: [u32; 2],
    changed: [u32; 2],
    params: [u32; MeshDraw::MAX_PARAMS / 4],
}

const _: () = {
    assert!(offset_of!(Record, transform) == 0);
    assert!(offset_of!(Record, previous) == 64);
    assert!(offset_of!(Record, id) == 128);
    assert!(offset_of!(Record, changed) == 136);
    assert!(offset_of!(Record, params) == 144);
    assert!(size_of::<Record>() == 208);
};

const RECORD: u64 = size_of::<Record>() as u64;

/// A run of one batch, as frames cull and draw it: its mesh, shader, faces, and where its instances
/// are in the order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SceneRun {
    pub(crate) mesh: u32,
    pub(crate) shader: u32,
    pub(crate) faces: Faces,
    pub(crate) first: u32,
    pub(crate) count: u32,
}

/// What a renderer keeps of its scene.
///
/// It keeps each slot's instance, and the instance's record on the CPU and in a GPU table. It keeps
/// the instances by batch then ID on both. Each GPU table grows transactionally via [`StagedTable`]
/// before a frame begins, retains its staged buffer across skip runs without holding a third copy,
/// and shrinks after a window of frames leaves it at most half full.
pub(crate) struct Kept {
    /// By slot: its instance, if any.
    slots: Vec<Option<Member>>,
    records: Vec<Record>,
    /// By slot: whether its record changed since last written. The next field lists the slots that
    /// did.
    dirty: Vec<bool>,
    changed: Vec<u32>,
    /// In draw order.
    members: Vec<Member>,
    /// Instances set since `members` was last ordered, and whether any was taken away.
    added: Vec<Member>,
    removed: bool,
    /// What `members` merges into.
    merged: Vec<Member>,
    /// The runs of `members`, and their slots in order.
    runs: Vec<SceneRun>,
    order: Vec<u32>,
    /// Whether `order` changed since last written.
    reordered: bool,
    /// The GPU's records table and order table, each with transactional staging and shrink window.
    table: StagedTable,
    ordered: StagedTable,
    /// The bytes, and their offsets, a frame writes into the table.
    bytes: Vec<u8>,
    offsets: Vec<u64>,
    /// Whether an instance set past [`MAX_SLOTS`] was warned of.
    capped: AtomicBool,
    /// The slots whose instances move: each was set or changed within [`STILL_AFTER`] frames.
    /// [`Kept::settle`] takes a slot out once its instance has held still that long, or went.
    moving: Vec<u32>,
    /// By slot: whether `moving` lists it. It only grows, so a slot is listed once.
    listed: Vec<bool>,
    /// By slot: the most by which its instance has stirred ([`Moved::One::stirs`]) since it was listed,
    /// but for its coming. Below 1, how far it has gone since, in [`BARELY`]s.
    strays: Vec<f32>,
    /// Whether the last frame's changes swapped most instances for others ([`Kept::replaced`]).
    replaced: bool,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            records: Vec::new(),
            dirty: Vec::new(),
            changed: Vec::new(),
            members: Vec::new(),
            added: Vec::new(),
            removed: false,
            merged: Vec::new(),
            runs: Vec::new(),
            order: Vec::new(),
            reordered: false,
            table: StagedTable::new(LEAST, size_of::<Record>()),
            ordered: StagedTable::new(LEAST, size_of::<u32>()),
            bytes: Vec::new(),
            offsets: Vec::new(),
            capped: AtomicBool::new(false),
            moving: Vec::new(),
            listed: Vec::new(),
            strays: Vec::new(),
            replaced: false,
        }
    }
}

/// An instance that comes, goes or changes, as [`Kept::apply`] tells of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Moved<'a> {
    /// Every instance may have.
    All,
    /// An instance of `mesh` drawn by `shader`, at `transform`.
    One {
        mesh: u32,
        shader: u32,
        transform: &'a [f32; 16],
        /// Whether it held still there, and goes or changes. Otherwise it moves ([`Kept::settle`]),
        /// and was or is there.
        still: bool,
        /// How much its size counts for the light round it: 1 where it comes, goes or sets off after it held
        /// still, [`GLOWS`] where its material or its emissive changes after that, and else 0. One that goes
        /// on changing stirs no more until it has come to rest ([`Kept::settle`]).
        stirs: f32,
    },
}

/// The change of a transform's elements, in world units, below which an instance stays as it was,
/// however many frames it takes: a slow lift goes less than that in each. The engine sets every
/// instance again as the frame's origin moves, each off by its rounding.
const BARELY: f32 = 1.0 / 512.0;

/// By how much larger an instance counts whose material or emissive changes, since it may begin to glow:
/// a panel lights a room that a crate as large hardly darkens.
const GLOWS: f32 = 4.0;

/// What [`Kept::settle`] calls with each instance that comes to hold still.
type Settled<'a> = dyn FnMut(u32, u32, &[f32; 16], f32) + 'a;

/// The fewest records or slots a GPU table holds.
const LEAST: usize = 1024;

/// The most slots a renderer keeps of its scene. An instance set in a slot past it is left out, so
/// it doesn't draw.
///
/// It bounds the GPU table to 416 MiB, 208 bytes a slot, and each frame's write to it. The engine's
/// slots are its entities': an opaque mesh past entity slot 2,097,151 doesn't draw.
pub(crate) const MAX_SLOTS: u32 = 1 << 21;

/// What `faces` orders by among a mesh's runs with one shader.
fn faces(faces: Faces) -> u8 {
    match faces {
        Faces::Both => 0,
        Faces::CounterClockwise => 1,
        Faces::Clockwise => 2,
    }
}

fn faces_of(faces: u8) -> Faces {
    match faces {
        0 => Faces::Both,
        1 => Faces::CounterClockwise,
        _ => Faces::Clockwise,
    }
}

impl Kept {
    /// Moves its records into the space of a frame whose origin is `by` past the last frame's.
    ///
    /// It runs before that frame's changes. Each transform and last-frame transform moves by `-by`.
    /// So a record set again moves from where it was, and one that isn't stays put. The engine sets
    /// every record again when the origin moves. All are written again.
    pub(crate) fn moved(&mut self, by: Vec3) {
        let by = by.to_array();
        for (slot, record) in self.records.iter_mut().enumerate() {
            if self.slots[slot].is_none() {
                continue;
            }
            for (axis, by) in by.into_iter().enumerate() {
                record.transform[12 + axis] -= by;
                record.previous[12 + axis] -= by;
            }
            if !self.dirty[slot] {
                self.dirty[slot] = true;
                self.changed.push(slot as u32);
            }
        }
    }

    /// Takes `changes` in order as frame `frame`'s, the next to begin.
    ///
    /// If any instance came, went or changed batch or ID, it reorders. It merges the sorted
    /// arrivals into those that stayed, costing one pass plus the sort. An instance set again keeps
    /// the transform from the frame's first change, where last frame drew it. A frame that doesn't
    /// begin carries its changes into the next frame, which has the same number. An instance set
    /// past [`MAX_SLOTS`] is left out, warned of once a run (`renderer.too_many_draws`). Slots the
    /// changes empty are [forgotten](Self::forget_emptied).
    ///
    /// It calls `moved` with each instance that comes, goes or changes, as it was and as it is,
    /// and with every instance at a clear. An instance that comes or changes moves from then on
    /// ([`Kept::settle`]).
    ///
    /// Returns whether they changed anything. An instance set as it was changes nothing: the engine
    /// sets each that moves between ticks every frame, though the world holds.
    pub(crate) fn apply(
        &mut self,
        changes: &mut Vec<Change>,
        frame: u64,
        moved: &mut dyn FnMut(Moved<'_>),
    ) -> bool {
        self.replaced = false;
        if changes.is_empty() {
            return false;
        }
        let _zone = gg_core::zone!();
        let mut changed_any = false;
        for change in changes.drain(..) {
            match change {
                Change::Set { slot, .. } if slot >= MAX_SLOTS => {
                    let (most, asked) = (u64::from(MAX_SLOTS), u64::from(slot) + 1);
                    let past = "opaque meshes in slots past it don't draw";
                    too_many(&self.capped, "scene slots", (most, asked), past);
                }
                Change::Set {
                    slot,
                    transform,
                    id,
                    draw,
                } => {
                    let at = slot as usize;
                    if self.slots.len() <= at {
                        self.slots.resize(at + 1, None);
                        self.records.resize(at + 1, Record::zeroed());
                        self.dirty.resize(at + 1, false);
                    }
                    if self.listed.len() <= at {
                        self.listed.resize(at + 1, false);
                        self.strays.resize(at + 1, 0.0);
                    }
                    // As `Draws::push_draw` draws it.
                    let faces = if !draw.culls {
                        Faces::Both
                    } else if Mat3::from_mat4(transform).determinant() < 0.0 {
                        Faces::Clockwise
                    } else {
                        Faces::CounterClockwise
                    };
                    let member = Member {
                        batch: Batch {
                            shader: draw.shader,
                            mesh: draw.mesh,
                            faces: self::faces(faces),
                        },
                        id,
                        slot,
                    };
                    let mut params = [0; MeshDraw::MAX_PARAMS / 4];
                    bytemuck::cast_slice_mut::<u32, u8>(&mut params)[..draw.params().len()]
                        .copy_from_slice(draw.params());
                    // Where last frame drew it: the record before the frame's first change, if the
                    // slot held this entity; else where it is now.
                    let held = self.records[at];
                    let same = self.slots[at] == Some(member)
                        && held.transform.map(f32::to_bits)
                            == transform.to_cols_array().map(f32::to_bits)
                        && held.params == params;
                    if same {
                        continue;
                    }
                    changed_any = true;
                    let other = self.slots[at] != Some(member);
                    if other || !self.listed[at] {
                        self.strays[at] = 0.0;
                    }
                    let strayed = self.strays[at];
                    let goes = (held.transform.iter().zip(transform.to_cols_array()))
                        .map(|(was, is)| (is - was).abs())
                        .fold(0.0, f32::max);
                    let gone = strayed + goes / BARELY;
                    let stirs = if other {
                        1.0
                    } else if strayed < GLOWS && model::glow(&held.params) != model::glow(&params) {
                        GLOWS
                    } else if strayed < 1.0 && gone >= 1.0 {
                        1.0
                    } else {
                        0.0
                    };
                    if !other {
                        self.strays[at] = match stirs > 0.0 || strayed >= 1.0 {
                            true => strayed.max(stirs),
                            false => gone,
                        };
                    }
                    if let Some(Member { batch, .. }) = self.slots[at] {
                        moved(Moved::One {
                            mesh: batch.mesh,
                            shader: batch.shader,
                            transform: &held.transform,
                            still: !self.listed[at],
                            stirs,
                        });
                    }
                    moved(Moved::One {
                        mesh: draw.mesh,
                        shader: draw.shader,
                        transform: &transform.to_cols_array(),
                        still: false,
                        stirs,
                    });
                    if !self.listed[at] {
                        self.listed[at] = true;
                        self.moving.push(slot);
                    }
                    let changed = halves(frame);
                    let previous = match self.slots[at] {
                        Some(held_member) if held_member.id == id && held.changed == changed => {
                            held.previous
                        }
                        Some(held_member) if held_member.id == id => held.transform,
                        _ => transform.to_cols_array(),
                    };
                    if self.slots[at] != Some(member) {
                        self.removed |= self.slots[at].is_some();
                        self.slots[at] = Some(member);
                        self.added.push(member);
                    }
                    self.records[at] = Record {
                        transform: transform.to_cols_array(),
                        previous,
                        id: halves(id),
                        changed,
                        params,
                    };
                    if !self.dirty[at] {
                        self.dirty[at] = true;
                        self.changed.push(slot);
                    }
                }
                Change::Remove(slot) => {
                    if let Some(held) = self.slots.get_mut(slot as usize)
                        && let Some(Member { batch, .. }) = held.take()
                    {
                        let record = &self.records[slot as usize];
                        moved(Moved::One {
                            mesh: batch.mesh,
                            shader: batch.shader,
                            transform: &record.transform,
                            still: !self.listed[slot as usize],
                            stirs: 1.0,
                        });
                        self.removed = true;
                    }
                }
                Change::Clear => {
                    moved(Moved::All);
                    self.slots.fill(None);
                    self.removed = true;
                    self.added.clear();
                }
            }
        }
        if self.added.is_empty() && !self.removed {
            return changed_any;
        }
        let emptied = self.removed;
        // Those that stayed are still in order. The arrivals are sorted, then merged into them.
        let slots = &self.slots;
        let held = |member: &Member| slots[member.slot as usize] == Some(*member);
        let before = self.members.len();
        self.members.retain(held);
        let left = self.members.len();
        self.added.retain(held);
        self.added.sort_unstable();
        self.added.dedup();
        self.merged.clear();
        let (mut stayed, mut came) = (self.members.iter().peekable(), self.added.iter().peekable());
        loop {
            let next = match (stayed.peek(), came.peek()) {
                (Some(&&a), Some(&&b)) if b < a => came.next(),
                (Some(_), _) => stayed.next(),
                (None, Some(_)) => came.next(),
                (None, None) => break,
            };
            self.merged.extend(next.copied());
        }
        // An instance set again as it was, into a slot these changes emptied, both stayed and
        // came. A clear empties each slot this way. Such an instance is drawn once.
        self.merged.dedup();
        self.replaced = 2 * left < before.max(self.merged.len());
        std::mem::swap(&mut self.members, &mut self.merged);
        self.added.clear();
        self.removed = false;
        self.order.clear();
        self.order
            .extend(self.members.iter().map(|member| member.slot));
        self.runs.clear();
        let mut first = 0;
        for batch in self.members.chunk_by(|a, b| a.batch == b.batch) {
            let Batch {
                shader,
                mesh,
                faces,
            } = batch[0].batch;
            let count = batch.len() as u32;
            self.runs.push(SceneRun {
                mesh,
                shader,
                faces: faces_of(faces),
                first,
                count,
            });
            first += count;
        }
        self.reordered = true;
        if emptied {
            self.forget_emptied();
        }
        true
    }

    /// Whether `changes` are enough to leave the scene [`replaced`](Self::replaced).
    pub(crate) fn may_be_replaced(&self, changes: &[Change]) -> bool {
        2 * changes.len() >= self.members.len().max(1)
            || changes.iter().any(|change| matches!(change, Change::Clear))
    }

    /// Whether the last changes applied left fewer than half of the instances as they were, by the greater
    /// count of before and after: the scene is another one. Instances that moved stayed.
    pub(crate) fn replaced(&self) -> bool {
        self.replaced
    }

    /// Lets go of what emptied slots hold: their records waiting to be written, and the slots past
    /// the last that holds an instance. It allocates nothing.
    ///
    /// So the GPU table needs room only up to the last held slot, and a frame writes only held
    /// slots' records. A world that drops its instances needs no room for them, even in a run of
    /// frames skipped for want of memory.
    fn forget_emptied(&mut self) {
        let (slots, dirty) = (&self.slots, &mut self.dirty);
        self.changed.retain(|&slot| {
            let held = slots[slot as usize].is_some();
            dirty[slot as usize] &= held;
            held
        });
        let len = (slots.iter().rposition(Option::is_some)).map_or(0, |last| last + 1);
        self.slots.truncate(len);
        self.records.truncate(len);
        self.dirty.truncate(len);
    }

    /// Takes out of the slots that move each whose instance went, or has held still for
    /// [`STILL_AFTER`] frames by frame `frame`, the next to begin. It calls `settled` with each of
    /// the latter, which holds still from then on: its mesh, its shader, its transform, and the most by
    /// which it has stirred since it came or last held still.
    ///
    /// Run once [`Kept::apply`] has taken the frame's changes, it leaves a slot listed exactly
    /// where `shaders/gather.slang` finds its record changed that recently in that frame.
    pub(crate) fn settle(&mut self, frame: u64, settled: &mut Settled<'_>) {
        let (slots, records, listed) = (&self.slots, &self.records, &mut self.listed);
        let strays = &self.strays;
        self.moving.retain(|&slot| {
            let at = slot as usize;
            let Some(Some(member)) = slots.get(at) else {
                listed[at] = false;
                return false;
            };
            let record = &records[at];
            let changed = u64::from(record.changed[1]) << 32 | u64::from(record.changed[0]);
            if frame.saturating_sub(changed) < STILL_AFTER {
                return true;
            }
            listed[at] = false;
            settled(
                member.batch.mesh,
                member.batch.shader,
                &record.transform,
                strays[at].floor(),
            );
            false
        });
    }

    /// Each instance that moves: the index of its run and its transform. An instance that went
    /// since [`Kept::settle`] last ran is left out.
    pub(crate) fn moving(&self) -> impl Iterator<Item = (usize, Mat4)> + '_ {
        (self.moving_slots()).map(|(run, slot)| (run, self.instance(slot).0))
    }

    /// Each instance that moves, as [`Kept::moving`] has them: the index of its run and its slot.
    pub(crate) fn moving_slots(&self) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.moving.iter().filter_map(|&slot| {
            let batch = (*self.slots.get(slot as usize)?)?.batch;
            let key = |run: &SceneRun| (run.shader, run.mesh, faces(run.faces));
            let run =
                (self.runs).binary_search_by_key(&(batch.shader, batch.mesh, batch.faces), key);
            Some((run.ok()?, slot))
        })
    }

    /// The slots of `run`'s instances, in draw order.
    pub(crate) fn slots(&self, run: &SceneRun) -> &[u32] {
        &self.order[run.first as usize..(run.first + run.count) as usize]
    }

    /// Whether slot `slot`'s instance moves ([`Kept::settle`]).
    pub(crate) fn slot_moves(&self, slot: u32) -> bool {
        self.listed.get(slot as usize).copied().unwrap_or(false)
    }

    /// Slot `slot`'s instance's transform and its parameters' bytes, as many as any draw's.
    pub(crate) fn instance(&self, slot: u32) -> (Mat4, &[u8]) {
        let record = &self.records[slot as usize];
        (
            Mat4::from_cols_array(&record.transform),
            bytemuck::cast_slice(&record.params),
        )
    }

    /// In draw order.
    pub(crate) fn runs(&self) -> &[SceneRun] {
        &self.runs
    }

    /// The transforms of `run`'s instances, in draw order.
    pub(crate) fn transforms(&self, run: &SceneRun) -> impl Iterator<Item = Mat4> + '_ {
        let slots = &self.order[run.first as usize..(run.first + run.count) as usize];
        (slots.iter()).map(|&slot| Mat4::from_cols_array(&self.records[slot as usize].transform))
    }

    /// The transforms of `run`'s instances, in draw order, and whether each currently moves.
    pub(crate) fn transforms_moving(
        &self,
        run: &SceneRun,
    ) -> impl Iterator<Item = (Mat4, bool)> + '_ {
        let slots = &self.order[run.first as usize..(run.first + run.count) as usize];
        (slots.iter()).map(|&slot| {
            let moving = self.listed.get(slot as usize).copied().unwrap_or(false);
            (
                Mat4::from_cols_array(&self.records[slot as usize].transform),
                moving,
            )
        })
    }

    /// The parameter words of `run`'s instances, in draw order.
    pub(crate) fn params(
        &self,
        run: &SceneRun,
    ) -> impl Iterator<Item = &[u32; MeshDraw::MAX_PARAMS / 4]> + '_ {
        let slots = &self.order[run.first as usize..(run.first + run.count) as usize];
        slots
            .iter()
            .map(|&slot| &self.records[slot as usize].params)
    }

    /// Each instance in draw order: its run, its transform and its parameters' bytes, as many as
    /// any draw's.
    pub(crate) fn instances(&self) -> impl Iterator<Item = (&SceneRun, Mat4, &[u8])> + '_ {
        self.runs.iter().flat_map(move |run| {
            let slots = &self.order[run.first as usize..(run.first + run.count) as usize];
            slots.iter().map(move |&slot| {
                let record = &self.records[slot as usize];
                (
                    run,
                    Mat4::from_cols_array(&record.transform),
                    bytemuck::cast_slice(&record.params),
                )
            })
        })
    }

    /// Calls `each` with every instance of one of `ids`, which are sorted, in draw order: its run,
    /// its transform, its ID, and its parameters' bytes, as many as any draw's.
    ///
    /// Each run looks up the fewer of its instances and `ids` among the other, which are both in
    /// the IDs' order.
    pub(crate) fn each_of(&self, ids: &[u64], mut each: impl FnMut(&SceneRun, Mat4, u64, &[u8])) {
        for run in &self.runs {
            let members = &self.members[run.first as usize..(run.first + run.count) as usize];
            let mut found = |member: &Member| {
                let record = &self.records[member.slot as usize];
                let transform = Mat4::from_cols_array(&record.transform);
                each(
                    run,
                    transform,
                    member.id,
                    bytemuck::cast_slice(&record.params),
                );
            };
            if members.len() <= ids.len() {
                let held = |member: &&Member| ids.binary_search(&member.id).is_ok();
                members.iter().filter(held).for_each(found);
                continue;
            }
            for &id in ids {
                let first = members.partition_point(|member| member.id < id);
                let of_id = members[first..].iter().take_while(|member| member.id == id);
                of_id.for_each(&mut found);
            }
        }
    }

    /// Number of tracked slots up to the last live instance.
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Prepares GPU tables for growth or opportunistic shrink before a frame begins.
    ///
    /// Both tables stage beside their active buffers until [`Kept::write`] commits them. If the
    /// order table fails to allocate after the records table staged, the staged records table is
    /// discarded immediately so partial growth holds zero extra memory.
    pub(crate) fn grow(&mut self, device: &Arc<Device>) -> Result<()> {
        let slots = self.slots.len();
        if slots > 0 || self.table.is_active() {
            self.table.prepare(device, slots, "scene")?;
        } else {
            self.table.discard_staged();
        }
        let len = self.order.len();
        let want_order = (self.reordered && len > 0)
            || self.ordered.is_active()
            || len > self.ordered.active_room();
        if want_order {
            if let Err(error) = self.ordered.prepare(device, len, "scene order") {
                self.table.discard_staged();
                return Err(error);
            }
        } else {
            self.ordered.discard_staged();
        }
        Ok(())
    }

    /// Drops staged buffers without disturbing active tables.
    pub(crate) fn discard_staged(&mut self) {
        self.table.discard_staged();
        self.ordered.discard_staged();
    }

    /// Arena bytes `(total, largest)` that [`Kept::write`] uploads: changed records (or every held
    /// record when a table replacement is staged or needed) and the order.
    pub(crate) fn pending_bytes(&self) -> (u64, u64) {
        let order = if (self.reordered || self.ordered.needs_rewrite(self.order.len()))
            && !self.order.is_empty()
        {
            (self.order.len() as u64 * 4).next_multiple_of(16)
        } else {
            0
        };
        let records = if self.table.needs_rewrite(self.slots.len()) {
            self.slots.iter().filter(|slot| slot.is_some()).count()
        } else {
            self.changed.len()
        };
        let records = (records as u64 * RECORD).next_multiple_of(16);
        (records + order, records.max(order))
    }

    /// Marks live model slots dirty when their material handle is in `removed`, so their GPU
    /// records rewrite to row 0 in this frame before the freed material rows can be reused.
    ///
    /// `removed` must be sorted in ascending order.
    pub(super) fn remap_removed_materials(
        &mut self,
        is_model: impl Fn(u32) -> bool,
        removed: &[u32],
    ) {
        debug_assert!(
            removed.windows(2).all(|w| w[0] <= w[1]),
            "removed material handles must be sorted"
        );
        if removed.is_empty() {
            return;
        }
        for (slot, held) in self.slots.iter().enumerate() {
            let Some(member) = held else {
                continue;
            };
            if !is_model(member.batch.shader) {
                continue;
            }
            let handle = self.records[slot].params[0];
            if removed.binary_search(&handle).is_ok() && !self.dirty[slot] {
                self.dirty[slot] = true;
                self.changed.push(slot as u32);
            }
        }
    }

    /// Writes to its GPU tables what changed since last time, before the frame's passes read them.
    ///
    /// It writes changed records at their slots, passing each record's `(shader, params[0])`
    /// through `remap` on a copy so model draws write their material table row while CPU records
    /// keep their monotonic handles. It writes the whole order if it changed, first making tables
    /// that [`Kept::grow`] didn't and taking those it made.
    pub(crate) fn write(
        &mut self,
        device: &Arc<Device>,
        frame: &mut Frame<'_>,
        remap: impl Fn(u32, u32) -> u32,
    ) -> Result<()> {
        self.grow(device)?;
        if self.table.has_staged() {
            let slots = self.dirty.iter_mut().zip(&self.slots).enumerate();
            for (slot, (dirty, held)) in slots {
                if !*dirty && held.is_some() {
                    *dirty = true;
                    self.changed.push(slot as u32);
                }
            }
        }
        if !self.changed.is_empty()
            && let Some((table, _)) = self.table.target_mut()
        {
            let _zone = gg_core::zone!("write scene");
            self.bytes.clear();
            self.offsets.clear();
            for &slot in &self.changed {
                let at = slot as usize;
                let mut record = self.records[at];
                if let Some(member) = self.slots[at] {
                    record.params[0] = remap(member.batch.shader, record.params[0]);
                }
                self.bytes.extend_from_slice(bytemuck::bytes_of(&record));
                self.offsets.push(u64::from(slot) * RECORD);
            }
            frame.write_buffer_pieces(table, RECORD, &self.offsets, &self.bytes)?;
            for slot in self.changed.drain(..) {
                self.dirty[slot as usize] = false;
            }
        }
        self.table.commit(self.slots.len());
        if (self.reordered || self.ordered.has_staged()) && !self.order.is_empty() {
            let (ordered, _) = self.ordered.target_mut().expect("prepared by `grow`");
            frame.write_buffer(ordered, 0, bytemuck::cast_slice(&self.order))?;
            self.reordered = false;
        }
        self.ordered.commit(self.order.len());
        Ok(())
    }

    /// The GPU addresses of its records table and order. 0 for one not made.
    pub(crate) fn addresses(&self) -> [u64; 2] {
        [self.table.address(), self.ordered.address()]
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use gg_core::math::Vec3;

    use super::*;

    fn draw(mesh: u32, shader: u32, handle: u32) -> MeshDraw {
        MeshDraw::from_parts(mesh, shader, true, false, &handle.to_ne_bytes()).expect("four bytes")
    }

    fn at(x: f32) -> Mat4 {
        Mat4::from_translation(Vec3::new(x, 0.0, 0.0))
    }

    fn runs(kept: &Kept) -> Vec<(u32, u32, Faces, Vec<u32>)> {
        let order = |run: &SceneRun| {
            kept.order[run.first as usize..(run.first + run.count) as usize].to_vec()
        };
        (kept.runs.iter())
            .map(|run| (run.shader, run.mesh, run.faces, order(run)))
            .collect()
    }

    /// Instances order by shader, mesh, faces and ID, at any slot, as they come, go and change
    /// batch.
    ///
    /// There is a run per batch. A slot set again with what it held keeps its place, and only its
    /// record changes. Once most were swapped for others, the scene is another one.
    #[test]
    fn instances_order_by_batch_then_id_as_they_come_and_go() {
        let [a, b] = [draw(3, 0, 7), draw(1, 2, 7)];
        let other_mesh = draw(4, 0, 7);
        let culls = MeshDraw { culls: true, ..a };
        let mirror = Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
        let mut scene = Scene::default();
        let mut kept = Kept::default();
        scene.set(4, Mat4::IDENTITY, &b, 9);
        scene.set(6, Mat4::IDENTITY, &other_mesh, 2);
        scene.set(0, Mat4::IDENTITY, &a, 30);
        scene.set(7, Mat4::IDENTITY, &a, 20);
        scene.set(2, mirror, &culls, 5);
        scene.set(3, Mat4::IDENTITY, &culls, 6);
        kept.apply(&mut scene.changes, 1, &mut |_| {});
        let (both, ccw, cw) = (Faces::Both, Faces::CounterClockwise, Faces::Clockwise);
        let want = vec![
            (0, 3, both, vec![7, 0]),
            (0, 3, ccw, vec![3]),
            (0, 3, cw, vec![2]),
            (0, 4, both, vec![6]),
            (2, 1, both, vec![4]),
        ];
        assert_eq!(runs(&kept), want);
        assert!(kept.replaced());

        // Once moved, only its record changes.
        kept.reordered = false;
        scene.set(7, Mat4::from_translation(Vec3::X), &a, 20);
        kept.apply(&mut scene.changes, 2, &mut |_| {});
        assert!(!kept.reordered && !kept.replaced());
        assert_eq!(kept.records[7].transform[12], 1.0);

        scene.remove(0);
        scene.set(5, Mat4::IDENTITY, &a, 1);
        scene.set(4, Mat4::IDENTITY, &a, 40);
        kept.apply(&mut scene.changes, 3, &mut |_| {});
        let want = vec![
            (0, 3, both, vec![5, 7, 4]),
            (0, 3, ccw, vec![3]),
            (0, 3, cw, vec![2]),
            (0, 4, both, vec![6]),
        ];
        assert_eq!(runs(&kept), want);
        assert!(!kept.replaced());

        scene.clear();
        assert!(kept.may_be_replaced(&scene.changes));
        scene.set(1, Mat4::IDENTITY, &b, 3);
        kept.apply(&mut scene.changes, 4, &mut |_| {});
        assert_eq!(runs(&kept), vec![(2, 1, both, vec![1])]);
        assert!(kept.replaced());
        assert!(!kept.may_be_replaced(&scene.changes));
        kept.apply(&mut scene.changes, 5, &mut |_| {});
        assert!(!kept.replaced());
    }

    /// An instance stirs as it comes and goes, as it first moves, however slowly, and as it comes to rest,
    /// and not as it goes on moving, nor where the frame's origin moves and rounds its place otherwise.
    #[test]
    fn instances_stir_as_they_come_go_leave_rest_and_come_to_it() {
        let mut scene = Scene::default();
        let mut kept = Kept::default();
        let mut stirs = |x: Option<f32>, handle: u32, frame: u64| {
            match x {
                Some(x) => scene.set(3, at(x), &draw(3, 0, handle), 9),
                None => scene.remove(3),
            }
            let mut stirred = 0.0f32;
            kept.apply(&mut scene.changes, frame, &mut |moved| {
                if let Moved::One { stirs, .. } = moved {
                    stirred = stirs.max(stirred);
                }
            });
            kept.settle(frame, &mut |_, _, _, strays| stirred = strays.max(stirred));
            stirred
        };
        for (x, material, frame, stirred, what) in [
            (Some(1.0), 7, 1, 1.0, "it comes"),
            (Some(1.0), 7, 1 + STILL_AFTER, 0.0, "it stays"),
            (Some(1.5), 7, 40, 1.0, "it sets off"),
            (Some(2.0), 7, 41, 0.0, "it goes on"),
            (Some(2.0), 7, 41 + STILL_AFTER, 1.0, "it rests"),
            (Some(2.0001), 7, 80, 0.0, "it's placed anew"),
            (Some(2.0001), 7, 80 + STILL_AFTER, 0.0, "and rests"),
            (Some(3.0), 7, 120, 1.0, "it sets off again"),
            (Some(4.0), 8, 121, GLOWS, "and takes another material"),
            (Some(5.0), 9, 122, 0.0, "and more"),
            (Some(5.0), 9, 122 + STILL_AFTER, GLOWS, "it rests again"),
            (Some(5.001), 9, 160, 0.0, "it creeps off"),
            (Some(5.002), 9, 161, 1.0, "it has crept away"),
            (Some(5.003), 9, 162, 0.0, "it creeps on"),
            (Some(5.003), 9, 162 + STILL_AFTER, 1.0, "it rests at last"),
            (None, 9, 200, 1.0, "it goes"),
        ] {
            assert_eq!(stirs(x, material, frame), stirred, "{what}");
        }
    }

    /// An instance set past [`MAX_SLOTS`] is left out, warned of, so the table stays within the
    /// cap. Those within it draw as ever, and removing a slot past it does nothing.
    #[test]
    fn slots_past_the_cap_are_left_out() {
        let a = draw(0, 0, 7);
        let mut scene = Scene::default();
        let mut kept = Kept::default();
        scene.set(3, Mat4::IDENTITY, &a, 1);
        scene.set(MAX_SLOTS, Mat4::IDENTITY, &a, 2);
        scene.set(MAX_SLOTS + 5, Mat4::IDENTITY, &a, 3);
        kept.apply(&mut scene.changes, 1, &mut |_| {});
        let want = vec![(0, 0, Faces::Both, vec![3])];
        assert_eq!(runs(&kept), want);
        assert_eq!(kept.slots.len(), 4);
        assert!(kept.capped.load(Ordering::Relaxed), "warned");
        scene.remove(MAX_SLOTS);
        assert!(!kept.apply(&mut scene.changes, 2, &mut |_| {}));
        assert_eq!(runs(&kept), want);
    }

    /// A slot emptied and set again draws once and uploads once. Removing the last
    /// instance also frees the space up to it, even across frames that skipped uploads.
    #[test]
    fn emptied_slots_hold_no_room_and_draw_once_when_reused() {
        let a = draw(0, 0, 7);
        let mut scene = Scene::default();
        let mut kept = Kept::default();
        let check = |kept: &Kept, slots: &[u32], order_bytes| {
            let len = slots.last().map_or(0, |&last| last as usize + 1);
            assert_eq!(
                [kept.slots.len(), kept.records.len(), kept.dirty.len()],
                [len; 3]
            );
            assert_eq!(kept.changed, slots);
            assert_eq!(
                kept.dirty.iter().filter(|&&dirty| dirty).count(),
                slots.len()
            );
            let records = slots.len() as u64 * RECORD;
            assert_eq!(kept.pending_bytes(), (records + order_bytes, records));
            if slots.is_empty() {
                assert!(kept.runs().is_empty() && kept.order.is_empty());
            } else {
                assert_eq!(runs(kept), [(0, 0, Faces::Both, slots.to_vec())]);
            }
        };
        let slots = [3, 5, 8, 500, 1000];
        for frame in 1..=2 {
            if frame == 2 {
                scene.clear();
            }
            for slot in slots {
                scene.set(slot, Mat4::IDENTITY, &a, u64::from(slot));
            }
            kept.apply(&mut scene.changes, frame, &mut |_| {});
            check(&kept, &slots, 32);
        }

        scene.remove(1000);
        // Slot 5 gets the same instance back, slot 500 gets a new one.
        scene.remove(5);
        scene.set(5, Mat4::IDENTITY, &a, 5);
        scene.remove(500);
        scene.set(500, Mat4::IDENTITY, &a, 70);
        kept.apply(&mut scene.changes, 3, &mut |_| {});
        check(&kept, &[3, 5, 8, 500], 16);

        for slot in [5, 8, 500] {
            scene.remove(slot);
        }
        kept.apply(&mut scene.changes, 4, &mut |_| {});
        check(&kept, &[3], 16);
        scene.clear();
        kept.apply(&mut scene.changes, 5, &mut |_| {});
        check(&kept, &[], 0);
    }

    /// An instance moves from the frame it's set or changed in until it has held still for
    /// [`STILL_AFTER`] frames, when it's told of once as holding still. One that held still is
    /// told of as such where it goes or changes, and one that moves isn't.
    #[test]
    fn instances_move_until_they_have_held_still_long_enough() {
        let [a, b] = [draw(3, 0, 7), draw(1, 2, 7)];
        let mut scene = Scene::default();
        let mut kept = Kept::default();
        // Takes the scene's changes as `frame`'s. Returns each instance told of as having held
        // still where it changed (by its X), then each that came to hold still.
        let frame = |kept: &mut Kept, scene: &mut Scene, frame: u64| {
            let (mut left, mut settled) = (Vec::new(), Vec::new());
            kept.apply(&mut scene.changes, frame, &mut |moved| {
                if let Moved::One {
                    transform,
                    still: true,
                    ..
                } = moved
                {
                    left.push(transform[12]);
                }
            });
            kept.settle(frame, &mut |mesh, shader, transform, _| {
                settled.push((mesh, shader, transform[12]));
            });
            (left, settled)
        };
        let moving = |kept: &Kept| -> Vec<(usize, f32)> {
            let mut moving: Vec<_> = (kept.moving())
                .map(|(run, transform)| (run, transform.w_axis.x))
                .collect();
            moving.sort_by(|a, b| a.partial_cmp(b).expect("no NaN"));
            moving
        };
        scene.set(3, at(1.0), &a, 9);
        scene.set(5, at(2.0), &b, 7);
        assert_eq!(frame(&mut kept, &mut scene, 10), (vec![], vec![]));
        // Each in its run: the scene orders the runs by shader, then mesh.
        assert_eq!(moving(&kept), [(0, 1.0), (1, 2.0)]);
        // One moves on, and the other holds still: it's told of once, in the frame it has held
        // still long enough.
        scene.set(3, at(1.5), &a, 9);
        assert_eq!(frame(&mut kept, &mut scene, 20), (vec![], vec![]));
        let last = 10 + STILL_AFTER;
        assert_eq!(frame(&mut kept, &mut scene, last - 1), (vec![], vec![]));
        assert_eq!(
            frame(&mut kept, &mut scene, last),
            (vec![], vec![(1, 2, 2.0)])
        );
        assert_eq!(moving(&kept), [(0, 1.5)]);
        assert_eq!(frame(&mut kept, &mut scene, last + 1), (vec![], vec![]));
        // Changed as it holds still, it's told of as leaving where it stood, and moves again.
        scene.set(5, at(4.0), &b, 7);
        assert_eq!(frame(&mut kept, &mut scene, last + 2), (vec![2.0], vec![]));
        assert_eq!(moving(&kept), [(0, 1.5), (1, 4.0)]);
        // Set as it is, it changes nothing. Removed as it moves, it's told of as no still one, and
        // never as holding still.
        scene.set(5, at(4.0), &b, 7);
        scene.remove(5);
        assert_eq!(frame(&mut kept, &mut scene, last + 3), (vec![], vec![]));
        assert_eq!(moving(&kept), [(0, 1.5)]);
        let later = last + 3 + STILL_AFTER;
        assert_eq!(
            frame(&mut kept, &mut scene, later),
            (vec![], vec![(3, 0, 1.5)])
        );
        assert_eq!(moving(&kept), []);
        // Removed as it holds still, it's told of as leaving. Its slot, set again, moves.
        scene.remove(3);
        scene.set(3, at(8.0), &b, 4);
        assert_eq!(frame(&mut kept, &mut scene, later + 1), (vec![1.5], vec![]));
        assert_eq!(moving(&kept), [(0, 8.0)]);
        // A clear leaves nothing moving, whatever it's told of.
        scene.clear();
        assert_eq!(frame(&mut kept, &mut scene, later + 2), (vec![], vec![]));
        assert_eq!(moving(&kept), []);
        assert!(kept.moving.is_empty(), "{:?}", kept.moving);
    }

    /// A record keeps last frame's transform from a frame's first change, and the frame it changed
    /// in. An instance new to its slot (another entity's before) starts where it is.
    #[test]
    fn records_keep_where_the_frame_before_drew_them() {
        let a = draw(0, 0, 7);
        let mut scene = Scene::default();
        let mut kept = Kept::default();
        let record = |kept: &Kept| {
            let record = kept.records[3];
            (record.transform[12], record.previous[12], record.changed)
        };
        scene.set(3, at(1.0), &a, 9);
        kept.apply(&mut scene.changes, 5, &mut |_| {});
        assert_eq!(record(&kept), (1.0, 1.0, [5, 0]));

        // Moved twice in a frame, as when a frame that didn't begin leaves its changes.
        scene.set(3, at(2.0), &a, 9);
        kept.apply(&mut scene.changes, 6, &mut |_| {});
        scene.set(3, at(3.0), &a, 9);
        kept.apply(&mut scene.changes, 6, &mut |_| {});
        assert_eq!(record(&kept), (3.0, 1.0, [6, 0]));

        // An origin shift moves both samples together, skipping holes and uploading once.
        kept.dirty[3] = false;
        kept.changed.clear();
        let shift = Vec3::new(5.0, -2.0, 7.0);
        kept.moved(shift);
        let shifted = |x| Mat4::from_translation(Vec3::X * x - shift).to_cols_array();
        assert_eq!(kept.records[3].transform, shifted(3.0));
        assert_eq!(kept.records[3].previous, shifted(1.0));
        kept.moved(-shift);
        assert_eq!(kept.changed, [3]);
        assert_eq!(record(&kept), (3.0, 1.0, [6, 0]));

        // In the next frame, from where that one left it.
        scene.set(3, at(4.0), &a, 9);
        assert!(kept.apply(&mut scene.changes, 7, &mut |_| {}));
        assert_eq!(record(&kept), (4.0, 3.0, [7, 0]));

        // Set as it was, it changes nothing, so the frame after finds it still.
        scene.set(3, at(4.0), &a, 9);
        assert!(!kept.apply(&mut scene.changes, 8, &mut |_| {}));
        assert_eq!(record(&kept), (4.0, 3.0, [7, 0]));
        scene.set(3, at(4.0), &draw(0, 0, 8), 9);
        assert!(
            kept.apply(&mut scene.changes, 8, &mut |_| {}),
            "other parameters"
        );
        assert_eq!(record(&kept), (4.0, 4.0, [8, 0]));

        // Another entity in the slot starts where it is.
        scene.set(3, at(8.0), &a, 2 << 32 | 9);
        assert!(kept.apply(&mut scene.changes, 1 << 32 | 8, &mut |_| {}));
        assert_eq!(record(&kept), (8.0, 8.0, [8, 1]));
        assert_eq!(kept.records[3].id, [9, 2]);
        scene.remove(3);
        assert!(kept.apply(&mut scene.changes, 1 << 32 | 9, &mut |_| {}));
        scene.remove(3);
        assert!(
            !kept.apply(&mut scene.changes, 1 << 32 | 9, &mut |_| {}),
            "emptied"
        );
    }

    /// Removing materials marks only live model slots referencing them dirty without altering
    /// their stored monotonic handles.
    #[test]
    fn remap_removed_materials_marks_only_matching_live_model_slots_dirty() {
        let mut scene = Scene::default();
        let mut kept = Kept::default();
        for (slot, shader, handle) in [(0, 1, 5), (1, 1, 6), (2, 2, 5), (3, 1, 9), (4, 1, 2)] {
            scene.set(
                slot,
                Mat4::IDENTITY,
                &draw(0, shader, handle),
                u64::from(slot),
            );
        }
        scene.remove(3);
        kept.apply(&mut scene.changes, 1, &mut |_| {});
        // Only slot 4 still awaits upload.
        kept.dirty[..3].fill(false);
        kept.changed.retain(|&slot| slot == 4);
        for _ in 0..2 {
            kept.remap_removed_materials(|shader| shader == 1, &[2, 5, 9]);
            assert_eq!(kept.changed, [4, 0]);
            assert_eq!(kept.dirty, [true, false, false, false, true]);
            assert_eq!(kept.records[0].params[0], 5, "the CPU keeps the handle");
        }
    }

    /// Run-scoped parameter iteration visits only that run's instances in draw order, reading
    /// stored parameter words directly without scanning other runs.
    #[test]
    fn params_iterates_each_runs_parameter_words_in_draw_order() {
        let mut scene = Scene::default();
        let mut kept = Kept::default();
        scene.set(0, Mat4::IDENTITY, &draw(0, 1, 10), 30);
        scene.set(1, Mat4::IDENTITY, &draw(0, 2, 42), 5);
        scene.set(2, Mat4::IDENTITY, &draw(0, 1, 20), 10);
        scene.set(3, Mat4::IDENTITY, &draw(0, 2, 99), 2);
        kept.apply(&mut scene.changes, 1, &mut |_| {});

        let runs = kept.runs();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].shader, 1);
        assert_eq!(runs[1].shader, 2);
        let handles =
            |kept: &Kept, run: &SceneRun| -> Vec<u32> { kept.params(run).map(|p| p[0]).collect() };
        assert_eq!(handles(&kept, &runs[0]), [20, 10]);
        assert_eq!(handles(&kept, &runs[1]), [99, 42]);

        scene.remove(2);
        scene.set(3, Mat4::IDENTITY, &draw(0, 2, 77), 2);
        kept.apply(&mut scene.changes, 2, &mut |_| {});
        let runs = kept.runs();
        assert_eq!(handles(&kept, &runs[0]), [10]);
        assert_eq!(handles(&kept, &runs[1]), [77, 42]);
    }
}
