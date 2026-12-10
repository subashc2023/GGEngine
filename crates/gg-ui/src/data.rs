//! A UI's data as code sets it: a slot for each name its file declares.
//!
//! The model has a clock that moves with each write: a `set`, or a list whole. Two marks of it say
//! what a write did:
//!
//! - A value **moved** when a write made it another value. What reads it is worked out again.
//! - A slot was **set** when it was written, the same value or not. After the player changed a
//!   widget whose value can't be written here, such as one bound to a test, that puts the data's
//!   value back ([`tree::touched`](crate::tree::touched)).
//!
//! Widgets write here too ([`Model::write`]), as if code had.

use std::fmt::{self, Write as _};
use std::iter::repeat_n;
use std::mem;
use std::ops::Range;
use std::sync::Arc;

use gg_core::math::Vec4;

use crate::codes;
use crate::diag::{Warnings, brief, suggest};
use crate::host::{Data, Key};
use crate::node::{IdentMap, hash, write_key};
use crate::template::{Const, Holds, List, Template, Type, Values};

/// A UI's slots, each with its value and when it moved and was set.
#[derive(Debug, Default)]
pub(crate) struct Model {
    /// As the template numbers them.
    slots: Vec<Slot>,
    /// Each slot by its name's hash. Check the name: two may share a hash.
    by_name: IdentMap,
    texts: Texts,
    /// How many writes there were. 0 is before the first.
    clock: u64,
    /// See [`stale`](Self::stale).
    stale: bool,
    faults: Faults,
    /// What's being formatted, kept for its room.
    scratch: String,
    /// The hashes of the keys that the list being written has so far, once one needs a search.
    keys: IdentMap,
}

#[derive(Debug)]
struct Slot {
    name: Arc<str>,
    /// When its value, or a value of its items, last moved. Keys aren't counted: the tree is built
    /// again when one moves.
    moved: u64,
    /// When code last wrote it, whatever it wrote. 0 if it never did.
    set: u64,
    holds: Held,
}

#[derive(Debug)]
enum Held {
    One(Cell),
    List(Items),
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    value: Value,
    moved: u64,
    /// Whether code gave it. Otherwise it's the file's, and a file read again may change it.
    given: bool,
}

#[derive(Clone, Copy, Debug)]
enum Value {
    Number(f64),
    Flag(bool),
    Text(Slice),
    Color(Vec4),
    Image(Slice),
}

/// A list's items. Those past `len` are only room for more.
#[derive(Debug)]
struct Items {
    /// Each field and its value for an item that leaves it out.
    fields: Vec<(Arc<str>, Const)>,
    /// Whether the file's keys are numbers. `None` for a file that shows no item.
    numbered: Option<bool>,
    /// Whether code wrote it. Otherwise its items are the file's, some maybe with what the player
    /// put in them.
    given: bool,
    len: usize,
    keys: Vec<Keyed>,
    /// A row for each key, of a cell for each field.
    cells: Vec<Cell>,
}

#[derive(Clone, Copy, Debug)]
struct Keyed {
    key: KeyValue,
    /// [`hash`] of what [`write_key`] writes, which is how items are told apart: 7 and "7" are one.
    hash: u64,
}

#[derive(Clone, Copy, Debug)]
enum KeyValue {
    Number(u64),
    Name(Slice),
}

/// A text of [`Texts`].
#[derive(Clone, Copy, Debug, Default)]
struct Slice {
    start: usize,
    len: usize,
}

impl Slice {
    fn range(self) -> Range<usize> {
        self.start..self.start + self.len
    }
}

impl From<Range<usize>> for Slice {
    fn from(range: Range<usize>) -> Self {
        Self {
            start: range.start,
            len: range.len(),
        }
    }
}

/// Every text of a model, one after another.
#[derive(Debug, Default)]
struct Texts {
    buffer: String,
    /// Where the buffer is written whole again, and swapped.
    spare: String,
    /// The bytes of `buffer` that are no text's.
    dead: usize,
}

impl Texts {
    fn get(&self, at: Slice) -> &str {
        &self.buffer[at.range()]
    }

    fn add(&mut self, text: &str) -> Slice {
        let start = self.buffer.len();
        self.buffer.push_str(text);
        Slice::from(start..self.buffer.len())
    }

    /// Makes the text at `at` `text`. False if it was.
    fn put(&mut self, at: &mut Slice, text: &str) -> bool {
        if self.get(*at) == text {
            return false;
        }
        let Self {
            buffer,
            spare,
            dead,
        } = self;
        *at = rewrite(buffer, spare, dead, at.range(), text).into();
        true
    }
}

/// The least dead bytes that a buffer of texts is written whole again for.
const LEAST_DEAD: usize = 1024;

/// Puts `text` in place of the text at `at` of `buffer`, in its place if it fits, else at the end.
///
/// Gives where it is. `dead` counts the bytes that are no text's after it. `spare` is written over.
pub(crate) fn rewrite(
    buffer: &mut String,
    spare: &mut String,
    dead: &mut usize,
    at: Range<usize>,
    text: &str,
) -> Range<usize> {
    let room = at.len();
    if text.len() > room {
        let start = buffer.len();
        buffer.push_str(text);
        *dead += room;
        return start..buffer.len();
    }
    // Filled to the old text's end, so every byte between texts is a character of its own.
    spare.clear();
    spare.push_str(text);
    spare.extend(repeat_n(' ', room - text.len()));
    buffer.replace_range(at.clone(), spare);
    *dead += room - text.len();
    at.start..at.start + text.len()
}

/// Whether a buffer of `len` bytes, `dead` of them no text's, is to be written whole again.
///
/// The rest are at least as many as what's copied, so a byte written costs at most one copied.
pub(crate) fn crowded(len: usize, dead: usize) -> bool {
    dead > most_dead(len - dead)
}

/// Gives `buffer` the room that texts of `live` bytes in all need until it's [`crowded`], and more.
///
/// So once both buffers of a pair have it, texts that change allocate nothing. If it lacks the
/// room, it gets that of twice the texts, for values that grow a little longer.
pub(crate) fn reserve(buffer: &mut String, live: usize) {
    let wanted = |live: usize| live + 2 * most_dead(live);
    if buffer.capacity() < wanted(live) {
        buffer.reserve(wanted(2 * live).saturating_sub(buffer.len()));
    }
}

fn most_dead(live: usize) -> usize {
    live.max(LEAST_DEAD)
}

/// What code wrote that the tree's file doesn't take, until the next rebind tells of it.
///
/// It waits because a file read again, which the rebuild before that takes up, may declare it.
#[derive(Debug, Default)]
struct Faults {
    list: Vec<Fault>,
    /// The names, a field's after its list's and a dot.
    names: String,
}

#[derive(Debug)]
struct Fault {
    /// Of `names`, with the field or `key`.
    whole: Range<usize>,
    /// How much of that is the name's own.
    name: usize,
    of: Of,
    given: Type,
}

/// What of a name a [`Fault`] is about.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Of {
    Itself,
    /// A field of an item.
    Field,
    /// An item's key.
    Key,
}

impl Faults {
    /// Notes, once, that code gave `name` a value of type `given`.
    fn add(&mut self, name: &str, given: Type) {
        self.add_of(name, "", Of::Itself, given);
    }

    /// Notes, once, that code gave `field` of an item of `name`, or its key, a value of type
    /// `given`.
    fn add_of(&mut self, name: &str, field: &str, of: Of, given: Type) {
        let start = self.names.len();
        self.names.push_str(name);
        if of != Of::Itself {
            self.names.push('.');
            self.names.push_str(field);
        }
        let whole = start..self.names.len();
        let (known, new) = self.names.split_at(start);
        if (self.list.iter()).any(|fault| fault.of == of && known[fault.whole.clone()] == *new) {
            self.names.truncate(start);
            return;
        }
        let name = name.len();
        self.list.push(Fault {
            whole,
            name,
            of,
            given,
        });
    }
}

impl Value {
    fn ty(&self) -> Type {
        match self {
            Self::Number(_) => Type::Number,
            Self::Flag(_) => Type::Flag,
            Self::Text(_) => Type::Text,
            Self::Color(_) => Type::Color,
            Self::Image(_) => Type::Image,
        }
    }

    fn add(value: Data<'_>, texts: &mut Texts) -> Self {
        match value {
            Data::Number(number) => Self::Number(number),
            Data::Flag(flag) => Self::Flag(flag),
            Data::Color(color) => Self::Color(color),
            Data::Text(text) => Self::Text(texts.add(text)),
            Data::Asset(name) => Self::Image(texts.add(name)),
        }
    }

    fn data<'a>(&self, texts: &'a Texts) -> Data<'a> {
        match *self {
            Self::Number(number) => Data::Number(number),
            Self::Flag(flag) => Data::Flag(flag),
            Self::Color(color) => Data::Color(color),
            Self::Text(text) => Data::Text(texts.get(text)),
            Self::Image(name) => Data::Asset(texts.get(name)),
        }
    }
}

impl Cell {
    /// The file's own value.
    fn of(value: &Const, texts: &mut Texts) -> Self {
        Self {
            value: Value::add(value.data(), texts),
            moved: 0,
            given: false,
        }
    }

    /// Makes it `value` at `clock`. `None` if it's of another type, else whether it moved.
    ///
    /// Text and images' names go in place of each other. A number that isn't one equals itself, so
    /// setting it each frame changes nothing.
    fn put(&mut self, value: Data<'_>, clock: u64, texts: &mut Texts) -> Option<bool> {
        let same = |a: f32, b: f32| a == b || (a.is_nan() && b.is_nan());
        let moved = match (&mut self.value, value) {
            (Value::Number(old), Data::Number(new)) => {
                let moved = *old != new && !(old.is_nan() && new.is_nan());
                *old = new;
                moved
            }
            (Value::Flag(old), Data::Flag(new)) => mem::replace(old, new) != new,
            (Value::Color(old), Data::Color(new)) => {
                let (was, is) = (old.to_array(), new.to_array());
                *old = new;
                (0..4).any(|lane| !same(was[lane], is[lane]))
            }
            (Value::Text(old) | Value::Image(old), Data::Text(new) | Data::Asset(new)) => {
                texts.put(old, new)
            }
            _ => return None,
        };
        if moved {
            self.moved = clock;
        }
        Some(moved)
    }
}

/// The type of a value code gives.
fn type_of(value: Data<'_>) -> Type {
    match value {
        Data::Number(_) => Type::Number,
        Data::Flag(_) => Type::Flag,
        Data::Text(_) => Type::Text,
        Data::Color(_) => Type::Color,
        Data::Asset(_) => Type::Image,
    }
}

/// The type of a key, of the file's or code's.
fn key_type(numbered: bool) -> Type {
    match numbered {
        true => Type::Number,
        false => Type::Text,
    }
}

impl Items {
    /// `list`'s fields and the items its file shows.
    fn new(list: &List, texts: &mut Texts, scratch: &mut String) -> Self {
        let starts = list.starts();
        let mut items = Self {
            fields: list.fields.clone(),
            numbered: (!list.items.is_empty()).then_some(list.numbered),
            given: false,
            len: starts.len(),
            keys: Vec::with_capacity(starts.len()),
            cells: Vec::with_capacity(starts.len() * list.fields.len()),
        };
        for (key, values) in starts {
            let key = match key {
                Const::Number(number) => Key::Number(*number as u64),
                Const::Text(name) => Key::Name(name),
                // The compiler refuses every other.
                _ => Key::Number(0),
            };
            items.keys.push(Keyed::new(key, texts, scratch));
            let cells = values.iter().map(|value| Cell::of(value, texts));
            items.cells.extend(cells);
        }
        items
    }

    /// The place of `field` among the fields, looked for from `from` on first.
    fn field(&self, field: &str, from: usize) -> Option<usize> {
        let named = |at: &usize| *self.fields[*at].0 == *field;
        (from..self.fields.len())
            .find(named)
            .or_else(|| (0..from.min(self.fields.len())).find(named))
    }

    fn cell(&self, item: usize, field: usize) -> Option<&Cell> {
        let within = item < self.keys.len() && field < self.fields.len();
        within.then(|| &self.cells[item * self.fields.len() + field])
    }
}

impl Keyed {
    fn new(key: Key<'_>, texts: &mut Texts, scratch: &mut String) -> Self {
        Self {
            hash: hash_key(key, scratch),
            key: match key {
                Key::Number(number) => KeyValue::Number(number),
                Key::Name(name) => KeyValue::Name(texts.add(name)),
            },
        }
    }

    /// Whether it's `key`, as code gave it.
    fn is(&self, key: Key<'_>, texts: &Texts) -> bool {
        match (self.key, key) {
            (KeyValue::Number(known), Key::Number(given)) => known == given,
            (KeyValue::Name(known), Key::Name(given)) => texts.get(known) == given,
            _ => false,
        }
    }
}

/// The hash of `key` as a node's name has it. `scratch` is written over.
fn hash_key(key: Key<'_>, scratch: &mut String) -> u64 {
    if let Key::Name(name) = key {
        return hash(name);
    }
    scratch.clear();
    write_key(key, scratch);
    hash(scratch)
}

impl Model {
    /// The slots of `template`, at their defaults.
    pub(crate) fn new(template: &Template) -> Self {
        let mut model = Self::default();
        for slot in &template.slots {
            let Self { texts, scratch, .. } = &mut model;
            let holds = match &slot.holds {
                Holds::One(value) => Held::One(Cell::of(value, texts)),
                Holds::List(list) => Held::List(Items::new(list, texts, scratch)),
            };
            let at = model.slots.len() as u32;
            model.by_name.entry(hash(&slot.name)).or_insert(at);
            model.slots.push(Slot {
                name: slot.name.clone(),
                moved: 0,
                set: 0,
                holds,
            });
        }
        model.make_room();
        model
    }

    /// Takes up `template`, the file read again: what code set stays, by name, and the rest is the
    /// file's.
    ///
    /// What code set of a name whose type changed is dropped. Items stay, their fields by name.
    pub(crate) fn adopt(&mut self, template: &Template) {
        let old = mem::replace(self, Self::new(template));
        self.clock = old.clock + 1;
        self.faults = old.faults;
        for slot in &old.slots {
            let Some(at) = self.find(&slot.name).filter(|_| slot.set > 0) else {
                continue;
            };
            let Self {
                slots,
                texts,
                scratch,
                clock,
                ..
            } = self;
            let new = &mut slots[at];
            match (&slot.holds, &mut new.holds) {
                (Held::One(from), Held::One(to)) => {
                    if to.put(from.value.data(&old.texts), *clock, texts).is_none() {
                        continue;
                    }
                    to.given = true;
                }
                (Held::List(from), Held::List(to)) if from.given => {
                    to.take(from, &old.texts, *clock, texts, scratch);
                }
                (Held::List(from), Held::List(to)) => to.keep(from, &old.texts, *clock, texts),
                _ => continue,
            }
            (new.set, new.moved) = (slot.set, *clock);
        }
        // Without the texts of the items that code's replaced.
        self.copy_texts();
        self.make_room();
    }

    fn find(&self, name: &str) -> Option<usize> {
        let at = *self.by_name.get(&hash(name))? as usize;
        match *self.slots[at].name == *name {
            true => Some(at),
            false => self.slots.iter().position(|slot| *slot.name == *name),
        }
    }

    /// Whether a list's keys changed since the tree was built, so it's to be built again.
    pub(crate) fn stale(&self) -> bool {
        self.stale
    }

    /// Says that the tree was built from the lists as they are. Their texts get their room now, as
    /// that frame allocates anyway.
    pub(crate) fn built(&mut self) {
        self.stale = false;
        self.make_room();
    }

    /// How many writes there were. What moved or was set since has a later mark.
    pub(crate) fn clock(&self) -> u64 {
        self.clock
    }

    /// When `slot`, or anything in its list, last moved.
    pub(crate) fn moved(&self, slot: u16) -> u64 {
        self.slots.get(slot as usize).map_or(0, |slot| slot.moved)
    }

    /// When `field` of item `item` of the list in slot `list` last moved.
    pub(crate) fn field_moved(&self, list: u16, item: u32, field: u16) -> u64 {
        let items = self.items(list);
        let cell = items.and_then(|items| items.cell(item as usize, field as usize));
        cell.map_or(0, |cell| cell.moved)
    }

    /// When code last set `slot`, the same value or not. A list is set whole.
    pub(crate) fn set_at(&self, slot: u16) -> u64 {
        self.slots.get(slot as usize).map_or(0, |slot| slot.set)
    }

    /// How many items the list in slot `list` has.
    pub(crate) fn len(&self, list: u16) -> u32 {
        self.items(list).map_or(0, |items| items.len as u32)
    }

    /// The [`hash`] of the key of item `item`, as [`write_key`] writes it.
    pub(crate) fn key_hash(&self, list: u16, item: u32) -> u64 {
        let key = self
            .items(list)
            .and_then(|items| items.keys.get(item as usize));
        key.map_or(0, |key| key.hash)
    }

    fn items(&self, list: u16) -> Option<&Items> {
        match &self.slots.get(list as usize)?.holds {
            Held::List(items) => Some(items),
            Held::One(_) => None,
        }
    }

    /// See [`UiInstance::set`](crate::UiInstance::set).
    ///
    /// - A name that isn't there, or is of another type, waits for [`tell`](Self::tell).
    /// - Text given to a slot that holds an image names one.
    /// - The same value again moves nothing. The slot counts as set all the same.
    pub(crate) fn set(&mut self, name: &str, value: Data<'_>) {
        self.clock += 1;
        let Some(at) = self.find(name) else {
            return self.faults.add(name, type_of(value));
        };
        let slot = &mut self.slots[at];
        let put = match &mut slot.holds {
            Held::One(cell) => {
                let put = cell.put(value, self.clock, &mut self.texts);
                cell.given |= put.is_some();
                put
            }
            Held::List(_) => None,
        };
        let Some(moved) = put else {
            return self.faults.add(name, type_of(value));
        };
        slot.set = self.clock;
        if moved {
            slot.moved = self.clock;
            self.compact();
        }
    }

    /// See [`UiInstance::declares`](crate::UiInstance::declares).
    pub(crate) fn declares(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    /// See [`UiInstance::reset`](crate::UiInstance::reset). `template` is what the slots were made
    /// from.
    pub(crate) fn reset(&mut self, name: &str, template: &Template) {
        let slot = self.find(name).and_then(|at| template.slots.get(at));
        if let Some(Holds::One(value)) = slot.map(|slot| &slot.holds) {
            self.set(name, value.data());
        }
    }

    /// Puts the player's `value` in `slot`, or in the field and item of its list that `of` is.
    ///
    /// It's as if code had set it: what reads it follows, and a file read again keeps it.
    pub(crate) fn write(&mut self, slot: u16, of: Option<(u16, u32)>, value: Data<'_>) {
        self.clock += 1;
        let Some(slot) = self.slots.get_mut(slot as usize) else {
            return;
        };
        let cell = match (&mut slot.holds, of) {
            (Held::One(cell), None) => Some(cell),
            (Held::List(items), Some((field, item))) if (item as usize) < items.len => {
                let at = item as usize * items.fields.len() + field as usize;
                items.cells.get_mut(at)
            }
            _ => None,
        };
        let put = cell.and_then(|cell| {
            let put = cell.put(value, self.clock, &mut self.texts);
            cell.given |= put.is_some();
            put
        });
        let Some(moved) = put else {
            return;
        };
        slot.set = self.clock;
        if moved {
            slot.moved = self.clock;
            self.compact();
        }
    }

    /// See [`UiInstance::set_fmt`](crate::UiInstance::set_fmt).
    pub(crate) fn set_fmt(&mut self, name: &str, value: fmt::Arguments<'_>) {
        let text = self.written(value);
        self.set(name, Data::Text(&text));
        self.scratch = text;
    }

    /// `value` as text, in `scratch`'s room. Give it back.
    fn written(&mut self, value: fmt::Arguments<'_>) -> String {
        let mut text = mem::take(&mut self.scratch);
        text.clear();
        // A value that fails to write itself leaves what it wrote.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a value that fails to write itself leaves what it wrote"
        )]
        let _ = text.write_fmt(value);
        text
    }

    /// See [`UiInstance::list`](crate::UiInstance::list).
    pub(crate) fn list<'a>(&'a mut self, name: &str, warnings: &'a mut Warnings) -> ListWriter<'a> {
        self.clock += 1;
        let found = self.find(name);
        let list = found.filter(|at| matches!(self.slots[*at].holds, Held::List(_)));
        match list {
            Some(at) => self.slots[at].set = self.clock,
            None => self.faults.add(name, Type::List(0)),
        }
        if let Some(Held::List(items)) = list.map(|at| &mut self.slots[at].holds) {
            items.given = true;
        }
        ListWriter {
            model: self,
            warnings,
            list,
            len: 0,
            next: 0,
            open: false,
            searches: false,
        }
    }

    /// Warns of what code set since the last time that the file doesn't take: `ui.unbound` and
    /// `ui.wrong_type`.
    pub(crate) fn tell(&mut self, warnings: &mut Warnings) {
        if self.faults.list.is_empty() {
            return;
        }
        let Faults { mut list, names } = mem::take(&mut self.faults);
        for fault in list.drain(..) {
            self.tell_one(&fault, &names[fault.whole.clone()], warnings);
        }
        self.faults = Faults { list, names };
        self.faults.names.clear();
    }

    fn tell_one(&self, fault: &Fault, whole: &str, warnings: &mut Warnings) {
        let name = &whole[..fault.name];
        let field = whole.get(fault.name + 1..).unwrap_or_default();
        let Some(slot) = self.find(name) else {
            return warnings.once(codes::UI_UNBOUND, name, |ui| {
                let near = suggest(name, self.slots.iter().map(|slot| &*slot.name));
                let name = brief(name);
                format!("code sets `{name}`, which UI `{ui}` doesn't declare in `data`{near}")
            });
        };
        let wanted = match (fault.of, &self.slots[slot].holds) {
            (Of::Itself, Held::One(cell)) => cell.value.ty(),
            (Of::Itself, Held::List(_)) => Type::List(0),
            // The list became something else, and its next write says so.
            (Of::Field | Of::Key, Held::One(_)) => return,
            (Of::Key, Held::List(items)) => items.numbered.map_or(fault.given, key_type),
            (Of::Field, Held::List(items)) => {
                let Some(at) = items.field(field, 0) else {
                    return warnings.once(codes::UI_UNBOUND, whole, |ui| {
                        let near = suggest(field, items.fields.iter().map(|(name, _)| &**name));
                        match field {
                            "key" => format!(
                                "code sets the `key` of an item of `{name}` in UI `{ui}` as a \
                                 field: it's what the item is added with"
                            ),
                            _ => format!(
                                "code sets `{}` of an item of `{name}`, and the list's first item \
                                 in UI `{ui}`, which names every field, has none{near}",
                                brief(field)
                            ),
                        }
                    });
                };
                items.fields[at].1.ty()
            }
        };
        if !fits(fault.given, wanted) {
            warnings.once(codes::UI_WRONG_TYPE, whole, |ui| {
                let of = match fault.of {
                    Of::Itself => String::new(),
                    Of::Field | Of::Key => format!("the `{field}` of "),
                };
                let (wanted, given) = (wanted.called(), fault.given.called());
                format!("{of}`{name}` in UI `{ui}` is {wanted}, and code gives it {given}")
            });
        }
    }

    /// Writes the texts whole again if too many of the buffer's bytes are no text's.
    fn compact(&mut self) {
        if crowded(self.texts.buffer.len(), self.texts.dead) {
            self.copy_texts();
        }
    }

    fn copy_texts(&mut self) {
        let Texts {
            buffer,
            spare,
            dead,
        } = &mut self.texts;
        spare.clear();
        reserve(spare, buffer.len() - *dead);
        let mut copy = |text: &mut Slice| {
            let start = spare.len();
            spare.push_str(&buffer[text.range()]);
            text.start = start;
        };
        let mut copy_cell = |cell: &mut Cell| {
            if let Value::Text(text) | Value::Image(text) = &mut cell.value {
                copy(text);
            }
        };
        for slot in &mut self.slots {
            match &mut slot.holds {
                Held::One(cell) => copy_cell(cell),
                Held::List(items) => items.cells.iter_mut().for_each(&mut copy_cell),
            }
        }
        for slot in &mut self.slots {
            if let Held::List(items) = &mut slot.holds {
                for key in &mut items.keys {
                    if let KeyValue::Name(name) = &mut key.key {
                        copy(name);
                    }
                }
            }
        }
        mem::swap(buffer, spare);
        *dead = 0;
    }

    /// Gives both buffers of texts their room, so the first values that change allocate nothing.
    fn make_room(&mut self) {
        let live = self.texts.buffer.len() - self.texts.dead;
        reserve(&mut self.texts.buffer, live);
        self.texts.spare.clear();
        reserve(&mut self.texts.spare, live);
    }
}

/// Whether a value of type `given` can go where `wanted` is, as [`Cell::put`] says.
fn fits(given: Type, wanted: Type) -> bool {
    let words = |ty| matches!(ty, Type::Text | Type::Image);
    given == wanted || (words(given) && words(wanted))
}

impl Items {
    /// Keeps what the player put in the items of `from`, the list as its file had it before: in
    /// those of the same key, in the fields both have.
    fn keep(&mut self, from: &Self, old: &Texts, clock: u64, texts: &mut Texts) {
        for (item, key) in self.keys.iter().enumerate() {
            let Some(was) = from.keys.iter().position(|was| was.hash == key.hash) else {
                continue;
            };
            for (field, (name, _)) in self.fields.iter().enumerate() {
                let was = from.field(name, 0).and_then(|at| from.cell(was, at));
                if let Some(was) = was.filter(|was| was.given) {
                    let cell = &mut self.cells[item * self.fields.len() + field];
                    let put = cell.put(was.value.data(old), clock, texts);
                    cell.given = put.is_some();
                }
            }
        }
    }

    /// Takes the items of `from`, the list as its file had it before, with the fields both have.
    fn take(
        &mut self,
        from: &Self,
        old: &Texts,
        clock: u64,
        texts: &mut Texts,
        scratch: &mut String,
    ) {
        (self.len, self.given) = (from.len, true);
        self.keys.clear();
        self.cells.clear();
        for item in 0..from.len {
            let key = match from.keys[item].key {
                KeyValue::Number(number) => Key::Number(number),
                KeyValue::Name(name) => Key::Name(old.get(name)),
            };
            self.keys.push(Keyed::new(key, texts, scratch));
            for (name, value) in &self.fields {
                let mut cell = Cell::of(value, texts);
                let was = from.field(name, 0).and_then(|at| from.cell(item, at));
                if let Some(was) = was.filter(|was| was.given) {
                    let put = cell.put(was.value.data(old), clock, texts);
                    cell.given = put.is_some();
                }
                self.cells.push(cell);
            }
        }
    }
}

impl Values for Model {
    fn slot(&self, slot: u16) -> Data<'_> {
        match self.slots.get(slot as usize).map(|slot| &slot.holds) {
            Some(Held::One(cell)) => cell.value.data(&self.texts),
            _ => Data::Number(0.0),
        }
    }

    fn field(&self, list: u16, item: u32, field: u16) -> Data<'_> {
        let items = self.items(list);
        let cell = items.and_then(|items| items.cell(item as usize, field as usize));
        cell.map_or(Data::Number(0.0), |cell| cell.value.data(&self.texts))
    }

    fn count(&self, list: u16) -> u32 {
        self.len(list)
    }

    fn key(&self, list: u16, item: u32) -> Key<'_> {
        let items = self.items(list);
        match items.and_then(|items| items.keys.get(item as usize)) {
            Some(Keyed {
                key: KeyValue::Name(name),
                ..
            }) => Key::Name(self.texts.get(*name)),
            Some(Keyed {
                key: KeyValue::Number(number),
                ..
            }) => Key::Number(*number),
            None => Key::Number(0),
        }
    }
}

/// Writes a list whole, as [`UiInstance::list`](crate::UiInstance::list) says. Dropping it ends the
/// list.
#[derive(Debug)]
pub struct ListWriter<'a> {
    model: &'a mut Model,
    warnings: &'a mut Warnings,
    /// The list's slot. `None` for a name that holds none, whose items go nowhere.
    list: Option<usize>,
    /// How many items it has been given.
    len: usize,
    /// The field after the one last set, which is likely the next.
    next: usize,
    /// Whether the last item given is in the list, and its fields can still be set.
    open: bool,
    /// Whether a key wasn't where it was, so each is looked for among those before it.
    searches: bool,
}

impl<'a> ListWriter<'a> {
    /// Adds an item after those given. `key` tells it from the others.
    ///
    /// A second item of one key is dropped, and warns `ui.duplicate_key` once. A key of another
    /// type than the file's, a name where those are numbers, warns `ui.wrong_type` and is kept.
    pub fn item<'k>(&mut self, key: impl Into<Key<'k>>) -> ItemWriter<'_, 'a> {
        self.end_item();
        self.open = self.add(key.into());
        ItemWriter { list: self }
    }

    /// Adds an item of `key`, its fields not given yet. False if it's not to be in the list.
    fn add(&mut self, key: Key<'_>) -> bool {
        let Model {
            slots,
            texts,
            stale,
            faults,
            scratch,
            keys,
            ..
        } = &mut *self.model;
        let Some(slot) = self.list.map(|at| &mut slots[at]) else {
            return false;
        };
        let Held::List(items) = &mut slot.holds else {
            return false;
        };
        let numbered = matches!(key, Key::Number(_));
        if items.numbered.is_some_and(|file| file != numbered) {
            faults.add_of(&slot.name, "key", Of::Key, key_type(numbered));
        }
        let at = self.len;
        // The keys up to here are those it had, so no two are the same, until one isn't in place.
        let stays = at < items.len && items.keys[at].is(key, texts);
        let hash = match stays {
            true => items.keys[at].hash,
            false => hash_key(key, scratch),
        };
        if !stays && !self.searches {
            self.searches = true;
            keys.clear();
            keys.extend(items.keys[..at].iter().map(|key| (key.hash, 0)));
        }
        if self.searches && keys.insert(hash, 0).is_some() {
            let name = &slot.name;
            self.warnings.once(codes::UI_DUPLICATE_KEY, name, |ui| {
                let mut written = String::new();
                write_key(key, &mut written);
                format!(
                    "code gives two items of `{name}` in UI `{ui}` the key `{}`: each item's is \
                     its own, so the second isn't shown",
                    brief(&written)
                )
            });
            return false;
        }
        self.len += 1;
        self.next = 0;
        if at == items.keys.len() {
            items.keys.push(Keyed::new(key, texts, scratch));
            for (_, value) in &items.fields {
                items.cells.push(Cell::of(value, texts));
            }
        } else if !stays {
            let old = &mut items.keys[at];
            old.hash = hash;
            match (&mut old.key, key) {
                (KeyValue::Name(old), Key::Name(name)) => {
                    texts.put(old, name);
                }
                (old, Key::Number(number)) => {
                    if let KeyValue::Name(name) = old {
                        texts.dead += name.len;
                    }
                    *old = KeyValue::Number(number);
                }
                (old, Key::Name(name)) => *old = KeyValue::Name(texts.add(name)),
            }
        }
        // At once, not as the writer drops: a writer that's leaked then still has the tree built.
        *stale |= !stays;
        let fields = items.fields.len();
        for cell in &mut items.cells[at * fields..(at + 1) * fields] {
            cell.given = false;
        }
        true
    }

    /// Gives the fields that the last item left out what the file gives them.
    fn end_item(&mut self) {
        if !mem::take(&mut self.open) {
            return;
        }
        let model = &mut *self.model;
        let slot = self.list.map(|at| &mut model.slots[at]);
        let Some(Slot {
            holds: Held::List(items),
            moved,
            ..
        }) = slot
        else {
            return;
        };
        let start = (self.len - 1) * items.fields.len();
        for (cell, (_, value)) in items.cells[start..].iter_mut().zip(&items.fields) {
            if !cell.given && cell.put(value.data(), model.clock, &mut model.texts) == Some(true) {
                *moved = model.clock;
            }
        }
    }

    /// Whether the list's items have `field`.
    fn declares(&self, field: &str) -> bool {
        let slot = self.list.map(|at| &self.model.slots[at].holds);
        matches!(slot, Some(Held::List(items)) if items.field(field, self.next).is_some())
    }

    fn set(&mut self, field: &str, value: Data<'_>) {
        if !self.open {
            return;
        }
        let model = &mut *self.model;
        let Some(slot) = self.list.map(|at| &mut model.slots[at]) else {
            return;
        };
        let Held::List(items) = &mut slot.holds else {
            return;
        };
        let put = items.field(field, self.next).and_then(|at| {
            self.next = at + 1;
            let cell = &mut items.cells[(self.len - 1) * items.fields.len() + at];
            let put = cell.put(value, model.clock, &mut model.texts);
            cell.given |= put.is_some();
            put
        });
        match put {
            Some(true) => slot.moved = model.clock,
            Some(false) => {}
            None => {
                (model.faults).add_of(&slot.name, field, Of::Field, type_of(value));
            }
        }
    }
}

impl Drop for ListWriter<'_> {
    fn drop(&mut self) {
        self.end_item();
        let model = &mut *self.model;
        if let Some(Slot {
            holds: Held::List(items),
            ..
        }) = self.list.map(|at| &mut model.slots[at])
            && items.len != self.len
        {
            (items.len, model.stale) = (self.len, true);
        }
        model.compact();
    }
}

/// Sets the fields of an item just added. A field left out takes the value of the first item in the
/// file's `data`.
#[derive(Debug)]
pub struct ItemWriter<'w, 'a> {
    list: &'w mut ListWriter<'a>,
}

impl ItemWriter<'_, '_> {
    /// Sets `field`, as [`UiInstance::set`](crate::UiInstance::set) sets a name.
    pub fn set<'v>(self, field: &str, value: impl Into<Data<'v>>) -> Self {
        self.list.set(field, value.into());
        self
    }

    /// Like [`set`](Self::set), for a field that the list may not have: then it does nothing.
    pub fn offer<'v>(self, field: &str, value: impl Into<Data<'v>>) -> Self {
        if self.list.declares(field) {
            self.list.set(field, value.into());
        }
        self
    }

    /// Sets `field` to text written from `value`, as
    /// [`UiInstance::set_fmt`](crate::UiInstance::set_fmt) sets a name:
    /// `list.item(id).set_fmt("price", format_args!("{gold} g"))`.
    pub fn set_fmt(self, field: &str, value: impl fmt::Display) -> Self {
        let text = self.list.model.written(format_args!("{value}"));
        self.list.set(field, Data::Text(&text));
        self.list.model.scratch = text;
        self
    }
}

#[cfg(test)]
mod tests;
