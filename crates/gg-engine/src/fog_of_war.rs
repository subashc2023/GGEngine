//! Fog of war: a tile map's tiles stay dark until a unit with sight comes near, and dim once it
//! leaves, as real-time strategy games' maps do.

use std::mem;

use gg_core::math::{DVec3, Mat4, Vec2, Vec3, Vec4};
use gg_renderer::{Draws, Sprite};

use crate::ecs::ComponentId;
use crate::interpolation::DrawnTransforms;
use crate::{Component, Entity, TileMap, Transform, World};

#[cfg(test)]
mod tests;

/// The character in [`FogOfWar::explored`] for a tile explored.
pub const EXPLORED: char = '#';

/// Fog over a [`TileMap`] on the same entity: its tiles are dark until a [`Sight`] sees them, and
/// dim once none does.
///
/// A tile is in one of three states:
///
/// | State | When | Drawn |
/// |---|---|---|
/// | Seen | A sight whose groups it `sees` is within its radius of the tile's middle | Clear |
/// | Explored | Seen at some tick, and not now | Under `remembered` |
/// | Hidden | Never seen | Under `hidden` |
///
/// - **The tick.** [`step_navigation`](crate::step_navigation) marks each tile its sights see in
///   `explored`, after agents move. So snapshots, hashes and peers carry what's been explored. A
///   scene may start with some explored.
/// - **Drawing.** Each frame finds what's seen where sights draw. The fog draws over the world, in
///   runs of tiles of one state, as squares with hard edges. Entities with [`HideInFog`] on a tile
///   that isn't seen don't draw.
/// - **Editing.** A stopped game draws no fog and hides nothing, so the editor shows the whole map.
/// - **Space.** Tiles are the map's, in its entity's space. A sight's radius is in world units, and
///   the map's scale across turns it into tiles.
///
/// Sights don't look round walls: a sight sees every tile within its radius.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct FogOfWar {
    /// A string per row of the map, top row first, a character per tile: [`EXPLORED`] for a tile
    /// explored, any other for one not. A missing row or character is a tile not explored.
    pub explored: Vec<String>,
    /// The [`Sight`] groups that see through the fog, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX)]
    pub sees: u32,
    /// Linear RGBA over tiles never seen: near black by default.
    #[reflect(color, default = HIDDEN)]
    pub hidden: Vec4,
    /// Linear RGBA over tiles explored and not seen now: half-dark by default.
    #[reflect(color, default = REMEMBERED)]
    pub remembered: Vec4,
}

/// [`FogOfWar::hidden`]'s default.
const HIDDEN: Vec4 = Vec4::new(0.01, 0.01, 0.02, 1.0);
/// [`FogOfWar::remembered`]'s default.
const REMEMBERED: Vec4 = Vec4::new(0.01, 0.01, 0.02, 0.55);

impl Default for FogOfWar {
    fn default() -> Self {
        Self {
            explored: Vec::new(),
            sees: u32::MAX,
            hidden: HIDDEN,
            remembered: REMEMBERED,
        }
    }
}

impl FogOfWar {
    /// Whether the tile at `column` of `row` is explored.
    pub fn is_explored(&self, column: u32, row: u32) -> bool {
        let row = self.explored.get(row as usize);
        row.and_then(|row| row.chars().nth(column as usize)) == Some(EXPLORED)
    }
}

/// What a unit sees through a [`FogOfWar`]: the tiles within `radius` of it.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Sight {
    /// How far it sees, in world units.
    #[reflect(min = 0.0, default = 5.0)]
    pub radius: f32,
    /// The groups it's in, a bit for each of 32: the first by default. A fog shows what the
    /// sights in the groups it [`sees`](FogOfWar::sees) see.
    #[reflect(default = 1)]
    pub groups: u32,
}

impl Default for Sight {
    fn default() -> Self {
        Self {
            radius: 5.0,
            groups: 1,
        }
    }
}

/// Hides an entity, and what it carries, while it's on a fogged tile that isn't seen, as a foe out
/// of sight is.
///
/// Only drawing hides it: it still ticks, collides and hashes. On no fogged map, it shows. A hidden
/// emitter's particles don't draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct HideInFog;

/// A tile's state: never seen.
const UNSEEN: u8 = 0;
/// A tile's state: explored, and not seen now.
const DIM: u8 = 1;
/// A tile's state: seen now.
const SEEN: u8 = 2;

/// Marks [`SEEN`] each tile of a `columns`-wide grid whose middle is within `radius` of `at`, all
/// in the map's space.
///
/// Plain `f32` arithmetic and comparisons, so every platform marks the same tiles.
fn mark(states: &mut [u8], columns: usize, at: Vec2, radius: f32) {
    if !(radius >= 0.0 && radius.is_finite() && at.is_finite()) || columns == 0 {
        return;
    }
    let rows = states.len() / columns;
    // Rows go down: row `r`'s middle is at y = -r - 0.5.
    let (low_x, high_x) = (at.x - radius - 0.5, at.x + radius - 0.5);
    let (low_row, high_row) = (-at.y - radius - 0.5, -at.y + radius - 0.5);
    let span = |low: f32, high: f32, count: usize| {
        let first = if low > 0.0 { low.ceil() } else { 0.0 };
        let last = if high < count as f32 - 1.0 {
            high.floor()
        } else {
            count as f32 - 1.0
        };
        (first <= last).then_some((first as usize, last as usize))
    };
    let (Some((first_column, last_column)), Some((first_row, last_row))) =
        (span(low_x, high_x, columns), span(low_row, high_row, rows))
    else {
        return;
    };
    let reach = radius * radius;
    for row in first_row..=last_row {
        let dy = TileMap::middle(0, row as u32).y - at.y;
        for column in first_column..=last_column {
            let dx = TileMap::middle(column as u32, 0).x - at.x;
            if dx * dx + dy * dy <= reach {
                states[row * columns + column] = SEEN;
            }
        }
    }
}

/// The map's size in tiles: its longest row's characters, and its rows.
fn size(map: &TileMap) -> (usize, usize) {
    let columns = map.tiles.iter().map(|row| row.chars().count()).max();
    (columns.unwrap_or(0), map.tiles.len())
}

/// Marks in each [`FogOfWar`]'s `explored` the tiles its sights see, where the tick leaves them.
///
/// A fog is written only when a tile is newly explored, so a fog no sight explores further stays
/// unmarked. It allocates nothing once its buffers and the fog's rows have grown.
pub(crate) fn explore(world: &mut World) {
    if world.query::<&FogOfWar>().next().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    let mut exploring =
        (world.resource_mut::<Exploring>()).map_or_else(Exploring::default, mem::take);
    exploring.explore(world);
    match world.resource_mut::<Exploring>() {
        Some(kept) => *kept = exploring,
        None => drop(world.insert_resource(exploring)),
    }
}

/// Workspaces for [`explore`], which a copy makes anew, so it allocates nothing once grown.
#[derive(Default)]
struct Exploring {
    /// Each sight: where it is in the world, its radius and its groups.
    sights: Vec<(DVec3, f32, u32)>,
    /// The fogs' entities.
    fogs: Vec<Entity>,
    /// A fog's tiles, row by row.
    states: Vec<u8>,
}

impl Clone for Exploring {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Exploring {
    fn explore(&mut self, world: &mut World) {
        let Self {
            sights,
            fogs,
            states,
        } = self;
        sights.clear();
        for (entity, sight) in world.query::<(Entity, &Sight)>() {
            let at = world
                .global_transform(entity)
                .expect("alive")
                .matrix
                .translation;
            sights.push((at, sight.radius, sight.groups));
        }
        fogs.clear();
        fogs.extend(
            world
                .query::<(Entity, &FogOfWar, &TileMap)>()
                .map(|(entity, ..)| entity),
        );
        for &entity in fogs.iter() {
            let placed = world.global_transform(entity).expect("alive").matrix;
            let (fog, map) = (world.get::<FogOfWar>(entity), world.get::<TileMap>(entity));
            let (fog, map) = (fog.expect("queried"), map.expect("queried"));
            let (columns, rows) = size(map);
            states.clear();
            states.resize(columns * rows, UNSEEN);
            let (inverse, scale) = (placed.inverse(), placed.matrix3.x_axis.length());
            for &(at, radius, groups) in sights.iter() {
                if groups & fog.sees != 0 {
                    let local = inverse.transform_point3(at).truncate().as_vec2();
                    mark(states, columns, local, (f64::from(radius) / scale) as f32);
                }
            }
            // Whether a row has a tile seen that isn't explored yet.
            let new = |row: usize| {
                let seen = &states[row * columns..(row + 1) * columns];
                let mut chars = fog.explored.get(row).map_or("", String::as_str).chars();
                seen.iter()
                    .any(|&state| chars.next() != Some(EXPLORED) && state == SEEN)
            };
            if !(0..rows).any(new) {
                continue;
            }
            let fog = world.get_mut::<FogOfWar>(entity).expect("queried");
            write(fog, states, columns, rows);
        }
    }
}

/// Writes each tile `states` marks seen into `fog`'s `explored`, `columns` wide and `rows` down.
///
/// A row that's the wrong length or has other than ASCII is written again whole, keeping what it
/// marked explored. Others change in place.
fn write(fog: &mut FogOfWar, states: &[u8], columns: usize, rows: usize) {
    if fog.explored.len() < rows {
        fog.explored.resize(rows, String::new());
    }
    for (row, text) in fog.explored.iter_mut().take(rows).enumerate() {
        let seen = &states[row * columns..(row + 1) * columns];
        if text.len() != columns || !text.is_ascii() {
            let mut chars = text.chars();
            let kept: String = (0..columns)
                .map(|_| match chars.next() {
                    Some(EXPLORED) => EXPLORED,
                    _ => ' ',
                })
                .collect();
            *text = kept;
        }
        for (column, &state) in seen.iter().enumerate() {
            if state == SEEN && text.as_bytes()[column] != EXPLORED as u8 {
                // ASCII for ASCII, so the string keeps its length and allocates nothing.
                text.replace_range(column..=column, "#");
            }
        }
    }
}

/// What each frame finds of the fogs: each fogged map's tiles' states where sights draw, and which
/// entities [`HideInFog`] hides.
///
/// It's kept between frames, so finding allocates nothing once it has room.
#[derive(Default)]
pub(crate) struct Fogs {
    /// Whether fog draws and hides: not while the game is stopped.
    pub(crate) shown: bool,
    /// Each fogged map this frame.
    pub(crate) maps: Vec<Fogged>,
    /// The maps' tiles' states, each map's from its `start`.
    pub(crate) states: Vec<u8>,
    /// Each sight where it draws, from the frame's origin: its place, radius and groups.
    sights: Vec<(Vec3, f32, u32)>,
    /// By slot: the entity hidden there, [`Entity::DEAD`] for none.
    by_slot: Vec<Entity>,
    /// The slots hidden this frame, unset at the next.
    set: Vec<u32>,
    stack: Vec<Entity>,
}

/// A fogged map as a frame draws it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fogged {
    /// Its entity's ID, which its fog's draws carry.
    pub(crate) id: u64,
    /// Where it draws, from the frame's origin, and back.
    pub(crate) matrix: Mat4,
    inverse: Mat4,
    pub(crate) columns: usize,
    pub(crate) rows: usize,
    /// Where its states start in [`Fogs::states`].
    pub(crate) start: usize,
    pub(crate) hidden: Vec4,
    pub(crate) remembered: Vec4,
}

impl Fogs {
    /// Finds each fogged map's tiles' states where `drawn_transforms` draws the sights, and the
    /// entities hidden.
    pub(crate) fn find(&mut self, drawn_transforms: &DrawnTransforms<'_>) {
        self.reset();
        let world = drawn_transforms.world();
        let Some(fog) = world.component::<FogOfWar>().filter(|_| self.shown) else {
            return;
        };
        let (transform, map, sight) = (
            world.component::<Transform>(),
            world.component::<TileMap>(),
            world.component::<Sight>(),
        );
        let (Some(transform), Some(map)) = (transform, map) else {
            return;
        };
        for (table, rows) in world.tables().iter().enumerate() {
            let (Some(sights), true) = (
                sight.and_then(|id| rows.column::<Sight>(id)),
                rows.has(transform),
            ) else {
                continue;
            };
            for (row, sight) in sights.iter().enumerate() {
                let at = drawn_transforms.matrix(table, row).w_axis.truncate();
                self.sights.push((at, sight.radius, sight.groups));
            }
        }
        for (table, rows) in world.tables().iter().enumerate() {
            let (Some(fogs), Some(maps), true) = (
                rows.column::<FogOfWar>(fog),
                rows.column::<TileMap>(map),
                rows.has(transform),
            ) else {
                continue;
            };
            for (row, ((fog, map), &entity)) in
                fogs.iter().zip(maps).zip(rows.entities()).enumerate()
            {
                let matrix = drawn_transforms.matrix(table, row);
                let (columns, rows) = size(map);
                let start = self.states.len();
                self.states.extend((0..rows).flat_map(|row| {
                    let mut chars = fog.explored.get(row).map(|text| text.chars());
                    (0..columns).map(move |_| match chars.as_mut().and_then(Iterator::next) {
                        Some(EXPLORED) => DIM,
                        _ => UNSEEN,
                    })
                }));
                let (inverse, scale) = (matrix.inverse(), matrix.x_axis.truncate().length());
                for &(at, radius, groups) in &self.sights {
                    if groups & fog.sees != 0 {
                        let local = inverse.transform_point3(at).truncate();
                        mark(&mut self.states[start..], columns, local, radius / scale);
                    }
                }
                let id = world.id(entity).expect("alive").get();
                self.maps.push(Fogged {
                    id,
                    matrix,
                    inverse,
                    columns,
                    rows,
                    start,
                    hidden: fog.hidden,
                    remembered: fog.remembered,
                });
            }
        }
        if let Some(hide) = world.component::<HideInFog>() {
            self.hide(drawn_transforms, hide, transform);
        }
    }

    /// Forgets the last frame's fog and hidden entities.
    pub(crate) fn reset(&mut self) {
        for &slot in &self.set {
            self.by_slot[slot as usize] = Entity::DEAD;
        }
        self.set.clear();
        self.maps.clear();
        self.states.clear();
        self.sights.clear();
    }

    /// Hides each [`HideInFog`] entity on a fogged tile that isn't seen, and what it carries.
    fn hide(
        &mut self,
        drawn_transforms: &DrawnTransforms<'_>,
        hide: ComponentId,
        transform: ComponentId,
    ) {
        let world = drawn_transforms.world();
        for (table, rows) in world.tables().iter().enumerate() {
            if !rows.has(hide) || !rows.has(transform) {
                continue;
            }
            for (row, &entity) in rows.entities().iter().enumerate() {
                let at = drawn_transforms.matrix(table, row).w_axis.truncate();
                if !self.seen(at) {
                    self.spread(world, entity);
                }
            }
        }
    }

    /// Whether `at`, from the frame's origin, shows through the fog: on a fogged map's tile that's
    /// seen, or on none.
    pub(crate) fn seen(&self, at: Vec3) -> bool {
        let mut on = false;
        for fogged in &self.maps {
            let local = fogged.inverse.transform_point3(at).truncate();
            let Some(tile) = TileMap::tile_at(local) else {
                continue;
            };
            let (column, row) = (tile.x as usize, tile.y as usize);
            if column >= fogged.columns || row >= fogged.rows {
                continue;
            }
            if self.states[fogged.start + row * fogged.columns + column] == SEEN {
                return true;
            }
            on = true;
        }
        !on
    }

    /// Hides `entity` and what it carries.
    fn spread(&mut self, world: &World, entity: Entity) {
        self.stack.clear();
        self.stack.push(entity);
        while let Some(entity) = self.stack.pop() {
            let slot = entity.slot();
            if self.by_slot.len() <= slot {
                self.by_slot.resize(slot + 1, Entity::DEAD);
            }
            self.by_slot[slot] = entity;
            self.set.push(slot as u32);
            self.stack
                .extend(world.children(entity).into_iter().flatten());
        }
    }

    /// Whether `entity` is hidden this frame.
    pub(crate) fn hides(&self, entity: Entity) -> bool {
        self.by_slot.get(entity.slot()) == Some(&entity)
    }

    /// Whether any entity is hidden this frame.
    pub(crate) fn any_hidden(&self) -> bool {
        !self.set.is_empty()
    }

    /// Gives `each` each fogged map's fog as runs of tiles of one state along each row: the map,
    /// the run's sprite's placing in the map's space, and the sprite.
    pub(crate) fn draw(&self, mut each: impl FnMut(&Fogged, Mat4, Sprite)) {
        for fogged in &self.maps {
            for row in 0..fogged.rows {
                let states = &self.states[fogged.start + row * fogged.columns..][..fogged.columns];
                let mut from = 0;
                while from < states.len() {
                    let state = states[from];
                    let mut to = from + 1;
                    while to < states.len() && states[to] == state {
                        to += 1;
                    }
                    let color = match state {
                        UNSEEN => fogged.hidden,
                        DIM => fogged.remembered,
                        _ => Vec4::ZERO,
                    };
                    if color.w > 0.0 {
                        let width = (to - from) as f32;
                        let middle = Vec3::new(from as f32 + width / 2.0, -(row as f32) - 0.5, 0.0);
                        let run = Mat4::from_translation(middle)
                            * Mat4::from_scale(Vec3::new(width, 1.0, 1.0));
                        let sprite = Sprite {
                            color,
                            ..Sprite::default()
                        };
                        each(fogged, run, sprite);
                    }
                    from = to;
                }
            }
        }
    }

    /// Draws the fog over the world, into `draws`. Each run carries its map's ID, so a pick on the
    /// fog finds the map.
    pub(crate) fn draw_world(&self, draws: &mut Draws) {
        self.draw(|fogged, run, sprite| {
            let fog = (fogged.matrix * run, sprite, fogged.id);
            draws.extend_sprites(std::iter::once(fog));
        });
    }
}
