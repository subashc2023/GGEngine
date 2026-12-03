//! Mods' data: the prototypes their data stage declares, frozen and digested ([`Data`]).
//!
//! The data stage runs in Luau ([`Mods`](crate::Mods)). This module holds what it leaves: kinds of
//! prototypes, each a table of named values, which Rust and scripts read while the game runs.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use gg_core::math::Vec3;

/// The prototypes mods declared in their data stage, frozen: kinds such as `recipe` and `item`,
/// each holding prototypes by name.
///
/// - **Frozen.** Nothing changes it once the data stage ends. Clones share it.
/// - **Ordered.** Kinds, names and keys iterate in byte order, so code that walks it does the same
///   on every platform and peer, whatever order the mods' tables listed them in.
/// - **Digested.** [`digest`](Self::digest) is a function of the values alone. A lockstep host
///   refuses a peer whose data's digest differs, as it refuses another build.
///
/// The engine reads three kinds itself, as [`Machine`](crate::Machine) says: `item`, `recipe` and
/// `machine`. Other kinds are the game's and its mods'.
#[derive(Clone, Default)]
pub struct Data(Arc<Frozen>);

#[derive(Default)]
struct Frozen {
    kinds: BTreeMap<String, BTreeMap<String, Prototype>>,
    digest: u64,
    /// The `item` prototypes' names in name order: an item's kind on a [`Belt`](crate::Belt) is
    /// its place here.
    items: Vec<String>,
}

/// One prototype: its values by key. A prototype's `type` and `name` aren't among them.
pub type Prototype = BTreeMap<String, DataValue>;

/// A value of a prototype.
///
/// Numbers are finite, so the digest and every comparison hold alike everywhere.
#[derive(Clone, Debug, PartialEq)]
pub enum DataValue {
    Bool(bool),
    Number(f64),
    Text(String),
    Vector(Vec3),
    /// A Luau table whose keys are 1 to its length.
    List(Vec<DataValue>),
    /// A Luau table keyed by strings.
    Table(BTreeMap<String, DataValue>),
}

impl DataValue {
    /// The number it is, if it's one.
    pub fn number(&self) -> Option<f64> {
        match self {
            Self::Number(number) => Some(*number),
            _ => None,
        }
    }

    /// The text it is, if it's text.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The vector it is, if it's one.
    pub fn vector(&self) -> Option<Vec3> {
        match self {
            Self::Vector(vector) => Some(*vector),
            _ => None,
        }
    }

    /// The table it is, if it's one. An empty Luau table is an empty list, which reads as an empty
    /// table too.
    pub fn table(&self) -> Option<&BTreeMap<String, DataValue>> {
        static EMPTY: BTreeMap<String, DataValue> = BTreeMap::new();
        match self {
            Self::Table(table) => Some(table),
            Self::List(list) if list.is_empty() => Some(&EMPTY),
            _ => None,
        }
    }

    /// The list it is, if it's one.
    pub fn list(&self) -> Option<&[DataValue]> {
        match self {
            Self::List(list) => Some(list),
            _ => None,
        }
    }
}

impl Data {
    /// Freezes `kinds`, digesting it.
    pub(crate) fn freeze(kinds: BTreeMap<String, BTreeMap<String, Prototype>>) -> Self {
        let mut bytes = Vec::new();
        for (kind, prototypes) in &kinds {
            put_text(&mut bytes, kind);
            put_len(&mut bytes, prototypes.len());
            for (name, prototype) in prototypes {
                put_text(&mut bytes, name);
                put_table(&mut bytes, prototype);
            }
        }
        let items = kinds
            .get("item")
            .map(|items| items.keys().cloned().collect())
            .unwrap_or_default();
        Self(Arc::new(Frozen {
            digest: crate::ecs::bytes_digest(&bytes),
            kinds,
            items,
        }))
    }

    /// Whether no mod declared any prototype.
    pub fn is_empty(&self) -> bool {
        self.0.kinds.is_empty()
    }

    /// The digest of its prototypes, alike on every platform. The same for equal data.
    pub fn digest(&self) -> u64 {
        self.0.digest
    }

    /// Prototype `name` of kind `kind`, if declared.
    pub fn get(&self, kind: &str, name: &str) -> Option<&Prototype> {
        self.0.kinds.get(kind)?.get(name)
    }

    /// The prototypes of kind `kind`, in name order.
    pub fn of(&self, kind: &str) -> impl Iterator<Item = (&str, &Prototype)> {
        let prototypes = self.0.kinds.get(kind).into_iter().flatten();
        prototypes.map(|(name, prototype)| (name.as_str(), prototype))
    }

    /// The kinds declared, in name order.
    pub fn kinds(&self) -> impl Iterator<Item = &str> {
        self.0.kinds.keys().map(String::as_str)
    }

    /// How many prototypes there are, of every kind.
    pub fn len(&self) -> usize {
        self.0.kinds.values().map(BTreeMap::len).sum()
    }

    /// The kind number of item `name` on a [`Belt`](crate::Belt): its place among the `item`
    /// prototypes in name order.
    pub fn item_kind(&self, name: &str) -> Option<u32> {
        let at = self
            .0
            .items
            .binary_search_by(|item| item.as_str().cmp(name));
        at.ok().map(|at| at as u32)
    }

    /// The name of the item of kind number `kind`, if there's one.
    pub fn item_name(&self, kind: u32) -> Option<&str> {
        self.0.items.get(kind as usize).map(String::as_str)
    }

    /// How many items there are.
    pub fn items(&self) -> usize {
        self.0.items.len()
    }
}

impl fmt::Debug for Data {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Data")
            .field("prototypes", &self.len())
            .field("digest", &format_args!("{:016x}", self.digest()))
            .finish()
    }
}

// The digest's bytes. Each value is a tag byte, then its parts; lengths are 8 bytes, little-endian.
// It is a wire format of sorts: peers compare its digest, so it changes only with the engine.

fn put_len(bytes: &mut Vec<u8>, len: usize) {
    bytes.extend_from_slice(&(len as u64).to_le_bytes());
}

fn put_text(bytes: &mut Vec<u8>, text: &str) {
    put_len(bytes, text.len());
    bytes.extend_from_slice(text.as_bytes());
}

fn put_table(bytes: &mut Vec<u8>, table: &BTreeMap<String, DataValue>) {
    put_len(bytes, table.len());
    for (key, value) in table {
        put_text(bytes, key);
        put_value(bytes, value);
    }
}

fn put_value(bytes: &mut Vec<u8>, value: &DataValue) {
    match value {
        DataValue::Bool(b) => bytes.extend_from_slice(&[0, u8::from(*b)]),
        DataValue::Number(number) => {
            bytes.push(1);
            bytes.extend_from_slice(&number.to_bits().to_le_bytes());
        }
        DataValue::Text(text) => {
            bytes.push(2);
            put_text(bytes, text);
        }
        DataValue::Vector(vector) => {
            bytes.push(3);
            for part in vector.to_array() {
                bytes.extend_from_slice(&part.to_bits().to_le_bytes());
            }
        }
        DataValue::List(list) => {
            bytes.push(4);
            put_len(bytes, list.len());
            for value in list {
                put_value(bytes, value);
            }
        }
        DataValue::Table(table) => {
            bytes.push(5);
            put_table(bytes, table);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(time: f64) -> Prototype {
        let mut prototype = Prototype::new();
        prototype.insert("time".to_owned(), DataValue::Number(time));
        prototype
    }

    /// Equal data digests alike, whatever order it was built in; any change moves the digest.
    #[test]
    fn the_digest_follows_the_values_alone() {
        let build = |names: &[&str], time: f64| {
            let mut kinds = BTreeMap::new();
            for name in names {
                let recipes: &mut BTreeMap<String, Prototype> =
                    kinds.entry("recipe".to_owned()).or_default();
                recipes.insert((*name).to_owned(), recipe(time));
            }
            Data::freeze(kinds)
        };
        let a = build(&["gear", "plate"], 1.0);
        let b = build(&["plate", "gear"], 1.0);
        assert_eq!(a.digest(), b.digest());
        assert_ne!(a.digest(), build(&["gear", "plate"], 2.0).digest());
        assert_ne!(a.digest(), build(&["gear"], 1.0).digest());
        assert_ne!(a.digest(), Data::default().digest());
        // A reference value: the digest is compared between peers, so it moves only with the
        // engine's version. A platform never moves it.
        assert_eq!(format!("{:016x}", a.digest()), "df5786fb420a33e6");
    }
}
