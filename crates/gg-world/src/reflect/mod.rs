//! Reflection: the engine's runtime knowledge of its types' fields.
//!
//! The inspector, scenes, operations, snapshots, replication, Luau's bindings and the tool API
//! reach components by name through it, without Rust types. A type describes itself once to
//! [`Types`]. Its values go in and out as [`Value`]s, checked against that description. Derive
//! [`Reflect`], or `#[derive(Clone, Component)]` for components.

#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod fixtures;
mod impls;
mod path;
#[cfg(test)]
pub(crate) mod tests;
#[doc(hidden)]
pub mod text;

use std::any::{TypeId, type_name};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;

use gg_core::math::{DVec3, Quat, Vec2, Vec3, Vec4};

/// `gg-core`'s error and result types.
pub use gg_core::{Error, Result};
/// Describes a struct or enum to reflection.
pub use gg_macros::Reflect;

use crate::codes;
pub use crate::ecs::Digest;
use crate::{Entity, EntityId, Font, Model, Prefab};
use gg_renderer::Texture;
#[cfg(feature = "dev")]
pub(crate) use path::resolve_listing_every;
pub(crate) use path::{
    Step, missing_variant_part, no_active_variant, none_option, past_end, past_end_len, reach_mut,
    resolve, wrong_variant,
};

/// A type's, field's or variant's name. It is borrowed for Rust's types, and owned when read from
/// text, copied or declared by Luau scripts.
pub type Ident = Cow<'static, str>;

/// A value of a reflected type, without its Rust type. The field's [`Type`] says which variant.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    /// Either variant sets an integer field of either sign that it fits.
    UInt(u64),
    /// Kept apart from `F64` so an `f32`'s bits come back unchanged.
    F32(f32),
    F64(f64),
    String(String),
    Vec2(Vec2),
    Vec3(Vec3),
    Vec4(Vec4),
    /// Kept apart from `Vec3`, like `F64` from `F32`, so an entity's translation keeps its
    /// precision far from the origin.
    DVec3(DVec3),
    /// A unit quaternion.
    Quat(Quat),
    /// The entity's handle in this process. Scenes, recordings, the tool API and replication map
    /// it to its persistent ID where values cross into them.
    Entity(Entity),
    /// A reference in an authoring operation. Each world resolves it to its own [`Entity`]
    /// before reflection sets the field.
    EntityId(EntityId),
    /// Only the renderer hands out texture handles, so no value makes an index that shaders
    /// sample unchecked. Where values cross out of the process (scenes, recordings, snapshots, the
    /// tool API), the world's assets map it to an asset ID, or else a path.
    Texture(Texture),
    /// Only adding a model hands out its handle. Where values cross out, it's named like a texture.
    Model(Model),
    /// Only adding a font hands out its handle. Named like a texture.
    Font(Font),
    /// Only adding a prefab hands out its handle. Named like a texture.
    Prefab(Prefab),
    Option(Option<Box<Value>>),
    /// A list's or array's elements.
    List(Vec<Value>),
    /// A struct's fields by name, each once. A tuple struct's are named `0`, `1`, and so on.
    Struct(Vec<(Ident, Value)>),
    /// An enum's variant by name, with its fields as a struct's.
    Variant(Ident, Vec<(Ident, Value)>),
    /// What reflection doesn't read, such as a [`MeshDraw`](gg_renderer::MeshDraw).
    ///
    /// An opaque field reads as this. Set to this, an opaque field keeps what it has, so a value
    /// read whole sets back whole. Anywhere else, this value is `reflect.wrong_kind`.
    Opaque,
}

/// What a field holds, as reflection describes it.
#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Bool,
    /// An integer of `bits`, 8 to 64. No integer's size varies by platform, so values mean the
    /// same wherever they're saved or sent.
    Int {
        bits: u8,
        signed: bool,
    },
    F32,
    F64,
    String,
    Vec2,
    Vec3,
    Vec4,
    DVec3,
    Quat,
    Entity,
    /// Named by its path. It has no default, so a field that may show none, like a sprite's, holds
    /// an `Option`.
    Texture,
    /// Named like a texture. No default.
    Model,
    /// Named like a texture. It has no default: a field that may name none, like a text's for the
    /// engine's font, holds an `Option`.
    Font,
    /// Named like a texture. No default.
    Prefab,
    Option(Box<Type>),
    List(Box<Type>),
    /// This many elements, always.
    Array(Box<Type>, u32),
    /// A struct or enum, described by [`Types`].
    Named(TypeIndex),
    /// A field marked `#[reflect(opaque)]`: kept, not read.
    Opaque,
}

impl Type {
    /// Whether values of the type are an opaque field's or type's. Reading one gives
    /// [`Value::Opaque`], and only that value sets one, keeping what it holds.
    pub fn is_opaque(&self, types: &Types) -> bool {
        match self {
            Self::Opaque => true,
            Self::Named(index) => matches!(types.info(*index).shape, Shape::Opaque),
            _ => false,
        }
    }
}

/// A named type's place among [`Types`]', in description order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeIndex(u32);

impl TypeIndex {
    /// Zero-based position among [`Types`].
    #[inline]
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// A struct or enum, as reflection describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeInfo {
    /// Its identifier, or `#[reflect(name = "...")]`. No other type has it.
    pub name: Ident,
    /// Its doc comment, lines joined into paragraphs.
    pub doc: Cow<'static, str>,
    /// Its fields or variants, unless opaque.
    pub shape: Shape,
}

/// What a named type holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// Fields in declaration order. A tuple struct's are named `0`, `1`, and so on.
    Struct { fields: Vec<Field>, tuple: bool },
    /// Variants in declaration order.
    Enum(Vec<Variant>),
    /// `#[reflect(opaque)]`: kept and listed, not read or set.
    Opaque,
}

/// A field of a struct or enum variant.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Its identifier, or its tuple index such as `0`: the name paths and values use for it.
    pub name: Ident,
    pub ty: Type,
    pub meta: Meta,
    /// What the field is unless something says otherwise, as in a component added.
    ///
    /// It is the description's default (`#[reflect(default = ..)]`), or else its type's default
    /// under its bounds, as [`Types::field_default`] makes it. It belongs to the field, not its
    /// [`Meta`], because the meta reaches the field's parts and elements too: a vector's default
    /// isn't its components'.
    pub default: Option<Value>,
    /// The names it had before a rename, `#[reflect(alias = "...")]`, which text may still give.
    ///
    /// Scenes, prefabs and snapshots that name the field by one load as if by its name, and save
    /// it by its name. A field's own name wins over another's alias. Paths, scripts and the tool
    /// API name it by its name alone.
    pub aliases: &'static [&'static str],
}

/// An enum's variant.
#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub name: Ident,
    pub fields: Vec<Field>,
    /// Whether its fields are a tuple's, named `0`, `1`, and so on. Scenes write them by position.
    pub tuple: bool,
}

/// A field's hints, beyond its type.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    /// The least and most its numbers, its vectors' components and its elements may be. A value
    /// outside them is refused.
    pub min: Option<Bound>,
    pub max: Option<Bound>,
    pub show: Show,
    /// Its doc comment, lines joined into paragraphs.
    pub doc: Cow<'static, str>,
}

/// A field's `min` or `max` as written.
///
/// Integers stay apart from floats so they compare exactly. An `f32` or vector component compares
/// with the bound rounded to `f32`, so `max = 0.1` means `0.1f32`, a little more than 0.1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bound {
    Int(i128),
    Float(f64),
}

impl Bound {
    /// The nearest `f32`.
    #[doc(hidden)]
    pub fn as_f32(self) -> f32 {
        match self {
            Self::Int(n) => n as f32,
            Self::Float(x) => x as f32,
        }
    }

    /// The bound as an `f64`.
    #[doc(hidden)]
    pub fn as_f64(self) -> f64 {
        match self {
            Self::Int(n) => n as f64,
            Self::Float(x) => x,
        }
    }
}

impl fmt::Display for Bound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(n) => write!(f, "{n}"),
            Self::Float(x) => write!(f, "{x}"),
        }
    }
}

/// How the inspector shows a field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Show {
    #[default]
    Plain,
    /// An `f32` of radians, or of radians a second, in degrees.
    Degrees,
    /// A `Vec3` or `Vec4` of linear color, alpha not multiplied in.
    Color,
}

/// The named types (structs and enums) in description order. Each describes itself once, under a
/// name no other has. A field's type is described with the first type that has one.
#[derive(Clone, Default)]
pub struct Types {
    entries: Vec<Entry>,
    /// Looked up, never iterated, like `by_type`.
    by_name: HashMap<Ident, TypeIndex>,
    by_type: HashMap<TypeId, TypeIndex>,
}

#[derive(Clone)]
struct Entry {
    info: TypeInfo,
    type_id: TypeId,
    /// Its Rust type's name, for errors.
    rust: &'static str,
}

impl Types {
    /// Describes `T`, a struct or enum, under `name`, returning a [`Type::Named`].
    ///
    /// [`Reflect::describe`] calls it. `describe` describes `T`'s fields or variants and their
    /// types. A type already described isn't described again, so a recursive type, such as
    /// `struct Node { kids: Vec<Node> }`, describes itself once.
    ///
    /// Fails with:
    ///
    /// - `reflect.name_taken` if another type has `name`.
    /// - `reflect.bad_default` if a field's [`default`](Field::default) is outside its bounds or
    ///   opaque.
    /// - What `describe` fails with.
    ///
    /// On any failure the types are left as they were, without `T` or any type described since.
    pub fn add<T: ?Sized + 'static>(
        &mut self,
        name: Ident,
        doc: Cow<'static, str>,
        describe: impl FnOnce(&mut Self) -> Result<Shape>,
    ) -> Result<Type> {
        let type_id = TypeId::of::<T>();
        if let Some(&index) = self.by_type.get(&type_id) {
            return Ok(Type::Named(index));
        }
        if let Some(&taken) = self.by_name.get(&name) {
            let other = self.entries[taken.0 as usize].rust;
            return Err(Error::new(
                codes::REFLECT_NAME_TAKEN,
                format!(
                    "`{}` and `{other}` are both named `{name}`, but each type's name is its own; \
                     give one another with `#[reflect(name = \"...\")]`",
                    type_name::<T>()
                ),
            ));
        }
        // Reserved first, so the fields' types find it, and undoing it undoes everything after.
        let index = TypeIndex(u32::try_from(self.entries.len()).expect("fewer than 2^32 types"));
        self.entries.push(Entry {
            info: TypeInfo {
                name: name.clone(),
                doc,
                shape: Shape::Opaque,
            },
            type_id,
            rust: type_name::<T>(),
        });
        self.by_name.insert(name, index);
        self.by_type.insert(type_id, index);
        // Checks every type described since too, now that each has its shape. A default holding
        // this type, in a type it holds, was checked against its placeholder.
        let described = describe(self).and_then(|shape| {
            self.entries[index.0 as usize].info.shape = shape;
            let len = self.entries.len() as u32;
            (index.0..len).try_for_each(|i| self.check_defaults(TypeIndex(i)))
        });
        if let Err(error) = described {
            self.truncate(index.0 as usize);
            return Err(error);
        }
        Ok(Type::Named(index))
    }

    /// Forgets the types described since there were `len`.
    pub(crate) fn truncate(&mut self, len: usize) {
        for entry in self.entries.drain(len..) {
            self.by_name.remove(&entry.info.name);
            self.by_type.remove(&entry.type_id);
        }
    }

    /// Checks the defaults of `index`'s fields, and its variants', against their bounds like
    /// [`check`]. An opaque default is refused: what's opaque is kept, not made.
    fn check_defaults(&self, index: TypeIndex) -> Result<()> {
        let info = self.info(index);
        // The fields of the struct, or of its variant `variant`.
        let checked = |fields: &[Field], variant: Option<&Ident>| -> Result<()> {
            let owner = || match variant {
                Some(variant) => format!("{}::{variant}", info.name),
                None => info.name.to_string(),
            };
            for field in fields {
                let Some(default) = &field.default else {
                    continue;
                };
                if matches!(default, Value::Opaque) {
                    let message = format!(
                        "`{}`'s field `{}` is opaque, which reflection keeps but doesn't make, so \
                         it takes no default",
                        owner(),
                        field.name
                    );
                    return Err(Error::new(codes::REFLECT_BAD_DEFAULT, message));
                }
                check(self, &field.ty, &field.meta, default).map_err(|error| {
                    let (path, what) = located(&error);
                    let message = format!(
                        "`{}`'s field `{}` defaults to a value it refuses: {what}",
                        owner(),
                        join(&field.name, &path)
                    );
                    Error::new(codes::REFLECT_BAD_DEFAULT, message)
                })?;
            }
            Ok(())
        };
        match &info.shape {
            Shape::Struct { fields, .. } => checked(fields, None),
            Shape::Enum(variants) => variants
                .iter()
                .try_for_each(|variant| checked(&variant.fields, Some(&variant.name))),
            Shape::Opaque => Ok(()),
        }
    }

    /// The default of a value of `ty` in a field of hints `meta`.
    ///
    /// Only the bounds of `meta` count, for the value's numbers, vectors' components and elements.
    /// [`Meta::default`] gives none. The default of:
    ///
    /// - a number is 0, or the bound nearest 0 if 0 is outside the bounds. It is rounded to an
    ///   integer of its type inside the bounds, or for an `f32` to the `f32` it's compared with.
    /// - a bool is false, and of a quaternion the identity. A string or list defaults to empty,
    ///   and an option to `None`.
    /// - an array is that many of its element's default.
    /// - a struct is each field's [`field_default`](Self::field_default).
    /// - an enum is its first variant's, as [`variant_default`](Self::variant_default) makes it.
    /// - an opaque value is [`Value::Opaque`], which keeps what a component's
    ///   [`base`](crate::Component::base) gives.
    ///
    /// Fails with `reflect.no_default` for:
    ///
    /// - an entity: there's none to name.
    /// - a number whose bounds leave none of its type between them.
    /// - an enum without variants.
    /// - a type whose default holds one of its own without end. Only a hand-written description
    ///   gives one, because a derived type holds itself only in an option or a list.
    ///
    /// The message opens with the path to where it failed.
    pub fn default_value(&self, ty: &Type, meta: &Meta) -> Result<Value> {
        self.default_inside(ty, meta, &mut Vec::new())
    }

    /// The default of `field`: its description's, or else its type's under its bounds. Fails like
    /// [`default_value`](Self::default_value).
    pub fn field_default(&self, field: &Field) -> Result<Value> {
        self.field_inside(field, &mut Vec::new())
    }

    /// `variant` with each field's [`field_default`](Self::field_default), the value switching an
    /// enum to `variant` makes. Fails like `field_default`, at the failing field.
    pub fn variant_default(&self, variant: &Variant) -> Result<Value> {
        self.variant_inside(variant, &mut Vec::new())
    }

    /// [`default_value`](Self::default_value) inside the defaults of `named`, from the outside in.
    /// A cycle is found as a type already held, not by depth.
    fn default_inside(&self, ty: &Type, meta: &Meta, named: &mut Vec<TypeIndex>) -> Result<Value> {
        let none = || no_number(self, ty, meta);
        // Finite, because `check` takes only finite numbers: a bound beyond `f32`'s range rounds
        // to infinity.
        let component = || {
            let x = nearest_zero(meta, Bound::as_f32, Bound::as_f32);
            x.filter(|x| x.is_finite()).ok_or_else(none)
        };
        let value = match ty {
            Type::Bool => Value::Bool(false),
            &Type::Int { bits, signed } => {
                let (least, most) = if signed {
                    (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
                } else {
                    (0, (1i128 << bits) - 1)
                };
                let n = nearest_zero(meta, ceiled, floored).filter(|n| (least..=most).contains(n));
                let n = n.ok_or_else(none)?;
                if signed {
                    Value::Int(n as i64)
                } else {
                    Value::UInt(n as u64)
                }
            }
            Type::F32 => Value::F32(component()?),
            Type::F64 => {
                let x = nearest_zero(meta, Bound::as_f64, Bound::as_f64);
                Value::F64(x.filter(|x| x.is_finite()).ok_or_else(none)?)
            }
            Type::String => Value::String(String::new()),
            Type::Vec2 => Value::Vec2(Vec2::splat(component()?)),
            Type::Vec3 => Value::Vec3(Vec3::splat(component()?)),
            Type::Vec4 => Value::Vec4(Vec4::splat(component()?)),
            Type::DVec3 => {
                let x = nearest_zero(meta, Bound::as_f64, Bound::as_f64);
                Value::DVec3(DVec3::splat(x.filter(|x| x.is_finite()).ok_or_else(none)?))
            }
            Type::Quat => Value::Quat(Quat::IDENTITY),
            Type::Entity => {
                return Err(Error::new(
                    codes::REFLECT_NO_DEFAULT,
                    "an entity has no default, since a handle to none can't be saved or set; a \
                     field that may hold none is an `Option<Entity>`, whose default is `None`",
                ));
            }
            Type::Texture => {
                return Err(Error::new(
                    codes::REFLECT_NO_DEFAULT,
                    "a texture has no default, since only a texture loaded from a file has a path \
                     to save; a field that may show none is an `Option<Texture>`, whose default is \
                     `None`",
                ));
            }
            Type::Model => {
                return Err(Error::new(
                    codes::REFLECT_NO_DEFAULT,
                    "a model has no default, since only a model loaded from a file has a name to \
                     save",
                ));
            }
            Type::Font => {
                return Err(Error::new(
                    codes::REFLECT_NO_DEFAULT,
                    "a font has no default, since only a font loaded from a file has a name to \
                     save; a field that may name none is an `Option<Font>`, whose default is \
                     `None`",
                ));
            }
            Type::Prefab => {
                return Err(Error::new(
                    codes::REFLECT_NO_DEFAULT,
                    "a prefab has no default, since only a prefab loaded from a file has a name to \
                     save",
                ));
            }
            Type::Option(_) => Value::Option(None),
            Type::List(_) => Value::List(Vec::new()),
            Type::Array(_, 0) => Value::List(Vec::new()),
            Type::Array(inner, len) => {
                let item = self.default_inside(inner, meta, named);
                Value::List(vec![
                    item.map_err(|error| within(error, "[0]"))?;
                    *len as usize
                ])
            }
            Type::Named(index) => {
                let info = self.info(*index);
                if named.contains(index) {
                    return Err(Error::new(
                        codes::REFLECT_NO_DEFAULT,
                        format!("`{0}`'s default holds a `{0}`, without end", info.name),
                    ));
                }
                named.push(*index);
                let value = match &info.shape {
                    Shape::Struct { fields, .. } => {
                        self.fields_inside(fields, named).map(Value::Struct)
                    }
                    Shape::Enum(variants) => match variants.first() {
                        Some(first) => self.variant_inside(first, named),
                        None => Err(Error::new(
                            codes::REFLECT_NO_DEFAULT,
                            format!("`{}` has no variants, so it has no default", info.name),
                        )),
                    },
                    Shape::Opaque => Ok(Value::Opaque),
                };
                named.pop();
                value?
            }
            Type::Opaque => Value::Opaque,
        };
        Ok(value)
    }

    fn field_inside(&self, field: &Field, named: &mut Vec<TypeIndex>) -> Result<Value> {
        match &field.default {
            Some(default) => Ok(default.clone()),
            None => self.default_inside(&field.ty, &field.meta, named),
        }
    }

    fn fields_inside(
        &self,
        fields: &[Field],
        named: &mut Vec<TypeIndex>,
    ) -> Result<Vec<(Ident, Value)>> {
        let defaults = fields.iter().map(|field| {
            let default = self.field_inside(field, named);
            Ok((
                field.name.clone(),
                default.map_err(|error| within(error, &field.name))?,
            ))
        });
        defaults.collect()
    }

    fn variant_inside(&self, variant: &Variant, named: &mut Vec<TypeIndex>) -> Result<Value> {
        let fields = self.fields_inside(&variant.fields, named)?;
        Ok(Value::Variant(variant.name.clone(), fields))
    }

    /// Writes the default of `ty` under `meta` directly into `target`, returning heap bytes kept.
    ///
    /// Fails with the same `reflect.no_default` errors as [`default_value`](Self::default_value),
    /// without building intermediate [`Value`] trees.
    pub(crate) fn set_default_in_place(
        &self,
        target: &mut dyn Reflect,
        ty: &Type,
        meta: &Meta,
    ) -> Result<usize> {
        self.set_default_inside(target, ty, meta, &mut Vec::new())
    }

    /// Writes `field`'s default directly into `target`, returning heap bytes kept.
    pub(crate) fn set_field_default_in_place(
        &self,
        target: &mut dyn Reflect,
        field: &Field,
    ) -> Result<usize> {
        self.set_field_inside(target, field, &mut Vec::new())
    }

    fn set_field_inside(
        &self,
        target: &mut dyn Reflect,
        field: &Field,
        named: &mut Vec<TypeIndex>,
    ) -> Result<usize> {
        match &field.default {
            Some(default) => self.set_value_in_place(target, &field.ty, default),
            None => self.set_default_inside(target, &field.ty, &field.meta, named),
        }
    }

    fn set_fields_inside(
        &self,
        fields: &[Field],
        named: &mut Vec<TypeIndex>,
        mut part_at: impl FnMut(u32) -> Option<&'static str>,
        mut with_part: impl FnMut(u32, &Field, &mut Vec<TypeIndex>, &Self) -> Result<usize>,
    ) -> Result<usize> {
        let _ = &mut part_at;
        let mut bytes = 0usize;
        for (i, field) in (0u32..).zip(fields) {
            let added = with_part(i, field, named, self).map_err(|e| within(e, &field.name))?;
            bytes = bytes.saturating_add(added);
        }
        Ok(bytes)
    }

    fn set_default_inside(
        &self,
        target: &mut dyn Reflect,
        ty: &Type,
        meta: &Meta,
        named: &mut Vec<TypeIndex>,
    ) -> Result<usize> {
        let none = || no_number(self, ty, meta);
        let component = || {
            let x = nearest_zero(meta, Bound::as_f32, Bound::as_f32);
            x.filter(|x| x.is_finite()).ok_or_else(none)
        };
        match ty {
            Type::Bool => {
                target.set_value(&Value::Bool(false))?;
                Ok(0)
            }
            &Type::Int { bits, signed } => {
                let (least, most) = if signed {
                    (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
                } else {
                    (0, (1i128 << bits) - 1)
                };
                let n = nearest_zero(meta, ceiled, floored).filter(|n| (least..=most).contains(n));
                let n = n.ok_or_else(none)?;
                let value = if signed {
                    Value::Int(n as i64)
                } else {
                    Value::UInt(n as u64)
                };
                target.set_value(&value)?;
                Ok(0)
            }
            Type::F32 => {
                target.set_value(&Value::F32(component()?))?;
                Ok(0)
            }
            Type::F64 => {
                let x = nearest_zero(meta, Bound::as_f64, Bound::as_f64);
                target.set_value(&Value::F64(x.filter(|x| x.is_finite()).ok_or_else(none)?))?;
                Ok(0)
            }
            Type::String => target.set_str(""),
            Type::Vec2 => {
                target.set_value(&Value::Vec2(Vec2::splat(component()?)))?;
                Ok(0)
            }
            Type::Vec3 => {
                target.set_value(&Value::Vec3(Vec3::splat(component()?)))?;
                Ok(0)
            }
            Type::Vec4 => {
                target.set_value(&Value::Vec4(Vec4::splat(component()?)))?;
                Ok(0)
            }
            Type::DVec3 => {
                let x = nearest_zero(meta, Bound::as_f64, Bound::as_f64);
                let v = DVec3::splat(x.filter(|x| x.is_finite()).ok_or_else(none)?);
                target.set_value(&Value::DVec3(v))?;
                Ok(0)
            }
            Type::Quat => {
                target.set_value(&Value::Quat(Quat::IDENTITY))?;
                Ok(0)
            }
            Type::Entity | Type::Texture | Type::Model | Type::Font | Type::Prefab => {
                self.default_inside(ty, meta, named).map(|_| 0)
            }
            Type::Option(_) => {
                target.set_none()?;
                Ok(0)
            }
            Type::List(_) => {
                let mut list = target
                    .as_list_mut()
                    .ok_or_else(|| wrong_kind("List", &Value::Opaque))?;
                list.begin(0);
                list.finish()?;
                Ok(0)
            }
            Type::Array(_, 0) => Ok(0),
            Type::Array(inner, len) => {
                let mut bytes = 0usize;
                for i in 0..*len {
                    let elem = target
                        .part_mut(i)
                        .ok_or_else(|| wrong_kind("List", &Value::Opaque))?;
                    let added = self
                        .set_default_inside(elem, inner, meta, named)
                        .map_err(|error| within(error, "[0]"))?;
                    bytes = bytes.saturating_add(added);
                }
                Ok(bytes)
            }
            Type::Named(index) => {
                let info = self.info(*index);
                if named.contains(index) {
                    return Err(Error::new(
                        codes::REFLECT_NO_DEFAULT,
                        format!("`{0}`'s default holds a `{0}`, without end", info.name),
                    ));
                }
                named.push(*index);
                let result = match &info.shape {
                    Shape::Struct { fields, .. } => {
                        let bytes = self.set_fields_inside(
                            fields,
                            named,
                            |_| None,
                            |i, field, named, types| {
                                if field.ty.is_opaque(types) {
                                    return Ok(0);
                                }
                                let part = target
                                    .part_mut(i)
                                    .expect("a non-opaque struct field has a part");
                                types.set_field_inside(part, field, named)
                            },
                        )?;
                        target.validate()?;
                        Ok(bytes)
                    }
                    Shape::Enum(variants) => match variants.first() {
                        Some(first) => {
                            target.set_variant(0)?;
                            let bytes = self.set_fields_inside(
                                &first.fields,
                                named,
                                |_| None,
                                |i, field, named, types| {
                                    if field.ty.is_opaque(types) {
                                        return Ok(0);
                                    }
                                    let part = target
                                        .variant_part_mut(i)
                                        .expect("a non-opaque variant field has a part");
                                    types.set_field_inside(part, field, named)
                                },
                            )?;
                            target.validate()?;
                            Ok(bytes)
                        }
                        None => Err(Error::new(
                            codes::REFLECT_NO_DEFAULT,
                            format!("`{}` has no variants, so it has no default", info.name),
                        )),
                    },
                    Shape::Opaque => Ok(0),
                };
                named.pop();
                result
            }
            Type::Opaque => Ok(0),
        }
    }

    /// Writes `value` (such as a [`Field::default`]) into `target` in place without cloning nested
    /// [`Value`] trees, returning heap bytes kept.
    pub(crate) fn set_value_in_place(
        &self,
        target: &mut dyn Reflect,
        ty: &Type,
        value: &Value,
    ) -> Result<usize> {
        match value {
            Value::String(text) => target.set_str(text),
            Value::Option(None) => {
                target.set_none()?;
                Ok(0)
            }
            Value::Option(Some(inner)) => {
                let Type::Option(inner_ty) = ty else {
                    return Err(wrong_kind("Option", value));
                };
                let dst = target.set_some()?;
                self.set_value_in_place(dst, inner_ty, inner)
            }
            Value::List(items) => match ty {
                Type::List(inner_ty) => {
                    let mut list = target
                        .as_list_mut()
                        .ok_or_else(|| wrong_kind("List", value))?;
                    list.begin(items.len());
                    let mut bytes = items.len().saturating_mul(list.element_bytes());
                    for (i, item) in items.iter().enumerate() {
                        let step = format!("[{i}]");
                        let elem = list.push().map_err(|e| within(e, &step))?;
                        let added = self
                            .set_value_in_place(elem, inner_ty, item)
                            .map_err(|e| within(e, &step))?;
                        bytes = bytes.saturating_add(added);
                        list.end_element().map_err(|e| within(e, &step))?;
                    }
                    list.finish()?;
                    Ok(bytes)
                }
                Type::Array(inner_ty, len) => {
                    if items.len() != *len as usize {
                        return Err(Error::new(
                            codes::REFLECT_WRONG_LENGTH,
                            format!("an array of {len} is given {} elements", items.len()),
                        ));
                    }
                    let mut bytes = 0usize;
                    for (i, item) in items.iter().enumerate() {
                        let step = format!("[{i}]");
                        let elem = target
                            .part_mut(i as u32)
                            .ok_or_else(|| wrong_kind("List", value))?;
                        let added = self
                            .set_value_in_place(elem, inner_ty, item)
                            .map_err(|e| within(e, &step))?;
                        bytes = bytes.saturating_add(added);
                    }
                    Ok(bytes)
                }
                _ => Err(wrong_kind("List", value)),
            },
            Value::Struct(given) => {
                let Type::Named(index) = ty else {
                    return Err(wrong_kind("Struct", value));
                };
                let Shape::Struct { fields, .. } = &self.info(*index).shape else {
                    return Err(wrong_kind("Struct", value));
                };
                let mut bytes = 0usize;
                for (i, field) in fields.iter().enumerate() {
                    let found = given
                        .get(i)
                        .filter(|(n, _)| *n == field.name)
                        .or_else(|| given.iter().find(|(n, _)| *n == field.name));
                    let Some((_, item)) = found else {
                        return Err(Error::new(
                            codes::REFLECT_MISSING_FIELD,
                            format!("field `{}` isn't given, but each field is", field.name),
                        ));
                    };
                    if field.ty.is_opaque(self) {
                        if !matches!(item, Value::Opaque) {
                            return Err(within(not_opaque(item), &field.name));
                        }
                        continue;
                    }
                    let part = target
                        .part_mut(i as u32)
                        .expect("a non-opaque struct field has a part");
                    let added = self
                        .set_value_in_place(part, &field.ty, item)
                        .map_err(|e| within(e, &field.name))?;
                    bytes = bytes.saturating_add(added);
                }
                target.validate()?;
                Ok(bytes)
            }
            Value::Variant(vname, given) => {
                let Type::Named(index) = ty else {
                    return Err(wrong_kind("Variant", value));
                };
                let Shape::Enum(variants) = &self.info(*index).shape else {
                    return Err(wrong_kind("Variant", value));
                };
                let Some(vi) = variants.iter().position(|v| v.name == *vname) else {
                    let names: Vec<&str> = variants.iter().map(|v| &*v.name).collect();
                    return Err(no_variant(vname, &names));
                };
                target.set_variant(vi)?;
                let mut bytes = 0usize;
                for (i, field) in variants[vi].fields.iter().enumerate() {
                    let found = given
                        .get(i)
                        .filter(|(n, _)| *n == field.name)
                        .or_else(|| given.iter().find(|(n, _)| *n == field.name));
                    let Some((_, item)) = found else {
                        return Err(Error::new(
                            codes::REFLECT_MISSING_FIELD,
                            format!("field `{}` isn't given, but each field is", field.name),
                        ));
                    };
                    if field.ty.is_opaque(self) {
                        if !matches!(item, Value::Opaque) {
                            return Err(within(not_opaque(item), &field.name));
                        }
                        continue;
                    }
                    let part = target
                        .variant_part_mut(i as u32)
                        .expect("a non-opaque variant field has a part");
                    let added = self
                        .set_value_in_place(part, &field.ty, item)
                        .map_err(|e| within(e, &field.name))?;
                    bytes = bytes.saturating_add(added);
                }
                target.validate()?;
                Ok(bytes)
            }
            Value::Opaque => {
                if ty.is_opaque(self) {
                    Ok(0)
                } else {
                    Err(wrong_kind("value", value))
                }
            }
            _ => {
                target.set_value(value)?;
                Ok(0)
            }
        }
    }

    #[cfg(feature = "dev")]
    /// Types another process described, as the tool API's `types` gives them: name and doc, in
    /// order.
    ///
    /// Each is opaque until [`info_mut`](Self::info_mut) gives it its shape. [`find`](Self::find)
    /// finds the shape's [`Type::Named`]s among them. Values are read, drawn and written by these
    /// types, though no Rust type is any of them. A repeated name is skipped.
    #[doc(hidden)]
    pub fn described(names: impl IntoIterator<Item = (Ident, Cow<'static, str>)>) -> Self {
        /// Stands in for each one's Rust type, because none of them has one.
        struct Described;

        let mut types = Self::default();
        for (name, doc) in names {
            if types.by_name.contains_key(&name) {
                continue;
            }
            let index = TypeIndex(u32::try_from(types.entries.len()).expect("fewer than 2^32"));
            types.by_name.insert(name.clone(), index);
            types.entries.push(Entry {
                info: TypeInfo {
                    name,
                    doc,
                    shape: Shape::Opaque,
                },
                type_id: TypeId::of::<Described>(),
                rust: "a type another process described",
            });
        }
        types
    }

    #[cfg(feature = "dev")]
    /// To describe a type of [`described`](Self::described)'s.
    #[doc(hidden)]
    pub fn info_mut(&mut self, index: TypeIndex) -> &mut TypeInfo {
        &mut self.entries[index.0 as usize].info
    }

    /// Describes `info`, a script's struct. No Rust type is that struct. The caller has checked
    /// that no type has its name.
    pub(crate) fn declare(&mut self, info: TypeInfo) -> TypeIndex {
        debug_assert!(
            !self.by_name.contains_key(&info.name),
            "a declared type's name is its own"
        );
        let index = TypeIndex(u32::try_from(self.entries.len()).expect("fewer than 2^32 types"));
        self.by_name.insert(info.name.clone(), index);
        self.entries.push(Entry {
            info,
            type_id: TypeId::of::<Declared>(),
            rust: "a type a script declared",
        });
        index
    }

    /// Describes the struct a script declared at `index` again, with its fields changed. The
    /// caller has checked that `info` has its name.
    pub(crate) fn redeclare(&mut self, index: TypeIndex, info: TypeInfo) {
        let entry = &mut self.entries[index.0 as usize];
        debug_assert!(
            entry.type_id == TypeId::of::<Declared>() && entry.info.name == info.name,
            "a declared type is declared again under its name"
        );
        entry.info = info;
    }

    /// The type named `name`, if there's one.
    pub fn find(&self, name: &str) -> Option<TypeIndex> {
        self.by_name.get(name).copied()
    }

    /// The type described for Rust `type_id`, if there's one.
    pub(crate) fn find_type(&self, type_id: TypeId) -> Option<TypeIndex> {
        self.by_type.get(&type_id).copied()
    }

    /// The description of the type `index` names.
    ///
    /// # Panics
    ///
    /// If `index` is another `Types`' own.
    pub fn info(&self, index: TypeIndex) -> &TypeInfo {
        &self.entries[index.0 as usize].info
    }

    /// The Rust type `index` describes, and its name for errors.
    pub(crate) fn rust_type(&self, index: TypeIndex) -> (TypeId, &'static str) {
        let entry = &self.entries[index.0 as usize];
        (entry.type_id, entry.rust)
    }

    /// Every type, in description order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (TypeIndex, &TypeInfo)> {
        let entries = self.entries.iter().enumerate();
        entries.map(|(i, entry)| (TypeIndex(i as u32), &entry.info))
    }

    /// Whether `other` has described the same Rust types, and declared the same script types, in
    /// the same order, so its indices name the same types.
    pub(crate) fn same(&self, other: &Self) -> bool {
        let same = |ours: &Entry, theirs: &Entry| {
            ours.type_id == theirs.type_id
                && (ours.type_id != TypeId::of::<Declared>() || ours.info == theirs.info)
        };
        let theirs = &other.entries;
        self.entries.len() == theirs.len()
            && self.entries.iter().zip(theirs).all(|(a, b)| same(a, b))
    }
}

/// Stands in for the Rust type of each type a script declares, because none has one.
struct Declared;

/// A type reflection reads and sets without its Rust type: it describes itself to [`Types`].
///
/// Structs and enums derive it with `#[derive(Reflect)]`, components with `#[derive(Clone,
/// Component)]`. The derive takes each field's type's description and its doc comment as its doc.
/// Hints in `#[reflect(...)]`:
///
/// - On a type:
///   - `name = "..."` replaces its identifier. Two types of one name need it.
///   - `opaque`, on a `Clone` type, keeps its values unread, such as a handle no value may make.
///   - `component`, on a type that derives `Reflect` and implements `Component` by hand: its own
///     fields take `hashed_when_set`, as a derived component's do.
///   - `remote = path`, on a struct, makes it a mirror of `path`: a struct of another crate that
///     can't derive reflection, such as `gg-renderer`'s. The derive implements its traits for
///     `path` in the mirror's place.
///     - The mirror lists `path`'s fields, each with its type, hints and doc. A field more or
///       less, or of another type, fails to compile.
///     - Reflection gives the fields in the mirror's order, which needn't be `path`'s.
///     - The type is named by `path`'s last segment as written, and its doc is the mirror's.
///     - `path`'s fields are visible where the mirror is, and it isn't `#[non_exhaustive]`.
///     - An enum, an opaque type or a path with generic arguments is refused.
/// - On a field:
///   - `min = ..`, `max = ..` bound its numbers and its vectors' components, in its own unit,
///     such as radians. A value outside them is refused.
///   - `default = ..` is its [`default`](Field::default): an expression of its type in its own
///     unit, run as the type registers. Its bounds must take it. A field of a type opaque as a
///     whole takes none (`reflect.bad_default`). Without it, the default is its type's under its
///     bounds, per [`Types::default_value`].
///   - `degrees` shows an `f32` of radians, or radians a second, in degrees.
///   - `color` shows a `Vec3` or `Vec4` as a linear color, alpha not multiplied in.
///   - `opaque` keeps a field of a `Clone` type that isn't reflected. It reads as
///     [`Value::Opaque`] and takes no other hint.
///   - `hashed_when_set`, beside `default = ..`, on a component's own integer, bool or `Sampler`
///     field: the world's hash reads the field, after its index, only while it isn't its default. A field
///     added to a component then leaves unchanged the hash of a world that doesn't set it, as a
///     reference hash checks. The derive refuses the hint elsewhere. In a nested type, a field
///     left out can't be told from the words that follow, as in a list's. A float's default
///     compares equal to its other zero (0.0 to -0.0), and the hash tells those apart.
///   - `alias = "..."`, on a named field, is a name it had before a rename: one of its
///     [`aliases`](Field::aliases). Scenes, prefabs and snapshots that give the old name still
///     load, and save the new one. It's given once for each old name, and is no other field's
///     name or alias.
///
/// Each other hint is given once. A variant takes none, nor does a field of an opaque type.
///
/// ```
/// # extern crate gg_world as gg_engine;
/// # use gg_core::math::Vec3;
/// use gg_engine::Component;
///
/// /// How a light shines.
/// #[derive(Clone, Component)]
/// struct Light {
///     #[reflect(color, default = Vec3::ONE)]
///     color: Vec3,
///     // Renamed from `brightness`, which scenes saved before still give.
///     #[reflect(min = 0.0, default = 1.0, alias = "brightness")]
///     intensity: f32,
///     /// Of its cone, from its axis.
///     #[reflect(degrees, min = 0.0, max = 3.1416)]
///     angle: f32,
/// }
/// ```
///
/// Generic types and unions don't derive it:
///
/// ```compile_fail
/// # extern crate gg_world as gg_engine;
/// #[derive(Clone, gg_engine::Component)]
/// struct Pair<T>(T, T);
/// ```
///
/// Nor does an unknown hint, one that doesn't suit its field, one given twice or beside `opaque`,
/// or one on a variant or inside an opaque type:
///
/// ```compile_fail,E0277
/// # extern crate gg_world as gg_engine;
/// # use gg_core::math::Vec3;
/// #[derive(Clone, gg_engine::Component)]
/// struct Turned(#[reflect(degrees)] Vec3);
/// ```
///
/// ```compile_fail,E0308
/// # extern crate gg_world as gg_engine;
/// #[derive(Clone, gg_engine::Component)]
/// struct Speed(#[reflect(default = 1)] f32);
/// ```
///
/// A struct of another crate takes a mirror. Here a module stands in for the crate:
///
/// ```
/// # extern crate gg_world as gg_engine;
/// mod elsewhere {
///     pub struct Gauge {
///         pub level: f32,
///     }
/// }
///
/// /// How full a tank is.
/// #[derive(gg_engine::Reflect)]
/// #[reflect(remote = elsewhere::Gauge)]
/// struct GaugeMirror {
///     /// The share of the tank that's full.
///     #[reflect(min = 0.0, max = 1.0)]
///     level: f32,
/// }
/// ```
///
/// A mirror that leaves out a field, or gives one another type, doesn't compile:
///
/// ```compile_fail,E0027
/// # extern crate gg_world as gg_engine;
/// mod elsewhere {
///     pub struct Gauge {
///         pub level: f32,
///         pub capacity: f32,
///     }
/// }
///
/// #[derive(gg_engine::Reflect)]
/// #[reflect(remote = elsewhere::Gauge)]
/// struct GaugeMirror {
///     level: f32,
/// }
/// ```
///
/// ```compile_fail,E0308
/// # extern crate gg_world as gg_engine;
/// mod elsewhere {
///     pub struct Gauge {
///         pub level: f32,
///     }
/// }
///
/// #[derive(gg_engine::Reflect)]
/// #[reflect(remote = elsewhere::Gauge)]
/// struct GaugeMirror {
///     level: f64,
/// }
/// ```
///
/// Implemented by hand, `describe` calls [`Types::add`] only for its own type, a struct or enum.
/// The other methods keep to its description:
///
/// - `with_value` checks the value's kinds, fields and variants, and makes it whole before
///   anything changes, keeping what's opaque.
/// - `digest` writes what `to_value` reads.
/// - `entities_mut` reaches the entities `to_value` reads.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't reflected",
    note = "a type of fields describes itself with `#[derive(gg_engine::Reflect)]`, and a \
            component with `#[derive(Clone, gg_engine::Component)]`; a struct of another crate is \
            described through a mirror with `#[reflect(remote = path)]`; a field of a type that \
            isn't reflected can be kept with `#[reflect(opaque)]`"
)]
pub trait Reflect: std::any::Any + Send + Sync + Swap {
    /// Adds the type's description to `types` if it's a struct or enum.
    fn describe(types: &mut Types) -> Result<Type>
    where
        Self: Sized;

    /// Its value in its description's shape. What's opaque reads as [`Value::Opaque`].
    fn to_value(&self) -> Value;

    /// One made from `value`. Fails with `reflect.opaque` where it would make something opaque,
    /// and like [`with_value`](Self::with_value).
    fn from_value(value: &Value) -> Result<Self>
    where
        Self: Sized;

    /// One like this with `value`'s parts, keeping its own opaque ones.
    ///
    /// A list keeps its opaque parts by element:
    ///
    /// - Set to a list of another length, the elements alike by value at its start and end keep
    ///   their own. So an element taken out or put in moves no other element's to the wrong one.
    /// - Set to a list of the same length, each element keeps that of the element in its place.
    ///
    /// Only values tell elements apart: no set says which elements it took out, moved or changed.
    /// So swapped elements of a same-length list trade what's opaque. Elements alike keep theirs
    /// first to last. An element taken out in the same set as one after it changes (`[a, b,
    /// c]` set to `[a, c2]`) leaves its own to the changed one, and the changed one's own is gone.
    ///
    /// [`from_value`](Self::from_value) makes a variant switched to, an option's value that was
    /// `None`, and a list's new elements. The opaque state of the variant left or the element
    /// taken out is gone. An operation's undo restores it from the component it keeps.
    ///
    /// Fails, at the failing part, with:
    ///
    /// - `reflect.wrong_kind`: a value of another kind.
    /// - `reflect.out_of_range`: an integer that doesn't fit.
    /// - `reflect.not_normalized`: a quaternion that isn't a unit.
    /// - `reflect.missing_field`, `reflect.no_field`, `reflect.duplicate_field`: a struct's
    ///   fields aren't each given once.
    /// - `reflect.no_variant`: a variant the enum doesn't have.
    /// - `reflect.wrong_length`: an array's elements.
    /// - `reflect.opaque`: something opaque set to anything but [`Value::Opaque`].
    fn with_value(&self, value: &Value) -> Result<Self>
    where
        Self: Sized;

    /// Sets this to [`with_value`](Self::with_value)'s result, all or nothing. Checking fields'
    /// bounds is [`World::set_field`](crate::World::set_field)'s job.
    fn set_value(&mut self, value: &Value) -> Result<()>;

    /// Its part `index`: a struct's field, a vector's component, or a list's or array's element.
    ///
    /// Returns `None` past its parts, for what's opaque, and for enums, options and quaternions,
    /// because those are set whole.
    fn part(&self, index: u32) -> Option<&dyn Reflect>;

    /// [`part`](Self::part), to change.
    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect>;

    /// The name of the variant it's at, for an enum. `None` for anything else.
    ///
    /// Unlike [`to_value`](Self::to_value), it copies none of the variant's fields.
    fn variant_name(&self) -> Option<&'static str> {
        None
    }

    /// What an option holds. `None` for one that holds nothing, and for anything else.
    fn option_value(&self) -> Option<&dyn Reflect> {
        None
    }

    /// What measures a text it reads, for a type described as a string that reads its text as more
    /// than the text holds. A grid's cells may read a run's count as that many cells.
    ///
    /// The world's measure counts a script's text by it before the value is made, as the value's
    /// [`digest`](Self::digest) would count it. `None`, the default, counts the text's bytes.
    fn text_measure(&self) -> Option<fn(&[u8]) -> u64> {
        None
    }

    /// Writes it into `to` for the world's hash: what [`to_value`](Self::to_value) reads, in its
    /// order, without what's opaque.
    ///
    /// - A float goes by its bits, every NaN as one.
    /// - An entity goes by its ID, or 0 if it isn't alive.
    /// - A variant goes by its index, then its fields.
    /// - An option, list and string go with what tells where they end, so values moved from one
    ///   field to the next give another hash.
    ///
    /// Implemented by hand, it writes its parts' digests as `to_value` reads them, and a variant's
    /// index as a `u32`: `<u32 as Reflect>::digest(&index, to)`.
    fn digest(&self, to: &mut Digest<'_>);

    /// Calls `each` with each entity it holds, to change.
    ///
    /// The entities are those [`to_value`](Self::to_value) reads as [`Value::Entity`], in its
    /// order. Code repoints references this way, as a duplicate points its copies' references at
    /// each other. Unlike setting a value again, every other bit stays and nothing is re-checked.
    /// So what code stored that a set would refuse survives.
    fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity));

    /// Scratch initial value for in-place loading before fields or elements are written.
    ///
    /// Handle types return placeholders so containers can allocate storage before reading handles;
    /// omitted fields are still checked against [`Types::set_field_default_in_place`]. Fails with
    /// `reflect.opaque` only when `Self` holds unmakeable opaque state.
    #[doc(hidden)]
    fn placeholder() -> Result<Self>
    where
        Self: Sized;

    /// Clones `self` through reflection without requiring a `Self: Clone` bound, so mirrors of
    /// non-`Clone` types (`#[reflect(remote = ...)]`) work alongside components.
    #[doc(hidden)]
    fn clone_reflected(&self) -> Result<Self>
    where
        Self: Sized;

    /// Copies `source` (of the same Rust type) into `*self` in place.
    #[doc(hidden)]
    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()>;

    /// Writes a [`Type::String`] target directly from `text`, returning the heap bytes `*self`
    /// keeps (`String::len` or [`SandCells`]' cell buffer bytes).
    #[doc(hidden)]
    fn set_str(&mut self, _text: &str) -> Result<usize> {
        Err(wrong_kind("String", &Value::Opaque))
    }

    /// Resets an `Option<T>` to `None`.
    #[doc(hidden)]
    fn set_none(&mut self) -> Result<()> {
        Err(wrong_kind("Option", &Value::Opaque))
    }

    /// Ensures an `Option<T>` is `Some` (preserving an existing `Some` from [`Component::base`],
    /// else [`placeholder`](Self::placeholder)) and returns a mutable reference to its inner value.
    #[doc(hidden)]
    fn set_some(&mut self) -> Result<&mut dyn Reflect> {
        Err(wrong_kind("Option", &Value::Opaque))
    }

    /// Switches an enum to variant `index` in its [`Shape::Enum`] description (a no-op when
    /// already at `index`, preserving any opaque fields in that variant).
    #[doc(hidden)]
    fn set_variant(&mut self, _index: usize) -> Result<()> {
        Err(wrong_kind("Variant", &Value::Opaque))
    }

    /// Field `index` of an enum's active variant, to change.
    #[doc(hidden)]
    fn variant_part_mut(&mut self, _index: u32) -> Option<&mut dyn Reflect> {
        None
    }

    /// Streaming list adapter for [`Type::List`] targets (`Vec<T>`, `FieldCells`, `TileEdits`).
    #[doc(hidden)]
    fn as_list_mut(&mut self) -> Option<ListTarget<'_>> {
        None
    }

    /// Checks whole-value invariants after parts are written in place (`Quat`, `Projection`).
    #[doc(hidden)]
    fn validate(&self) -> Result<()> {
        Ok(())
    }
}

/// Streams elements into a [`Type::List`] target in place without building [`Value::List`].
#[doc(hidden)]
pub enum ListTarget<'a> {
    /// Direct borrow for an empty `Vec<T>` (zero heap allocation).
    Direct(&'a mut dyn ReflectList),
    /// Streaming adapter for chunked containers or a `Vec<T>` pre-populated by `Component::base()`.
    Boxed(Box<dyn ReflectList + 'a>),
}

impl ListTarget<'_> {
    pub fn begin(&mut self, hint: usize) {
        match self {
            Self::Direct(list) => list.begin(hint),
            Self::Boxed(list) => list.begin(hint),
        }
    }

    pub fn element_bytes(&self) -> usize {
        match self {
            Self::Direct(list) => list.element_bytes(),
            Self::Boxed(list) => list.element_bytes(),
        }
    }

    pub fn push(&mut self) -> Result<&mut dyn Reflect> {
        match self {
            Self::Direct(list) => list.push(),
            Self::Boxed(list) => list.push(),
        }
    }

    pub fn end_element(&mut self) -> Result<()> {
        match self {
            Self::Direct(list) => list.end_element(),
            Self::Boxed(list) => list.end_element(),
        }
    }

    pub fn pop(&mut self) {
        match self {
            Self::Direct(list) => list.pop(),
            Self::Boxed(list) => list.pop(),
        }
    }

    pub fn finish(&mut self) -> Result<()> {
        match self {
            Self::Direct(list) => list.finish(),
            Self::Boxed(list) => list.finish(),
        }
    }
}

/// Operations for [`ListTarget`].
#[doc(hidden)]
pub trait ReflectList {
    /// Clears the target and reserves up to `hint` elements when `hint > 0`.
    fn begin(&mut self, hint: usize);

    /// Inline byte cost kept per pushed element.
    fn element_bytes(&self) -> usize;

    /// Appends one placeholder element (reusing any same-index base element) and returns it.
    fn push(&mut self) -> Result<&mut dyn Reflect>;

    /// Commits the last pushed element.
    fn end_element(&mut self) -> Result<()> {
        Ok(())
    }

    /// Discards the last pushed element when migration drops an incompatible item.
    fn pop(&mut self);

    /// Finalizes the container after all elements have been read.
    fn finish(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Downcasts `source` to `T`, failing with `reflect.wrong_kind` on mismatch; for the derives.
#[doc(hidden)]
pub fn downcast_ref<T: 'static>(source: &dyn Reflect) -> Result<&T> {
    let any: &dyn std::any::Any = source;
    any.downcast_ref::<T>().ok_or_else(|| {
        Error::new(
            codes::REFLECT_WRONG_KIND,
            format!("expected `{}`, got another type", type_name::<T>()),
        )
    })
}

/// Swaps a value with another of its type through `dyn Reflect`, which no generic swap reaches.
/// An operation's undo uses it to put a field back whole, opaque state too. Every type has it.
#[doc(hidden)]
pub trait Swap {
    /// Swaps this with `other` if `other` is of this type. Returns whether it was.
    fn swap_reflected(&mut self, other: &mut dyn std::any::Any) -> bool;
}

impl<T: std::any::Any> Swap for T {
    fn swap_reflected(&mut self, other: &mut dyn std::any::Any) -> bool {
        other
            .downcast_mut::<T>()
            .map(|other| std::mem::swap(self, other))
            .is_some()
    }
}

/// Types whose fields `#[reflect(min = ..)]` and `#[reflect(max = ..)]` bound: numbers, vectors,
/// and options, lists and arrays of them (the bounds apply to elements).
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`#[reflect(min)]` and `#[reflect(max)]` bound numbers and vectors, not `{Self}`"
)]
pub trait Ranged {}

/// Types whose fields `#[reflect(degrees)]` shows in degrees: an `f32` of radians, and options,
/// lists and arrays of them.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`#[reflect(degrees)]` shows an `f32` of radians in degrees, not `{Self}`"
)]
pub trait Angle {}

/// Types whose fields `#[reflect(color)]` shows as a color: a `Vec3` or a `Vec4`, and options,
/// lists and arrays of them.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`#[reflect(color)]` shows a `Vec3` or `Vec4` as a color, not `{Self}`"
)]
pub trait Color {}

/// The fields of the struct `value`, in the order of `names`, each given once; for the derives.
#[doc(hidden)]
pub fn fields<'v, const N: usize>(value: &'v Value, names: [&str; N]) -> Result<[&'v Value; N]> {
    match value {
        Value::Struct(given) => pick(given, names),
        other => Err(wrong_kind("Struct", other)),
    }
}

/// The fields in `given` in the order of `names`, each given once; for the derives.
#[doc(hidden)]
pub fn pick<'v, const N: usize>(
    given: &'v [(Ident, Value)],
    names: [&str; N],
) -> Result<[&'v Value; N]> {
    let mut found = [None; N];
    pick_into(given, &names, &mut found)?;
    Ok(found.map(|value| value.expect("every field is found")))
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// The names [`pick_into`] compared, for tests of what a build costs.
    #[doc(hidden)]
    pub static PICKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// [`pick`] into `found`. On success, every place of `found` is filled.
///
/// A field given at its own place among `names` is found there at once. So fields given in their
/// type's order, as a load gives them and a script's `gg.add` and `gg.spawn` give a declared
/// type's, take time that grows with their count, not its square: a script's type may have
/// thousands.
pub(crate) fn pick_into<'v, N: AsRef<str>>(
    given: &'v [(Ident, Value)],
    names: &[N],
    found: &mut [Option<&'v Value>],
) -> Result<()> {
    for (at, (name, value)) in given.iter().enumerate() {
        let named = |known: &N| {
            #[cfg(any(test, feature = "testing"))]
            PICKED.with(|picked| picked.set(picked.get() + 1));
            known.as_ref() == name
        };
        let in_place = names.get(at).filter(|known| named(known));
        let place = in_place.map(|_| at);
        let Some(i) = place.or_else(|| names.iter().position(named)) else {
            let names = names.iter().map(AsRef::as_ref);
            return Err(Error::new(
                codes::REFLECT_NO_FIELD,
                format!("there's no field `{name}`; the fields are {}", list(names)),
            ));
        };
        if found[i].replace(value).is_some() {
            return Err(Error::new(
                codes::REFLECT_DUPLICATE_FIELD,
                format!("field `{name}` is given twice, but each field is given once"),
            ));
        }
    }
    if let Some(i) = found.iter().position(Option::is_none) {
        return Err(Error::new(
            codes::REFLECT_MISSING_FIELD,
            format!(
                "field `{}` isn't given, but each field is",
                names[i].as_ref()
            ),
        ));
    }
    Ok(())
}

/// The variant `value` is, by name, and its fields; for the derives.
#[doc(hidden)]
pub fn variant(value: &Value) -> Result<(&str, &[(Ident, Value)])> {
    match value {
        Value::Variant(name, given) => Ok((name, given)),
        other => Err(wrong_kind("Variant", other)),
    }
}

/// The error that an enum of variants `names` lacks `name`; for the derives.
#[doc(hidden)]
pub fn no_variant(name: &str, names: &[&str]) -> Error {
    Error::new(
        codes::REFLECT_NO_VARIANT,
        format!(
            "there's no variant `{}`; the variants are {}",
            shown(name),
            list(names)
        ),
    )
}

/// Fails, because reflection doesn't make what's opaque. The derives make any opaque field with it.
#[doc(hidden)]
pub fn make_opaque<T>(value: &Value) -> Result<T> {
    let _ = value;
    Err(Error::new(
        codes::REFLECT_OPAQUE,
        "it's opaque: reflection keeps one, but doesn't make one",
    ))
}

/// The opaque `current` as `value` sets it. Only [`Value::Opaque`] sets it, keeping it. For the
/// derives.
#[doc(hidden)]
pub fn keep<T: Clone>(current: &T, value: &Value) -> Result<T> {
    match value {
        Value::Opaque => Ok(current.clone()),
        other => Err(not_opaque(other)),
    }
}

pub(crate) fn not_opaque(value: &Value) -> Error {
    Error::new(
        codes::REFLECT_OPAQUE,
        format!(
            "it's opaque, so only `Opaque` sets it, which keeps it as it is; got {}",
            kind(value)
        ),
    )
}

/// `error` from part `step` of a value (`rotation`, `[1]`), restated as from the whole. For the
/// derives. Its message leads with the path, as `` at `rect[1].y`: ``.
#[doc(hidden)]
pub fn within(error: Error, step: &str) -> Error {
    let (path, what) = located(&error);
    let message = format!("at `{}`: {what}", join(step, &path));
    error.with_message(message)
}

/// Where in a value `error` happened, from [`within`]'s prefix, and the rest of its message.
pub(crate) fn located(error: &Error) -> (String, String) {
    let message = error.to_string();
    if let Some(rest) = message.strip_prefix("at `")
        && let Some((path, what)) = rest.split_once("`: ")
    {
        return (path.to_owned(), what.to_owned());
    }
    (String::new(), message)
}

/// Path `inner` from where `outer` leads: `rect` and `[1].y`, or `translation` and `x`.
#[doc(hidden)]
pub fn join(outer: &str, inner: &str) -> String {
    if outer.is_empty() {
        inner.to_owned()
    } else if inner.is_empty() || inner.starts_with('[') {
        format!("{outer}{inner}")
    } else {
        format!("{outer}.{inner}")
    }
}

/// The error that `value` isn't the kind `expected`, named as [`Value`]'s variants are.
#[doc(hidden)]
pub fn wrong_kind(expected: &str, value: &Value) -> Error {
    Error::new(
        codes::REFLECT_WRONG_KIND,
        format!("expected {expected}, got {}", kind(value)),
    )
}

/// The name of `value`'s variant, for errors: `F32`, `Struct` and the like.
#[doc(hidden)]
pub fn kind(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "Bool",
        Value::Int(_) => "Int",
        Value::UInt(_) => "UInt",
        Value::F32(_) => "F32",
        Value::F64(_) => "F64",
        Value::String(_) => "String",
        Value::Vec2(_) => "Vec2",
        Value::Vec3(_) => "Vec3",
        Value::Vec4(_) => "Vec4",
        Value::DVec3(_) => "DVec3",
        Value::Quat(_) => "Quat",
        Value::Entity(_) | Value::EntityId(_) => "Entity",
        Value::Texture(_) => "Texture",
        Value::Model(_) => "Model",
        Value::Font(_) => "Font",
        Value::Prefab(_) => "Prefab",
        Value::Option(_) => "Option",
        Value::List(_) => "List",
        Value::Struct(_) => "Struct",
        Value::Variant(..) => "Variant",
        Value::Opaque => "Opaque",
    }
}

/// The most bytes of a name an error shows.
///
/// A script gives names, and declares types' and fields', which could be as long as its VM's
/// memory. An error a script gets keeps its message outside that memory until the VM collects it.
#[doc(hidden)]
pub const NAME_SHOWN: usize = 64;

/// The most bytes of names a list in an error shows, past which it counts the rest.
///
/// The engine's own types take about 1.1 KiB of it, so a game's list of its types is whole up to
/// about 40 types of its own. A tool API's error that lists the world's component types, a type's
/// fields or an enum's variants, for a request naming one that isn't there, lists every one, as an
/// agent picks from them (`list_every`). Its other lists, such as an entity's components or a
/// scene file's fields, keep to this.
pub(crate) const LIST_SHOWN: usize = 2048;

/// The first [`NAME_SHOWN`] bytes of `name`, cut at a character's start, as an error shows a name
/// it's given.
#[doc(hidden)]
pub fn shown(name: &str) -> &str {
    &name[..name.floor_char_boundary(NAME_SHOWN)]
}

/// `names` as a list in a sentence: `` `a`, `b` and `c` ``, or `none`.
///
/// It shows each name by its first [`NAME_SHOWN`] bytes, and the names that fit in `LIST_SHOWN`
/// bytes, then how many more there are: `` `a`, `b` and 7 more ``. So a list stays short however
/// many names scripts declared, and however long, and its work past them is a count.
#[doc(hidden)]
pub fn list<T: fmt::Display>(names: impl IntoIterator<Item = T>) -> String {
    listed(names, LIST_SHOWN)
}

/// `names` as [`list`] shows them, each by its first [`NAME_SHOWN`] bytes, but every one of them.
///
/// It's for the tool API's errors: an agent picks a name from the list.
#[cfg(feature = "dev")]
#[doc(hidden)]
pub fn list_every<T: fmt::Display>(names: impl IntoIterator<Item = T>) -> String {
    listed(names, usize::MAX)
}

/// `names` as [`list`] shows them, those that fit in `room` bytes: every one for `usize::MAX`.
pub(crate) fn listed<T: fmt::Display>(names: impl IntoIterator<Item = T>, room: usize) -> String {
    let mut names = names.into_iter();
    let mut items = Vec::new();
    let (mut bytes, mut over) = (0usize, 0);
    for name in names.by_ref() {
        let mut cut = Cut(String::new());
        // Past `NAME_SHOWN` bytes the write fails, which ends it: what was written is the start.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the write fails past the cut on purpose, and what was written stays"
        )]
        let _ = fmt::write(&mut cut, format_args!("{name}"));
        bytes = bytes.saturating_add(cut.0.len() + 4);
        if bytes > room {
            over = 1;
            break;
        }
        items.push(format!("`{}`", cut.0));
    }
    match (items.split_last(), over + names.count()) {
        (None, _) => "none".to_owned(),
        (Some((last, [])), 0) => last.clone(),
        (Some((last, rest)), 0) => format!("{} and {last}", rest.join(", ")),
        (Some(_), more) => format!("{} and {more} more", items.join(", ")),
    }
}

/// Text written to it, up to [`NAME_SHOWN`] bytes cut at a character's start. A write past them
/// fails, so a long name isn't formatted whole.
struct Cut(String);

impl fmt::Write for Cut {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let room = NAME_SHOWN - self.0.len();
        if text.len() <= room {
            self.0.push_str(text);
            return Ok(());
        }
        self.0.push_str(&text[..text.floor_char_boundary(room)]);
        Err(fmt::Error)
    }
}

/// Checks `value` of a field of type `ty` and hints `meta` against the bounds only the
/// description knows.
///
/// The bounds are its numbers', and its fields' and elements', which inherit the field's. A
/// non-finite number is outside every range. The impls check kinds as they set.
pub(crate) fn check(types: &Types, ty: &Type, meta: &Meta, value: &Value) -> Result<()> {
    let bounded = meta.min.is_some() || meta.max.is_some();
    match (ty, value) {
        (Type::Named(index), _) => match (&types.info(*index).shape, value) {
            (Shape::Struct { fields, .. }, Value::Struct(given)) => {
                check_fields(types, fields, given)
            }
            (Shape::Enum(variants), Value::Variant(name, given)) => {
                match variants.iter().find(|variant| variant.name == *name) {
                    Some(variant) => check_fields(types, &variant.fields, given),
                    None => Ok(()),
                }
            }
            _ => Ok(()),
        },
        (Type::Option(inner), Value::Option(Some(value))) => check(types, inner, meta, value),
        (Type::List(inner) | Type::Array(inner, _), Value::List(items)) => {
            for (i, item) in items.iter().enumerate() {
                check(types, inner, meta, item)
                    .map_err(|error| within(error, &format!("[{i}]")))?;
            }
            Ok(())
        }
        _ if !bounded => Ok(()),
        (Type::Int { .. }, &Value::Int(n)) => in_range(meta, Number::Int(n.into())),
        (Type::Int { .. }, &Value::UInt(n)) => in_range(meta, Number::Int(n.into())),
        (Type::F32, &Value::F32(x)) => in_range(meta, Number::F32(x)),
        (Type::F64, &Value::F64(x)) => in_range(meta, Number::Float(x)),
        (Type::Vec2, Value::Vec2(v)) => {
            components(meta, v.as_ref().iter().map(|&x| Number::F32(x)))
        }
        (Type::Vec3, Value::Vec3(v)) => {
            components(meta, v.as_ref().iter().map(|&x| Number::F32(x)))
        }
        (Type::Vec4, Value::Vec4(v)) => {
            components(meta, v.as_ref().iter().map(|&x| Number::F32(x)))
        }
        (Type::DVec3, Value::DVec3(v)) => {
            components(meta, v.as_ref().iter().map(|&x| Number::Float(x)))
        }
        _ => Ok(()),
    }
}

/// Checks each of `given` against the field of its name among `fields`.
///
/// A field given at its own place is found there, so a value given in the type's order, as a
/// default is, costs a comparison a field, not a scan of them: a script's type may have thousands.
fn check_fields(types: &Types, fields: &[Field], given: &[(Ident, Value)]) -> Result<()> {
    for (at, (name, value)) in given.iter().enumerate() {
        let placed = fields.get(at).filter(|field| field.name == *name);
        if let Some(field) = placed.or_else(|| fields.iter().find(|field| field.name == *name)) {
            check(types, &field.ty, &field.meta, value).map_err(|error| within(error, name))?;
        }
    }
    Ok(())
}

fn components(meta: &Meta, components: impl Iterator<Item = Number>) -> Result<()> {
    for (x, name) in components.zip(COMPONENTS) {
        in_range(meta, x).map_err(|error| within(error, name))?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Number {
    Int(i128),
    F32(f32),
    Float(f64),
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(n) => write!(f, "{n}"),
            Self::F32(x) => write!(f, "{x}"),
            Self::Float(x) => write!(f, "{x}"),
        }
    }
}

/// Whether `number` is below `bound`: integers compared exactly, an `f32` with the bound rounded
/// to one.
fn below(number: Number, bound: Bound) -> bool {
    match (number, bound) {
        (Number::Int(n), Bound::Int(b)) => n < b,
        (Number::Int(n), Bound::Float(b)) => (n as f64) < b,
        (Number::F32(x), bound) => x < bound.as_f32(),
        (Number::Float(x), bound) => x < bound.as_f64(),
    }
}

fn above(number: Number, bound: Bound) -> bool {
    match (number, bound) {
        (Number::Int(n), Bound::Int(b)) => n > b,
        (Number::Int(n), Bound::Float(b)) => (n as f64) > b,
        (Number::F32(x), bound) => x > bound.as_f32(),
        (Number::Float(x), bound) => x > bound.as_f64(),
    }
}

/// Checks `number` against `meta`, which has bounds.
fn in_range(meta: &Meta, number: Number) -> Result<()> {
    let out = |what: String| Err(Error::new(codes::REFLECT_OUT_OF_RANGE, what));
    let finite = match number {
        Number::Int(_) => true,
        Number::F32(x) => x.is_finite(),
        Number::Float(x) => x.is_finite(),
    };
    if !finite {
        let range = range(meta);
        return out(format!("{number} is outside the field's range, {range}"));
    }
    if let Some(min) = meta.min
        && below(number, min)
    {
        return out(format!("{number} is below the field's min, {min}"));
    }
    if let Some(max) = meta.max
        && above(number, max)
    {
        return out(format!("{number} is above the field's max, {max}"));
    }
    Ok(())
}

/// `meta`'s bounds as a phrase, such as `from 0 to 1`.
fn range(meta: &Meta) -> String {
    match (meta.min, meta.max) {
        (Some(min), Some(max)) => format!("from {min} to {max}"),
        (Some(min), None) => format!("of {min} and up"),
        (None, Some(max)) => format!("up to {max}"),
        (None, None) => unreachable!("only bounds leave a number out"),
    }
}

/// The number nearest 0 within `meta`'s bounds: 0, or the bound nearest 0 if 0 is outside.
///
/// `least` rounds the min and `most` rounds the max. Returns `None` if the bounds leave none.
fn nearest_zero<T: Copy + Default + PartialOrd>(
    meta: &Meta,
    least: fn(Bound) -> T,
    most: fn(Bound) -> T,
) -> Option<T> {
    let zero = T::default();
    let (min, max) = (meta.min.map(least), meta.max.map(most));
    let nearest = match (min, max) {
        (Some(min), _) if min > zero => min,
        (_, Some(max)) if max < zero => max,
        _ => zero,
    };
    let inside = min.is_none_or(|min| min <= nearest) && max.is_none_or(|max| nearest <= max);
    inside.then_some(nearest)
}

/// The least integer that isn't below `bound`.
fn ceiled(bound: Bound) -> i128 {
    match bound {
        Bound::Int(n) => n,
        Bound::Float(x) => x.ceil() as i128,
    }
}

/// The greatest integer that isn't above `bound`.
fn floored(bound: Bound) -> i128 {
    match bound {
        Bound::Int(n) => n,
        Bound::Float(x) => x.floor() as i128,
    }
}

fn no_number(types: &Types, ty: &Type, meta: &Meta) -> Error {
    Error::new(
        codes::REFLECT_NO_DEFAULT,
        format!(
            "{} has no value in the field's range, {}, to be its default",
            what_is(types, ty),
            range(meta)
        ),
    )
}

/// A vector's component names, in order. Paths, dumps, differences and scenes' errors name a
/// vector's components this way, and scenes' errors name a quaternion's too.
#[doc(hidden)]
pub const COMPONENTS: [&str; 4] = ["x", "y", "z", "w"];

/// What a value of `ty` is, as a phrase, such as `an f32` or `a struct, Transform`.
fn what_is(types: &Types, ty: &Type) -> String {
    match ty {
        Type::Bool => "a bool".to_owned(),
        Type::Int { bits, signed } => {
            let (article, sign) = if *signed { ("an", 'i') } else { ("a", 'u') };
            format!("{article} {sign}{bits}")
        }
        Type::F32 => "an f32".to_owned(),
        Type::F64 => "an f64".to_owned(),
        Type::String => "a string".to_owned(),
        Type::Vec2 => "a Vec2".to_owned(),
        Type::Vec3 => "a Vec3".to_owned(),
        Type::Vec4 => "a Vec4".to_owned(),
        Type::DVec3 => "a DVec3".to_owned(),
        Type::Quat => "a quaternion".to_owned(),
        Type::Entity => "an entity".to_owned(),
        Type::Texture => "a texture".to_owned(),
        Type::Model => "a model".to_owned(),
        Type::Font => "a font".to_owned(),
        Type::Prefab => "a prefab".to_owned(),
        Type::Option(inner) => format!("an option of {}", what_is(types, inner)),
        Type::List(inner) => format!("a list of {}", what_is(types, inner)),
        Type::Array(inner, len) => format!("an array of {len} of {}", what_is(types, inner)),
        Type::Named(index) => {
            let info = types.info(*index);
            match info.shape {
                Shape::Struct { .. } => format!("a struct, {}", info.name),
                Shape::Enum(_) => format!("an enum, {}", info.name),
                Shape::Opaque => format!("an opaque type, {}", info.name),
            }
        }
        Type::Opaque => "opaque".to_owned(),
    }
}
