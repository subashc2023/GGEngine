//! What a load of a world from another run may allocate, and build on the way.
//!
//! A lockstep host's world, a server's state and a host's parted world come from other runs. Their
//! text or bytes can be made to build far more than themselves: counts of empty values, lists of
//! options of large values, or rows of a large component. A load of one charges a [`Budget`] before
//! each allocation that grows with what it reads, and fails past it (`snapshot.too_large`),
//! changing nothing. The run's own files and tests load unbounded.
//!
//! What a row builds on the way to its values, such as its text's trees, is given back once the
//! row is built. The budget bounds those bytes too, all rows' together: its bound plus [`WORK`]
//! bytes for each byte read. So bytes that make each row rebuild large trees, row after row, can't
//! hold the run for hours: a load's time grows with what it reads.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use gg_core::{Error, Result};

use crate::codes;
use crate::reflect::{Field, Shape, Type, TypeIndex, Types};

/// The bytes a load may build and drop on the way to its values for each byte it reads, beside its
/// budget's bound.
///
/// A row of text as a run writes it is charged about 40 a byte at most: 32 for its trees and 8 for
/// its values. An opaque state's load is charged this for what it drops ([`OPAQUE_LOAD`]). A
/// resource's charge stays with the resource ([`Saved::GROWTH`](super::Saved::GROWTH)), so it
/// drops nothing. Bytes take 48 a value, so values of a byte or less draw on the budget's own
/// bound. Only bytes made to build far more than themselves pass it.
const WORK: u64 = 64;

/// The bytes an opaque component's load may build on the way for each byte of its state's text
/// ([`Component::load_opaque`](super::Component::load_opaque)).
///
/// A load of a world from another run charges that before the state is read, and gives it back
/// once the row is built. What the component holds is charged apart, at the state's length.
pub(crate) const OPAQUE_LOAD: usize = 64;

/// The most a load of a world from another run may allocate past its text or bytes: 4 GiB, four
/// times the most bytes of a lockstep host's world (net's `MAX_WORLD`).
///
/// It holds a lockstep joiner's load of its host's world, a client's of its server's first world
/// and states, and a joiner's of its host's parted world ([`Budget::another_run`]). Past it the
/// load fails (`snapshot.too_large`), as for any world refused.
#[doc(hidden)]
pub const MOST_LOADED: u64 = 4 << 30;

/// What a load may allocate past what it reads, shared by the threads that build the world.
///
/// A charge past the bound fails, and so does every charge after it, so the load's other threads
/// stop too. The default bounds nothing.
#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct Budget(Option<Arc<Spent>>);

#[derive(Debug)]
struct Spent {
    most: u64,
    used: AtomicU64,
    /// The bytes built and given back so far, such as rows' trees.
    dropped: AtomicU64,
    /// What `dropped` may reach: `most`, plus [`WORK`] bytes for each byte read.
    most_dropped: AtomicU64,
    /// Why the load fails: where the first charge past a bound was, and which bound.
    over: OnceLock<String>,
    /// Whether the load was aborted, which also sets `over`.
    aborted: AtomicBool,
}

/// Why an aborted load fails.
const ABORTED: &str = "the load was dropped before it ended";

impl Budget {
    /// A budget of `most` bytes.
    pub fn new(most: u64) -> Self {
        Self(Some(Arc::new(Spent {
            most,
            used: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            most_dropped: AtomicU64::new(most),
            over: OnceLock::new(),
            aborted: AtomicBool::new(false),
        })))
    }

    /// The budget of a load of a world from another run: [`MOST_LOADED`] bytes.
    pub fn another_run() -> Self {
        Self::new(MOST_LOADED)
    }

    /// Whether it bounds anything: a load of a world from another run.
    pub(crate) fn bounded(&self) -> bool {
        self.0.is_some()
    }

    /// The bytes charged so far.
    #[cfg(any(test, feature = "testing"))]
    pub fn used(&self) -> u64 {
        (self.0.as_ref()).map_or(0, |spent| spent.used.load(Ordering::Relaxed))
    }

    /// Whether a charge passed a bound.
    fn over(&self) -> bool {
        (self.0.as_ref()).is_some_and(|spent| spent.over.get().is_some())
    }

    /// Fails the load at its next charge or check, as one whose world is no longer wanted.
    ///
    /// A load checks once a row, so it stops within a row of the next.
    pub fn abort(&self) {
        if let Some(spent) = &self.0 {
            spent.aborted.store(true, Ordering::Relaxed);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the first failure stays, and an abort after it adds nothing"
            )]
            let _ = spent.over.set(ABORTED.to_owned());
        }
    }

    /// Whether the load was [aborted](Self::abort).
    pub fn aborted(&self) -> bool {
        (self.0.as_ref()).is_some_and(|spent| spent.aborted.load(Ordering::Relaxed))
    }

    /// Lets the load build and drop [`WORK`] more bytes for each of the `bytes` it reads.
    pub(crate) fn read(&self, bytes: usize) {
        if let Some(spent) = &self.0 {
            let more = (bytes as u64).saturating_mul(WORK);
            spent.most_dropped.fetch_add(more, Ordering::Relaxed);
        }
    }

    /// Charges `bytes`, at `place` in what the load reads.
    ///
    /// Fails with `snapshot.too_large`, charging nothing, if they pass the bound, or if a charge
    /// did before.
    pub fn charge(&self, bytes: u64, place: impl FnOnce() -> String) -> Result<()> {
        let Some(spent) = &self.0 else {
            return Ok(());
        };
        if spent.over.get().is_none() {
            if self.take(bytes) {
                return Ok(());
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the first failure stays, and `check` reports it next"
            )]
            let _ = spent.over.set(format!(
                "{}: loading the world takes more than {} bytes past what it reads, the most a \
                 world from another run may take",
                place(),
                spent.most
            ));
        }
        self.check()
    }

    /// Charges `bytes` if they fit within the bound, and says whether they did. Unlike
    /// [`charge`](Self::charge), bytes that don't fit fail no charge after.
    fn take(&self, bytes: u64) -> bool {
        let Some(spent) = &self.0 else {
            return true;
        };
        if spent.over.get().is_some() || bytes > spent.most {
            return false;
        }
        // `used` stays within `most` plus what other threads add at once, far from overflow.
        let used = spent.used.fetch_add(bytes, Ordering::Relaxed) + bytes;
        if used <= spent.most {
            return true;
        }
        spent.used.fetch_sub(bytes, Ordering::Relaxed);
        false
    }

    /// Gives back `bytes` charged before, whose allocation is gone.
    pub(crate) fn give_back(&self, bytes: u64) {
        if let Some(spent) = &self.0 {
            spent.used.fetch_sub(bytes, Ordering::Relaxed);
        }
    }

    /// Counts `bytes` built and dropped, at `place` in what the load reads.
    ///
    /// Fails with `snapshot.too_large` if the bytes dropped so far pass what the load may drop, or
    /// if a charge passed a bound before.
    fn drop_built(&self, bytes: u64, place: impl FnOnce() -> String) -> Result<()> {
        let Some(spent) = &self.0 else {
            return Ok(());
        };
        let dropped = spent.dropped.fetch_add(bytes, Ordering::Relaxed);
        let most = spent.most_dropped.load(Ordering::Relaxed);
        if dropped.saturating_add(bytes) > most {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the first failure stays, and `check` reports it next"
            )]
            let _ = spent.over.set(format!(
                "{}: loading the world builds and drops more than {most} bytes on the way to its \
                 values, the most a world from another run of its length may",
                place()
            ));
        }
        self.check()
    }

    /// Fails like the first charge past a bound, if one was.
    pub fn check(&self) -> Result<()> {
        let Some(spent) = &self.0 else {
            return Ok(());
        };
        match spent.over.get() {
            None => Ok(()),
            Some(why) => Err(Error::new(codes::SNAPSHOT_TOO_LARGE, why.clone())),
        }
    }
}

/// What one thread charges a [`Budget`]: the trees of the row it builds, which it gives back once
/// the row is built, and what the world keeps.
///
/// It charges the budget [`BULK`] bytes past what it needs while the budget has room, so threads
/// seldom touch the shared count. It gives back what it charged and didn't keep as it drops.
pub(crate) struct Tally<'b> {
    budget: &'b Budget,
    /// What it charged the budget: at least `kept` and `row` together, once a charge holds.
    charged: u64,
    kept: u64,
    row: u64,
    /// Rows' trees given back, not yet counted against what the load may drop.
    dropped: u64,
    /// What a refusal names: the unit places are counted in, `line` or `byte`, and the place.
    unit: &'static str,
    at: usize,
}

/// What a [`Tally`] charges its budget past what it needs, and counts of what it drops at once.
const BULK: u64 = 64 << 10;

impl<'b> Tally<'b> {
    /// A tally of `budget`'s, naming places in `unit`: `line` or `byte`.
    pub(crate) fn new(budget: &'b Budget, unit: &'static str) -> Self {
        Self {
            budget,
            charged: 0,
            kept: 0,
            row: 0,
            dropped: 0,
            unit,
            at: 0,
        }
    }

    /// Names `at` as where its charges are, until it's given another place.
    pub(crate) fn at(&mut self, at: usize) {
        self.at = at;
    }

    /// Charges `bytes` for the trees of the row it builds.
    ///
    /// Fails like [`Budget::charge`].
    pub(crate) fn charge(&mut self, bytes: usize) -> Result<()> {
        self.row = self.row.saturating_add(bytes as u64);
        self.cover()
    }

    /// Charges `bytes` that the world keeps.
    ///
    /// Fails like [`Budget::charge`].
    pub(crate) fn keep(&mut self, bytes: usize) -> Result<()> {
        self.kept = self.kept.saturating_add(bytes as u64);
        self.cover()
    }

    /// What it charged that the world keeps.
    pub(crate) fn kept(&self) -> u64 {
        self.kept
    }

    /// Gives back, as it drops, what it charged that the world was to keep: what it built is gone.
    pub(crate) fn drop_kept(&mut self) {
        self.kept = 0;
    }

    /// Gives back what the row's trees took, once they're dropped, and counts them against what
    /// the load may drop.
    ///
    /// Fails with `snapshot.too_large` past that, or past the bound before.
    pub(crate) fn built(&mut self) -> Result<()> {
        self.dropped = self.dropped.saturating_add(self.row);
        self.row = 0;
        if self.dropped < BULK {
            return self.check();
        }
        let (unit, at) = (self.unit, self.at);
        let dropped = std::mem::take(&mut self.dropped);
        self.budget.drop_built(dropped, || format!("{unit} {at}"))
    }

    /// Fails like the budget's first charge past its bound, if one was.
    pub(crate) fn check(&self) -> Result<()> {
        self.budget.check()
    }

    /// Whether a charge passed the budget's bound, so the load fails.
    pub(crate) fn over(&self) -> bool {
        self.budget.over()
    }

    /// Pushes `item` onto `items`, which the world keeps, first charging the room they grow by.
    ///
    /// Fails like [`Budget::charge`].
    pub(crate) fn push<T>(&mut self, items: &mut Vec<T>, item: T) -> Result<()> {
        if items.len() == items.capacity() {
            let more = items.capacity().max(4);
            self.keep(more.saturating_mul(size_of::<T>()))?;
            items.reserve_exact(more);
        }
        items.push(item);
        Ok(())
    }

    fn cover(&mut self) -> Result<()> {
        if !self.budget.bounded() {
            return Ok(());
        }
        let need = self.kept.saturating_add(self.row);
        if need <= self.charged {
            return Ok(());
        }
        let more = need - self.charged;
        let reserved = more.saturating_add(BULK);
        if self.budget.take(reserved) {
            self.charged += reserved;
            return Ok(());
        }
        let (unit, at) = (self.unit, self.at);
        self.budget.charge(more, || format!("{unit} {at}"))?;
        self.charged += more;
        Ok(())
    }
}

impl Drop for Tally<'_> {
    fn drop(&mut self) {
        self.budget
            .give_back(self.charged.saturating_sub(self.kept));
        // A load past what it may drop fails at its next check.
        let (unit, at) = (self.unit, self.at);
        let dropped = self.dropped.saturating_add(self.row);
        if dropped > 0 {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the failure is kept in the budget and reported at its next check"
            )]
            let _ = self.budget.drop_built(dropped, || format!("{unit} {at}"));
        }
    }
}

/// What alignment pads a field or an option's tag by, at most: the alignment of glam's `Vec4` and
/// `Quat`, the largest a reflected type has.
const PAD: usize = 16;

/// The bytes taken as the room of a value whose type is opaque, which reflection doesn't size.
///
/// Values with opaque parts are never made from what a load reads, only kept from the layers'.
const OPAQUE: usize = 64;

/// The most bytes a value of `ty` takes in place, beside what it holds on the heap.
///
/// It bounds the size of any Rust type `ty` describes, at any layout. A list's or string's is its
/// `Vec`'s, and an opaque type's is taken as [`OPAQUE`].
pub(crate) fn most_inline(ty: &Type, types: &Types) -> usize {
    inline(ty, types, &mut Vec::new())
}

/// [`most_inline`], within the named types `within`, which a type holding itself in place stops
/// at.
fn inline(ty: &Type, types: &Types, within: &mut Vec<TypeIndex>) -> usize {
    let fields = |fields: &[Field], within: &mut Vec<TypeIndex>| -> usize {
        let room = fields.iter().map(|field| inline(&field.ty, types, within));
        room.map(|room| room.saturating_add(PAD)).sum()
    };
    match ty {
        Type::Bool => 1,
        &Type::Int { bits, .. } => usize::from(bits.div_ceil(8)).next_power_of_two(),
        Type::F32 => 4,
        Type::F64 | Type::Vec2 | Type::Entity => 8,
        Type::Texture | Type::Model | Type::Font | Type::Prefab => 8,
        Type::Vec3 => 12,
        Type::Vec4 | Type::Quat => 16,
        Type::DVec3 | Type::String | Type::List(_) => 24,
        Type::Option(inner) => inline(inner, types, within).saturating_add(PAD),
        Type::Array(inner, len) => inline(inner, types, within).saturating_mul(*len as usize),
        Type::Opaque => OPAQUE,
        &Type::Named(index) => {
            if within.contains(&index) {
                return OPAQUE;
            }
            within.push(index);
            let room = match &types.info(index).shape {
                Shape::Struct { fields: of, .. } => fields(of, within).saturating_add(PAD),
                Shape::Enum(variants) => (variants.iter())
                    .map(|variant| fields(&variant.fields, within))
                    .max()
                    .unwrap_or(0)
                    .saturating_add(2 * PAD),
                Shape::Opaque => OPAQUE,
            };
            within.pop();
            room
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A load from another run may take 4 GiB past what it reads, four times the most bytes a world
    /// comes in, and not a byte more.
    #[test]
    fn a_load_from_another_run_takes_at_most_4_gib() {
        let budget = Budget::another_run();
        let place = || "byte 7".to_owned();
        budget.charge(3 << 30, place).expect("within");
        let mut tally = Tally::new(&budget, "byte");
        tally.at(9);
        tally.keep(1 << 30).expect("within, to the byte");
        let error = tally.keep(1).expect_err("a byte past it");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        assert!(error.to_string().starts_with("byte 9: "), "{error}");
        // Every charge after fails too, at the first place past the bound.
        let error = budget.charge(1, place).expect_err("past it");
        assert!(error.to_string().starts_with("byte 9: "), "{error}");
        assert!(
            error.to_string().contains(&(4u64 << 30).to_string()),
            "{error}"
        );
        drop(tally);
        assert!(budget.check().is_err());
        Budget::default()
            .charge(u64::MAX, place)
            .expect("unbounded");
    }

    /// What a tally charges for a row's trees comes back once the row is built, and what it gave
    /// back as it drops.
    #[test]
    fn a_tally_gives_back_what_the_world_doesnt_keep() {
        let budget = Budget::new(4 * BULK);
        budget.read(1 << 20);
        let mut tally = Tally::new(&budget, "line");
        for _ in 0..100 {
            tally
                .charge(2 * BULK as usize)
                .expect("given back each time");
            tally.built().expect("within what the load may drop");
        }
        tally.keep(BULK as usize).expect("within");
        drop(tally);
        let mut tally = Tally::new(&budget, "line");
        tally.keep(3 * BULK as usize).expect("within");
        assert!(tally.keep(1).is_err(), "kept stays charged");
    }

    /// What rows build and drop is bounded all together: the budget's bound, plus 64 bytes for each
    /// byte read. Past it the load fails, at the place where it passed.
    #[test]
    fn what_rows_build_and_drop_is_bounded_by_what_the_load_reads() {
        let budget = Budget::new(BULK);
        budget.read(1024);
        let most = BULK + 1024 * WORK;
        let mut tally = Tally::new(&budget, "byte");
        let mut dropped = 0;
        let error = loop {
            tally.at(dropped as usize);
            tally.charge(BULK as usize / 2).expect("within the bound");
            dropped += BULK / 2;
            if let Err(error) = tally.built() {
                break error;
            }
            // A tally counts what it drops a bulk at a time.
            assert!(dropped <= most + BULK, "{dropped} bytes dropped");
        };
        assert!(dropped > most, "{dropped} bytes dropped");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        let place = format!("byte {}: ", dropped - BULK / 2);
        assert!(error.to_string().starts_with(&place), "{error}");
        assert!(error.to_string().contains("builds and drops"), "{error}");
        // Unbounded, it drops any amount.
        let unbounded = Budget::default();
        let mut tally = Tally::new(&unbounded, "byte");
        for _ in 0..1000 {
            tally.charge(1 << 30).expect("unbounded");
            tally.built().expect("unbounded");
        }
    }
}
