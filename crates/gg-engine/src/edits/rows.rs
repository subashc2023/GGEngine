//! Sets of a tile map's rows, which change only the tiles their author changed.
//!
//! The game may have changed others since the author read them, as [`carve`](TileMap::carve) does.

use crate::ecs::Operation;
use crate::reflect::Value;
use crate::{TileMap, World};

/// Whether `operation` sets a tile map's rows, all or one.
pub(crate) fn sets_rows(world: &World, operation: &Operation) -> bool {
    let Operation::Set {
        component, path, ..
    } = operation
    else {
        return false;
    };
    let map = world.component::<TileMap>();
    (path == "tiles" || path.starts_with("tiles["))
        && map.is_some()
        && world.component_named(component) == map
}

/// Whether `operation` sets all of a tile map's rows, as a stroke of the editor's Paint does. A row
/// typed in the Inspector is set alone, over the map's row as it is at each key.
pub(super) fn sets_all(world: &World, operation: &Operation) -> bool {
    matches!(operation, Operation::Set { path, .. } if path == "tiles")
        && sets_rows(world, operation)
}

/// Whether `a` and `b` set one field of one entity.
pub(crate) fn same_field(a: &Operation, b: &Operation) -> bool {
    let field = |operation: &Operation| match operation {
        Operation::Set {
            entity,
            component,
            path,
            ..
        } => Some((*entity, component.clone(), path.clone())),
        _ => None,
    };
    field(a).is_some_and(|a| field(b) == Some(a))
}

/// Makes `operation`, which sets a tile map's rows, set `world`'s own rows with the tiles it
/// changes `from`. Where `world` holds `from` too, it stays as it is.
pub(crate) fn redraw(operation: &mut Operation, from: &Value, world: &World) {
    let Operation::Set {
        entity,
        component,
        path,
        value,
    } = operation
    else {
        return;
    };
    let entity = world.entity(*entity);
    let ours = entity.and_then(|entity| world.get_field(entity, component, path).ok());
    if let Some(ours) = ours.filter(|ours| ours != from)
        && let Some(redrawn) = redrawn(from, value, &ours)
    {
        *value = redrawn;
    }
}

/// `ours`, a map's rows or one of them, with the tiles that `to` changes `from`.
///
/// Tiles keep their places, and rows that `to` adds go below. What moves is [`spliced`]: the rows
/// where `to` has fewer, and the tiles of a row given alone where it has more or fewer.
pub(crate) fn redrawn(from: &Value, to: &Value, ours: &Value) -> Option<Value> {
    let none = Value::String(String::new());
    match (from, to, ours) {
        (Value::List(from), Value::List(to), Value::List(ours)) if to.len() < from.len() => {
            Some(Value::List(spliced(from, to, ours, &none)))
        }
        (Value::List(from), Value::List(to), Value::List(ours)) => {
            let mut rows = ours.clone();
            for (at, to) in to.iter().enumerate() {
                let from = from.get(at).unwrap_or(&none);
                let [from, to, ours] = [from, to, ours.get(at).unwrap_or(&none)].map(symbols);
                let row = Value::String(drawn_over(&from?, &to?, ours?).into_iter().collect());
                if at < rows.len() {
                    rows[at] = row;
                } else if row != none {
                    rows.resize(at, none.clone());
                    rows.push(row);
                }
            }
            Some(Value::List(rows))
        }
        _ => {
            let [from, to, ours] = [from, to, ours].map(symbols);
            let (from, to, ours) = (from?, to?, ours?);
            let row = if from.len() == to.len() {
                drawn_over(&from, &to, ours)
            } else {
                spliced(&from, &to, &ours, &' ')
            };
            Some(Value::String(row.into_iter().collect()))
        }
    }
}

/// A row's tiles, or `None` if `row` isn't one.
fn symbols(row: &Value) -> Option<Vec<char>> {
    match row {
        Value::String(row) => Some(row.chars().collect()),
        _ => None,
    }
}

/// `ours`, a row, with each tile where `to` differs from `from` as `to` has it. A place past a
/// row's end counts as a space.
fn drawn_over(from: &[char], to: &[char], mut ours: Vec<char>) -> Vec<char> {
    let tile = |row: &[char], column: usize| row.get(column).copied().unwrap_or(' ');
    for column in 0..from.len().max(to.len()) {
        let symbol = tile(to, column);
        if symbol == tile(from, column) || symbol == tile(&ours, column) {
            continue;
        }
        if column >= ours.len() {
            ours.resize(column + 1, ' ');
        }
        ours[column] = symbol;
    }
    ours
}

/// `ours` with what lies between the first and the last difference of `from` and `to` as `to` has
/// it, and what comes after moved along. `none` fills `ours` out to that place.
fn spliced<T: Clone + PartialEq>(from: &[T], to: &[T], ours: &[T], none: &T) -> Vec<T> {
    let alike = |(from, to): &(&T, &T)| from == to;
    let head = from.iter().zip(to).take_while(alike).count();
    let (from, to) = (&from[head..], &to[head..]);
    let ends = from.iter().rev().zip(to.iter().rev());
    let tail = ends.take_while(alike).count();
    let (taken, put) = (from.len() - tail, &to[..to.len() - tail]);
    let mut ours = ours.to_vec();
    if !put.is_empty() && ours.len() < head {
        ours.resize(head, none.clone());
    }
    let len = ours.len();
    ours.splice(head.min(len)..(head + taken).min(len), put.iter().cloned());
    ours
}
