//! Cached matching table sets per query signature and two-level table bitsets.
//!
//! Queries with many archetype tables avoid scanning every table or empty tables on each tick:
//! [`TableBits`] skips unset tables in 4,096-table blocks, and [`QueryCache`] remembers the
//! matching table indices of multi-component, excluded, or wide single-component queries, updated
//! incrementally as new tables are created.

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Arc;

use super::MOST;
use super::hasher::Mixed;
use super::memory::map_bytes;
use super::table::{ComponentId, Table};

/// Maximum matching table count kept as a flat sorted `Vec<u32>` before promoting to a two-level
/// bitset.
pub(super) const SPARSE_CAP: usize = 256;

/// Stack-only canonical key for a query's required and registered excluded component IDs.
///
/// `ids[..req]` holds sorted ascending required IDs; `ids[req..req + exc]` holds sorted ascending
/// deduplicated excluded IDs; trailing entries are zeroed so derived `Eq` and `Hash` compare
/// canonically.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QueryKey {
    pub(super) ids: [ComponentId; MOST],
    pub(super) req: u8,
    pub(super) exc: u8,
}

impl QueryKey {
    /// Builds a canonical key from required and registered excluded component ID slices.
    pub(super) fn from_slices(req_in: &[ComponentId], exc_in: &[ComponentId]) -> Self {
        debug_assert!(req_in.len() + exc_in.len() <= MOST);
        let mut ids = [ComponentId::default(); MOST];
        let req_len = req_in.len();
        ids[..req_len].copy_from_slice(req_in);
        ids[..req_len].sort_unstable();

        let mut exc_buf = [ComponentId::default(); MOST];
        let exc_raw = exc_in.len();
        exc_buf[..exc_raw].copy_from_slice(exc_in);
        exc_buf[..exc_raw].sort_unstable();
        // Deduplicate repeated `Without<T>` terms in place without allocating.
        let mut exc_len = 0usize;
        for &id in &exc_buf[..exc_raw] {
            if exc_len == 0 || ids[req_len + exc_len - 1] != id {
                ids[req_len + exc_len] = id;
                exc_len += 1;
            }
        }
        Self {
            ids,
            req: req_len as u8,
            exc: exc_len as u8,
        }
    }

    /// Sorted ascending component IDs required on every matching table.
    #[inline]
    pub(super) fn required(&self) -> &[ComponentId] {
        &self.ids[..self.req as usize]
    }

    /// Sorted ascending registered component IDs excluded from every matching table.
    #[inline]
    pub(super) fn excluded(&self) -> &[ComponentId] {
        let start = self.req as usize;
        &self.ids[start..start + self.exc as usize]
    }

    /// Whether `table` holds every required component and none of the excluded components.
    #[inline]
    pub(super) fn matches(&self, table: &Table) -> bool {
        self.required().iter().all(|&id| table.has(id))
            && self.excluded().iter().all(|&id| !table.has(id))
    }
}

/// Two-level bitset over [`World::tables`](super::World::tables) indices.
///
/// Each bit of `words` tracks one table (64 tables per word), and each bit of `summary` tracks one
/// word of `words` (4,096 tables per summary word).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct TableBits {
    words: Vec<u64>,
    summary: Vec<u64>,
    count: usize,
}

impl Clone for TableBits {
    fn clone(&self) -> Self {
        Self {
            words: self.words.clone(),
            summary: self.summary.clone(),
            count: self.count,
        }
    }

    /// Copies into its existing vector allocations so same-shape world copies allocate nothing.
    fn clone_from(&mut self, source: &Self) {
        self.words.clone_from(&source.words);
        self.summary.clone_from(&source.summary);
        self.count = source.count;
    }
}

impl TableBits {
    /// Reserves space for a newly created unset table at `table_idx`.
    pub(super) fn push_empty(&mut self, table_idx: usize) {
        let w = table_idx >> 6;
        if self.words.len() <= w {
            self.words.resize(w + 1, 0);
            let s = w >> 6;
            if self.summary.len() <= s {
                self.summary.resize(s + 1, 0);
            }
        }
    }

    /// Sets the bit for `table_idx`.
    #[inline]
    pub(super) fn set(&mut self, table_idx: usize) {
        let w = table_idx >> 6;
        let s = w >> 6;
        if self.words.len() <= w {
            self.words.resize(w + 1, 0);
        }
        if self.summary.len() <= s {
            self.summary.resize(s + 1, 0);
        }
        let mask = 1u64 << (table_idx & 63);
        if (self.words[w] & mask) == 0 {
            self.words[w] |= mask;
            self.summary[s] |= 1u64 << (w & 63);
            self.count += 1;
        }
    }

    /// Clears the bit for `table_idx`.
    #[inline]
    pub(super) fn clear(&mut self, table_idx: usize) {
        let w = table_idx >> 6;
        if let Some(word) = self.words.get_mut(w) {
            let mask = 1u64 << (table_idx & 63);
            if (*word & mask) != 0 {
                *word &= !mask;
                self.count -= 1;
                if *word == 0 {
                    self.summary[w >> 6] &= !(1u64 << (w & 63));
                }
            }
        }
    }

    /// Whether `table_idx` is set.
    #[inline]
    pub(super) fn is_set(&self, table_idx: usize) -> bool {
        let w = table_idx >> 6;
        self.words
            .get(w)
            .is_some_and(|&word| (word & (1u64 << (table_idx & 63))) != 0)
    }

    /// Whether no bits are set.
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Number of set bits.
    #[inline]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn len(&self) -> usize {
        self.count
    }

    /// Clears all bits while keeping the existing vector capacity.
    pub(super) fn clear_all(&mut self) {
        self.words.clear();
        self.summary.clear();
        self.count = 0;
    }

    /// Rebuilds the bitset for `0..len` from `pred`, retaining vector capacity.
    pub(super) fn rebuild_from(&mut self, len: usize, pred: impl Fn(usize) -> bool) {
        let words_len = len.div_ceil(64);
        let summary_len = words_len.div_ceil(64);
        self.words.clear();
        self.words.resize(words_len, 0);
        self.summary.clear();
        self.summary.resize(summary_len, 0);
        self.count = 0;
        for idx in 0..len {
            if pred(idx) {
                let w = idx >> 6;
                self.words[w] |= 1u64 << (idx & 63);
                self.summary[w >> 6] |= 1u64 << (w & 63);
                self.count += 1;
            }
        }
    }

    /// Rebuilds the bitset from scratch for non-empty `tables`, retaining vector capacity.
    pub(super) fn rebuild(&mut self, tables: &[Table]) {
        self.rebuild_from(tables.len(), |idx| !tables[idx].entities().is_empty());
    }

    /// Raw leaf bitset words (one bit per table).
    #[inline]
    pub(super) fn words(&self) -> &[u64] {
        &self.words
    }

    /// Raw summary words (one bit per word in [`words`](Self::words)).
    #[inline]
    pub(super) fn summary(&self) -> &[u64] {
        &self.summary
    }

    /// Heap capacity held by both bitset levels, in bytes.
    pub(super) fn room_bytes(&self) -> usize {
        self.words.capacity() * size_of::<u64>() + self.summary.capacity() * size_of::<u64>()
    }
}

/// Cursor walking a two-level bitset (or a bitwise combination of two) in ascending index order.
#[derive(Clone, Default)]
pub(super) struct DenseCursor {
    sum_idx: usize,
    sum_bits: u64,
    word_base: usize,
    word_bits: u64,
    cur_word: usize,
}

impl DenseCursor {
    /// Next set index in raw two-level slices `(words, summary)`.
    #[inline]
    pub(super) fn next_single(&mut self, words: &[u64], summary: &[u64]) -> Option<usize> {
        loop {
            if self.word_bits != 0 {
                let bit = self.word_bits.trailing_zeros() as usize;
                self.word_bits &= self.word_bits - 1;
                return Some((self.cur_word << 6) | bit);
            }
            while self.sum_bits == 0 {
                if self.sum_idx >= summary.len() {
                    return None;
                }
                self.sum_bits = summary[self.sum_idx];
                self.word_base = self.sum_idx << 6;
                self.sum_idx += 1;
            }
            let sbit = self.sum_bits.trailing_zeros() as usize;
            self.sum_bits &= self.sum_bits - 1;
            self.cur_word = self.word_base | sbit;
            self.word_bits = words[self.cur_word];
        }
    }

    /// Next set index in `bits`.
    #[inline]
    pub(super) fn next_one(&mut self, bits: &TableBits) -> Option<usize> {
        self.next_single(&bits.words, &bits.summary)
    }

    /// Next index set in both raw two-level bitsets `(a_words, a_summary)` and `(b_words, b_summary)`.
    #[inline]
    pub(super) fn next_and_slices(
        &mut self,
        a_words: &[u64],
        a_summary: &[u64],
        b_words: &[u64],
        b_summary: &[u64],
    ) -> Option<usize> {
        let sum_len = a_summary.len().min(b_summary.len());
        let words_len = a_words.len().min(b_words.len());
        loop {
            if self.word_bits != 0 {
                let bit = self.word_bits.trailing_zeros() as usize;
                self.word_bits &= self.word_bits - 1;
                return Some((self.cur_word << 6) | bit);
            }
            while self.sum_bits == 0 {
                if self.sum_idx >= sum_len {
                    return None;
                }
                self.sum_bits = a_summary[self.sum_idx] & b_summary[self.sum_idx];
                self.word_base = self.sum_idx << 6;
                self.sum_idx += 1;
            }
            let sbit = self.sum_bits.trailing_zeros() as usize;
            self.sum_bits &= self.sum_bits - 1;
            self.cur_word = self.word_base | sbit;
            if self.cur_word < words_len {
                self.word_bits = a_words[self.cur_word] & b_words[self.cur_word];
            }
        }
    }

    /// Next index set in both `a` and `b`.
    #[inline]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn next_and(&mut self, a: &TableBits, b: &TableBits) -> Option<usize> {
        self.next_and_slices(&a.words, &a.summary, &b.words, &b.summary)
    }

    /// Next index set in either `a` or `b`.
    #[inline]
    pub(super) fn next_or(&mut self, a: &TableBits, b: &TableBits) -> Option<usize> {
        let sum_len = a.summary.len().max(b.summary.len());
        loop {
            if self.word_bits != 0 {
                let bit = self.word_bits.trailing_zeros() as usize;
                self.word_bits &= self.word_bits - 1;
                return Some((self.cur_word << 6) | bit);
            }
            while self.sum_bits == 0 {
                if self.sum_idx >= sum_len {
                    return None;
                }
                let sa = a.summary.get(self.sum_idx).copied().unwrap_or(0);
                let sb = b.summary.get(self.sum_idx).copied().unwrap_or(0);
                self.sum_bits = sa | sb;
                self.word_base = self.sum_idx << 6;
                self.sum_idx += 1;
            }
            let sbit = self.sum_bits.trailing_zeros() as usize;
            self.sum_bits &= self.sum_bits - 1;
            self.cur_word = self.word_base | sbit;
            let wa = a.words.get(self.cur_word).copied().unwrap_or(0);
            let wb = b.words.get(self.cur_word).copied().unwrap_or(0);
            self.word_bits = wa | wb;
        }
    }

    /// Next index set in `a` and not set in `b`.
    #[inline]
    pub(super) fn next_and_not(&mut self, a: &TableBits, b: &TableBits) -> Option<usize> {
        loop {
            if self.word_bits != 0 {
                let bit = self.word_bits.trailing_zeros() as usize;
                self.word_bits &= self.word_bits - 1;
                return Some((self.cur_word << 6) | bit);
            }
            while self.sum_bits == 0 {
                if self.sum_idx >= a.summary.len() {
                    return None;
                }
                self.sum_bits = a.summary[self.sum_idx];
                self.word_base = self.sum_idx << 6;
                self.sum_idx += 1;
            }
            let sbit = self.sum_bits.trailing_zeros() as usize;
            self.sum_bits &= self.sum_bits - 1;
            self.cur_word = self.word_base | sbit;
            let wa = a.words[self.cur_word];
            let wb = b.words.get(self.cur_word).copied().unwrap_or(0);
            self.word_bits = wa & !wb;
        }
    }
}

/// First and last set index in `start..end` of `a | b`, using the two-level summaries with zero
/// heap allocations.
pub(super) fn or_bounds(
    a: &TableBits,
    b: &TableBits,
    start: usize,
    end: usize,
) -> Option<(usize, usize)> {
    let max_bits = a.words.len().max(b.words.len()).saturating_mul(64);
    let end = end.min(max_bits);
    if start >= end {
        return None;
    }
    let first_w = start >> 6;
    let last_idx = end - 1;
    let last_w = last_idx >> 6;
    let start_mask = !0u64 << (start & 63);
    let end_mask = !0u64 >> (63 - (last_idx & 63));
    let first_s = first_w >> 6;
    let last_s = last_w >> 6;

    let or_summary = |s: usize| {
        let mut sb =
            a.summary.get(s).copied().unwrap_or(0) | b.summary.get(s).copied().unwrap_or(0);
        if s == first_s {
            sb &= !0u64 << (first_w & 63);
        }
        if s == last_s {
            sb &= !0u64 >> (63 - (last_w & 63));
        }
        sb
    };
    let word_in_range = |w: usize| {
        let mut word = a.words.get(w).copied().unwrap_or(0) | b.words.get(w).copied().unwrap_or(0);
        if w == first_w {
            word &= start_mask;
        }
        if w == last_w {
            word &= end_mask;
        }
        word
    };

    let mut first = None;
    'find_first: for s in first_s..=last_s {
        let mut sb = or_summary(s);
        while sb != 0 {
            let sbit = sb.trailing_zeros() as usize;
            sb &= sb - 1;
            let w = (s << 6) | sbit;
            let word = word_in_range(w);
            if word != 0 {
                first = Some((w << 6) | (word.trailing_zeros() as usize));
                break 'find_first;
            }
        }
    }
    let first = first?;

    for s in (first_s..=last_s).rev() {
        let mut sb = or_summary(s);
        while sb != 0 {
            let sbit = 63 - sb.leading_zeros() as usize;
            sb &= !(1u64 << sbit);
            let w = (s << 6) | sbit;
            let word = word_in_range(w);
            if word != 0 {
                return Some((first, (w << 6) | (63 - word.leading_zeros() as usize)));
            }
        }
    }
    Some((first, first))
}

/// Cached matching table indices for a [`QueryKey`].
#[derive(Clone, Debug)]
pub(super) enum CachedTables {
    /// Sorted ascending matching table indices, kept while count `<= SPARSE_CAP`.
    Sparse(Vec<u32>),
    /// Two-level bitset of matching table indices, promoted once count `> SPARSE_CAP`.
    Dense { words: Vec<u64>, summary: Vec<u64> },
}

impl CachedTables {
    /// Appends a strictly greater matching `table_idx`, promoting to [`Self::Dense`] past
    /// [`SPARSE_CAP`].
    pub(super) fn push(&mut self, table_idx: u32) {
        match self {
            Self::Sparse(list) => {
                debug_assert!(list.last().is_none_or(|&last| last < table_idx));
                if list.len() < SPARSE_CAP {
                    list.push(table_idx);
                    return;
                }
                let max_idx = table_idx as usize;
                let words_len = (max_idx + 1).div_ceil(64);
                let summary_len = words_len.div_ceil(64);
                let mut words = vec![0u64; words_len];
                let mut summary = vec![0u64; summary_len];
                for &idx in list.iter() {
                    let i = idx as usize;
                    let w = i >> 6;
                    words[w] |= 1u64 << (i & 63);
                    summary[w >> 6] |= 1u64 << (w & 63);
                }
                let w = max_idx >> 6;
                words[w] |= 1u64 << (max_idx & 63);
                summary[w >> 6] |= 1u64 << (w & 63);
                *self = Self::Dense { words, summary };
            }
            Self::Dense { words, summary } => {
                let idx = table_idx as usize;
                let w = idx >> 6;
                let s = w >> 6;
                if words.len() <= w {
                    words.resize(w + 1, 0);
                }
                if summary.len() <= s {
                    summary.resize(s + 1, 0);
                }
                words[w] |= 1u64 << (idx & 63);
                summary[s] |= 1u64 << (w & 63);
            }
        }
    }

    /// Heap capacity held by this entry's table list or bitset, in bytes.
    pub(super) fn room_bytes(&self) -> usize {
        match self {
            Self::Sparse(list) => list.capacity() * size_of::<u32>(),
            Self::Dense { words, summary } => {
                words.capacity() * size_of::<u64>() + summary.capacity() * size_of::<u64>()
            }
        }
    }
}

/// One cached query entry, registered under a single anchor component or in `unconstrained`.
struct QuerySlot {
    key: QueryKey,
    tables: Arc<CachedTables>,
    /// Single rarest required component at insert time, or `None` if `key.req == 0`.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    anchor: Option<ComponentId>,
}

/// Per-world cache mapping canonical [`QueryKey`]s to their matching tables.
///
/// Each entry registers under a single `anchor` component (or `unconstrained` when it has no
/// required components), so creating a new archetype table updates every affected entry at most
/// once in place via [`Arc::make_mut`].
#[derive(Default)]
pub(super) struct QueryCache {
    entries: HashMap<QueryKey, u32, Mixed>,
    slots: Vec<QuerySlot>,
    by_required: Vec<Vec<u32>>,
    unconstrained: Vec<u32>,
}

impl QueryCache {
    /// Looks up an already-cached query in O(1), cloning its shared [`Arc`].
    pub(super) fn get(&self, key: &QueryKey) -> Option<Arc<CachedTables>> {
        let &slot = self.entries.get(key)?;
        Some(Arc::clone(&self.slots[slot as usize].tables))
    }

    /// Computes matching tables for `key` without holding any lock.
    pub(super) fn build_tables(
        key: &QueryKey,
        tables: &[Table],
        by_component: &[Vec<u32>],
    ) -> CachedTables {
        let mut cached = CachedTables::Sparse(Vec::new());
        let required = key.required();
        if let Some(anchor) = Self::rarest_required(required, by_component) {
            let candidates = by_component
                .get(anchor.0 as usize)
                .map_or(&[][..], Vec::as_slice);
            for &idx in candidates {
                if key.matches(&tables[idx as usize]) {
                    cached.push(idx);
                }
            }
        } else {
            for (idx, table) in tables.iter().enumerate() {
                if key.matches(table) {
                    cached.push(idx as u32);
                }
            }
        }
        cached
    }

    /// Inserts a pre-built entry, returning the existing entry if another reader raced to insert
    /// the same `key` first.
    pub(super) fn insert(
        &mut self,
        key: QueryKey,
        built: CachedTables,
        by_component: &[Vec<u32>],
    ) -> Arc<CachedTables> {
        if let Some(&slot) = self.entries.get(&key) {
            return Arc::clone(&self.slots[slot as usize].tables);
        }
        let slot = self.insert_new(key, built, by_component);
        Arc::clone(&self.slots[slot].tables)
    }

    /// Lock-free lookup or build-and-insert for `&mut World` callers, returning a direct borrow.
    pub(super) fn get_or_insert_ref(
        &mut self,
        key: QueryKey,
        tables: &[Table],
        by_component: &[Vec<u32>],
    ) -> &CachedTables {
        let slot = if let Some(&slot) = self.entries.get(&key) {
            slot as usize
        } else {
            let built = Self::build_tables(&key, tables, by_component);
            self.insert_new(key, built, by_component)
        };
        &self.slots[slot].tables
    }

    /// Incrementally updates every cached entry that matches newly created `table` at `table_idx`.
    pub(super) fn on_new_table(&mut self, table_idx: u32, table: &Table) {
        for &slot_idx in &self.unconstrained {
            let slot = &mut self.slots[slot_idx as usize];
            debug_assert!(slot.anchor.is_none());
            if slot.key.matches(table) {
                Arc::make_mut(&mut slot.tables).push(table_idx);
            }
        }
        for &comp in table.components() {
            if let Some(list) = self.by_required.get(comp.0 as usize) {
                for &slot_idx in list {
                    let slot = &mut self.slots[slot_idx as usize];
                    debug_assert_eq!(slot.anchor, Some(comp));
                    if slot.key.matches(table) {
                        Arc::make_mut(&mut slot.tables).push(table_idx);
                    }
                }
            }
        }
    }

    /// Clears all cached entries while retaining container capacities.
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.slots.clear();
        for list in &mut self.by_required {
            list.clear();
        }
        self.unconstrained.clear();
    }

    /// Heap capacity held by this cache's maps, slots, lists, and cached table sets, in bytes.
    pub(super) fn room_bytes(&self) -> usize {
        let entries = map_bytes(&self.entries);
        let slots = self.slots.capacity() * size_of::<QuerySlot>()
            + self
                .slots
                .iter()
                .map(|slot| slot.tables.room_bytes())
                .sum::<usize>();
        let by_required = self.by_required.capacity() * size_of::<Vec<u32>>()
            + self
                .by_required
                .iter()
                .map(|list| list.capacity() * size_of::<u32>())
                .sum::<usize>();
        let unconstrained = self.unconstrained.capacity() * size_of::<u32>();
        entries + slots + by_required + unconstrained
    }

    /// Inserts `key` (not yet in `self.entries`) and registers it under its single anchor.
    fn insert_new(
        &mut self,
        key: QueryKey,
        built: CachedTables,
        by_component: &[Vec<u32>],
    ) -> usize {
        let anchor = Self::rarest_required(key.required(), by_component);
        let slot_idx = u32::try_from(self.slots.len()).expect("fewer than 2^32 cached queries");
        self.slots.push(QuerySlot {
            key,
            tables: Arc::new(built),
            anchor,
        });
        self.entries.insert(key, slot_idx);
        match anchor {
            Some(comp) => {
                let at = comp.0 as usize;
                if self.by_required.len() <= at {
                    self.by_required.resize_with(at + 1, Vec::new);
                }
                self.by_required[at].push(slot_idx);
            }
            None => self.unconstrained.push(slot_idx),
        }
        slot_idx as usize
    }

    /// Picks the required component with the fewest tables in `by_component`, or `None` if empty.
    fn rarest_required(required: &[ComponentId], by_component: &[Vec<u32>]) -> Option<ComponentId> {
        let mut best: Option<(ComponentId, usize)> = None;
        for &id in required {
            let count = by_component.get(id.0 as usize).map_or(0, Vec::len);
            if best.is_none_or(|(_, prev)| count < prev) {
                best = Some((id, count));
            }
        }
        best.map(|(id, _)| id)
    }

    /// Asserts every cached entry matches `tables` and its anchor registration is consistent.
    #[cfg(all(test, debug_assertions))]
    pub(super) fn assert_consistent(&self, tables: &[Table]) {
        assert_eq!(self.entries.len(), self.slots.len());
        let mut anchored_counts = vec![0usize; self.slots.len()];
        for &slot_idx in &self.unconstrained {
            let s = slot_idx as usize;
            assert!(self.slots[s].anchor.is_none());
            anchored_counts[s] += 1;
        }
        for (comp_idx, list) in self.by_required.iter().enumerate() {
            for &slot_idx in list {
                let s = slot_idx as usize;
                assert_eq!(self.slots[s].anchor, Some(ComponentId(comp_idx as u32)));
                anchored_counts[s] += 1;
            }
        }
        for (slot_idx, slot) in self.slots.iter().enumerate() {
            assert_eq!(anchored_counts[slot_idx], 1, "slot registered once");
            assert_eq!(self.entries.get(&slot.key), Some(&(slot_idx as u32)));
            let expected: Vec<u32> = tables
                .iter()
                .enumerate()
                .filter(|(_, table)| slot.key.matches(table))
                .map(|(idx, _)| idx as u32)
                .collect();
            match &*slot.tables {
                CachedTables::Sparse(actual) => {
                    assert!(actual.len() <= SPARSE_CAP);
                    assert_eq!(actual, &expected, "sparse cache matches tables");
                }
                CachedTables::Dense { words, summary } => {
                    assert!(expected.len() > SPARSE_CAP);
                    let mut actual = Vec::new();
                    for (w, &word) in words.iter().enumerate() {
                        let sbit = (summary[w >> 6] >> (w & 63)) & 1;
                        assert_eq!(sbit != 0, word != 0, "dense summary bit matches word");
                        let mut bits = word;
                        while bits != 0 {
                            let bit = bits.trailing_zeros() as usize;
                            actual.push(((w << 6) | bit) as u32);
                            bits &= bits - 1;
                        }
                    }
                    assert_eq!(actual, expected, "dense cache matches tables");
                }
            }
        }
    }
}

#[cfg(all(test, debug_assertions))]
impl TableBits {
    /// Asserts every bit, summary bit, and count matches `pred` over `0..len`.
    pub(super) fn assert_consistent_with(&self, len: usize, pred: impl Fn(usize) -> bool) {
        assert_eq!(self.words.len(), len.div_ceil(64));
        assert_eq!(self.summary.len(), self.words.len().div_ceil(64));
        let mut expected_count = 0usize;
        for idx in 0..len {
            let expected = pred(idx);
            if expected {
                expected_count += 1;
            }
            assert_eq!(self.is_set(idx), expected, "table bit for table {idx}");
        }
        assert_eq!(self.count, expected_count, "table bitset count");
        // Trailing bits past `len` in the last word must be zero.
        if let Some(&last) = self.words.last() {
            let rem = len & 63;
            if rem != 0 {
                assert_eq!(last >> rem, 0, "no stray bits past tables.len()");
            }
        }
        for (w, &word) in self.words.iter().enumerate() {
            let sbit = (self.summary[w >> 6] >> (w & 63)) & 1;
            assert_eq!(sbit != 0, word != 0, "summary bit for word {w}");
        }
        if let Some(&last_sum) = self.summary.last() {
            let rem = self.words.len() & 63;
            if rem != 0 {
                assert_eq!(last_sum >> rem, 0, "no stray summary bits");
            }
        }
    }

    /// Asserts every bit and summary bit matches `!table.entities().is_empty()` for `tables`.
    pub(super) fn assert_consistent(&self, tables: &[Table]) {
        self.assert_consistent_with(tables.len(), |idx| !tables[idx].entities().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_one(bits: &TableBits) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cursor = DenseCursor::default();
        while let Some(idx) = cursor.next_one(bits) {
            out.push(idx);
        }
        out
    }

    fn collect_and(a: &TableBits, b: &TableBits) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cursor = DenseCursor::default();
        while let Some(idx) = cursor.next_and(a, b) {
            out.push(idx);
        }
        out
    }

    fn collect_or(a: &TableBits, b: &TableBits) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cursor = DenseCursor::default();
        while let Some(idx) = cursor.next_or(a, b) {
            out.push(idx);
        }
        out
    }

    fn collect_and_not(a: &TableBits, b: &TableBits) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cursor = DenseCursor::default();
        while let Some(idx) = cursor.next_and_not(a, b) {
            out.push(idx);
        }
        out
    }

    #[test]
    fn table_bits_cursor_and_or_bounds_match_naive() {
        let empty = TableBits::default();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert!(!empty.is_set(0));
        assert!(collect_one(&empty).is_empty());
        assert!(collect_and(&empty, &empty).is_empty());
        assert!(collect_or(&empty, &empty).is_empty());
        assert!(collect_and_not(&empty, &empty).is_empty());
        assert_eq!(or_bounds(&empty, &empty, 0, 100), None);
        assert_eq!(or_bounds(&empty, &empty, 50, 50), None);

        // Cover single bits, 64-bit word boundaries (63/64), and 4,096-table summary boundaries
        // (4095/4096) with unequal bitset lengths.
        let len_a = 8205usize;
        let len_b = 4200usize;
        let a_indices = [
            0usize, 1, 63, 64, 127, 128, 4095, 4096, 4097, 8191, 8192, 8204,
        ];
        let b_indices = [1usize, 63, 65, 128, 255, 4095, 4096, 4159, 4160, 4199];

        let mut a = TableBits::default();
        a.push_empty(len_a - 1);
        for &idx in &a_indices {
            a.set(idx);
            // Idempotent re-set must not double-count.
            a.set(idx);
        }
        assert!(!a.is_empty());
        assert_eq!(a.len(), a_indices.len());
        #[cfg(debug_assertions)]
        a.assert_consistent_with(len_a, |idx| a_indices.contains(&idx));

        let mut b = TableBits::default();
        b.rebuild_from(len_b, |idx| b_indices.contains(&idx));
        assert_eq!(b.len(), b_indices.len());
        #[cfg(debug_assertions)]
        b.assert_consistent_with(len_b, |idx| b_indices.contains(&idx));

        // Verify cursors match naive set operations.
        assert_eq!(collect_one(&a), a_indices);
        assert_eq!(collect_one(&b), b_indices);

        let max_len = len_a.max(len_b);
        let expected_and: Vec<usize> = (0..max_len)
            .filter(|i| a_indices.contains(i) && b_indices.contains(i))
            .collect();
        let expected_or: Vec<usize> = (0..max_len)
            .filter(|i| a_indices.contains(i) || b_indices.contains(i))
            .collect();
        let expected_and_not: Vec<usize> = (0..max_len)
            .filter(|i| a_indices.contains(i) && !b_indices.contains(i))
            .collect();
        let expected_b_and_not_a: Vec<usize> = (0..max_len)
            .filter(|i| b_indices.contains(i) && !a_indices.contains(i))
            .collect();

        assert_eq!(collect_and(&a, &b), expected_and);
        assert_eq!(collect_and(&b, &a), expected_and);
        assert_eq!(collect_or(&a, &b), expected_or);
        assert_eq!(collect_or(&b, &a), expected_or);
        assert_eq!(collect_and_not(&a, &b), expected_and_not);
        assert_eq!(collect_and_not(&b, &a), expected_b_and_not_a);

        // Verify `or_bounds` across full range, sub-word ranges, cross-word ranges, cross-summary
        // ranges, empty ranges, and ranges past both bitsets.
        let ranges = [
            (0, 0),
            (0, 1),
            (0, 64),
            (1, 63),
            (2, 63),
            (63, 65),
            (64, 128),
            (66, 127),
            (129, 255),
            (256, 4095),
            (4095, 4097),
            (4096, 4160),
            (4160, 4200),
            (4200, 8191),
            (4200, 8205),
            (8192, 8204),
            (8204, 8205),
            (8205, 9000),
            (0, 9000),
        ];
        for (start, end) in ranges {
            let naive_first = expected_or.iter().copied().find(|&i| i >= start && i < end);
            let naive_last = expected_or
                .iter()
                .rev()
                .copied()
                .find(|&i| i >= start && i < end);
            let expected = naive_first.zip(naive_last);
            assert_eq!(
                or_bounds(&a, &b, start, end),
                expected,
                "range {start}..{end}"
            );
            assert_eq!(
                or_bounds(&b, &a, start, end),
                expected,
                "rev {start}..{end}"
            );
        }

        // Clearing bits updates count and summary words, and `clear_all` retains capacity.
        for &idx in &a_indices {
            a.clear(idx);
            a.clear(idx);
        }
        assert!(a.is_empty());
        assert_eq!(a.len(), 0);
        assert!(collect_one(&a).is_empty());
        #[cfg(debug_assertions)]
        a.assert_consistent_with(len_a, |_| false);

        let cap = a.room_bytes();
        a.clear_all();
        assert_eq!(a.room_bytes(), cap);
        assert!(a.is_empty());
        #[cfg(debug_assertions)]
        a.assert_consistent_with(0, |_| false);
    }
}
