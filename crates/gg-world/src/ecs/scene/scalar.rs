//! Locating one explicit field in an already applied scene without building another world.

use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor};

use super::read::{deserializer, field_index};
use crate::reflect::{Field, Type, Value};
use crate::{EntityId, World};

impl World {
    /// One named number, boolean or string explicitly given in an applied scene, and its line.
    ///
    /// Returns `None` for a nested path, a value inherited from a prefab or default, or
    /// anything the current types can't read. The line counts from 1.
    #[doc(hidden)]
    pub fn scene_scalar(
        &self,
        text: &str,
        id: EntityId,
        component: &str,
        path: &str,
    ) -> Option<(usize, Value)> {
        let fields = self.fields_of(self.component_named(component)?);
        let field = fields.iter().position(|field| field.name == path)?;
        if !matches!(
            fields[field].ty,
            Type::Bool | Type::Int { .. } | Type::F32 | Type::F64 | Type::String
        ) {
            return None;
        }
        let _zone = gg_core::zone!();
        let mut reader = deserializer(text).ok()?;
        let looking = Find::Scene(id, component, fields, field);
        let (key, value) = looking.deserialize(&mut reader).ok()??;
        reader.end().ok()?;
        let start = text.substr_range(key)?.start;
        Some((1 + text[..start].matches('\n').count(), value))
    }
}

/// Follow only the requested keys. The borrowed field name identifies its line even where
/// comments or strings contain identical scene text.
#[derive(Clone, Copy)]
enum Find<'a> {
    Scene(EntityId, &'a str, &'a [Field], usize),
    Entity(EntityId, &'a str, &'a [Field], usize),
    Component(&'a str, &'a [Field], usize),
    Field(&'a [Field], usize),
}

impl<'de> DeserializeSeed<'de> for Find<'_> {
    type Value = Option<(&'de str, Value)>;

    fn deserialize<D: Deserializer<'de>>(self, reader: D) -> Result<Self::Value, D::Error> {
        if matches!(self, Self::Entity(..)) {
            reader.deserialize_map(self)
        } else {
            reader.deserialize_struct("", &[], self)
        }
    }
}

impl<'de> Visitor<'de> for Find<'_> {
    type Value = Option<(&'de str, Value)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a scene, entity map, entity or component")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<&str>()? {
            match self {
                Self::Scene(id, name, fields, field) if key == "entities" => {
                    found = map.next_value_seed(Self::Entity(id, name, fields, field))?;
                }
                Self::Entity(id, name, fields, field) if key.parse().ok() == Some(id) => {
                    found = map.next_value_seed(Self::Component(name, fields, field))?;
                }
                Self::Component(name, fields, field) if key == name => {
                    found = map.next_value_seed(Self::Field(fields, field))?;
                }
                Self::Field(fields, field)
                    if key == fields[field].name
                        || fields[field].aliases.contains(&key)
                            && field_index(fields, key, field) == Some(field) =>
                {
                    let value = match fields[field].ty {
                        Type::Bool => Value::Bool(map.next_value()?),
                        Type::Int { signed: true, .. } => Value::Int(map.next_value()?),
                        Type::Int { .. } => Value::UInt(map.next_value()?),
                        Type::F32 => Value::F32(map.next_value()?),
                        Type::F64 => Value::F64(map.next_value()?),
                        Type::String => Value::String(map.next_value()?),
                        _ => unreachable!("only scalar fields are looked up"),
                    };
                    found = Some((key, value));
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(found)
    }
}
