//! Drawing between ticks.
//!
//! A copy holds where entities were as the latest tick started. Each frame draws them part of the
//! way from there to where the tick left them. What each table row draws from is found from the
//! copy once per frame that ticked. While no row left a table, the table's copy takes again only
//! rows whose transforms or parents changed, and the rows that joined.
//!
//! So an entity despawned in a tick vanishes up to a tick before it reaches where it stopped. An
//! Inspector set glides there over a tick, like a drag.

use std::iter;

use gg_core::math::{DVec3, Mat4, Quat, Vec3};

use crate::ecs::{ComponentId, marked_since};
use crate::placed::Placements;
use crate::transform::from_origin;
use crate::{Entity, EntityId, Parent, Transform, World, WorldInternal};

/// For a slot no row copied.
const NONE: (u32, u32) = (u32::MAX, u32::MAX);

/// What a table's rows draw from.
#[derive(Clone, Copy)]
enum Rows {
    /// Nothing: no transforms.
    None,
    /// The table's copy.
    ///
    /// Its rows are the entities copied, with the parents copied. Each reset row's copy is its
    /// transform.
    Copied,
    /// What was found for each row, in `from` starting here.
    Found(u32),
}

/// A table's rows as the latest tick started, and whether the table had transforms then.
///
/// The rows are entities, transforms, and parents ([`Entity::DEAD`] for a root's).
#[derive(Default)]
struct Copy {
    transformed: bool,
    /// The table's count of rows that left ([`Table::removals`](crate::ecs::Table)), when copied.
    removals: u64,
    entities: Vec<Entity>,
    transforms: Vec<Transform>,
    parents: Vec<Entity>,
}

impl Copy {
    fn clear(&mut self) {
        self.transformed = false;
        self.removals = 0;
        self.entities.clear();
        self.transforms.clear();
        self.parents.clear();
    }
}

/// Where the world's entities were as its latest tick started, and what each table row draws from.
///
/// It is kept from tick to tick. Once grown, it allocates nothing while the world's tables keep
/// their sizes.
#[derive(Default)]
pub struct Past {
    /// The world copied: its serial, its change tick when copied, and its interpolation resets.
    ///
    /// Changes after the change tick are copied again. The resets count is how many the world had
    /// made. `None` before the first copy.
    copied: Option<(u64, u64, u64)>,
    /// Each table's rows copied, by table index.
    tables: Vec<Copy>,
    /// Each slot's table and row in the copy, or [`NONE`].
    ///
    /// It is made only for a tick that moved a copied row: a despawn or a table change. The map
    /// lets a moved row still draw on from where it was. A tick that only spawns makes none,
    /// because a slot that lived since the copy wasn't copied.
    slots: Vec<(u32, u32)>,
    /// Whether what rows draw from has been found since the copy was taken.
    resolved: bool,
    starts: Vec<Rows>,
    /// What each row of the tables not drawing from the copy draws from, table by table.
    from: Vec<Transform>,
    /// The world serial and version `from` was found for.
    ///
    /// `None` while there's nothing to draw on from: before the first tick, and after a world was
    /// restored or replaced in a tick.
    found: Option<(u64, u64)>,
    /// Transforms rows draw as instead, by table and row, sorted: see [`instead`](Self::instead).
    instead: Vec<(u32, u32, Transform)>,
}

impl Past {
    /// Copies where `world`'s entities are, as a tick starts.
    ///
    /// It copies every table with transforms, drawn or not, because a drawn child's ancestors can
    /// be in any table. A table that no row left since its copy copies only the rows whose
    /// transforms or parents changed, and the rows that joined. Another table copies whole columns.
    /// Then it moves the world's change tick on, so what the tick changes is marked as changed
    /// since the copy.
    pub fn capture(&mut self, world: &mut World) {
        let _zone = gg_core::zone!();
        let since = match self.copied {
            Some((serial, tick, _)) if serial == world.serial() => Some(tick),
            _ => None,
        };
        self.copied = Some((world.serial(), world.change_tick(), world.resets()));
        self.resolved = false;
        let (transform, parent) = (world.component::<Transform>(), world.component::<Parent>());
        self.tables.resize_with(world.tables().len(), Copy::default);
        for (table, copy) in world.tables().iter().zip(&mut self.tables) {
            let Some(transform) = transform.filter(|&id| table.has(id)) else {
                copy.clear();
                continue;
            };
            let transforms = table
                .column::<Transform>(transform)
                .expect("it has transforms");
            let parents = parent.and_then(|id| table.column::<Parent>(id));
            let entities = table.entities();
            // The copy's rows are still the table's first rows while none left, because a row that
            // leaves moves the last into its place. A rewind can put other rows there with the
            // same count of rows that left, and it marks every row as joined.
            let kept = since.filter(|&tick| {
                copy.transformed
                    && copy.removals == table.removals()
                    && copy.entities.len() <= entities.len()
                    && !table.joined().all_since(tick)
            });
            if let Some(tick) = kept {
                let old = copy.entities.len();
                debug_assert_eq!(copy.entities[..], entities[..old]);
                // A column a query changed whole is copied whole; else only its changed rows.
                let moved = table.changed(transform).expect("it has transforms");
                if moved.all_since(tick) {
                    copy.transforms.copy_from_slice(&transforms[..old]);
                } else if moved.since(tick) {
                    for row in marked_since(&[moved], old, tick) {
                        copy.transforms[row] = transforms[row];
                    }
                }
                let parented = parent.and_then(|id| table.changed(id));
                if let (Some(parents), Some(marks)) = (parents, parented)
                    && marks.since(tick)
                {
                    for row in marked_since(&[marks], old, tick) {
                        copy.parents[row] = parents[row].0;
                    }
                }
                // The rows that joined since, after the copy's.
                copy.entities.extend_from_slice(&entities[old..]);
                copy.transforms.extend_from_slice(&transforms[old..]);
                match parents {
                    Some(parents) => (copy.parents).extend(parents[old..].iter().map(|p| p.0)),
                    None => {
                        (copy.parents).extend(iter::repeat_n(Entity::DEAD, entities.len() - old))
                    }
                }
                continue;
            }
            copy.clear();
            copy.transformed = true;
            copy.removals = table.removals();
            copy.entities.extend_from_slice(entities);
            copy.transforms.extend_from_slice(transforms);
            match parents {
                Some(parents) => copy.parents.extend(parents.iter().map(|parent| parent.0)),
                None => (copy.parents).extend(iter::repeat_n(Entity::DEAD, entities.len())),
            }
        }
        world.advance();
    }

    /// Moves `world`'s change tick on as a tick starts, copying nothing, like [`capture`] does.
    ///
    /// It's for a run whose frames draw only whole ticks, at alpha 1. Those never draw from the
    /// copy, so they draw as if no tick had been copied.
    ///
    /// [`capture`]: Self::capture
    pub fn pass(&mut self, world: &mut World) {
        self.copied = None;
        self.resolved = false;
        world.advance();
    }

    /// Finds what each row of `world`'s tables draws from, once per tick copied.
    ///
    /// A row draws from where its entity was as the tick started, unless the entity jumped. A
    /// jumped entity's own transform draws from where it is, though its ancestors still carry it on
    /// their way. An entity jumped if:
    ///
    /// - it wasn't copied: spawned in the tick, given its transform there, or put back by an
    ///   undone delete;
    /// - its slot holds another entity than was copied;
    /// - its parent changed;
    /// - it was reset.
    ///
    /// A world restored or replaced in the tick draws all of it where it is. Some tables have no
    /// rows joined or left and no parent changes since their copy: most tables, at most ticks.
    /// Such a table draws from its copy, and the copy takes the transform of each changed row that
    /// was reset. Other tables' rows are found one by one.
    pub fn resolve(&mut self, world: &World) {
        if self.resolved {
            return;
        }
        let _zone = gg_core::zone!();
        let Self {
            copied,
            tables,
            slots,
            resolved,
            starts,
            from,
            found,
            instead: _,
        } = self;
        *resolved = true;
        *found = None;
        starts.clear();
        from.clear();
        let Some((serial, tick, resets)) = *copied else {
            return;
        };
        let Some(transform) = world.component::<Transform>() else {
            return;
        };
        if serial != world.serial() {
            return;
        }
        let parent = world.component::<Parent>();
        let reset = world.resets() != resets;
        // Whether a slot that lived since the copy tells that its entity wasn't copied. Not after
        // a rewind, which marks every slot as lived: an entity copied may then be at another row,
        // which only the map tells. A rewind marks every row as joined too, like an undone delete.
        let lives_told = !(world.tables().iter()).any(|table| table.joined().all_since(tick));
        let mut mapped = false;
        for (index, table) in world.tables().iter().enumerate() {
            let Some(transforms) = table.column::<Transform>(transform) else {
                starts.push(Rows::None);
                continue;
            };
            let parents = parent.and_then(|id| table.column::<Parent>(id));
            let parented = parent.and_then(|id| table.changed(id));
            let entities = table.entities();
            let copy = tables.get_mut(index).filter(|copy| copy.transformed);
            if let Some(copy) = copy
                && copy.entities.len() == entities.len()
                && !table.joined().since(tick)
                && parented.is_none_or(|marks| !marks.since(tick))
            {
                let marks = table.changed(transform).expect("it has transforms");
                if reset && marks.since(tick) {
                    for row in marked_since(&[marks], entities.len(), tick) {
                        if world.reset_since(entities[row], resets) {
                            copy.transforms[row] = transforms[row];
                        }
                    }
                }
                starts.push(Rows::Copied);
                continue;
            }
            starts.push(Rows::Found(
                u32::try_from(from.len()).expect("fewer than 2^32 rows"),
            ));
            for (row, (&entity, now)) in entities.iter().zip(transforms).enumerate() {
                // The same row of its table's copy. Else the row its slot was copied in, if that
                // row held this entity.
                let same = (tables.get(index))
                    .filter(|copy| copy.entities.get(row) == Some(&entity))
                    .map(|_| (index, row));
                let at = same.or_else(|| {
                    // An entity that spawned since the copy wasn't copied. So a tick that only
                    // spawns makes no map.
                    if lives_told && world.slot_lived_since(entity.slot(), tick) {
                        return None;
                    }
                    if !mapped {
                        map(tables, slots);
                        mapped = true;
                    }
                    let &(table, row) = slots.get(entity.slot())?;
                    let (table, row) = (table as usize, row as usize);
                    let copied = tables.get(table)?.entities.get(row)?;
                    (*copied == entity).then_some((table, row))
                });
                let parent = parents.map_or(Entity::DEAD, |parents| parents[row].0);
                let was = at.filter(|&(table, row)| {
                    tables[table].parents[row] == parent && !world.reset_since(entity, resets)
                });
                from.push(was.map_or(*now, |(table, row)| tables[table].transforms[row]));
            }
        }
        *found = Some(world.version());
    }

    /// Has frames of `world` as it is draw each entity of `transforms` (by ID) as its transform
    /// says.
    ///
    /// The transforms hold until others are given. A client draws other players' entities this way,
    /// where the server's states had them.
    pub fn instead(&mut self, world: &World, transforms: &[(EntityId, Transform)]) {
        self.instead.clear();
        for &(id, transform) in transforms {
            if let Some((table, row)) = world.entity(id).and_then(|entity| world.table_row(entity))
            {
                self.instead.push((table, row, transform));
            }
        }
        self.instead
            .sort_unstable_by_key(|&(table, row, _)| (table, row));
    }

    /// The transforms table `table`'s rows draw as instead, with table and row, by row.
    pub fn instead_of(&self, table: usize) -> &[(u32, u32, Transform)] {
        let table = u32::try_from(table).expect("fewer than 2^32 tables");
        let start = self.instead.partition_point(|&(of, ..)| of < table);
        let end = self.instead.partition_point(|&(of, ..)| of <= table);
        &self.instead[start..end]
    }

    /// The world's change tick when the latest copy was taken, which tells copies apart. `None`
    /// before the first.
    pub fn copied_at(&self) -> Option<u64> {
        self.copied.map(|(_, tick, _)| tick)
    }

    /// What table `table`'s rows draw from, from its first row.
    ///
    /// `None` unless the rows draw between ticks and what they draw from was found for the world as
    /// it is.
    pub fn from(&self, world: &World, table: usize) -> Option<&[Transform]> {
        if self.found != Some(world.version()) {
            return None;
        }
        match *self.starts.get(table)? {
            Rows::None => None,
            Rows::Copied => Some(&self.tables[table].transforms),
            Rows::Found(start) => Some(&self.from[start as usize..]),
        }
    }
}

/// Fills `slots` with the table and row of `tables`' copy that each slot's entity was copied in.
fn map(tables: &[Copy], slots: &mut Vec<(u32, u32)>) {
    slots.clear();
    for (index, copy) in (0..).zip(tables) {
        for (row, entity) in (0..).zip(&copy.entities) {
            let slot = entity.slot();
            if slots.len() <= slot {
                slots.resize(slot + 1, NONE);
            }
            slots[slot] = (index, row);
        }
    }
}

/// Whether an entity whose transform was `was` as a tick started, and is `now`, can draw between
/// them: `was` is finite and no scale changed sign.
fn continuous(was: &Transform, now: &Transform) -> bool {
    let finite = was.translation.is_finite() && was.rotation.is_finite() && was.scale.is_finite();
    finite && was.scale.is_negative_bitmask() == now.scale.is_negative_bitmask()
}

/// The transform `alpha` (0 to 1) of the way from `from` to `to`.
///
/// - Returns `to` if `from` isn't finite or a scale changed sign, because a mirrored sprite would
///   shrink to nothing on its way.
/// - What's equal in both comes out as `to` has it, bit for bit. So what didn't move draws as it
///   would without interpolating.
/// - Rotation takes the shorter way round, normalized. That is near enough to a slerp for a
///   tick's angle.
/// - Translation goes in `f64`, so an entity far from the origin moves as smoothly as one at it.
pub fn between(from: &Transform, to: &Transform, alpha: f32) -> Transform {
    if !continuous(from, to) {
        return *to;
    }
    let blend = |from: Vec3, to: Vec3| Vec3::select(from.cmpeq(to), to, from.lerp(to, alpha));
    let (from_at, to_at) = (from.translation, to.translation);
    let moved = from_at.lerp(to_at, f64::from(alpha));
    let translation = DVec3::select(from_at.cmpeq(to_at), to_at, moved);
    let rotation = if from.rotation == to.rotation {
        to.rotation
    } else {
        from.rotation.lerp(to.rotation, alpha)
    };
    Transform {
        translation,
        rotation,
        scale: blend(from.scale, to.scale),
    }
}

/// Where entities draw this frame.
///
/// - Between ticks, each entity is `alpha` of the way from what `past` has it draw from to where
///   the latest tick left it. Or it is as `past` has it draw instead ([`Past::instead`]).
/// - Children are where their ancestors carry them, as `placed` has them once `placed` has placed
///   the world and drawn the frame.
/// - Matrices are from `origin`, the frame's origin.
pub struct DrawnTransforms<'a> {
    pub world: &'a World,
    pub past: &'a Past,
    pub placed: &'a Placements,
    pub alpha: f32,
    pub origin: DVec3,
    pub transform: ComponentId,
}

impl<'a> DrawnTransforms<'a> {
    /// `None` for a world without transforms, because nothing in it draws.
    pub fn new(
        world: &'a World,
        past: &'a Past,
        placed: &'a Placements,
        alpha: f32,
        origin: DVec3,
    ) -> Option<Self> {
        Some(Self {
            world,
            past,
            placed,
            alpha,
            origin,
            transform: world.component::<Transform>()?,
        })
    }

    /// What table `table`'s rows draw from, between ticks.
    ///
    /// `None` at alpha 1, where every row draws as the latest tick left it.
    pub fn from(&self, table: usize) -> Option<&'a [Transform]> {
        (self.alpha < 1.0)
            .then(|| self.past.from(self.world, table))
            .flatten()
    }

    /// The transform that root row `row` of `table` draws as.
    ///
    /// `local` is the row's transform as the latest tick left it. The transform is what the past
    /// has the row draw instead, else a transform on its way from what it draws from. `None` where
    /// the row draws as the tick left it.
    pub(crate) fn drawn(&self, table: usize, row: usize, local: &Transform) -> Option<Transform> {
        let instead = self.past.instead_of(table);
        if !instead.is_empty()
            && let Ok(at) = instead.binary_search_by_key(&(row as u32), |&(_, of, _)| of)
        {
            return Some(instead[at].2);
        }
        let from = self.from(table)?;
        Some(between(&from[row], local, self.alpha))
    }

    pub(crate) fn placed(&self, table: usize, row: usize) -> crate::placed::Place {
        let entity = self.world.tables()[table].entities()[row];
        (self.placed.drawn(self.world, entity)).expect("a child is placed")
    }

    /// Row `row` of `table`: its transform as the tick left it, its transform as drawn between
    /// ticks, and its parent if any. The table has transforms.
    pub(crate) fn row(
        &self,
        table: usize,
        row: usize,
    ) -> (&'a Transform, Option<Transform>, Option<&'a Parent>) {
        let rows = &self.world.tables()[table];
        let transforms = rows.column::<Transform>(self.transform);
        let local = &transforms.expect("it has transforms")[row];
        let drawn = self.drawn(table, row, local);
        let parent = self.world.component::<Parent>();
        let parents = parent.and_then(|id| rows.column::<Parent>(id));
        (local, drawn, parents.map(|parents| &parents[row]))
    }

    /// The matrix that row `row` of `table` draws by this frame, bit for bit as drawing
    /// (`draw_world`) draws it.
    ///
    /// The table has transforms. The matrix is the row's transform as drawn between ticks,
    /// carried by its ancestors.
    pub fn matrix(&self, table: usize, row: usize) -> Mat4 {
        let (local, drawn, parent) = self.row(table, row);
        match parent {
            None => drawn.unwrap_or(*local).matrix_from(self.origin),
            Some(_) => from_origin(self.placed(table, row).matrix, self.origin),
        }
    }

    /// The origin [`matrix`](Self::matrix) is from.
    pub fn origin(&self) -> DVec3 {
        self.origin
    }

    /// How far the frame is from the tick before the latest to the latest: 1 at the latest.
    pub fn alpha(&self) -> f32 {
        self.alpha
    }

    /// The world drawn.
    pub fn world(&self) -> &'a World {
        self.world
    }

    /// Where row `row` of `table` draws this frame, for a viewpoint to see from.
    ///
    /// The table has transforms. Position is where a sprite of the row's transform draws, bit for
    /// bit. Rotation is the row's own, turned by each ancestor's in turn, ignoring scales. So a
    /// mirrored ancestor mirrors where the row is, but not which way it faces.
    pub fn position_rotation(&self, table: usize, row: usize) -> (DVec3, Quat) {
        let (local, drawn, parent) = self.row(table, row);
        if parent.is_none() {
            let drawn = drawn.unwrap_or(*local);
            return (drawn.translation, drawn.rotation);
        }
        self.placed(table, row).position_rotation()
    }
}

/// What a past holds, for tests of what it takes.
#[cfg(any(test, feature = "testing"))]
impl Past {
    /// Where each of its lists is and its room.
    pub fn held(&self) -> Vec<(usize, usize)> {
        let Past {
            copied: _,
            tables,
            slots,
            resolved: _,
            starts,
            from,
            found: _,
            instead: _,
        } = self;
        let mut held = vec![
            (tables.as_ptr().addr(), tables.capacity()),
            (slots.as_ptr().addr(), slots.capacity()),
            (starts.as_ptr().addr(), starts.capacity()),
            (from.as_ptr().addr(), from.capacity()),
        ];
        for copy in tables {
            held.push((copy.entities.as_ptr().addr(), copy.entities.capacity()));
            held.push((copy.transforms.as_ptr().addr(), copy.transforms.capacity()));
            held.push((copy.parents.as_ptr().addr(), copy.parents.capacity()));
        }
        held
    }

    /// Empties its map of slots, keeping its memory.
    pub fn clear_slots(&mut self) {
        self.slots.clear();
    }

    /// Whether it has mapped slots since the copy.
    pub fn has_slots(&self) -> bool {
        !self.slots.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Name;

    fn at(x: f64) -> Transform {
        Transform {
            translation: DVec3::new(x, 0.0, 0.0),
            ..Transform::IDENTITY
        }
    }

    fn move_to(world: &mut World, entity: Entity, x: f64) {
        let transform = world.get_mut::<Transform>(entity).expect("it has one");
        transform.translation.x = x;
    }

    /// The `x` that `entity`'s row draws from.
    fn from_x(past: &Past, world: &World, entity: Entity) -> f64 {
        let (table, row) = world.table_row(entity).expect("it lives");
        let from = past.from(world, table as usize).expect("its rows draw");
        from[row as usize].translation.x
    }

    /// A table that only grew keeps its copy's rows. The next copy takes its changed rows again,
    /// and the rows that joined.
    #[test]
    fn a_table_that_only_grew_copies_its_changed_rows_and_its_new_ones() {
        let mut world = World::default();
        let [a, b] = [0.0, 1.0].map(|x| world.spawn(at(x)));
        let mut past = Past::default();
        past.capture(&mut world);
        move_to(&mut world, a, 3.0);
        let c = world.spawn(at(5.0));
        past.capture(&mut world);
        for (entity, x) in [(a, 4.0), (b, 2.0), (c, 6.0)] {
            move_to(&mut world, entity, x);
        }
        past.resolve(&world);
        let from = [a, b, c].map(|entity| from_x(&past, &world, entity));
        assert_eq!(from, [3.0, 1.0, 5.0]);
    }

    /// A tick that only spawns maps no slots: the entity spawned draws where it is, and the rows
    /// copied draw from where they were.
    #[test]
    fn a_tick_that_only_spawns_maps_no_slots() {
        let mut world = World::default();
        let a = world.spawn(at(0.0));
        let mut past = Past::default();
        past.capture(&mut world);
        move_to(&mut world, a, 4.0);
        let b = world.spawn(at(5.0));
        past.resolve(&world);
        assert!(!past.has_slots());
        let from = [a, b].map(|entity| from_x(&past, &world, entity));
        assert_eq!(from, [0.0, 5.0]);
    }

    /// A rewind's ticks can take out another row than the ticks it undoes, then add one. The table
    /// then counts as many rows left as its copy did, with other entities in the copy's rows. So
    /// the next copy takes the table whole.
    #[test]
    fn a_copy_after_a_rewind_takes_the_rows_its_ticks_left() {
        let mut world = World::default();
        let [a, b, c] = [0.0, 1.0, 2.0].map(|x| world.spawn(at(x)));
        let snapshot = world.clone();
        world.advance();
        world.despawn(c).expect("it lives");
        let mut past = Past::default();
        past.capture(&mut world);
        world.rewind(&snapshot);
        world.despawn(a).expect("it lives");
        let d = world.spawn(at(3.0));
        past.capture(&mut world);
        for entity in [b, c, d] {
            move_to(&mut world, entity, 9.0);
        }
        past.resolve(&world);
        let from = [b, c, d].map(|entity| from_x(&past, &world, entity));
        assert_eq!(from, [1.0, 2.0, 3.0]);
    }

    /// Types forgotten take their tables with them, and a table after takes the index of one gone.
    /// It can count as many rows left as that one's copy did. The world's serial moves on with the
    /// tables, so the next copy takes every table whole.
    #[test]
    fn a_copy_after_types_were_forgotten_takes_every_table_whole() {
        let mut world = World::default();
        let a = world.spawn(at(0.0));
        world.spawn(Name("registered before the count".into()));
        let types = world.component_types().len();
        world.declare("Spin", "", Vec::new()).expect("declared");
        let b = world.spawn(at(1.0));
        world.add_default(b, "Spin").expect("it has none");
        let [c, d] = [2.0, 3.0].map(|x| world.spawn((at(x), Name("named".into()))));
        let mut past = Past::default();
        past.capture(&mut world);
        let spun = world.table_row(b).map(|(table, _)| table);
        world.forget_types(types);
        assert_eq!(world.table_row(c).map(|(table, _)| table), spun);
        past.capture(&mut world);
        for entity in [a, b, c, d] {
            move_to(&mut world, entity, 9.0);
        }
        past.resolve(&world);
        let from = [a, b, c, d].map(|entity| from_x(&past, &world, entity));
        assert_eq!(from, [0.0, 1.0, 2.0, 3.0]);
    }

    /// After a rewind in the tick, an entity copied may be at another row. It draws from where it
    /// was, though the rewind marked its slot as lived.
    #[test]
    fn an_entity_a_rewind_left_at_another_row_draws_from_where_it_was() {
        let mut world = World::default();
        let [a, b, c] = [0.0, 1.0, 2.0].map(|x| world.spawn(at(x)));
        let snapshot = world.clone();
        let mut past = Past::default();
        past.capture(&mut world);
        world.rewind(&snapshot);
        world.despawn(a).expect("it lives");
        for entity in [b, c] {
            move_to(&mut world, entity, 9.0);
        }
        past.resolve(&world);
        assert_eq!(world.table_row(c).map(|(_, row)| row), Some(0));
        let from = [b, c].map(|entity| from_x(&past, &world, entity));
        assert_eq!(from, [1.0, 2.0]);
    }
}
