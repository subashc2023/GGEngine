//! What reflection's tests and gg-engine's share: a type of each kind reflection describes, a
//! value of it, and worlds compared field by field, numbers by their bits.

use super::*;
use crate::{Component, EntityId, World};

#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Inner {
    #[reflect(min = -1, max = 1)]
    pub level: i8,
    pub name: String,
}

/// Kept, but not reflected.
#[derive(Clone, Debug, PartialEq)]
pub struct Handle(pub u32);

#[derive(Clone, Debug, PartialEq, Reflect)]
pub enum Form {
    Point,
    Circle(#[reflect(min = 0.0)] f32),
    Box {
        size: Vec2,
        #[reflect(degrees)]
        turn: f32,
    },
    Held(#[reflect(opaque)] Handle),
}

/** Two numbers,
 * in a block comment, whose stars aren't its text. */
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Pair(pub u16, pub i64);

#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Unit;

/// A field of everything reflection describes.
///
/// Its doc is two paragraphs.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Everything {
    /// Whether it's on.
    pub on: bool,
    #[reflect(min = 0, max = 100)]
    pub count: u8,
    pub byte: u8,
    #[reflect(min = 0.0)]
    pub weight: f64,
    #[reflect(degrees, min = -3.2, max = 3.2)]
    pub angle: f32,
    #[reflect(color)]
    pub tint: Vec4,
    pub offset: Vec3,
    pub turn: Quat,
    pub target: Option<Entity>,
    pub inner: Inner,
    pub form: Form,
    pub maybe: Option<Inner>,
    #[reflect(max = 10)]
    pub list: Vec<u32>,
    pub rect: [Vec2; 2],
    pub pair: Pair,
    pub unit: Unit,
    #[reflect(opaque)]
    pub handle: Handle,
}

/// Built by [`everything`], like a component with an opaque field.
impl Component for Everything {
    fn base() -> Option<Self> {
        Some(everything())
    }
}

impl crate::ecs::Writable for Everything {}

pub fn everything() -> Everything {
    Everything {
        on: true,
        count: 42,
        byte: 7,
        weight: 2.5,
        angle: 0.5,
        // Transparent: premultiplying alpha would lose its color.
        tint: Vec4::new(0.3, 0.6, 0.9, 0.0),
        offset: Vec3::new(1.0, -0.0, 3.0),
        turn: Quat::from_rotation_x(0.25),
        target: None,
        inner: Inner {
            level: -1,
            name: "first".to_owned(),
        },
        form: Form::Point,
        maybe: None,
        list: vec![1, 2],
        rect: [Vec2::ZERO, Vec2::ONE],
        pair: Pair(3, -4),
        unit: Unit,
        handle: Handle(7),
    }
}

/// Whether `a` and `b` are equal, numbers compared by bits.
pub fn same(a: &Value, b: &Value) -> bool {
    let floats = |a: &[f32], b: &[f32]| {
        a.iter()
            .map(|x| x.to_bits())
            .eq(b.iter().map(|x| x.to_bits()))
    };
    let fields = |a: &[(Ident, Value)], b: &[(Ident, Value)]| {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.0 == b.0 && same(&a.1, &b.1))
    };
    match (a, b) {
        (Value::F32(a), Value::F32(b)) => a.to_bits() == b.to_bits(),
        (Value::F64(a), Value::F64(b)) => a.to_bits() == b.to_bits(),
        (Value::Vec2(a), Value::Vec2(b)) => floats(a.as_ref(), b.as_ref()),
        (Value::Vec3(a), Value::Vec3(b)) => floats(a.as_ref(), b.as_ref()),
        (Value::Vec4(a), Value::Vec4(b)) => floats(a.as_ref(), b.as_ref()),
        (Value::DVec3(a), Value::DVec3(b)) => {
            a.to_array().map(f64::to_bits) == b.to_array().map(f64::to_bits)
        }
        (Value::Quat(a), Value::Quat(b)) => floats(&a.to_array(), &b.to_array()),
        (Value::Option(Some(a)), Value::Option(Some(b))) => same(a, b),
        (Value::List(a), Value::List(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Struct(a), Value::Struct(b)) => fields(a, b),
        (Value::Variant(m, a), Value::Variant(n, b)) => m == n && fields(a, b),
        _ => a == b,
    }
}

/// Every component of every entity of `world`, read by name, with the entity's handle and ID.
pub fn snapshot(world: &World) -> Vec<(Entity, EntityId, String, Value)> {
    let mut all = Vec::new();
    for entity in world.entities(None).expect("every entity") {
        let id = world.id(entity).expect("alive");
        for component in world.components_of(entity).expect("alive") {
            let value = world.get_field(entity, component, "").expect("readable");
            all.push((entity, id, component.to_owned(), value));
        }
    }
    all
}

pub fn same_snapshots(
    a: &[(Entity, EntityId, String, Value)],
    b: &[(Entity, EntityId, String, Value)],
) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a.0 == b.0 && a.1 == b.1 && a.2 == b.2 && same(&a.3, &b.3))
}
