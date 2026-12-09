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
//! - What's opaque comes back only into a process whose layers added the same assets in the same
//!   order. Otherwise it's left out.
//!
//! A component whose type changed since is matched to the new type by field names
//! ([`World::load_whole_within`]).

use std::any::{TypeId, type_name};
use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU32;
use std::sync::Mutex;

use gg_core::math::Quat;
use gg_core::{Error, Result};
use gg_diag::About;

use super::MAX_DEPTH;
use super::budget::{Budget, OPAQUE_LOAD, Tally, most_inline};
use super::hierarchy::Links;
use super::id::IdStream;
use super::packed::{Columns, Schema};
use super::scene::NO_HINTS;
use super::table::ComponentId;
use super::{Component, Deferred, Entity, EntityId, Meta, Parent, World, next_serial};
use crate::cell_state::Seen;
use crate::codes;
use crate::reflect::text::Text;
use crate::reflect::{Field, Ident, Meta as Hints, Shape, Type, Value};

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
    /// Its default, as its field or element takes it.
    default: Option<Value>,
}

/// How a struct value's fields given matched its type's fields, by name.
#[derive(Debug)]
struct Matched {
    /// The type's fields it's of, by address and count, and the names given in order.
    of: (usize, usize),
    given: Vec<Box<str>>,
    /// For each of the type's fields: the place among those given of the first of its name, and
    /// its path.
    slots: Vec<Option<usize>>,
    paths: Vec<u32>,
    /// The places among the changes of the notes each value matched so makes.
    notes: Vec<usize>,
    /// What it's charged.
    bytes: u64,
}

/// The bytes a [`Memo`]'s entry takes beside what it holds: its place in a map, with room.
const ENTRY: usize = 64;

/// What a note is of a value's part, which with the part's path names the note without its text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Note {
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

/// Why [`migrate`] gives no value.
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
enum Then {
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
            default: None,
        });
        path
    }

    /// The path of `path`'s part `name`: a field, a variant, or an asset a value names.
    fn child(&mut self, path: u32, name: &str) -> u32 {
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
    fn elements(&mut self, path: u32) -> u32 {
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
    fn note_at(&mut self, world: &World, path: u32, note: Note) {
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

    /// Matches the fields `given` of a struct value at `path` to its type's `fields` by name, and
    /// notes again what that match notes: fields added, fields dropped, and fields given in
    /// another order.
    ///
    /// A value that gives the same names as the last at `path` takes that value's match, found by
    /// comparing the names in order. Another matches anew, in time that grows with its fields'
    /// names, and becomes the last.
    fn match_fields(
        &mut self,
        world: &World,
        fields: &[Field],
        given: &[(String, Text)],
        path: u32,
    ) {
        let of = (fields.as_ptr().addr(), fields.len());
        let part = &self.memo.paths[path as usize];
        let same = part.matched.as_ref().is_some_and(|matched| {
            matched.of == of
                && matched.given.len() == given.len()
                && (matched.given.iter().zip(given)).all(|(theirs, (name, _))| **theirs == **name)
        });
        if !same {
            self.match_anew(world, fields, given, path);
        }
        let Self { memo, counts, .. } = self;
        let matched = memo.paths[path as usize].matched.as_ref();
        for &at in &matched.expect("matched").notes {
            counts[at] += 1;
        }
    }

    /// [`match_fields`](Self::match_fields)'s match, made anew.
    ///
    /// A value given under a field's [alias](Field::aliases) is the field's, unless the field's
    /// own name is given too. Then the alias's value is dropped.
    fn match_anew(&mut self, world: &World, fields: &[Field], given: &[(String, Text)], path: u32) {
        let types = world.components.types();
        // Each field by its name, and by its aliases where no field has that name.
        let aliased = (fields.iter().enumerate())
            .flat_map(|(at, field)| field.aliases.iter().map(move |&alias| (alias, (at, true))));
        let named = (fields.iter().enumerate()).map(|(at, field)| (&*field.name, (at, false)));
        let by_name: HashMap<&str, (usize, bool)> = aliased.chain(named).collect();
        let mut slots = vec![None; fields.len()];
        // The fields of the names given that the type has, in their order given.
        let (mut theirs, mut dropped) = (Vec::new(), Vec::new());
        for (place, (name, _)) in given.iter().enumerate() {
            match by_name.get(name.as_str()) {
                Some(&(at, true)) if given.iter().any(|(name, _)| *name == fields[at].name) => {
                    dropped.push(place);
                }
                Some(&(at, _)) => {
                    slots[at].get_or_insert(place);
                    theirs.push(at);
                }
                None => dropped.push(place),
            }
        }
        let paths: Vec<u32> = (fields.iter())
            .map(|field| self.child(path, &field.name))
            .collect();
        let mut notes = Vec::new();
        for (at, field) in fields.iter().enumerate() {
            if slots[at].is_none() && !field.ty.is_opaque(types) {
                notes.extend(self.note_place(world, paths[at], Note::Added));
            }
        }
        for place in dropped {
            let child = self.child(path, &given[place].0);
            notes.extend(self.note_place(world, child, Note::Dropped));
        }
        // Notes the fields both have in another order, because the hash digests them otherwise.
        let in_order = given.len() == fields.len()
            && (given.iter().zip(fields)).all(|((name, _), field)| *name == field.name);
        let ours = (0..fields.len()).filter(|&at| slots[at].is_some());
        if !in_order && !theirs.iter().copied().eq(ours) {
            notes.extend(self.note_place(world, path, Note::Order));
        }
        let given: Vec<Box<str>> = given.iter().map(|(name, _)| name.as_str().into()).collect();
        let names: usize = given
            .iter()
            .map(|name| name.len() + size_of::<Box<str>>())
            .sum();
        let room =
            size_of::<(Option<usize>, u32)>() * fields.len() + size_of::<usize>() * notes.len();
        let bytes = self.keep(names + room + size_of::<Matched>());
        let matched = Matched {
            of: (fields.as_ptr().addr(), fields.len()),
            given,
            slots,
            paths,
            notes,
            bytes,
        };
        if let Some(last) = self.memo.paths[path as usize].matched.replace(matched) {
            self.budget.give_back(last.bytes);
            self.memo.charged -= last.bytes;
        }
    }

    /// Which of the values given its `at`th field takes, and the field's path, as the last match at
    /// `path` found ([`match_fields`](Self::match_fields)).
    fn slot(&self, path: u32, at: usize) -> (Option<usize>, u32) {
        let matched = self.memo.paths[path as usize].matched.as_ref();
        let matched = matched.expect("matched before its fields are read");
        (matched.slots[at], matched.paths[at])
    }

    /// The default `make` makes of the part at `path`, made the first time and kept.
    fn default_at(&mut self, path: u32, make: impl FnOnce() -> Result<Value>) -> Result<Value> {
        if let Some(value) = &self.memo.paths[path as usize].default {
            return Ok(value.clone());
        }
        let value = make()?;
        self.keep(heap(&value) + size_of::<Value>());
        self.memo.paths[path as usize].default = Some(value.clone());
        Ok(value)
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
/// state, with room to double.
const ROW: usize = 2 * (size_of::<Entity>() + 4 * size_of::<u64>());

/// The bytes each of a row's values takes beside its room: its tick and its hash's term, with room
/// to double, and a place among the opaque state left out.
const COLUMN: usize = 4 * size_of::<u64>() + size_of::<(Entity, ComponentId, &'static str)>();

/// The most bytes the trees of a row's values take for each byte of their text, room for their
/// lists included.
///
/// A list of `None,` takes 48 bytes for every 5. As its room doubles and moves, it holds up to
/// three times that.
const TEXT: usize = 32;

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

/// What a load's rows changed to match the types, the opaque state they left out, and how they're
/// built.
pub(super) struct Built<'c, 't> {
    pub(super) changes: &'c mut Changes,
    pub(super) unnamed: &'c mut Vec<(Entity, ComponentId, &'t str)>,
    /// Whether what's opaque comes back ([`World::load_whole_within`]).
    pub(super) opaque: bool,
    pub(super) budget: &'c Budget,
}

/// A row as a load reads it: its values' text, and opaque state by column place.
pub(super) struct ReadRow<'t> {
    /// Where it is: its line, or the byte where its first value starts.
    pub(super) line: usize,
    pub(super) slot: u32,
    pub(super) id: EntityId,
    /// Its values in table order, as a list's text, read as the row is built. It's empty for a row
    /// read from bytes, whose values come with it.
    pub(super) values: &'t str,
    /// The column of its line where `values` starts, for errors.
    pub(super) from: usize,
    pub(super) opaque: Vec<(usize, &'t str)>,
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
    /// A component opaque as a whole is left out too. The exception is when `opaque` says the
    /// process's layers added the same assets in the same order, so the component's state names
    /// them. When opaque state is left out, models' nodes take their parts' draws again, unwarned
    /// (`Changes::redrawn`). A resource is made by the [`Saved`](super::Saved) type of its name,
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
    pub fn load_whole_within<'t>(
        &mut self,
        lines: impl IntoIterator<Item = (usize, &'t str)>,
        opaque: bool,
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
                        slot: number(slot)?,
                        id: id(entity)?,
                        values,
                        from: text.len() - values.len() + 1,
                        opaque: Vec::new(),
                    };
                    tally.push(&mut table.rows, row)?;
                }
                "opaque" => {
                    let (at, state) = rest
                        .split_once(' ')
                        .ok_or_else(|| syntax(line, "not a column and its state"))?;
                    let row = tables.last_mut().and_then(|table| table.rows.last_mut());
                    let row = row.ok_or_else(|| syntax(line, "opaque state before a row"))?;
                    tally.push(&mut row.opaque, (number(at)? as usize, state))?;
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
        self.build_world(read, opaque, budget)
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
        opaque: bool,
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
            hashes: Mutex::default(),
            ticks_begun: self.ticks_begun,
            tables: Vec::new(),
            by_signature: HashMap::default(),
            components: self.components.clone(),
            scratch: Vec::new(),
            lists: Vec::new(),
            deferred: Deferred::default(),
            resources: self.resources.emptied(),
            assets: self.assets.clone(),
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
            world.table(&signature);
            mapped.push(ids);
        }
        let mut built = Built {
            changes: &mut changes,
            unnamed: &mut unnamed,
            opaque,
            budget,
        };
        for (table, ids) in tables.iter().zip(&mapped) {
            // What its rows take in their table before any is placed: their values' room in their
            // chunks too, and room for the table's vectors to double.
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
            for row in &table.rows {
                // Its values' trees, before they're parsed.
                tally.at(row.line);
                built.changes.at(row.line);
                tally.charge(row.values.len().saturating_mul(TEXT))?;
                let values = row_values(row, table.types.len())?;
                world.build_row(table, ids, row, &values, &mut built, &mut tally)?;
                drop(values);
                tally.built()?;
            }
            if let Some(packed) = &table.packed {
                world.build_packed(table, ids, packed, &schema, &mut built)?;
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
        // Each entity's parents must end at one without a parent, or a walk up would never end.
        // Each slot is unseen (0), on the current walk (1), or known to reach the top (2).
        let (mut walked, mut walk) = (vec![0u8; slots], Vec::new());
        let tables = world.tables.iter().filter(parented);
        for &entity in tables.flat_map(|table| table.entities()) {
            let mut at = Some(entity);
            while let Some(up) = at
                && walked[up.slot()] != 2
            {
                if walked[up.slot()] == 1 {
                    let id = world.id(up).expect("alive");
                    let says = format!("entity {id} is among its own ancestors");
                    return Err(Error::new(codes::SNAPSHOT_BAD, says));
                }
                walked[up.slot()] = 1;
                walk.push(up);
                at = world.parent(up)?;
            }
            for up in walk.drain(..) {
                walked[up.slot()] = 2;
            }
        }
        // Log-vacant slots are freed in order, because no log here gives them back. Retired slots
        // stay retired.
        vacant.sort_unstable();
        for index in vacant {
            world.free_slot(index);
        }
        for (line, name, state) in resources {
            tally.at(line);
            changes.at(line);
            let Some(saved) = world.resources.saved(name) else {
                let why = "left out, since no resource saves under that name";
                changes.note(format!("resource `{name}`: {why}"));
                continue;
            };
            // What its load builds as it reads, and in the resource, before it reads. The charge
            // stays while the resource does: to the load's end.
            tally.keep(state.len().saturating_mul(saved.growth))?;
            let load = if budget.bounded() {
                saved.load_sent
            } else {
                saved.load
            };
            let loaded = load(state, &world);
            match loaded {
                Ok(resource) => world.resources.restore(saved.type_id, resource),
                Err(error) => {
                    let why = format!("line {line}: {error:#}, so it's left out");
                    changes.note(format!("resource `{name}`: {why}"));
                }
            }
        }
        // Models' nodes stay as kept, code's changes included, except their draws. A run of other
        // assets leaves the draws out, like other opaque state, and the nodes take their parts'
        // draws again.
        if !opaque {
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

    /// Places `row`, a row of `table` whose values are `values`, and whose component types are
    /// `ids`.
    ///
    /// A component whose value can't be given is left out and noted in `built`'s changes. One
    /// whose type is gone is left out too, which [`build_world`](Self::build_world) notes once for
    /// the table's rows. Opaque state left out goes in its `unnamed`. What the values build is
    /// charged to `tally`.
    ///
    /// Fails with `snapshot.too_large` once the load is past its budget.
    pub(super) fn build_row<'t>(
        &mut self,
        table: &ReadTable<'t>,
        ids: &[Option<ComponentId>],
        row: &ReadRow<'t>,
        values: &[Text],
        built: &mut Built<'_, 't>,
        tally: &mut Tally<'_>,
    ) -> Result<()> {
        let entity = Entity {
            index: row.slot,
            generation: self.meta[row.slot as usize].generation,
        };
        // Room for the types it has, which the run registered: no more than the run's types.
        let registered = ids.iter().flatten().count();
        let mut columns = Vec::with_capacity(registered);
        for (at, (&name, id)) in table.types.iter().zip(ids).enumerate() {
            // Left out, as its table's notes say.
            let Some(id) = *id else {
                continue;
            };
            let mut column = self.components.new_column(id);
            let ty = self.components.ty(id);
            let said = |error: Error| Why::Said(format!("{error:#}").into());
            let made = if ty.is_opaque(self.components.types()) {
                let state = row.opaque.iter().find(|&&(column, _)| column == at);
                match state {
                    Some((_, state)) if built.opaque => {
                        charge_opaque(state, tally)?;
                        column.push_opaque(state).map_err(said)
                    }
                    Some(_) => {
                        built.unnamed.push((entity, id, name));
                        continue;
                    }
                    None => Err(Why::Said("it's opaque, and keeps nothing".into())),
                }
            } else {
                let changes = &mut *built.changes;
                let root = changes.root(name);
                let value = migrate(self, &ty, &NO_HINTS, &values[at], root, changes, tally);
                value.and_then(|value| column.push_value(&value).map_err(said))
            };
            match made {
                Ok(()) => columns.push((id, column)),
                Err(why) => {
                    let root = built.changes.root(name);
                    let left_out = Note::Failed(why, Then::LeftOut);
                    built.changes.note_at(self, root, left_out);
                }
            }
        }
        columns.sort_unstable_by_key(|&(id, _)| id);
        // A row that lost a component may make a table of its own, which no read table paid for.
        if columns.len() < registered {
            let signature: Vec<ComponentId> = columns.iter().map(|&(id, _)| id).collect();
            if !self.by_signature.contains_key(&signature[..]) {
                tally.keep(TABLE + signature.len() * TABLE_COLUMN)?;
            }
        }
        self.place(entity, row.id, columns);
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
        let parsed = Text::parse(text, 1)
            .map_err(|error| Error::new(codes::SNAPSHOT_SYNTAX, format!("{error:#}")))?;
        let id = self.components.get(TypeId::of::<T>());
        let id = id.ok_or_else(|| changed(format!("`{}` isn't registered", type_name::<T>())))?;
        let name = self.components.name(id);
        let ty = self.components.ty(id);
        let unbounded = Budget::default();
        let mut tally = Tally::new(&unbounded, "column");
        let changes = &mut Changes::default();
        let root = changes.root(name);
        let value = migrate(self, &ty, &NO_HINTS, &parsed, root, changes, &mut tally);
        let value = value.map_err(|why| changed(changes.said(self, &why)))?;
        let made = T::base().map_or_else(|| T::from_value(&value), |base| base.with_value(&value));
        made.map_err(|error| changed(format!("{error:#}")))
    }
}

/// The value of type `ty` (under its field's `hints`) that `text` gives as the type is now.
///
/// `text` was written for the type as it was. It is matched like [`World::load_whole_within`]
/// does, in `world`, whose entities are all there. Each change is noted in `changes` at `path`, a
/// path its [`root`](Changes::root) begins. A note names the value's kind, never the value, and
/// list or array elements share `[..]`. So one change to a type is noted once, however many values
/// it changed. Values alike match once ([`Memo`]).
///
/// It charges `tally` for the value's tree, given back once its row is built, and keeps a charge
/// for the strings and list elements a component built from it holds.
///
/// Fails, saying why, where `text` gives no value, such as for a variant the type no longer has.
/// It also fails past the budget, which then fails the load.
pub(super) fn migrate(
    world: &World,
    ty: &Type,
    hints: &Hints,
    text: &Text,
    path: u32,
    changes: &mut Changes,
    tally: &mut Tally<'_>,
) -> Result<Value, Why> {
    if tally.over() {
        return Err(Why::Over);
    }
    let types = world.components.types();
    let unheld = || Why::Unheld;
    let over = |_: Error| Why::Over;
    // A number taken as another kind hashes differently, so it's noted. Then a restore that is
    // otherwise equal isn't mistaken for a lossy one.
    let mut converted = |to: &'static str| {
        changes.note_at(world, path, Note::Converted(text.kind(), to));
    };
    let value = match (ty, text) {
        (Type::Opaque, _) => Value::Opaque,
        (&Type::Named(index), _) if matches!(types.info(index).shape, Shape::Opaque) => {
            Value::Opaque
        }
        (Type::Bool, &Text::Bool(b)) => Value::Bool(b),
        (
            &Type::Int { bits, signed },
            Text::Int(_) | Text::UInt(_) | Text::F32(_) | Text::F64(_),
        ) => {
            let n = match *text {
                Text::Int(n) => Some(i128::from(n)),
                Text::UInt(n) => Some(i128::from(n)),
                Text::F32(x) => whole(f64::from(x)),
                Text::F64(x) => whole(x),
                _ => None,
            };
            let (least, most) = match signed {
                true => (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1),
                false => (0, (1i128 << bits) - 1),
            };
            let n = n
                .filter(|n| (least..=most).contains(n))
                .ok_or_else(unheld)?;
            if let Text::F32(_) | Text::F64(_) = text {
                converted("an integer");
            }
            if signed {
                Value::Int(n as i64)
            } else {
                Value::UInt(n as u64)
            }
        }
        (Type::F32, &Text::F32(x)) => Value::F32(x),
        (Type::F64, &Text::F64(x)) => Value::F64(x),
        // Compared in `i128`, because it holds every 64-bit integer and a float's cast back. So a
        // saturating cast isn't taken for exact.
        (Type::F32, Text::F64(_) | Text::Int(_) | Text::UInt(_)) => {
            let x = match *text {
                Text::F64(x) if x.is_nan() || f64::from(x as f32) == x => Some(x as f32),
                Text::Int(n) if n as f32 as i128 == i128::from(n) => Some(n as f32),
                Text::UInt(n) if n as f32 as i128 == i128::from(n) => Some(n as f32),
                _ => None,
            };
            let x = x.ok_or_else(unheld)?;
            converted("an `F32`");
            Value::F32(x)
        }
        (Type::F64, Text::F32(_) | Text::Int(_) | Text::UInt(_)) => {
            let x = match *text {
                Text::F32(x) => Some(f64::from(x)),
                Text::Int(n) if n as f64 as i128 == i128::from(n) => Some(n as f64),
                Text::UInt(n) if n as f64 as i128 == i128::from(n) => Some(n as f64),
                _ => None,
            };
            let x = x.ok_or_else(unheld)?;
            converted("an `F64`");
            Value::F64(x)
        }
        (Type::String, Text::String(text)) => {
            tally.charge(text.len()).map_err(over)?;
            tally.keep(text.len()).map_err(over)?;
            Value::String(text.clone())
        }
        (Type::Vec2, &Text::Vec2(x, y)) => Value::Vec2([x, y].into()),
        (Type::Vec3, &Text::Vec3(x, y, z)) => Value::Vec3([x, y, z].into()),
        (Type::Vec4, &Text::Vec4(x, y, z, w)) => Value::Vec4([x, y, z, w].into()),
        (Type::DVec3, &Text::DVec3(x, y, z)) => Value::DVec3([x, y, z].into()),
        // Like a translation was before it was `f64`, widened exactly.
        (Type::DVec3, &Text::Vec3(x, y, z)) => {
            converted("a `DVec3`");
            Value::DVec3([x, y, z].map(f64::from).into())
        }
        (Type::Quat, &Text::Quat(x, y, z, w)) => {
            let rotation = Quat::from_xyzw(x, y, z, w);
            let length = rotation.length();
            if rotation.is_normalized() {
                Value::Quat(rotation)
            } else if length.is_finite() && length > 0.0 {
                // Rounding takes a rotation off unit length as it's multiplied tick after tick.
                // A rotation can't be set to such a value.
                changes.note_at(world, path, Note::Normalized);
                Value::Quat(rotation / length)
            } else {
                return Err(Why::NoRotation);
            }
        }
        (Type::Entity, Text::Entity(id)) => {
            Value::Entity(world.entity(id.0).unwrap_or(Entity::DEAD))
        }
        (Type::Entity, Text::Dead) => Value::Entity(Entity::DEAD),
        (Type::Texture, Text::Texture(at)) => match world.assets().texture(at) {
            Some(texture) => Value::Texture(texture),
            None => return Err(Why::NoAsset("texture", changes.child(path, at))),
        },
        (Type::Model, Text::Model(at)) => match world.assets().model(at) {
            Some(model) => Value::Model(model),
            None => return Err(Why::NoAsset("model", changes.child(path, at))),
        },
        (Type::Font, Text::Font(at)) => match world.assets().font(at) {
            Some(font) => Value::Font(font),
            None => return Err(Why::NoAsset("font", changes.child(path, at))),
        },
        (Type::Prefab, Text::Prefab(at)) => match world.assets().prefab(at) {
            Some(prefab) => Value::Prefab(prefab),
            None => return Err(Why::NoAsset("prefab", changes.child(path, at))),
        },
        (Type::Option(_), Text::None) => Value::Option(None),
        (Type::Option(inner), Text::Some(text)) => {
            tally.charge(size_of::<Value>()).map_err(over)?;
            match migrate(world, inner, hints, text, path, changes, tally) {
                Ok(value) => Value::Option(Some(Box::new(value))),
                Err(why) => {
                    changes.note_at(world, path, Note::Failed(why, Then::Nothing));
                    Value::Option(None)
                }
            }
        }
        (Type::List(inner), Text::List(items)) => {
            let count = items.len();
            tally
                .charge(count.saturating_mul(size_of::<Value>()))
                .map_err(over)?;
            let room = count.saturating_mul(most_inline(inner, types));
            tally.keep(room).map_err(over)?;
            let at = changes.elements(path);
            let mut values = Vec::with_capacity(count);
            for item in items {
                match migrate(world, inner, hints, item, at, changes, tally) {
                    Ok(value) => values.push(value),
                    Err(why) => changes.note_at(world, at, Note::Failed(why, Then::Dropped)),
                }
            }
            Value::List(values)
        }
        (&Type::Array(ref inner, len), Text::List(items)) => {
            if items.len() != len as usize {
                changes.note_at(world, path, Note::Elements(items.len(), len));
            }
            let room = (len as usize).saturating_mul(size_of::<Value>());
            tally.charge(room).map_err(over)?;
            let at = changes.elements(path);
            let mut values = Vec::with_capacity(len as usize);
            for i in 0..len as usize {
                let value = items
                    .get(i)
                    .map(|item| migrate(world, inner, hints, item, at, changes, tally));
                // Defaults are under the field's bounds, like a new component's elements.
                let made = || types.default_value(inner, hints);
                let value = match value {
                    Some(Ok(value)) => value,
                    Some(Err(why)) => {
                        changes.note_at(world, at, Note::Failed(why, Then::Default));
                        default(changes, at, made, tally)?
                    }
                    None => default(changes, at, made, tally)?,
                };
                values.push(value);
            }
            Value::List(values)
        }
        (&Type::Named(index), Text::Struct(given)) => match &types.info(index).shape {
            Shape::Struct { fields, .. } => {
                Value::Struct(fields_of(world, fields, given, path, changes, tally)?)
            }
            _ => return Err(Why::NotStruct),
        },
        (&Type::Named(index), Text::Variant(name, given)) => match &types.info(index).shape {
            Shape::Enum(variants) => {
                let path = changes.child(path, name);
                let Some(variant) = variants.iter().find(|variant| variant.name == *name) else {
                    return Err(Why::NoVariant(path));
                };
                let fields = fields_of(world, &variant.fields, given, path, changes, tally)?;
                Value::Variant(variant.name.clone(), fields)
            }
            _ => return Err(Why::NotEnum),
        },
        _ => return Err(Why::Kind(text.kind())),
    };
    Ok(value)
}

/// The values of `fields` that `given` gives, matched by name like [`migrate`] does, which charges
/// `tally` alike.
///
/// Each field `given` lacks, or whose value gives none, takes its default. A value that gives the
/// same names as the last at `path` matches as that one did ([`Changes::match_fields`]).
///
/// Fails, saying why, if such a field has no default, or past the budget.
fn fields_of(
    world: &World,
    fields: &[Field],
    given: &[(String, Text)],
    path: u32,
    changes: &mut Changes,
    tally: &mut Tally<'_>,
) -> Result<Vec<(Ident, Value)>, Why> {
    let types = world.components.types();
    let room = fields.len().saturating_mul(size_of::<(Ident, Value)>());
    tally.charge(room).map_err(|_| Why::Over)?;
    changes.match_fields(world, fields, given, path);
    let mut values = Vec::with_capacity(fields.len());
    for (at, field) in fields.iter().enumerate() {
        let (slot, path) = changes.slot(path, at);
        let (ty, meta) = (&field.ty, &field.meta);
        let made = || types.field_default(field);
        let value = match slot {
            _ if ty.is_opaque(types) => Value::Opaque,
            Some(slot) => match migrate(world, ty, meta, &given[slot].1, path, changes, tally) {
                Ok(value) => value,
                Err(why) => {
                    changes.note_at(world, path, Note::Failed(why, Then::Default));
                    default(changes, path, made, tally)?
                }
            },
            // The match noted it added.
            None => default(changes, path, made, tally)?,
        };
        values.push((field.name.clone(), value));
    }
    Ok(values)
}

/// The default of the part at `path`, which `made` makes the first time
/// ([`Changes::default_at`]). `tally` is charged for its tree, and for what a component built from
/// it keeps.
fn default(
    changes: &mut Changes,
    path: u32,
    made: impl FnOnce() -> Result<Value>,
    tally: &mut Tally<'_>,
) -> Result<Value, Why> {
    let value = changes.default_at(path, made);
    let value = value.map_err(|error| Why::Said(format!("{error:#}").into()))?;
    let held = heap(&value);
    let charged = tally.charge(held).and_then(|()| tally.keep(held));
    charged.map_err(|_| Why::Over)?;
    Ok(value)
}

/// Why [`migrate`] gives no value past the budget, which fails the load.
const OVER: &str = "the load is past its budget";

/// The bytes `value` holds on the heap: its strings, and the room of its lists, options, structs
/// and variants, theirs included.
fn heap(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        Value::Option(Some(value)) => size_of::<Value>() + heap(value),
        Value::List(items) => (items.iter())
            .map(|item| size_of::<Value>() + heap(item))
            .sum(),
        Value::Struct(fields) | Value::Variant(_, fields) => (fields.iter())
            .map(|(_, value)| size_of::<(Ident, Value)>() + heap(value))
            .sum(),
        _ => 0,
    }
}

/// The values of `row`, a row of text of a table of `types` types.
///
/// Fails with `snapshot.syntax` for values that aren't a list, and `snapshot.bad` for a list of
/// another length.
fn row_values(row: &ReadRow<'_>, types: usize) -> Result<Vec<Text>> {
    let line = row.line;
    let syntax = |what: &str| Error::new(codes::SNAPSHOT_SYNTAX, format!("line {line}: {what}"));
    let values = Text::parse(row.values, row.from);
    let values = values.map_err(|error| syntax(&format!("{error:#}")))?;
    let Text::List(values) = values else {
        return Err(syntax("a row's values are a list"));
    };
    if values.len() != types {
        let what = format!("line {line}: {} values for {types} types", values.len());
        return Err(Error::new(codes::SNAPSHOT_BAD, what));
    }
    Ok(values)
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
fn whole(x: f64) -> Option<i128> {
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
        let nones = vec!["None"; 1_000_000].join(", ");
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
    /// The table has 1,000 such columns, typed as an empty struct, and 1,000 rows.
    #[test]
    fn columns_no_type_has_are_noted_once_each() {
        use std::fmt::Write as _;

        let (columns, rows) = (1000_u32, 1000_u32);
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
            1000
        );
        let mut world = World::seeded(16);
        let (from_bytes, changes) = crate::allocations::counted(|| world.load_packed(&bytes, true));
        assert_eq!(notes(&changes.expect("loaded")), want);
        assert_eq!(
            world.entities(None).map_or(0, |entities| entities.len()),
            1000
        );
        // A note a row would make a million.
        for allocations in [from_text, from_bytes] {
            assert!(allocations < 100_000, "{allocations} allocations");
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

    parts!(P0 P1 P2 P3 P4 P5 P6 P7 P8 P9 P10 P11);

    /// The tables rows make as they lose components are charged to the budget.
    ///
    /// Each of 4,096 rows leaves out another set of its 12 parts, so each makes a table of its own.
    #[test]
    fn tables_that_rows_make_as_they_lose_components_are_charged() {
        use std::fmt::Write as _;

        let names: Vec<String> = (0..12).map(|part| format!("P{part}")).collect();
        let mut text = format!(
            "stream 0000000000000001\nslots 4096\nfree\nvacant\ntable {}\n",
            names.join(" ")
        );
        for row in 0..4096_u32 {
            let values: Vec<&str> = (0..12)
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
        assert_eq!(world.tables.len(), 4096, "a table for each set of parts");
        let mut world = with_parts();
        let budget = Budget::new(8 << 20);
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
}
