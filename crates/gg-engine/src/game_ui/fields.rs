//! What a UI's data takes of a reflected struct ([`GameUi::set_all`]).
//!
//! Each type is described once, into how its fields are read. From then on a set reads them in
//! place, and allocates nothing.

use std::any::{Any, TypeId};
use std::collections::HashMap;

use gg_ui::{Data, Key, UiInstance};
use tracing::warn;

#[cfg(doc)]
use super::GameUi;
use crate::Result;
use crate::reflect::{Ident, Reflect, Shape, Show, Type, Types, Value};

/// The structs that UIs were set from, each as its fields are read.
#[derive(Default)]
pub(super) struct Structs(HashMap<TypeId, Struct>);

struct Struct {
    /// Its Rust name, for warnings.
    name: &'static str,
    fields: Vec<Field>,
}

struct Field {
    name: Ident,
    /// Its place among the struct's parts.
    part: u32,
    gives: Gives,
    /// Whether it was warned of, as one that gives nothing.
    told: bool,
}

/// What a value gives a UI's data.
enum Gives {
    Flag,
    Number,
    Text,
    /// The name of its variant, as text.
    Variant,
    /// A `Vec4` of linear color, or a `Vec3` marked as one.
    Color,
    /// What it holds, if it holds something.
    Option(Box<Self>),
    /// What the one field of a tuple struct does.
    Only(Box<Self>),
    /// A list of structs: which field is an item's key, and what each gives.
    List(Option<usize>, Vec<Field>),
    /// Nothing that data holds.
    Nothing,
}

impl Structs {
    /// Sets each name of `ui`'s data that's a field of `value`.
    pub(super) fn set<T: Reflect>(&mut self, ui: &mut UiInstance, value: &T) {
        let known = self.0.entry(TypeId::of::<T>()).or_insert_with(|| {
            let name = std::any::type_name::<T>();
            let fields = fields_of(T::describe).unwrap_or_else(|why| {
                warn!(
                    code = gg_ui::codes::UI_WRONG_TYPE.as_str(),
                    "{name} sets no UI's data: {why}"
                );
                Vec::new()
            });
            Struct { name, fields }
        });
        for field in &mut known.fields {
            let name = &*field.name;
            let Some(value) = value.part(field.part).filter(|_| ui.declares(name)) else {
                continue;
            };
            match &field.gives {
                Gives::Nothing if std::mem::replace(&mut field.told, true) => {}
                Gives::Nothing => warn!(
                    code = gg_ui::codes::UI_WRONG_TYPE.as_str(),
                    "`{name}` of {} can't go in a UI's data, which takes flags, numbers, text, \
                     enums, colors and lists of structs: set it by itself",
                    known.name
                ),
                Gives::List(key, fields) => set_list(ui, name, value, *key, fields),
                gives => match read(value, gives) {
                    Some(value) => ui.set(name, value),
                    None => ui.reset(name),
                },
            }
        }
    }
}

/// Writes list `name` of `ui` from the structs in `items`.
fn set_list(
    ui: &mut UiInstance,
    name: &str,
    items: &dyn Reflect,
    key: Option<usize>,
    fields: &[Field],
) {
    let mut list = ui.list(name);
    let each = (0..).map_while(|at| Some((at, items.part(at)?)));
    for (at, item) in each {
        let key = key.map(|key| &fields[key]);
        let key = key.and_then(|key| read_key(item.part(key.part)?, &key.gives));
        let mut writer = list.item(key.unwrap_or(Key::Number(at.into())));
        for field in fields {
            let value = item.part(field.part);
            if let Some(value) = value.and_then(|value| read(value, &field.gives)) {
                writer = writer.offer(&field.name, value);
            }
        }
    }
}

/// The key that `value` is. A whole number is exact, which [`read`]'s is only up to 2^53.
fn read_key<'a>(value: &'a dyn Reflect, gives: &Gives) -> Option<Key<'a>> {
    match gives {
        Gives::Number => match value.to_value() {
            Value::Int(number) => u64::try_from(number).ok().map(Key::Number),
            Value::UInt(number) => Some(Key::Number(number)),
            _ => None,
        },
        Gives::Only(gives) => read_key(value.part(0)?, gives),
        gives => match read(value, gives)? {
            Data::Text(name) => Some(Key::Name(name)),
            _ => None,
        },
    }
}

/// What `value` gives. `None` for an option that holds nothing, and for what gives nothing.
fn read<'a>(value: &'a dyn Reflect, gives: &Gives) -> Option<Data<'a>> {
    match gives {
        Gives::Text => {
            let any: &dyn Any = value;
            any.downcast_ref::<String>().map(Data::from)
        }
        Gives::Variant => value.variant_name().map(Data::Text),
        Gives::Option(gives) => read(value.option_value()?, gives),
        Gives::Only(gives) => read(value.part(0)?, gives),
        Gives::List(..) | Gives::Nothing => None,
        // None of these allocates.
        Gives::Flag | Gives::Number | Gives::Color => Some(match value.to_value() {
            Value::Bool(flag) => flag.into(),
            Value::Int(number) => number.into(),
            Value::UInt(number) => number.into(),
            Value::F32(number) => number.into(),
            Value::F64(number) => number.into(),
            Value::Vec3(color) => color.extend(1.0).into(),
            Value::Vec4(color) => color.into(),
            _ => return None,
        }),
    }
}

/// The fields of the struct that `describe` describes, or why it has none.
fn fields_of(describe: fn(&mut Types) -> Result<Type>) -> std::result::Result<Vec<Field>, String> {
    let mut types = Types::default();
    let ty = describe(&mut types).map_err(|error| format!("{error:#}"))?;
    let fields = named(&types, &ty, true);
    fields.ok_or_else(|| "it isn't a struct with named fields".to_owned())
}

/// The fields of `ty`, if it's a struct with names for them. Without `lists`, its lists give
/// nothing.
fn named(types: &Types, ty: &Type, lists: bool) -> Option<Vec<Field>> {
    let Type::Named(index) = ty else {
        return None;
    };
    let Shape::Struct {
        fields,
        tuple: false,
    } = &types.info(*index).shape
    else {
        return None;
    };
    let fields = (0..).zip(fields).map(|(part, field)| Field {
        name: field.name.clone(),
        part,
        gives: match &field.ty {
            Type::List(_) | Type::Array(..) if !lists => Gives::Nothing,
            ty => gives(types, ty, field.meta.show),
        },
        told: false,
    });
    Some(fields.collect())
}

fn gives(types: &Types, ty: &Type, show: Show) -> Gives {
    match ty {
        Type::Bool => Gives::Flag,
        Type::Int { .. } | Type::F32 | Type::F64 => Gives::Number,
        Type::String => Gives::Text,
        Type::Vec4 => Gives::Color,
        Type::Vec3 if show == Show::Color => Gives::Color,
        Type::Option(ty) => match gives(types, ty, show) {
            Gives::Nothing | Gives::List(..) => Gives::Nothing,
            gives => Gives::Option(Box::new(gives)),
        },
        Type::List(ty) | Type::Array(ty, _) => match items(types, ty) {
            Some((key, fields)) => Gives::List(key, fields),
            None => Gives::Nothing,
        },
        Type::Named(index) => match &types.info(*index).shape {
            Shape::Enum(_) => Gives::Variant,
            Shape::Struct {
                fields,
                tuple: true,
            } if fields.len() == 1 => match gives(types, &fields[0].ty, fields[0].meta.show) {
                Gives::Nothing | Gives::List(..) => Gives::Nothing,
                gives => Gives::Only(Box::new(gives)),
            },
            _ => Gives::Nothing,
        },
        _ => Gives::Nothing,
    }
}

/// What items of type `ty` give, if it's a struct: which field is the key, and all of them.
///
/// Lists in items give nothing, because data's lists hold none. So a type that holds itself ends
/// here.
fn items(types: &Types, ty: &Type) -> Option<(Option<usize>, Vec<Field>)> {
    let fields = named(types, ty, false)?;
    let key = ["key", "id"].into_iter().find_map(|name| {
        let at = fields.iter().position(|field| field.name == name)?;
        keys(&fields[at].gives).then_some(at)
    });
    Some((key, fields))
}

/// Whether what gives this can be an item's key.
fn keys(gives: &Gives) -> bool {
    match gives {
        Gives::Number | Gives::Text | Gives::Variant => true,
        Gives::Only(gives) => keys(gives),
        _ => false,
    }
}
