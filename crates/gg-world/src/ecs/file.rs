//! The world saved whole as text and loaded back.
//!
//! So a restart in another process goes on where the world was. A snapshot holds:
//!
//! - Each slot with its generation: the free ones in the order they're taken, and every other
//!   entity-less slot (kept vacant by a log, or retired). So a load makes no more slots than lines
//!   name.
//! - Each table in creation order, empty ones too, with its rows in order. A row holds the entity's
//!   slot, ID and component values. Values are written like a recording writes them, by field
//!   names.
//! - Each parent's children in order.
//! - The ID stream.
//! - The resources that save themselves ([`Saved`](super::Saved)).
//!
//! A load is the world saved, hash for hash, except:
//!
//! - Slots a log kept vacant are freed, because no log in another process gives them back.
//! - When assets change order, only game draws whose handles the run can match survive among
//!   opaque components. Model nodes take their parts' draws again.
//!
//! A component whose type changed since is matched to the new type by field names
//! ([`World::load_whole_within`]).

use std::any::{TypeId, type_name};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

use gg_core::math::Quat;
use gg_core::{Error, Result};
use gg_diag::About;
use gg_renderer::MeshDraw;
use ron::Options;
use ron::extensions::Extensions;
use serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, SeqAccess, VariantAccess, Visitor,
};

use super::MAX_DEPTH;
use super::budget::{Budget, OPAQUE_LOAD, Tally};
use super::hierarchy::Links;
use super::id::IdStream;
use super::packed::{Columns, Schema};
use super::query_cache::TableBits;
use super::scene::NO_HINTS;
use super::table::{AnyColumn, ComponentId};
use super::{
    Component, Deferred, Entity, EntityId, Location, MAX_HIERARCHY_DEPTH, Meta, Parent, World,
    next_serial,
};
use crate::cell_state::Seen;
use crate::codes;
use crate::reflect::text::{Id, Text};
use crate::reflect::{
    Field, ListTarget, Meta as Hints, Reflect, Shape, Type, Types, Value, within,
};

/// What a load changed to match the types as they are: each change once, with its count.
///
/// It is for warnings about what a restart gave up. It keeps how values matched their types
/// ([`Memo`]), so values alike match once, and a note made again is counted, not formatted.
#[derive(Debug, Default)]
pub struct Changes {
    /// Each change's text, with its place in `counts`.
    noted: BTreeMap<String, usize>,
    counts: Vec<u64>,
    /// Models' nodes whose draws named other assets, given their parts' draws again. They draw as
    /// before, so they aren't warned of. Where the world holds them can differ.
    redrawn: u64,
    /// What each new note is charged to: the load's budget. A note may name what the load read.
    budget: Budget,
    /// Where the load is, which a refusal names: the unit places are counted in, and the place.
    unit: &'static str,
    at: usize,
    memo: Memo,
    /// Deferred notes while streaming a tentative alias field before knowing whether the canonical
    /// field name follows later in the same struct.
    recording: Option<Vec<(u32, Note)>>,
    /// How many notes were formatted.
    #[cfg(test)]
    pub(super) formatted: u64,
}

/// The bytes a note takes beside its text: its place among the notes, and its count.
const NOTE: usize = 2 * size_of::<(String, u64)>();

/// How a load's values matched their types, kept so values alike match once.
///
/// It names each part of a value by a path, such as `Shape.at[..]`, made once. It keeps how the
/// last value at a struct's path gave its fields, and each note's place among the changes. So a
/// column of values alike formats nothing after its first value. It matches each later value's
/// fields by comparing their names in order, and counts its notes by their places.
///
/// What it keeps comes from what the load read, so it's charged to the load's budget, and given
/// back as it drops.
#[derive(Debug, Default)]
struct Memo {
    /// Each path by its number.
    paths: Vec<Part>,
    /// The path of each column's type, by the type's name.
    roots: HashMap<Box<str>, u32>,
    /// Each note made, by its path and kind, with its place among the changes: `None` past the
    /// budget.
    notes: HashMap<(u32, Note), Option<usize>>,
    budget: Budget,
    charged: u64,
}

impl Memo {
    /// Nothing kept yet, what it keeps charged to `budget`.
    fn within(budget: &Budget) -> Self {
        Self {
            paths: Vec::new(),
            roots: HashMap::new(),
            notes: HashMap::new(),
            budget: budget.clone(),
            charged: 0,
        }
    }
}

impl Drop for Memo {
    fn drop(&mut self) {
        self.budget.give_back(self.charged);
    }
}

/// A part of a value, by its path.
#[derive(Debug)]
struct Part {
    /// Its path, as notes name it, and where its last part's name starts in it.
    text: String,
    name: usize,
    /// The paths of its fields, its variants and the assets it names, by name.
    children: HashMap<Box<str>, u32>,
    /// The path of its elements, `[..]`.
    elements: Option<u32>,
    /// How the last struct value here gave its fields.
    matched: Option<Matched>,
}

/// How a struct value's fields given matched its type's fields, by name.
#[derive(Debug)]
struct Matched {
    plan: Arc<MatchedPlan>,
    /// What it's charged.
    bytes: u64,
}

/// Cached per-struct field resolution plan, shared via [`Arc`] so streaming a struct's fields
/// borrows nothing from [`Changes`] while child structs update [`Memo`].
#[derive(Debug)]
pub(super) struct MatchedPlan {
    /// The type's fields it's of, by address and count, and the names given in order.
    pub(super) of: (usize, usize),
    pub(super) given: Vec<Box<str>>,
    /// For each saved field `place` in `0..given.len()`: which target field `at` it writes into,
    /// or `None` if dropped or shadowed by an earlier duplicate or canonical name.
    pub(super) actions: Vec<Option<usize>>,
    /// Non-opaque target field indices `at` that no saved field gave, needing defaults.
    pub(super) missing: Vec<usize>,
    /// Path of each target field `0..fields.len()`.
    pub(super) paths: Vec<u32>,
    /// The places among the changes of the notes each value matched so makes.
    pub(super) notes: Vec<usize>,
    /// Whether any given name matched a field alias (taken or shadowed).
    pub(super) used_alias: bool,
}

/// The bytes a [`Memo`]'s entry takes beside what it holds: its place in a map, with room.
const ENTRY: usize = 64;

/// Transient bytes charged per skipped [`Text`] or binary node when discarding an unknown column,
/// dropped field, or mismatched subtree.
pub(super) const SKIP_WORK: usize = size_of::<Text>();

/// What a note is of a value's part, which with the part's path names the note without its text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Note {
    /// A field its value didn't give, at its default.
    Added,
    /// A field given that its type no longer has.
    Dropped,
    /// Fields given in another order than their type's.
    Order,
    /// A rotation off unit length.
    Normalized,
    /// A value of one kind, taken as another.
    Converted(&'static str, &'static str),
    /// An array of another length: the elements given, and the type's.
    Elements(usize, u32),
    /// A value that gave none, and what it then took.
    Failed(Why, Then),
}

/// Why in-place value migration gives no value.
///
/// What it names of what the load read, it names by a path. So a note of it made again needn't
/// be formatted.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Why {
    /// The load is past its budget, which fails it.
    Over,
    /// A number its type no longer holds.
    Unheld,
    /// A quaternion that isn't a rotation.
    NoRotation,
    /// Its type is no longer a struct.
    NotStruct,
    /// Its type is no longer an enum.
    NotEnum,
    /// A value of this kind, which is no longer its type's.
    Kind(&'static str),
    /// A variant its type no longer has, by the path its name ends.
    NoVariant(u32),
    /// No asset of the kind loaded has the name the path ends with.
    NoAsset(&'static str, u32),
    /// Said otherwise, such as by a default that can't be made.
    Said(Box<str>),
}

/// What a part takes when its value gives none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Then {
    /// An option's: none.
    Nothing,
    /// A list's element: dropped.
    Dropped,
    /// A field's or an array's element: its default.
    Default,
    /// A component: left out.
    LeftOut,
}

impl Then {
    fn said(self) -> &'static str {
        match self {
            Self::Nothing => "it's none",
            Self::Dropped => "it's dropped",
            Self::Default => "it takes its default",
            Self::LeftOut => "it's left out",
        }
    }
}

/// The most bytes of a note's text kept. A note longer than this quotes what the load read, such
/// as a name another run gave. It keeps its start and end around an ellipsis, so what's kept, and
/// what's logged of it, stays short.
const MOST_NOTE: usize = 1 << 10;

impl Changes {
    /// No changes yet, each new note charged to `budget`, its places counted in `unit`: `line` or
    /// `byte`.
    pub(super) fn within(budget: &Budget, unit: &'static str) -> Self {
        Self {
            budget: budget.clone(),
            unit,
            memo: Memo::within(budget),
            ..Self::default()
        }
    }

    /// Names `at` as where its notes are, until it's given another place.
    pub(super) fn at(&mut self, at: usize) {
        self.at = at;
    }

    /// Notes `change` once more, like [`note_times`](Self::note_times).
    pub(crate) fn note(&mut self, change: String) {
        self.note_times(change, 1);
    }

    /// Notes `change` `times` more times, as for each of that many rows, with one note.
    ///
    /// A note past [`MOST_NOTE`] bytes is shortened. A new note past the budget is left out, and
    /// the budget fails the load at the note's place.
    pub(super) fn note_times(&mut self, change: String, times: u64) {
        if times == 0 {
            return;
        }
        if let Some(at) = self.place_of(change) {
            self.counts[at] += times;
        }
    }

    /// The place among the counts of `change`, made with no count if it's new, like
    /// [`note_times`](Self::note_times). `None` for a new note past the budget.
    fn place_of(&mut self, change: String) -> Option<usize> {
        #[cfg(test)]
        {
            self.formatted += 1;
        }
        let change = shortened(change);
        if let Some(&at) = self.noted.get(&change) {
            return Some(at);
        }
        let bytes = (change.len() + NOTE) as u64;
        let (unit, at) = (self.unit, self.at);
        self.budget.charge(bytes, || format!("{unit} {at}")).ok()?;
        self.noted.insert(change, self.counts.len());
        self.counts.push(0);
        Some(self.counts.len() - 1)
    }

    /// Whether the load changed nothing, so the world hashes as it was saved.
    pub fn is_empty(&self) -> bool {
        self.noted.is_empty() && self.redrawn == 0
    }

    /// Each change to warn of with its count, in text order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, u64)> {
        (self.noted.iter()).map(|(change, &at)| (change.as_str(), self.counts[at]))
    }

    /// How many models' nodes took their parts' draws again.
    pub fn redrawn(&self) -> u64 {
        self.redrawn
    }

    /// Adds `other`'s changes and counts to these.
    pub(super) fn merge(&mut self, other: Self) {
        let Self {
            noted,
            counts,
            redrawn,
            ..
        } = other;
        for (change, at) in noted {
            match self.noted.get(&change) {
                Some(&here) => self.counts[here] += counts[at],
                None => {
                    self.noted.insert(change, self.counts.len());
                    self.counts.push(counts[at]);
                }
            }
        }
        self.redrawn += redrawn;
        #[cfg(test)]
        {
            self.formatted += other.formatted;
        }
    }

    /// Lets go of how values matched their types, as a table's end does, giving back its charge.
    pub(super) fn forget(&mut self) {
        self.memo = Memo::within(&self.budget);
    }

    /// Charges `bytes` that the memo keeps, at the load's place. A charge past the budget fails
    /// the load at its next check, and the memo keeps what it was to hold meanwhile.
    fn keep(&mut self, bytes: usize) -> u64 {
        let (unit, at) = (self.unit, self.at);
        let charged = self.budget.charge(bytes as u64, || format!("{unit} {at}"));
        let bytes = charged.map_or(0, |()| bytes as u64);
        self.memo.charged += bytes;
        bytes
    }

    /// The path of a column of type `name`, which its values' parts' paths go on from.
    pub(super) fn root(&mut self, name: &str) -> u32 {
        if let Some(&path) = self.memo.roots.get(name) {
            return path;
        }
        let path = self.part(name.to_owned(), 0);
        self.keep(2 * name.len() + ENTRY);
        self.memo.roots.insert(name.into(), path);
        path
    }

    /// A new path of text `text`, whose last part's name starts at `name`.
    fn part(&mut self, text: String, name: usize) -> u32 {
        self.keep(text.len() + size_of::<Part>());
        let path = self.memo.paths.len() as u32;
        self.memo.paths.push(Part {
            text,
            name,
            children: HashMap::new(),
            elements: None,
            matched: None,
        });
        path
    }

    /// The path of `path`'s part `name`: a field, a variant, or an asset a value names.
    pub(super) fn child(&mut self, path: u32, name: &str) -> u32 {
        let part = &self.memo.paths[path as usize];
        if let Some(&child) = part.children.get(name) {
            return child;
        }
        let (text, at) = (format!("{}.{name}", part.text), part.text.len() + 1);
        let child = self.part(text, at);
        self.keep(name.len() + ENTRY);
        let part = &mut self.memo.paths[path as usize];
        part.children.insert(name.into(), child);
        child
    }

    /// The path of the elements of `path`, a list or array.
    pub(super) fn elements(&mut self, path: u32) -> u32 {
        let part = &self.memo.paths[path as usize];
        if let Some(elements) = part.elements {
            return elements;
        }
        let text = format!("{}[..]", part.text);
        let elements = self.part(text, 0);
        self.memo.paths[path as usize].elements = Some(elements);
        elements
    }

    /// Notes `note` of the part at `path` once more.
    pub(super) fn note_at(&mut self, world: &World, path: u32, note: Note) {
        if let Some(buf) = &mut self.recording {
            buf.push((path, note));
            return;
        }
        if let Some(at) = self.note_place(world, path, note) {
            self.counts[at] += 1;
        }
    }

    /// The place among the counts of `note` of the part at `path`, which is formatted only the
    /// first time ([`place_of`](Self::place_of)).
    fn note_place(&mut self, world: &World, path: u32, note: Note) -> Option<usize> {
        let key = (path, note);
        if let Some(&at) = self.memo.notes.get(&key) {
            return at;
        }
        let text = self.note_text(world, key.0, &key.1);
        let at = self.place_of(text);
        let said = match &key.1 {
            Note::Failed(Why::Said(why), _) => why.len(),
            _ => 0,
        };
        self.keep(size_of::<((u32, Note), Option<usize>)>() + said + ENTRY);
        self.memo.notes.insert(key, at);
        at
    }

    /// The text of `note` of the part at `path`.
    fn note_text(&self, world: &World, path: u32, note: &Note) -> String {
        let at = &self.memo.paths[path as usize].text;
        match note {
            Note::Added => format!("`{at}`: added, at its default"),
            Note::Dropped => {
                format!("`{at}`: dropped, since its type no longer has a field of that name")
            }
            Note::Order => format!("`{at}`: its fields are in another order, matched by name"),
            Note::Normalized => format!("`{at}`: it wasn't a unit quaternion, so it's normalized"),
            Note::Converted(kind, to) => format!("`{at}`: its `{kind}` taken as {to}"),
            Note::Elements(given, len) => format!(
                "`{at}`: it had {given} elements where its type holds {len}, matched by their \
                 places"
            ),
            Note::Failed(why, then) => {
                format!("`{at}`: {}, so {}", self.said(world, why), then.said())
            }
        }
    }

    /// Why a value gave none, as a note says it.
    pub(super) fn said(&self, world: &World, why: &Why) -> String {
        let name = |path: u32| {
            let part = &self.memo.paths[path as usize];
            &part.text[part.name..]
        };
        match why {
            Why::Over => OVER.to_owned(),
            Why::Unheld => "it's no longer a number its type holds".to_owned(),
            Why::NoRotation => "it isn't a rotation, which a unit quaternion is".to_owned(),
            Why::NotStruct => "it's no longer a struct".to_owned(),
            Why::NotEnum => "it's no longer an enum".to_owned(),
            Why::Kind(kind) => format!("its `{kind}` is no longer of its type's kind"),
            &Why::NoVariant(path) => {
                format!("its type no longer has a variant `{}`", name(path))
            }
            &Why::NoAsset(kind, path) => world.assets().not_found(kind, name(path)),
            Why::Said(why) => why.to_string(),
        }
    }

    /// The cached field-matching plan at `path` if it was built for `fields`.
    pub(super) fn cached_plan(&self, path: u32, fields: &[Field]) -> Option<Arc<MatchedPlan>> {
        let of = (fields.as_ptr().addr(), fields.len());
        let matched = self.memo.paths[path as usize].matched.as_ref()?;
        (matched.plan.of == of).then(|| Arc::clone(&matched.plan))
    }

    /// Bumps the note counts recorded in `plan`.
    pub(super) fn bump_plan(&mut self, plan: &MatchedPlan) {
        for &at in &plan.notes {
            self.counts[at] += 1;
        }
    }

    /// Matches the field names `given` of a struct value at `path` to its type's `fields` by name,
    /// noting fields added, dropped, or given in another order, and returns the cached plan.
    pub(super) fn match_names(
        &mut self,
        world: &World,
        fields: &[Field],
        given: &[&str],
        path: u32,
    ) -> Arc<MatchedPlan> {
        if let Some(plan) = self.cached_plan(path, fields)
            && plan.given.len() == given.len()
            && plan.given.iter().zip(given).all(|(a, b)| &**a == *b)
        {
            self.bump_plan(&plan);
            return plan;
        }
        let plan = self.match_anew(world, fields, given, path);
        self.bump_plan(&plan);
        plan
    }

    /// [`match_names`](Self::match_names)'s match, made anew.
    ///
    /// A value given under a field's [alias](Field::aliases) is the field's, unless the field's
    /// own name is given too. Then the alias's value is dropped.
    fn match_anew(
        &mut self,
        world: &World,
        fields: &[Field],
        given: &[&str],
        path: u32,
    ) -> Arc<MatchedPlan> {
        let types = world.components.types();
        let aliased = (fields.iter().enumerate())
            .flat_map(|(at, field)| field.aliases.iter().map(move |&alias| (alias, (at, true))));
        let named = (fields.iter().enumerate()).map(|(at, field)| (&*field.name, (at, false)));
        let by_name: HashMap<&str, (usize, bool)> = aliased.chain(named).collect();
        let mut slots = vec![None; fields.len()];
        let mut actions = vec![None; given.len()];
        let (mut theirs, mut dropped) = (Vec::new(), Vec::new());
        let mut used_alias = false;
        for (place, &name) in given.iter().enumerate() {
            match by_name.get(name) {
                Some(&(at, true)) if given.contains(&&*fields[at].name) => {
                    used_alias = true;
                    dropped.push(place);
                }
                Some(&(at, is_alias)) => {
                    used_alias |= is_alias;
                    if slots[at].is_none() {
                        slots[at] = Some(place);
                        actions[place] = Some(at);
                    }
                    theirs.push(at);
                }
                None => dropped.push(place),
            }
        }
        let paths: Vec<u32> = (fields.iter())
            .map(|field| self.child(path, &field.name))
            .collect();
        let mut notes = Vec::new();
        let mut missing = Vec::new();
        for (at, field) in fields.iter().enumerate() {
            if slots[at].is_none() && !field.ty.is_opaque(types) {
                missing.push(at);
                notes.extend(self.note_place(world, paths[at], Note::Added));
            }
        }
        for place in dropped {
            let child = self.child(path, given[place]);
            notes.extend(self.note_place(world, child, Note::Dropped));
        }
        let in_order = given.len() == fields.len()
            && (given.iter().zip(fields)).all(|(&name, field)| name == field.name);
        let ours = (0..fields.len()).filter(|&at| slots[at].is_some());
        if !in_order && !theirs.iter().copied().eq(ours) {
            notes.extend(self.note_place(world, path, Note::Order));
        }
        let given: Vec<Box<str>> = given.iter().map(|&name| name.into()).collect();
        let names: usize = given
            .iter()
            .map(|name| name.len() + size_of::<Box<str>>())
            .sum();
        let room = size_of::<Option<usize>>() * actions.len()
            + size_of::<usize>() * (missing.len() + notes.len())
            + size_of::<u32>() * paths.len();
        let bytes = self.keep(names + room + size_of::<MatchedPlan>() + size_of::<Matched>());
        let plan = Arc::new(MatchedPlan {
            of: (fields.as_ptr().addr(), fields.len()),
            given,
            actions,
            missing,
            paths,
            notes,
            used_alias,
        });
        let matched = Matched {
            plan: Arc::clone(&plan),
            bytes,
        };
        if let Some(last) = self.memo.paths[path as usize].matched.replace(matched) {
            self.budget.give_back(last.bytes);
            self.memo.charged -= last.bytes;
        }
        plan
    }
}

/// `change` within [`MOST_NOTE`] bytes: its start and end around an ellipsis, cut at characters.
fn shortened(change: String) -> String {
    if change.len() <= MOST_NOTE {
        return change;
    }
    let head = change.floor_char_boundary(MOST_NOTE / 2);
    let tail = change.ceil_char_boundary(change.len() - MOST_NOTE / 4);
    format!("{}…{}", &change[..head], &change[tail..])
}

/// The bytes a load builds for each slot: its `Meta`, ID and place among the free or vacant slots,
/// and the marks and walk that check it.
const SLOT: usize = size_of::<Meta>()
    + size_of::<Option<EntityId>>()
    + 2 * size_of::<u32>()
    + 2
    + size_of::<Entity>();

/// The bytes the world's index of IDs takes for each row, with room to grow.
const BY_ID: usize = 3 * (size_of::<(EntityId, Entity)>() + 1);

/// The bytes a table takes beside its rows, and for each of its columns.
const TABLE: usize = 512;
const TABLE_COLUMN: usize = 256;

/// The bytes a row takes in its table beside its values: its entity, its ticks and its hash's
/// state, pre-reserved to exact table length.
const ROW: usize = size_of::<Entity>() + 4 * size_of::<u64>();

/// The bytes each of a row's values takes beside its room: its tick and its hash's term, and a
/// place among the opaque state left out.
const COLUMN: usize = 2 * size_of::<u64>() + size_of::<(Entity, ComponentId, &'static str)>();

/// A world as a load reads it from text or bytes, before it's built ([`World::build_world`]).
pub(super) struct Read<'t> {
    pub(super) stream: u64,
    pub(super) slots: usize,
    /// Each slot's generation other than the least, with where it was given.
    pub(super) generations: Vec<(usize, u32, NonZeroU32)>,
    pub(super) free: Vec<(usize, u32)>,
    pub(super) vacant: Vec<(usize, u32)>,
    pub(super) tables: Vec<ReadTable<'t>>,
    /// Each parent's ID and its children's, in order.
    pub(super) children: Vec<(usize, EntityId, Vec<EntityId>)>,
    /// Each saved resource's name and text.
    pub(super) resources: Vec<(usize, &'t str, &'t str)>,
    /// What a place in the read is counted in, for errors: `line` or `byte`.
    pub(super) unit: &'static str,
    /// The types bytes describe their values by; empty for text.
    pub(super) schema: Schema,
}

pub(super) struct ReadTable<'t> {
    pub(super) line: usize,
    pub(super) types: Vec<&'t str>,
    pub(super) rows: Vec<ReadRow<'t>>,
    /// Opaque state lines `(row_index, column, text)` in row order, kept once per table so rows
    /// without opaque components pay zero per-row `Vec` overhead.
    pub(super) opaque: Vec<(u32, usize, &'t str)>,
    /// Its rows column by column, if read from bytes.
    pub(super) packed: Option<Columns<'t>>,
}

impl ReadTable<'_> {
    /// Each row's place in the read, slot and ID.
    fn entries(&self) -> impl Iterator<Item = (usize, u32, EntityId)> + '_ {
        let rows = self.rows.iter().map(|row| (row.line, row.slot, row.id));
        let packed = self.packed.iter().flat_map(|packed| {
            let entries = packed.slots.iter().zip(&packed.ids);
            entries.map(|(&slot, &id)| (self.line, slot, id))
        });
        rows.chain(packed)
    }

    fn len(&self) -> usize {
        self.rows.len() + self.packed.as_ref().map_or(0, |packed| packed.slots.len())
    }
}

/// How a snapshot's asset handles match the run's.
#[derive(Clone, Copy)]
pub enum Opaque<'a> {
    /// All saved handles still name the same assets.
    Keep,
    /// No opaque state can be trusted to name the same assets.
    Omit,
    /// Only game draws with matching meshes and shaders can come back.
    Draws(&'a (dyn Fn(MeshDraw) -> Option<MeshDraw> + Sync)),
}

impl From<bool> for Opaque<'_> {
    fn from(same: bool) -> Self {
        if same { Self::Keep } else { Self::Omit }
    }
}

impl Opaque<'_> {
    pub(super) fn keeps(self, world: &World, id: ComponentId) -> bool {
        match self {
            Self::Keep => true,
            Self::Omit => false,
            Self::Draws(_) => world.component::<MeshDraw>() == Some(id),
        }
    }

    /// Appends a kept value in place so a remapped draw keeps its table and row in the hash.
    /// Returns false when its assets no longer match.
    pub(super) fn push(self, column: &mut dyn AnyColumn, state: &str) -> Result<bool> {
        match self {
            Self::Keep => column.push_opaque(state)?,
            Self::Omit => return Ok(false),
            Self::Draws(remap) => {
                let Some(draw) = remap(MeshDraw::load_opaque(state)?) else {
                    return Ok(false);
                };
                column.vec_mut::<MeshDraw>().push(draw);
            }
        }
        Ok(true)
    }
}

/// What a load's rows changed to match the types, the opaque state they left out, and how they're
/// built.
pub(super) struct Built<'c, 't> {
    pub(super) changes: &'c mut Changes,
    pub(super) unnamed: &'c mut Vec<(Entity, ComponentId, &'t str)>,
    /// Whether what's opaque comes back ([`World::load_whole_within`]).
    pub(super) opaque: Opaque<'c>,
    pub(super) budget: &'c Budget,
}

/// A row of text as a load reads it (`40` bytes on 64-bit).
pub(super) struct ReadRow<'t> {
    /// Its line number in the snapshot text.
    pub(super) line: usize,
    pub(super) id: EntityId,
    /// Its values in table order, as a list's text, streamed as the row is built.
    pub(super) values: &'t str,
    pub(super) slot: u32,
    /// The column of its line where `values` starts, for errors.
    pub(super) from: u32,
}

impl World {
    /// Writes the world whole, as the module says.
    ///
    /// Fails like [`Saved::save`](super::Saved::save), and with:
    ///
    /// - `snapshot.bad_name`: a component's or saved resource's type name isn't a word, so its line
    ///   wouldn't read back.
    /// - `snapshot.too_deep`: a value nests deeper than a scene's limit, so no load would read it.
    /// - `snapshot.line_break`: opaque state or a resource's text breaks its line.
    #[doc(hidden)]
    pub fn save_whole(&self, out: &mut String) -> Result<()> {
        self.save_seen(out, None, false)
    }

    /// Like [`save_whole`](Self::save_whole), but only what `seen` sees: a server's client's state.
    ///
    /// Hidden entities' slots are written retired at the highest generation. So a load spawns
    /// nothing there, and later spawns take the same slots as here. In a world with cells, `seen`'s
    /// cell state replaces the world's. `None` sees everything. If `sent`, the world goes to
    /// another run, and its resources are written as such a run reads them
    /// ([`Saved::save_sent`](super::Saved::save_sent)).
    ///
    /// Fails like `save_whole`.
    #[doc(hidden)]
    pub fn save_seen(&self, out: &mut String, seen: Option<&Seen>, sent: bool) -> Result<()> {
        use std::fmt::Write as _;

        let _zone = gg_core::zone!();
        let hidden = seen.map_or(&[][..], |seen| &seen.hidden[..]);
        self.save_head(out, hidden);
        for table in 0..self.tables.len() {
            self.save_table(out, table, hidden)?;
        }
        self.save_children(out, hidden);
        for (name, text) in self.save_resources(seen, sent)? {
            writeln!(out, "resource {name} {text}").expect("a string takes any text");
        }
        Ok(())
    }

    /// Writes [`save_seen`](Self::save_seen)'s lines before the tables.
    ///
    /// They are the stream, slots, generations, and free and vacant slots. The entities `hidden`
    /// marks are hidden like [`Seen`]'s.
    #[doc(hidden)]
    pub fn save_head(&self, out: &mut String, hidden: &[bool]) {
        use std::fmt::Write as _;

        let text = "a string takes any text";
        writeln!(out, "stream {:016x}", self.stream.state()).expect(text);
        writeln!(out, "slots {}", self.meta.len()).expect(text);
        for (index, meta) in self.meta.iter().enumerate() {
            if hidden.get(index) == Some(&true) {
                writeln!(out, "generation {index} {}", NonZeroU32::MAX).expect(text);
            } else if meta.generation != NonZeroU32::MIN {
                writeln!(out, "generation {index} {}", meta.generation).expect(text);
            }
        }
        out.push_str("free");
        for index in &self.free {
            write!(out, " {index}").expect(text);
        }
        out.push('\n');
        let mut vacant: Vec<bool> = (self.meta.iter().enumerate())
            .map(|(index, meta)| meta.location.is_none() || hidden.get(index) == Some(&true))
            .collect();
        for &index in &self.free {
            vacant[index as usize] = false;
        }
        out.push_str("vacant");
        for (index, _) in vacant.iter().enumerate().filter(|&(_, &vacant)| vacant) {
            write!(out, " {index}").expect(text);
        }
        out.push('\n');
    }

    /// Writes table `table`: its `table` line and rows, each followed by its `opaque` lines,
    /// skipping entities `hidden` marks.
    ///
    /// Fails like `save_seen` for names and values.
    #[doc(hidden)]
    pub fn save_table(&self, out: &mut String, table: usize, hidden: &[bool]) -> Result<()> {
        use std::fmt::Write as _;

        use crate::reflect::text;

        let text = "a string takes any text";
        let id = |entity: Entity| self.id(entity).expect("a row's entity is alive");
        let table = &self.tables[table];
        out.push_str("table");
        for &component in table.components() {
            let name = self.components.name(component);
            one_word(name)?;
            write!(out, " {name}").expect(text);
        }
        out.push('\n');
        for (row, &entity) in table.entities().iter().enumerate() {
            if super::hash::hidden(hidden, entity) {
                continue;
            }
            write!(out, "row {} {} ", entity.index, id(entity)).expect(text);
            let values: Vec<Value> = (table.columns().iter())
                .map(|column| column.value(row))
                .collect();
            let name = |at: usize| self.components.name(table.components()[at]);
            if let Some(at) = values.iter().position(|value| depth(value) > MAX_DEPTH) {
                let error = Error::new(
                    codes::SNAPSHOT_TOO_DEEP,
                    format!(
                        "entity {}'s `{}` is more than {MAX_DEPTH} levels deep, the most a \
                         snapshot nests, as a scene does",
                        id(entity),
                        name(at)
                    ),
                );
                let about = About::default()
                    .entity(id(entity).get())
                    .component(name(at));
                return Err(error.with_about(about));
            }
            text::write(out, &Value::List(values), self);
            out.push('\n');
            for (at, column) in table.columns().iter().enumerate() {
                if let Some(opaque) = column.opaque(row) {
                    let what = format!("entity {}'s `{}`", id(entity), name(at));
                    one_line(&opaque, &what)?;
                    writeln!(out, "opaque {at} {opaque}").expect(text);
                }
            }
        }
        Ok(())
    }

    /// Writes [`save_seen`](Self::save_seen)'s `children` lines: each parent's, in table and row
    /// order, skipping entities `hidden` marks.
    #[doc(hidden)]
    pub fn save_children(&self, out: &mut String, hidden: &[bool]) {
        use std::fmt::Write as _;

        let text = "a string takes any text";
        let id = |entity: Entity| self.id(entity).expect("a row's entity is alive");
        // A view hides an entity with its subtree, so a shown parent has all its children shown.
        for table in &self.tables {
            let shown = |&&entity: &&Entity| !super::hash::hidden(hidden, entity);
            for &entity in table.entities().iter().filter(shown) {
                let mut children = self.children(entity).expect("a row's entity is alive");
                let Some(first) = children.next() else {
                    continue;
                };
                write!(out, "children {} {}", id(entity), id(first)).expect(text);
                for child in children {
                    write!(out, " {}", id(child)).expect(text);
                }
                out.push('\n');
            }
        }
    }

    /// The text of each self-saving resource, by name, for [`save_seen`](Self::save_seen)'s
    /// `resource` lines.
    ///
    /// They come in the order their types first came. Each shows what `seen` sees
    /// ([`Saved::save_seen`](super::Saved::save_seen)), with cells' state replacing the world's.
    /// If `sent`, each is written for another run
    /// ([`Saved::save_sent`](super::Saved::save_sent)).
    ///
    /// Fails like a resource's `save_seen`, and with:
    ///
    /// - `snapshot.bad_name` for a name that isn't a word;
    /// - `snapshot.line_break` for text with a line break.
    #[doc(hidden)]
    pub fn save_resources(
        &self,
        seen: Option<&Seen>,
        sent: bool,
    ) -> Result<Vec<(&'static str, String)>> {
        self.resources.save(self, seen, sent)
    }

    /// Replaces this world's entities, resources and ID stream with the world `lines` give.
    ///
    /// Each line comes with its file line number, as [`save_whole`](Self::save_whole) wrote them.
    /// The world keeps its component types and assets. Returns what the load changed to match the
    /// types as they are, so the world may differ from what was saved.
    ///
    /// A component whose type changed is matched by field and variant names:
    ///
    /// - A field the type lacks is dropped. A field the value lacks takes its default.
    /// - A number of another kind is taken where it's exactly a number of the field's kind.
    /// - A texture is found by name or file path, and an entity by ID.
    /// - A component whose value can't be given, or whose type is gone, is left out. Its entity
    ///   goes on without it.
    ///
    /// Opaque components come back if the saved asset indices still match. A local restore can
    /// also remap game draws to the run's assets. Model nodes without draws take their parts'
    /// draws again, unwarned (`Changes::redrawn`).
    ///
    /// A resource is made by the [`Saved`](super::Saved) type of its name,
    /// and left out if there's none. A held resource whose type the file lacks stays as the layers
    /// made it.
    ///
    /// Rows are built as read, so only one row's values are held as trees at once. The load charges
    /// `budget` before each allocation that grows with the lines, as a world from another run
    /// loads ([`Budget`]). The run's own worlds load unbounded. The charges include what a loader
    /// takes for a resource's text ([`Saved::GROWTH`](super::Saved::GROWTH)) or an opaque state's
    /// (`OPAQUE_LOAD`), before it reads.
    ///
    /// A world from another run, loaded within a bounded budget, reads each resource as another run
    /// writes it ([`Saved::load_sent`](super::Saved::load_sent)). What nothing could check of it,
    /// such as its physics, is made again from its components, charged before each part is made
    /// ([`Hooks::rebuild`](super::Hooks::rebuild)).
    ///
    /// Fails, changing nothing, with:
    ///
    /// - `snapshot.syntax` for a line that isn't one;
    /// - `snapshot.bad` for lines that don't make a world: a slot count other than the slots
    ///   named, a slot past the count or given twice, an ID given twice, a row of more or fewer
    ///   values than its table's types, a child with two parents, a parent its child doesn't name,
    ///   or an entity among its own ancestors;
    /// - `snapshot.too_large` past the budget, or past what it may build and drop on the way,
    ///   naming the line where the load passed it.
    #[doc(hidden)]
    pub fn load_whole_within<'t, 'a>(
        &mut self,
        lines: impl IntoIterator<Item = (usize, &'t str)>,
        opaque: impl Into<Opaque<'a>>,
        budget: &Budget,
    ) -> Result<Changes> {
        self.load_whole_with(lines, opaque.into(), false, budget)
    }

    /// Like [`load_whole_within`](Self::load_whole_within), but keeps slots named `vacant` out of
    /// the free list instead of freeing them.
    ///
    /// A server's client loads states this way so predicted spawns take the same slots as the
    /// server while the server holds log-vacant slots for undo.
    #[doc(hidden)]
    pub fn load_whole_keeping_vacant_within<'t>(
        &mut self,
        lines: impl IntoIterator<Item = (usize, &'t str)>,
        opaque: bool,
        budget: &Budget,
    ) -> Result<Changes> {
        self.load_whole_with(lines, opaque.into(), true, budget)
    }

    fn load_whole_with<'t>(
        &mut self,
        lines: impl IntoIterator<Item = (usize, &'t str)>,
        opaque: Opaque<'_>,
        keep_vacant: bool,
        budget: &Budget,
    ) -> Result<Changes> {
        let _zone = gg_core::zone!();
        let bad = |line: usize, what: String| {
            Error::new(codes::SNAPSHOT_BAD, format!("line {line}: {what}"))
        };
        let syntax = |line: usize, what: &str| {
            Error::new(codes::SNAPSHOT_SYNTAX, format!("line {line}: {what}"))
        };
        let (mut stream, mut slots) = (None, None);
        let mut generations = Vec::new();
        let mut free = Vec::new();
        let mut vacant = Vec::new();
        let mut tables: Vec<ReadTable<'t>> = Vec::new();
        let mut children = Vec::new();
        let mut resources = Vec::new();
        let mut tally = Tally::new(budget, "line");
        // The lines' bytes with their line breaks: the load may build and drop a multiple of them.
        let mut length = 0;
        for (line, text) in lines {
            tally.at(line);
            length += text.len() + 1;
            let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
            let number = |text: &str| {
                text.parse::<u32>()
                    .map_err(|_| syntax(line, "not a number"))
            };
            let id = |text: &str| {
                text.parse::<EntityId>()
                    .map_err(|error| bad(line, format!("{error:#}")))
            };
            match word {
                "stream" => {
                    let state = u64::from_str_radix(rest, 16);
                    stream = Some(state.map_err(|_| syntax(line, "not 16 hex digits"))?);
                }
                "slots" => slots = Some(number(rest)? as usize),
                "generation" => {
                    let (index, generation) = rest
                        .split_once(' ')
                        .ok_or_else(|| syntax(line, "not a slot and its generation"))?;
                    let generation = NonZeroU32::new(number(generation)?);
                    let generation = generation.ok_or_else(|| syntax(line, "generation 0"))?;
                    tally.push(&mut generations, (line, number(index)?, generation))?;
                }
                "free" => {
                    for index in rest.split_whitespace() {
                        tally.push(&mut free, (line, number(index)?))?;
                    }
                }
                "vacant" => {
                    for index in rest.split_whitespace() {
                        tally.push(&mut vacant, (line, number(index)?))?;
                    }
                }
                "table" => {
                    let mut types = Vec::new();
                    for name in rest.split_whitespace() {
                        tally.push(&mut types, name)?;
                    }
                    let table = ReadTable {
                        line,
                        types,
                        rows: Vec::new(),
                        opaque: Vec::new(),
                        packed: None,
                    };
                    tally.push(&mut tables, table)?;
                }
                "row" => {
                    let mut parts = rest.splitn(3, ' ');
                    let (Some(slot), Some(entity), Some(values)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        return Err(syntax(line, "not a slot, an ID and values"));
                    };
                    let table = tables
                        .last_mut()
                        .ok_or_else(|| syntax(line, "a row before a table"))?;
                    let row = ReadRow {
                        line,
                        id: id(entity)?,
                        values,
                        slot: number(slot)?,
                        from: u32::try_from(text.len() - values.len() + 1).unwrap_or(u32::MAX),
                    };
                    tally.push(&mut table.rows, row)?;
                }
                "opaque" => {
                    let (at, state) = rest
                        .split_once(' ')
                        .ok_or_else(|| syntax(line, "not a column and its state"))?;
                    let table = tables
                        .last_mut()
                        .filter(|table| !table.rows.is_empty())
                        .ok_or_else(|| syntax(line, "opaque state before a row"))?;
                    let row_idx = (table.rows.len() - 1) as u32;
                    tally.push(&mut table.opaque, (row_idx, number(at)? as usize, state))?;
                }
                "children" => {
                    let mut ids = rest.split_whitespace();
                    let parent = id(ids.next().ok_or_else(|| syntax(line, "no parent"))?)?;
                    let mut kids = Vec::new();
                    for kid in ids {
                        tally.push(&mut kids, id(kid)?)?;
                    }
                    tally.push(&mut children, (line, parent, kids))?;
                }
                "resource" => {
                    let (name, state) = rest
                        .split_once(' ')
                        .ok_or_else(|| syntax(line, "not a name and its state"))?;
                    tally.push(&mut resources, (line, name, state))?;
                }
                _ => return Err(syntax(line, &format!("`{word}` isn't a line of a world's"))),
            }
        }
        let (Some(stream), Some(slots)) = (stream, slots) else {
            return Err(Error::new(
                codes::SNAPSHOT_BAD,
                "it has no `stream` or no `slots`",
            ));
        };
        budget.read(length);
        let read = Read {
            stream,
            slots,
            generations,
            free,
            vacant,
            tables,
            children,
            resources,
            unit: "line",
            schema: Schema::default(),
        };
        drop(tally);
        self.build_world_with(read, opaque, keep_vacant, budget)
    }

    /// [`load_whole_within`](Self::load_whole_within) unbounded, as tests and probes load.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub fn load_whole<'t>(
        &mut self,
        lines: impl IntoIterator<Item = (usize, &'t str)>,
        opaque: bool,
    ) -> Result<Changes> {
        self.load_whole_within(lines, opaque, &Budget::default())
    }

    /// Replaces this world's entities, resources and ID stream with the world `read` gives, like
    /// [`load_whole_within`](Self::load_whole_within).
    ///
    /// It checks the slots and IDs before it builds a row. It charges `budget` before each slot,
    /// table and row is made, and for what each row's values build.
    ///
    /// Fails, changing nothing, like `load_whole_within`.
    pub(super) fn build_world(
        &mut self,
        read: Read<'_>,
        opaque: Opaque<'_>,
        budget: &Budget,
    ) -> Result<Changes> {
        self.build_world_with(read, opaque, false, budget)
    }

    pub(super) fn build_world_with(
        &mut self,
        read: Read<'_>,
        opaque: Opaque<'_>,
        keep_vacant: bool,
        budget: &Budget,
    ) -> Result<Changes> {
        let Read {
            stream,
            slots,
            generations,
            free,
            vacant,
            tables,
            children,
            resources,
            unit,
            schema,
        } = read;
        let bad = |line: usize, what: String| {
            Error::new(codes::SNAPSHOT_BAD, format!("{unit} {line}: {what}"))
        };
        // Checks that the slots are as many as the lines name, before any slot is made.
        let rows: usize = tables.iter().map(ReadTable::len).sum();
        let named = free.len() + vacant.len() + rows;
        if named != slots {
            return Err(Error::new(
                codes::SNAPSHOT_BAD,
                format!("it has {slots} slots, but names {named}: each is free, vacant or a row's"),
            ));
        }
        let mut tally = Tally::new(budget, unit);
        let ids = rows.saturating_mul(BY_ID);
        tally.keep(slots.saturating_mul(SLOT).saturating_add(ids))?;
        let mut world = World {
            meta: vec![
                Meta {
                    generation: NonZeroU32::MIN,
                    location: None,
                    links: Links::NONE,
                };
                slots
            ],
            free: Vec::new(),
            entity_ids: vec![None; slots],
            resets: Vec::new(),
            reset_count: 0,
            by_id: HashMap::default(),
            id_room: 0,
            kept: HashMap::default(),
            stream: IdStream::new(stream),
            serial: next_serial(),
            version: 0,
            change_tick: self.change_tick.clone(),
            lives: self.lives,
            slot_lived: Vec::new(),
            life_runs: Vec::new(),
            life_tick: self.change_tick.now(),
            hashes: Mutex::default(),
            ticks_begun: self.ticks_begun,
            tables: Vec::new(),
            by_signature: HashMap::default(),
            by_component: Vec::new(),
            non_empty: TableBits::default(),
            total_table_columns: 0,
            tables_shape: 0,
            room_tables: TableBits::default(),
            table_room_bytes: 0,
            hashed_room_bytes: AtomicU64::new(0),
            rows_per_component: Vec::new(),
            component_writes: Vec::new(),
            author_releases: 0,
            query_cache: RwLock::default(),
            components: self.components.clone(),
            scratch: Vec::new(),
            lists: Vec::new(),
            deferred: Deferred::default(),
            resources: self.resources.emptied(),
            assets: self.assets.clone(),
            templates: Arc::clone(&self.templates),
        };
        let slot = |line: usize, index: u32| {
            ((index as usize) < slots)
                .then_some(index)
                .ok_or_else(|| bad(line, format!("slot {index} is past the {slots} slots")))
        };
        for (line, index, generation) in generations {
            world.meta[slot(line, index)? as usize].generation = generation;
        }
        // Each slot is at most one of free, vacant or a row's. The counts match, so each slot is
        // exactly one.
        let mut taken = vec![false; slots];
        for (line, index) in free {
            let index = slot(line, index)?;
            if std::mem::replace(&mut taken[index as usize], true) {
                return Err(bad(line, format!("slot {index} is given twice")));
            }
            world.free.push(index);
        }
        let mut vacant: Vec<u32> = (vacant.into_iter())
            .map(|(line, index)| {
                let index = slot(line, index)?;
                if std::mem::replace(&mut taken[index as usize], true) {
                    return Err(bad(line, format!("slot {index} is given twice")));
                }
                Ok(index)
            })
            .collect::<Result<_>>()?;
        world.by_id.reserve(rows);
        for (line, index, id) in tables.iter().flat_map(ReadTable::entries) {
            let index = slot(line, index)?;
            if std::mem::replace(&mut taken[index as usize], true) {
                return Err(bad(line, format!("slot {index} is given twice")));
            }
            let entity = Entity {
                index,
                generation: world.meta[index as usize].generation,
            };
            world.entity_ids[index as usize] = Some(id);
            if world.find_by_id(id, entity).is_some() {
                return Err(bad(line, format!("entity {id} is given twice")));
            }
        }
        // Makes each table in place, empty ones too, so tables made later (of rows that lost a
        // component) come after.
        let mut changes = Changes::within(budget, unit);
        // Opaque state left out, because its indices would name other assets, or its bytes would
        // be misread.
        let mut unnamed: Vec<(Entity, ComponentId, &str)> = Vec::new();
        let mut mapped = Vec::with_capacity(tables.len());
        for table in &tables {
            tally.at(table.line);
            let columns = table.types.len().saturating_mul(TABLE_COLUMN);
            tally.keep(TABLE.saturating_add(columns))?;
            let ids: Vec<Option<ComponentId>> = (table.types.iter())
                .map(|&name| world.components.named(name))
                .collect();
            let mut signature: Vec<ComponentId> = ids.iter().flatten().copied().collect();
            signature.sort_unstable();
            if signature.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(bad(table.line, "a table has a type twice".to_owned()));
            }
            let into = world.table(&signature);
            mapped.push((ids, into));
        }
        let mut built = Built {
            changes: &mut changes,
            unnamed: &mut unnamed,
            opaque,
            budget,
        };
        for (table, (ids, into)) in tables.iter().zip(&mapped) {
            // What its rows take in their table before any is placed: their values' room in their
            // chunks too, and room for narrower fallback tables' vectors to double.
            tally.at(table.line);
            let columns = ids.iter().flatten();
            let room: usize = columns
                .map(|&id| COLUMN + 3 * world.components.room(id))
                .sum();
            tally.keep(table.len().saturating_mul(room + ROW))?;
            // A column no type has the name of is left out of every row: noted once, with their
            // count, so the notes take a column's work and not a row's.
            built.changes.at(table.line);
            let unknown = (table.types.iter().zip(ids)).filter(|(_, id)| id.is_none());
            for (name, _) in unknown {
                let note = format!("`{name}`: left out, since no type has its name");
                built.changes.note_times(note, table.len() as u64);
            }
            if !table.rows.is_empty() {
                world.build_text_table(table, ids, *into, &mut built, &mut tally)?;
            }
            if let Some(packed) = &table.packed {
                world.build_packed(table, ids, *into, packed, &schema, &mut built)?;
            }
            built.changes.forget();
        }
        for (line, parent, kids) in children {
            let found = |world: &World, id: EntityId| {
                (world.entity(id)).ok_or_else(|| bad(line, format!("there's no entity {id}")))
            };
            let parent = found(&world, parent)?;
            for kid in kids {
                let child = found(&world, kid)?;
                if world.get::<Parent>(child).map(|up| up.0) != Some(parent) {
                    let says = format!("entity {kid}'s parent isn't the one its line gives");
                    return Err(bad(line, says));
                }
                if world.parent(child)?.is_some() {
                    return Err(bad(line, format!("entity {kid} is given two parents")));
                }
                world.append(parent.index, child.index);
            }
        }
        // Only rows with a `Parent` have a parent, so only their tables are looked through.
        let parented = world.components.get(TypeId::of::<Parent>());
        let parented =
            |table: &&super::table::Table| parented.is_some_and(|id| table.position(id).is_some());
        for table in world.tables.iter().filter(parented) {
            for &entity in table.entities() {
                let parent = world.get::<Parent>(entity).map(|up| up.0);
                if parent.is_some() && world.parent(entity)? != parent {
                    let id = world.id(entity).expect("alive");
                    let says = format!("entity {id} has a parent, but no line gives it as a child");
                    return Err(Error::new(codes::SNAPSHOT_BAD, says));
                }
            }
        }
        // Each entity's parents must end at one without a parent within `MAX_HIERARCHY_DEPTH`,
        // or a walk up would never end or exceed the hierarchy bound.
        const UNSEEN: u32 = u32::MAX;
        const WALKED: u32 = u32::MAX - 1;
        let (mut depths, mut walk) = (vec![UNSEEN; slots], Vec::new());
        let tables = world.tables.iter().filter(parented);
        for &entity in tables.flat_map(|table| table.entities()) {
            let mut at = Some(entity);
            while let Some(up) = at
                && depths[up.slot()] == UNSEEN
            {
                depths[up.slot()] = WALKED;
                walk.push(up);
                at = world.parent(up)?;
            }
            if let Some(up) = at
                && depths[up.slot()] == WALKED
            {
                let id = world.id(up).expect("alive");
                let says = format!("entity {id} is among its own ancestors");
                return Err(Error::new(codes::SNAPSHOT_BAD, says));
            }
            let mut depth = match at {
                Some(up) => depths[up.slot()].saturating_add(1),
                None => 0,
            };
            for up in walk.drain(..).rev() {
                if depth > MAX_HIERARCHY_DEPTH {
                    let id = world.id(up).expect("alive");
                    let says = format!(
                        "entity {id}'s hierarchy is deeper than {MAX_HIERARCHY_DEPTH} levels"
                    );
                    return Err(Error::new(codes::SNAPSHOT_BAD, says));
                }
                depths[up.slot()] = depth;
                depth = depth.saturating_add(1);
            }
        }
        // Log-vacant slots are freed in order unless the caller keeps them vacant (a server's
        // client mirrors the server's free list). Retired slots stay retired either way.
        if !keep_vacant {
            vacant.sort_unstable();
            for index in vacant {
                world.free_slot(index);
            }
        }
        for (line, name, state) in resources {
            tally.at(line);
            changes.at(line);
            let Some(saved) = world.resources.saved(name) else {
                let why = "left out, since no resource saves under that name";
                changes.note(format!("resource `{name}`: {why}"));
                continue;
            };
            // What its load builds as it reads, and in the resource, before it reads. Transient
            // parse slack is given back once `kept_bytes` measures what the resource retained.
            let pre_charge = state.len().saturating_mul(saved.growth);
            tally.keep(pre_charge)?;
            let load = if budget.bounded() {
                saved.load_sent
            } else {
                saved.load
            };
            let loaded = load(state, &world);
            match loaded {
                Ok(resource) => {
                    if let Some(actual) = (saved.kept_bytes)(&*resource)
                        && actual < pre_charge
                    {
                        tally.release_kept(pre_charge - actual);
                        tally.built()?;
                    }
                    let tick = world.change_tick.now();
                    world.resources.restore(saved.type_id, resource, tick);
                }
                Err(error) => {
                    tally.release_kept(pre_charge);
                    tally.built()?;
                    let why = format!("line {line}: {error:#}, so it's left out");
                    changes.note(format!("resource `{name}`: {why}"));
                }
            }
        }
        // Nodes without a matching game draw take the current model's draw.
        if !matches!(opaque, Opaque::Keep) {
            world.redraw_nodes();
        }
        // Noted once for each type, with its count, so the notes take a type's work, not a row's.
        let mut left_out: BTreeMap<ComponentId, (&str, u64)> = BTreeMap::new();
        for (entity, id, name) in unnamed {
            if world.has(entity, id) {
                changes.redrawn += 1;
            } else {
                left_out.entry(id).or_insert((name, 0)).1 += 1;
            }
        }
        for (name, count) in left_out.into_values() {
            let note = format!(
                "`{name}`: the layers added other assets than the snapshot's run did, or in \
                 another order, so it's left out: its entities lack it until code adds it again, \
                 as `gg rebuild --fresh` does"
            );
            changes.note_times(note, count);
        }
        // Another run's world holds nothing the hooks' modules couldn't check, such as rapier's
        // state. They make it again from its components, within the budget. What this world warned
        // of isn't warned of again, so a client warns once, not at each state.
        if budget.bounded() {
            world.rebuild_loaded(budget, self)?;
        }
        // A note past the budget, or what the tally drops last, fails the load here. Nothing after
        // fails, so a refused load leaves this world whole, its resources and the types that save
        // them included.
        drop(tally);
        budget.check()?;
        world.resources.keep(std::mem::take(&mut self.resources));
        *self = world;
        Ok(changes)
    }

    /// Streams `table.rows` directly into pre-reserved `into` columns, moving a partial row to a
    /// narrower table only when a component is left out.
    fn build_text_table<'t>(
        &mut self,
        table: &ReadTable<'t>,
        ids: &[Option<ComponentId>],
        into: u32,
        built: &mut Built<'_, 't>,
        tally: &mut Tally<'_>,
    ) -> Result<()> {
        self.tables[into as usize].reserve_exact(table.rows.len());
        self.sync_table_room(into as usize);
        let registered = self.tables[into as usize].components().len();
        let types = self.components.types();
        let plans: Vec<Option<(ComponentId, usize, Type, bool)>> = ids
            .iter()
            .map(|id| {
                let id = (*id)?;
                let pos = self.tables[into as usize]
                    .position(id)
                    .expect("its table holds its type");
                let ty = self.components.ty(id);
                let is_opaque = ty.is_opaque(types);
                Some((id, pos, ty, is_opaque))
            })
            .collect();
        let mut scratch_cols: Vec<Option<Box<dyn AnyColumn>>> = plans
            .iter()
            .map(|plan| {
                plan.as_ref()
                    .map(|&(id, ..)| self.components.new_column(id))
            })
            .collect();
        let options = Options::default().with_recursion_limit(7 * (MAX_DEPTH as usize + 1) + 16);
        let mut pushed = vec![false; registered];
        let mut opaque_cursor = 0usize;
        for (row_idx, row) in table.rows.iter().enumerate() {
            let opaque_start = opaque_cursor;
            while let Some(&(at_row, _, _)) = table.opaque.get(opaque_cursor)
                && at_row as usize == row_idx
            {
                opaque_cursor += 1;
            }
            let row_opaque = &table.opaque[opaque_start..opaque_cursor];
            tally.at(row.line);
            built.changes.at(row.line);
            pushed.fill(false);
            let entity = Entity {
                index: row.slot,
                generation: self.meta[row.slot as usize].generation,
            };
            let syntax = |column: usize, what: &dyn fmt::Display| {
                let column = (row.from as usize) + column - 1;
                Error::new(
                    codes::SNAPSHOT_SYNTAX,
                    format!("line {}: column {column}: {what}", row.line),
                )
            };
            let mut deserializer = ron::Deserializer::from_str_with_options(row.values, &options)
                .map_err(|error| syntax(error.span.end.col, &error.code))?;
            if deserializer.extensions() != Extensions::empty() {
                return Err(syntax(1, &"a recording enables none of RON's extensions"));
            }
            let mut wrong_list = false;
            let mut actual_count = 0usize;
            let seed = TextRowSeed {
                world: self,
                table,
                into,
                plans: &plans,
                scratch_cols: &mut scratch_cols,
                row_opaque,
                entity,
                built,
                tally,
                pushed: &mut pushed,
                wrong_list: &mut wrong_list,
                actual_count: &mut actual_count,
            };
            let parsed = seed
                .deserialize(&mut deserializer)
                .and_then(|()| deserializer.end());
            if let Err(err) = parsed {
                for (pos, &was_pushed) in pushed.iter().enumerate() {
                    if was_pushed {
                        self.tables[into as usize].column_raw_mut(pos).pop();
                    }
                }
                tally.check()?;
                built.budget.check()?;
                let span_err = deserializer.span_error(err);
                return Err(syntax(span_err.span.end.col, &span_err.code));
            }
            if wrong_list {
                return Err(Error::new(
                    codes::SNAPSHOT_SYNTAX,
                    format!("line {}: a row's values are a list", row.line),
                ));
            }
            if actual_count != table.types.len() {
                for (pos, &was_pushed) in pushed.iter().enumerate() {
                    if was_pushed {
                        self.tables[into as usize].column_raw_mut(pos).pop();
                    }
                }
                let what = format!(
                    "line {}: {actual_count} values for {} types",
                    row.line,
                    table.types.len()
                );
                return Err(Error::new(codes::SNAPSHOT_BAD, what));
            }
            self.finish_streamed_row(into, entity, &pushed, tally)?;
            tally.built()?;
        }
        Ok(())
    }

    /// Commits a row whose kept columns were pushed onto `into`, moving them to a narrower table
    /// if any registered column was left out.
    pub(super) fn finish_streamed_row(
        &mut self,
        into: u32,
        entity: Entity,
        pushed: &[bool],
        tally: &mut Tally<'_>,
    ) -> Result<()> {
        let tick = self.change_tick.now();
        let target_table = if pushed.iter().all(|&ok| ok) {
            into
        } else {
            let full_components = self.tables[into as usize].components();
            let signature: Vec<ComponentId> = full_components
                .iter()
                .zip(pushed)
                .filter_map(|(&id, &ok)| ok.then_some(id))
                .collect();
            if !self.by_signature.contains_key(&signature[..]) {
                tally.keep(TABLE + signature.len() * TABLE_COLUMN)?;
            }
            let narrow = self.table(&signature);
            debug_assert_ne!(narrow, into);
            let [from_table, to_table] = self
                .tables
                .get_disjoint_mut([into as usize, narrow as usize])
                .expect("distinct tables");
            let mut narrow_pos = 0usize;
            for (full_pos, &ok) in pushed.iter().enumerate() {
                if ok {
                    let from_col = from_table.column_raw_mut(full_pos);
                    let last = from_col.len() - 1;
                    to_table.push_from_row(narrow_pos, from_col, last);
                    narrow_pos += 1;
                }
            }
            narrow
        };
        let id = self.entity_ids[entity.index as usize].expect("a loaded entity has an ID");
        let table_ref = &mut self.tables[target_table as usize];
        let row_at = table_ref.entities().len() as u32;
        table_ref.push_entity(entity, id, tick);
        self.non_empty.set(target_table as usize);
        self.sync_table_room(target_table as usize);
        self.note_rows_added(target_table as usize, 1);
        self.meta[entity.index as usize].location = Some(Location {
            table: target_table,
            row: row_at,
        });
        self.lives += 1;
        self.version += 1;
        tally.check()
    }

    /// The `T` that `text` gives.
    ///
    /// `text` is a recording-style value written for `T` as it was. It is matched to `T` as it is,
    /// like [`load_whole_within`](Self::load_whole_within). This is for a resource that keeps
    /// components, like physics keeps what its last step left in them.
    ///
    /// Fails with `snapshot.syntax` for text that isn't a value, and `snapshot.changed` if it no
    /// longer makes a `T` or `T` isn't registered.
    #[doc(hidden)]
    pub fn component_from_text<T: Component>(&self, text: &str) -> Result<T> {
        let changed = |why: String| Error::new(codes::SNAPSHOT_CHANGED, why);
        let syntax = |column: usize, what: &dyn fmt::Display| {
            Error::new(codes::SNAPSHOT_SYNTAX, format!("column {column}: {what}"))
        };
        let options = Options::default().with_recursion_limit(7 * MAX_DEPTH as usize + 16);
        let mut deserializer = ron::Deserializer::from_str_with_options(text, &options)
            .map_err(|error| syntax(error.span.end.col, &error.code))?;
        if deserializer.extensions() != Extensions::empty() {
            return Err(syntax(1, &"a recording enables none of RON's extensions"));
        }
        let unbounded = Budget::default();
        let mut tally = Tally::new(&unbounded, "column");
        let Some(id) = self.components.get(TypeId::of::<T>()) else {
            let skipped = SkipTextSeed {
                tally: &mut tally,
                depth: 1,
            }
            .deserialize(&mut deserializer)
            .and_then(|()| deserializer.end());
            if let Err(err) = skipped {
                let span_err = deserializer.span_error(err);
                return Err(syntax(span_err.span.end.col, &span_err.code));
            }
            return Err(changed(format!("`{}` isn't registered", type_name::<T>())));
        };
        let name = self.components.name(id);
        let ty = self.components.ty(id);
        let mut target = match T::base() {
            Some(base) => base,
            None => {
                let skipped = SkipTextSeed {
                    tally: &mut tally,
                    depth: 1,
                }
                .deserialize(&mut deserializer)
                .and_then(|()| deserializer.end());
                return match T::placeholder() {
                    Ok(placeholder) => {
                        // Re-stream into `placeholder` now that syntax and placeholder both hold.
                        let mut d2 =
                            ron::Deserializer::from_str_with_options(text, &options).expect("ok");
                        let mut out = placeholder;
                        let changes = &mut Changes::default();
                        let root = changes.root(name);
                        let res = TextValueSeed {
                            world: self,
                            ty: &ty,
                            hints: &NO_HINTS,
                            target: RowTarget::Reflect(&mut out),
                            path: root,
                            depth: 1,
                            changes,
                            tally: &mut tally,
                        }
                        .deserialize(&mut d2)
                        .and_then(|r| {
                            d2.end()?;
                            Ok(r)
                        })
                        .map_err(|err| {
                            let span_err = d2.span_error(err);
                            syntax(span_err.span.end.col, &span_err.code)
                        })?;
                        match res {
                            Ok(()) => Ok(out),
                            Err(err) => Err(changed(err.said(self, changes))),
                        }
                    }
                    Err(err) => match skipped {
                        Ok(()) => Err(changed(format!("{err:#}"))),
                        Err(syn) => {
                            let span_err = deserializer.span_error(syn);
                            Err(syntax(span_err.span.end.col, &span_err.code))
                        }
                    },
                };
            }
        };
        let changes = &mut Changes::default();
        let root = changes.root(name);
        let res = TextValueSeed {
            world: self,
            ty: &ty,
            hints: &NO_HINTS,
            target: RowTarget::Reflect(&mut target),
            path: root,
            depth: 1,
            changes,
            tally: &mut tally,
        }
        .deserialize(&mut deserializer)
        .and_then(|r| {
            deserializer.end()?;
            Ok(r)
        })
        .map_err(|err| {
            let span_err = deserializer.span_error(err);
            syntax(span_err.span.end.col, &span_err.code)
        })?;
        match res {
            Ok(()) => Ok(target),
            Err(err) => Err(changed(err.said(self, changes))),
        }
    }
}

/// Destination for streaming a reflected component row or nested field in place.
pub(super) enum RowTarget<'a> {
    Column {
        column: &'a mut dyn AnyColumn,
        row: usize,
    },
    Reflect(&'a mut dyn Reflect),
}

impl RowTarget<'_> {
    pub(super) fn reflect_mut(&mut self) -> Option<&mut dyn Reflect> {
        match self {
            Self::Column { column, row } => column.row_mut(*row),
            Self::Reflect(target) => Some(*target),
        }
    }

    pub(super) fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        match self {
            Self::Column { column, row } => column.part_mut(*row, index),
            Self::Reflect(target) => target.part_mut(index),
        }
    }

    pub(super) fn field_part_mut(
        &mut self,
        is_variant: bool,
        index: u32,
    ) -> Option<&mut dyn Reflect> {
        if is_variant {
            self.reflect_mut()?.variant_part_mut(index)
        } else {
            self.part_mut(index)
        }
    }

    pub(super) fn set_value(&mut self, value: &Value) -> Result<()> {
        match self {
            Self::Column { column, row } => column.set_value(*row, value),
            Self::Reflect(target) => target.set_value(value),
        }
    }

    pub(super) fn set_none(&mut self) -> Result<()> {
        self.reflect_mut()
            .expect("an option target is a Rust Reflect value")
            .set_none()
    }

    pub(super) fn set_some(&mut self) -> Result<&mut dyn Reflect> {
        self.reflect_mut()
            .expect("an option target is a Rust Reflect value")
            .set_some()
    }

    pub(super) fn set_variant(&mut self, index: usize) -> Result<()> {
        self.reflect_mut()
            .expect("an enum target is a Rust Reflect value")
            .set_variant(index)
    }

    pub(super) fn as_list_mut(&mut self) -> Option<ListTarget<'_>> {
        self.reflect_mut()?.as_list_mut()
    }

    pub(super) fn validate(&mut self) -> Result<()> {
        match self.reflect_mut() {
            Some(target) => target.validate(),
            None => Ok(()),
        }
    }
}

/// Outcome of migrating a single value or subtree in place.
pub(super) enum MigrateError {
    /// Value-level mismatch handled by enclosing `Option`, `List`, `Array`, field, or component.
    Why(Why),
    /// The load exceeded its budget.
    Over,
    /// Post-migration `Reflect` validation failed (such as `Projection` or `SandCells`), leaving
    /// the whole component out.
    Invalid(Error),
}

impl MigrateError {
    pub(super) fn into_why(self) -> Why {
        match self {
            Self::Why(why) => why,
            Self::Over => Why::Over,
            Self::Invalid(err) => Why::Said(format!("{err:#}").into()),
        }
    }

    fn said(self, world: &World, changes: &Changes) -> String {
        let why = self.into_why();
        changes.said(world, &why)
    }

    pub(super) fn within_step(self, step: &str) -> Self {
        match self {
            Self::Invalid(err) => Self::Invalid(within(err, step)),
            other => other,
        }
    }
}

/// Why in-place value migration stops past the budget, which fails the load.
const OVER: &str = "the load is past its budget";

pub(super) fn set_migrated_value(
    target: &mut RowTarget<'_>,
    value: Value,
) -> std::result::Result<(), MigrateError> {
    target.set_value(&value).map_err(MigrateError::Invalid)
}

/// The world, path, and change log for a value migration.
pub(super) struct MigrationPath<'a> {
    pub(super) world: &'a World,
    pub(super) path: u32,
    pub(super) changes: &'a mut Changes,
}

/// Target integer width and signedness for numeric migration.
#[derive(Clone, Copy)]
pub(super) struct IntTarget {
    pub(super) bits: u8,
    pub(super) signed: bool,
}

pub(super) fn set_migrated_int(
    ctx: MigrationPath<'_>,
    target: &mut RowTarget<'_>,
    int: IntTarget,
    kind: &'static str,
    n: Option<i128>,
    from_float: bool,
) -> std::result::Result<(), MigrateError> {
    let (least, most) = match int.signed {
        true => (-(1i128 << (int.bits - 1)), (1i128 << (int.bits - 1)) - 1),
        false => (0, (1i128 << int.bits) - 1),
    };
    let n = n
        .filter(|n| (least..=most).contains(n))
        .ok_or(MigrateError::Why(Why::Unheld))?;
    if from_float {
        ctx.changes
            .note_at(ctx.world, ctx.path, Note::Converted(kind, "an integer"));
    }
    let value = if int.signed {
        Value::Int(n as i64)
    } else {
        Value::UInt(n as u64)
    };
    set_migrated_value(target, value)
}

pub(super) fn set_migrated_f32_int(
    world: &World,
    target: &mut RowTarget<'_>,
    kind: &'static str,
    n: i64,
    path: u32,
    changes: &mut Changes,
) -> std::result::Result<(), MigrateError> {
    if n as f32 as i128 != i128::from(n) {
        return Err(MigrateError::Why(Why::Unheld));
    }
    changes.note_at(world, path, Note::Converted(kind, "an `F32`"));
    set_migrated_value(target, Value::F32(n as f32))
}

pub(super) fn set_migrated_f32_uint(
    world: &World,
    target: &mut RowTarget<'_>,
    kind: &'static str,
    n: u64,
    path: u32,
    changes: &mut Changes,
) -> std::result::Result<(), MigrateError> {
    if n as f32 as i128 != i128::from(n) {
        return Err(MigrateError::Why(Why::Unheld));
    }
    changes.note_at(world, path, Note::Converted(kind, "an `F32`"));
    set_migrated_value(target, Value::F32(n as f32))
}

pub(super) fn set_migrated_f32_f64(
    world: &World,
    target: &mut RowTarget<'_>,
    kind: &'static str,
    x: f64,
    path: u32,
    changes: &mut Changes,
) -> std::result::Result<(), MigrateError> {
    if !(x.is_nan() || f64::from(x as f32) == x) {
        return Err(MigrateError::Why(Why::Unheld));
    }
    changes.note_at(world, path, Note::Converted(kind, "an `F32`"));
    set_migrated_value(target, Value::F32(x as f32))
}

pub(super) fn set_migrated_f64_int(
    world: &World,
    target: &mut RowTarget<'_>,
    kind: &'static str,
    n: i64,
    path: u32,
    changes: &mut Changes,
) -> std::result::Result<(), MigrateError> {
    if n as f64 as i128 != i128::from(n) {
        return Err(MigrateError::Why(Why::Unheld));
    }
    changes.note_at(world, path, Note::Converted(kind, "an `F64`"));
    set_migrated_value(target, Value::F64(n as f64))
}

pub(super) fn set_migrated_f64_uint(
    world: &World,
    target: &mut RowTarget<'_>,
    kind: &'static str,
    n: u64,
    path: u32,
    changes: &mut Changes,
) -> std::result::Result<(), MigrateError> {
    if n as f64 as i128 != i128::from(n) {
        return Err(MigrateError::Why(Why::Unheld));
    }
    changes.note_at(world, path, Note::Converted(kind, "an `F64`"));
    set_migrated_value(target, Value::F64(n as f64))
}

pub(super) fn set_migrated_str(
    target: &mut RowTarget<'_>,
    text: &str,
    tally: &mut Tally<'_>,
) -> std::result::Result<(), MigrateError> {
    let reflect = target
        .reflect_mut()
        .expect("a String field or component has a Reflect target");
    let pre = reflect.text_measure().map_or(text.len(), |measure| {
        (measure(text.as_bytes()) as usize).max(text.len())
    });
    tally.keep(pre).map_err(|_| MigrateError::Over)?;
    let actual = reflect.set_str(text).map_err(MigrateError::Invalid)?;
    if actual > pre {
        tally.keep(actual - pre).map_err(|_| MigrateError::Over)?;
    }
    Ok(())
}

pub(super) fn set_migrated_quat(
    ctx: MigrationPath<'_>,
    target: &mut RowTarget<'_>,
    xyzw: [f32; 4],
) -> std::result::Result<(), MigrateError> {
    let [x, y, z, w] = xyzw;
    let rotation = Quat::from_xyzw(x, y, z, w);
    let length = rotation.length();
    if rotation.is_normalized() {
        set_migrated_value(target, Value::Quat(rotation))
    } else if length.is_finite() && length > 0.0 {
        ctx.changes.note_at(ctx.world, ctx.path, Note::Normalized);
        set_migrated_value(target, Value::Quat(rotation / length))
    } else {
        Err(MigrateError::Why(Why::NoRotation))
    }
}

pub(super) fn set_default_at(
    types: &Types,
    target: &mut dyn Reflect,
    ty: &Type,
    hints: &Hints,
    tally: &mut Tally<'_>,
) -> std::result::Result<(), MigrateError> {
    let kept = types
        .set_default_in_place(target, ty, hints)
        .map_err(|error| MigrateError::Why(Why::Said(format!("{error:#}").into())))?;
    tally.keep(kept).map_err(|_| MigrateError::Over)
}

pub(super) fn set_field_default_at(
    types: &Types,
    target: &mut dyn Reflect,
    field: &Field,
    tally: &mut Tally<'_>,
) -> std::result::Result<(), MigrateError> {
    let kept = types
        .set_field_default_in_place(target, field)
        .map_err(|error| MigrateError::Why(Why::Said(format!("{error:#}").into())))?;
    tally.keep(kept).map_err(|_| MigrateError::Over)
}

/// Variant names of [`Text`], for zero-tree `DeserializeSeed` streaming.
const TEXT_VARIANTS: &[&str] = &[
    "Bool", "Int", "UInt", "F32", "F64", "String", "Vec2", "Vec3", "Vec4", "DVec3", "Quat",
    "Entity", "Dead", "Texture", "Model", "Font", "Prefab", "None", "Some", "List", "Struct",
    "Variant", "Opaque",
];

#[derive(Clone, Copy)]
enum TextTag {
    Bool,
    Int,
    UInt,
    F32,
    F64,
    String,
    Vec2,
    Vec3,
    Vec4,
    DVec3,
    Quat,
    Entity,
    Dead,
    Texture,
    Model,
    Font,
    Prefab,
    None,
    Some,
    List,
    Struct,
    Variant,
    Opaque,
}

impl TextTag {
    fn kind(self) -> &'static str {
        match self {
            Self::Bool => "Bool",
            Self::Int => "Int",
            Self::UInt => "UInt",
            Self::F32 => "F32",
            Self::F64 => "F64",
            Self::String => "String",
            Self::Vec2 => "Vec2",
            Self::Vec3 => "Vec3",
            Self::Vec4 => "Vec4",
            Self::DVec3 => "DVec3",
            Self::Quat => "Quat",
            Self::Entity => "Entity",
            Self::Dead => "Dead",
            Self::Texture => "Texture",
            Self::Model => "Model",
            Self::Font => "Font",
            Self::Prefab => "Prefab",
            Self::None => "None",
            Self::Some => "Some",
            Self::List => "List",
            Self::Struct => "Struct",
            Self::Variant => "Variant",
            Self::Opaque => "Opaque",
        }
    }
}

struct TextTagSeed;

impl<'de> DeserializeSeed<'de> for TextTagSeed {
    type Value = TextTag;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_identifier(self)
    }
}

impl Visitor<'_> for TextTagSeed {
    type Value = TextTag;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a `Text` variant")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(match v {
            "Bool" => TextTag::Bool,
            "Int" => TextTag::Int,
            "UInt" => TextTag::UInt,
            "F32" => TextTag::F32,
            "F64" => TextTag::F64,
            "String" => TextTag::String,
            "Vec2" => TextTag::Vec2,
            "Vec3" => TextTag::Vec3,
            "Vec4" => TextTag::Vec4,
            "DVec3" => TextTag::DVec3,
            "Quat" => TextTag::Quat,
            "Entity" => TextTag::Entity,
            "Dead" => TextTag::Dead,
            "Texture" => TextTag::Texture,
            "Model" => TextTag::Model,
            "Font" => TextTag::Font,
            "Prefab" => TextTag::Prefab,
            "None" => TextTag::None,
            "Some" => TextTag::Some,
            "List" => TextTag::List,
            "Struct" => TextTag::Struct,
            "Variant" => TextTag::Variant,
            "Opaque" => TextTag::Opaque,
            _ => return Err(de::Error::unknown_variant(v, TEXT_VARIANTS)),
        })
    }
}

struct WithStrSeed<F>(F);

impl<'de, R, F: FnOnce(&str) -> std::result::Result<R, &'static str>> DeserializeSeed<'de>
    for WithStrSeed<F>
{
    type Value = R;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl<R, F: FnOnce(&str) -> std::result::Result<R, &'static str>> Visitor<'_> for WithStrSeed<F> {
    type Value = R;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        (self.0)(v).map_err(de::Error::custom)
    }
}

struct ChargeStrSeed<'a, 'b> {
    tally: &'a mut Tally<'b>,
}

impl<'de> DeserializeSeed<'de> for ChargeStrSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_str(WithStrSeed(|s: &str| {
            self.tally.charge(s.len()).map_err(|_| OVER)
        }))
    }
}

struct TupleFloats<T, const N: usize>(PhantomData<T>);

impl<'de, T: serde::Deserialize<'de> + Copy + Default, const N: usize> Visitor<'de>
    for TupleFloats<T, N>
{
    type Value = [T; N];

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a tuple of {N} floats")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = [T::default(); N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = seq
                .next_element()?
                .ok_or_else(|| de::Error::invalid_length(i, &self))?;
        }
        Ok(out)
    }
}

/// Validates and skips a [`Text`] value without allocating `Text` or `String` nodes, charging
/// [`SKIP_WORK`] transient bytes per skipped node.
struct SkipTextSeed<'a, 'b> {
    tally: &'a mut Tally<'b>,
    depth: u32,
}

impl<'de> DeserializeSeed<'de> for SkipTextSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        if self.depth > MAX_DEPTH {
            return Err(de::Error::custom(format!(
                "a value nests deeper than {MAX_DEPTH}"
            )));
        }
        self.tally
            .charge(SKIP_WORK)
            .map_err(|_| de::Error::custom(OVER))?;
        deserializer.deserialize_enum("Text", TEXT_VARIANTS, self)
    }
}

impl<'de> Visitor<'de> for SkipTextSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a `Text` value")
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<(), A::Error> {
        let (tag, variant) = data.variant_seed(TextTagSeed)?;
        skip_variant_body(tag, variant, self.tally, self.depth)
    }
}

fn skip_variant_body<'de, V: VariantAccess<'de>>(
    tag: TextTag,
    variant: V,
    tally: &mut Tally<'_>,
    depth: u32,
) -> Result<(), V::Error> {
    match tag {
        TextTag::Dead | TextTag::None | TextTag::Opaque => variant.unit_variant(),
        TextTag::Bool => variant.newtype_variant::<bool>().map(drop),
        TextTag::Int => variant.newtype_variant::<i64>().map(drop),
        TextTag::UInt => variant.newtype_variant::<u64>().map(drop),
        TextTag::F32 => variant.newtype_variant::<f32>().map(drop),
        TextTag::F64 => variant.newtype_variant::<f64>().map(drop),
        TextTag::String | TextTag::Texture | TextTag::Model | TextTag::Font | TextTag::Prefab => {
            variant.newtype_variant_seed(ChargeStrSeed { tally })
        }
        TextTag::Entity => variant.newtype_variant::<Id>().map(drop),
        TextTag::Vec2 => variant
            .tuple_variant(2, TupleFloats::<f32, 2>(PhantomData))
            .map(drop),
        TextTag::Vec3 => variant
            .tuple_variant(3, TupleFloats::<f32, 3>(PhantomData))
            .map(drop),
        TextTag::Vec4 | TextTag::Quat => variant
            .tuple_variant(4, TupleFloats::<f32, 4>(PhantomData))
            .map(drop),
        TextTag::DVec3 => variant
            .tuple_variant(3, TupleFloats::<f64, 3>(PhantomData))
            .map(drop),
        TextTag::Some => variant.newtype_variant_seed(SkipTextSeed {
            tally,
            depth: depth + 1,
        }),
        TextTag::List => variant.newtype_variant_seed(SkipTextListSeed {
            tally,
            depth: depth + 1,
        }),
        TextTag::Struct => variant.newtype_variant_seed(SkipTextFieldsSeed {
            tally,
            depth: depth + 1,
        }),
        TextTag::Variant => variant.tuple_variant(
            2,
            SkipTextVariantTuple {
                tally,
                depth: depth + 1,
            },
        ),
    }
}

struct SkipTextListSeed<'a, 'b> {
    tally: &'a mut Tally<'b>,
    depth: u32,
}

impl<'de> DeserializeSeed<'de> for SkipTextListSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for SkipTextListSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of `Text` values")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq
            .next_element_seed(SkipTextSeed {
                tally: self.tally,
                depth: self.depth,
            })?
            .is_some()
        {}
        Ok(())
    }
}

struct SkipTextFieldsSeed<'a, 'b> {
    tally: &'a mut Tally<'b>,
    depth: u32,
}

impl<'de> DeserializeSeed<'de> for SkipTextFieldsSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for SkipTextFieldsSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of `(field, Text)` pairs")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq
            .next_element_seed(SkipTextFieldPairSeed {
                tally: self.tally,
                depth: self.depth,
            })?
            .is_some()
        {}
        Ok(())
    }
}

struct SkipTextFieldPairSeed<'a, 'b> {
    tally: &'a mut Tally<'b>,
    depth: u32,
}

impl<'de> DeserializeSeed<'de> for SkipTextFieldPairSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_tuple(2, self)
    }
}

impl<'de> Visitor<'de> for SkipTextFieldPairSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a `(field, Text)` pair")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        seq.next_element_seed(ChargeStrSeed { tally: self.tally })?
            .ok_or_else(|| de::Error::invalid_length(0, &self))?;
        seq.next_element_seed(SkipTextSeed {
            tally: self.tally,
            depth: self.depth,
        })?
        .ok_or_else(|| de::Error::invalid_length(1, &self))
    }
}

struct SkipTextVariantTuple<'a, 'b> {
    tally: &'a mut Tally<'b>,
    depth: u32,
}

impl<'de> Visitor<'de> for SkipTextVariantTuple<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a variant name and fields")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        seq.next_element_seed(ChargeStrSeed { tally: self.tally })?
            .ok_or_else(|| de::Error::invalid_length(0, &self))?;
        seq.next_element_seed(SkipTextFieldsSeed {
            tally: self.tally,
            depth: self.depth,
        })?
        .ok_or_else(|| de::Error::invalid_length(1, &self))
    }
}

/// Top-level `List([col_0, col_1, ...])` seed for a text snapshot row.
struct TextRowSeed<'a, 't, 'c, 'b> {
    world: &'a mut World,
    table: &'a ReadTable<'t>,
    into: u32,
    plans: &'a [Option<(ComponentId, usize, Type, bool)>],
    scratch_cols: &'a mut [Option<Box<dyn AnyColumn>>],
    row_opaque: &'a [(u32, usize, &'t str)],
    entity: Entity,
    built: &'a mut Built<'c, 't>,
    tally: &'a mut Tally<'b>,
    pushed: &'a mut [bool],
    wrong_list: &'a mut bool,
    actual_count: &'a mut usize,
}

impl<'de> DeserializeSeed<'de> for TextRowSeed<'_, '_, '_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_enum("Text", TEXT_VARIANTS, self)
    }
}

impl<'de> Visitor<'de> for TextRowSeed<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a row's `List([...])`")
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<(), A::Error> {
        let (tag, variant) = data.variant_seed(TextTagSeed)?;
        match tag {
            TextTag::List => variant.newtype_variant_seed(TextRowElementsSeed(self)),
            other => {
                *self.wrong_list = true;
                skip_variant_body(other, variant, self.tally, 1)
            }
        }
    }
}

struct TextRowElementsSeed<'a, 't, 'c, 'b>(TextRowSeed<'a, 't, 'c, 'b>);

impl<'de> DeserializeSeed<'de> for TextRowElementsSeed<'_, '_, '_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for TextRowElementsSeed<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a row's component values")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let s = self.0;
        let expected = s.table.types.len();
        loop {
            let at = *s.actual_count;
            if at >= expected {
                if seq
                    .next_element_seed(SkipTextSeed {
                        tally: s.tally,
                        depth: 1,
                    })?
                    .is_none()
                {
                    break;
                }
                *s.actual_count += 1;
                continue;
            }
            let name = s.table.types[at];
            match &s.plans[at] {
                None => {
                    if seq
                        .next_element_seed(SkipTextSeed {
                            tally: s.tally,
                            depth: 1,
                        })?
                        .is_none()
                    {
                        break;
                    }
                }
                Some((id, pos, _, true)) => {
                    let (id, pos) = (*id, *pos);
                    if seq
                        .next_element_seed(SkipTextSeed {
                            tally: s.tally,
                            depth: 1,
                        })?
                        .is_none()
                    {
                        break;
                    }
                    let state = s.row_opaque.iter().find(|&&(_, col, _)| col == at);
                    match state {
                        Some(&(_, _, state)) if s.built.opaque.keeps(s.world, id) => {
                            charge_opaque(state, s.tally).map_err(|_| de::Error::custom(OVER))?;
                            let col = s.world.tables[s.into as usize].column_raw_mut(pos);
                            match s.built.opaque.push(col, state) {
                                Ok(true) => s.pushed[pos] = true,
                                Ok(false) => s.built.unnamed.push((s.entity, id, name)),
                                Err(error) => {
                                    let root = s.built.changes.root(name);
                                    let why = Why::Said(format!("{error:#}").into());
                                    s.built.changes.note_at(
                                        s.world,
                                        root,
                                        Note::Failed(why, Then::LeftOut),
                                    );
                                }
                            }
                        }
                        Some(_) => s.built.unnamed.push((s.entity, id, name)),
                        None => {
                            let root = s.built.changes.root(name);
                            let why = Why::Said("it's opaque, and keeps nothing".into());
                            s.built.changes.note_at(
                                s.world,
                                root,
                                Note::Failed(why, Then::LeftOut),
                            );
                        }
                    }
                }
                Some((_, pos, ty, false)) => {
                    let pos = *pos;
                    let pushed_row = s.world.tables[s.into as usize]
                        .column_raw_mut(pos)
                        .push_placeholder();
                    match pushed_row {
                        Err(error) => {
                            if seq
                                .next_element_seed(SkipTextSeed {
                                    tally: s.tally,
                                    depth: 1,
                                })?
                                .is_none()
                            {
                                break;
                            }
                            let root = s.built.changes.root(name);
                            let why = Why::Said(format!("{error:#}").into());
                            s.built.changes.note_at(
                                s.world,
                                root,
                                Note::Failed(why, Then::LeftOut),
                            );
                        }
                        Ok(target_row) => {
                            let root = s.built.changes.root(name);
                            // Temporarily swap the target column out of the table so `&World` is
                            // freely borrowed for asset/entity/type lookups while writing into it.
                            let temp_col = s.scratch_cols[at].as_mut().expect("scratch column");
                            s.world.tables[s.into as usize].replace_column(pos, temp_col);
                            let next = seq.next_element_seed(TextValueSeed {
                                world: s.world,
                                ty,
                                hints: &NO_HINTS,
                                target: RowTarget::Column {
                                    column: &mut **temp_col,
                                    row: target_row,
                                },
                                path: root,
                                depth: 1,
                                changes: s.built.changes,
                                tally: s.tally,
                            });
                            s.world.tables[s.into as usize].replace_column(pos, temp_col);
                            match next {
                                Ok(None) => {
                                    s.world.tables[s.into as usize].column_raw_mut(pos).pop();
                                    break;
                                }
                                Ok(Some(Ok(()))) => s.pushed[pos] = true,
                                Ok(Some(Err(MigrateError::Over))) => {
                                    s.world.tables[s.into as usize].column_raw_mut(pos).pop();
                                    return Err(de::Error::custom(OVER));
                                }
                                Ok(Some(Err(err))) => {
                                    s.world.tables[s.into as usize].column_raw_mut(pos).pop();
                                    let why = err.into_why();
                                    s.built.changes.note_at(
                                        s.world,
                                        root,
                                        Note::Failed(why, Then::LeftOut),
                                    );
                                }
                                Err(de_err) => {
                                    s.world.tables[s.into as usize].column_raw_mut(pos).pop();
                                    return Err(de_err);
                                }
                            }
                        }
                    }
                }
            }
            *s.actual_count += 1;
        }
        Ok(())
    }
}

/// Streams a single RON [`Text`] value directly into `target`, migrating changed types in place.
struct TextValueSeed<'a, 't, 'b> {
    world: &'a World,
    ty: &'a Type,
    hints: &'a Hints,
    target: RowTarget<'t>,
    path: u32,
    depth: u32,
    changes: &'a mut Changes,
    tally: &'a mut Tally<'b>,
}

impl<'de> DeserializeSeed<'de> for TextValueSeed<'_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if self.tally.over() {
            return Err(de::Error::custom(OVER));
        }
        if self.depth > MAX_DEPTH {
            return Err(de::Error::custom(format!(
                "a value nests deeper than {MAX_DEPTH}"
            )));
        }
        if self.ty.is_opaque(self.world.components.types()) {
            SkipTextSeed {
                tally: self.tally,
                depth: self.depth,
            }
            .deserialize(deserializer)?;
            return Ok(Ok(()));
        }
        deserializer.deserialize_enum("Text", TEXT_VARIANTS, self)
    }
}

impl<'de> Visitor<'de> for TextValueSeed<'_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a `Text` value")
    }

    fn visit_enum<A: EnumAccess<'de>>(mut self, data: A) -> Result<Self::Value, A::Error> {
        let (tag, variant) = data.variant_seed(TextTagSeed)?;
        let types = self.world.components.types();
        match tag {
            TextTag::Bool => {
                let b: bool = variant.newtype_variant()?;
                match self.ty {
                    Type::Bool => Ok(set_migrated_value(&mut self.target, Value::Bool(b))),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("Bool")))),
                }
            }
            TextTag::Int => {
                let n: i64 = variant.newtype_variant()?;
                match self.ty {
                    &Type::Int { bits, signed } => Ok(set_migrated_int(
                        MigrationPath {
                            world: self.world,
                            path: self.path,
                            changes: self.changes,
                        },
                        &mut self.target,
                        IntTarget { bits, signed },
                        "Int",
                        Some(i128::from(n)),
                        false,
                    )),
                    Type::F32 => Ok(set_migrated_f32_int(
                        self.world,
                        &mut self.target,
                        "Int",
                        n,
                        self.path,
                        self.changes,
                    )),
                    Type::F64 => Ok(set_migrated_f64_int(
                        self.world,
                        &mut self.target,
                        "Int",
                        n,
                        self.path,
                        self.changes,
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("Int")))),
                }
            }
            TextTag::UInt => {
                let n: u64 = variant.newtype_variant()?;
                match self.ty {
                    &Type::Int { bits, signed } => Ok(set_migrated_int(
                        MigrationPath {
                            world: self.world,
                            path: self.path,
                            changes: self.changes,
                        },
                        &mut self.target,
                        IntTarget { bits, signed },
                        "UInt",
                        Some(i128::from(n)),
                        false,
                    )),
                    Type::F32 => Ok(set_migrated_f32_uint(
                        self.world,
                        &mut self.target,
                        "UInt",
                        n,
                        self.path,
                        self.changes,
                    )),
                    Type::F64 => Ok(set_migrated_f64_uint(
                        self.world,
                        &mut self.target,
                        "UInt",
                        n,
                        self.path,
                        self.changes,
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("UInt")))),
                }
            }
            TextTag::F32 => {
                let x: f32 = variant.newtype_variant()?;
                match self.ty {
                    Type::F32 => Ok(set_migrated_value(&mut self.target, Value::F32(x))),
                    Type::F64 => {
                        self.changes.note_at(
                            self.world,
                            self.path,
                            Note::Converted("F32", "an `F64`"),
                        );
                        Ok(set_migrated_value(
                            &mut self.target,
                            Value::F64(f64::from(x)),
                        ))
                    }
                    &Type::Int { bits, signed } => Ok(set_migrated_int(
                        MigrationPath {
                            world: self.world,
                            path: self.path,
                            changes: self.changes,
                        },
                        &mut self.target,
                        IntTarget { bits, signed },
                        "F32",
                        whole(f64::from(x)),
                        true,
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("F32")))),
                }
            }
            TextTag::F64 => {
                let x: f64 = variant.newtype_variant()?;
                match self.ty {
                    Type::F64 => Ok(set_migrated_value(&mut self.target, Value::F64(x))),
                    Type::F32 => Ok(set_migrated_f32_f64(
                        self.world,
                        &mut self.target,
                        "F64",
                        x,
                        self.path,
                        self.changes,
                    )),
                    &Type::Int { bits, signed } => Ok(set_migrated_int(
                        MigrationPath {
                            world: self.world,
                            path: self.path,
                            changes: self.changes,
                        },
                        &mut self.target,
                        IntTarget { bits, signed },
                        "F64",
                        whole(x),
                        true,
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("F64")))),
                }
            }
            TextTag::String => match self.ty {
                Type::String => {
                    let res =
                        variant.newtype_variant_seed(WithStrSeed(
                            |s: &str| match set_migrated_str(&mut self.target, s, self.tally) {
                                Err(MigrateError::Over) => Err(OVER),
                                other => Ok(other),
                            },
                        ))?;
                    Ok(res)
                }
                _ => {
                    variant.newtype_variant_seed(ChargeStrSeed { tally: self.tally })?;
                    Ok(Err(MigrateError::Why(Why::Kind("String"))))
                }
            },
            TextTag::Vec2 => {
                let [x, y] = variant.tuple_variant(2, TupleFloats::<f32, 2>(PhantomData))?;
                match self.ty {
                    Type::Vec2 => Ok(set_migrated_value(
                        &mut self.target,
                        Value::Vec2([x, y].into()),
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("Vec2")))),
                }
            }
            TextTag::Vec3 => {
                let [x, y, z] = variant.tuple_variant(3, TupleFloats::<f32, 3>(PhantomData))?;
                match self.ty {
                    Type::Vec3 => Ok(set_migrated_value(
                        &mut self.target,
                        Value::Vec3([x, y, z].into()),
                    )),
                    Type::DVec3 => {
                        self.changes.note_at(
                            self.world,
                            self.path,
                            Note::Converted("Vec3", "a `DVec3`"),
                        );
                        Ok(set_migrated_value(
                            &mut self.target,
                            Value::DVec3([x, y, z].map(f64::from).into()),
                        ))
                    }
                    _ => Ok(Err(MigrateError::Why(Why::Kind("Vec3")))),
                }
            }
            TextTag::Vec4 => {
                let [x, y, z, w] = variant.tuple_variant(4, TupleFloats::<f32, 4>(PhantomData))?;
                match self.ty {
                    Type::Vec4 => Ok(set_migrated_value(
                        &mut self.target,
                        Value::Vec4([x, y, z, w].into()),
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("Vec4")))),
                }
            }
            TextTag::DVec3 => {
                let [x, y, z] = variant.tuple_variant(3, TupleFloats::<f64, 3>(PhantomData))?;
                match self.ty {
                    Type::DVec3 => Ok(set_migrated_value(
                        &mut self.target,
                        Value::DVec3([x, y, z].into()),
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("DVec3")))),
                }
            }
            TextTag::Quat => {
                let xyzw = variant.tuple_variant(4, TupleFloats::<f32, 4>(PhantomData))?;
                match self.ty {
                    Type::Quat => Ok(set_migrated_quat(
                        MigrationPath {
                            world: self.world,
                            path: self.path,
                            changes: self.changes,
                        },
                        &mut self.target,
                        xyzw,
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("Quat")))),
                }
            }
            TextTag::Entity => {
                let id: Id = variant.newtype_variant()?;
                match self.ty {
                    Type::Entity => {
                        let e = self.world.entity(id.0).unwrap_or(Entity::DEAD);
                        Ok(set_migrated_value(&mut self.target, Value::Entity(e)))
                    }
                    _ => Ok(Err(MigrateError::Why(Why::Kind("Entity")))),
                }
            }
            TextTag::Dead => {
                variant.unit_variant()?;
                match self.ty {
                    Type::Entity => Ok(set_migrated_value(
                        &mut self.target,
                        Value::Entity(Entity::DEAD),
                    )),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("Dead")))),
                }
            }
            TextTag::Texture | TextTag::Model | TextTag::Font | TextTag::Prefab => {
                let res = variant.newtype_variant_seed(WithStrSeed(|at: &str| {
                    let out = match (self.ty, tag) {
                        (Type::Texture, TextTag::Texture) => {
                            match self.world.assets().texture(at) {
                                Some(t) => set_migrated_value(&mut self.target, Value::Texture(t)),
                                None => Err(MigrateError::Why(Why::NoAsset(
                                    "texture",
                                    self.changes.child(self.path, at),
                                ))),
                            }
                        }
                        (Type::Model, TextTag::Model) => match self.world.assets().model(at) {
                            Some(m) => set_migrated_value(&mut self.target, Value::Model(m)),
                            None => Err(MigrateError::Why(Why::NoAsset(
                                "model",
                                self.changes.child(self.path, at),
                            ))),
                        },
                        (Type::Font, TextTag::Font) => match self.world.assets().font(at) {
                            Some(f) => set_migrated_value(&mut self.target, Value::Font(f)),
                            None => Err(MigrateError::Why(Why::NoAsset(
                                "font",
                                self.changes.child(self.path, at),
                            ))),
                        },
                        (Type::Prefab, TextTag::Prefab) => match self.world.assets().prefab(at) {
                            Some(p) => set_migrated_value(&mut self.target, Value::Prefab(p)),
                            None => Err(MigrateError::Why(Why::NoAsset(
                                "prefab",
                                self.changes.child(self.path, at),
                            ))),
                        },
                        _ => {
                            self.tally.charge(at.len()).map_err(|_| OVER)?;
                            Err(MigrateError::Why(Why::Kind(tag.kind())))
                        }
                    };
                    Ok(out)
                }))?;
                Ok(res)
            }
            TextTag::None => {
                variant.unit_variant()?;
                match self.ty {
                    Type::Option(_) => Ok(self.target.set_none().map_err(MigrateError::Invalid)),
                    _ => Ok(Err(MigrateError::Why(Why::Kind("None")))),
                }
            }
            TextTag::Opaque => {
                variant.unit_variant()?;
                Ok(Err(MigrateError::Why(Why::Kind("Opaque"))))
            }
            TextTag::Some => match self.ty {
                Type::Option(inner) => match self.target.set_some() {
                    Err(err) => {
                        skip_variant_body(TextTag::Some, variant, self.tally, self.depth)?;
                        Ok(Err(MigrateError::Invalid(err)))
                    }
                    Ok(dst) => {
                        let res = variant.newtype_variant_seed(TextValueSeed {
                            world: self.world,
                            ty: inner,
                            hints: self.hints,
                            target: RowTarget::Reflect(dst),
                            path: self.path,
                            depth: self.depth + 1,
                            changes: self.changes,
                            tally: self.tally,
                        })?;
                        match res {
                            Ok(()) => Ok(Ok(())),
                            Err(MigrateError::Why(why)) => {
                                self.changes.note_at(
                                    self.world,
                                    self.path,
                                    Note::Failed(why, Then::Nothing),
                                );
                                Ok(self.target.set_none().map_err(MigrateError::Invalid))
                            }
                            Err(other) => Ok(Err(other)),
                        }
                    }
                },
                _ => {
                    skip_variant_body(TextTag::Some, variant, self.tally, self.depth)?;
                    Ok(Err(MigrateError::Why(Why::Kind("Some"))))
                }
            },
            TextTag::List => match self.ty {
                Type::List(inner) => variant.newtype_variant_seed(TextListSeed {
                    world: self.world,
                    inner,
                    hints: self.hints,
                    target: self.target,
                    path: self.path,
                    depth: self.depth + 1,
                    changes: self.changes,
                    tally: self.tally,
                }),
                &Type::Array(ref inner, len) => variant.newtype_variant_seed(TextArraySeed {
                    world: self.world,
                    inner,
                    len,
                    hints: self.hints,
                    target: self.target,
                    path: self.path,
                    depth: self.depth + 1,
                    changes: self.changes,
                    tally: self.tally,
                }),
                _ => {
                    skip_variant_body(TextTag::List, variant, self.tally, self.depth)?;
                    Ok(Err(MigrateError::Why(Why::Kind("List"))))
                }
            },
            TextTag::Struct => match self.ty {
                &Type::Named(index) => match &types.info(index).shape {
                    Shape::Struct { fields, .. } => {
                        let res = variant.newtype_variant_seed(TextFieldsSeed {
                            world: self.world,
                            fields,
                            is_variant: false,
                            target: &mut self.target,
                            path: self.path,
                            depth: self.depth + 1,
                            changes: self.changes,
                            tally: self.tally,
                        })?;
                        if let Err(err) = res {
                            return Ok(Err(err));
                        }
                        Ok(self.target.validate().map_err(MigrateError::Invalid))
                    }
                    _ => {
                        skip_variant_body(TextTag::Struct, variant, self.tally, self.depth)?;
                        Ok(Err(MigrateError::Why(Why::NotStruct)))
                    }
                },
                _ => {
                    skip_variant_body(TextTag::Struct, variant, self.tally, self.depth)?;
                    Ok(Err(MigrateError::Why(Why::Kind("Struct"))))
                }
            },
            TextTag::Variant => variant.tuple_variant(
                2,
                TextVariantTupleSeed {
                    world: self.world,
                    ty: self.ty,
                    target: self.target,
                    path: self.path,
                    depth: self.depth + 1,
                    changes: self.changes,
                    tally: self.tally,
                },
            ),
        }
    }
}

struct TextListSeed<'a, 't, 'b> {
    world: &'a World,
    inner: &'a Type,
    hints: &'a Hints,
    target: RowTarget<'t>,
    path: u32,
    depth: u32,
    changes: &'a mut Changes,
    tally: &'a mut Tally<'b>,
}

impl<'de> DeserializeSeed<'de> for TextListSeed<'_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for TextListSeed<'_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of `Text` elements")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self::Value, A::Error> {
        let Some(mut list) = self.target.as_list_mut() else {
            while seq
                .next_element_seed(SkipTextSeed {
                    tally: self.tally,
                    depth: self.depth,
                })?
                .is_some()
            {}
            return Ok(Err(MigrateError::Why(Why::Kind("List"))));
        };
        list.begin(0);
        let elem_bytes = list.element_bytes();
        let at = self.changes.elements(self.path);
        let mut idx = 0usize;
        let mut first_invalid: Option<MigrateError> = None;
        loop {
            if first_invalid.is_some() {
                if seq
                    .next_element_seed(SkipTextSeed {
                        tally: self.tally,
                        depth: self.depth,
                    })?
                    .is_none()
                {
                    break;
                }
                continue;
            }
            self.tally
                .keep(elem_bytes)
                .map_err(|_| de::Error::custom(OVER))?;
            let elem = match list.push() {
                Ok(elem) => elem,
                Err(err) => {
                    self.tally.release_kept(elem_bytes);
                    first_invalid =
                        Some(MigrateError::Invalid(err).within_step(&format!("[{idx}]")));
                    continue;
                }
            };
            let next = seq.next_element_seed(TextValueSeed {
                world: self.world,
                ty: self.inner,
                hints: self.hints,
                target: RowTarget::Reflect(elem),
                path: at,
                depth: self.depth,
                changes: self.changes,
                tally: self.tally,
            })?;
            match next {
                None => {
                    list.pop();
                    self.tally.release_kept(elem_bytes);
                    break;
                }
                Some(Ok(())) => {
                    if let Err(err) = list.end_element() {
                        first_invalid =
                            Some(MigrateError::Invalid(err).within_step(&format!("[{idx}]")));
                    }
                }
                Some(Err(MigrateError::Why(why))) => {
                    list.pop();
                    self.changes
                        .note_at(self.world, at, Note::Failed(why, Then::Dropped));
                }
                Some(Err(MigrateError::Over)) => return Err(de::Error::custom(OVER)),
                Some(Err(err)) => {
                    list.pop();
                    first_invalid = Some(err.within_step(&format!("[{idx}]")));
                }
            }
            idx += 1;
        }
        if let Some(err) = first_invalid {
            return Ok(Err(err));
        }
        Ok(list.finish().map_err(MigrateError::Invalid))
    }
}

struct TextArraySeed<'a, 't, 'b> {
    world: &'a World,
    inner: &'a Type,
    len: u32,
    hints: &'a Hints,
    target: RowTarget<'t>,
    path: u32,
    depth: u32,
    changes: &'a mut Changes,
    tally: &'a mut Tally<'b>,
}

impl<'de> DeserializeSeed<'de> for TextArraySeed<'_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for TextArraySeed<'_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of `Text` elements")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self::Value, A::Error> {
        let types = self.world.components.types();
        let at = self.changes.elements(self.path);
        let mut given_count = 0usize;
        let mut first_err: Option<MigrateError> = None;
        loop {
            if first_err.is_some() || given_count >= self.len as usize {
                if seq
                    .next_element_seed(SkipTextSeed {
                        tally: self.tally,
                        depth: self.depth,
                    })?
                    .is_none()
                {
                    break;
                }
                given_count += 1;
                continue;
            }
            let i = given_count as u32;
            let elem = self
                .target
                .part_mut(i)
                .expect("an array has parts for each element");
            let next = seq.next_element_seed(TextValueSeed {
                world: self.world,
                ty: self.inner,
                hints: self.hints,
                target: RowTarget::Reflect(elem),
                path: at,
                depth: self.depth,
                changes: self.changes,
                tally: self.tally,
            })?;
            match next {
                None => break,
                Some(Ok(())) => {}
                Some(Err(MigrateError::Why(why))) => {
                    self.changes
                        .note_at(self.world, at, Note::Failed(why, Then::Default));
                    let elem = self.target.part_mut(i).expect("array element");
                    match set_default_at(types, elem, self.inner, self.hints, self.tally) {
                        Ok(()) => {}
                        Err(MigrateError::Over) => return Err(de::Error::custom(OVER)),
                        Err(err) => first_err = Some(err),
                    }
                }
                Some(Err(MigrateError::Over)) => return Err(de::Error::custom(OVER)),
                Some(Err(err)) => first_err = Some(err.within_step(&format!("[{i}]"))),
            }
            given_count += 1;
        }
        if given_count != self.len as usize {
            self.changes
                .note_at(self.world, self.path, Note::Elements(given_count, self.len));
        }
        if let Some(err) = first_err {
            return Ok(Err(err));
        }
        for i in given_count..self.len as usize {
            let elem = self.target.part_mut(i as u32).expect("array element");
            match set_default_at(types, elem, self.inner, self.hints, self.tally) {
                Ok(()) => {}
                Err(MigrateError::Over) => return Err(de::Error::custom(OVER)),
                Err(err) => return Ok(Err(err)),
            }
        }
        Ok(Ok(()))
    }
}

struct TextVariantTupleSeed<'a, 't, 'b> {
    world: &'a World,
    ty: &'a Type,
    target: RowTarget<'t>,
    path: u32,
    depth: u32,
    changes: &'a mut Changes,
    tally: &'a mut Tally<'b>,
}

impl<'de> Visitor<'de> for TextVariantTupleSeed<'_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a variant name and fields")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut variant_name = String::new();
        seq.next_element_seed(WithStrSeed(|s: &str| {
            self.tally.charge(s.len()).map_err(|_| OVER)?;
            variant_name = s.to_owned();
            Ok(())
        }))?
        .ok_or_else(|| de::Error::invalid_length(0, &self))?;
        let types = self.world.components.types();
        let &Type::Named(index) = self.ty else {
            seq.next_element_seed(SkipTextFieldsSeed {
                tally: self.tally,
                depth: self.depth,
            })?
            .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            return Ok(Err(MigrateError::Why(Why::Kind("Variant"))));
        };
        let Shape::Enum(variants) = &types.info(index).shape else {
            seq.next_element_seed(SkipTextFieldsSeed {
                tally: self.tally,
                depth: self.depth,
            })?
            .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            return Ok(Err(MigrateError::Why(Why::NotEnum)));
        };
        let v_path = self.changes.child(self.path, &variant_name);
        let Some(vi) = variants.iter().position(|v| v.name == variant_name) else {
            seq.next_element_seed(SkipTextFieldsSeed {
                tally: self.tally,
                depth: self.depth,
            })?
            .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            return Ok(Err(MigrateError::Why(Why::NoVariant(v_path))));
        };
        if let Err(err) = self.target.set_variant(vi) {
            seq.next_element_seed(SkipTextFieldsSeed {
                tally: self.tally,
                depth: self.depth,
            })?
            .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            return Ok(Err(MigrateError::Invalid(err)));
        }
        let res = seq
            .next_element_seed(TextFieldsSeed {
                world: self.world,
                fields: &variants[vi].fields,
                is_variant: true,
                target: &mut self.target,
                path: v_path,
                depth: self.depth,
                changes: self.changes,
                tally: self.tally,
            })?
            .ok_or_else(|| de::Error::invalid_length(1, &self))?;
        if let Err(err) = res {
            return Ok(Err(err));
        }
        Ok(self.target.validate().map_err(MigrateError::Invalid))
    }
}

/// Streams `[("field", Text), ...]` into `target` using [`MatchedPlan`] when cached, or building
/// a new plan on the first row without allocating [`Text`] trees.
struct TextFieldsSeed<'a, 'm, 't, 'b> {
    world: &'a World,
    fields: &'a [Field],
    is_variant: bool,
    target: &'m mut RowTarget<'t>,
    path: u32,
    depth: u32,
    changes: &'a mut Changes,
    tally: &'a mut Tally<'b>,
}

impl<'de> DeserializeSeed<'de> for TextFieldsSeed<'_, '_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SeenField {
    Empty,
    Alias,
    Canonical,
}

impl<'de> Visitor<'de> for TextFieldsSeed<'_, '_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of `(field, Text)` pairs")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let types = self.world.components.types();
        let cached = self
            .changes
            .cached_plan(self.path, self.fields)
            .filter(|plan| !plan.used_alias);
        let mut plan_active = cached;
        let mut given_names: Vec<String> = Vec::new();
        let mut seen: Vec<SeenField> = Vec::new();
        let mut alias_notes: Vec<Vec<(u32, Note)>> = Vec::new();
        let mut alias_failed: Vec<Option<MigrateError>> = Vec::new();
        let mut place = 0usize;
        let mut first_err: Option<MigrateError> = None;

        loop {
            if first_err.is_some() {
                if seq
                    .next_element_seed(SkipTextFieldPairSeed {
                        tally: self.tally,
                        depth: self.depth,
                    })?
                    .is_none()
                {
                    break;
                }
                continue;
            }
            let step = seq.next_element_seed(TextFieldPairSeed {
                world: self.world,
                fields: self.fields,
                is_variant: self.is_variant,
                target: self.target,
                parent_path: self.path,
                depth: self.depth,
                changes: self.changes,
                tally: self.tally,
                plan_active: &mut plan_active,
                given_names: &mut given_names,
                seen: &mut seen,
                alias_notes: &mut alias_notes,
                alias_failed: &mut alias_failed,
                place,
            })?;
            match step {
                None => break,
                Some(Ok(())) => place += 1,
                Some(Err(MigrateError::Over)) => return Err(de::Error::custom(OVER)),
                Some(Err(err)) => {
                    first_err = Some(err);
                    place += 1;
                }
            }
        }

        if let Some(err) = first_err {
            return Ok(Err(err));
        }

        // If `plan_active` ended shorter than `plan.given.len()`, fall back to `match_names` on
        // the prefix actually given.
        if let Some(plan) = &plan_active
            && place != plan.given.len()
        {
            given_names = plan.given[..place]
                .iter()
                .map(|s| (**s).to_owned())
                .collect();
            plan_active = None;
        }

        if let Some(plan) = plan_active {
            self.changes.bump_plan(&plan);
            for &at in &plan.missing {
                let field = &self.fields[at];
                let part = self
                    .target
                    .field_part_mut(self.is_variant, at as u32)
                    .expect("non-opaque field has a part");
                match set_field_default_at(types, part, field, self.tally) {
                    Ok(()) => {}
                    Err(MigrateError::Over) => return Err(de::Error::custom(OVER)),
                    Err(err) => return Ok(Err(err)),
                }
            }
            return Ok(Ok(()));
        }

        // Flush deferred alias notes / failures for aliases that were NOT shadowed by canonical.
        for (at, &state) in seen.iter().enumerate() {
            if state == SeenField::Alias {
                if let Some(notes) = alias_notes.get_mut(at) {
                    for (p, note) in notes.drain(..) {
                        self.changes.note_at(self.world, p, note);
                    }
                }
                if let Some(err) = alias_failed.get_mut(at).and_then(Option::take) {
                    let field = &self.fields[at];
                    match err {
                        MigrateError::Why(why) => {
                            let field_path = self.changes.child(self.path, &field.name);
                            self.changes.note_at(
                                self.world,
                                field_path,
                                Note::Failed(why, Then::Default),
                            );
                            let part = self
                                .target
                                .field_part_mut(self.is_variant, at as u32)
                                .expect("non-opaque field has a part");
                            match set_field_default_at(types, part, field, self.tally) {
                                Ok(()) => {}
                                Err(MigrateError::Over) => return Err(de::Error::custom(OVER)),
                                Err(err) => return Ok(Err(err)),
                            }
                        }
                        MigrateError::Over => return Err(de::Error::custom(OVER)),
                        other @ MigrateError::Invalid(_) => {
                            return Ok(Err(other.within_step(&field.name)));
                        }
                    }
                }
            }
        }

        let refs: Vec<&str> = given_names.iter().map(String::as_str).collect();
        let plan = self
            .changes
            .match_names(self.world, self.fields, &refs, self.path);
        for &at in &plan.missing {
            let field = &self.fields[at];
            let part = self
                .target
                .field_part_mut(self.is_variant, at as u32)
                .expect("non-opaque field has a part");
            match set_field_default_at(types, part, field, self.tally) {
                Ok(()) => {}
                Err(MigrateError::Over) => return Err(de::Error::custom(OVER)),
                Err(err) => return Ok(Err(err)),
            }
        }
        Ok(Ok(()))
    }
}

struct TextFieldPairSeed<'a, 'm, 't, 'b> {
    world: &'a World,
    fields: &'a [Field],
    is_variant: bool,
    target: &'m mut RowTarget<'t>,
    parent_path: u32,
    depth: u32,
    changes: &'a mut Changes,
    tally: &'a mut Tally<'b>,
    plan_active: &'m mut Option<Arc<MatchedPlan>>,
    given_names: &'m mut Vec<String>,
    seen: &'m mut Vec<SeenField>,
    alias_notes: &'m mut Vec<Vec<(u32, Note)>>,
    alias_failed: &'m mut Vec<Option<MigrateError>>,
    place: usize,
}

impl<'de> DeserializeSeed<'de> for TextFieldPairSeed<'_, '_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_tuple(2, self)
    }
}

impl<'de> Visitor<'de> for TextFieldPairSeed<'_, '_, '_, '_> {
    type Value = std::result::Result<(), MigrateError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a `(field, Text)` pair")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let types = self.world.components.types();
        // Fast path: check key against `plan_active` without allocating a `String` when it hits!
        let mut hit_action: Option<(Option<usize>, u32)> = None;
        let mut missed_key: Option<String> = None;
        seq.next_element_seed(WithStrSeed(|key: &str| {
            if let Some(plan) = &*self.plan_active
                && self.place < plan.given.len()
                && &*plan.given[self.place] == key
            {
                let act = plan.actions[self.place];
                let f_path = act.map_or(0, |at| plan.paths[at]);
                hit_action = Some((act, f_path));
                return Ok(());
            }
            self.tally.charge(key.len()).map_err(|_| OVER)?;
            missed_key = Some(key.to_owned());
            Ok(())
        }))?
        .ok_or_else(|| de::Error::invalid_length(0, &self))?;

        if let Some((action, field_path)) = hit_action {
            let Some(at) = action else {
                seq.next_element_seed(SkipTextSeed {
                    tally: self.tally,
                    depth: self.depth,
                })?
                .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                return Ok(Ok(()));
            };
            let field = &self.fields[at];
            if field.ty.is_opaque(types) {
                seq.next_element_seed(SkipTextSeed {
                    tally: self.tally,
                    depth: self.depth,
                })?
                .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                return Ok(Ok(()));
            }
            let part = self
                .target
                .field_part_mut(self.is_variant, at as u32)
                .expect("non-opaque field has a part");
            let res = seq
                .next_element_seed(TextValueSeed {
                    world: self.world,
                    ty: &field.ty,
                    hints: &field.meta,
                    target: RowTarget::Reflect(part),
                    path: field_path,
                    depth: self.depth,
                    changes: self.changes,
                    tally: self.tally,
                })?
                .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            return match res {
                Ok(()) => Ok(Ok(())),
                Err(MigrateError::Why(why)) => {
                    self.changes
                        .note_at(self.world, field_path, Note::Failed(why, Then::Default));
                    let part = self
                        .target
                        .field_part_mut(self.is_variant, at as u32)
                        .expect("non-opaque field has a part");
                    Ok(set_field_default_at(types, part, field, self.tally))
                }
                Err(MigrateError::Over) => Err(de::Error::custom(OVER)),
                Err(err) => Ok(Err(err.within_step(&field.name))),
            };
        }

        // Uncached (row 0) or cache miss: transition out of `plan_active` if needed.
        if let Some(plan) = self.plan_active.take() {
            self.seen.resize(self.fields.len(), SeenField::Empty);
            *self.given_names = plan.given[..self.place]
                .iter()
                .map(|s| (**s).to_owned())
                .collect();
            for &act in &plan.actions[..self.place] {
                if let Some(at) = act {
                    self.seen[at] = SeenField::Canonical;
                }
            }
        } else if self.seen.is_empty() && !self.fields.is_empty() {
            self.seen.resize(self.fields.len(), SeenField::Empty);
        }

        let key = missed_key.expect("missed key recorded");
        let found = self
            .fields
            .iter()
            .enumerate()
            .find(|(_, f)| *f.name == key)
            .map(|(at, _)| (at, false))
            .or_else(|| {
                self.fields
                    .iter()
                    .enumerate()
                    .find(|(_, f)| f.aliases.contains(&key.as_str()))
                    .map(|(at, _)| (at, true))
            });
        self.given_names.push(key);

        let Some((at, is_alias)) = found else {
            seq.next_element_seed(SkipTextSeed {
                tally: self.tally,
                depth: self.depth,
            })?
            .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            return Ok(Ok(()));
        };

        let should_write = match (self.seen[at], is_alias) {
            (SeenField::Empty, _) => true,
            (SeenField::Alias, false) => true,
            (SeenField::Alias, true) | (SeenField::Canonical, _) => false,
        };
        if !should_write || self.fields[at].ty.is_opaque(types) {
            if !is_alias && self.seen[at] == SeenField::Alias {
                self.seen[at] = SeenField::Canonical;
            }
            seq.next_element_seed(SkipTextSeed {
                tally: self.tally,
                depth: self.depth,
            })?
            .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            return Ok(Ok(()));
        }

        let field = &self.fields[at];
        let field_path = self.changes.child(self.parent_path, &field.name);
        let prev_recording = if is_alias {
            self.changes.recording.replace(Vec::new())
        } else {
            None
        };
        let part = self
            .target
            .field_part_mut(self.is_variant, at as u32)
            .expect("non-opaque field has a part");
        let next = seq.next_element_seed(TextValueSeed {
            world: self.world,
            ty: &field.ty,
            hints: &field.meta,
            target: RowTarget::Reflect(part),
            path: field_path,
            depth: self.depth,
            changes: self.changes,
            tally: self.tally,
        });
        let recorded = if is_alias {
            let notes = self.changes.recording.take().unwrap_or_default();
            self.changes.recording = prev_recording;
            notes
        } else {
            Vec::new()
        };
        let res = next?.ok_or_else(|| de::Error::invalid_length(1, &self))?;

        if is_alias {
            self.seen[at] = SeenField::Alias;
            if self.alias_notes.len() < self.fields.len() {
                self.alias_notes.resize_with(self.fields.len(), Vec::new);
                self.alias_failed.resize_with(self.fields.len(), || None);
            }
            self.alias_notes[at] = recorded;
            return match res {
                Ok(()) => Ok(Ok(())),
                Err(MigrateError::Over) => Err(de::Error::custom(OVER)),
                Err(err) => {
                    self.alias_failed[at] = Some(err);
                    Ok(Ok(()))
                }
            };
        }

        self.seen[at] = SeenField::Canonical;
        match res {
            Ok(()) => Ok(Ok(())),
            Err(MigrateError::Why(why)) => {
                self.changes
                    .note_at(self.world, field_path, Note::Failed(why, Then::Default));
                let part = self
                    .target
                    .field_part_mut(self.is_variant, at as u32)
                    .expect("non-opaque field has a part");
                Ok(set_field_default_at(types, part, field, self.tally))
            }
            Err(MigrateError::Over) => Err(de::Error::custom(OVER)),
            Err(err) => Ok(Err(err.within_step(&field.name))),
        }
    }
}

/// Charges `tally`, before an opaque component's load reads `state`, for what the load takes.
///
/// That is what it builds on the way, given back once the row is built, and the state's length,
/// the most the component holds on the heap ([`Component::load_opaque`]). Its room in its column is
/// the row's charge.
///
/// Fails with `snapshot.too_large` past the budget.
pub(super) fn charge_opaque(state: &str, tally: &mut Tally<'_>) -> Result<()> {
    tally.charge(state.len().saturating_mul(OPAQUE_LOAD))?;
    tally.keep(state.len())
}

/// `x` as an integer, if it's exactly one. A cast that rounds or saturates gives another integer.
pub(super) fn whole(x: f64) -> Option<i128> {
    let n = x as i128;
    (n as f64 == x).then_some(n)
}

/// Refuses a type's `name` unless it's a word, because a snapshot's lines split at whitespace.
pub(super) fn one_word(name: &str) -> Result<()> {
    if !name.is_empty() && !name.contains(char::is_whitespace) {
        return Ok(());
    }
    Err(Error::new(
        codes::SNAPSHOT_BAD_NAME,
        format!("`{name}` isn't a name a snapshot writes, which is a word, without whitespace"),
    ))
}

/// Refuses `text` if it breaks the line. `what` keeps `text` on a snapshot's line.
pub(super) fn one_line(text: &str, what: &str) -> Result<()> {
    if !text.contains(['\n', '\r']) {
        return Ok(());
    }
    Err(Error::new(
        codes::SNAPSHOT_LINE_BREAK,
        format!("{what} writes a line break, which would end its line of the snapshot"),
    ))
}

/// How many levels `value` nests, counted as [`MAX_DEPTH`] counts.
fn depth(value: &Value) -> u32 {
    let inner = match value {
        Value::Option(Some(value)) => depth(value),
        Value::List(items) => items.iter().map(depth).max().unwrap_or(0),
        Value::Struct(fields) | Value::Variant(_, fields) => {
            let depths = fields.iter().map(|(_, value)| depth(value));
            depths.max().unwrap_or(0)
        }
        _ => 0,
    };
    1 + inner
}

// The tests save worlds, and only development builds do.
#[cfg(all(test, feature = "dev"))]
mod tests {
    use gg_core::math::{DVec3, Vec2, Vec3};

    use super::*;
    use crate::ecs::WorldHash;
    use crate::ecs::hierarchy::tests::check_links;
    use crate::ecs::id::{check_ids, vacated};
    use crate::ecs::ops::tests::{Sealed, fixture};
    use crate::ecs::{Log, Operation, Saved, Writable};
    use crate::reflect::fixtures::{Everything, same_snapshots, snapshot};
    use crate::{Component, Reflect, Transform};
    use gg_renderer::Sprite;

    // A game's own codes, as the tests' saved types stand in for a game's.
    gg_diag::codes! {
        /// A saved count that doesn't read.
        TEST_COUNT = "test.count";
        /// A kept number that doesn't read.
        TEST_KEPT = "test.kept";
        /// Saved values that don't read.
        TEST_VALUES = "test.values";
    }

    fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
        (1..).zip(text.lines())
    }

    /// What a world holds that a refused load leaves as it was: its serial, its text with its saved
    /// resources, and its hash.
    fn held(world: &World) -> (u64, String, WorldHash) {
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        (world.serial, text, world.hash())
    }

    /// The fixture's types in its registration order, `from`'s assets, and saved [`Count`].
    fn fixture_types(seed: u64, from: &World) -> World {
        let mut world = World::seeded(seed);
        let registered = [
            world.register::<Transform>(),
            world.register::<Sprite>(),
            world.register::<Everything>(),
            world.register::<Sealed>(),
        ];
        registered
            .into_iter()
            .for_each(|done| done.expect("registered"));
        world.assets = from.assets.clone();
        world.register_saved::<Count>().expect("saved");
        world
    }

    /// Panics unless `saved` loads from its bytes ([`World::save_packed`]) as from its text, into
    /// worlds `into` makes: the same changes, slots, tables, rows, values and hash.
    fn packed_alike(saved: &World, into: impl Fn() -> World, opaque: bool) {
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");
        let mut from_text = into();
        let text_changes = from_text.load_whole(lines(&text), opaque).expect("loaded");
        let mut from_bytes = into();
        let changes = from_bytes.load_packed(&bytes, opaque).expect("loaded");
        let notes = |changes: &Changes| -> Vec<(String, u64)> {
            let notes = changes.iter();
            notes
                .map(|(change, count)| (change.to_owned(), count))
                .collect()
        };
        assert_eq!(notes(&changes), notes(&text_changes));
        assert_eq!(changes.redrawn(), text_changes.redrawn());
        let [from_text_text, from_bytes_text] = [&from_text, &from_bytes].map(|world| {
            let mut text = String::new();
            world.save_whole(&mut text).expect("saved");
            text
        });
        assert_eq!(from_bytes_text, from_text_text);
        assert_eq!(from_bytes.meta, from_text.meta, "the slots");
        assert_eq!(from_bytes.free, from_text.free, "the free slots");
        assert_eq!(from_bytes.hash(), from_text.hash());
        assert_eq!(from_bytes.hash_afresh(None), from_text.hash());
        check_ids(&from_bytes);
        check_links(&from_bytes);
        // Within a world from another run's budget, each loads as unbounded.
        let mut within = [into(), into()];
        let budgets = [Budget::another_run(), Budget::another_run()];
        let within_changes = [
            within[0].load_whole_within(lines(&text), opaque, &budgets[0]),
            within[1].load_packed_within(&bytes, opaque, &budgets[1]),
        ]
        .map(|changes| notes(&changes.expect("loaded within")));
        assert_eq!(within_changes, [notes(&text_changes), notes(&text_changes)]);
        for world in &within {
            let mut text = String::new();
            world.save_whole(&mut text).expect("saved");
            assert_eq!(text, from_text_text);
            assert_eq!(world.hash(), from_text.hash());
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Count(u32);

    impl Saved for Count {
        const NAME: &'static str = "Count";

        fn save(&self, _: &World) -> Result<String> {
            Ok(self.0.to_string())
        }

        fn load(text: &str, _: &World) -> Result<Self> {
            let count = text
                .parse()
                .map_err(|_| Error::new(TEST_COUNT, "not a count"));
            count.map(Self)
        }
    }

    /// A loaded world equals the saved one.
    ///
    /// The slots, generations, free order, handles, IDs, tables, rows, values, hierarchy, ID
    /// stream, saved resources and hash match. Later spawns give the same handles and IDs.
    #[test]
    fn a_world_loaded_from_its_file_is_the_world_saved() {
        let mut x = fixture();
        // Opaque as a whole, and keeps nothing.
        x.world.despawn(x.g).expect("alive");
        // Slots freed, and one taken again, at its next generation.
        let [one, two] = [0, 1].map(|_| x.world.spawn(Transform::IDENTITY));
        x.world.despawn(one).expect("alive");
        x.world.despawn(two).expect("alive");
        x.world.spawn(Transform::IDENTITY);
        x.world.register_saved::<Count>().expect("saved");
        x.world.insert_resource(Count(3));
        let mut text = String::new();
        x.world.save_whole(&mut text).expect("saved");
        packed_alike(
            &x.world,
            || {
                let mut world = fixture_types(99, &x.world);
                world.insert_resource(Count(0));
                world.insert_resource("loaded");
                world
            },
            true,
        );
        let mut loaded = fixture_types(99, &x.world);
        // Resources as layers make them. The file's resource replaces the world's of its type, and
        // others stay.
        loaded.insert_resource(Count(0));
        loaded.insert_resource("loaded");
        let changes = loaded.load_whole(lines(&text), true).expect("loaded");
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(loaded.resource::<&str>(), Some(&"loaded"));
        for world in [&x.world, &loaded] {
            check_ids(world);
            check_links(world);
        }
        assert_eq!(loaded.hash(), x.world.hash());
        assert_eq!(loaded.meta, x.world.meta, "the slots");
        assert_eq!(loaded.free, x.world.free, "the free slots");
        assert_eq!(loaded.entity_ids, x.world.entity_ids, "the IDs");
        assert_eq!(loaded.stream, x.world.stream, "the stream");
        let tables = |world: &World| -> Vec<(Box<[ComponentId]>, Vec<Entity>)> {
            let tables = world.tables.iter();
            tables
                .map(|table| (table.components().into(), table.entities().to_vec()))
                .collect()
        };
        assert_eq!(
            tables(&loaded),
            tables(&x.world),
            "the tables and their rows"
        );
        assert!(same_snapshots(&snapshot(&loaded), &snapshot(&x.world)));
        assert_eq!(loaded.resource::<Count>(), Some(&Count(3)));
        assert_ne!(loaded.serial, x.world.serial, "another world");
        for world in [&mut x.world, &mut loaded] {
            world.spawn((Transform::IDENTITY, Sprite::default()));
        }
        assert_eq!(loaded.hash(), x.world.hash(), "a spawn after");
        assert_eq!(loaded.entity_ids, x.world.entity_ids, "a spawn after");
    }

    /// Slots a log keeps vacant for undo are freed, because no log in the loaded world gives them
    /// back.
    #[test]
    fn the_slots_a_log_kept_are_freed() {
        let mut x = fixture();
        x.world.despawn(x.g).expect("alive");
        let mut log = Log::default();
        let delete = Operation::Delete { entity: x.id(x.b) };
        log.apply(&mut x.world, delete).expect("deleted");
        let kept = vacated(&x.world);
        assert!(kept > 0, "the delete keeps slots");
        let mut text = String::new();
        x.world.save_whole(&mut text).expect("saved");
        packed_alike(&x.world, || fixture_types(1, &x.world), true);
        let mut loaded = fixture_types(1, &x.world);
        loaded.load_whole(lines(&text), true).expect("loaded");
        assert_eq!(vacated(&loaded), 0);
        assert_eq!(loaded.free.len(), x.world.free.len() + kept);
        assert_eq!(loaded.hash(), x.world.hash());
        check_ids(&loaded);
    }

    /// [`World::load_whole_keeping_vacant_within`] leaves log-vacant slots out of the free list so
    /// subsequent spawns take the same slots and hashes as the source world.
    #[test]
    fn keeping_vacant_slots_preserves_the_free_list_for_spawns() {
        let mut x = fixture();
        x.world.despawn(x.g).expect("alive");
        let mut log = Log::default();
        let delete = Operation::Delete { entity: x.id(x.b) };
        log.apply(&mut x.world, delete).expect("deleted");
        let kept = vacated(&x.world);
        assert!(kept > 0, "the delete keeps slots");
        let mut text = String::new();
        x.world.save_whole(&mut text).expect("saved");

        let mut loaded = fixture_types(1, &x.world);
        loaded
            .load_whole_keeping_vacant_within(lines(&text), true, &Budget::default())
            .expect("loaded");
        assert_eq!(vacated(&loaded), kept);
        assert_eq!(loaded.free, x.world.free);
        assert_eq!(loaded.hash(), x.world.hash());

        // Spawning more entities than the free list holds takes identical slots in both worlds.
        for _ in 0..x.world.free.len() + kept + 2 {
            let a = x.world.spawn((Transform::IDENTITY, Sprite::default()));
            let b = loaded.spawn((Transform::IDENTITY, Sprite::default()));
            assert_eq!(a, b);
        }
        assert_eq!(loaded.hash(), x.world.hash());
        // `loaded` keeps vacant slots out of `free` without an undo log (`kept` is empty),
        // and `renew()` releases those vacant slots back to `free`.
        assert_eq!(vacated(&loaded), kept);
        crate::WorldInternal::renew(&mut loaded);
        assert_eq!(vacated(&loaded), 0);
        check_ids(&loaded);
    }

    /// A component as saved; [`After`] replaces it.
    #[derive(Clone, crate::Component)]
    #[reflect(name = "Shape")]
    struct Before {
        a: f32,
        b: u32,
        c: String,
        mode: OldMode,
        at: [Vec2; 2],
        path: Vec<Vec2>,
        turn: Quat,
        big: u64,
        far: Vec3,
    }

    #[derive(Clone, crate::Reflect)]
    #[reflect(name = "Mode")]
    enum OldMode {
        Idle,
        Gone(u8),
    }

    /// [`Before`] as its type changed.
    ///
    /// - its fields reordered, one dropped and one added;
    /// - a number widened;
    /// - a variant gone;
    /// - an array longer, under bounds;
    /// - a list's elements of another kind;
    /// - a number taken by a type that can't hold it exactly;
    /// - a vector widened, like a translation was;
    /// - its rotation as it was, but written off unit length.
    #[derive(Clone, Debug, PartialEq, crate::Component)]
    #[reflect(name = "Shape")]
    struct After {
        b: u64,
        a: f64,
        #[reflect(default = Vec2::new(1.0, 2.0))]
        d: Vec2,
        mode: NewMode,
        #[reflect(min = 1.5)]
        at: [Vec2; 3],
        path: Vec<Vec3>,
        turn: Quat,
        big: f64,
        far: DVec3,
    }

    #[derive(Clone, Debug, PartialEq, crate::Reflect)]
    #[reflect(name = "Mode")]
    enum NewMode {
        Idle,
        Kept,
    }

    /// A component whose type changed is matched by field and variant names. Each change is said
    /// once with its count, at any values. A component whose type is gone is left out, and its
    /// entity goes on.
    #[test]
    fn a_component_whose_type_changed_is_matched_by_its_fields_names() {
        let mut saved = World::seeded(3);
        let before = |mode, path| Before {
            a: 1.5,
            b: 7,
            c: "dropped".to_owned(),
            mode,
            at: [Vec2::splat(2.0), Vec2::splat(3.0)],
            path,
            turn: Quat::from_xyzw(0.0, 0.0, 0.0, 2.0),
            big: u64::MAX,
            far: Vec3::new(1.0e6, 0.1, -2.5),
        };
        let kept = saved.spawn((
            Transform::IDENTITY,
            before(OldMode::Idle, vec![Vec2::X, Vec2::Y]),
        ));
        let gone = saved.spawn((
            Transform::IDENTITY,
            before(OldMode::Gone(3), vec![Vec2::ONE]),
        ));
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let changed = || {
            let mut world = World::seeded(4);
            world.register::<After>().expect("registered");
            world.register::<Transform>().expect("registered");
            world
        };
        packed_alike(&saved, changed, true);
        let unchanged = || {
            let mut world = World::seeded(4);
            world.register::<Before>().expect("registered");
            world.register::<Transform>().expect("registered");
            world
        };
        packed_alike(&saved, unchanged, true);
        let without = || {
            let mut world = World::seeded(5);
            world.register::<Transform>().expect("registered");
            world
        };
        packed_alike(&saved, without, true);
        let mut loaded = World::seeded(4);
        loaded.register::<After>().expect("registered");
        loaded.register::<Transform>().expect("registered");
        let changes = loaded.load_whole(lines(&text), true).expect("loaded");
        let after = |mode| After {
            b: 7,
            a: 1.5,
            d: Vec2::new(1.0, 2.0),
            mode,
            at: [Vec2::splat(2.0), Vec2::splat(3.0), Vec2::splat(1.5)],
            path: Vec::new(),
            turn: Quat::IDENTITY,
            big: 0.0,
            far: DVec3::new(1.0e6, f64::from(0.1f32), -2.5),
        };
        assert_eq!(loaded.get::<After>(kept), Some(&after(NewMode::Idle)));
        assert_eq!(loaded.get::<After>(gone), Some(&after(NewMode::Idle)));
        let changes: Vec<(String, u64)> = (changes.iter())
            .map(|(change, count)| (change.to_owned(), count))
            .collect();
        let want = [
            ("`Shape.a`: its `F32` taken as an `F64`", 2),
            (
                "`Shape.at`: it had 2 elements where its type holds 3, matched by their places",
                2,
            ),
            (
                "`Shape.big`: it's no longer a number its type holds, so it takes its default",
                2,
            ),
            (
                "`Shape.c`: dropped, since its type no longer has a field of that name",
                2,
            ),
            ("`Shape.d`: added, at its default", 2),
            ("`Shape.far`: its `Vec3` taken as a `DVec3`", 2),
            (
                "`Shape.mode`: its type no longer has a variant `Gone`, so it takes its default",
                1,
            ),
            (
                "`Shape.path[..]`: its `Vec2` is no longer of its type's kind, so it's dropped",
                3,
            ),
            (
                "`Shape.turn`: it wasn't a unit quaternion, so it's normalized",
                2,
            ),
            (
                "`Shape`: its fields are in another order, matched by name",
                2,
            ),
        ];
        let want: Vec<(String, u64)> = (want.iter())
            .map(|&(change, count)| (change.to_owned(), count))
            .collect();
        assert_eq!(changes, want);
        // A world without the type.
        let mut without = World::seeded(5);
        without.register::<Transform>().expect("registered");
        let changes = without.load_whole(lines(&text), true).expect("loaded");
        let left_out: Vec<_> = changes.iter().collect();
        assert_eq!(
            left_out,
            [("`Shape`: left out, since no type has its name", 2)]
        );
        assert_eq!(without.get::<Transform>(kept), Some(&Transform::IDENTITY));
        check_ids(&without);
    }

    /// A component as saved before its fields were renamed; [`Renamed`] replaces it.
    #[derive(Clone, crate::Component)]
    #[reflect(name = "Renamed")]
    struct Unrenamed {
        velocity: f32,
        keep: u32,
        old: u8,
        new: u8,
    }

    /// [`Unrenamed`] with `velocity` renamed `speed`, and `old` an alias of a field whose name is
    /// given too.
    #[derive(Clone, Debug, PartialEq, crate::Component)]
    struct Renamed {
        #[reflect(alias = "velocity")]
        speed: f32,
        keep: u32,
        #[reflect(alias = "old")]
        new: u8,
    }

    /// A field saved under a name its type keeps as an alias takes its value, as from a snapshot
    /// written before a rebuild that renamed it. Nothing is said of the rename. A value given
    /// under an alias beside the field's own name is dropped.
    #[test]
    fn a_renamed_field_takes_the_value_saved_under_its_alias() {
        let mut saved = World::seeded(3);
        let unrenamed = Unrenamed {
            velocity: 2.5,
            keep: 7,
            old: 1,
            new: 9,
        };
        let entity = saved.spawn((Transform::IDENTITY, unrenamed));
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let renamed = || {
            let mut world = World::seeded(4);
            world.register::<Renamed>().expect("registered");
            world.register::<Transform>().expect("registered");
            world
        };
        packed_alike(&saved, renamed, true);
        let mut loaded = renamed();
        let changes = loaded.load_whole(lines(&text), true).expect("loaded");
        let renamed = Renamed {
            speed: 2.5,
            keep: 7,
            new: 9,
        };
        assert_eq!(loaded.get::<Renamed>(entity), Some(&renamed));
        let changes: Vec<_> = changes.iter().collect();
        let dropped = "`Renamed.old`: dropped, since its type no longer has a field of that name";
        assert_eq!(changes, [(dropped, 1)]);
    }

    /// [`Wide`] as saved: with 8 fields it no longer has, and none of its own.
    #[derive(Clone, Default, crate::Component)]
    #[reflect(name = "Wide")]
    struct Narrow {
        s: u32,
        t: u32,
        u: u32,
        v: u32,
        w: u32,
        x: u32,
        y: u32,
        z: u32,
    }

    /// A component of 8 fields.
    #[derive(Clone, Debug, Default, PartialEq, crate::Component)]
    struct Wide {
        a: u32,
        b: u32,
        c: u32,
        d: u32,
        e: u32,
        f: u32,
        g: u32,
        h: u32,
    }

    /// `rows` entities, each with a [`Narrow`] if `narrow`, else a [`Wide`].
    fn wide_or_narrow(rows: u32, narrow: bool) -> World {
        let mut world = World::seeded(3);
        for z in 0..rows {
            match narrow {
                true => world.spawn(Narrow {
                    s: z,
                    z,
                    ..Narrow::default()
                }),
                false => world.spawn(Wide {
                    a: z,
                    h: z,
                    ..Wide::default()
                }),
            };
        }
        world
    }

    /// A world [`Wide`] is registered in.
    fn widened() -> World {
        let mut world = World::seeded(4);
        world.register::<Wide>().expect("registered");
        world
    }

    fn noted(changes: &Changes) -> Vec<(String, u64)> {
        let notes = changes.iter();
        notes
            .map(|(change, count)| (change.to_owned(), count))
            .collect()
    }

    /// A saved struct's fields are matched to its type's once a column, from text and from bytes.
    /// So a note made again is counted, not formatted again.
    ///
    /// Here 10,000 values of `Wide`, saved with 8 fields it no longer has, each note its own 8
    /// fields added and those 8 dropped. Each note is formatted once from text, and once for each
    /// of the 3 chunks of rows from bytes.
    #[test]
    fn a_column_s_structs_match_their_fields_once() {
        const ROWS: u32 = 10_000;
        let saved = wide_or_narrow(ROWS, true);
        packed_alike(&saved, widened, true);
        let added = ["a", "b", "c", "d", "e", "f", "g", "h"]
            .map(|field| format!("`Wide.{field}`: added, at its default"));
        let dropped = ["s", "t", "u", "v", "w", "x", "y", "z"].map(|field| {
            format!("`Wide.{field}`: dropped, since its type no longer has a field of that name")
        });
        let mut want: Vec<(String, u64)> = (added.into_iter())
            .chain(dropped)
            .map(|note| (note, u64::from(ROWS)))
            .collect();
        want.sort();
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let mut loaded = widened();
        let changes = loaded.load_whole(lines(&text), true).expect("loaded");
        assert_eq!(noted(&changes), want);
        assert_eq!(changes.formatted, 16, "from text");
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");
        let changes = widened().load_packed(&bytes, true).expect("loaded");
        assert_eq!(noted(&changes), want);
        assert_eq!(changes.formatted, 16 * 3, "from bytes");
        let wide = loaded.query::<&Wide>().collect::<Vec<_>>();
        assert_eq!(wide.len(), ROWS as usize);
        assert!(wide.iter().all(|&wide| *wide == Wide::default()));
    }

    /// [`Wide`] as saved: with none of its fields.
    #[derive(Clone, crate::Component)]
    #[reflect(name = "Wide")]
    struct Bare {}

    /// Prints how long a load takes a byte read of values that each note what they changed,
    /// beside one of values that note nothing. From text, it's at most 1.4 times as long, where a
    /// busy M5 Max measured 0.8 to 1.2 times, and 1.9 times when each note was formatted. In
    /// release:
    /// `cargo test -p gg-engine --features dev --release --lib noting_values -- --ignored
    /// --nocapture`.
    ///
    /// The values are 200,000 [`Wide`]s, saved as [`Bare`]s, which give none of its 8 fields and
    /// so note 8 changes each, or as they are. Each time is the least of three, because others'
    /// work on the machine only slows a run. From bytes, values as they are aren't matched to their
    /// type, and load far faster: that's printed, not compared.
    ///
    /// It measures a narrow type only. A wider one notes at up to about 3 times as long a byte, as
    /// ARCHITECTURE.md's Trust says, so it would fail the 1.4.
    #[test]
    #[ignore = "a measure, for release builds"]
    fn noting_values_load_near_the_speed_of_others() {
        use std::time::Instant;

        const ROWS: u32 = 200_000;
        let least = |run: &dyn Fn() -> f64| (0..3).map(|_| run()).fold(f64::MAX, f64::min);
        let timed = |load: &dyn Fn(&mut World, &Budget) -> Result<Changes>, noting: bool| {
            least(&|| {
                let mut world = widened();
                let budget = Budget::another_run();
                let start = Instant::now();
                let changes = load(&mut world, &budget);
                let took = start.elapsed().as_secs_f64();
                assert_eq!(changes.expect("loaded").is_empty(), !noting);
                took
            })
        };
        let mut per_byte = [0.0; 2];
        for (at, noting) in [true, false].into_iter().enumerate() {
            let mut saved = World::seeded(3);
            for a in 0..ROWS {
                match noting {
                    true => saved.spawn(Bare {}),
                    false => saved.spawn(Wide {
                        a,
                        ..Wide::default()
                    }),
                };
            }
            let mut text = String::new();
            saved.save_whole(&mut text).expect("saved");
            let mut bytes = Vec::new();
            saved.save_packed(&mut bytes, None, false).expect("saved");
            let read = |world: &mut World, budget: &Budget| {
                world.load_whole_within(lines(&text), true, budget)
            };
            let from_text = timed(&read, noting);
            let read =
                |world: &mut World, budget: &Budget| world.load_packed_within(&bytes, true, budget);
            let from_bytes = timed(&read, noting);
            per_byte[at] = from_text * 1e9 / text.len() as f64;
            eprintln!(
                "{}: from text {:5.1} ns a byte, {:5.0} a value; from bytes {:5.1} ns a byte, \
                 {:5.0} a value",
                if noting { "noting" } else { "plain " },
                per_byte[at],
                from_text * 1e9 / f64::from(ROWS),
                from_bytes * 1e9 / bytes.len() as f64,
                from_bytes * 1e9 / f64::from(ROWS),
            );
        }
        let times = per_byte[0] / per_byte[1];
        eprintln!("From text, noting takes {times:4.2} times as long a byte");
        assert!(times <= 1.4, "{times:.2} times as long a byte");
    }

    /// Opaque as a whole, keeping its state in snapshots.
    #[derive(Clone, Debug, PartialEq, Reflect)]
    #[reflect(opaque)]
    struct Kept(u32);

    impl Component for Kept {
        fn save_opaque(&self) -> Option<String> {
            Some(self.0.to_string())
        }

        fn load_opaque(text: &str) -> Result<Self> {
            let kept = text
                .parse()
                .map_err(|_| Error::new(TEST_KEPT, "not a number"));
            kept.map(Self)
        }
    }

    impl Writable for Kept {}

    /// An opaque component comes back from what it keeps only into a world with the assets it was
    /// saved with. Otherwise it's left out, like one that keeps nothing.
    #[test]
    fn what_is_opaque_comes_back_only_where_the_assets_are_the_same() {
        let mut saved = World::seeded(6);
        let entity = saved.spawn((Transform::IDENTITY, Kept(42), Sealed(7)));
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let registered = || {
            let mut world = World::seeded(7);
            world.register::<Transform>().expect("registered");
            world.register::<Kept>().expect("registered");
            world.register::<Sealed>().expect("registered");
            world
        };
        packed_alike(&saved, registered, true);
        packed_alike(&saved, registered, false);
        let mut same = registered();
        let changes = same.load_whole(lines(&text), true).expect("loaded");
        assert_eq!(same.get::<Kept>(entity), Some(&Kept(42)));
        assert_eq!(same.get::<Sealed>(entity), None);
        let left_out: Vec<_> = changes.iter().collect();
        assert_eq!(
            left_out,
            [(
                "`Sealed`: it's opaque, and keeps nothing, so it's left out",
                1
            )]
        );
        let mut other = registered();
        let changes = other.load_whole(lines(&text), false).expect("loaded");
        assert_eq!(other.get::<Kept>(entity), None);
        assert_eq!(other.get::<Transform>(entity), Some(&Transform::IDENTITY));
        assert!(
            changes
                .iter()
                .any(|(change, _)| change.starts_with("`Kept`: the layers added other assets"))
        );
    }

    /// Worlds of random edits load from their bytes as from their text, in chunks of rows.
    #[test]
    fn bytes_load_as_text_does() {
        let mut x = fixture();
        for n in 0..5_000 {
            let at = Transform::from_translation(DVec3::splat(f64::from(n)));
            x.world.spawn((at, Sprite::default()));
        }
        let mut log = Log::default();
        let mut rng = crate::ecs::tests::Rng(5);
        for step in 0..300 {
            let operation = crate::ecs::log::tests::random(&x.world, &mut rng, step);
            let _ = log.apply(&mut x.world, operation);
            if step % 60 == 0 {
                packed_alike(&x.world, || fixture_types(2, &x.world), true);
                packed_alike(&x.world, || fixture_types(2, &x.world), false);
            }
        }
    }

    /// Bytes that don't make a world are refused, changing nothing.
    #[test]
    fn bytes_that_dont_make_a_world_are_refused() {
        let mut x = fixture();
        // Opaque as a whole, and keeps nothing, so a load leaves it out.
        x.world.despawn(x.g).expect("alive");
        let mut bytes = Vec::new();
        x.world.save_packed(&mut bytes, None, false).expect("saved");
        let mut other_version = bytes.clone();
        other_version[0] = 0;
        let mut longer = bytes.clone();
        longer.push(0);
        for (bytes, code) in [
            (&bytes[..bytes.len() - 1], "snapshot.syntax"),
            (&bytes[..bytes.len() / 2], "snapshot.syntax"),
            (&other_version[..], "snapshot.syntax"),
            (&longer[..], "snapshot.syntax"),
            (&[][..], "snapshot.syntax"),
        ] {
            let mut world = fixture_types(3, &x.world);
            let serial = world.serial;
            let error = world.load_packed(bytes, true).expect_err("refused");
            assert_eq!(error.code(), code, "{error}");
            assert_eq!(world.serial, serial, "unchanged");
        }
        let mut world = fixture_types(3, &x.world);
        world.load_packed(&bytes, true).expect("loaded");
        assert_eq!(world.hash(), x.world.hash());
    }

    /// Bytes whose counts of empty values would build far more than they hold are refused past the
    /// budget, changing nothing. Unbounded, as the run's own files load, they load.
    ///
    /// A table names `Transform`, typed as lists of lists of an empty struct. Its row's 31 bytes
    /// count ten lists of 65,536: 655,360 values.
    #[test]
    fn bytes_that_build_past_the_budget_are_refused() {
        let mut bytes = vec![1];
        bytes.extend_from_slice(&1u64.to_le_bytes());
        // One slot; no generations, free slots or vacant ones.
        bytes.extend_from_slice(&[1, 0, 0, 0]);
        // A schema of one type: `Empty`, a struct of no fields.
        bytes.extend_from_slice(&[1, 5]);
        bytes.extend_from_slice(b"Empty");
        bytes.extend_from_slice(&[0, 0]);
        // One table of one type, `Transform`, typed `List(List(Named(0)))`, and one row: slot 0.
        bytes.extend_from_slice(&[1, 1, 9]);
        bytes.extend_from_slice(b"Transform");
        bytes.extend_from_slice(&[16, 16, 18, 0, 1, 0]);
        bytes.extend_from_slice(&1u64.to_le_bytes());
        // One chunk of 31 bytes.
        bytes.extend_from_slice(&[1, 31, 10]);
        for _ in 0..10 {
            bytes.extend_from_slice(&[0x80, 0x80, 0x04]);
        }
        // No opaque state, children or resources.
        bytes.extend_from_slice(&[0, 0, 0]);
        let mut world = World::seeded(3);
        world.register::<Transform>().expect("registered");
        let before = held(&world);
        let budget = Budget::new(1 << 20);
        let error = (world.load_packed_within(&bytes, true, &budget)).expect_err("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        assert!(error.to_string().starts_with("byte "), "{error}");
        assert!(held(&world) == before, "unchanged");
        let changes = world.load_packed(&bytes, true).expect("loaded");
        let notes: Vec<_> = changes.iter().collect();
        assert!(
            notes
                .iter()
                .all(|(note, _)| note.starts_with("`Transform`")),
            "{notes:?}"
        );
    }

    /// Bytes whose rows each rebuild large trees, row after row, are refused once what the load
    /// builds and drops on the way passes its bound, changing nothing. Each row alone fits the
    /// budget.
    ///
    /// A table names `Transform`, typed as lists of lists of an empty struct, so its rows load one
    /// at a time. Each row's 31 bytes count ten lists of 65,536: 30 MiB of trees.
    #[test]
    fn bytes_that_rebuild_trees_row_after_row_are_refused() {
        let rows = 8u8;
        let mut bytes = vec![1];
        bytes.extend_from_slice(&1u64.to_le_bytes());
        // Eight slots; no generations, free slots or vacant ones.
        bytes.extend_from_slice(&[rows, 0, 0, 0]);
        // A schema of one type: `Empty`, a struct of no fields.
        bytes.extend_from_slice(&[1, 5]);
        bytes.extend_from_slice(b"Empty");
        bytes.extend_from_slice(&[0, 0]);
        // One table of one type, `Transform`, typed `List(List(Named(0)))`, and its rows' slots
        // and IDs.
        bytes.extend_from_slice(&[1, 1, 9]);
        bytes.extend_from_slice(b"Transform");
        bytes.extend_from_slice(&[16, 16, 18, 0, rows]);
        bytes.extend(0..rows);
        for id in 1..=u64::from(rows) {
            bytes.extend_from_slice(&id.to_le_bytes());
        }
        // One chunk of 248 bytes, 31 a row.
        bytes.extend_from_slice(&[1, 248, 1]);
        let chunk = bytes.len();
        let row: Vec<u8> = std::iter::once(10)
            .chain([0x80, 0x80, 0x04].repeat(10))
            .collect();
        bytes.extend(row.repeat(usize::from(rows)));
        // No opaque state, children or resources.
        bytes.extend_from_slice(&[0, 0, 0]);
        let mut world = World::seeded(3);
        world.register::<Transform>().expect("registered");
        let before = held(&world);
        let budget = Budget::new(64 << 20);
        let error = (world.load_packed_within(&bytes, true, &budget)).expect_err("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        assert!(error.to_string().contains("builds and drops"), "{error}");
        // The columns' pass builds the first row, and the rows read one at a time pass the bound at
        // the second.
        let place = format!("byte {}: ", chunk + 31);
        assert!(error.to_string().starts_with(&place), "{error}");
        assert!(held(&world) == before, "unchanged");
        let changes = world.load_packed(&bytes, true).expect("loaded");
        let left_out: u64 = changes.iter().map(|(_, count)| count).sum();
        assert_eq!(left_out, u64::from(rows), "{changes:?}");
    }

    /// A row whose values would build far more than its text is refused past the budget before
    /// it's parsed, changing nothing.
    #[test]
    fn a_row_that_builds_past_the_budget_is_refused() {
        let mut saved = World::seeded(8);
        saved.spawn(Transform::IDENTITY);
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let (at, row) = (lines(&text).find(|(_, line)| line.starts_with("row "))).expect("a row");
        let values = row.find("List(").expect("its values");
        let nones = vec!["None"; 100_000].join(", ");
        let text = text.replace(row, &format!("{}List([List([{nones}])])", &row[..values]));
        let mut world = World::seeded(9);
        world.register::<Transform>().expect("registered");
        let before = held(&world);
        let budget = Budget::new(1 << 20);
        let error = (world.load_whole_within(lines(&text), true, &budget)).expect_err("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        let place = format!("line {at}: ");
        assert!(error.to_string().starts_with(&place), "{error}");
        assert!(held(&world) == before, "unchanged");
    }

    /// A refused load leaves the world whole: its entities, its resources, and the types that save
    /// themselves. Here notes pass the budget, after the load read the resources. They're of 2,048
    /// names of 1 KiB that no resource saves under.
    #[test]
    fn a_refused_load_leaves_the_world_whole() {
        use std::fmt::Write as _;

        let mut world = World::seeded(5);
        world.spawn(Transform::IDENTITY);
        world.register_saved::<Count>().expect("saved");
        world.insert_resource(Count(7));
        world.insert_resource("the layers'");
        let before = held(&world);
        let mut text = "stream 0000000000000001\nslots 0\nfree\nvacant\n".to_owned();
        for name in 0..2048 {
            let name = format!("{name:04}{}", "n".repeat(1 << 10));
            writeln!(text, "resource {name} 0").expect("written");
        }
        let budget = Budget::new(1 << 20);
        let error = (world.load_whole_within(lines(&text), true, &budget)).expect_err("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        assert!(error.to_string().starts_with("line "), "{error}");
        assert!(held(&world) == before, "unchanged");
        assert_eq!(world.resource::<Count>(), Some(&Count(7)));
        assert_eq!(world.resource::<&str>(), Some(&"the layers'"));
    }

    /// A note that quotes what the load read keeps only its start and end, so a long name another
    /// run gave takes a short note, kept and logged.
    #[test]
    fn a_note_quoting_what_the_load_read_is_kept_short() {
        let name = "n".repeat(2 << 20);
        let text = format!("stream 0000000000000001\nslots 0\nfree\nvacant\nresource {name} 0\n");
        let mut world = World::seeded(5);
        let budget = Budget::new(1 << 20);
        let changes = world.load_whole_within(lines(&text), true, &budget);
        let changes = changes.expect("loaded");
        let notes: Vec<_> = changes.iter().collect();
        let [(note, 1)] = notes[..] else {
            panic!("{notes:?}");
        };
        assert!(note.len() <= MOST_NOTE, "{} bytes", note.len());
        assert!(note.starts_with("resource `nnn"), "{note}");
        assert!(note.contains("n…n"), "{note}");
        assert!(note.ends_with("nn`: left out, since no resource saves under that name"));
    }

    /// A saved resource read as a recording's values, like the engine's own.
    #[derive(Clone, Debug, PartialEq)]
    struct Values(Value);

    impl Saved for Values {
        const NAME: &'static str = "Values";

        fn save(&self, world: &World) -> Result<String> {
            let mut out = String::new();
            crate::reflect::text::write(&mut out, &self.0, world);
            Ok(out)
        }

        fn load(text: &str, world: &World) -> Result<Self> {
            let read = Text::parse(text, 1);
            let read = read.map_err(|error| Error::new(TEST_VALUES, format!("{error:#}")));
            Ok(Self(read?.value(world)))
        }
    }

    /// A saved resource's text is charged before its load reads it, at its type's growth. Past the
    /// budget, the load is refused unread, changing nothing.
    #[test]
    fn a_resource_is_charged_before_its_load_reads_it() {
        let registered = || {
            let mut world = World::seeded(6);
            world.register_saved::<Values>().expect("saved");
            world
        };
        let nones = vec!["None"; 100_000].join(", ");
        let text = format!(
            "stream 0000000000000001\nslots 0\nfree\nvacant\nresource Values List([{nones}])\n"
        );
        let mut world = registered();
        let before = held(&world);
        let budget = Budget::new(16 << 20);
        let (allocated, refused) =
            crate::allocations::bytes(|| world.load_whole_within(lines(&text), true, &budget));
        let error = refused.expect_err("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        assert!(error.to_string().starts_with("line 5: "), "{error}");
        assert!(allocated < 1 << 20, "{allocated} bytes");
        assert!(held(&world) == before, "unchanged");
        // Within a world from another run's budget, it loads.
        let mut world = registered();
        let budget = Budget::another_run();
        (world.load_whole_within(lines(&text), true, &budget)).expect("loaded");
        let loaded = world.resource::<Values>();
        assert!(matches!(loaded, Some(Values(Value::List(nones))) if nones.len() == 100_000));
    }

    /// The bytes each type [`keepers!`] makes keeps for each byte of its text: within its type's
    /// growth, 64.
    const KEEPS: usize = 60;

    macro_rules! keepers {
        ($($keeper:ident)*) => {
            $(
                /// A saved resource that keeps [`KEEPS`] bytes for each byte of its text.
                #[derive(Clone)]
                struct $keeper(Vec<u8>);

                impl Saved for $keeper {
                    const NAME: &'static str = stringify!($keeper);

                    fn save(&self, _: &World) -> Result<String> {
                        Ok("x".repeat(self.0.len() / KEEPS))
                    }

                    fn load(text: &str, _: &World) -> Result<Self> {
                        Ok(Self(vec![1; text.len() * KEEPS]))
                    }
                }
            )*

            /// A world with each keeper's type registered.
            fn with_keepers() -> World {
                let mut world = World::seeded(15);
                $(world.register_saved::<$keeper>().expect("saved");)*
                world
            }
        };
    }

    keepers!(K0 K1 K2 K3 K4 K5 K6 K7);

    /// What a saved resource's load is charged stays charged while the resource is in the world.
    /// So resources that each load within the budget alone are refused together.
    ///
    /// Each of eight types keeps 60 bytes for each byte of its 16 KiB of text, which is charged
    /// 1 MiB. The budget is 4 MiB.
    #[test]
    fn what_saved_resources_keep_stays_charged() {
        use std::fmt::Write as _;

        let state = "x".repeat(16 << 10);
        let head = "stream 0000000000000001\nslots 0\nfree\nvacant\n";
        let one = format!("{head}resource K0 {state}\n");
        let mut all = head.to_owned();
        for keeper in 0..8 {
            writeln!(all, "resource K{keeper} {state}").expect("written");
        }
        let mut world = with_keepers();
        let budget = Budget::new(4 << 20);
        (world.load_whole_within(lines(&one), true, &budget)).expect("one loads");
        let kept = world.resource::<K0>().map(|keeper| keeper.0.len());
        assert_eq!(kept, Some(state.len() * KEEPS));
        let mut world = with_keepers();
        let before = held(&world);
        let budget = Budget::new(4 << 20);
        let error = (world.load_whole_within(lines(&all), true, &budget)).expect_err("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        assert!(held(&world) == before, "unchanged");
        // Unbounded, as the run's own files load, they load.
        let mut world = with_keepers();
        world.load_whole(lines(&all), true).expect("loaded");
    }

    /// A table's columns that no type has the name of are noted once each, with their rows'
    /// count, from text and from bytes alike. So the notes take a column's work, not a row's: here
    /// counted by the allocations the load makes.
    ///
    /// The table has 250 such columns, typed as an empty struct, and 250 rows.
    #[test]
    fn columns_no_type_has_are_noted_once_each() {
        use std::fmt::Write as _;

        let (columns, rows) = (250_u32, 250_u32);
        let names: Vec<String> = (0..columns).map(|at| format!("Gone{at}")).collect();
        let mut text = format!(
            "stream 0000000000000001\nslots {rows}\nfree\nvacant\ntable {}\n",
            names.join(" ")
        );
        let values = vec!["None"; columns as usize].join(", ");
        for row in 0..rows {
            writeln!(text, "row {row} {:016x} List([{values}])", row + 1).expect("written");
        }
        let varint = |bytes: &mut Vec<u8>, mut n: u32| {
            while n >= 0x80 {
                bytes.push(n as u8 | 0x80);
                n >>= 7;
            }
            bytes.push(n as u8);
        };
        let mut bytes = vec![1];
        bytes.extend_from_slice(&1u64.to_le_bytes());
        varint(&mut bytes, rows);
        // No generations, free slots or vacant ones. A schema of one type: `Empty`, a struct of no
        // fields.
        bytes.extend_from_slice(&[0, 0, 0, 1, 5]);
        bytes.extend_from_slice(b"Empty");
        bytes.extend_from_slice(&[0, 0]);
        // One table of the columns, each typed `Named(0)`, its rows' slots and IDs, and each
        // column's chunk, empty.
        bytes.push(1);
        varint(&mut bytes, columns);
        for name in &names {
            bytes.push(name.len() as u8);
            bytes.extend_from_slice(name.as_bytes());
            bytes.extend_from_slice(&[18, 0]);
        }
        varint(&mut bytes, rows);
        for slot in 0..rows {
            varint(&mut bytes, slot);
        }
        for id in 1..=u64::from(rows) {
            bytes.extend_from_slice(&id.to_le_bytes());
        }
        for _ in 0..columns {
            bytes.extend_from_slice(&[1, 0]);
        }
        // No opaque state, children or resources.
        bytes.extend_from_slice(&[0, 0, 0]);
        let notes = |changes: &Changes| -> Vec<(String, u64)> {
            let notes = changes.iter();
            notes
                .map(|(change, count)| (change.to_owned(), count))
                .collect()
        };
        let mut want: Vec<(String, u64)> = (names.iter())
            .map(|name| {
                let note = format!("`{name}`: left out, since no type has its name");
                (note, u64::from(rows))
            })
            .collect();
        want.sort();
        let mut world = World::seeded(16);
        let (from_text, changes) =
            crate::allocations::counted(|| world.load_whole(lines(&text), true));
        assert_eq!(notes(&changes.expect("loaded")), want);
        assert_eq!(
            world.entities(None).map_or(0, |entities| entities.len()),
            250
        );
        let mut world = World::seeded(16);
        let (from_bytes, changes) = crate::allocations::counted(|| world.load_packed(&bytes, true));
        assert_eq!(notes(&changes.expect("loaded")), want);
        assert_eq!(
            world.entities(None).map_or(0, |entities| entities.len()),
            250
        );
        // A note a row would make 62,500.
        for allocations in [from_text, from_bytes] {
            assert!(allocations < 10_000, "{allocations} allocations");
        }
    }

    /// Opaque columns left out, because the assets differ, are noted once each from bytes, with
    /// their rows' count, as text notes them. So the notes take a column's work, not a row's: here
    /// counted by the allocations the load makes.
    ///
    /// Each of 10,000 rows has `Kept`, whose state is left out, and `Sealed`, which keeps nothing.
    #[test]
    fn opaque_columns_left_out_are_noted_once_each() {
        let mut saved = World::seeded(18);
        for n in 0..10_000 {
            saved.spawn((Kept(n), Sealed(n)));
        }
        let registered = || {
            let mut world = World::seeded(19);
            world.register::<Kept>().expect("registered");
            world.register::<Sealed>().expect("registered");
            world
        };
        packed_alike(&saved, registered, false);
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");
        let mut world = registered();
        let (allocations, changes) =
            crate::allocations::counted(|| world.load_packed(&bytes, false));
        let changes = changes.expect("loaded");
        let notes: Vec<_> = changes
            .iter()
            .map(|(note, count)| (&note[..9], count))
            .collect();
        assert_eq!(notes, [("`Kept`: t", 10_000), ("`Sealed`:", 10_000)]);
        // A note a row would make 20,000.
        assert!(allocations < 1_000, "{allocations} allocations");
    }

    /// A count that its bytes can't hold reserves no more than they allow, at a byte an element.
    ///
    /// Each count is the most a reader takes, the bytes left plus 65,536, as lists of values that
    /// take no bytes may hold. One is a world's generations, and two a `Bag`'s items: as its type
    /// is, and saved signed, so they're matched to its type as text is.
    #[test]
    fn a_count_its_bytes_cant_hold_reserves_no_more_than_they_allow() {
        // A world's head: one slot, and 65,538 generations in 2 bytes.
        let mut generations = vec![1];
        generations.extend_from_slice(&1u64.to_le_bytes());
        generations.extend_from_slice(&[1, 0x82, 0x80, 0x04, 1, 1]);
        // A world of one `Bag`, whose items are 65,540 in 4 bytes, `signed` or not.
        let items = |signed: u8| {
            let mut items = vec![1];
            items.extend_from_slice(&1u64.to_le_bytes());
            items.extend_from_slice(&[1, 0, 0, 0]);
            // A schema of one type: `Bag`, a struct of `items`, a list of 32-bit integers.
            items.extend_from_slice(&[1, 3]);
            items.extend_from_slice(b"Bag");
            items.extend_from_slice(&[0, 1, 5]);
            items.extend_from_slice(b"items");
            items.extend_from_slice(&[16, 1, 32, signed]);
            // One table of `Bag`, one row: slot 0. Its chunk of 7 bytes holds the count and an
            // item.
            items.extend_from_slice(&[1, 1, 3]);
            items.extend_from_slice(b"Bag");
            items.extend_from_slice(&[18, 0, 1, 0]);
            items.extend_from_slice(&1u64.to_le_bytes());
            items.extend_from_slice(&[1, 7, 0x84, 0x80, 0x04, 7, 0, 0, 0]);
            // No opaque state, children or resources.
            items.extend_from_slice(&[0, 0, 0]);
            items
        };
        for bytes in [generations, items(0), items(1)] {
            let mut world = World::seeded(17);
            world.register::<Bag>().expect("registered");
            let budget = Budget::another_run();
            let (allocated, loaded) =
                crate::allocations::bytes(|| world.load_packed_within(&bytes, true, &budget));
            let error = loaded.expect_err("refused");
            assert_eq!(error.code(), "snapshot.syntax", "{error}");
            assert!(error.to_string().contains("end early"), "{error}");
            // Room for the whole count would take 1 MiB of generations, or 3 MiB of items.
            assert!(allocated < 64 << 10, "{allocated} bytes");
        }
    }

    /// An opaque component's state is charged before its load reads it. Past the budget, the load
    /// is refused unread, changing nothing.
    #[test]
    fn an_opaque_state_is_charged_before_its_load_reads_it() {
        let mut saved = World::seeded(6);
        saved.spawn((Transform::IDENTITY, Kept(42)));
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let found = lines(&text).find(|(_, line)| line.starts_with("opaque "));
        let (at, line) = found.expect("its state");
        let column = &line[..line.rfind(' ').expect("a column and its state")];
        let text = text.replace(line, &format!("{column} {}", "7".repeat(64 << 10)));
        let registered = || {
            let mut world = World::seeded(7);
            world.register::<Transform>().expect("registered");
            world.register::<Kept>().expect("registered");
            world
        };
        let mut world = registered();
        let before = held(&world);
        let budget = Budget::new(1 << 20);
        let error = (world.load_whole_within(lines(&text), true, &budget)).expect_err("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        // Named by its row's line, which comes before it.
        let place = format!("line {}: ", at - 1);
        assert!(error.to_string().starts_with(&place), "{error}");
        assert!(held(&world) == before, "unchanged");
        // Within a world from another run's budget, its load reads it, and refuses it.
        let mut world = registered();
        let budget = Budget::another_run();
        let changes = (world.load_whole_within(lines(&text), true, &budget)).expect("loaded");
        let notes: Vec<_> = changes.iter().collect();
        assert!(
            notes.iter().any(|(note, _)| note.starts_with("`Kept`: ")),
            "{notes:?}"
        );
    }

    macro_rules! parts {
        ($($part:ident)*) => {
            $(
                /// A component of one number.
                #[derive(Clone, crate::Component)]
                struct $part(f32);
            )*

            /// A world with each part registered.
            fn with_parts() -> World {
                let mut world = World::seeded(12);
                $(world.register::<$part>().expect("registered");)*
                world
            }
        };
    }

    parts!(P0 P1 P2 P3 P4 P5 P6 P7 P8 P9);

    /// The tables rows make as they lose components are charged to the budget.
    ///
    /// Each of 1,024 rows leaves out another set of its 10 parts, so each makes a table of its own.
    #[test]
    fn tables_that_rows_make_as_they_lose_components_are_charged() {
        use std::fmt::Write as _;

        let names: Vec<String> = (0..10).map(|part| format!("P{part}")).collect();
        let mut text = format!(
            "stream 0000000000000001\nslots 1024\nfree\nvacant\ntable {}\n",
            names.join(" ")
        );
        for row in 0..1024_u32 {
            let values: Vec<&str> = (0..10)
                .map(|part| match row & (1 << part) {
                    0 => "None",
                    _ => r#"Struct([("0", F32(1.0))])"#,
                })
                .collect();
            let values = values.join(", ");
            writeln!(text, "row {row} {:016x} List([{values}])", row + 1).expect("written");
        }
        let mut world = with_parts();
        world.load_whole(lines(&text), true).expect("loaded");
        assert_eq!(world.tables.len(), 1024, "a table for each set of parts");
        let mut world = with_parts();
        let budget = Budget::new(2 << 20);
        let error = (world.load_whole_within(lines(&text), true, &budget)).expect_err("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
    }

    /// A component holding a list.
    #[derive(Clone, Debug, PartialEq, crate::Component)]
    struct Bag {
        items: Vec<u32>,
    }

    /// A component holding a list loads from bytes through its values, so no row starts as a copy
    /// of the first row's list.
    #[test]
    fn a_list_holding_component_loads_without_copies_of_the_first_row() {
        let mut saved = World::seeded(10);
        saved.spawn(Bag {
            items: vec![7; 16 << 10],
        });
        for _ in 1..4096 {
            saved.spawn(Bag { items: Vec::new() });
        }
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");
        let mut world = World::seeded(11);
        world.register::<Bag>().expect("registered");
        let (allocated, loaded) = crate::allocations::bytes(|| world.load_packed(&bytes, true));
        loaded.expect("loaded");
        assert_eq!(world.hash(), saved.hash());
        // The first row's list holds 64 KiB, so a copy of it for each row would take 256 MiB.
        assert!(allocated < 32 << 20, "{allocated} bytes");
    }

    /// A component holding a name.
    #[derive(Clone, crate::Component)]
    struct Named(String);

    /// A component holding a rotation.
    #[derive(Clone, crate::Component)]
    struct Turn(Quat);

    /// A table whose columns' pass gives way to rows read one at a time gives back what the pass
    /// kept, so what its rows keep is charged once.
    ///
    /// The third row's rotation is off unit length, which only text's matching takes, so the table
    /// loads a row at a time. Its four names take 1 MiB each.
    #[test]
    fn a_table_read_again_a_row_at_a_time_is_charged_once() {
        let mut saved = World::seeded(13);
        for row in 0..4 {
            let turn = match row {
                2 => Quat::from_xyzw(0.0, 0.0, 0.0, 2.0),
                _ => Quat::IDENTITY,
            };
            saved.spawn((Named("n".repeat(1 << 20)), Turn(turn)));
        }
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");
        let mut world = World::seeded(14);
        world.register::<Named>().expect("registered");
        world.register::<Turn>().expect("registered");
        let budget = Budget::new(8 << 20);
        let changes = (world.load_packed_within(&bytes, true, &budget)).expect("loaded");
        let notes: Vec<_> = changes.iter().collect();
        assert!(
            matches!(&notes[..], [(note, 1)] if note.contains("unit quaternion")),
            "{notes:?}"
        );
    }

    /// Lines that don't make a world are refused, changing nothing.
    #[test]
    fn lines_that_dont_make_a_world_are_refused() {
        let mut saved = World::seeded(8);
        let parent = saved.spawn(Transform::IDENTITY);
        let child = saved.spawn(Transform::IDENTITY);
        saved.set_parent(child, Some(parent)).expect("no cycle");
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let row = text
            .lines()
            .find(|line| line.starts_with("row 1 "))
            .expect("a row");
        let children = text
            .lines()
            .find(|line| line.starts_with("children"))
            .expect("children");
        let id = |entity| saved.id(entity).expect("alive").to_string();
        let entity = |entity| format!("Entity(\"{}\")", id(entity));
        // The child made its own parent, with its line and its row agreeing.
        let looped = (text.replace(&entity(parent), &entity(child)))
            .replace(children, &format!("children {} {}", id(child), id(child)));
        for (text, code) in [
            (text.replace("slots 2", "slots 1"), "snapshot.bad"),
            // More slots than it names, as many as an index takes, are refused before they're
            // made.
            (text.replace("slots 2", "slots 4294967295"), "snapshot.bad"),
            (text.replace("slots 2", "slots 3"), "snapshot.bad"),
            (text.replacen("free", "free 0", 1), "snapshot.bad"),
            (
                text.replace("slots 2", "slots 3")
                    .replace("vacant", "vacant 1"),
                "snapshot.bad",
            ),
            (text.replace(&id(child), &id(parent)), "snapshot.bad"),
            (text.replace(&format!("{children}\n"), ""), "snapshot.bad"),
            (format!("{text}{row}\n"), "snapshot.bad"),
            (looped.clone(), "snapshot.bad"),
            (text.replace("stream", "streem"), "snapshot.syntax"),
        ] {
            let mut world = World::seeded(9);
            world.register::<Transform>().expect("registered");
            let serial = world.serial;
            let error = world.load_whole(lines(&text), true).expect_err(&text);
            assert_eq!(error.code(), code, "{error}");
            assert_eq!(world.serial, serial, "unchanged");
        }
        let mut world = World::seeded(9);
        world.register::<Transform>().expect("registered");
        let error = world.load_whole(lines(&looped), true).expect_err("a loop");
        assert!(error.to_string().contains("its own ancestors"), "{error}");
    }

    #[derive(Clone, crate::Component)]
    #[reflect(name = "Two Words")]
    struct Spaced;

    /// Opaque, keeping text that breaks its line.
    #[derive(Clone, Reflect)]
    #[reflect(opaque)]
    struct Broken;

    impl Component for Broken {
        fn save_opaque(&self) -> Option<String> {
            Some("two\nlines".to_owned())
        }
    }

    impl Writable for Broken {}

    #[derive(Clone, crate::Component)]
    struct Nest {
        kids: Vec<Nest>,
    }

    /// A world no load could read isn't saved. The cases are a type whose name isn't a word,
    /// opaque state that breaks its line, and a value nested deeper than a load reads.
    #[test]
    fn a_world_no_load_could_read_is_refused() {
        let mut nest = Nest { kids: Vec::new() };
        for _ in 0..40 {
            nest = Nest { kids: vec![nest] };
        }
        let spawn: [&dyn Fn(&mut World); 3] = [
            &|world| {
                let _ = world.spawn(Spaced);
            },
            &|world| {
                let _ = world.spawn(Broken);
            },
            &|world| {
                let _ = world.spawn(nest.clone());
            },
        ];
        let codes = spawn.map(|spawn| {
            let mut world = World::seeded(10);
            spawn(&mut world);
            let saved = world.save_whole(&mut String::new());
            saved.err().map(|error| error.code())
        });
        let want = [
            codes::SNAPSHOT_BAD_NAME,
            codes::SNAPSHOT_LINE_BREAK,
            codes::SNAPSHOT_TOO_DEEP,
        ];
        assert_eq!(codes, want.map(Some));
    }

    #[derive(Clone, Debug, PartialEq, crate::Component)]
    struct BytesBag {
        bytes: Vec<u8>,
    }

    #[derive(Clone, Reflect)]
    #[reflect(opaque)]
    struct LargeOpaque(usize);

    impl Component for LargeOpaque {
        fn save_opaque(&self) -> Option<String> {
            Some("a".repeat(self.0))
        }

        fn load_opaque(text: &str) -> Result<Self> {
            Ok(Self(text.len()))
        }
    }

    impl Writable for LargeOpaque {}

    /// Loading 100,000 entities from text and packed bytes streams directly into pre-reserved
    /// columns without building intermediate `Text` or `Value` trees.
    #[test]
    fn a_large_world_loads_from_text_and_bytes_with_low_peak_memory() {
        const ENTITIES: u32 = 100_000;
        let mut saved = World::seeded(31);
        for i in 0..ENTITIES {
            let at = Transform::from_translation(DVec3::new(f64::from(i), 0.0, 0.0));
            saved.spawn((at, Sprite::default()));
        }
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");

        let make_world = || {
            let mut world = World::seeded(32);
            world.register::<Transform>().expect("registered");
            world.register::<Sprite>().expect("registered");
            world
        };

        let mut from_text = make_world();
        let (text_peak, loaded_text) =
            crate::allocations::peak_bytes(|| from_text.load_whole(lines(&text), true));
        loaded_text.expect("loaded");
        assert_eq!(from_text.hash(), saved.hash());
        assert!(
            text_peak < 32 << 20,
            "100k load_whole peak live bytes {text_peak} exceeded 32 MiB"
        );

        let mut from_bytes = make_world();
        let (bytes_peak, loaded_bytes) =
            crate::allocations::peak_bytes(|| from_bytes.load_packed(&bytes, true));
        loaded_bytes.expect("loaded");
        assert_eq!(from_bytes.hash(), saved.hash());
        assert!(
            bytes_peak < 32 << 20,
            "100k load_packed peak live bytes {bytes_peak} exceeded 32 MiB"
        );
    }

    /// A component holding a large `Vec<u8>` charges 1 byte per element rather than 32 bytes per
    /// text byte or 48 bytes per `Value`, even when a drifted rotation forces row-at-a-time
    /// fallback.
    #[test]
    fn a_large_byte_list_loads_within_a_tight_budget_across_text_bytes_and_fallback() {
        let mut saved = World::seeded(33);
        saved.spawn((
            BytesBag {
                bytes: vec![7; 200_000],
            },
            Turn(Quat::IDENTITY),
        ));
        saved.spawn((
            BytesBag {
                bytes: vec![3; 200_000],
            },
            Turn(Quat::from_xyzw(0.0, 0.0, 0.0, 2.0)),
        ));
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");

        let make_world = || {
            let mut world = World::seeded(34);
            world.register::<BytesBag>().expect("registered");
            world.register::<Turn>().expect("registered");
            world
        };

        // 2 MiB fits two 200 KiB byte vectors comfortably, whereas the old 32x text / 48 B Value /
        // 144 B fallback charges took > 50 MiB.
        let text_budget = Budget::new(2 << 20);
        let mut from_text = make_world();
        from_text
            .load_whole_within(lines(&text), true, &text_budget)
            .expect("text loaded within 2 MiB");

        let packed_budget = Budget::new(2 << 20);
        let mut from_bytes = make_world();
        let changes = from_bytes
            .load_packed_within(&bytes, true, &packed_budget)
            .expect("packed fallback loaded within 2 MiB");
        assert_eq!(from_bytes.hash(), from_text.hash());
        assert!(
            changes
                .iter()
                .any(|(note, count)| count == 1 && note.contains("unit quaternion"))
        );
    }

    /// An opaque column in a table that falls back to row-at-a-time loading is charged
    /// `OPAQUE_LOAD` once, because reflected columns decode before opaque columns.
    #[test]
    fn an_opaque_column_in_a_fallback_table_is_charged_once() {
        let mut saved = World::seeded(35);
        saved.spawn((Turn(Quat::IDENTITY), LargeOpaque(128 << 10)));
        saved.spawn((
            Turn(Quat::from_xyzw(0.0, 0.0, 0.0, 2.0)),
            LargeOpaque(128 << 10),
        ));
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");

        let mut world = World::seeded(36);
        world.register::<Turn>().expect("registered");
        world.register::<LargeOpaque>().expect("registered");
        // Two 128 KiB opaque states drop 16 MiB (`256 KiB * 64`). `most_dropped` here is
        // `9 MiB + ~256 KiB * 64 ≈ 25 MiB`: enough for one pass (16 MiB), not double (32 MiB).
        let budget = Budget::new(9 << 20);
        let changes = world
            .load_packed_within(&bytes, true, &budget)
            .expect("charged OPAQUE_LOAD once");
        assert!(
            changes
                .iter()
                .any(|(note, count)| count == 1 && note.contains("unit quaternion"))
        );
    }

    /// Declared components with large default strings do not clone uncharged defaults into every
    /// row's placeholder, and `String::set_str` releases excess capacity from large defaults.
    #[test]
    fn a_declared_component_with_a_large_default_string_charges_only_present_values() {
        use super::super::Kind;

        #[derive(Clone, crate::Component)]
        struct BigDefault {
            #[reflect(default = "d".repeat(65_536))]
            label: String,
        }

        let declare_big = |world: &mut World| {
            world
                .declare(
                    "BigDeclared",
                    "test",
                    vec![(
                        "label".into(),
                        Kind::Text,
                        Value::String("x".repeat(65_536)),
                    )],
                )
                .expect("declared")
        };

        let mut saved = World::seeded(40);
        declare_big(&mut saved);
        saved.register::<BigDefault>().expect("registered");
        for _ in 0..128 {
            let e = saved.spawn(BigDefault {
                label: String::new(),
            });
            saved.add_default(e, "BigDeclared").expect("added");
            saved
                .set_field(e, "BigDeclared", "label", &Value::String(String::new()))
                .expect("cleared");
        }
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None, false).expect("saved");

        let make_world = || {
            let mut world = World::seeded(41);
            declare_big(&mut world);
            world.register::<BigDefault>().expect("registered");
            world
        };

        // 128 * 64 KiB would be 8 MiB per component (16 MiB total) if placeholders cloned or kept
        // default strings; 512 KiB easily fits 128 empty-string rows.
        let budget = Budget::new(512 << 10);
        let mut from_text = make_world();
        from_text
            .load_whole_within(lines(&text), true, &budget)
            .expect("text loaded within 512 KiB");
        for row in from_text.query::<&BigDefault>() {
            assert_eq!(row.label.capacity(), 0);
        }

        let packed_budget = Budget::new(512 << 10);
        let mut from_bytes = make_world();
        from_bytes
            .load_packed_within(&bytes, true, &packed_budget)
            .expect("packed loaded within 512 KiB");
        assert_eq!(from_bytes.hash(), from_text.hash());
    }

    /// `TextFieldsSeed` handles Row 0 alias plans followed by Row 1 canonical overrides, and
    /// defers post-migration `Reflect::validate` errors on tentative aliases until checking
    /// whether a canonical field shadows them.
    #[test]
    fn aliased_fields_handle_mid_struct_cache_misses_and_shadowed_invalid_aliases() {
        use crate::reflect::{Digest, Reflect, Shape};

        #[derive(Clone, Debug, Default, PartialEq)]
        struct Positive(f32);

        impl Reflect for Positive {
            fn describe(types: &mut Types) -> Result<Type> {
                types.add::<Self>("Positive".into(), "".into(), |_| {
                    Ok(Shape::Struct {
                        tuple: true,
                        fields: vec![Field {
                            name: "0".into(),
                            aliases: &[],
                            ty: Type::F32,
                            default: Some(Value::F32(1.0)),
                            meta: Default::default(),
                        }],
                    })
                })
            }

            fn to_value(&self) -> Value {
                Value::Struct(vec![("0".into(), Value::F32(self.0))])
            }

            fn from_value(value: &Value) -> Result<Self> {
                let Value::Struct(fields) = value else {
                    return Err(Error::new(codes::SNAPSHOT_BAD, "not struct"));
                };
                let v = f32::from_value(&fields[0].1)?;
                let me = Self(v);
                me.validate()?;
                Ok(me)
            }

            fn with_value(&self, value: &Value) -> Result<Self> {
                Self::from_value(value)
            }

            fn set_value(&mut self, value: &Value) -> Result<()> {
                *self = Self::from_value(value)?;
                Ok(())
            }

            fn part(&self, index: u32) -> Option<&dyn Reflect> {
                (index == 0).then_some(&self.0 as &dyn Reflect)
            }

            fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
                (index == 0).then_some(&mut self.0 as &mut dyn Reflect)
            }

            fn digest(&self, to: &mut Digest<'_>) {
                self.0.digest(to);
            }

            fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

            fn placeholder() -> Result<Self> {
                Ok(Self(1.0))
            }

            fn clone_reflected(&self) -> Result<Self> {
                Ok(self.clone())
            }

            fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
                let any: &dyn std::any::Any = source;
                *self = any.downcast_ref::<Self>().expect("Positive").clone();
                Ok(())
            }

            fn validate(&self) -> Result<()> {
                if self.0 > 0.0 {
                    Ok(())
                } else {
                    Err(Error::new(codes::SNAPSHOT_BAD, "must be positive"))
                }
            }
        }

        #[derive(Clone, Debug, PartialEq, crate::Component)]
        struct Mover {
            #[reflect(alias = "vel", default = 1.0)]
            speed: f32,
            #[reflect(default = 5.0)]
            mass: f32,
            #[reflect(alias = "old_gain")]
            gain: Positive,
        }

        // Row 0 uses unshadowed alias `vel` + `mass`; Row 1 gives `[vel, speed]` + shadowed
        // invalid `old_gain` followed by valid canonical `gain`; Row 2 gives unshadowed invalid
        // `old_gain` (leaving `Mover` out of Row 2).
        let snap = "\
stream 0000000000000010
slots 3
free
vacant
table Mover
row 0 0000000000000001 List([Struct([(\"vel\", F32(10)), (\"mass\", F32(2)), (\"gain\", Struct([(\"0\", F32(3))]))])])
row 1 0000000000000002 List([Struct([(\"vel\", F32(10)), (\"speed\", F32(99)), (\"old_gain\", Struct([(\"0\", F32(-5))])), (\"gain\", Struct([(\"0\", F32(7))]))])])
row 2 0000000000000003 List([Struct([(\"speed\", F32(4)), (\"old_gain\", Struct([(\"0\", F32(-9))]))])])
";
        let mut world = World::seeded(42);
        world.register::<Mover>().expect("registered");
        let changes = world.load_whole(lines(snap), true).expect("loaded");

        let e0 = world.entity(EntityId::new(1).unwrap()).expect("e0");
        let e1 = world.entity(EntityId::new(2).unwrap()).expect("e1");
        let e2 = world.entity(EntityId::new(3).unwrap()).expect("e2");
        assert_eq!(
            world.get::<Mover>(e0),
            Some(&Mover {
                speed: 10.0,
                mass: 2.0,
                gain: Positive(3.0),
            })
        );
        assert_eq!(
            world.get::<Mover>(e1),
            Some(&Mover {
                speed: 99.0,
                mass: 5.0,
                gain: Positive(7.0),
            })
        );
        assert_eq!(world.get::<Mover>(e2), None);
        assert!(
            changes
                .iter()
                .any(|(note, count)| count == 1 && note.contains("must be positive")),
            "unshadowed invalid alias noted once: {changes:?}"
        );
    }
}
