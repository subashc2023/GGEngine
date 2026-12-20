//! Queries: each entity's components of some types, from every table that has them all.

use std::any::{TypeId, type_name};
use std::fmt;
use std::iter::{self, Copied, Zip};
use std::marker::PhantomData;
use std::mem;
use std::ops::{Deref, DerefMut};
use std::slice;
use std::sync::{Arc, PoisonError, RwLock};

use super::MOST;
use super::query_cache::{CachedTables, NonEmptyTables, QueryCache, QueryKey, SPARSE_CAP};
use super::table::{
    AnyColumn, Changed, ComponentId, Components, Reached, RowMark, RowMarks, Table,
};
use super::{Component, Entity, Writable};
use crate::jobs;

/// Rows per job.
///
/// It's a fixed number, never a share of the threads, so rows split the same way on every machine.
/// 1,024 of the sandbox's drifters take about 17 µs in a release build.
const CHUNK: usize = 1024;

/// What a query takes of each entity: `&T`, `&mut T`, [`Mut<T>`], `Entity`, or a tuple of up to 8
/// of them.
///
/// - `&T` reads its `T`.
/// - `&mut T` changes its `T` ([`Writable`] only), and marks every row it reaches changed.
/// - [`Mut<T>`] changes its `T` like `&mut T`, but marks only the rows written.
/// - `Entity` is the entity.
/// - [`Without<T>`], in a tuple, takes only entities without a `T`.
///
/// A query names each component once. [`World::query_mut`](super::World::query_mut) takes any
/// term; [`World::query`](super::World::query) takes only readers.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a query",
    note = "a query's terms are `&T`, `&mut T` and `Mut<T>` for components `T`, and `Entity`, \
            alone or in a tuple of up to 8, such as `(Entity, &Transform, &mut Sprite)`; `&mut` \
            and `Mut` don't take `Parent`, which the world keeps"
)]
pub trait Query: seal::Query {}

/// A [`Query`] of `&T` and `Entity` terms only, for [`World::query`](super::World::query).
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a query that only reads",
    note = "`World::query` takes `&T` and `Entity` terms, alone or in a tuple of up to 8; \
            `&mut T` and `Mut<T>` need `World::query_mut`"
)]
pub trait ReadOnlyQuery: Query + seal::ReadOnlyQuery {}

/// Cursor walking a two-level bitset (or intersection of two) in ascending table index order.
#[derive(Default)]
struct DenseCursor {
    sum_idx: usize,
    sum_bits: u64,
    word_base: usize,
    word_bits: u64,
    cur_word: usize,
}

impl DenseCursor {
    #[inline]
    fn next_single(&mut self, words: &[u64], summary: &[u64]) -> Option<usize> {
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

    #[inline]
    fn next_and(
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
}

enum TableScan<'w> {
    Empty,
    NonEmpty {
        tables: &'w [Table],
        non_empty: &'w NonEmptyTables,
        cursor: DenseCursor,
    },
    Slice {
        tables: &'w [Table],
        non_empty: &'w NonEmptyTables,
        indices: slice::Iter<'w, u32>,
    },
    CachedSparse {
        tables: &'w [Table],
        non_empty: &'w NonEmptyTables,
        cached: Arc<CachedTables>,
        pos: usize,
    },
    CachedDense {
        tables: &'w [Table],
        non_empty: &'w NonEmptyTables,
        cached: Arc<CachedTables>,
        cursor: DenseCursor,
    },
}

impl<'w> TableScan<'w> {
    #[inline]
    fn next_table(&mut self) -> Option<&'w Table> {
        match self {
            Self::Empty => None,
            Self::NonEmpty {
                tables,
                non_empty,
                cursor,
            } => {
                let idx = cursor.next_single(non_empty.words(), non_empty.summary())?;
                Some(&tables[idx])
            }
            Self::Slice {
                tables,
                non_empty,
                indices,
            } => {
                for &idx in indices.by_ref() {
                    let i = idx as usize;
                    if non_empty.is_set(i) {
                        return Some(&tables[i]);
                    }
                }
                None
            }
            Self::CachedSparse {
                tables,
                non_empty,
                cached,
                pos,
            } => {
                let CachedTables::Sparse(list) = &**cached else {
                    unreachable!("CachedSparse holds CachedTables::Sparse");
                };
                while *pos < list.len() {
                    let i = list[*pos] as usize;
                    *pos += 1;
                    if non_empty.is_set(i) {
                        return Some(&tables[i]);
                    }
                }
                None
            }
            Self::CachedDense {
                tables,
                non_empty,
                cached,
                cursor,
            } => {
                let CachedTables::Dense { words, summary } = &**cached else {
                    unreachable!("CachedDense holds CachedTables::Dense");
                };
                let idx =
                    cursor.next_and(words, summary, non_empty.words(), non_empty.summary())?;
                Some(&tables[idx])
            }
        }
    }
}

enum TableScanMut<'w> {
    Empty,
    NonEmpty {
        tables: &'w mut [Table],
        offset: usize,
        non_empty: &'w NonEmptyTables,
        cursor: DenseCursor,
    },
    Slice {
        tables: &'w mut [Table],
        offset: usize,
        non_empty: &'w NonEmptyTables,
        indices: slice::Iter<'w, u32>,
    },
    Dense {
        tables: &'w mut [Table],
        offset: usize,
        cached_words: &'w [u64],
        cached_summary: &'w [u64],
        non_empty: &'w NonEmptyTables,
        cursor: DenseCursor,
    },
}

impl<'w> TableScanMut<'w> {
    #[inline]
    fn take_table(
        tables: &mut &'w mut [Table],
        offset: &mut usize,
        target: usize,
    ) -> &'w mut Table {
        let skip = target - *offset;
        let (_, rest) = mem::take(tables).split_at_mut(skip);
        let (table, tail) = rest.split_first_mut().expect("indexed table exists");
        *tables = tail;
        *offset = target + 1;
        table
    }

    #[inline]
    fn next_table(&mut self) -> Option<&'w mut Table> {
        match self {
            Self::Empty => None,
            Self::NonEmpty {
                tables,
                offset,
                non_empty,
                cursor,
            } => {
                let target = cursor.next_single(non_empty.words(), non_empty.summary())?;
                Some(Self::take_table(tables, offset, target))
            }
            Self::Slice {
                tables,
                offset,
                non_empty,
                indices,
            } => {
                for &idx in indices.by_ref() {
                    let target = idx as usize;
                    if non_empty.is_set(target) {
                        return Some(Self::take_table(tables, offset, target));
                    }
                }
                None
            }
            Self::Dense {
                tables,
                offset,
                cached_words,
                cached_summary,
                non_empty,
                cursor,
            } => {
                let target = cursor.next_and(
                    cached_words,
                    cached_summary,
                    non_empty.words(),
                    non_empty.summary(),
                )?;
                Some(Self::take_table(tables, offset, target))
            }
        }
    }
}

/// The entities a [`World::query`](super::World::query) finds, table by table.
pub struct QueryIter<'w, Q: ReadOnlyQuery> {
    tables: TableScan<'w>,
    /// `None` if a component it needs has never been in the world: no table matches.
    needs: Option<Q::Needs>,
    /// The rows left of the table it's in.
    rows: Option<Q::Fetch<'w>>,
}

/// The entities a [`World::query_mut`](super::World::query_mut) finds, table by table.
pub struct QueryIterMut<'w, Q: Query> {
    tables: TableScanMut<'w>,
    needs: Option<Q::Needs>,
    rows: Option<Q::Fetch<'w>>,
    /// The tick that marks changed the `&mut` terms' columns, at all rows, in each table reached,
    /// written or not, and the rows that `Mut` terms write
    /// ([`World::query_mut`](super::World::query_mut) says what each costs).
    tick: u64,
}

impl<'w, Q: ReadOnlyQuery> QueryIter<'w, Q> {
    pub(super) fn new(
        tables: &'w [Table],
        by_component: &'w [Vec<u32>],
        components: &Components,
        non_empty: &'w NonEmptyTables,
        query_cache: &RwLock<QueryCache>,
    ) -> Self {
        Q::check();
        let needs = Q::needs(components);
        let scan = match needs {
            None => TableScan::Empty,
            Some(n) => {
                let key = Q::query_key(n);
                if key.req == 0 && key.exc == 0 {
                    TableScan::NonEmpty {
                        tables,
                        non_empty,
                        cursor: DenseCursor::default(),
                    }
                } else if key.req == 1 && key.exc == 0 {
                    let list = by_component
                        .get(key.ids[0].0 as usize)
                        .map_or(&[][..], Vec::as_slice);
                    if list.len() <= SPARSE_CAP {
                        TableScan::Slice {
                            tables,
                            non_empty,
                            indices: list.iter(),
                        }
                    } else {
                        Self::cached_scan(tables, by_component, non_empty, query_cache, key)
                    }
                } else {
                    Self::cached_scan(tables, by_component, non_empty, query_cache, key)
                }
            }
        };
        Self {
            tables: scan,
            needs,
            rows: None,
        }
    }

    fn cached_scan(
        tables: &'w [Table],
        by_component: &'w [Vec<u32>],
        non_empty: &'w NonEmptyTables,
        query_cache: &RwLock<QueryCache>,
        key: QueryKey,
    ) -> TableScan<'w> {
        let hit = {
            let guard = query_cache.read().unwrap_or_else(PoisonError::into_inner);
            guard.get(&key)
        };
        let cached = match hit {
            Some(cached) => cached,
            None => {
                let built = QueryCache::build_tables(&key, tables, by_component);
                let mut guard = query_cache.write().unwrap_or_else(PoisonError::into_inner);
                guard.insert(key, built, by_component)
            }
        };
        match &*cached {
            CachedTables::Sparse(_) => TableScan::CachedSparse {
                tables,
                non_empty,
                cached,
                pos: 0,
            },
            CachedTables::Dense { .. } => TableScan::CachedDense {
                tables,
                non_empty,
                cached,
                cursor: DenseCursor::default(),
            },
        }
    }
}

impl<'w, Q: Query> QueryIterMut<'w, Q> {
    pub(super) fn new(
        tables: &'w mut [Table],
        by_component: &'w [Vec<u32>],
        components: &Components,
        non_empty: &'w NonEmptyTables,
        query_cache: &'w mut RwLock<QueryCache>,
        tick: u64,
    ) -> Self {
        Q::check();
        let needs = Q::needs(components);
        let scan = match needs {
            None => TableScanMut::Empty,
            Some(n) => {
                let key = Q::query_key(n);
                if key.req == 0 && key.exc == 0 {
                    TableScanMut::NonEmpty {
                        tables,
                        offset: 0,
                        non_empty,
                        cursor: DenseCursor::default(),
                    }
                } else if key.req == 1 && key.exc == 0 {
                    let list = by_component
                        .get(key.ids[0].0 as usize)
                        .map_or(&[][..], Vec::as_slice);
                    if list.len() <= SPARSE_CAP {
                        TableScanMut::Slice {
                            tables,
                            offset: 0,
                            non_empty,
                            indices: list.iter(),
                        }
                    } else {
                        Self::cached_scan(tables, by_component, non_empty, query_cache, key)
                    }
                } else {
                    Self::cached_scan(tables, by_component, non_empty, query_cache, key)
                }
            }
        };
        Self {
            tables: scan,
            needs,
            rows: None,
            tick,
        }
    }

    fn cached_scan(
        tables: &'w mut [Table],
        by_component: &'w [Vec<u32>],
        non_empty: &'w NonEmptyTables,
        query_cache: &'w mut RwLock<QueryCache>,
        key: QueryKey,
    ) -> TableScanMut<'w> {
        let cached = query_cache
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_ref(key, tables, by_component);
        match cached {
            CachedTables::Sparse(list) => TableScanMut::Slice {
                tables,
                offset: 0,
                non_empty,
                indices: list.iter(),
            },
            CachedTables::Dense { words, summary } => TableScanMut::Dense {
                tables,
                offset: 0,
                cached_words: words,
                cached_summary: summary,
                non_empty,
                cursor: DenseCursor::default(),
            },
        }
    }
}

impl<'w, Q: ReadOnlyQuery> Iterator for QueryIter<'w, Q> {
    type Item = Q::Item<'w>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = self.rows.as_mut().and_then(Iterator::next) {
                return Some(item);
            }
            let needs = self.needs?;
            let table = self.tables.next_table()?;
            debug_assert!(Q::matches(needs, table));
            self.rows = Some(Q::fetch(needs, table));
        }
    }

    /// A table at a time, so `for_each` and the like loop over each table's columns.
    fn fold<B, F: FnMut(B, Self::Item) -> B>(mut self, init: B, mut f: F) -> B {
        let mut acc = match self.rows {
            Some(rows) => rows.fold(init, &mut f),
            None => init,
        };
        let Some(needs) = self.needs else {
            return acc;
        };
        while let Some(table) = self.tables.next_table() {
            debug_assert!(Q::matches(needs, table));
            acc = Q::fetch(needs, table).fold(acc, &mut f);
        }
        acc
    }
}

impl<'w, Q: Query> Iterator for QueryIterMut<'w, Q> {
    type Item = Q::Item<'w>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = self.rows.as_mut().and_then(Iterator::next) {
                return Some(item);
            }
            let needs = self.needs?;
            let table = self.tables.next_table()?;
            debug_assert!(Q::matches(needs, table));
            self.rows = Some(Q::fetch_mut(needs, table, self.tick));
        }
    }

    /// A table at a time, so `for_each` and the like loop over each table's columns.
    fn fold<B, F: FnMut(B, Self::Item) -> B>(mut self, init: B, mut f: F) -> B {
        let mut acc = match self.rows {
            Some(rows) => rows.fold(init, &mut f),
            None => init,
        };
        let Some(needs) = self.needs else {
            return acc;
        };
        while let Some(table) = self.tables.next_table() {
            debug_assert!(Q::matches(needs, table));
            acc = Q::fetch_mut(needs, table, self.tick).fold(acc, &mut f);
        }
        acc
    }
}

impl<'w, Q: Query> QueryIterMut<'w, Q> {
    /// Calls `f` on each entity found, like `for_each`, on the job system's threads.
    ///
    /// Each table's rows go in runs of 1,024. The job system's threads take the runs, the calling
    /// thread included. Outside the pool it runs on the calling thread, in `for_each` order.
    ///
    /// The rows of a table that [`next`](Iterator::next) left come first, on the calling thread,
    /// like a table of one run or less. Each table finishes before the next starts.
    ///
    /// `f` gets its row's terms and no world, so a row's result can't depend on the thread count or
    /// on which thread runs the row. Determinism needs this. Writes through captures, such as a
    /// `Mutex` or an atomic, follow the threads' order.
    ///
    /// In the pool, a thread waiting on another's rows runs other rows meanwhile. So while `f`
    /// joins (`par_for_each` or anything else), `f` mustn't hold a lock that `f` takes, or a
    /// `RefCell` that `f` borrows. The thread could run another row's `f`, and that `f` would wait
    /// on the held lock or find the `RefCell` borrowed.
    ///
    /// If `f` panics, this panics with its payload. In the pool, other runs may have changed by
    /// then.
    pub fn par_for_each(mut self, f: impl Fn(Q::Item<'w>) + Sync) {
        if let Some(rows) = self.rows {
            rows.for_each(&f);
        }
        let Some(needs) = self.needs else {
            return;
        };
        while let Some(table) = self.tables.next_table() {
            debug_assert!(Q::matches(needs, table));
            let len = table.entities().len();
            split::<Q, _>(Q::slices_mut(needs, table, self.tick), len, &f);
        }
    }
}

/// Row `row` of `table` as `Q` takes it; `None` if `Q` needs a component the table hasn't.
///
/// # Panics
///
/// If `Q` names a component twice.
pub(super) fn row<'w, Q: ReadOnlyQuery>(
    table: &'w Table,
    components: &Components,
    row: usize,
) -> Option<Q::Item<'w>> {
    Q::check();
    let needs = Q::needs(components).filter(|&needs| Q::matches(needs, table))?;
    Some(Q::fetch_row(needs, table, row))
}

/// [`row`] with `&mut T` terms, whose columns are marked changed at `tick`, at that row only, and
/// `Mut<T>` terms, which mark it as it's written.
///
/// # Panics
///
/// If `Q` names a component twice.
pub(super) fn row_mut<'w, Q: Query>(
    table: &'w mut Table,
    components: &Components,
    row: usize,
    tick: u64,
) -> Option<Q::Item<'w>> {
    Q::check();
    let needs = Q::needs(components).filter(|&needs| Q::matches(needs, table))?;
    Some(Q::row_mut(needs, table, row, tick))
}

/// Calls `f` on each of the `len` rows of `slices`.
///
/// It splits the rows in two at a multiple of `CHUNK`, for two jobs, until each run is a chunk or
/// less.
fn split<'w, Q: Query, F: Fn(Q::Item<'w>) + Sync>(slices: Q::Slices<'w>, len: usize, f: &F) {
    if len <= CHUNK {
        // A shorter run can take less than the 10 µs or so a zone is for.
        let _zone = (len == CHUNK).then(|| gg_core::zone!("job"));
        Q::rows(slices).for_each(f);
        return;
    }
    let mid = len.div_ceil(CHUNK) / 2 * CHUNK;
    let (a, b) = Q::split_at(slices, mid);
    jobs::join(
        || split::<Q, F>(a, mid, f),
        || split::<Q, F>(b, len - mid, f),
    );
}

/// How each query fetches; only this module implements these.
mod seal {
    use super::*;

    pub trait Query {
        /// What it gives for each entity.
        type Item<'w>;
        /// A matching table's rows: its terms' slice iterators, zipped.
        type Fetch<'w>: Iterator<Item = Self::Item<'w>>;
        /// A matching table's rows as its terms' slices, which split for jobs.
        type Slices<'w>: Send;
        /// What it needs of a table: the ids of its terms' components.
        type Needs: Copy;

        /// Panics if it names a component twice.
        fn check();

        /// `None` if a component hasn't been seen in `components`: no table matches.
        fn needs(components: &Components) -> Option<Self::Needs>;

        /// Canonical cache key of required and registered excluded component IDs.
        fn query_key(needs: Self::Needs) -> QueryKey;

        fn matches(needs: Self::Needs, table: &Table) -> bool;

        /// The matching `table`'s rows as slices.
        ///
        /// The `&mut` terms' columns are marked changed at `tick`: at row `row` only if given, else
        /// at all rows.
        fn slices_at<'w>(
            needs: Self::Needs,
            table: &'w mut Table,
            row: Option<usize>,
            tick: u64,
        ) -> Self::Slices<'w>;

        /// The matching `table`'s rows as slices, the `&mut` terms' columns marked changed at
        /// `tick`, at all rows.
        fn slices_mut<'w>(needs: Self::Needs, table: &'w mut Table, tick: u64) -> Self::Slices<'w> {
            Self::slices_at(needs, table, None, tick)
        }

        /// The first `mid` rows of `slices`, and the rest.
        fn split_at<'w>(
            slices: Self::Slices<'w>,
            mid: usize,
        ) -> (Self::Slices<'w>, Self::Slices<'w>);

        fn rows<'w>(slices: Self::Slices<'w>) -> Self::Fetch<'w>;

        /// The matching `table`'s rows, marked like [`slices_mut`](Self::slices_mut) marks them.
        fn fetch_mut<'w>(needs: Self::Needs, table: &'w mut Table, tick: u64) -> Self::Fetch<'w> {
            Self::rows(Self::slices_mut(needs, table, tick))
        }

        /// Row `row` of the matching `table`, which has it. The `&mut` terms' columns are marked
        /// changed at `tick`, at that row only.
        fn row_mut<'w>(
            needs: Self::Needs,
            table: &'w mut Table,
            row: usize,
            tick: u64,
        ) -> Self::Item<'w> {
            let slices = Self::slices_at(needs, table, Some(row), tick);
            let (_, from) = Self::split_at(slices, row);
            Self::rows(from).next().expect("the table has the row")
        }
    }

    pub trait ReadOnlyQuery: Query {
        fn fetch<'w>(needs: Self::Needs, table: &'w Table) -> Self::Fetch<'w>;

        /// Row `row` of the matching `table`, which has it.
        fn fetch_row<'w>(needs: Self::Needs, table: &'w Table, row: usize) -> Self::Item<'w>;
    }

    /// A query's term: `&T`, `&mut T`, `Mut<T>`, `Entity` or `Without<T>`.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` isn't a query's term",
        note = "a query's terms are `&T`, `&mut T` and `Mut<T>` for components `T`, and `Entity`; \
                `&mut` and `Mut` don't take `Parent`, which the world keeps"
    )]
    pub trait Term {
        type Item<'w>;
        type Fetch<'w>: Iterator<Item = Self::Item<'w>>;
        /// Its rows of a table: `&[T]`, `&mut [T]` or the table's entities, or for `Mut<T>`,
        /// `&mut [T]` and the rows' change marks.
        type Slice<'w>: Send;
        /// What it needs of a table: its component's id, or nothing for `Entity`.
        type Need: Copy;
        /// Whether reaching a table marks its column changed, like `&mut T`: at every row, or at
        /// the one row a fetch takes. `Mut<T>` marks rows as they're written instead.
        const MARKS: bool;

        /// Its component's type and name; `None` for `Entity`.
        fn component() -> Option<(TypeId, &'static str)>;

        fn need(components: &Components) -> Option<Self::Need>;

        /// Component ID required on every matching table, if this term requires one.
        fn required_id(_need: Self::Need) -> Option<ComponentId> {
            None
        }

        /// Component ID excluded on every matching table, if this term excludes a registered one.
        fn excluded_id(_need: Self::Need) -> Option<ComponentId> {
            None
        }

        fn has(need: Self::Need, table: &Table) -> bool;

        /// Whether the column of component `id` is the one it takes.
        fn takes(need: Self::Need, id: ComponentId) -> bool;

        /// Its rows of a table: the column it takes, with its change marks, or the entities. The
        /// table has that column. A `Mut<T>` term marks written rows at `tick`.
        fn slice_mut<'w>(
            column: Option<(&'w mut Box<dyn AnyColumn>, &'w mut Changed)>,
            entities: &'w [Entity],
            tick: u64,
        ) -> Self::Slice<'w>;

        fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>);

        fn rows<'w>(slice: Self::Slice<'w>) -> Self::Fetch<'w>;
    }

    #[diagnostic::on_unimplemented(
        message = "`{Self}` changes components, which `World::query` doesn't",
        note = "`&mut T` and `Mut<T>` need `World::query_mut`"
    )]
    pub trait ReadTerm: Term {
        fn fetch<'w>(need: Self::Need, table: &'w Table) -> Self::Fetch<'w>;

        /// Row `row` of a table that has it, and the term's column.
        fn fetch_row<'w>(need: Self::Need, table: &'w Table, row: usize) -> Self::Item<'w>;
    }
}

use seal::{ReadTerm, Term};

impl<T: Component> Term for &T {
    type Item<'w> = &'w T;
    type Fetch<'w> = slice::Iter<'w, T>;
    type Slice<'w> = &'w [T];
    type Need = ComponentId;
    const MARKS: bool = false;

    fn component() -> Option<(TypeId, &'static str)> {
        Some((TypeId::of::<T>(), type_name::<T>()))
    }

    fn need(components: &Components) -> Option<ComponentId> {
        components.get(TypeId::of::<T>())
    }

    fn required_id(need: ComponentId) -> Option<ComponentId> {
        Some(need)
    }

    fn has(need: ComponentId, table: &Table) -> bool {
        table.has(need)
    }

    fn takes(need: ComponentId, id: ComponentId) -> bool {
        need == id
    }

    fn slice_mut<'w>(
        column: Option<(&'w mut Box<dyn AnyColumn>, &'w mut Changed)>,
        _: &'w [Entity],
        _: u64,
    ) -> &'w [T] {
        let (column, _) = column.expect("a matching table has the column");
        let column: &'w dyn AnyColumn = &**column;
        column.vec()
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        slice.split_at(mid)
    }

    fn rows<'w>(slice: Self::Slice<'w>) -> Self::Fetch<'w> {
        slice.iter()
    }
}

impl<T: Component> ReadTerm for &T {
    fn fetch<'w>(need: ComponentId, table: &'w Table) -> slice::Iter<'w, T> {
        let column = table.column(need);
        column.expect("a matching table has the column").iter()
    }

    fn fetch_row(need: ComponentId, table: &Table, row: usize) -> &T {
        let column = table.column(need);
        &column.expect("a matching table has the column")[row]
    }
}

impl<T: Writable> Term for &mut T {
    type Item<'w> = &'w mut T;
    type Fetch<'w> = slice::IterMut<'w, T>;
    type Slice<'w> = &'w mut [T];
    type Need = ComponentId;
    const MARKS: bool = true;

    fn component() -> Option<(TypeId, &'static str)> {
        Some((TypeId::of::<T>(), type_name::<T>()))
    }

    fn need(components: &Components) -> Option<ComponentId> {
        components.get(TypeId::of::<T>())
    }

    fn required_id(need: ComponentId) -> Option<ComponentId> {
        Some(need)
    }

    fn has(need: ComponentId, table: &Table) -> bool {
        table.has(need)
    }

    fn takes(need: ComponentId, id: ComponentId) -> bool {
        need == id
    }

    fn slice_mut<'w>(
        column: Option<(&'w mut Box<dyn AnyColumn>, &'w mut Changed)>,
        _: &'w [Entity],
        _: u64,
    ) -> &'w mut [T] {
        let (column, _) = column.expect("a matching table has the column");
        column.vec_mut()
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        slice.split_at_mut(mid)
    }

    fn rows<'w>(slice: Self::Slice<'w>) -> Self::Fetch<'w> {
        slice.iter_mut()
    }
}

/// A query's term that changes its `T` like `&mut T`, but marks a row changed only as it's
/// written.
///
/// It gives each row a [`RowMut`], which reads the row's `T` freely and marks the row on its first
/// write, on whichever thread [`par_for_each`](QueryIterMut::par_for_each) runs it. So a system
/// that writes a few of many rows costs what it writes: the world's hash, drawing's placement and
/// a server's states visit only those rows.
///
/// `&mut T` marks a table's every row at once as the query reaches it, and visits a row for less.
/// So it stays the choice for a system that writes every row
/// ([`World::query_mut`](super::World::query_mut)).
///
/// It takes [`Writable`] components only, like `&mut T`:
/// `world.query_mut::<(&Velocity, Mut<Transform>)>()`.
pub struct Mut<T>(PhantomData<fn() -> T>);

/// A row's `T` from a [`Mut<T>`] term: reading it marks nothing, and writing it marks its row
/// changed.
///
/// Its first write through `DerefMut` marks the row at the query's tick, as
/// [`World::get_mut`](super::World::get_mut) marks one. A row only read stays unmarked, so a system
/// that writes a value only where it differs marks only the rows it changes:
///
/// ```
/// # extern crate gg_world as gg_engine;
/// use gg_engine::ecs::Mut;
/// use gg_engine::{Transform, World};
///
/// let mut world = World::default();
/// world.spawn(Transform::from_xyz(-2.0, 0.0, 0.0));
/// world.spawn(Transform::from_xyz(3.0, 0.0, 0.0));
/// // Only the first row is marked changed.
/// for mut at in world.query_mut::<Mut<Transform>>() {
///     if at.translation.x < 0.0 {
///         at.translation.x = 0.0;
///     }
/// }
/// ```
pub struct RowMut<'w, T> {
    value: &'w mut T,
    mark: RowMark<'w>,
}

impl<'w, T> RowMut<'w, T> {
    /// The value, to change for as long as the query's borrow lasts, its row marked changed now.
    pub fn into_mut(mut self) -> &'w mut T {
        self.mark.mark();
        self.value
    }
}

impl<T> Deref for RowMut<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        self.value
    }
}

impl<T> DerefMut for RowMut<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        self.mark.mark();
        self.value
    }
}

impl<T: fmt::Debug> fmt::Debug for RowMut<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// A table's rows for a [`Mut`] term: its values with their change marks.
pub struct MutRows<'w, T> {
    values: slice::IterMut<'w, T>,
    marks: RowMarks<'w>,
}

impl<'w, T> Iterator for MutRows<'w, T> {
    type Item = RowMut<'w, T>;

    #[inline]
    fn next(&mut self) -> Option<RowMut<'w, T>> {
        let value = self.values.next()?;
        let mark = self.marks.next()?;
        Some(RowMut { value, mark })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.values.size_hint()
    }
}

impl<T: Writable> Term for Mut<T> {
    type Item<'w> = RowMut<'w, T>;
    type Fetch<'w> = MutRows<'w, T>;
    type Slice<'w> = (&'w mut [T], RowMarks<'w>);
    type Need = ComponentId;
    const MARKS: bool = false;

    fn component() -> Option<(TypeId, &'static str)> {
        Some((TypeId::of::<T>(), type_name::<T>()))
    }

    fn need(components: &Components) -> Option<ComponentId> {
        components.get(TypeId::of::<T>())
    }

    fn required_id(need: ComponentId) -> Option<ComponentId> {
        Some(need)
    }

    fn has(need: ComponentId, table: &Table) -> bool {
        table.has(need)
    }

    fn takes(need: ComponentId, id: ComponentId) -> bool {
        need == id
    }

    fn slice_mut<'w>(
        column: Option<(&'w mut Box<dyn AnyColumn>, &'w mut Changed)>,
        _: &'w [Entity],
        tick: u64,
    ) -> Self::Slice<'w> {
        let (column, changed) = column.expect("a matching table has the column");
        (column.vec_mut(), changed.row_marks(tick))
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        let (values, marks) = slice;
        let (first, rest) = values.split_at_mut(mid);
        let (first_marks, rest_marks) = marks.split_at(mid);
        ((first, first_marks), (rest, rest_marks))
    }

    fn rows<'w>((values, marks): Self::Slice<'w>) -> Self::Fetch<'w> {
        MutRows {
            values: values.iter_mut(),
            marks,
        }
    }
}

impl Term for Entity {
    type Item<'w> = Entity;
    type Fetch<'w> = Copied<slice::Iter<'w, Entity>>;
    type Slice<'w> = &'w [Entity];
    type Need = ();
    const MARKS: bool = false;

    fn component() -> Option<(TypeId, &'static str)> {
        None
    }

    fn need(_: &Components) -> Option<()> {
        Some(())
    }

    fn has((): (), _: &Table) -> bool {
        true
    }

    fn takes((): (), _: ComponentId) -> bool {
        false
    }

    fn slice_mut<'w>(
        _: Option<(&'w mut Box<dyn AnyColumn>, &'w mut Changed)>,
        entities: &'w [Entity],
        _: u64,
    ) -> &'w [Entity] {
        entities
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        slice.split_at(mid)
    }

    fn rows<'w>(slice: Self::Slice<'w>) -> Self::Fetch<'w> {
        slice.iter().copied()
    }
}

impl ReadTerm for Entity {
    fn fetch<'w>((): (), table: &'w Table) -> Copied<slice::Iter<'w, Entity>> {
        table.entities().iter().copied()
    }

    fn fetch_row((): (), table: &Table, row: usize) -> Entity {
        table.entities()[row]
    }
}

/// A query's term that takes only the entities without a `T`, and gives `()` for each.
///
/// It lets a system leave out rows a marker sets aside, such as rows asleep:
/// `world.query_mut::<(&mut Machine, Without<Asleep>)>()`. It's a term of a tuple, never a query
/// alone. A world that has never had a `T` matches every table.
pub struct Without<T>(PhantomData<fn() -> T>);

impl<T: Component> Term for Without<T> {
    type Item<'w> = ();
    type Fetch<'w> = iter::Map<slice::Iter<'w, Entity>, fn(&'w Entity)>;
    type Slice<'w> = &'w [Entity];
    type Need = Option<ComponentId>;
    const MARKS: bool = false;

    /// None, so a query may also name `T` without taking its values twice.
    fn component() -> Option<(TypeId, &'static str)> {
        None
    }

    fn need(components: &Components) -> Option<Option<ComponentId>> {
        Some(components.get(TypeId::of::<T>()))
    }

    fn excluded_id(need: Option<ComponentId>) -> Option<ComponentId> {
        need
    }

    fn has(need: Option<ComponentId>, table: &Table) -> bool {
        need.is_none_or(|id| !table.has(id))
    }

    fn takes(_: Option<ComponentId>, _: ComponentId) -> bool {
        false
    }

    fn slice_mut<'w>(
        _: Option<(&'w mut Box<dyn AnyColumn>, &'w mut Changed)>,
        entities: &'w [Entity],
        _: u64,
    ) -> &'w [Entity] {
        entities
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        slice.split_at(mid)
    }

    fn rows<'w>(slice: Self::Slice<'w>) -> Self::Fetch<'w> {
        slice.iter().map(nothing)
    }
}

impl<T: Component> ReadTerm for Without<T> {
    fn fetch<'w>(_: Option<ComponentId>, table: &'w Table) -> Self::Fetch<'w> {
        table.entities().iter().map(nothing)
    }

    fn fetch_row(_: Option<ComponentId>, _: &Table, _: usize) {}
}

/// What [`Without`] gives for a row.
fn nothing(_: &Entity) {}

/// A term alone is a query.
macro_rules! term_query {
    ($($term:ty => [$($generics:tt)*]),*) => {$(
        impl<$($generics)*> seal::Query for $term {
            type Item<'w> = <$term as Term>::Item<'w>;
            type Fetch<'w> = <$term as Term>::Fetch<'w>;
            type Slices<'w> = <$term as Term>::Slice<'w>;
            type Needs = <$term as Term>::Need;

            fn check() {}

            fn needs(components: &Components) -> Option<Self::Needs> {
                <$term as Term>::need(components)
            }

            fn query_key(needs: Self::Needs) -> QueryKey {
                let mut req = [ComponentId::default(); MOST];
                let mut req_len = 0;
                let mut exc = [ComponentId::default(); MOST];
                let mut exc_len = 0;
                if let Some(id) = <$term as Term>::required_id(needs) {
                    req[req_len] = id;
                    req_len += 1;
                }
                if let Some(id) = <$term as Term>::excluded_id(needs) {
                    exc[exc_len] = id;
                    exc_len += 1;
                }
                QueryKey::from_slices(&req[..req_len], &exc[..exc_len])
            }

            fn matches(needs: Self::Needs, table: &Table) -> bool {
                <$term as Term>::has(needs, table)
            }

            fn slices_at<'w>(
                needs: Self::Needs,
                table: &'w mut Table,
                row: Option<usize>,
                tick: u64,
            ) -> Self::Slices<'w> {
                let marks = |id| <$term as Term>::MARKS && <$term as Term>::takes(needs, id);
                let Reached {
                    components,
                    columns,
                    changed,
                    entities,
                } = table.reach(row, tick, marks);
                let column = (components.iter().zip(columns.iter_mut()).zip(changed.iter_mut()))
                    .find(|&((&id, _), _)| <$term as Term>::takes(needs, id))
                    .map(|((_, column), changed)| (column, changed));
                <$term as Term>::slice_mut(column, entities, tick)
            }

            fn split_at<'w>(
                slices: Self::Slices<'w>,
                mid: usize,
            ) -> (Self::Slices<'w>, Self::Slices<'w>) {
                <$term as Term>::split_at(slices, mid)
            }

            fn rows<'w>(slices: Self::Slices<'w>) -> Self::Fetch<'w> {
                <$term as Term>::rows(slices)
            }
        }

        impl<$($generics)*> Query for $term {}
    )*};
}

term_query!(
    &'a T => ['a, T: Component],
    &'a mut T => ['a, T: Writable],
    Mut<T> => [T: Writable],
    Entity => []
);

impl<'a, T: Component> seal::ReadOnlyQuery for &'a T {
    fn fetch<'w>(needs: ComponentId, table: &'w Table) -> slice::Iter<'w, T> {
        <&'a T as ReadTerm>::fetch(needs, table)
    }

    fn fetch_row<'w>(needs: ComponentId, table: &'w Table, row: usize) -> &'w T {
        <&'a T as ReadTerm>::fetch_row(needs, table, row)
    }
}

impl<T: Component> ReadOnlyQuery for &T {}

impl seal::ReadOnlyQuery for Entity {
    fn fetch<'w>((): (), table: &'w Table) -> Copied<slice::Iter<'w, Entity>> {
        <Entity as ReadTerm>::fetch((), table)
    }

    fn fetch_row((): (), table: &Table, row: usize) -> Entity {
        <Entity as ReadTerm>::fetch_row((), table, row)
    }
}

impl ReadOnlyQuery for Entity {}

/// Panics if two of a query's `components` are the same type.
fn check_twice(components: &[Option<(TypeId, &'static str)>]) {
    for (i, component) in components.iter().enumerate() {
        let Some((id, name)) = component else {
            continue;
        };
        if components[i + 1..]
            .iter()
            .flatten()
            .any(|(other, _)| other == id)
        {
            panic!(
                "a query names `{name}` twice; it takes each component once, so that no two \
                 terms reach the same values"
            );
        }
    }
}

/// `((A, B), C)` from `A, B, C`: the items of iterators zipped one after another.
macro_rules! nested {
    ($a:ident) => { $a };
    ($a:ident, $b:ident $(, $rest:ident)*) => { nested!(@ ($a, $b) $(, $rest)*) };
    (@ $nest:ty) => { $nest };
    (@ $nest:ty, $c:ident $(, $rest:ident)*) => { nested!(@ ($nest, $c) $(, $rest)*) };
}

/// The pattern of [`nested!`]'s tuples, binding `a, b, c`.
macro_rules! nested_pattern {
    ($a:ident) => { $a };
    ($a:ident, $b:ident $(, $rest:ident)*) => { nested_pattern!(@ ($a, $b) $(, $rest)*) };
    (@ $nest:pat) => { $nest };
    (@ $nest:pat, $c:ident $(, $rest:ident)*) => { nested_pattern!(@ ($nest, $c) $(, $rest)*) };
}

/// `Zip<Zip<A::Fetch<'w>, B::Fetch<'w>>, C::Fetch<'w>>` from `'w; A, B, C`.
macro_rules! zipped {
    ($w:lifetime; $a:ident) => { $a::Fetch<$w> };
    ($w:lifetime; $a:ident, $b:ident $(, $rest:ident)*) => {
        zipped!(@ $w; Zip<$a::Fetch<$w>, $b::Fetch<$w>> $(, $rest)*)
    };
    (@ $w:lifetime; $zip:ty) => { $zip };
    (@ $w:lifetime; $zip:ty, $c:ident $(, $rest:ident)*) => {
        zipped!(@ $w; Zip<$zip, $c::Fetch<$w>> $(, $rest)*)
    };
}

/// A tuple of terms is a query.
///
/// `$Rows` is a table's rows: its terms' slice iterators zipped, with items flattened from the
/// nested tuples. Zipped slice iterators take std's indexed path, so each row costs one count
/// check, in a `for` loop or a `for_each` fold.
macro_rules! tuple_query {
    ($Rows:ident; $($T:ident $t:ident $i:tt),+) => {
        /// A table's rows, for a query of a tuple of this many terms.
        pub struct $Rows<I>(I);

        impl<I, $($T),+> Iterator for $Rows<I>
        where
            I: Iterator<Item = nested!($($T),+)>,
        {
            type Item = ($($T,)+);

            #[inline]
            fn next(&mut self) -> Option<Self::Item> {
                let nested_pattern!($($t),+) = self.0.next()?;
                Some(($($t,)+))
            }

            #[inline]
            fn size_hint(&self) -> (usize, Option<usize>) {
                self.0.size_hint()
            }

            #[inline]
            fn fold<Acc, Fold>(self, init: Acc, mut f: Fold) -> Acc
            where
                Fold: FnMut(Acc, Self::Item) -> Acc,
            {
                self.0.fold(init, |acc, nested_pattern!($($t),+)| f(acc, ($($t,)+)))
            }
        }

        impl<$($T: Term),+> seal::Query for ($($T,)+) {
            type Item<'w> = ($($T::Item<'w>,)+);
            type Fetch<'w> = $Rows<zipped!('w; $($T),+)>;
            type Slices<'w> = ($($T::Slice<'w>,)+);
            type Needs = ($($T::Need,)+);

            fn check() {
                check_twice(&[$($T::component()),+]);
            }

            fn needs(components: &Components) -> Option<Self::Needs> {
                Some(($($T::need(components)?,)+))
            }

            fn query_key(needs: Self::Needs) -> QueryKey {
                let mut req = [ComponentId::default(); MOST];
                let mut req_len = 0;
                let mut exc = [ComponentId::default(); MOST];
                let mut exc_len = 0;
                $(
                    if let Some(id) = $T::required_id(needs.$i) {
                        req[req_len] = id;
                        req_len += 1;
                    }
                    if let Some(id) = $T::excluded_id(needs.$i) {
                        exc[exc_len] = id;
                        exc_len += 1;
                    }
                )+
                QueryKey::from_slices(&req[..req_len], &exc[..exc_len])
            }

            fn matches(needs: Self::Needs, table: &Table) -> bool {
                $($T::has(needs.$i, table))&&+
            }

            fn slices_at<'w>(
                needs: Self::Needs,
                table: &'w mut Table,
                row: Option<usize>,
                tick: u64,
            ) -> Self::Slices<'w> {
                let marks = |id| $(($T::MARKS && $T::takes(needs.$i, id)))||+;
                let Reached {
                    components,
                    columns,
                    changed,
                    entities,
                } = table.reach(row, tick, marks);
                // Each column goes to the one term that takes it, so no two terms reach the same
                // values: the borrow checker sees each reference moved once.
                $(let mut $t = None;)+
                let columns = components.iter().zip(columns.iter_mut()).zip(changed.iter_mut());
                for ((&id, column), changed) in columns {
                    $(
                        if $T::takes(needs.$i, id) {
                            $t = Some((column, changed));
                            continue;
                        }
                    )+
                }
                ($($T::slice_mut($t, entities, tick),)+)
            }

            fn split_at<'w>(
                slices: Self::Slices<'w>,
                mid: usize,
            ) -> (Self::Slices<'w>, Self::Slices<'w>) {
                let ($($t,)+) = slices;
                $(let $t = $T::split_at($t, mid);)+
                (($($t.0,)+), ($($t.1,)+))
            }

            fn rows<'w>(slices: Self::Slices<'w>) -> Self::Fetch<'w> {
                let ($($t,)+) = slices;
                $Rows(zip_fetches!($($T::rows($t)),+))
            }
        }

        impl<$($T: Term),+> Query for ($($T,)+) {}

        impl<$($T: ReadTerm),+> seal::ReadOnlyQuery for ($($T,)+) {
            fn fetch<'w>(needs: Self::Needs, table: &'w Table) -> Self::Fetch<'w> {
                $Rows(zip_fetches!($($T::fetch(needs.$i, table)),+))
            }

            fn fetch_row<'w>(needs: Self::Needs, table: &'w Table, row: usize) -> Self::Item<'w> {
                ($($T::fetch_row(needs.$i, table, row),)+)
            }
        }

        impl<$($T: ReadTerm),+> ReadOnlyQuery for ($($T,)+) {}
    };
}

/// `a.zip(b).zip(c)` from `a, b, c`.
macro_rules! zip_fetches {
    ($first:expr $(, $rest:expr)*) => { $first $(.zip($rest))* };
}

tuple_query!(Rows1; A a 0);
tuple_query!(Rows2; A a 0, B b 1);
tuple_query!(Rows3; A a 0, B b 1, C c 2);
tuple_query!(Rows4; A a 0, B b 1, C c 2, D d 3);
tuple_query!(Rows5; A a 0, B b 1, C c 2, D d 3, E e 4);
tuple_query!(Rows6; A a 0, B b 1, C c 2, D d 3, E e 4, F f 5);
tuple_query!(Rows7; A a 0, B b 1, C c 2, D d 3, E e 4, F f 5, G g 6);
tuple_query!(Rows8; A a 0, B b 1, C c 2, D d 3, E e 4, F f 5, G g 6, H h 7);

#[cfg(test)]
mod tests {
    use crate::WorldInternal;
    use std::panic::{self, AssertUnwindSafe};
    use std::sync::Mutex;

    use super::*;
    use crate::World;
    use crate::ecs::marked_since;

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Visits(u32);

    /// Where a row's entity is among them all.
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Order(u32);

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct M1;

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct M2;

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct M3;

    /// A world of six tables, of 0, 1, a chunk less 1, a chunk, a chunk and 1, and 5 chunks and 3
    /// rows. Its entities are in `Order` order.
    fn world() -> (World, Vec<Entity>) {
        let mut world = World::default();
        let mut entities = Vec::new();
        let sizes = [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 5 * CHUNK + 3];
        // Leaves its table empty.
        let gone = world.spawn((Visits(0), Order(u32::MAX)));
        world.despawn(gone).expect("alive");
        for (table, size) in sizes.into_iter().enumerate() {
            for _ in 0..size {
                let row = (Visits(0), Order(entities.len() as u32));
                let entity = match table {
                    0 => world.spawn(row),
                    1 => world.spawn((row.0, row.1, M1)),
                    2 => world.spawn((row.0, row.1, M2)),
                    3 => world.spawn((row.0, row.1, M3)),
                    4 => world.spawn((row.0, row.1, M1, M2)),
                    _ => world.spawn((row.0, row.1, M1, M3)),
                };
                entities.push(entity);
            }
        }
        (world, entities)
    }

    /// `par_for_each` gives each row to `f` once, at any table size, after the rows `next` took.
    ///
    /// It does so on one thread and on four. On one thread, it gives rows in the order `for_each`
    /// takes them.
    #[test]
    fn par_for_each_gives_each_row_once() {
        for threads in [1, 4] {
            for taken in [0, 1, 7] {
                let (mut world, entities) = world();
                let in_order: Vec<_> = world
                    .query::<&Order>()
                    .skip(taken)
                    .map(|order| order.0)
                    .collect();
                let ran = Mutex::new(Vec::new());
                let mut run = || {
                    let mut query = world.query_mut::<(Entity, &Order, &mut Visits)>();
                    for (_, _, visits) in query.by_ref().take(taken) {
                        visits.0 += 1;
                    }
                    query.par_for_each(|(entity, order, visits)| {
                        assert_eq!(entity, entities[order.0 as usize], "{order:?}'s entity");
                        visits.0 += 1;
                        ran.lock().unwrap().push(order.0);
                    });
                    // A query of one term.
                    world
                        .query_mut::<&mut Visits>()
                        .par_for_each(|visits| visits.0 += 1);
                };
                if threads == 1 {
                    run();
                    let ran = ran.into_inner().unwrap();
                    let parted = (0..ran.len().max(in_order.len()))
                        .find(|&row| ran.get(row) != in_order.get(row));
                    assert_eq!(
                        parted, None,
                        "the first row out of order, {taken} taken first"
                    );
                } else {
                    jobs::on_threads(threads, run);
                }
                for (order, visits) in world.query::<(&Order, &Visits)>() {
                    let at = format!(
                        "row {} with {threads} threads, {taken} taken first",
                        order.0
                    );
                    assert_eq!(*visits, Visits(2), "{at}");
                }
                assert_eq!(world.query::<&Visits>().count(), entities.len());
            }
        }
    }

    /// `fetch` and `fetch_mut` take one entity's components as a query does, `None` for one that
    /// lacks a component or is gone, and `fetch_mut` marks only that entity's row changed.
    #[test]
    fn fetch_takes_one_entity_s_row() {
        let mut world = World::default();
        let a = world.spawn((Visits(1), Order(7)));
        let b = world.spawn((Visits(2), Order(8)));
        let bare = world.spawn(Visits(3));
        assert_eq!(
            world.fetch::<(Entity, &Visits, &Order)>(b),
            Some((b, &Visits(2), &Order(8)))
        );
        assert_eq!(world.fetch::<(&Visits, &Order)>(bare), None);
        assert_eq!(world.fetch::<&Visits>(bare), Some(&Visits(3)));

        world.advance();
        let tick = world.change_tick();
        let (visits, order) = world.fetch_mut::<(&mut Visits, &Order)>(b).expect("found");
        visits.0 += order.0;
        assert_eq!(world.get::<Visits>(b), Some(&Visits(10)));
        let id = world.component::<Visits>().expect("registered");
        let (table, row) = world.table_row(b).expect("alive");
        let changed = world.tables()[table as usize]
            .changed(id)
            .expect("a column");
        assert_eq!(changed.row(row as usize), tick, "its row changed");
        let (_, row) = world.table_row(a).expect("alive");
        assert!(changed.row(row as usize) < tick, "another row didn't");

        world.despawn(b).expect("alive");
        assert!(world.fetch_mut::<&mut Visits>(b).is_none());
        assert!(world.fetch::<Entity>(b).is_none());
    }

    /// A `&mut` term marks every row of its column changed in each table `query_mut` reaches, as
    /// it reaches the table, written or not: one write marks a system's every row. A table it
    /// doesn't reach stays unmarked. `fetch_mut` marks only its row. A `Mut` term marks only the
    /// rows written (`mut_marks_only_the_rows_written`).
    #[test]
    fn query_mut_marks_whole_columns_of_the_tables_it_reaches() {
        let mut world = World::default();
        let plain = [(); 3].map(|()| world.spawn((Visits(0), Order(0))));
        let marked = [(); 3].map(|()| world.spawn((Visits(0), Order(0), M1)));
        let id = world.component::<Visits>().expect("registered");
        let changed_at = |world: &World, tick: u64, entities: &[Entity]| -> Vec<bool> {
            let at = |&entity: &Entity| {
                let (table, row) = world.table_row(entity).expect("alive");
                let marks = world.tables()[table as usize]
                    .changed(id)
                    .expect("a column");
                marks.row(row as usize) == tick
            };
            entities.iter().map(at).collect()
        };

        world.advance();
        let tick = world.change_tick();
        let first = world.query_mut::<&mut Visits>().next();
        assert_eq!(first, Some(&mut Visits(0)), "read, not written");
        assert_eq!(changed_at(&world, tick, &plain), [true; 3]);
        assert_eq!(changed_at(&world, tick, &marked), [false; 3], "not reached");

        world.advance();
        let tick = world.change_tick();
        let written = world.query_mut::<(&M1, &mut Visits)>().take(1);
        written.for_each(|(_, visits)| visits.0 += 1);
        assert_eq!(changed_at(&world, tick, &marked), [true; 3], "one written");

        world.advance();
        let tick = world.change_tick();
        world.fetch_mut::<&mut Visits>(marked[1]).expect("found").0 += 1;
        assert_eq!(changed_at(&world, tick, &marked), [false, true, false]);
    }

    /// Whether `Visits`' row of each of `entities` is marked changed at `tick`, the last tick.
    ///
    /// # Panics
    ///
    /// - A table's runs' marks don't find just the rows marked (`marked_since`).
    /// - A column's latest mark isn't past `tick - 1` just when a row is marked.
    fn marked_at(world: &World, tick: u64, entities: &[Entity], what: &str) -> Vec<bool> {
        let id = world.component::<Visits>().expect("registered");
        for table in world.tables() {
            let Some(marks) = table.changed(id) else {
                continue;
            };
            let len = table.entities().len();
            let rows: Vec<usize> = (0..len).filter(|&row| marks.row(row) == tick).collect();
            let found: Vec<usize> = marked_since(&[marks], len, tick - 1).collect();
            assert_eq!(found, rows, "{what}: the rows its runs' marks find");
            let latest = marks.since(tick - 1);
            assert_eq!(latest, !rows.is_empty(), "{what}: its latest");
        }
        let at = |&entity: &Entity| {
            let (table, row) = world.table_row(entity).expect("alive");
            let marks = world.tables()[table as usize].changed(id);
            marks.expect("a column").row(row as usize) == tick
        };
        entities.iter().map(at).collect()
    }

    /// A `Mut` term marks a row changed only where it's written, through `next`, `for_each` and
    /// `par_for_each` on one thread and on four: the row's own tick, its run's and its column's.
    /// Reading a row marks nothing, and `fetch_mut` marks its row only once written.
    #[test]
    fn mut_marks_only_the_rows_written() {
        // Scattered rows, and 200 in a row across a job's edge in the largest table.
        let written = |order: &Order| order.0 % 97 == 3 || (4000..4200).contains(&order.0);
        let step = |(order, mut visits): (&Order, RowMut<'_, Visits>)| {
            let read = visits.0;
            if written(order) {
                visits.0 = read + 1;
                visits.0 += 1;
            }
        };
        // The last takes a few rows with `next` first.
        let ways = ["for_each", "next", "par_for_each", "next, then par"];
        for threads in [1, 4] {
            for way in ways {
                let (mut world, entities) = world();
                world.advance();
                let tick = world.change_tick();
                let mut run = || {
                    let mut query = world.query_mut::<(&Order, Mut<Visits>)>();
                    match way {
                        "for_each" => query.for_each(step),
                        "next" => {
                            for row in query {
                                step(row);
                            }
                        }
                        "par_for_each" => query.par_for_each(step),
                        _ => {
                            query.by_ref().take(5).for_each(step);
                            query.par_for_each(step);
                        }
                    }
                };
                if threads == 1 {
                    run();
                } else {
                    jobs::on_threads(threads, run);
                }
                let at = format!("{way} on {threads} threads");
                let expected = (0..entities.len() as u32).map(|n| written(&Order(n)));
                let marked = marked_at(&world, tick, &entities, &at);
                assert_eq!(marked, expected.collect::<Vec<_>>(), "{at}");
                for (order, visits) in world.query::<(&Order, &Visits)>() {
                    let twice = if written(order) { 2 } else { 0 };
                    assert_eq!(visits.0, twice, "{at}: row {}", order.0);
                }
            }
        }

        let (mut world, entities) = world();
        world.advance();
        let tick = world.change_tick();
        let found = world.fetch_mut::<(Mut<Visits>, &Order)>(entities[9]);
        let (visits, order) = found.expect("found");
        assert_eq!((visits.0, order.0), (0, 9));
        let none = vec![false; entities.len()];
        assert_eq!(marked_at(&world, tick, &entities, "read"), none);
        let mut visits = world.fetch_mut::<Mut<Visits>>(entities[9]).expect("found");
        visits.0 += 1;
        let one: Vec<bool> = (0..entities.len()).map(|at| at == 9).collect();
        assert_eq!(marked_at(&world, tick, &entities, "written"), one);
    }

    /// After a system writes some rows through `Mut` terms, the world hashes as after the same
    /// system through `&mut` terms, whose marks are a superset, and as a hash computed afresh.
    #[test]
    fn mut_hashes_like_mut_references() {
        let written = |order: &Order| order.0 % 13 == 5;
        for threads in [1, 4] {
            for parallel in [false, true] {
                let (mut dense, _) = world();
                let before = dense.hash();
                let mut sparse = dense.clone();
                assert_eq!(sparse.hash(), before);
                dense.advance();
                sparse.advance();
                let mut run = || {
                    let dense = dense.query_mut::<(&Order, &mut Visits)>();
                    let step = |(order, visits): (&Order, &mut Visits)| {
                        if written(order) {
                            visits.0 += 1;
                        }
                    };
                    if parallel {
                        dense.par_for_each(step);
                    } else {
                        dense.for_each(step);
                    }
                    let sparse = sparse.query_mut::<(&Order, Mut<Visits>)>();
                    let step = |(order, mut visits): (&Order, RowMut<'_, Visits>)| {
                        if written(order) {
                            visits.0 += 1;
                        }
                    };
                    if parallel {
                        sparse.par_for_each(step);
                    } else {
                        sparse.for_each(step);
                    }
                };
                if threads == 1 {
                    run();
                } else {
                    jobs::on_threads(threads, run);
                }
                let at = format!("on {threads} threads, in parallel {parallel}");
                let after = sparse.hash();
                assert_ne!(after, before, "{at}");
                assert_eq!(dense.hash(), after, "{at}");
                assert_eq!(sparse.hash_afresh(None), after, "{at}");
            }
        }
    }

    /// A panic in `f` reaches `par_for_each`'s caller with its payload, on one thread and four,
    /// whether the calling thread runs the row or another can.
    #[test]
    fn a_panic_in_par_for_each_reaches_its_caller() {
        for threads in [1, 4] {
            // The first run of the table of a chunk and a row (the calling thread runs it), and
            // the last run of the largest table (another thread can take it).
            for row in [3000, 8195] {
                let (mut world, _) = world();
                let mut run = || {
                    panic::catch_unwind(AssertUnwindSafe(|| {
                        world.query_mut::<&Order>().par_for_each(|order| {
                            if order.0 == row {
                                panic!("row {row}");
                            }
                        });
                    }))
                };
                let caught = if threads == 1 {
                    run()
                } else {
                    jobs::on_threads(threads, run)
                };
                let payload = caught.expect_err("a panic");
                assert_eq!(
                    payload.downcast_ref::<String>(),
                    Some(&format!("row {row}")),
                    "on {threads} threads"
                );
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag0;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag1;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag2;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag3;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag4;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag5;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag6;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag7;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag8;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag9;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag10;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag11;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag12;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag13;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag14;
    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Tag15;

    fn set_tag(world: &mut World, entity: Entity, bit: u32, on: bool) {
        macro_rules! tags {
            ($($b:literal => $T:ident),*) => {
                match (bit, on) {
                    $(
                        ($b, true) => world.insert(entity, $T).expect("alive"),
                        ($b, false) => drop(world.remove::<$T>(entity).expect("alive")),
                    )*
                    _ => unreachable!("16 tags"),
                }
            };
        }
        tags!(
            0 => Tag0, 1 => Tag1, 2 => Tag2, 3 => Tag3,
            4 => Tag4, 5 => Tag5, 6 => Tag6, 7 => Tag7,
            8 => Tag8, 9 => Tag9, 10 => Tag10, 11 => Tag11,
            12 => Tag12, 13 => Tag13, 14 => Tag14, 15 => Tag15
        );
    }

    fn spawn_with_tags(world: &mut World, order: u32, mask: u16) -> Entity {
        let entity = world.spawn((Visits(0), Order(order)));
        for bit in 0..16u32 {
            if mask & (1 << bit) != 0 {
                set_tag(world, entity, bit, true);
            }
        }
        entity
    }

    /// Nested cold `&World::query` calls (and concurrent cold queries on job threads) never
    /// deadlock because no `QueryCache` lock is held while iterating or building.
    #[test]
    fn nested_and_concurrent_cold_queries_never_deadlock() {
        let (world, _) = world();
        let mut pairs = 0usize;
        for (a_ent, a_ord) in world.query::<(Entity, &Order)>() {
            // Cold cached inner query with exclusion while outer `&World::query` is active.
            let inner: usize = world
                .query::<(&Visits, &Order, Without<M1>)>()
                .filter(|(_, b_ord, ())| b_ord.0 == a_ord.0)
                .count();
            if world.get::<M1>(a_ent).is_none() {
                assert_eq!(inner, 1);
                pairs += 1;
            } else {
                assert_eq!(inner, 0);
            }
        }
        assert!(pairs > 0);

        // Concurrent cold misses on multiple threads race cleanly into `QueryCache::insert`.
        let (fresh, _) = self::world();
        let (left, right) = jobs::on_threads(4, || {
            jobs::join(
                || fresh.query::<(&Visits, &Order, Without<M2>)>().count(),
                || fresh.query::<(&Visits, &Order, Without<M2>)>().count(),
            )
        });
        assert_eq!(left, right);
        assert!(left > 0);
        #[cfg(debug_assertions)]
        fresh.assert_query_index_consistent();
    }

    /// `Without<T>` behaves identically before and after `T` is registered, and repeated or
    /// contradictory `Without<T>` terms stay consistent.
    #[test]
    fn without_before_and_after_registration() {
        let mut world = World::seeded(3);
        let a = world.spawn((Visits(1), Order(1)));
        let b = world.spawn((Visits(2), Order(2)));

        // `M1` is not registered yet: `Without<M1>` matches all tables with `Visits`.
        let before: Vec<Entity> = world
            .query::<(Entity, &Visits, Without<M1>)>()
            .map(|(e, ..)| e)
            .collect();
        assert_eq!(before, [a, b]);
        let unconstrained_before: Vec<Entity> = world
            .query::<(Entity, Without<M1>)>()
            .map(|(e, ())| e)
            .collect();
        assert_eq!(unconstrained_before, [a, b]);

        // Now register `M1` and attach it to `b`, creating a new archetype table.
        world.insert(b, M1).expect("alive");
        let after: Vec<Entity> = world
            .query::<(Entity, &Visits, Without<M1>)>()
            .map(|(e, ..)| e)
            .collect();
        assert_eq!(after, [a]);
        let unconstrained_after: Vec<Entity> = world
            .query::<(Entity, Without<M1>)>()
            .map(|(e, ())| e)
            .collect();
        assert_eq!(unconstrained_after, [a]);
        // Query without `Without<M1>` still sees both `a` and `b`.
        let all_visits: Vec<Entity> = world.query::<(Entity, &Visits)>().map(|(e, _)| e).collect();
        assert_eq!(all_visits, [a, b]);
        // Duplicate `Without<M1>` deduplicates cleanly; contradictory `(&M1, Without<M1>)` is empty.
        assert_eq!(
            world.query::<(&Visits, Without<M1>, Without<M1>)>().count(),
            1
        );
        assert_eq!(world.query::<(&M1, Without<M1>)>().count(), 0);
        #[cfg(debug_assertions)]
        world.assert_query_index_consistent();
    }

    /// Queries promote from `Sparse` to `Dense` past `SPARSE_CAP` both when built cold and when
    /// updated incrementally via `on_new_table`, preserving ascending table index order.
    #[test]
    fn sparse_to_dense_promotion_and_incremental_tables() {
        let mut world = World::seeded(5);
        // Prime cached queries before any tables exist (both constrained and unconstrained).
        assert_eq!(world.query::<(&Visits, &Order)>().count(), 0);
        assert_eq!(world.query::<(Entity, Without<Tag9>)>().count(), 0);
        world.register::<Tag9>().expect("registered");
        assert_eq!(world.query::<(Entity, Without<Tag9>)>().count(), 0);

        // Create 512 distinct tables (2^9 via Tag0..Tag8), crossing `SPARSE_CAP = 256`.
        let mut expected_all = Vec::new();
        let mut expected_tag0 = Vec::new();
        for mask in 0..512u16 {
            let e = spawn_with_tags(&mut world, u32::from(mask), mask);
            expected_all.push(u32::from(mask));
            if mask & 1 != 0 {
                expected_tag0.push(u32::from(mask));
            }
            // Leave odd-numbered low masks empty after creating their tables to test skipping.
            if mask < 64 && mask % 2 == 1 {
                world.despawn(e).expect("alive");
                expected_all.pop();
                if mask & 1 != 0 {
                    expected_tag0.pop();
                }
            }
        }

        // Verify incremental cached queries promoted to `Dense` and match exact table order.
        let got_all: Vec<u32> = world
            .query::<(&Visits, &Order)>()
            .map(|(_, o)| o.0)
            .collect();
        assert_eq!(got_all, expected_all);
        let got_unconstrained: Vec<u32> = world
            .query::<(&Order, Without<Tag9>)>()
            .map(|(o, ())| o.0)
            .collect();
        assert_eq!(got_unconstrained, expected_all);

        // Cold query built straight into `Dense` (> 256 matching tables for `&Visits` / `(&Visits, &Tag0)`).
        // `expected_tag0` has 256 - 32 = 224 non-empty tables, out of 256 matching tables; add Tag9
        // variants so `(&Visits, &Tag0)` exceeds 256 matching tables too.
        for extra in 0..10u16 {
            let mask = (1 << 9) | 1 | (extra << 1);
            spawn_with_tags(&mut world, 1000 + u32::from(extra), mask);
            expected_tag0.push(1000 + u32::from(extra));
        }
        let got_tag0: Vec<u32> = world
            .query::<(&Visits, &Tag0, &Order)>()
            .map(|(_, _, o)| o.0)
            .collect();
        assert_eq!(got_tag0, expected_tag0);

        // Verify `query_mut` (for_each + par_for_each) and `query_deferred` match ascending order.
        let mut mut_seen = Vec::new();
        for (visits, _, order) in world.query_mut::<(&mut Visits, &Tag0, &Order)>() {
            visits.0 += 1;
            mut_seen.push(order.0);
        }
        assert_eq!(mut_seen, expected_tag0);
        world
            .query_mut::<(&mut Visits, &Tag0)>()
            .par_for_each(|(v, _)| v.0 += 1);
        for (v, _) in world.query::<(&Visits, &Tag0)>() {
            assert_eq!(v.0, 2);
        }
        let (q, _deferred) = world.query_deferred::<(&Visits, &Order)>();
        assert_eq!(q.count(), expected_all.len() + 10);

        #[cfg(debug_assertions)]
        world.assert_query_index_consistent();
    }

    /// Empty tables are skipped across every row-mutation path (`despawn`, `Log` delete/undo,
    /// `spawn_batch`, `spawn_copy`, `load_scene`, `load_packed`), and become visible again as soon
    /// as a row enters.
    #[test]
    fn empty_table_skipping_and_spawn_copy_into_empty_table() {
        use crate::ecs::{Log, Operation, PrefabCopies};
        use crate::{PrefabRoot, Transform};
        use gg_core::math::DVec3;

        let mut world = World::seeded(7);
        world.register::<Transform>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        world.register::<Visits>().expect("registered");

        // `spawn_copy` into a table, despawn to make it empty, then `spawn_copy` back into it.
        let prefab_text = "(entities: {\"0000000000000001\": (Transform: ())})\n";
        let prefab = world.assets_mut().add_prefab(
            "copy.prefab".into(),
            "copy.prefab".into(),
            Some(prefab_text.into()),
        );
        let mut copies = PrefabCopies::default();
        let first = world
            .spawn_copy(&mut copies, prefab, DVec3::ZERO)
            .expect("spawned");
        assert_eq!(world.query::<&Transform>().count(), 1);
        world.despawn(first).expect("alive");
        assert_eq!(world.query::<&Transform>().count(), 0);
        let second = world
            .spawn_copy(&mut copies, prefab, DVec3::X)
            .expect("spawned into empty table");
        assert_eq!(
            world
                .query::<(Entity, &Transform)>()
                .map(|(e, _)| e)
                .collect::<Vec<_>>(),
            [second]
        );
        #[cfg(debug_assertions)]
        world.assert_query_index_consistent();

        // `Log::apply(Delete)` (`vacate`) empties a table, and `Log::undo` (`place`) restores it.
        let id = world.id(second).expect("alive");
        let mut log = Log::default();
        log.apply(&mut world, Operation::Delete { entity: id })
            .expect("deleted");
        assert_eq!(world.query::<&Transform>().count(), 0);
        #[cfg(debug_assertions)]
        world.assert_query_index_consistent();
        log.undo(&mut world).expect("undone");
        assert_eq!(world.query::<&Transform>().count(), 1);
        #[cfg(debug_assertions)]
        world.assert_query_index_consistent();

        // `spawn_batch` populates an emptied table.
        let batch = world.spawn_batch([Visits(1), Visits(2)]);
        for e in batch {
            world.despawn(e).expect("alive");
        }
        assert_eq!(world.query::<&Visits>().count(), 0);
        assert_eq!(world.spawn_batch([Visits(3)]).len(), 1);
        assert_eq!(world.query::<&Visits>().count(), 1);

        // `save_packed` / `load_packed` preserves empty & non-empty table bits accurately.
        let mut bytes = Vec::new();
        world.save_packed(&mut bytes, None, false).expect("saved");
        let mut loaded = World::seeded(9);
        loaded.register::<Transform>().expect("registered");
        loaded.register::<PrefabRoot>().expect("registered");
        loaded.register::<Visits>().expect("registered");
        loaded.load_packed(&bytes, true).expect("loaded");
        assert_eq!(loaded.query::<&Transform>().count(), 1);
        assert_eq!(loaded.query::<&Visits>().count(), 1);
        #[cfg(debug_assertions)]
        loaded.assert_query_index_consistent();
    }

    /// `forget_types`, shaped `copy_from`, and non-shaped `copy_from` keep `non_empty` and
    /// `query_cache` valid, with zero steady-state allocations on warmed queries.
    #[test]
    fn forget_types_copy_from_and_zero_steady_state_allocations() {
        use crate::allocations::counted;

        let mut world = World::seeded(11);
        let keep = world.spawn((Visits(1), Order(1)));
        let base_types = world.component_types().count();
        let drop_ent = world.spawn((Visits(2), Order(2), M1));
        assert_eq!(world.query::<(&Visits, &Order, Without<M1>)>().count(), 1);
        assert_eq!(world.query::<(&Visits, &M1)>().count(), 1);

        // Forget `M1`: strips `M1` from `drop_ent`, compacts tables, rebuilds `non_empty`, and
        // clears stale cached queries.
        world.forget_types(base_types);
        assert_eq!(world.query::<(&Visits, &Order)>().count(), 2);
        assert_eq!(world.query::<(&Visits, &M1)>().count(), 0);
        assert!(world.contains(keep) && world.contains(drop_ent));
        #[cfg(debug_assertions)]
        world.assert_query_index_consistent();

        // Shaped vs non-shaped `copy_from`.
        let mut copy = world.clone();
        // Warm queries on `copy` (both sparse & cached).
        assert_eq!(copy.query::<(&Visits, &Order)>().count(), 2);
        // Despawn `drop_ent` on `world` (same table shape, one row gone, still non-empty).
        world.despawn(drop_ent).expect("alive");
        copy.clone_from(&world);
        assert_eq!(copy.query::<(&Visits, &Order)>().count(), 1);
        // Warm query on `copy` after shaped `clone_from` allocates nothing!
        let (allocs, count) = counted(|| copy.query::<(&Visits, &Order)>().count());
        assert_eq!(allocs, 0, "shaped copy_from keeps query_cache warm");
        assert_eq!(count, 1);
        #[cfg(debug_assertions)]
        copy.assert_query_index_consistent();

        // Non-shaped `copy_from`: add a new table on `world`, then `clone_from` clears and rebuilds.
        world.spawn((Visits(9), Order(9), M2));
        copy.clone_from(&world);
        assert_eq!(copy.query::<(&Visits, &Order)>().count(), 2);
        assert_eq!(copy.query::<(&Visits, &Order, Without<M2>)>().count(), 1);
        #[cfg(debug_assertions)]
        copy.assert_query_index_consistent();

        // Warm all query paths (fast path 1, fast path 2, cached read, cached mut, deferred) and
        // assert zero steady-state heap allocations.
        assert_eq!(copy.query::<Entity>().count(), 2);
        assert_eq!(copy.query::<&Visits>().count(), 2);
        assert_eq!(copy.query::<(&Visits, &Order)>().count(), 2);
        assert_eq!(copy.query::<(&Visits, Without<M2>)>().count(), 1);
        assert_eq!(copy.query_mut::<(&mut Visits, &Order)>().count(), 2);
        let (allocs, _) = counted(|| {
            let a = copy.query::<Entity>().count();
            let b = copy.query::<&Visits>().count();
            let c = copy.query::<(&Visits, &Order)>().count();
            let d = copy.query::<(&Visits, Without<M2>)>().count();
            let e = copy.query_mut::<(&mut Visits, &Order)>().count();
            let (q, _) = copy.query_deferred::<(&mut Visits, Without<M2>)>();
            a + b + c + d + e + q.count()
        });
        assert_eq!(allocs, 0, "warmed queries must allocate zero bytes");
    }

    /// 65,536-table stress test across all 16 summary words verifies exact ascending table order,
    /// dense bitset skipping, and zero steady-state allocations.
    #[test]
    fn sixty_five_thousand_tables_stress() {
        use crate::allocations::counted;

        let mut world = World::seeded(17);
        let walker = world.spawn((Visits(0), Order(u32::MAX)));
        let keep_steps = [0u32, 1, 63, 64, 257, 4095, 4096, 8192, 32768, 65535];
        let mut keepers = Vec::new();
        let mut cur_mask = 0u16;
        for step in 0..65_536u32 {
            if step > 0 {
                let bit = step.trailing_zeros();
                let on = (step ^ (step >> 1)) & (1 << bit) != 0;
                set_tag(&mut world, walker, bit, on);
                if on {
                    cur_mask |= 1 << bit;
                } else {
                    cur_mask &= !(1 << bit);
                }
            }
            if keep_steps.contains(&step) {
                let keeper = spawn_with_tags(&mut world, step, cur_mask);
                keepers.push((keeper, step, cur_mask));
            }
        }
        world.despawn(walker).expect("alive");
        assert_eq!(world.tables().len(), 65_536);

        // Compute expected ascending table order for each query.
        let mut by_table: Vec<(u32, u32, u16)> = keepers
            .iter()
            .map(|&(e, step, mask)| (world.table_row(e).expect("alive").0, step, mask))
            .collect();
        by_table.sort_by_key(|&(t, _, _)| t);

        let all_expected: Vec<u32> = by_table.iter().map(|&(_, s, _)| s).collect();
        let t0_expected: Vec<u32> = by_table
            .iter()
            .filter(|&&(_, _, m)| m & 1 != 0)
            .map(|&(_, s, _)| s)
            .collect();
        let t0_not_t1_expected: Vec<u32> = by_table
            .iter()
            .filter(|&&(_, _, m)| (m & 1 != 0) && (m & 2 == 0))
            .map(|&(_, s, _)| s)
            .collect();

        // Fast path 1 (`Entity` -> NonEmptyTables), wide single-component (`&Order` -> Dense),
        // multi-component (`(&Visits, &Tag0, &Order)` -> Dense), and exclusion (`(&Tag0, &Order, Without<Tag1>)`).
        assert_eq!(world.query::<Entity>().count(), keepers.len());
        assert_eq!(
            world.query::<&Order>().map(|o| o.0).collect::<Vec<_>>(),
            all_expected
        );
        assert_eq!(
            world
                .query::<(&Visits, &Tag0, &Order)>()
                .map(|(_, _, o)| o.0)
                .collect::<Vec<_>>(),
            t0_expected
        );
        assert_eq!(
            world
                .query::<(&Tag0, &Order, Without<Tag1>)>()
                .map(|(_, o, ())| o.0)
                .collect::<Vec<_>>(),
            t0_not_t1_expected
        );
        assert_eq!(
            world
                .query_mut::<(&mut Visits, &Tag0, &Order, Without<Tag1>)>()
                .map(|(v, _, o, ())| {
                    v.0 += 1;
                    o.0
                })
                .collect::<Vec<_>>(),
            t0_not_t1_expected
        );

        // Warmed queries over 65,536 tables allocate zero bytes.
        let (allocs, sum) = counted(|| {
            world.query::<Entity>().count()
                + world.query::<&Order>().count()
                + world.query::<(&Visits, &Tag0, &Order)>().count()
                + world.query::<(&Tag0, &Order, Without<Tag1>)>().count()
                + world
                    .query_mut::<(&mut Visits, &Tag0, &Order, Without<Tag1>)>()
                    .count()
        });
        assert_eq!(allocs, 0, "65,536-table warmed queries allocate zero bytes");
        assert_eq!(
            sum,
            2 * keepers.len() + t0_expected.len() + 2 * t0_not_t1_expected.len()
        );
        #[cfg(debug_assertions)]
        world.assert_query_index_consistent();
    }
}
