//! Paths, such as `rect[1].y`, `rotation.x`, `maybe.level`, or `form.Box.size.x`: where one
//! leads in a type's description, and the part of a value it reaches. `World::get_field` and
//! `World::set_field` read and set that part.

use std::fmt;

use super::{
    COMPONENTS, Error, LIST_SHOWN, Meta, Reflect, Result, Shape, Show, Type, Types, Value, list,
    listed, what_is,
};
use crate::codes;

/// One navigation step along a resolved reflection path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// A struct's field, a vector's component, or an array's or list's element.
    Part(u32),
    /// Dereference an active `Option::Some` (fails with `reflect.no_field` when `None`).
    Option,
    /// Enter an enum when its active variant matches `0`, taking its field at `1`.
    Variant(String, u32),
    /// A `Quat`'s angle about an axis (0 = `x`, 1 = `y`, 2 = `z`), in radians, of
    /// [`angles_of`](gg_core::math::angles_of)'s.
    Euler(u8),
}

/// Where a path leads: the steps to take, outside in, the type reached, and the hints of the
/// field it's in. The type's components and elements inherit that field's bounds.
#[derive(Debug)]
pub(crate) struct Resolved {
    pub(crate) steps: Vec<Step>,
    pub(crate) ty: Type,
    pub(crate) meta: Meta,
}

/// Where `path` leads in a value of `root`.
///
/// A path is a field's name, then `.name` for a struct's field, `.x` to `.w` for a vector's
/// component, `.x`/`.y`/`.z` for a quaternion's Euler angles (in radians), `<Variant>.<field>`
/// for an enum variant's field, and `[i]` for an array's or list's element. Options are traversed
/// without a `Some.` prefix. An empty path is the whole value.
///
/// Fails with `reflect.bad_path` for a path it can't read. Fails with `reflect.no_field` for a
/// step to a part that doesn't exist, saying what's there, or for a bare enum variant without a
/// field. An index past a list's end, a `None` option, or an inactive enum variant fails only as
/// the value is reached.
pub(crate) fn resolve(types: &Types, root: &Type, path: &str) -> Result<Resolved> {
    resolving(types, root, path, LIST_SHOWN)
}

/// [`resolve`], whose `reflect.no_field` lists every field of a struct: the tool API's, as an agent
/// picks from them.
#[cfg(feature = "dev")]
pub(crate) fn resolve_listing_every(types: &Types, root: &Type, path: &str) -> Result<Resolved> {
    resolving(types, root, path, usize::MAX)
}

/// [`resolve`], whose `reflect.no_field` lists the fields that fit in `room` bytes ([`listed`]).
fn resolving(types: &Types, root: &Type, path: &str, room: usize) -> Result<Resolved> {
    let mut to = Resolved {
        steps: Vec::new(),
        ty: root.clone(),
        meta: Meta::default(),
    };
    let mut rest = path;
    while !rest.is_empty() {
        let walked = &path[..path.len() - rest.len()];
        let (segment, after) = next_segment(path, walked, rest)?;
        rest = after;
        to.take(types, path, segment, walked, &mut rest, room)?;
    }
    Ok(to)
}

/// Parses the next path segment from `rest`, with `walked` already consumed from `path`.
fn next_segment<'a>(path: &str, walked: &str, rest: &'a str) -> Result<(Segment<'a>, &'a str)> {
    let bad = |what: String| {
        Error::new(
            codes::REFLECT_BAD_PATH,
            format!("`{path}` isn't a path: {what}"),
        )
    };
    if let Some(index) = rest.strip_prefix('[') {
        let Some((digits, after)) = index.split_once(']') else {
            return Err(bad("a `[` has no `]`".to_owned()));
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad(format!("`[{digits}]` isn't an index, such as `[0]`")));
        }
        let Ok(index) = digits.parse() else {
            return Err(bad(format!(
                "`[{digits}]` is past the last index, {}",
                u32::MAX
            )));
        };
        Ok((Segment::Index(index), after))
    } else {
        let name = if walked.is_empty() {
            rest
        } else {
            rest.strip_prefix('.').ok_or_else(|| {
                bad(format!(
                    "`{rest}` follows `{walked}` without a `.` or a `[`"
                ))
            })?
        };
        let end = name.find(['.', '[']).unwrap_or(name.len());
        let (name, after) = name.split_at(end);
        if name.is_empty() {
            return Err(bad("a step names no field".to_owned()));
        }
        // Non-ASCII characters are left to the lookup: Rust identifiers allow many.
        if !name
            .chars()
            .all(|c| !c.is_ascii() || c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(bad(format!("`{name}` isn't a field's name")));
        }
        Ok((Segment::Field(name), after))
    }
}

#[derive(Clone, Copy)]
enum Segment<'a> {
    Field(&'a str),
    Index(u32),
}

impl fmt::Display for Segment<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field(name) => write!(f, "{name}"),
            Self::Index(index) => write!(f, "[{index}]"),
        }
    }
}

impl Resolved {
    /// Takes `segment`, with `walked` the path so far and `rest` the unparsed remainder. An error
    /// lists the fields or variants that fit in `room` bytes.
    fn take(
        &mut self,
        types: &Types,
        path: &str,
        segment: Segment<'_>,
        walked: &str,
        rest: &mut &str,
        room: usize,
    ) -> Result<()> {
        let none = |what: String| Err(Error::new(codes::REFLECT_NO_FIELD, what));
        let here = |types: &Types, ty: &Type| match walked {
            "" => what_is(types, ty),
            walked => format!("`{walked}` is {}", what_is(types, ty)),
        };
        let orig_ty = self.ty.clone();
        // Traverse `Option<T>` transparently (supports nested options without a `Some.` prefix).
        while let Type::Option(inner) = &self.ty {
            self.steps.push(Step::Option);
            self.ty = (**inner).clone();
        }
        let (components, component) = match self.ty {
            Type::Vec2 => (2, Type::F32),
            Type::Vec3 => (3, Type::F32),
            Type::Vec4 => (4, Type::F32),
            Type::DVec3 => (3, Type::F64),
            _ => (0, Type::F32),
        };
        match (&self.ty, segment) {
            (Type::Named(index), Segment::Field(name)) => {
                let info = types.info(*index);
                match &info.shape {
                    Shape::Struct { fields, .. } => {
                        let Some(i) = fields.iter().position(|field| field.name == name) else {
                            let names = listed(fields.iter().map(|field| &field.name), room);
                            return none(format!(
                                "{}, which has no field `{name}`; its fields are {names}",
                                here(types, &self.ty)
                            ));
                        };
                        self.steps.push(Step::Part(i as u32));
                        self.ty = fields[i].ty.clone();
                        self.meta = fields[i].meta.clone();
                    }
                    Shape::Enum(variants) => {
                        let Some(variant) = variants.iter().find(|v| v.name == name) else {
                            let names = listed(variants.iter().map(|v| &v.name), room);
                            return none(format!(
                                "{}, which has no variant `{name}`; its variants are {names}",
                                here(types, &self.ty)
                            ));
                        };
                        if variant.fields.is_empty() {
                            return none(format!(
                                "{}, whose variant `{name}` has no fields",
                                here(types, &self.ty)
                            ));
                        }
                        if rest.is_empty() {
                            let names = listed(variant.fields.iter().map(|f| &f.name), room);
                            return none(format!(
                                "{}, whose variant `{name}` needs a field; its fields are {names}",
                                here(types, &self.ty)
                            ));
                        }
                        let walked_variant = &path[..path.len() - rest.len()];
                        let (field_seg, after_field) = next_segment(path, walked_variant, rest)?;
                        *rest = after_field;
                        let Segment::Field(field_name) = field_seg else {
                            let names = listed(variant.fields.iter().map(|f| &f.name), room);
                            return none(format!(
                                "`{walked_variant}` is variant `{name}` of {}, which has no \
                                 `{field_seg}`; its fields are {names}",
                                what_is(types, &self.ty)
                            ));
                        };
                        let Some(fi) = variant.fields.iter().position(|f| f.name == field_name)
                        else {
                            let names = listed(variant.fields.iter().map(|f| &f.name), room);
                            return none(format!(
                                "`{walked_variant}` is variant `{name}` of {}, which has no field \
                                 `{field_name}`; its fields are {names}",
                                what_is(types, &self.ty)
                            ));
                        };
                        let variant_name = variant.name.to_string();
                        let field = &variant.fields[fi];
                        self.steps.push(Step::Variant(variant_name, fi as u32));
                        self.ty = field.ty.clone();
                        self.meta = field.meta.clone();
                    }
                    Shape::Opaque => {
                        return none(format!("{}, which has no `{name}`", here(types, &orig_ty)));
                    }
                }
            }
            (_, Segment::Field(name)) if components > 0 => {
                let names = &COMPONENTS[..components];
                let Some(i) = names.iter().position(|&component| component == name) else {
                    return none(format!(
                        "{}, whose components are {}",
                        here(types, &self.ty),
                        list(names)
                    ));
                };
                self.steps.push(Step::Part(i as u32));
                self.ty = component;
                self.meta.show = Show::Plain;
            }
            (Type::Quat, Segment::Field(name)) => {
                let names = &COMPONENTS[..3];
                let Some(i) = names.iter().position(|&axis| axis == name) else {
                    return none(format!(
                        "{}, whose Euler angles are {}",
                        here(types, &self.ty),
                        list(names)
                    ));
                };
                self.steps.push(Step::Euler(i as u8));
                self.ty = Type::F32;
                self.meta = Meta {
                    show: Show::Degrees,
                    ..Meta::default()
                };
            }
            (Type::Array(_, len), Segment::Index(index)) if index >= *len => {
                let last = match len {
                    0 => "none".to_owned(),
                    len => format!("`[0]` to `[{}]`", len - 1),
                };
                return none(format!(
                    "{}, whose elements are {last}",
                    here(types, &self.ty)
                ));
            }
            (Type::Array(inner, _) | Type::List(inner), Segment::Index(index)) => {
                self.steps.push(Step::Part(index));
                self.ty = (**inner).clone();
            }
            (Type::Array(..) | Type::List(_), Segment::Field(name)) => {
                let index = name.parse::<u32>().unwrap_or(0);
                return none(format!(
                    "{}, which has no `{name}`: write an element as `{walked}[{index}]`",
                    here(types, &orig_ty)
                ));
            }
            _ => {
                return none(format!(
                    "{}, which has no `{segment}`",
                    here(types, &orig_ty)
                ));
            }
        }
        Ok(())
    }
}

/// The mutable part of `root` that a resolved path's `steps` lead to.
///
/// Fails with `reflect.no_field` at an index past a list's end, a `None` option, an inactive enum
/// variant, or a computed Euler step.
pub(crate) fn reach_mut<'a>(
    root: &'a mut dyn Reflect,
    steps: &[Step],
) -> Result<&'a mut dyn Reflect> {
    let mut at = root;
    for step in steps {
        match step {
            Step::Part(index) => {
                // Asked first, because the borrow checker keeps `at` borrowed where `part_mut`
                // returns nothing.
                if at.part(*index).is_none() {
                    return Err(past_end(at, *index));
                }
                at = at.part_mut(*index).expect("the part is there");
            }
            Step::Option => {
                // Must refuse `None` without auto-initializing `Some`.
                if at.option_value().is_none() {
                    return Err(none_option());
                }
                at = at.set_some().expect("checked Some");
            }
            Step::Variant(name, index) => {
                match at.variant_name() {
                    Some(active) if active == name.as_str() => {}
                    Some(active) => return Err(wrong_variant(active, name)),
                    None => return Err(no_active_variant(name)),
                }
                at = at
                    .variant_part_mut(*index)
                    .ok_or_else(|| missing_variant_part(name, *index))?;
            }
            Step::Euler(_) => {
                return Err(Error::new(
                    codes::REFLECT_NO_FIELD,
                    "a rotation's Euler angle is computed, not a direct part",
                ));
            }
        }
    }
    Ok(at)
}

pub(crate) fn past_end(list: &dyn Reflect, index: u32) -> Error {
    let len = match list.to_value() {
        Value::List(items) => items.len(),
        _ => 0,
    };
    past_end_len(len, index)
}

pub(crate) fn past_end_len(len: usize, index: u32) -> Error {
    Error::new(
        codes::REFLECT_NO_FIELD,
        format!("the list has no element [{index}]: it has {len}"),
    )
}

pub(crate) fn none_option() -> Error {
    Error::new(codes::REFLECT_NO_FIELD, "the option is `None`")
}

pub(crate) fn wrong_variant(active: &str, wanted: &str) -> Error {
    Error::new(
        codes::REFLECT_NO_FIELD,
        format!("the enum is at variant `{active}`, not `{wanted}`"),
    )
}

pub(crate) fn no_active_variant(wanted: &str) -> Error {
    Error::new(
        codes::REFLECT_NO_FIELD,
        format!("the value has no variant `{wanted}`"),
    )
}

pub(crate) fn missing_variant_part(variant: &str, index: u32) -> Error {
    Error::new(
        codes::REFLECT_NO_FIELD,
        format!("variant `{variant}` has no field {index}"),
    )
}
