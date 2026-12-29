//! Sets of a tile map's rows, which change only the tiles their author changed.
//!
//! The game may have changed others since the author read them, as [`carve`](TileMap::carve) does.

use crate::ecs::Operation;
use crate::reflect::Value;
#[cfg(feature = "dev")]
use crate::tile_gen::Generator;
#[cfg(feature = "dev")]
use crate::{Entity, EntityId, PrefabRoot, Sand, TerrainGen, TileGen};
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

/// Whether `operation`, which [`sets_rows`], sets them all, as a stroke of the editor's Paint does.
/// A row typed in the Inspector is set alone.
pub(super) fn all(operation: &Operation) -> bool {
    matches!(operation, Operation::Set { path, .. } if path == "tiles")
}

/// The entities whose maps `operations`, or their undo, need made: a generated map's tiles are
/// there only once a tick, a frame or [`make_maps`] fills it. So are a sand grid's cells, and a grid
/// counts as a map here.
#[cfg(feature = "dev")]
pub(crate) fn maps_of(world: &World, operations: &[Operation]) -> Vec<EntityId> {
    let maps = operations.iter().filter_map(|it| map_of(world, it));
    let mut maps: Vec<EntityId> = maps.collect();
    // One that isn't there yet may be a copy the operations make, of any map among what they copy.
    if maps.iter().any(|id| world.entity(*id).is_none()) {
        let copied = operations.iter().filter_map(|it| match it {
            Operation::Duplicate { entity, .. } => world.entity(*entity),
            _ => None,
        });
        let copied: Vec<Entity> = copied.collect();
        let among = |&map: &Entity| {
            let mut up = std::iter::successors(Some(map), |&at| world.parent(at).expect("alive"));
            up.any(|at| copied.contains(&at))
        };
        let all = world.query::<(Entity, &TileMap)>().map(|(map, _)| map);
        let grids = world.query::<(Entity, &Sand)>().map(|(grid, _)| grid);
        let sources = all.chain(grids).filter(among);
        maps.extend(sources.map(|it| world.id(it).expect("alive")));
    }
    maps
}

/// Fills the maps of the entities `maps` ([`tile_gen::fill`](crate::tile_gen::fill)), and shows
/// their grids ([`sand::show`](crate::sand::show)).
///
/// It's for a world that neither ticks nor draws, such as the scene as edited while a copy plays.
/// Its other maps stay unmade, because making one can take seconds.
#[cfg(feature = "dev")]
pub(crate) fn make_maps(world: &mut World, maps: &[EntityId]) {
    for &map in maps {
        if let Some(entity) = world.entity(map) {
            crate::tile_gen::fill_one(world, entity);
            crate::sand::show_one(world, entity);
        }
    }
}

/// Has the maps and grids that such a world has made take up what an edit or a prefab's file
/// changed, as a frame has a copy's. It makes no others.
#[cfg(feature = "dev")]
pub(crate) fn settle_maps(world: &mut World) {
    crate::tile_gen::settle(world);
    crate::sand::settle(world);
}

/// The maps with a generator and the grids with shapes of a world, found before a file changes it.
#[cfg(feature = "dev")]
pub(crate) struct Made {
    maps: Vec<Entity>,
    grids: Vec<Entity>,
}

#[cfg(feature = "dev")]
impl Made {
    pub(crate) fn of(world: &World) -> Self {
        let maps = world.query::<(Entity, &TileMap)>().map(|(map, _)| map);
        let grids = world.query::<(Entity, &Sand)>();
        let grids = grids.filter(|(_, sand)| !sand.shapes.is_empty());
        Self {
            maps: maps
                .filter(|&map| Generator::of(world, map).is_some())
                .collect(),
            grids: grids.map(|(grid, _)| grid).collect(),
        }
    }

    /// Whether what one of these had made outlasts, in `world`, its generator or shapes. It's then
    /// in no file.
    pub(crate) fn left_in(&self, world: &World) -> bool {
        self.maps.iter().any(|&map| map_left(world, map))
            || self.grids.iter().any(|&grid| grid_left(world, grid))
    }
}

/// Whether a map or grid of `world` holds what a generator or shapes made that have gone since.
#[cfg(feature = "dev")]
pub(crate) fn any_left(world: &World) -> bool {
    let mut maps = world.query::<(Entity, &TileMap)>();
    let mut grids = world.query::<(Entity, &Sand)>();
    maps.any(|(map, _)| map_left(world, map)) || grids.any(|(grid, _)| grid_left(world, grid))
}

#[cfg(feature = "dev")]
fn map_left(world: &World, entity: Entity) -> bool {
    let map = world.get::<TileMap>(entity);
    map.is_some_and(|map| !map.tiles.is_empty() && map.made_tiles != 0)
        && Generator::of(world, entity).is_none()
}

#[cfg(feature = "dev")]
fn grid_left(world: &World, entity: Entity) -> bool {
    let grid = world.get::<Sand>(entity);
    grid.is_some_and(|grid| grid.shapes.is_empty() && !grid.cells.is_empty() && grid.made != 0)
}

/// The entity whose map `operation` or its undo needs made, if any.
#[cfg(feature = "dev")]
fn map_of(world: &World, operation: &Operation) -> Option<EntityId> {
    let (entity, component, path) = match operation {
        Operation::Set {
            entity,
            component,
            path,
            ..
        }
        | Operation::Revert {
            entity,
            component,
            path,
        } => (entity, component, Some(&**path)),
        Operation::Add {
            entity, component, ..
        }
        | Operation::Remove { entity, component } => (entity, component, None),
        _ => return None,
    };
    // Another prefab may give or take away a generator.
    let links = Some(world.component_named(component)?) == world.component::<PrefabRoot>();
    (links || needs_map(world, component, path)).then_some(*entity)
}

/// Whether an edit of an entity needs its map made: of `component`'s field at `path`, or without a
/// path, one that adds or removes `component`.
///
/// It's one of the map's tiles, of anything of a grid, whose cells follow from the shapes it had,
/// or one that gives or takes away the map or its generator. Nothing makes a map once its generator
/// has gone.
#[cfg(feature = "dev")]
pub(crate) fn needs_map(world: &World, component: &str, path: Option<&str>) -> bool {
    let Some(component) = world.component_named(component).map(Some) else {
        return false;
    };
    let grid = component == world.component::<Sand>();
    let map = component == world.component::<TileMap>();
    grid || match path {
        Some(path) => map && (path.is_empty() || path.starts_with("tiles") || path == "made_tiles"),
        None => {
            map || component == world.component::<TileGen>()
                || component == world.component::<TerrainGen>()
        }
    }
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
