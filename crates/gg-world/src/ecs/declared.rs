//! Component types scripts declare as they load, backed by no Rust type.
//!
//! Each is a struct of bools, numbers, vectors, entities and strings. Its rows are kept flat in one
//! `Vec` per column, so copying the world allocates no more than for a Rust type. Reflection reaches them
//! through [`Components::declare`](super::table::Components::declare)'s descriptions.

use std::any::Any;
use std::mem;
use std::sync::Arc;

use gg_core::math::Vec3;
use gg_core::{Error, Result};

use super::table::{AnyColumn, Stale};
use super::{Entity, World, hash, hashed};
use crate::codes;
use crate::reflect::{self, Ident, Reflect, Type, Value};

/// What a field of a declared type holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Kind {
    Bool,
    /// An `f64`, as Luau's numbers are.
    Number,
    /// A `Vec3`.
    Vector,
    /// An `Option<Entity>`: an entity, or none.
    Entity,
    /// A `String`. A script keeps an enum's variant here by its name.
    Text,
}

impl Kind {
    /// The reflection type of its fields.
    pub fn ty(self) -> Type {
        match self {
            Self::Bool => Type::Bool,
            Self::Number => Type::F64,
            Self::Vector => Type::Vec3,
            Self::Entity => Type::Option(Box::new(Type::Entity)),
            Self::Text => Type::String,
        }
    }

    /// A field of this kind from `value`, by its type's [`Reflect::from_value`].
    pub(super) fn slot(self, value: &Value) -> Result<Slot> {
        Ok(match self {
            Self::Bool => Slot::Bool(bool::from_value(value)?),
            Self::Number => Slot::Number(f64::from_value(value)?),
            Self::Vector => Slot::Vector(Vec3::from_value(value)?),
            Self::Entity => Slot::Entity(Option::<Entity>::from_value(value)?),
            Self::Text => Slot::Text(String::from_value(value)?),
        })
    }

    /// An empty slot of this kind with no heap allocation, for streaming loads to fill in place.
    pub(super) fn placeholder(self) -> Slot {
        match self {
            Self::Bool => Slot::Bool(false),
            Self::Number => Slot::Number(0.0),
            Self::Vector => Slot::Vector(Vec3::ZERO),
            Self::Entity => Slot::Entity(None),
            Self::Text => Slot::Text(String::new()),
        }
    }
}

/// A declared type: its name, and its fields' names, kinds and defaults, in order.
#[derive(Debug, PartialEq)]
#[doc(hidden)]
pub struct Declared {
    pub name: Ident,
    pub fields: Box<[(Ident, Kind)]>,
    pub(super) defaults: Box<[Slot]>,
}

impl Declared {
    /// Whether its fields are `fields` (name, kind, default), in order.
    pub fn declares(&self, fields: &[(Ident, Kind, Value)]) -> bool {
        let ours = self.fields.iter().zip(&self.defaults);
        self.fields.len() == fields.len()
            && ours
                .zip(fields)
                .all(|(((name, kind), default), (given, of, value))| {
                    name == given && kind == of && of.slot(value).ok().as_ref() == Some(default)
                })
    }

    /// Pushes `row` of `from`'s fields onto `to` as a row of these fields.
    ///
    /// A field `from` has by name and kind keeps its value. The others take defaults.
    fn fit(&self, from: &Self, row: &[Slot], to: &mut Vec<Slot>) {
        for ((name, kind), default) in self.fields.iter().zip(&self.defaults) {
            let kept = (from.fields.iter()).position(|(field, of)| field == name && of == kind);
            to.push(kept.map_or_else(|| default.clone(), |at| row[at].clone()));
        }
    }
}

/// A field's value in a row.
///
/// Only `Text` holds memory of its own. Copies go slot into slot (`clone_from`), so a copy of the
/// world reuses a string's memory where it can, like a Rust type's `String` field.
#[derive(Debug, PartialEq)]
#[doc(hidden)]
pub enum Slot {
    Bool(bool),
    Number(f64),
    Vector(Vec3),
    Entity(Option<Entity>),
    Text(String),
}

impl Clone for Slot {
    fn clone(&self) -> Self {
        match self {
            Self::Bool(value) => Self::Bool(*value),
            Self::Number(value) => Self::Number(*value),
            Self::Vector(value) => Self::Vector(*value),
            Self::Entity(value) => Self::Entity(*value),
            Self::Text(text) => Self::Text(text.clone()),
        }
    }

    /// Text copies into the string's memory.
    fn clone_from(&mut self, source: &Self) {
        match (self, source) {
            (Self::Text(to), Self::Text(from)) => to.clone_from(from),
            (to, from) => *to = from.clone(),
        }
    }
}

impl Slot {
    /// The value as its kind's Rust type.
    pub fn reflect(&self) -> &dyn Reflect {
        match self {
            Self::Bool(b) => b,
            Self::Number(x) => x,
            Self::Vector(v) => v,
            Self::Entity(entity) => entity,
            Self::Text(text) => text,
        }
    }

    pub fn reflect_mut(&mut self) -> &mut dyn Reflect {
        match self {
            Self::Bool(b) => b,
            Self::Number(x) => x,
            Self::Vector(v) => v,
            Self::Entity(entity) => entity,
            Self::Text(text) => text,
        }
    }
}

/// A declared type's column: rows' fields in order, one row after another.
#[derive(Clone)]
pub(super) struct Column {
    declared: Arc<Declared>,
    slots: Vec<Slot>,
    /// Rows; a type without fields has no `slots`.
    len: usize,
}

impl Column {
    pub(super) fn new(declared: &Arc<Declared>) -> Self {
        Self {
            declared: Arc::clone(declared),
            slots: Vec::new(),
            len: 0,
        }
    }

    pub(super) fn row(&self, row: usize) -> &[Slot] {
        let width = self.declared.fields.len();
        &self.slots[row * width..(row + 1) * width]
    }

    pub(super) fn row_mut(&mut self, row: usize) -> &mut [Slot] {
        let width = self.declared.fields.len();
        &mut self.slots[row * width..(row + 1) * width]
    }

    /// The fields of struct `value`, each given once, in type order.
    fn slots(&self, value: &Value) -> Result<Vec<Slot>> {
        let Value::Struct(given) = value else {
            return Err(reflect::wrong_kind("Struct", value));
        };
        let fields = &self.declared.fields;
        let names: Vec<&str> = fields.iter().map(|(name, _)| &**name).collect();
        let mut found = vec![None; fields.len()];
        reflect::pick_into(given, &names, &mut found)?;
        let made = fields.iter().zip(found).map(|((name, kind), value)| {
            let value = value.expect("every field is found");
            kind.slot(value)
                .map_err(|error| reflect::within(error, name))
        });
        made.collect()
    }

    fn of(column: &mut dyn AnyColumn) -> &mut Self {
        let any: &mut dyn Any = column;
        any.downcast_mut()
            .expect("a declared type's columns are its own")
    }
}

impl AnyColumn for Column {
    fn len(&self) -> usize {
        self.len
    }

    fn reserve_exact(&mut self, additional: usize) {
        self.slots
            .reserve_exact(additional.saturating_mul(self.declared.fields.len()));
    }

    fn push_placeholder(&mut self) -> Result<usize> {
        let row = self.len;
        self.slots.extend(
            self.declared
                .fields
                .iter()
                .map(|(_, kind)| kind.placeholder()),
        );
        self.len += 1;
        Ok(row)
    }

    fn pop(&mut self) {
        if self.len > 0 {
            self.len -= 1;
            self.slots.truncate(self.len * self.declared.fields.len());
        }
    }

    fn row_mut(&mut self, _row: usize) -> Option<&mut dyn Reflect> {
        None
    }

    fn swap_remove(&mut self, row: usize) {
        let width = self.declared.fields.len();
        let last = self.len - 1;
        if row != last {
            let (kept, moved) = self.slots.split_at_mut(last * width);
            kept[row * width..(row + 1) * width].swap_with_slice(&mut moved[..width]);
        }
        self.slots.truncate(last * width);
        self.len = last;
    }

    fn move_row(&mut self, row: usize, to: &mut dyn AnyColumn) {
        let to = Self::of(to);
        if same(&self.declared, &to.declared) {
            to.slots.extend_from_slice(self.row(row));
        } else {
            // The row was kept from before the type's fields changed, like a delete's undo keeps
            // it.
            to.declared
                .fit(&self.declared, self.row(row), &mut to.slots);
        }
        to.len += 1;
        self.swap_remove(row);
    }

    fn value(&self, row: usize) -> Value {
        let fields = self.declared.fields.iter().zip(self.row(row));
        let fields = fields.map(|((name, _), slot)| (name.clone(), slot.reflect().to_value()));
        Value::Struct(fields.collect())
    }

    fn declared_row(&self, row: usize) -> (&Arc<Declared>, &[Slot]) {
        (&self.declared, self.row(row))
    }

    fn part(&self, row: usize, index: u32) -> Option<&dyn Reflect> {
        self.row(row).get(index as usize).map(Slot::reflect)
    }

    fn part_mut(&mut self, row: usize, index: u32) -> Option<&mut dyn Reflect> {
        self.row_mut(row)
            .get_mut(index as usize)
            .map(Slot::reflect_mut)
    }

    fn set_value(&mut self, row: usize, value: &Value) -> Result<()> {
        let slots = self.slots(value)?;
        for (slot, given) in self.row_mut(row).iter_mut().zip(slots) {
            *slot = given;
        }
        Ok(())
    }

    fn entities_mut(&mut self, row: usize, each: &mut dyn FnMut(&mut Entity)) {
        for slot in self.row_mut(row) {
            slot.reflect_mut().entities_mut(each);
        }
    }

    fn push_value(&mut self, value: &Value) -> Result<()> {
        let slots = self.slots(value)?;
        self.slots.extend_from_slice(&slots);
        self.len += 1;
        Ok(())
    }

    fn opaque(&self, _row: usize) -> Option<String> {
        None
    }

    fn push_opaque(&mut self, _text: &str) -> Result<()> {
        Err(Error::new(
            codes::REFLECT_OPAQUE,
            format!(
                "`{}` is a type a script declared, which holds nothing opaque",
                self.declared.name
            ),
        ))
    }

    fn cloned(&self) -> Box<dyn AnyColumn> {
        Box::new(self.clone())
    }

    fn clone_row(&self, row: usize) -> Box<dyn AnyColumn> {
        Box::new(Self {
            declared: Arc::clone(&self.declared),
            slots: self.row(row).to_vec(),
            len: 1,
        })
    }

    fn swap_row(&mut self, row: usize, with: &mut dyn AnyColumn) {
        let with = Self::of(with);
        if same(&self.declared, &with.declared) {
            self.row_mut(row).swap_with_slice(with.row_mut(0));
            return;
        }
        // `with` was kept from before the fields changed. Its row returns refitted, and the row
        // `with` takes keeps its fields.
        let mut fitted = Vec::with_capacity(self.declared.fields.len());
        self.declared.fit(&with.declared, with.row(0), &mut fitted);
        with.slots = self.row(row).to_vec();
        with.declared = Arc::clone(&self.declared);
        for (slot, given) in self.row_mut(row).iter_mut().zip(fitted) {
            *slot = given;
        }
    }

    fn copy_to(&self, to: &mut dyn AnyColumn) {
        let to = Self::of(to);
        to.declared.clone_from(&self.declared);
        to.slots.clone_from(&self.slots);
        to.len = self.len;
    }

    fn copy_stale(&self, to: &mut dyn AnyColumn, stale: &Stale<'_>) {
        let to = Self::of(to);
        if !same(&to.declared, &self.declared) {
            return self.copy_to(to);
        }
        let width = self.declared.fields.len();
        let kept = to.len.min(self.len);
        to.slots.truncate(kept * width);
        stale.each(kept, |row| to.row_mut(row).clone_from_slice(self.row(row)));
        to.slots.extend_from_slice(&self.slots[kept * width..]);
        to.len = self.len;
    }

    fn push_copy(&mut self, from: &dyn AnyColumn, row: usize) {
        let any: &dyn Any = from;
        let from: &Self = any
            .downcast_ref()
            .expect("a declared type's columns are its own");
        if same(&self.declared, &from.declared) {
            self.slots.extend_from_slice(from.row(row));
        } else {
            // `from` was kept from before the type's fields changed.
            self.declared
                .fit(&from.declared, from.row(row), &mut self.slots);
        }
        self.len += 1;
    }

    fn bytes(&self) -> [usize; 2] {
        let text = self.slots.iter().map(|slot| match slot {
            Slot::Text(text) => text.capacity(),
            Slot::Bool(_) | Slot::Number(_) | Slot::Vector(_) | Slot::Entity(_) => 0,
        });
        [self.slots.capacity() * size_of::<Slot>(), text.sum()]
    }

    fn measure_row(&self, row: usize, world: &World) -> u64 {
        let slots = self.row(row).iter();
        let measured = slots.map(|slot| hash::measure(world, slot.reflect()));
        measured.fold(0, u64::saturating_add)
    }

    /// Nothing: the engine makes nothing of a declared type's fields.
    fn made_row(&self, _row: usize, _world: &World) -> u64 {
        0
    }

    fn content_row(&self, row: usize, world: &World) -> u64 {
        self.measure_row(row, world)
    }

    fn shrink_to(&mut self, rows: usize) {
        self.slots.shrink_to(rows * self.declared.fields.len());
    }

    fn append(&mut self, from: &mut dyn AnyColumn) {
        let from = Self::of(from);
        if same(&self.declared, &from.declared) {
            self.slots.append(&mut from.slots);
        } else {
            // `from` was kept from before the type's fields changed.
            for row in 0..from.len {
                self.declared
                    .fit(&from.declared, from.row(row), &mut self.slots);
            }
            from.slots.clear();
        }
        self.len += mem::take(&mut from.len);
    }

    fn digest(&self, rows: &[Entity], key: u64, world: &World, hidden: &[bool]) -> u64 {
        // Like a Rust struct's derived digest: each field's digest, in field order.
        (0..self.len).zip(rows).fold(0, |sum, (row, &entity)| {
            if hash::hidden(hidden, entity) {
                return sum;
            }
            let term = hash::term(entity, key, world, hidden, &mut 0, None, |to| {
                for slot in self.row(row) {
                    slot.reflect().digest(to);
                }
            });
            sum.wrapping_add(term)
        })
    }

    fn add_terms(
        &self,
        start: usize,
        mask: u64,
        rows: &[Entity],
        key: u64,
        world: &World,
        terms: &mut [u64; hashed::BLOCK],
        held: &mut [hash::Held; hashed::BLOCK],
    ) -> u8 {
        let mut reads = 0;
        let mut bits = mask;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let row = start + i;
            let term = hash::term(
                rows[row],
                key,
                world,
                &[],
                &mut reads,
                Some(&mut held[i]),
                |to| {
                    for slot in self.row(row) {
                        slot.reflect().digest(to);
                    }
                },
            );
            terms[i] = terms[i].wrapping_add(term);
        }
        reads
    }
}

/// Whether `a` and `b` are the same fields; they differ only after a type's fields changed.
fn same(a: &Arc<Declared>, b: &Arc<Declared>) -> bool {
    Arc::ptr_eq(a, b) || a == b
}

/// Refits `column`'s rows to `to`, the type's current fields, like [`Declared::fit`].
pub(super) fn migrate(column: &mut dyn AnyColumn, to: &Arc<Declared>) {
    let column = Column::of(column);
    let mut slots = Vec::with_capacity(column.len * to.fields.len());
    for row in 0..column.len {
        to.fit(&column.declared, column.row(row), &mut slots);
    }
    column.slots = slots;
    column.declared = Arc::clone(to);
}

/// Whether `name` is a Luau and Rust identifier: a letter or `_`, then letters, digits or `_`.
///
/// So both paths and scripts can name it.
pub(crate) fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(name: &str, x: f64) -> (Ident, Kind, Value) {
        (Ident::Owned(name.to_owned()), Kind::Number, Value::F64(x))
    }

    #[test]
    fn a_type_refused_leaves_its_name_free() {
        let mut world = World::default();
        let mut refused = |name: &str, fields: Vec<(Ident, Kind, Value)>| {
            let error = world.declare(name, "", fields).expect_err("refused");
            error.code().to_string()
        };
        assert_eq!(refused("Parent", vec![]), "reflect.name_taken");
        assert_eq!(refused("Not a name", vec![]), "reflect.bad_name");
        assert_eq!(
            refused("Spin", vec![number("1st", 0.0)]),
            "reflect.bad_name"
        );
        let twice = vec![number("speed", 0.0), number("speed", 1.0)];
        assert_eq!(refused("Spin", twice), "reflect.bad_name");
        assert_eq!(
            refused("Spin", vec![number("speed", f64::NAN)]),
            "reflect.bad_default"
        );
        let wrong = vec![("on".into(), Kind::Bool, Value::F64(1.0))];
        assert_eq!(refused("Spin", wrong), "reflect.bad_default");
        let spin = world.declare("Spin", "", vec![number("speed", 1.5)]);
        spin.expect("declared, its name free");
        let again = world.declare("Spin", "", Vec::new()).expect_err("refused");
        assert_eq!(again.code(), "reflect.name_taken");
        // RON's words are names too: a scene writes them raw.
        let words = world.declare("None", "", vec![number("inf", 0.0)]);
        words.expect("declared");
    }

    /// A declaration finds a field named twice among its names sorted, so a type of 10,000 fields
    /// compares names about n·log2 n times, and still names the first field that repeats one.
    ///
    /// Where it compared each name with every earlier one, it made 50 million comparisons.
    #[test]
    fn a_declaration_finds_a_name_given_twice_in_n_log_n_comparisons() {
        use super::super::table::COMPARED;

        let mut world = World::default();
        let fields = (0..10_000).map(|i| number(&format!("f{i}"), 0.0)).collect();
        COMPARED.set(0);
        world.declare("Wide", "", fields).expect("declared");
        let compared = COMPARED.get();
        assert!(compared <= 10_000 * 16, "{compared} comparisons");
        let twice = ["b", "a", "c", "a", "b"]
            .map(|name| number(name, 0.0))
            .to_vec();
        let error = world.declare("Twice", "", twice).expect_err("refused");
        assert_eq!(error.code(), "reflect.bad_name");
        assert!(error.to_string().contains("named `a`"), "{error}");
    }

    #[test]
    fn a_declared_type_s_rows_keep_their_values_as_entities_come_and_go() {
        let mut world = World::default();
        let fields = vec![
            number("speed", 1.5),
            ("on".into(), Kind::Bool, Value::Bool(true)),
            ("toward".into(), Kind::Vector, Value::Vec3(Vec3::X)),
            ("other".into(), Kind::Entity, Value::Option(None)),
        ];
        world.declare("Spin", "", fields).expect("declared");
        let spun: Vec<Entity> = (0..4).map(|_| world.spawn(())).collect();
        for (i, &entity) in spun.iter().enumerate() {
            world.add_default(entity, "Spin").expect("added");
            let speed = Value::F64(i as f64);
            world
                .set_field(entity, "Spin", "speed", &speed)
                .expect("set");
        }
        let other = Value::Option(Some(Box::new(Value::Entity(spun[1]))));
        world
            .set_field(spun[3], "Spin", "other", &other)
            .expect("set");
        world.despawn(spun[0]).expect("alive");
        world.despawn(spun[1]).expect("alive");
        let speed = |world: &World, entity| world.get_field(entity, "Spin", "speed").expect("one");
        assert_eq!(speed(&world, spun[2]), Value::F64(2.0));
        assert_eq!(speed(&world, spun[3]), Value::F64(3.0));
        let whole = world.get_field(spun[3], "Spin", "").expect("a spin");
        let expected = Value::Struct(vec![
            ("speed".into(), Value::F64(3.0)),
            ("on".into(), Value::Bool(true)),
            ("toward".into(), Value::Vec3(Vec3::X)),
            ("other".into(), other),
        ]);
        assert_eq!(whole, expected);
        let again = world.spawn(());
        world.add_default(again, "Spin").expect("added");
        assert_eq!(speed(&world, again), Value::F64(1.5));
        let refused = world.add_default(again, "Spin").expect_err("refused");
        assert_eq!(refused.code(), "reflect.has_component");
    }

    /// A type declared again refits its rows in every table, and the components an undo puts back.
    /// Fields of the same name and kind keep values, and the rest take defaults.
    #[test]
    fn a_type_declared_again_has_its_rows_and_those_put_back_hold_its_fields_as_they_are() {
        use crate::Transform;
        use crate::ecs::{Log, Operation};

        let mut world = World::default();
        let fields = vec![
            number("speed", 1.5),
            ("on".into(), Kind::Bool, Value::Bool(true)),
            number("gone", 2.0),
        ];
        let id = world.declare("Spin", "", fields).expect("declared");
        let alone = world.spawn(());
        let moved = world.spawn(Transform::IDENTITY);
        let removed = world.spawn(());
        for (i, entity) in [alone, moved, removed].into_iter().enumerate() {
            world.add_default(entity, "Spin").expect("added");
            let speed = Value::F64(i as f64);
            world
                .set_field(entity, "Spin", "speed", &speed)
                .expect("set");
        }
        let mut log = Log::default();
        let remove = Operation::Remove {
            entity: world.id(removed).expect("alive"),
            component: "Spin".into(),
        };
        log.apply_all(&mut world, vec![remove]).expect("removed");
        let fields = vec![
            ("toward".into(), Kind::Vector, Value::Vec3(Vec3::Y)),
            number("on", 7.0),
            number("speed", 9.0),
        ];
        let revision = world.components.revision();
        world.redeclare(id, "", fields).expect("declared again");
        let revised = world.components.revision();
        assert_ne!(revised, revision, "the types' revision moves on");
        let spin = |world: &World, entity, speed| {
            let value = world.get_field(entity, "Spin", "").expect("a spin");
            let expected = Value::Struct(vec![
                ("toward".into(), Value::Vec3(Vec3::Y)),
                ("on".into(), Value::F64(7.0)),
                ("speed".into(), Value::F64(speed)),
            ]);
            assert_eq!(value, expected);
        };
        spin(&world, alone, 0.0);
        spin(&world, moved, 1.0);
        log.undo(&mut world).expect("undone");
        spin(&world, removed, 2.0);
        let again = world.spawn(());
        world.add_default(again, "Spin").expect("added");
        spin(&world, again, 9.0);
        let bad = world.redeclare(id, "", vec![number("speed", f64::NAN)]);
        assert_eq!(bad.expect_err("refused").code(), "reflect.bad_default");
        spin(&world, alone, 0.0);
        assert_eq!(
            world.components.revision(),
            revised,
            "a refusal changes nothing"
        );
    }
}
