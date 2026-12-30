//! Sprites a renderer keeps between frames, each placed by the shader between where two ticks left
//! it.
//!
//! The engine sets a sprite's record when it changes, at most once a tick for one that moves, and a
//! frame lists the slots it draws ([`Draws::extend_kept_sprites`]). So a frame between ticks costs
//! the CPU four bytes a kept sprite, and a frame the render thread draws again at a later alpha
//! moves them without the main thread.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::math::{Mat4, Quat, Vec3, Vec4};
use gg_gpu::{Device, Frame};

use crate::PackedSheets;
use crate::mesh::StagedTable;
use crate::sprite::{self, Sprite};
#[cfg(doc)]
use crate::{Draws, Uploads};

/// The most slots a renderer keeps of kept sprites. A sprite set in a slot past it isn't kept, and
/// [`KeptSprites::set`] says so.
///
/// It bounds the GPU table to 288 MiB, 144 bytes a slot. The engine's slots are its entities'.
pub const MAX_KEPT_SPRITES: u32 = 1 << 21;

/// Where a kept sprite is at a tick: its translation from the frame's origin, rotation and scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

/// A sprite as a renderer keeps it: `KeptSprite` in `shaders/sprite.slang`, field for field.
///
/// It draws `alpha` of the way from `from` to `to`, where `alpha` is the frame's
/// ([`Draws::set_kept_alpha`]). Each translation, rotation and scale equal in both draws as `to`
/// has it. Rotation takes the shorter way round, normalized, as glam's `Quat::lerp` does on the
/// CPU.
///
/// Its fields are vectors of four and single words only, so its layout is the same under every
/// layout Slang may give a pointer's target.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, NoUninit)]
pub struct KeptSprite {
    /// `from`'s translation, then its scale's X.
    from: [f32; 4],
    from_rotation: [f32; 4],
    /// `to`'s, likewise.
    to: [f32; 4],
    to_rotation: [f32; 4],
    /// `from`'s scale's Y and Z, then `to`'s.
    scales: [f32; 4],
    color: [f32; 4],
    /// The rectangle's top left, then its bottom right.
    rect: [f32; 4],
    /// The rest of [`sprite::Params`], word for word, then the ID's low and high halves and a word
    /// unused.
    words: [u32; 8],
}

const _: () = {
    assert!(offset_of!(KeptSprite, from) == 0);
    assert!(offset_of!(KeptSprite, from_rotation) == 16);
    assert!(offset_of!(KeptSprite, to) == 32);
    assert!(offset_of!(KeptSprite, to_rotation) == 48);
    assert!(offset_of!(KeptSprite, scales) == 64);
    assert!(offset_of!(KeptSprite, color) == 80);
    assert!(offset_of!(KeptSprite, rect) == 96);
    assert!(offset_of!(KeptSprite, words) == 112);
    assert!(size_of::<KeptSprite>() == 144);
};

impl KeptSprite {
    /// `sprite` with the ID `id`, `from` one pose `to` another.
    ///
    /// A cutoff cuts it out, but it blends, as [`Draws::extend_sprites`](crate::Draws) draws it.
    pub fn new(from: Pose, to: Pose, sprite: &Sprite, id: u64) -> Self {
        let words = sprite.params().words();
        let [low, high] = crate::halves(id);
        let floats = |at: usize| std::array::from_fn(|i| f32::from_bits(words[at + i]));
        let quat = |rotation: Quat| rotation.to_array();
        Self {
            from: from.translation.extend(from.scale.x).to_array(),
            from_rotation: quat(from.rotation),
            to: to.translation.extend(to.scale.x).to_array(),
            to_rotation: quat(to.rotation),
            scales: [from.scale.y, from.scale.z, to.scale.y, to.scale.z],
            color: floats(0),
            rect: floats(4),
            words: [
                words[8], words[9], words[10], words[11], words[12], low, high, 0,
            ],
        }
    }

    /// Like [`new`](Self::new), of what `sheets` say the sprite's texture holds of it.
    ///
    /// Returns `None` for a trimmed sheet's sprite that a record can't hold: one that shows several
    /// cells, that snaps, or that turns on its way, round what its texture holds instead of its own
    /// middle.
    #[inline]
    pub fn of_packed(
        [from, to]: [Pose; 2],
        sprite: &Sprite,
        id: u64,
        sheets: &PackedSheets,
    ) -> Option<Self> {
        match sprite.texture.and_then(|texture| sheets.get(texture)) {
            None => Some(Self::new(from, to, sprite, id)),
            Some(sheet) => {
                let ([from, to], sprite) = sheet.kept([from, to], sprite)?;
                Some(Self::new(from, to, &sprite, id))
            }
        }
    }

    /// Its transform `alpha` of the way, as the shader places it, give or take rounding. For tests.
    #[doc(hidden)]
    pub fn transform(&self, alpha: f32) -> Mat4 {
        let [x, y, z, sx] = self.from;
        let [tx, ty, tz, tsx] = self.to;
        let [sy, sz, tsy, tsz] = self.scales;
        let (from_at, to_at) = (Vec3::new(x, y, z), Vec3::new(tx, ty, tz));
        let (from_scale, to_scale) = (Vec3::new(sx, sy, sz), Vec3::new(tsx, tsy, tsz));
        let blend = |from: Vec3, to: Vec3| Vec3::select(from.cmpeq(to), to, from.lerp(to, alpha));
        let (from_rotation, to_rotation) = (
            Quat::from_array(self.from_rotation),
            Quat::from_array(self.to_rotation),
        );
        let rotation = if from_rotation == to_rotation {
            to_rotation
        } else {
            from_rotation.lerp(to_rotation, alpha)
        };
        let scale = blend(from_scale, to_scale);
        Mat4::from_scale_rotation_translation(scale, rotation, blend(from_at, to_at))
    }

    /// Its sprite's parameters, as the sprite shader takes them, and its ID. For tests.
    #[doc(hidden)]
    pub fn drawn(&self) -> (Vec4, u64) {
        (Vec4::from_array(self.color), self.id())
    }

    /// Its ID, 0 for none.
    fn id(&self) -> u64 {
        let [_, _, _, _, _, low, high, _] = self.words;
        u64::from(high) << 32 | u64::from(low)
    }

    /// Its [`sprite::Params`], byte for byte.
    pub(crate) fn params(&self) -> [u8; size_of::<sprite::Params>()] {
        let mut bytes = [0; size_of::<sprite::Params>()];
        let words = bytemuck::cast_slice(&self.color)
            .iter()
            .chain(bytemuck::cast_slice(&self.rect))
            .chain(&self.words[..5]);
        for (at, word) in words.enumerate() {
            bytes[at * 4..at * 4 + 4].copy_from_slice(&u32::to_ne_bytes(*word));
        }
        bytes
    }
}

/// The sprites a renderer keeps, by slot, as the engine sets them.
///
/// [`Uploads::take_kept_sprites`] takes the slots set since last taken, and a frame writes their
/// records into the GPU's table before it draws. A slot never set draws nothing: its record is of
/// no size. It keeps its memory, so frames that set no more slots than before allocate nothing.
#[derive(Default)]
pub struct KeptSprites {
    records: Vec<KeptSprite>,
    /// By slot: whether its record changed since last taken. The next field lists the slots that
    /// did.
    dirty: Vec<bool>,
    changed: Vec<u32>,
}

impl KeptSprites {
    /// Sets slot `slot`'s sprite. Returns whether it's kept: not past [`MAX_KEPT_SPRITES`].
    pub fn set(&mut self, slot: u32, sprite: KeptSprite) -> bool {
        if slot >= MAX_KEPT_SPRITES {
            return false;
        }
        let at = slot as usize;
        if at >= self.records.len() {
            self.records.resize(at + 1, NONE);
            self.dirty.resize(at + 1, false);
        }
        self.records[at] = sprite;
        self.mark(slot);
        true
    }

    /// Slot `slot`'s sprite, if set. For tests.
    #[doc(hidden)]
    pub fn get(&self, slot: u32) -> Option<&KeptSprite> {
        self.records.get(slot as usize)
    }

    /// Marks slot `slot` changed, so its record is taken again.
    fn mark(&mut self, slot: u32) {
        let dirty = &mut self.dirty[slot as usize];
        if !*dirty {
            *dirty = true;
            self.changed.push(slot);
        }
    }

    /// Moves the slots changed since last taken, with their records, after `taken`.
    ///
    /// The slots `taken` holds already are taken again, with their records as they are now. So
    /// frames that don't render hold at most a record a slot.
    pub(crate) fn take(&mut self, taken: &mut Vec<(u32, KeptSprite)>) {
        for (slot, _) in taken.drain(..) {
            self.mark(slot);
        }
        for slot in self.changed.drain(..) {
            self.dirty[slot as usize] = false;
            taken.push((slot, self.records[slot as usize]));
        }
    }
}

/// A record of no size, which draws nothing.
const NONE: KeptSprite = KeptSprite {
    from: [0.0; 4],
    from_rotation: [0.0, 0.0, 0.0, 1.0],
    to: [0.0; 4],
    to_rotation: [0.0, 0.0, 0.0, 1.0],
    scales: [0.0; 4],
    color: [0.0; 4],
    rect: [0.0; 4],
    words: [0; 8],
};

/// Bytes of a record.
const RECORD: u64 = size_of::<KeptSprite>() as u64;

/// The fewest records a GPU table holds.
const LEAST: usize = 1024;

/// What a renderer keeps of the kept sprites: each slot's record on the CPU, and in a GPU table.
///
/// Its GPU buffer grows transactionally via [`StagedTable`] before a frame begins, retains its
/// staged buffer across skip runs, and shrinks after a window of frames draws only slots within
/// half its capacity.
pub(crate) struct Table {
    records: Vec<KeptSprite>,
    /// By slot: whether its record changed since last written. The next field lists the slots that
    /// did.
    dirty: Vec<bool>,
    changed: Vec<u32>,
    /// The GPU's table with transactional staging and shrink window.
    table: StagedTable,
    /// The bytes, and their offsets, a frame writes into the table.
    bytes: Vec<u8>,
    offsets: Vec<u64>,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            dirty: Vec::new(),
            changed: Vec::new(),
            table: StagedTable::new(LEAST, size_of::<KeptSprite>()),
            bytes: Vec::new(),
            offsets: Vec::new(),
        }
    }
}

impl Table {
    /// Takes `changes`, leaving them empty.
    pub(crate) fn apply(&mut self, changes: &mut Vec<(u32, KeptSprite)>) {
        for (slot, record) in changes.drain(..) {
            let at = slot as usize;
            if at >= self.records.len() {
                self.records.resize(at + 1, NONE);
                self.dirty.resize(at + 1, false);
            }
            self.records[at] = record;
            if !self.dirty[at] {
                self.dirty[at] = true;
                self.changed.push(slot);
            }
        }
    }

    /// The ID of the sprite in `slot`, if it was ever set.
    pub(crate) fn id(&self, slot: u32) -> Option<u64> {
        self.records.get(slot as usize).map(KeptSprite::id)
    }

    /// Slot capacity needed on the GPU for `drawn_max_slot` (highest kept-sprite slot drawn this
    /// frame, if any).
    fn needed(&self, drawn_max_slot: Option<u32>) -> usize {
        drawn_max_slot.map_or(0, |slot| (slot as usize + 1).min(self.records.len()))
    }

    /// Prepares the GPU table for `drawn_max_slot` before a frame begins.
    pub(crate) fn prepare(
        &mut self,
        device: &Arc<Device>,
        drawn_max_slot: Option<u32>,
    ) -> Result<()> {
        let needed = self.needed(drawn_max_slot);
        if needed > 0 || self.table.is_active() {
            self.table.prepare(device, needed, "kept sprites")?;
        } else {
            self.table.discard_staged();
        }
        Ok(())
    }

    /// Drops any staged buffer without touching the active table.
    pub(crate) fn discard_staged(&mut self) {
        self.table.discard_staged();
    }

    /// Arena bytes `(total, largest)` that [`Table::write`] will upload for `drawn_max_slot`.
    pub(crate) fn pending_bytes(&self, drawn_max_slot: Option<u32>) -> (u64, u64) {
        let needed = self.needed(drawn_max_slot);
        if self.table.needs_rewrite(needed) {
            let room = if self.table.has_staged() {
                self.table.staged_room()
            } else {
                needed.max(LEAST).next_power_of_two()
            };
            let count = self.records.len().min(room);
            let bytes = (count as u64 * RECORD).next_multiple_of(16);
            (bytes, bytes)
        } else if let Some(&(_, room)) = self.table.active() {
            let count = self
                .changed
                .iter()
                .filter(|&&slot| (slot as usize) < room)
                .count();
            let bytes = (count as u64 * RECORD).next_multiple_of(16);
            (bytes, bytes)
        } else {
            (0, 0)
        }
    }

    /// Writes to the GPU's table what changed since last time (or every live record up to the
    /// table's capacity when replacing/shrinking), before the frame's passes read it.
    pub(crate) fn write(
        &mut self,
        device: &Arc<Device>,
        frame: &mut Frame<'_>,
        drawn_max_slot: Option<u32>,
    ) -> Result<()> {
        self.prepare(device, drawn_max_slot)?;
        let needed = self.needed(drawn_max_slot);
        let rewrite = self.table.has_staged();
        let Some((table, room)) = self.table.target_mut() else {
            return Ok(());
        };
        if rewrite {
            let count = self.records.len().min(room);
            if count > 0 {
                let _zone = gg_core::zone!("write kept sprites");
                frame.write_buffer(table, 0, bytemuck::cast_slice(&self.records[..count]))?;
            }
            for slot in self.changed.drain(..) {
                self.dirty[slot as usize] = false;
            }
        } else if !self.changed.is_empty() {
            let _zone = gg_core::zone!("write kept sprites");
            self.bytes.clear();
            self.offsets.clear();
            for &slot in &self.changed {
                let at = slot as usize;
                if at < room {
                    self.bytes
                        .extend_from_slice(bytemuck::bytes_of(&self.records[at]));
                    self.offsets.push(u64::from(slot) * RECORD);
                }
            }
            if !self.offsets.is_empty() {
                frame.write_buffer_pieces(table, RECORD, &self.offsets, &self.bytes)?;
            }
            for slot in self.changed.drain(..) {
                self.dirty[slot as usize] = false;
            }
        }
        self.table.commit(needed);
        Ok(())
    }

    /// The GPU address of its table, 0 before one is made.
    pub(crate) fn address(&self) -> u64 {
        self.table.address()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames that don't render take each slot once, with its latest record.
    #[test]
    fn slots_taken_again_hold_their_latest_records() {
        let pose = |x: f32| Pose {
            translation: Vec3::new(x, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        };
        let sprite = |x| KeptSprite::new(pose(x), pose(x), &Sprite::default(), 7);
        let mut kept = KeptSprites::default();
        let mut taken = Vec::new();
        assert!(kept.set(3, sprite(1.0)));
        assert!(kept.set(5, sprite(2.0)));
        kept.take(&mut taken);
        assert!(kept.set(3, sprite(4.0)));
        kept.take(&mut taken);
        taken.sort_by_key(|&(slot, _)| slot);
        assert_eq!(taken, vec![(3, sprite(4.0)), (5, sprite(2.0))]);
        assert!(!kept.set(MAX_KEPT_SPRITES, sprite(0.0)));
    }

    /// The transform halfway blends what differs and keeps what doesn't, bit for bit.
    #[test]
    fn a_kept_sprite_blends_what_moved() {
        let from = Pose {
            translation: Vec3::new(0.0, 2.0, 3.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::new(1.0, 5.0, 1.0),
        };
        let to = Pose {
            translation: Vec3::new(4.0, 2.0, 3.0),
            rotation: Quat::from_rotation_z(0.5),
            ..from
        };
        let kept = KeptSprite::new(from, to, &Sprite::default(), 1);
        let halfway = kept.transform(0.5);
        let want = Mat4::from_scale_rotation_translation(
            from.scale,
            Quat::IDENTITY.lerp(to.rotation, 0.5),
            Vec3::new(2.0, 2.0, 3.0),
        );
        assert_eq!(halfway, want);
        assert_eq!(kept.drawn(), (Vec4::ONE, 1));
    }
}
