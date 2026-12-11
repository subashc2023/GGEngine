//! Reflection of field types.
//!
//! The types are `bool`, fixed-size integers, `f32`, `f64` and `String`; glam's vectors and
//! quaternion; entities, textures, models and fonts; and options, lists and arrays of reflected
//! types. `usize` and `isize` are left out: their size varies by platform, and saved or sent
//! values must mean the same everywhere.

use std::any::Any;

use gg_core::math::{DVec3, Quat, Vec2, Vec3, Vec4};

use super::{
    Angle, Color, Digest, Error, ListTarget, Ranged, Reflect, ReflectList, Result, Type, Types,
    Value, downcast_ref, within, wrong_kind,
};
use crate::codes;
use crate::{Entity, Font, Model, Prefab};
use gg_renderer::Texture;

/// The `set_value` every such type shares, and no parts.
macro_rules! whole {
    () => {
        fn set_value(&mut self, value: &Value) -> Result<()> {
            *self = self.with_value(value)?;
            Ok(())
        }

        fn part(&self, _: u32) -> Option<&dyn Reflect> {
            None
        }

        fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
            None
        }
    };
}

macro_rules! integers {
    ($($T:ident $signed:literal $Variant:ident $digest:ident,)*) => {$(
        impl Reflect for $T {
            fn describe(_: &mut Types) -> Result<Type> {
                Ok(Type::Int { bits: $T::BITS as u8, signed: $signed })
            }

            fn to_value(&self) -> Value {
                Value::$Variant((*self).into())
            }

            fn from_value(value: &Value) -> Result<Self> {
                let fits = match *value {
                    Value::Int(n) => Self::try_from(n).map_err(|_| n.to_string()),
                    Value::UInt(n) => Self::try_from(n).map_err(|_| n.to_string()),
                    ref other => return Err(wrong_kind("Int or UInt", other)),
                };
                fits.map_err(|n| {
                    Error::new(
                        codes::REFLECT_OUT_OF_RANGE,
                        format!(
                            "{n} doesn't fit {}, from {} to {}",
                            stringify!($T),
                            $T::MIN,
                            $T::MAX
                        ),
                    )
                })
            }

            fn with_value(&self, value: &Value) -> Result<Self> {
                Self::from_value(value)
            }

            fn digest(&self, to: &mut Digest<'_>) {
                to.$digest((*self).into());
            }

            fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

            fn placeholder() -> Result<Self> {
                Ok(0)
            }

            fn clone_reflected(&self) -> Result<Self> {
                Ok(*self)
            }

            fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
                *self = *downcast_ref::<Self>(source)?;
                Ok(())
            }

            whole!();
        }

        impl Ranged for $T {}
    )*};
}

integers! {
    i8 true Int int, i16 true Int int, i32 true Int int, i64 true Int int,
    u8 false UInt word, u16 false UInt word, u32 false UInt word, u64 false UInt word,
}

/// Types that each map directly to one [`Value`] variant: `bool` is `Value::Bool`, `Type::Bool`.
macro_rules! plain {
    ($($T:ty => $Variant:ident $digest:ident $placeholder:expr,)*) => {$(
        impl Reflect for $T {
            fn describe(_: &mut Types) -> Result<Type> {
                Ok(Type::$Variant)
            }

            fn to_value(&self) -> Value {
                Value::$Variant(*self)
            }

            fn from_value(value: &Value) -> Result<Self> {
                match value {
                    Value::$Variant(value) => Ok(*value),
                    other => Err(wrong_kind(stringify!($Variant), other)),
                }
            }

            fn with_value(&self, value: &Value) -> Result<Self> {
                Self::from_value(value)
            }

            fn digest(&self, to: &mut Digest<'_>) {
                to.$digest(*self);
            }

            /// Only an entity holds one: itself.
            fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity)) {
                let any: &mut dyn Any = self;
                if let Some(entity) = any.downcast_mut::<Entity>() {
                    each(entity);
                }
            }

            fn placeholder() -> Result<Self> {
                Ok($placeholder)
            }

            fn clone_reflected(&self) -> Result<Self> {
                Ok(*self)
            }

            fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
                *self = *downcast_ref::<Self>(source)?;
                Ok(())
            }

            whole!();
        }
    )*};
}

plain! {
    bool => Bool bool false,
    f32 => F32 f32 0.0,
    f64 => F64 f64 0.0,
    Entity => Entity entity Entity::DEAD,
    Texture => Texture texture Texture::WHITE,
    Model => Model model Model::new(0),
    Font => Font font Font::new(0),
    Prefab => Prefab prefab Prefab::new(0),
}

impl Reflect for String {
    fn describe(_: &mut Types) -> Result<Type> {
        Ok(Type::String)
    }

    fn to_value(&self) -> Value {
        Value::String(self.clone())
    }

    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::String(value) => Ok(value.clone()),
            other => Err(wrong_kind("String", other)),
        }
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn digest(&self, to: &mut Digest<'_>) {
        to.bytes(self.as_bytes());
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::new())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(self.clone())
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        self.clone_from(downcast_ref::<Self>(source)?);
        Ok(())
    }

    fn set_str(&mut self, text: &str) -> Result<usize> {
        self.clear();
        self.push_str(text);
        if self.capacity() > self.len() {
            self.shrink_to_fit();
        }
        Ok(self.capacity())
    }

    whole!();
}

impl Ranged for f32 {}
impl Ranged for f64 {}
impl Angle for f32 {}

/// Vectors. Their `$S` components are their parts, and are digested the way `$S`s are.
macro_rules! vectors {
    ($($T:ident: $S:ident,)*) => {$(
        impl Reflect for $T {
            fn describe(_: &mut Types) -> Result<Type> {
                Ok(Type::$T)
            }

            fn to_value(&self) -> Value {
                Value::$T(*self)
            }

            fn from_value(value: &Value) -> Result<Self> {
                match value {
                    Value::$T(value) => Ok(*value),
                    other => Err(wrong_kind(stringify!($T), other)),
                }
            }

            fn with_value(&self, value: &Value) -> Result<Self> {
                Self::from_value(value)
            }

            fn set_value(&mut self, value: &Value) -> Result<()> {
                *self = self.with_value(value)?;
                Ok(())
            }

            fn part(&self, index: u32) -> Option<&dyn Reflect> {
                let components: &[$S] = self.as_ref();
                Some(components.get(index as usize)?)
            }

            fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
                let components: &mut [$S] = self.as_mut();
                Some(components.get_mut(index as usize)?)
            }

            fn digest(&self, to: &mut Digest<'_>) {
                let components: &[$S] = self.as_ref();
                for &component in components {
                    to.$S(component);
                }
            }

            fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

            fn placeholder() -> Result<Self> {
                Ok(Self::ZERO)
            }

            fn clone_reflected(&self) -> Result<Self> {
                Ok(*self)
            }

            fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
                *self = *downcast_ref::<Self>(source)?;
                Ok(())
            }
        }

        impl Ranged for $T {}
    )*};
}

vectors! {
    Vec2: f32,
    Vec3: f32,
    Vec4: f32,
    DVec3: f64,
}

impl Color for Vec3 {}
impl Color for Vec4 {}

/// Set only whole, and never to a non-unit quaternion, so it has no parts.
impl Reflect for Quat {
    fn describe(_: &mut Types) -> Result<Type> {
        Ok(Type::Quat)
    }

    fn to_value(&self) -> Value {
        Value::Quat(*self)
    }

    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Quat(q) if q.is_normalized() => Ok(*q),
            Value::Quat(q) => Err(Error::new(
                codes::REFLECT_NOT_NORMALIZED,
                format!(
                    "a rotation is a unit quaternion, but {q} is {} long",
                    q.length()
                ),
            )),
            other => Err(wrong_kind("Quat", other)),
        }
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    /// x, y, z, then w.
    fn digest(&self, to: &mut Digest<'_>) {
        for component in self.to_array() {
            to.f32(component);
        }
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::IDENTITY)
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *downcast_ref::<Self>(source)?;
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.is_normalized() {
            Ok(())
        } else {
            Err(Error::new(
                codes::REFLECT_NOT_NORMALIZED,
                format!(
                    "a rotation is a unit quaternion, but {self} is {} long",
                    self.length()
                ),
            ))
        }
    }

    whole!();
}

/// Set whole: `None` and `Some` aren't parts.
impl<T: Reflect> Reflect for Option<T> {
    fn describe(types: &mut Types) -> Result<Type> {
        Ok(Type::Option(Box::new(T::describe(types)?)))
    }

    fn to_value(&self) -> Value {
        Value::Option(self.as_ref().map(|value| Box::new(value.to_value())))
    }

    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Option(None) => Ok(None),
            Value::Option(Some(value)) => T::from_value(value).map(Some),
            other => Err(wrong_kind("Option", other)),
        }
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        match (self, value) {
            (Some(current), Value::Option(Some(value))) => current.with_value(value).map(Some),
            _ => Self::from_value(value),
        }
    }

    fn digest(&self, to: &mut Digest<'_>) {
        match self {
            None => to.word(0),
            Some(value) => {
                to.word(1);
                value.digest(to);
            }
        }
    }

    fn option_value(&self) -> Option<&dyn Reflect> {
        self.as_ref().map(|value| value as &dyn Reflect)
    }

    fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity)) {
        if let Some(value) = self {
            value.entities_mut(each);
        }
    }

    fn placeholder() -> Result<Self> {
        Ok(None)
    }

    fn clone_reflected(&self) -> Result<Self> {
        match self {
            Some(value) => value.clone_reflected().map(Some),
            None => Ok(None),
        }
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        let other = downcast_ref::<Self>(source)?;
        match (&mut *self, other) {
            (Some(ours), Some(theirs)) => ours.copy_from_reflected(theirs),
            (ours, Some(theirs)) => {
                *ours = Some(theirs.clone_reflected()?);
                Ok(())
            }
            (ours, None) => {
                *ours = None;
                Ok(())
            }
        }
    }

    fn set_none(&mut self) -> Result<()> {
        *self = None;
        Ok(())
    }

    fn set_some(&mut self) -> Result<&mut dyn Reflect> {
        if self.is_none() {
            *self = Some(T::placeholder()?);
        }
        Ok(self.as_mut().expect("just set to Some"))
    }

    whole!();
}

impl<T: Ranged> Ranged for Option<T> {}
impl<T: Angle> Angle for Option<T> {}
impl<T: Color> Color for Option<T> {}

fn elements(value: &Value) -> Result<&[Value]> {
    match value {
        Value::List(items) => Ok(items),
        other => Err(wrong_kind("List", other)),
    }
}

fn index(i: usize) -> String {
    format!("[{i}]")
}

/// Which of `current`'s elements each of `items` is, where `items` is a list set in its place.
///
/// For each item it gives the index of the element whose opaque state the item keeps, or `None`
/// if the item is new.
///
/// - Same length: each item keeps the state of the element in its place.
/// - Otherwise an element taken out, put in or replaced leaves the rest as they were. Elements
///   alike by value at the start are the same ones, and so are those alike at the end. Opaque
///   state reads as [`Value::Opaque`] in that comparison. The items between keep their places
///   from the first of them, like a set of one element changed in place. Items past them are new.
/// - So a taken-out element takes its state with it. Among elements alike, the first ones keep
///   their state.
///
/// The Inspector sets an element in its place, and the tool API sets values whole. So neither
/// knows more about which element a set took out: [`Reflect::with_value`]'s limits hold.
fn kept_from<T: Reflect>(current: &[T], items: &[Value]) -> impl Fn(usize) -> Option<usize> {
    let (old, new) = (current.len(), items.len());
    let (mut start, mut end) = (old.min(new), 0);
    if old != new {
        let same = |at: usize, item: &Value| current[at].to_value() == *item;
        start = (0..old.min(new))
            .find(|&i| !same(i, &items[i]))
            .unwrap_or(old.min(new));
        let tail = old.min(new) - start;
        end = (0..tail)
            .find(|&i| !same(old - 1 - i, &items[new - 1 - i]))
            .unwrap_or(tail);
    }
    move |i| {
        if i < start {
            Some(i)
        } else if i >= new - end {
            Some(i + old - new)
        } else {
            Some(i).filter(|&i| i < old - end)
        }
    }
}

/// Its elements are its parts.
impl<T: Reflect> Reflect for Vec<T> {
    fn describe(types: &mut Types) -> Result<Type> {
        Ok(Type::List(Box::new(T::describe(types)?)))
    }

    fn to_value(&self) -> Value {
        Value::List(self.iter().map(Reflect::to_value).collect())
    }

    fn from_value(value: &Value) -> Result<Self> {
        let items = elements(value)?.iter().enumerate();
        let made = items.map(|(i, item)| T::from_value(item).map_err(|e| within(e, &index(i))));
        made.collect()
    }

    // Each item keeps the opaque state of the element `kept_from` finds.
    fn with_value(&self, value: &Value) -> Result<Self> {
        let items = elements(value)?;
        let from = kept_from(self, items);
        let kept = items.iter().enumerate().map(|(i, item)| {
            match from(i).and_then(|at| self.get(at)) {
                Some(current) => current.with_value(item),
                None => T::from_value(item),
            }
            .map_err(|e| within(e, &index(i)))
        });
        kept.collect()
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        Some(self.get(index as usize)?)
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        Some(self.get_mut(index as usize)?)
    }

    fn digest(&self, to: &mut Digest<'_>) {
        to.word(self.len() as u64);
        for item in self {
            item.digest(to);
        }
    }

    fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity)) {
        for item in self {
            item.entities_mut(each);
        }
    }

    fn placeholder() -> Result<Self> {
        Ok(Self::new())
    }

    fn clone_reflected(&self) -> Result<Self> {
        self.iter().map(Reflect::clone_reflected).collect()
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        let other = downcast_ref::<Self>(source)?;
        let shared = self.len().min(other.len());
        for (ours, theirs) in self[..shared].iter_mut().zip(&other[..shared]) {
            ours.copy_from_reflected(theirs)?;
        }
        if self.len() > other.len() {
            self.truncate(other.len());
        } else if other.len() > shared {
            self.reserve(other.len() - shared);
            for item in &other[shared..] {
                self.push(item.clone_reflected()?);
            }
        }
        Ok(())
    }

    fn as_list_mut(&mut self) -> Option<ListTarget<'_>> {
        if self.is_empty() {
            Some(ListTarget::Direct(self))
        } else {
            let base = std::mem::take(self).into_iter();
            Some(ListTarget::Boxed(Box::new(VecWithBase {
                target: self,
                base,
            })))
        }
    }
}

impl<T: Reflect> ReflectList for Vec<T> {
    fn begin(&mut self, hint: usize) {
        self.clear();
        if hint > 0 {
            self.reserve_exact(hint);
        }
    }

    fn element_bytes(&self) -> usize {
        size_of::<T>()
    }

    fn push(&mut self) -> Result<&mut dyn Reflect> {
        self.push(T::placeholder()?);
        Ok(self.last_mut().expect("just pushed"))
    }

    fn pop(&mut self) {
        Self::pop(self);
    }
}

struct VecWithBase<'a, T> {
    target: &'a mut Vec<T>,
    base: std::vec::IntoIter<T>,
}

impl<T: Reflect> ReflectList for VecWithBase<'_, T> {
    fn begin(&mut self, hint: usize) {
        self.target.clear();
        if hint > 0 {
            self.target.reserve_exact(hint);
        }
    }

    fn element_bytes(&self) -> usize {
        size_of::<T>()
    }

    fn push(&mut self) -> Result<&mut dyn Reflect> {
        let next = match self.base.next() {
            Some(existing) => existing,
            None => T::placeholder()?,
        };
        self.target.push(next);
        Ok(self.target.last_mut().expect("just pushed"))
    }

    fn pop(&mut self) {
        self.target.pop();
    }
}

impl<T: Ranged> Ranged for Vec<T> {}
impl<T: Angle> Angle for Vec<T> {}
impl<T: Color> Color for Vec<T> {}

/// Its `N` elements are its parts.
impl<T: Reflect, const N: usize> Reflect for [T; N] {
    fn describe(types: &mut Types) -> Result<Type> {
        let len = const {
            assert!(
                N <= u32::MAX as usize,
                "reflected arrays have fewer than 2^32 elements"
            );
            N as u32
        };
        Ok(Type::Array(Box::new(T::describe(types)?), len))
    }

    fn to_value(&self) -> Value {
        Value::List(self.iter().map(Reflect::to_value).collect())
    }

    fn from_value(value: &Value) -> Result<Self> {
        let items = sized::<N>(value)?.iter().enumerate();
        let made = items.map(|(i, item)| T::from_value(item).map_err(|e| within(e, &index(i))));
        array(made.collect::<Result<_>>()?)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        let items = self.iter().zip(sized::<N>(value)?).enumerate();
        let kept = items
            .map(|(i, (current, item))| current.with_value(item).map_err(|e| within(e, &index(i))));
        array(kept.collect::<Result<_>>()?)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        Some(self.get(index as usize)?)
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        Some(self.get_mut(index as usize)?)
    }

    /// Its elements, without their number, because its type gives the number.
    fn digest(&self, to: &mut Digest<'_>) {
        for item in self {
            item.digest(to);
        }
    }

    fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity)) {
        for item in self {
            item.entities_mut(each);
        }
    }

    fn placeholder() -> Result<Self> {
        let items = (0..N)
            .map(|i| T::placeholder().map_err(|e| within(e, &index(i))))
            .collect::<Result<Vec<_>>>()?;
        array(items)
    }

    fn clone_reflected(&self) -> Result<Self> {
        let items = self
            .iter()
            .map(Reflect::clone_reflected)
            .collect::<Result<Vec<_>>>()?;
        array(items)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        let other = downcast_ref::<Self>(source)?;
        for (ours, theirs) in self.iter_mut().zip(other) {
            ours.copy_from_reflected(theirs)?;
        }
        Ok(())
    }
}

impl<T: Ranged, const N: usize> Ranged for [T; N] {}
impl<T: Angle, const N: usize> Angle for [T; N] {}
impl<T: Color, const N: usize> Color for [T; N] {}

/// The elements of `value`, a list of exactly `N`.
fn sized<const N: usize>(value: &Value) -> Result<&[Value]> {
    let items = elements(value)?;
    if items.len() != N {
        return Err(Error::new(
            codes::REFLECT_WRONG_LENGTH,
            format!("an array of {N} is given {} elements", items.len()),
        ));
    }
    Ok(items)
}

fn array<T, const N: usize>(items: Vec<T>) -> Result<[T; N]> {
    let len = items.len();
    items.try_into().map_err(|_| {
        Error::new(
            codes::REFLECT_WRONG_LENGTH,
            format!("an array of {N} is given {len} elements"),
        )
    })
}
