//! What a table keeps of the world's hash, so that a hash costs what changed since the last one.
//!
//! [`World::hash`](super::World::hash) sums each row's content term and each block's layout digest
//! ([`WorldHash`](super::WorldHash)). A table keeps both from the last hash. Its marks since say
//! which to compute again:
//!
//! - a row's value marked changed after the last hash's change tick (`clean`) gets its term again,
//!   and a row that joined gets every value's. Only blocks whose run of marks ([`RUN`] rows) is
//!   past `clean`, in a column or the joins, are looked in;
//! - a column marked changed whole after it gets every row's term of it again;
//! - a block whose rows' entities changed, by a push or a removal's swap, gets its digest again;
//! - a block whose terms read an entity's ID gets every term again once any entity died or came
//!   back, and one whose terms read an asset's name once the names may have changed.
//!
//! What it keeps is copied with the table. So a snapshot, a restore and a rewind keep it in step
//! with the marks, and a world loaded from a file computes everything once.
//!
//! Atomics hold what a hash writes, because a hash reads the world shared. One hash runs at a time
//! (the world's lock), and its jobs write disjoint blocks, so relaxed order suffices.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64};

use super::hash::{Held, absorb, block_seed};
use super::table::{AnyColumn, Changed, ComponentId, HashBlock, RUN, TermOut};
use super::{Entity, EntityId, World};
use crate::jobs;

/// Rows a block holds: the unit of the layout's digests and of the search for changed rows.
pub(crate) const BLOCK: usize = 64;

// A block's rows are a run of change marks, so a run's mark tells whether a block changed.
const _: () = assert!(BLOCK == RUN);

/// Blocks a job takes: 1,024 rows, a query's run.
const JOB: usize = 16;

/// A block's rows' entities changed since its digest.
const MOVED: u8 = 1;
/// A term of the block read an entity's ID, which reads 0 once the entity dies.
pub(super) const HELD: u8 = 2;
/// A term of the block read an asset's name.
pub(super) const NAMED: u8 = 4;

/// [`BLOCK`] rows of a table, as the last hash left them.
///
/// Its rows' change marks are its table's ([`Changed::run_mark`]).
#[derive(Debug)]
struct Block {
    /// The digest of its rows' entities' IDs in order, as summed into [`Hashed::layout`].
    digest: AtomicU64,
    /// Conservative `(min_slot, max_slot)` packed as `min | (max << 32)` for entity slots read by
    /// rows in this block (`u32::MAX` min and `0` max when none).
    slot_range: AtomicU64,
    /// Conservative 64-bit Bloom mask of entity slots read by rows in this block.
    slot_bloom: AtomicU64,
    /// [`MOVED`], [`HELD`] and [`NAMED`].
    flags: AtomicU8,
}

const EMPTY_RANGE: u64 = u32::MAX as u64;

impl Default for Block {
    fn default() -> Self {
        Self {
            digest: AtomicU64::new(0),
            slot_range: AtomicU64::new(EMPTY_RANGE),
            slot_bloom: AtomicU64::new(0),
            flags: AtomicU8::new(0),
        }
    }
}

impl Block {
    fn new_moved() -> Self {
        Self {
            flags: AtomicU8::new(MOVED),
            ..Self::default()
        }
    }

    #[inline]
    fn pack_range(min: u32, max: u32) -> u64 {
        u64::from(min) | (u64::from(max) << 32)
    }

    #[inline]
    fn unpack_range(packed: u64) -> (u32, u32) {
        (packed as u32, (packed >> 32) as u32)
    }

    fn include_mut(&mut self, r_min: u32, r_max: u32, r_bloom: u64) {
        if r_bloom == 0 {
            return;
        }
        let range = self.slot_range.get_mut();
        let (min, max) = Self::unpack_range(*range);
        *range = Self::pack_range(min.min(r_min), max.max(r_max));
        *self.slot_bloom.get_mut() |= r_bloom;
    }

    #[inline]
    fn may_read_lived(&self, lived_min: u32, lived_max: u32, lived_bloom: u64) -> bool {
        if self.slot_bloom.load(Relaxed) & lived_bloom == 0 {
            return false;
        }
        let (min, max) = Self::unpack_range(self.slot_range.load(Relaxed));
        min <= lived_max && max >= lived_min
    }
}

impl Clone for Block {
    fn clone(&self) -> Self {
        Self {
            digest: AtomicU64::new(self.digest.load(Relaxed)),
            slot_range: AtomicU64::new(self.slot_range.load(Relaxed)),
            slot_bloom: AtomicU64::new(self.slot_bloom.load(Relaxed)),
            flags: AtomicU8::new(self.flags.load(Relaxed)),
        }
    }
}

/// A table's part of the world's hash as of the last hash, and what changed since.
///
/// Invariants, between hashes:
///
/// - `content` is the sum of `terms`, and `layout` the sum of the blocks' digests;
/// - a value's term is its term at the last hash, or 0 if its row joined since; a value whose term
///   may be otherwise now has a mark after `clean`, or its column or row has, or its block reads
///   entities or assets;
/// - a block whose rows' entities aren't those its digest read is [`MOVED`];
/// - a block's slot range and Bloom mask cover every slot its rows' `held` name. They may cover
///   more: only a block computed whole narrows them.
#[derive(Debug)]
pub(crate) struct Hashed {
    /// Each value's term, by row then column: a hash computes again only the values changed, not
    /// their rows' others.
    terms: Vec<AtomicU64>,
    /// The table's columns: `terms`' values a row.
    columns: usize,
    /// Each row's [`Held`], as its words: the slots of the entities its terms read.
    held: Vec<[AtomicU64; 2]>,
    blocks: Vec<Block>,
    content: AtomicU64,
    layout: AtomicU64,
    /// The change tick of the last hash; 0 before the first. Marks at or before it are in
    /// `terms`.
    clean: AtomicU64,
    /// Whether a block is [`MOVED`].
    moved: AtomicBool,
    /// The flags of every block that ever held [`HELD`] or [`NAMED`], or-ed.
    reads: AtomicU8,
}

impl Clone for Hashed {
    fn clone(&self) -> Self {
        Self {
            terms: (self.terms.iter())
                .map(|term| AtomicU64::new(term.load(Relaxed)))
                .collect(),
            held: (self.held.iter())
                .map(|held| {
                    held.each_ref()
                        .map(|word| AtomicU64::new(word.load(Relaxed)))
                })
                .collect(),
            blocks: self.blocks.clone(),
            columns: self.columns,
            content: AtomicU64::new(self.content.load(Relaxed)),
            layout: AtomicU64::new(self.layout.load(Relaxed)),
            clean: AtomicU64::new(self.clean.load(Relaxed)),
            moved: AtomicBool::new(self.moved.load(Relaxed)),
            reads: AtomicU8::new(self.reads.load(Relaxed)),
        }
    }

    /// Copies into the memory it holds.
    fn clone_from(&mut self, source: &Self) {
        let copy = |from: &[AtomicU64], to: &mut Vec<AtomicU64>| {
            to.truncate(from.len());
            for (from, to) in from.iter().zip(to.iter_mut()) {
                *to.get_mut() = from.load(Relaxed);
            }
            let have = to.len();
            to.extend(from[have..].iter().map(|x| AtomicU64::new(x.load(Relaxed))));
        };
        copy(&source.terms, &mut self.terms);
        self.columns = source.columns;
        self.held.truncate(source.held.len());
        for (from, to) in source.held.iter().zip(&mut self.held) {
            for (from, to) in from.iter().zip(to) {
                *to.get_mut() = from.load(Relaxed);
            }
        }
        let have = self.held.len();
        let words = |held: &[AtomicU64; 2]| {
            held.each_ref()
                .map(|word| AtomicU64::new(word.load(Relaxed)))
        };
        self.held.extend(source.held[have..].iter().map(words));
        self.blocks.truncate(source.blocks.len());
        for (from, to) in source.blocks.iter().zip(&mut self.blocks) {
            *to.digest.get_mut() = from.digest.load(Relaxed);
            *to.slot_range.get_mut() = from.slot_range.load(Relaxed);
            *to.slot_bloom.get_mut() = from.slot_bloom.load(Relaxed);
            *to.flags.get_mut() = from.flags.load(Relaxed);
        }
        let have = self.blocks.len();
        self.blocks.extend(source.blocks[have..].iter().cloned());
        *self.content.get_mut() = source.content.load(Relaxed);
        *self.layout.get_mut() = source.layout.load(Relaxed);
        *self.clean.get_mut() = source.clean.load(Relaxed);
        *self.moved.get_mut() = source.moved.load(Relaxed);
        *self.reads.get_mut() = source.reads.load(Relaxed);
    }
}

/// What made blocks' terms stale since the last hash, beside their rows' marks.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Stale<'a> {
    /// The component types changed, as a script's redeclared: every term.
    pub(super) types: bool,
    /// An entity died or came back: terms that read entities.
    pub(super) lives: bool,
    /// The slots whose entities died or came back, if known: only the terms that read them.
    pub(super) lived: Option<&'a [bool]>,
    /// The least and greatest of `lived`'s slots, and their [`slot_bit`](super::hash::slot_bit)s
    /// or-ed: a block whose own don't meet them reads none of those slots. Unread without `lived`.
    pub(super) lived_min: u32,
    pub(super) lived_max: u32,
    pub(super) lived_bloom: u64,
    /// The assets' names may have changed: terms that read them.
    pub(super) names: bool,
}

/// A table as a hash reads it.
pub(super) struct Rows<'t> {
    pub(super) components: &'t [ComponentId],
    pub(super) columns: &'t [Box<dyn AnyColumn>],
    pub(super) changed: &'t [Changed],
    pub(super) joined: &'t Changed,
    pub(super) entities: &'t [Entity],
}

impl Hashed {
    /// The hash's part of a table of `columns` columns and `rows` existing rows, as yet unhashed.
    pub(super) fn with_rows(columns: usize, rows: usize) -> Self {
        let none = Held::default().words();
        let blocks = rows.div_ceil(BLOCK);
        Self {
            terms: (0..rows.saturating_mul(columns))
                .map(|_| AtomicU64::new(0))
                .collect(),
            columns,
            held: (0..rows).map(|_| none.map(AtomicU64::new)).collect(),
            blocks: (0..blocks).map(|_| Block::new_moved()).collect(),
            content: AtomicU64::new(0),
            layout: AtomicU64::new(0),
            clean: AtomicU64::new(0),
            moved: AtomicBool::new(rows > 0),
            reads: AtomicU8::new(0),
        }
    }

    /// The bytes its rows' terms and blocks take.
    pub(super) fn bytes(&self) -> usize {
        self.terms.capacity() * size_of::<AtomicU64>()
            + self.held.capacity() * size_of::<[AtomicU64; 2]>()
            + self.blocks.capacity() * size_of::<Block>()
    }

    /// Gives back the room of its rows' terms and blocks past `rows` rows.
    pub(super) fn shrink_to(&mut self, rows: usize) {
        self.terms.shrink_to(rows * self.columns);
        self.held.shrink_to(rows);
        self.blocks.shrink_to(rows.div_ceil(BLOCK));
    }

    /// Reserves room for `additional` more rows without doubling slack.
    pub(super) fn reserve_exact(&mut self, additional: usize) {
        self.terms
            .reserve_exact(additional.saturating_mul(self.columns));
        self.held.reserve_exact(additional);
        let blocks = (self.held.len().saturating_add(additional)).div_ceil(BLOCK);
        if blocks > self.blocks.len() {
            self.blocks.reserve_exact(blocks - self.blocks.len());
        }
    }

    /// A row pushed. Its term is 0 until the next hash, which finds it by its join's mark.
    pub(super) fn push(&mut self) {
        let row = self.held.len();
        self.terms
            .extend(std::iter::repeat_with(|| AtomicU64::new(0)).take(self.columns));
        let none = Held::default().words();
        self.held.push(none.map(AtomicU64::new));
        if row.is_multiple_of(BLOCK) {
            self.blocks.push(Block::new_moved());
        } else {
            *self.blocks[row / BLOCK].flags.get_mut() |= MOVED;
        }
        *self.moved.get_mut() = true;
    }

    /// `count` rows pushed at once. Their terms are 0 until the next hash, which finds them by
    /// their joins' marks.
    pub(super) fn push_many(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let old_rows = self.held.len();
        let new_rows = old_rows + count;
        self.terms
            .resize_with(new_rows * self.columns, || AtomicU64::new(0));
        let none = Held::default().words();
        self.held.resize_with(new_rows, || none.map(AtomicU64::new));
        if !old_rows.is_multiple_of(BLOCK) {
            *self.blocks[old_rows / BLOCK].flags.get_mut() |= MOVED;
        }
        self.blocks
            .resize_with(new_rows.div_ceil(BLOCK), Block::new_moved);
        *self.moved.get_mut() = true;
    }

    /// Row `row` taken out, the last row taking its place with its term.
    ///
    /// The moved row's marks move with it in its table's change marks.
    pub(super) fn remove(&mut self, row: usize) {
        let last = self.held.len() - 1;
        let columns = self.columns;
        let mut gone = 0u64;
        for column in 0..columns {
            let (at, from) = (row * columns + column, last * columns + column);
            let moved = *self.terms[from].get_mut();
            let term = std::mem::replace(self.terms[at].get_mut(), moved);
            gone = gone.wrapping_add(term);
        }
        self.terms.truncate(last * columns);
        self.held.swap_remove(row);
        let content = self.content.get_mut();
        *content = content.wrapping_sub(gone);
        let flags = self.blocks[last / BLOCK].flags.get_mut();
        *flags |= MOVED;
        let flags = *flags;
        if row != last {
            // The moved row's reads and held-slot summary move with it.
            let moved_words = self.held[row].each_mut().map(|word| *word.get_mut());
            let (r_min, r_max, r_bloom) = Held::summary(moved_words);
            let target = &mut self.blocks[row / BLOCK];
            *target.flags.get_mut() |= MOVED | (flags & (HELD | NAMED));
            target.include_mut(r_min, r_max, r_bloom);
        }
        if last.is_multiple_of(BLOCK) {
            let block = self.blocks.pop().expect("the last row's block");
            let layout = self.layout.get_mut();
            *layout = layout.wrapping_sub(block.digest.into_inner());
        }
        *self.moved.get_mut() = true;
    }

    /// Takes marks up to `tick` as hashed: the terms hold the rows' values as they are.
    pub(super) fn hashed_at(&mut self, tick: u64) {
        *self.clean.get_mut() = tick;
    }

    /// Brings the terms and digests up to date, and returns the table's content and layout sums.
    ///
    /// `now` is the change tick this hash took: marks after it come after the hash. Blocks go to
    /// the job system's threads [`JOB`] at a time. Sums are wrapping, so the order of jobs never
    /// shows.
    pub(super) fn rehash(
        &self,
        rows: &Rows,
        world: &World,
        now: u64,
        stale: Stale<'_>,
    ) -> (u64, u64) {
        let clean = self.clean.load(Relaxed);
        let full = (clean == 0 && !rows.entities.is_empty())
            || stale.types
            || rows.joined.all_since(clean);
        let columns_whole = rows.changed.iter().any(|changed| changed.all_since(clean));
        let reads = self.reads.load(Relaxed);
        let lives = stale.lives && reads & HELD != 0;
        let names = stale.names && reads & NAMED != 0;
        let marked = rows.joined.since(clean) || rows.changed.iter().any(|c| c.since(clean));
        if full || columns_whole || lives || names || marked || self.moved.load(Relaxed) {
            let pass = Pass {
                rows,
                world,
                hashed: self,
                clean,
                full,
                columns_whole,
                lives,
                lived: stale.lived,
                lived_min: stale.lived_min,
                lived_max: stale.lived_max,
                lived_bloom: stale.lived_bloom,
                names,
            };
            let (content, layout, reads) = pass.blocks(0..self.blocks.len());
            self.content.fetch_add(content, Relaxed);
            self.layout.fetch_add(layout, Relaxed);
            self.reads.fetch_or(reads, Relaxed);
            self.moved.store(false, Relaxed);
        }
        self.clean.store(now, Relaxed);
        (self.content.load(Relaxed), self.layout.load(Relaxed))
    }
}

/// A hash's pass over one table's blocks.
struct Pass<'p> {
    rows: &'p Rows<'p>,
    world: &'p World,
    hashed: &'p Hashed,
    clean: u64,
    /// Every value's term is stale.
    full: bool,
    /// A column's every term is stale: one marked changed whole since `clean`.
    columns_whole: bool,
    /// Terms that read entities are stale: those that read `lived`'s slots, if known, else all.
    lives: bool,
    lived: Option<&'p [bool]>,
    lived_min: u32,
    lived_max: u32,
    lived_bloom: u64,
    /// Terms that read assets' names are stale.
    names: bool,
}

impl Pass<'_> {
    /// Brings `blocks` up to date. Returns what their content and layout sums gained, and their
    /// flags of what terms read.
    fn blocks(&self, blocks: std::ops::Range<usize>) -> (u64, u64, u8) {
        if blocks.len() > JOB {
            let mid = blocks.start + blocks.len() / 2;
            let (a, b) = jobs::join(
                || self.blocks(blocks.start..mid),
                || self.blocks(mid..blocks.end),
            );
            return (a.0.wrapping_add(b.0), a.1.wrapping_add(b.1), a.2 | b.2);
        }
        let _zone = (blocks.len() == JOB).then(|| gg_core::zone!("hash job"));
        let (mut content, mut layout, mut reads) = (0u64, 0u64, 0u8);
        for at in blocks {
            let (c, l, r) = self.block(at);
            content = content.wrapping_add(c);
            layout = layout.wrapping_add(l);
            reads |= r;
        }
        (content, layout, reads)
    }

    /// Brings block `at` up to date, like [`blocks`](Self::blocks).
    fn block(&self, at: usize) -> (u64, u64, u8) {
        let Rows {
            components,
            columns,
            changed,
            joined,
            entities,
        } = *self.rows;
        let block = &self.hashed.blocks[at];
        let start = at * BLOCK;
        let end = (start + BLOCK).min(entities.len());
        let mut flags = block.flags.load(Relaxed);
        let lives = self.lives && flags & HELD != 0;
        let whole =
            self.full || (lives && self.lived.is_none()) || (self.names && flags & NAMED != 0);
        // Rows that read an entity that died or came back.
        let lived = match self.lived {
            Some(lived)
                if lives
                    && !whole
                    && block.may_read_lived(self.lived_min, self.lived_max, self.lived_bloom) =>
            {
                (start..end)
                    .filter(|&row| {
                        let words = self.hashed.held[row]
                            .each_ref()
                            .map(|word| word.load(Relaxed));
                        Held::reads_any(words, lived)
                    })
                    .fold(0u64, |mask, row| mask | 1 << (row - start))
            }
            _ => 0,
        };
        let mut content = 0u64;
        let marked = joined.run_mark(at) > self.clean
            || changed.iter().any(|marks| marks.run_mark(at) > self.clean);
        if whole || lived != 0 || marked || self.columns_whole {
            let all = u64::MAX >> (BLOCK - (end - start));
            let rows_of = |marks: &Changed| {
                (start..end)
                    .filter(|&row| marks.row_mark(row) > self.clean)
                    .fold(0u64, |mask, row| mask | 1 << (row - start))
            };
            // The rows whose every value is stale: those that joined, or read an entity that died
            // or came back.
            let rows = match () {
                () if whole => all,
                () if marked => lived | rows_of(joined),
                () => lived,
            };
            let columns_count = self.hashed.columns;
            let mut held = [Held::default(); BLOCK];
            // The rows whose values are stale in some columns only: they keep what their other
            // values read beside what these read now.
            let mut some = 0u64;
            let mut read = 0;
            for (column_at, (column, &id)) in columns.iter().zip(components).enumerate() {
                let mask = match () {
                    () if whole || changed[column_at].all_since(self.clean) => all,
                    () if marked => rows | rows_of(&changed[column_at]),
                    () => rows,
                };
                if mask == 0 {
                    continue;
                }
                let mut new = mask & !rows & !some;
                while new != 0 {
                    let i = new.trailing_zeros() as usize;
                    new &= new - 1;
                    let words = self.hashed.held[start + i]
                        .each_ref()
                        .map(|word| word.load(Relaxed));
                    held[i] = Held::from_words(words);
                }
                some |= mask & !rows;
                let key = self.world.components.key(id);
                let mut terms = [0u64; BLOCK];
                read |= column.add_terms(
                    &HashBlock {
                        start,
                        mask,
                        rows: entities,
                        key,
                        world: self.world,
                    },
                    &mut TermOut {
                        terms: &mut terms,
                        held: &mut held,
                    },
                );
                let mut bits = mask;
                while bits != 0 {
                    let i = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let kept = &self.hashed.terms[(start + i) * columns_count + column_at];
                    let old = kept.swap(terms[i], Relaxed);
                    content = content.wrapping_add(terms[i].wrapping_sub(old));
                }
            }
            let (mut b_min, mut b_max, mut b_bloom) = if whole {
                (u32::MAX, 0u32, 0u64)
            } else {
                let (min, max) = Block::unpack_range(block.slot_range.load(Relaxed));
                (min, max, block.slot_bloom.load(Relaxed))
            };
            let mut bits = rows | some;
            while bits != 0 {
                let i = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let words = held[i].words();
                let (r_min, r_max, r_bloom) = Held::summary(words);
                if r_bloom != 0 {
                    b_min = b_min.min(r_min);
                    b_max = b_max.max(r_max);
                    b_bloom |= r_bloom;
                }
                for (kept, word) in self.hashed.held[start + i].iter().zip(words) {
                    kept.store(word, Relaxed);
                }
            }
            if rows | some != 0 {
                block
                    .slot_range
                    .store(Block::pack_range(b_min, b_max), Relaxed);
                block.slot_bloom.store(b_bloom, Relaxed);
                // A block computed whole reads only what it read now.
                let kept = if whole { flags & MOVED } else { flags };
                flags = kept | read;
            }
        }
        let mut layout = 0u64;
        if flags & MOVED != 0 {
            let id = |entity: Entity| self.world.id(entity).map_or(0, EntityId::get);
            let digest = (entities[start..end].iter())
                .fold(block_seed(at), |state, &entity| absorb(state, id(entity)));
            let old = block.digest.swap(digest, Relaxed);
            layout = digest.wrapping_sub(old);
            flags &= !MOVED;
        }
        block.flags.store(flags, Relaxed);
        (content, layout, flags & (HELD | NAMED))
    }
}
