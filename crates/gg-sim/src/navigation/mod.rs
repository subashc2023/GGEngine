//! Navigation: navmeshes, paths over them, and agents that walk the paths.
//!
//! - A navmesh is baked from the world's static 3D colliders ([`NavMeshVolume`]), or from a 2D
//!   world's static 2D colliders and tile maps, in the XY plane ([`NavMeshVolume2D`]).
//! - Paths are found over it ([`World::find_path`](WorldNavigation::find_path)).
//! - Agents walk the paths, steering round each other ([`NavAgent`]). Agents heading for the
//!   same destination can share one flow field instead ([`NavAgent::flow`]).
//!
//! [`step_navigation`] steps navigation. Its state is the agents' components and the world's
//! [`Navigation`]. Snapshots copy that state, and a run restored from a snapshot file bakes again.
//! The navmesh's polygons and the agents' paths draw as lines.
//!
//! Bits are the same on every platform, as the reference hash in `tests.rs` checks. Navigation
//! uses plain `f32` arithmetic and square roots, libm's cosine and sine, and comparisons instead of
//! `min` and `max`, whose zeros' signs are the platform's. Everything is ordered by entity IDs.

mod agents;
mod avoid;
mod bake;
#[cfg(test)]
mod flat_tests;
mod flow;
#[cfg(test)]
mod flow_tests;
mod mesh;
pub(crate) mod near;
mod path;
#[cfg(test)]
mod tests;

use std::f32::consts::FRAC_PI_4;
use std::sync::Arc;
use std::time::Instant;

use gg_core::math::{Mat4, Quat, Vec2, Vec3, Vec4};
use gg_renderer::{Draws, Line, Shaders};
use tracing::{info, warn};

use crate::codes;
use crate::ecs::ComponentId;
use crate::ecs::mix64;
use crate::interpolation::DrawnTransforms;
use crate::models::{Model, ModelRoot, Surface};
use crate::sealed::Sealed;
use crate::{
    BodyType, BoxCollider2D, BoxCollider3D, CapsuleCollider3D, CircleCollider2D, Component, Entity,
    EntityId, MeshCollider3D, RigidBody2D, RigidBody3D, SphereCollider3D, TileMap, Transform,
    World,
};
use agents::Crowd;
use bake::{Footprint, Settings, Shape, bounds};
use flow::Fields;
use mesh::NavMesh;
use path::Search;

/// What the world's navmesh is baked from, for what size of agent: the static 3D colliders inside a
/// box around its entity's origin.
///
/// The box is in its entity's space and moves, turns and scales with it. The bake uses the box
/// bounding it along the world's axes. Colliders are as physics has them, except sensors, which
/// characters move through.
///
/// Surfaces are voxelized into cells `cell_size` across and `cell_height` tall. Cells are kept
/// where an agent can stand:
///
/// - a surface no steeper than `max_slope`;
/// - `agent_height` of room above;
/// - neighbors joined where the step is at most `agent_step_height`.
///
/// The area is eroded by `agent_radius`, so a path keeps an agent's middle that far from walls and
/// edges. Finer cells find narrower ways and bake slower.
///
/// A volume of more than 4,194,304 columns or 65,533 levels isn't baked (`navigation.too_large`).
/// Neither is one without a size (`navigation.bad_volume`). The world bakes one navmesh, from the
/// volume of the least ID, and warns of the others (`navigation.volumes`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct NavMeshVolume {
    /// Width, height and depth of its box.
    #[reflect(min = 0.0, default = Vec3::new(20.0, 8.0, 20.0))]
    pub size: Vec3,
    /// How far from walls and edges an agent's middle stays, in units.
    #[reflect(min = 0.0, default = 0.5)]
    pub agent_radius: f32,
    /// Room above a floor an agent needs to stand there, in units.
    #[reflect(min = 0.0, default = 2.0)]
    pub agent_height: f32,
    /// The highest step an agent climbs, in units.
    #[reflect(min = 0.0, default = 0.3)]
    pub agent_step_height: f32,
    /// The steepest slope an agent climbs, from level. Steeper slopes aren't walked.
    #[reflect(degrees, min = 0.0, default = FRAC_PI_4)]
    pub max_slope: f32,
    /// Width and depth of the heightfield's cells, in units.
    #[reflect(min = 0.01, default = 0.25)]
    pub cell_size: f32,
    /// Height of the heightfield's cells, in units. Floor heights are its multiples.
    #[reflect(min = 0.01, default = 0.1)]
    pub cell_height: f32,
}

impl Default for NavMeshVolume {
    fn default() -> Self {
        Self {
            size: Vec3::new(20.0, 8.0, 20.0),
            agent_radius: 0.5,
            agent_height: 2.0,
            agent_step_height: 0.3,
            max_slope: FRAC_PI_4,
            cell_size: 0.25,
            cell_height: 0.1,
        }
    }
}

/// What a 2D world's navmesh is baked from, for what size of agent: the static 2D colliders inside
/// a rectangle around its entity's origin, in the XY plane.
///
/// The colliders are those of each [`RigidBody2D`] that's static and under no parent: its
/// [`TileMap`]'s solid tiles, its [`BoxCollider2D`] and its [`CircleCollider2D`], except sensors.
/// The rectangle is in its entity's space and moves, turns and scales with it. The bake uses the
/// rectangle bounding it along the world's axes.
///
/// The plane is cut into square cells `cell_size` across. A cell is a wall where a collider covers
/// its middle, so cells a tile's fraction across follow a tile map's walls exactly when the
/// rectangle's corner is on a tile's. The free area is eroded by `agent_radius`, so a path keeps an
/// agent's middle that far from walls. An end of a path within a unit of the navmesh snaps onto it.
///
/// The world bakes one navmesh, from the volume of the least ID, 2D or 3D
/// (`navigation.volumes`). With a 2D volume, [`NavAgent`]s walk the XY plane, and paths and
/// destinations are points in it: their z is 0, and an agent's own z is kept.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct NavMeshVolume2D {
    /// Width and height of its rectangle.
    #[reflect(min = 0.0, default = Vec2::new(20.0, 20.0))]
    pub size: Vec2,
    /// How far from walls an agent's middle stays, in units.
    #[reflect(min = 0.0, default = 0.25)]
    pub agent_radius: f32,
    /// Width of the cells, in units. A fraction of a tile, such as a quarter, follows its walls.
    #[reflect(min = 0.01, default = 0.25)]
    pub cell_size: f32,
}

impl Default for NavMeshVolume2D {
    fn default() -> Self {
        Self {
            size: Vec2::new(20.0, 20.0),
            agent_radius: 0.25,
            cell_size: 0.25,
        }
    }
}

/// An agent that walks the world's navmesh to its `destination`, as [`step_navigation`] steps it.
///
/// - It plans its path from its [`Transform`] when its destination or the navmesh changes. It also
///   plans each tick while it has a destination and no path, such as while falling onto the
///   navmesh. Both ends snap to the navmesh within the agent's height of the volume.
/// - It heads for the next corner. It passes each corner once within its radius of it on its
///   floor, or once the next corner is in sight over the navmesh. Coming over a corner on another
///   floor, it plans again.
/// - It keeps at most 16 corners. Heading for the last of 16 short of its destination, it plans on
///   from where it is.
/// - It slows to stop within `stopping_distance` of the last corner, on its floor, and returns if
///   pushed off.
/// - It steers round near agents by ORCA, each giving way half as much as two need.
///
/// Its velocity, across, goes to the first of these it has:
///
/// - its [`CharacterController3D`](crate::CharacterController3D), which slides it along walls and
///   up steps and slopes;
/// - its [`RigidBody3D`], where gravity is physics';
/// - its transform, moved along the navmesh, its height following the floor.
///
/// On a 2D navmesh ([`NavMeshVolume2D`]) it walks the XY plane, and its velocity goes to its
/// [`CharacterController2D`](crate::CharacterController2D), else its [`RigidBody2D`], else its
/// transform, keeping its z. Its destination, corners and velocity are in the XY plane, z 0.
///
/// With `flow` set, it follows a flow field toward its destination instead of a path of its own.
///
/// - Every flowing agent with the same destination, bit for bit, follows the same field. So a
///   crowd sent to one point costs one field, not a search each. A field is made when an agent
///   first heads for a destination, and let go once none does.
/// - A field is each navmesh cell's distance to the destination along the navmesh, found by fast
///   marching. The agent heads down it, straight across open floor and round walls, then straight
///   for the destination within two cells of it.
/// - It keeps no corners. Off the navmesh, it heads back to the nearest point within its height.
///   Where no way reaches the destination, it stands.
/// - It arrives within `stopping_distance` of the destination, or on touching an agent that
///   arrived at the last step, flowing to the same destination. So a crowd settles round its
///   destination in a heap, each stopping as it reaches those stopped. It settles so within the
///   heap a crowd of the field's size makes: 2.5 radii times the square root of its followers,
///   along the field. Farther back, as queued in a gap, it settles only once blocked: at the last
///   step it went down the field at under a tenth of its speed.
///
/// An agent under a parent isn't moved (`navigation.child_agent`). Without a [`NavMeshVolume`] or
/// [`NavMeshVolume2D`] it stands (`navigation.no_volume`). Its rotation is the game's to set, such as from `velocity`.
///
/// Its path is simulation state, so snapshots, replays and peers go alike. Flow fields aren't:
/// they follow from the navmesh and destinations alone. The steps write `corners`, `corner`,
/// `planned`, `arrived` and `velocity`. Code, scripts and tools read them, and
/// steer the agent by setting its destination, speed and the rest.
#[derive(Debug, PartialEq, Component)]
pub struct NavAgent {
    /// Where it's going, a point on or near the navmesh. None stands it where it is.
    pub destination: Option<Vec3>,
    /// How fast it walks, in units a second.
    #[reflect(min = 0.0, default = 3.5)]
    pub speed: f32,
    /// How far round it other agents keep, in units. It's also how near a corner of its path it
    /// comes before heading for the next.
    #[reflect(min = 0.0, default = 0.5)]
    pub radius: f32,
    /// How near its destination, across, counts as there.
    #[reflect(min = 0.0, default = 0.1)]
    pub stopping_distance: f32,
    /// Whether it follows the flow field shared by agents heading for its destination, instead of
    /// a path of its own.
    pub flow: bool,
    /// Whether it was within its stopping distance of its destination at the last step, or, with
    /// `flow`, touched an agent so arrived.
    pub arrived: bool,
    /// The velocity it chose at the last step, across, in units a second.
    pub velocity: Vec3,
    /// The corners of its path, points on the navmesh: at most 16, the path's first. The last is its
    /// destination snapped to the navmesh, unless the path has more. Empty without a destination
    /// or a path to it.
    pub corners: Vec<Vec3>,
    /// The index in `corners` it heads for.
    pub corner: u32,
    /// What its path was planned from: the navmesh's fingerprint mixed with its destination, or 0
    /// for none. It plans again when either changes.
    pub planned: u64,
}

impl Default for NavAgent {
    fn default() -> Self {
        Self {
            destination: None,
            speed: 3.5,
            radius: 0.5,
            stopping_distance: 0.1,
            flow: false,
            arrived: false,
            velocity: Vec3::ZERO,
            corners: Vec::new(),
            corner: 0,
            planned: 0,
        }
    }
}

impl Clone for NavAgent {
    /// Copies the agent, its corners given room for as many as it keeps.
    fn clone(&self) -> Self {
        let mut agent = Self {
            corners: Vec::with_capacity(agents::CORNERS),
            ..*self
        };
        agent.corners.clone_from(&self.corners);
        agent
    }

    /// Copies `source` into this agent's memory, and its corners into this agent's vector.
    ///
    /// So a snapshot into a kept world allocates nothing unless the path grew.
    fn clone_from(&mut self, source: &Self) {
        let corners = std::mem::take(&mut self.corners);
        *self = Self { corners, ..*source };
        self.corners.clone_from(&source.corners);
    }
}

/// The world's navigation, a [`Resource`](crate::Resource) [`step_navigation`] adds at a first
/// step.
///
/// A world with a [`NavMeshVolume`], a [`NavMeshVolume2D`] or a [`NavAgent`] gets it. It holds the
/// flow fields agents follow ([`NavAgent::flow`]), the navmesh and a
/// fingerprint of what the navmesh was baked from: the volume and each static body's transform and
/// colliders, by entity ID. A changed fingerprint bakes again. Agents' paths are planned on the
/// fingerprint. The static bodies' part is kept while no static body changed.
///
/// Snapshots share the navmesh with their world. Snapshot files don't hold it, because the same
/// entities and assets bake the same navmesh, bit for bit. So a restored run bakes it at its first
/// step, under the fingerprint its agents planned on.
#[derive(Default)]
pub struct Navigation {
    mesh: Option<Arc<NavMesh>>,
    /// Whether the volume is a [`NavMeshVolume2D`], so the navmesh lies in the XY plane.
    flat: bool,
    fingerprint: u64,
    /// The entity of the volume the navmesh was baked from. The navmesh's lines are picked as it.
    volume: Option<EntityId>,
    /// The surfaces of the models mesh colliders were made of, as last seen. Each has its
    /// triangles' hash, which the fingerprint takes.
    surfaces: Vec<(Arc<Vec<Surface>>, u64, bool)>,
    statics: Statics,
    /// The agents under a parent, warned of once each.
    children: Vec<Entity>,
    /// Whether it warned of destinations with no volume since it last had a volume, and whether it
    /// warned of several volumes.
    alone: bool,
    volumes: bool,
    /// What searches and agents' steps work in. Nothing in them carries over, so a copy makes them
    /// anew.
    search: Search,
    crowd: Crowd,
    /// The flow fields agents followed at the last step. A field follows from the navmesh and its
    /// destination alone, so a copy makes them anew, and a rewind keeps its own: their keys hold
    /// the navmesh's fingerprint.
    fields: Fields,
}

impl Clone for Navigation {
    fn clone(&self) -> Self {
        Self {
            mesh: self.mesh.clone(),
            flat: self.flat,
            fingerprint: self.fingerprint,
            volume: self.volume,
            surfaces: self.surfaces.clone(),
            statics: Statics::default(),
            children: self.children.clone(),
            alone: self.alone,
            volumes: self.volumes,
            search: Search::default(),
            crowd: Crowd::default(),
            fields: Fields::default(),
        }
    }

    /// Copies `source` into this navigation's memory, keeping its own workspaces.
    ///
    /// The copy takes its static bodies' hashes again, because its world is a copy or a rewind.
    fn clone_from(&mut self, source: &Self) {
        self.mesh.clone_from(&source.mesh);
        self.flat = source.flat;
        self.fingerprint = source.fingerprint;
        self.volume = source.volume;
        self.surfaces.clone_from(&source.surfaces);
        self.statics.seen = None;
        self.children.clone_from(&source.children);
        self.alone = source.alone;
        self.volumes = source.volumes;
    }
}

/// Steps `world`'s navigation a tick: updates the navmesh, then each [`NavAgent`] plans and steers.
///
/// Each agent heads for its next corner and steers round the rest. A layer's tick runs this after
/// what sets destinations (such as scripts) and before physics. Physics moves characters as their
/// agents set.
///
/// Each [`Schedule`](crate::Schedule) sends its agent to its entry's place before agents step, and
/// marks its arrival after.
///
/// Last, each [`FogOfWar`](crate::FogOfWar) marks the tiles its sights see as explored.
///
/// A world that holds agents that no layer steps warns `navigation.unstepped`, once.
pub fn step_navigation(world: &mut World) {
    let _zone = gg_core::zone!();
    if world.resource::<Stepped>().is_none() {
        world.insert_resource(Stepped);
    }
    refresh(world);
    crate::schedule::plan(world);
    world.resource_scope(|world, navigation: &mut Navigation| agents::step(navigation, world));
    crate::schedule::arrive(world);
    crate::fog_of_war::explore(world);
}

/// Marks a world whose navigation a layer has stepped, so the engine warns of agents where none
/// does ([`unstepped`]). A [`Navigation`] doesn't mark it, because searches make one too.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stepped;

/// `NavAgent` while `world` holds one and no layer has stepped its navigation, so it stands where
/// it is; else `None`.
pub fn unstepped(world: &World) -> Option<&'static str> {
    let held = world.resource::<Stepped>().is_none() && world.query::<&NavAgent>().next().is_some();
    held.then_some("NavAgent")
}

/// Brings `world`'s navmesh up to date.
///
/// It bakes again if what the navmesh is baked from changed, and logs `Navmesh baked` with its
/// polygons and the time taken. A world restored from a snapshot file has no navmesh yet. A world
/// loaded whole may keep another world's. Gives the world a [`Navigation`] if it has none and has a
/// volume, 2D or 3D, or a [`NavAgent`].
///
/// Searches and steps go through this function. So a path is planned on what the static colliders
/// give now, whichever came first after a load, because peers that loaded at different times must
/// agree. So must a client's copy of the server's world, which holds the resources the client's
/// does.
pub fn refresh(world: &mut World) {
    if world.resource::<Navigation>().is_none() {
        let volumes = world.query::<&NavMeshVolume>().next().is_some()
            || world.query::<&NavMeshVolume2D>().next().is_some();
        if !volumes && world.query::<&NavAgent>().next().is_none() {
            return;
        }
        world.insert_resource(Navigation::default());
    }
    let took = world.resource_scope(|world, navigation: &mut Navigation| navigation.refresh(world));
    if took == Some(true) {
        // Marks from here on are past the tick the static bodies were taken at.
        world.advance();
    }
}

/// The static bodies' part of the navmesh's fingerprint, kept while no static body changed.
///
/// The bodies are [`RigidBody3D`]s for a 3D volume, [`RigidBody2D`]s for a 2D one. A refresh takes
/// it again unless all of these hold:
///
/// - the world's serial is the same, so it's no copy, restore or replacement;
/// - the volume is of the same plane;
/// - each table with such bodies and [`Transform`] has the same rows and as many static bodies;
/// - no row joined such a table since the change tick it was taken at;
/// - no static body's row changed in a column the fingerprint reads, or might have;
/// - each mesh collider's model has the surfaces it had.
///
/// A rewind keeps the serial but marks every row changed, so it takes them again too. Taking them
/// moves the world's change tick on, so marks made later in the same tick are past it.
#[derive(Default)]
struct Statics {
    /// The world's serial and change tick as they were taken; `None` before they first are.
    seen: Option<(u64, u64)>,
    /// Whether they were taken for a 2D volume.
    flat: bool,
    /// The static bodies' summed hashes.
    sum: u64,
    /// Each table with bodies and transforms, in order: its index, rows and static bodies.
    tables: Vec<(u32, u32, u32)>,
    /// The models of mesh colliders, with the surfaces each had.
    models: Vec<(Model, Option<Arc<Vec<Surface>>>)>,
}

/// A body of 2D or 3D physics, as [`Statics`] counts static ones.
trait Body: Component {
    fn fixed(&self) -> bool;
}

impl Body for RigidBody3D {
    fn fixed(&self) -> bool {
        self.body_type == BodyType::Static
    }
}

impl Body for RigidBody2D {
    fn fixed(&self) -> bool {
        self.body_type == BodyType::Static
    }
}

impl Statics {
    /// Whether `world`'s static bodies hash as they did when taken for a volume of the plane
    /// `flat` says (see [`Statics`]).
    fn hold(&self, world: &World, flat: bool) -> bool {
        let Some((serial, tick)) = self.seen else {
            return false;
        };
        if serial != world.serial() || flat != self.flat {
            return false;
        }
        let assets = world.assets();
        for (model, had) in &self.models {
            let has = assets.nodes(*model).map(|nodes| &nodes.surfaces);
            let same = match (has, had) {
                (Some(has), Some(had)) => Arc::ptr_eq(has, had),
                (has, had) => has.is_none() && had.is_none(),
            };
            if !same {
                return false;
            }
        }
        if flat {
            let read = [
                world.component::<RigidBody2D>(),
                world.component::<Transform>(),
                world.component::<BoxCollider2D>(),
                world.component::<CircleCollider2D>(),
                world.component::<TileMap>(),
            ];
            self.tables_hold::<RigidBody2D>(world, tick, &read)
        } else {
            let read = [
                world.component::<RigidBody3D>(),
                world.component::<Transform>(),
                world.component::<BoxCollider3D>(),
                world.component::<SphereCollider3D>(),
                world.component::<CapsuleCollider3D>(),
                world.component::<MeshCollider3D>(),
                world.component::<ModelRoot>(),
            ];
            self.tables_hold::<RigidBody3D>(world, tick, &read)
        }
    }

    /// Whether the tables of `B` bodies hold as taken at `tick`, with no static body's row changed
    /// in a column of `read` since.
    fn tables_hold<B: Body>(&self, world: &World, tick: u64, read: &[Option<ComponentId>]) -> bool {
        let (Some(body), Some(transform)) =
            (world.component::<B>(), world.component::<Transform>())
        else {
            return self.tables.is_empty();
        };
        let mut kept = self.tables.iter();
        for (index, table) in world.tables().iter().enumerate() {
            let Some(bodies) = table.column::<B>(body) else {
                continue;
            };
            if !table.has(transform) {
                continue;
            }
            let Some(&(at, rows, statics)) = kept.next() else {
                return false;
            };
            if at as usize != index || rows as usize != bodies.len() || table.joined().since(tick) {
                return false;
            }
            let fixed = |row: &usize| bodies[*row].fixed();
            for marks in read.iter().flatten().filter_map(|&id| table.changed(id)) {
                let mut rows = (0..bodies.len()).filter(|&row| marks.row(row) > tick);
                if marks.since(tick) && rows.any(|row| fixed(&row)) {
                    return false;
                }
            }
            // A body made dynamic leaves no static row marked, only one static body fewer.
            let body_marks = table.changed(body).expect("it has bodies");
            if body_marks.since(tick) && (0..bodies.len()).filter(fixed).count() != statics as usize
            {
                return false;
            }
        }
        kept.next().is_none()
    }

    /// Takes the tables of `B` bodies with transforms, as [`tables_hold`](Self::tables_hold)
    /// compares them.
    fn take_tables<B: Body>(&mut self, world: &World) {
        self.tables.clear();
        let (Some(body), Some(transform)) =
            (world.component::<B>(), world.component::<Transform>())
        else {
            return;
        };
        for (index, table) in world.tables().iter().enumerate() {
            if let Some(bodies) = table.column::<B>(body)
                && table.has(transform)
            {
                let fixed = bodies.iter().filter(|body| body.fixed());
                let entry = (index as u32, bodies.len() as u32, fixed.count() as u32);
                self.tables.push(entry);
            }
        }
    }
}

impl Navigation {
    /// How many flow fields it keeps: one for each destination flowing agents headed for at the
    /// last step.
    pub fn flow_fields(&self) -> usize {
        self.fields.fields.len()
    }

    /// Bakes again where what the navmesh is baked from changed.
    ///
    /// Returns whether it took the static bodies' hashes again.
    fn refresh(&mut self, world: &World) -> bool {
        let volume = self.volume_of(world);
        let mut took = false;
        let fingerprint = volume.map_or(0, |(volume, flat)| {
            if !self.statics.hold(world, flat) {
                self.take_statics(world, flat);
                took = true;
            }
            mix64(volume_hash(world, volume, flat) ^ self.statics.sum).max(1)
        });
        if fingerprint != self.fingerprint {
            self.fingerprint = fingerprint;
            self.flat = volume.is_some_and(|(_, flat)| flat);
            self.volume = volume.and_then(|(volume, _)| world.id(volume));
            self.mesh =
                volume.and_then(|(volume, flat)| bake_from(world, volume, flat).map(Arc::new));
            if let Some(mesh) = &self.mesh {
                self.search.fit(mesh);
            }
        }
        took
    }

    /// The world's volume, 2D or 3D, the one of the least ID, and whether it's 2D. Warns once
    /// while there's another.
    fn volume_of(&mut self, world: &World) -> Option<(Entity, bool)> {
        let solid = world.query::<(Entity, &NavMeshVolume)>();
        let flat = world.query::<(Entity, &NavMeshVolume2D)>();
        let mut volumes = (solid.map(|(entity, _)| (entity, false)))
            .chain(flat.map(|(entity, _)| (entity, true)));
        let first = volumes.next()?;
        let id = |entity| world.id(entity).expect("found alive");
        let mut chosen = (id(first.0), first);
        let mut count = 1;
        for volume in volumes {
            count += 1;
            if id(volume.0) < chosen.0 {
                chosen = (id(volume.0), volume);
            }
        }
        if count > 1 && !self.volumes {
            let id = chosen.0;
            warn!(
                code = codes::NAVIGATION_VOLUMES.as_str(),
                entity = %id,
                "The world has {count} NavMeshVolumes and NavMeshVolume2Ds: its navmesh is baked \
                 from entity {id}'s alone, the least ID's"
            );
        }
        self.volumes = count > 1;
        Some(chosen.1)
    }

    /// Takes the static bodies' part of the navmesh's fingerprint, and what tells whether it holds.
    ///
    /// It covers each static body's ID, transform and colliders, of 2D bodies for a 2D volume
    /// (`flat`). A mesh collider counts by its model's triangles' hash, and a tile map by its
    /// solid rectangles. Bodies' hashes are summed, so find order counts for nothing.
    fn take_statics(&mut self, world: &World, flat: bool) {
        self.statics.seen = Some((world.serial(), world.change_tick()));
        self.statics.flat = flat;
        self.statics.models.clear();
        self.statics.sum = if flat {
            flat_statics(world)
        } else {
            self.solid_statics(world)
        };
        self.surfaces
            .retain_mut(|(_, _, seen)| std::mem::take(seen));
        if flat {
            self.statics.take_tables::<RigidBody2D>(world);
        } else {
            self.statics.take_tables::<RigidBody3D>(world);
        }
    }

    /// The summed hashes of the static 3D bodies and their colliders.
    fn solid_statics(&mut self, world: &World) -> u64 {
        let id = |entity| world.id(entity).map_or(0, EntityId::get);
        let mut statics = 0u64;
        for (entity, body, transform) in world.query::<(Entity, &RigidBody3D, &Transform)>() {
            if body.body_type != BodyType::Static || !matches!(world.parent(entity), Ok(None)) {
                continue;
            }
            // Sensors bake as nothing, so they hash as nothing: a toggle changes the hash.
            let mut hash = placed_hash(mix64(id(entity)), transform);
            if let Some(boxed) = world.get::<BoxCollider3D>(entity).filter(|it| !it.sensor) {
                hash = floats(mix64(hash ^ 1), &boxed.offset.to_array());
                hash = floats(hash, &boxed.size.to_array());
            }
            if let Some(sphere) = world
                .get::<SphereCollider3D>(entity)
                .filter(|it| !it.sensor)
            {
                hash = floats(mix64(hash ^ 2), &sphere.offset.to_array());
                hash = floats(hash, &[sphere.radius]);
            }
            if let Some(capsule) = world
                .get::<CapsuleCollider3D>(entity)
                .filter(|it| !it.sensor)
            {
                hash = floats(mix64(hash ^ 3), &capsule.offset.to_array());
                hash = floats(hash, &[capsule.height, capsule.radius]);
            }
            if world
                .get::<MeshCollider3D>(entity)
                .is_some_and(|it| !it.sensor)
            {
                hash = mix64(mix64(hash ^ 4) ^ self.surface_hash(world, entity));
            }
            statics = statics.wrapping_add(mix64(hash));
        }
        statics
    }

    /// The hash of the triangles of `entity`'s [`ModelRoot`]'s model as they are now, or 0 for
    /// none.
    ///
    /// The triangles are hashed once per read of the surfaces.
    fn surface_hash(&mut self, world: &World, entity: Entity) -> u64 {
        let model = world.get::<ModelRoot>(entity).map(|root| root.0);
        let nodes = model.and_then(|model| world.assets().nodes(model));
        let models = &mut self.statics.models;
        if let Some(model) = model
            && !models.iter().any(|(seen, _)| *seen == model)
        {
            models.push((model, nodes.map(|nodes| Arc::clone(&nodes.surfaces))));
        }
        let Some(nodes) = nodes else {
            return 0;
        };
        let same = |(surfaces, ..): &&mut (Arc<Vec<Surface>>, u64, bool)| {
            Arc::ptr_eq(surfaces, &nodes.surfaces)
        };
        if let Some((_, hash, seen)) = self.surfaces.iter_mut().find(same) {
            *seen = true;
            return *hash;
        }
        let (vertices, triangles) = nodes.triangles();
        let mut hash = mix64(triangles.len() as u64);
        for vertex in triangles
            .iter()
            .flatten()
            .map(|&index| vertices[index as usize])
        {
            for coordinate in vertex.to_array() {
                hash = mix64(hash ^ u64::from(coordinate.to_bits()));
            }
        }
        self.surfaces
            .push((Arc::clone(&nodes.surfaces), hash, true));
        hash
    }
}

/// `hash` mixed with each of `floats`' bits in turn.
fn floats(mut hash: u64, floats: &[f32]) -> u64 {
    for float in floats {
        hash = mix64(hash ^ u64::from(float.to_bits()));
    }
    hash
}

/// `hash` mixed with `transform`'s translation, rotation and scale.
fn placed_hash(hash: u64, transform: &Transform) -> u64 {
    let Transform {
        translation,
        rotation,
        scale,
    } = *transform;
    let hash = floats(hash, &translation.as_vec3().to_array());
    floats(floats(hash, &rotation.to_array()), &scale.to_array())
}

/// The summed hashes of the static 2D bodies and the colliders a flat bake reads.
fn flat_statics(world: &World) -> u64 {
    let id = |entity| world.id(entity).map_or(0, EntityId::get);
    let mut statics = 0u64;
    for (entity, body, transform) in world.query::<(Entity, &RigidBody2D, &Transform)>() {
        if body.body_type != BodyType::Static || !matches!(world.parent(entity), Ok(None)) {
            continue;
        }
        let mut hash = placed_hash(mix64(id(entity)), transform);
        if let Some(boxed) = world.get::<BoxCollider2D>(entity) {
            hash = floats(mix64(hash ^ 1), &boxed.offset.to_array());
            hash = floats(hash, &boxed.size.to_array());
            hash = mix64(hash ^ u64::from(boxed.sensor));
        }
        if let Some(circle) = world.get::<CircleCollider2D>(entity) {
            hash = floats(mix64(hash ^ 2), &circle.offset.to_array());
            hash = floats(hash, &[circle.radius]);
            hash = mix64(hash ^ u64::from(circle.sensor));
        }
        if let Some(map) = world.get::<TileMap>(entity) {
            hash = mix64(hash ^ 3);
            for [at, size] in map.solid_rects() {
                for value in [at.x, at.y, size.x, size.y] {
                    hash = mix64(hash ^ u64::from(value));
                }
            }
        }
        statics = statics.wrapping_add(mix64(hash));
    }
    statics
}

/// The volume's part of the navmesh's fingerprint: its ID, global transform and fields.
///
/// The fingerprint mixes it with the static bodies' part ([`Statics`]). The fingerprint is never 0,
/// which stands for no navmesh.
fn volume_hash(world: &World, volume: Entity, flat: bool) -> u64 {
    let id = world.id(volume).map_or(0, EntityId::get);
    let placed = placement(world, volume);
    let mut hash = floats(mix64(id), &placed.to_cols_array());
    if flat {
        let shape = world
            .get::<NavMeshVolume2D>(volume)
            .expect("found with one");
        hash = floats(mix64(hash ^ 1), &shape.size.to_array());
        return floats(hash, &[shape.agent_radius, shape.cell_size]);
    }
    let shape = world.get::<NavMeshVolume>(volume).expect("found with one");
    hash = floats(hash, &shape.size.to_array());
    floats(
        hash,
        &[
            shape.agent_radius,
            shape.agent_height,
            shape.agent_step_height,
            shape.max_slope,
            shape.cell_size,
            shape.cell_height,
        ],
    )
}

/// `rotation` normalized like physics normalizes bodies', so shapes keep their sizes.
///
/// Gives identity if it has no length.
fn unit(rotation: Quat) -> Quat {
    let unit = Vec4::from(rotation).try_normalize();
    unit.map_or(Quat::IDENTITY, Quat::from_vec4)
}

/// Where `volume`'s entity is placed in the world, in `f32`.
///
/// Navigation is in `f32`, which is precise enough within some 16 km of the origin.
fn placement(world: &World, volume: Entity) -> Mat4 {
    world
        .global_transform(volume)
        .map_or(Mat4::IDENTITY, |global| {
            Mat4::from(global.matrix.as_affine3a())
        })
}

/// Bakes the navmesh of `world`'s static colliders inside `volume`'s box, or its rectangle if
/// `flat`.
///
/// Bodies go in entity ID order, so the same entities bake the same navmesh at any order queries
/// find them in. Logs the bake, or warns of a volume it can't bake.
fn bake_from(world: &World, volume: Entity, flat: bool) -> Option<NavMesh> {
    let _zone = gg_core::zone!();
    let started = Instant::now();
    let id = world.id(volume).expect("found alive");
    let baked = if flat {
        bake_flat_from(world, volume)
    } else {
        bake_solid_from(world, volume)
    };
    match baked {
        Ok(mesh) => {
            let milliseconds = started.elapsed().as_secs_f64() * 1e3;
            info!(
                entity = %id,
                polygons = mesh.polygons.len(),
                cells = mesh.cells.len(),
                milliseconds,
                "Navmesh baked"
            );
            Some(mesh)
        }
        Err(error) => {
            warn!(
                code = error.code().as_str(),
                entity = %id,
                "Entity {id}'s navmesh volume bakes no navmesh: {error}"
            );
            None
        }
    }
}

/// Bakes the navmesh of the static 3D colliders inside `volume`'s box.
fn bake_solid_from(world: &World, volume: Entity) -> gg_core::Result<NavMesh> {
    let shape = *world.get::<NavMeshVolume>(volume).expect("found with one");
    let placed = placement(world, volume);
    let half = shape.size.abs() * 0.5;
    let corners = (0..8).map(|bits: u32| {
        let sign = |bit: u32| if bits & bit == 0 { -1.0 } else { 1.0 };
        placed.transform_point3(half * Vec3::new(sign(1), sign(2), sign(4)))
    });
    let (min, max) = corners
        .fold(None, |held: Option<(Vec3, Vec3)>, at| {
            Some(held.map_or((at, at), |(min, max)| {
                (bounds(min, at).0, bounds(max, at).1)
            }))
        })
        .expect("a box has corners");
    let settings = Settings {
        min,
        max,
        cell_size: shape.cell_size,
        cell_height: shape.cell_height,
        radius: shape.agent_radius,
        height: shape.agent_height,
        step_height: shape.agent_step_height,
        max_slope: shape.max_slope,
    };
    let mut statics: Vec<(EntityId, Entity)> = world
        .query::<(Entity, &RigidBody3D, &Transform)>()
        .filter(|(entity, body, _)| {
            body.body_type == BodyType::Static && matches!(world.parent(*entity), Ok(None))
        })
        .map(|(entity, ..)| (world.id(entity).expect("found alive"), entity))
        .collect();
    statics.sort_unstable();
    let mut shapes = Vec::new();
    for (_, entity) in statics {
        shapes.extend(shapes_of(world, entity));
    }
    bake::bake(&settings, &shapes)
}

/// Bakes the flat navmesh of the static 2D colliders inside `volume`'s rectangle.
///
/// The navmesh's X and Z are the world's X and Y ([`to_nav`]).
fn bake_flat_from(world: &World, volume: Entity) -> gg_core::Result<NavMesh> {
    let shape = *world
        .get::<NavMeshVolume2D>(volume)
        .expect("found with one");
    let placed = placement(world, volume);
    let half = shape.size.abs() * 0.5;
    let corners = (0..4).map(|bits: u32| {
        let sign = |bit: u32| if bits & bit == 0 { -1.0 } else { 1.0 };
        placed.transform_point3(Vec3::new(half.x * sign(1), half.y * sign(2), 0.0))
    });
    let (min, max) = corners
        .fold(None, |held: Option<(Vec3, Vec3)>, at| {
            Some(held.map_or((at, at), |(min, max)| {
                (bounds(min, at).0, bounds(max, at).1)
            }))
        })
        .expect("a rectangle has corners");
    let settings = Settings {
        min: Vec3::new(min.x, 0.0, min.y),
        max: Vec3::new(max.x, 1.0, max.y),
        cell_size: shape.cell_size,
        cell_height: 1.0,
        radius: shape.agent_radius,
        // How far off the navmesh a path's end snaps onto it.
        height: 1.0,
        step_height: 1.0,
        max_slope: 0.0,
    };
    let mut statics: Vec<(EntityId, Entity)> = world
        .query::<(Entity, &RigidBody2D, &Transform)>()
        .filter(|(entity, body, _)| {
            body.body_type == BodyType::Static && matches!(world.parent(*entity), Ok(None))
        })
        .map(|(entity, ..)| (world.id(entity).expect("found alive"), entity))
        .collect();
    statics.sort_unstable();
    let mut footprints = Vec::new();
    for (_, entity) in statics {
        footprints_of(world, entity, &mut footprints);
    }
    bake::bake_flat(&settings, &footprints)
}

/// Adds the footprints of a static 2D body's colliders, except sensors, placed as physics places
/// them.
///
/// Physics scales a box across and up, and a circle by the larger of those scales, then turns them
/// about Z and moves them by the translation.
fn footprints_of(world: &World, entity: Entity, footprints: &mut Vec<Footprint>) {
    let transform = *world.get::<Transform>(entity).expect("found with one");
    let scale = transform.scale.truncate();
    let turned = unit(transform.rotation) * Vec3::X;
    let axis = Vec2::new(turned.x, turned.y)
        .try_normalize()
        .unwrap_or(Vec2::X);
    let at = transform.translation.as_vec3().truncate();
    let place = |offset: Vec2| {
        at + Vec2::new(
            axis.x * offset.x - axis.y * offset.y,
            axis.y * offset.x + axis.x * offset.y,
        )
    };
    if let Some(boxed) = world
        .get::<BoxCollider2D>(entity)
        .filter(|boxed| !boxed.sensor)
    {
        footprints.push(Footprint::Rect {
            middle: place(boxed.offset * scale),
            half: (boxed.size * scale).abs() * 0.5,
            axis,
        });
    }
    if let Some(circle) = world
        .get::<CircleCollider2D>(entity)
        .filter(|circle| !circle.sensor)
    {
        footprints.push(Footprint::Circle {
            middle: place(circle.offset * scale),
            radius: circle.radius * scale.abs().max_element(),
        });
    }
    if let Some(map) = world.get::<TileMap>(entity) {
        for (middle, size) in map.solid_boxes(transform.scale) {
            footprints.push(Footprint::Rect {
                middle: place(middle),
                half: size.abs() * 0.5,
                axis,
            });
        }
    }
}

/// The shapes of a static body's colliders for a bake, except sensors, in world space as physics
/// places them.
///
/// - Box, sphere and capsule are solids, scaled and offset like physics does.
/// - The mesh collider's triangles are a surface. They're wound the other way if mirrored, so a
///   floor still faces up.
fn shapes_of(world: &World, entity: Entity) -> Vec<Shape> {
    let transform = *world.get::<Transform>(entity).expect("found with one");
    let (rotation, scale) = (unit(transform.rotation), transform.scale);
    let place = |at: Vec3| transform.translation.as_vec3() + rotation * at;
    let mut shapes = Vec::new();
    if let Some(boxed) = world.get::<BoxCollider3D>(entity).filter(|it| !it.sensor) {
        let half = (boxed.size * scale).abs() * 0.5;
        let triangles = bake::cuboid(half, boxed.offset * scale, place);
        shapes.push(Shape {
            triangles,
            solid: true,
        });
    }
    if let Some(sphere) = world
        .get::<SphereCollider3D>(entity)
        .filter(|it| !it.sensor)
    {
        let radius = sphere.radius * scale.abs().max_element();
        let triangles = bake::capsule(radius, 0.0, sphere.offset * scale, place);
        shapes.push(Shape {
            triangles,
            solid: true,
        });
    }
    if let Some(capsule) = world
        .get::<CapsuleCollider3D>(entity)
        .filter(|it| !it.sensor)
    {
        let (radius, half) = capsule.shape(scale);
        let triangles = bake::capsule(radius, half, capsule.offset * scale, place);
        shapes.push(Shape {
            triangles,
            solid: true,
        });
    }
    let model = world.get::<ModelRoot>(entity).map(|root| root.0);
    let nodes = model.and_then(|model| world.assets().nodes(model));
    let mesh = world.get::<MeshCollider3D>(entity).filter(|it| !it.sensor);
    if let (Some(_), Some(nodes)) = (mesh, nodes) {
        let (vertices, triangles) = nodes.triangles();
        let mirrored = scale.x * scale.y * scale.z < 0.0;
        let triangles = triangles.into_iter().map(|indices| {
            let [a, b, c] = indices.map(|index| place(vertices[index as usize] * scale));
            if mirrored { [a, c, b] } else { [a, b, c] }
        });
        shapes.push(Shape {
            triangles: triangles.collect(),
            solid: false,
        });
    }
    shapes
}

/// A point of a 2D world in a flat navmesh's space, whose X and Z are the world's X and Y and
/// whose floors are at 0. Its z counts for nothing.
pub(super) fn to_nav(at: Vec3) -> Vec3 {
    Vec3::new(at.x, 0.0, at.y)
}

/// A point of a flat navmesh's space in the 2D world, at z 0. It undoes [`to_nav`].
pub(super) fn to_world(at: Vec3) -> Vec3 {
    Vec3::new(at.x, at.z, 0.0)
}

/// The flow fields a horde's swarmers follow round walls ([`Swarmer2D::flow`](crate::Swarmer2D)),
/// kept apart from agents' fields.
///
/// A field's destination is the middle of the navmesh cell its target stands in. So the field is
/// marched again only as the target crosses into another cell, and a copy of the world makes the
/// same one. Like agents' fields, a tick keeps those followed and lets the rest go.
#[derive(Default)]
pub(crate) struct HordeFlows {
    fields: Fields,
}

/// What a horde's fields' keys mix in, so they never meet agents' keys.
const HORDE_KEY: u64 = 0x686f_7264_6566_6c77;

impl HordeFlows {
    /// Starts a tick: no field is followed yet.
    pub(crate) fn begin(&mut self) {
        self.fields.begin();
    }

    /// Ends a tick: lets go of the fields not followed.
    pub(crate) fn end(&mut self) {
        self.fields.end();
    }

    /// The way across, a unit vector, from `at` toward `goal` along `navigation`'s flat navmesh,
    /// both in the 2D world.
    ///
    /// `None` where a swarmer heads straight for its goal: within two cells of it along the
    /// field, where no way reaches it, or without a flat navmesh.
    pub(crate) fn way(&mut self, navigation: &Navigation, goal: Vec2, at: Vec2) -> Option<Vec2> {
        let mesh = navigation.mesh.as_deref().filter(|_| navigation.flat)?;
        let (_, [x, z]) = mesh.cell_at(to_nav(goal.extend(0.0)))?;
        let size = mesh.cell_size;
        let middle = Vec3::new(
            mesh.min.x + (x as f32 + 0.5) * size,
            0.0,
            mesh.min.z + (z as f32 + 0.5) * size,
        );
        let key = agents::plan_key(navigation.fingerprint ^ HORDE_KEY, middle);
        let field = self.fields.follow(mesh, key, middle);
        let from = to_nav(at.extend(0.0));
        match field.way(mesh, from) {
            flow::Way::Down(way) => Some(way),
            flow::Way::Onto(onto) => {
                let toward = to_world(onto).truncate() - at;
                let length = toward.length();
                (length > 0.0).then(|| toward / length)
            }
            flow::Way::Straight | flow::Way::None => None,
        }
    }
}

/// What navigation adds to [`World`]: paths over its navmesh.
///
/// It's implemented only for `World`. The prelude brings it in scope.
pub trait WorldNavigation: Sealed {
    /// The corners of the shortest path over the world's navmesh from `from` to `to`.
    ///
    /// The corners are points where the path turns, past `from`. The last is `to`. An end is on
    /// the navmesh where it is (an agent's middle above its floor). Else it's snapped to the
    /// nearest point within the agent's height, or within a unit on a 2D navmesh. A 2D navmesh's
    /// ends and corners are points of the XY plane, the corners at z 0.
    ///
    /// The navmesh is brought up to date first, so a search sees what the static colliders give
    /// now. That holds even in a world restored from a snapshot file before navigation stepped. It
    /// costs a look over the static bodies' tables per search, a fingerprint if a static body
    /// changed, and a bake if the fingerprint did. It takes the world mutably for those.
    ///
    /// Gives nothing for a world without a volume, an end farther off the navmesh, or no path.
    fn find_path(&mut self, from: Vec3, to: Vec3) -> Option<Vec<Vec3>>;

    /// [`find_path`](Self::find_path) for a script, which pays for its search: it brings the
    /// navmesh up to date only with `refresh`, else plans on the navmesh as it is, and stops a
    /// search past `most` steps, giving no path.
    ///
    /// Returns the corners and the search's steps, past `most` where it stopped: cells looked at
    /// for its ends, polygons closed, portals tried and gates passed. The same navmesh and ends
    /// take the same steps on every peer, whatever the searches before.
    ///
    /// It's public for scripts, which sit above the simulation.
    #[doc(hidden)]
    fn find_path_within(
        &mut self,
        from: Vec3,
        to: Vec3,
        refresh: bool,
        most: Option<u64>,
    ) -> (Option<Vec<Vec3>>, u64);
}

impl WorldNavigation for World {
    fn find_path(&mut self, from: Vec3, to: Vec3) -> Option<Vec<Vec3>> {
        self.find_path_within(from, to, true, None).0
    }

    fn find_path_within(
        &mut self,
        from: Vec3,
        to: Vec3,
        refresh: bool,
        most: Option<u64>,
    ) -> (Option<Vec<Vec3>>, u64) {
        if refresh {
            self::refresh(self);
        }
        let found = self.resource_scope(|_, navigation: &mut Navigation| {
            let mesh = Arc::clone(navigation.mesh.as_ref()?);
            let mut corners = Vec::new();
            let search = &mut navigation.search;
            let ends = if navigation.flat {
                (to_nav(from), to_nav(to))
            } else {
                (from, to)
            };
            search.most = most;
            let found = mesh.find_path(search, ends, &mut corners, usize::MAX);
            search.most = None;
            let steps = search.steps;
            if !found {
                return Some((None, steps));
            }
            if navigation.flat {
                corners
                    .iter_mut()
                    .for_each(|corner| *corner = to_world(*corner));
            }
            Some((Some(corners), steps))
        });
        found.flatten().unwrap_or((None, 0))
    }
}

/// The navmesh `world` holds, by address, to tell a kept navmesh from one baked again.
#[cfg(any(test, feature = "testing"))]
pub fn navmesh_of(world: &World) -> Option<usize> {
    let mesh = world.resource::<Navigation>()?.mesh.as_ref()?;
    Some(Arc::as_ptr(mesh) as usize)
}

/// The polygons of the navmesh `world` holds, and the lines that outline them, as
/// [`draw_navigation`] draws them, for tests of what draws.
#[cfg(feature = "testing")]
pub fn outlines_of(world: &World) -> Option<(usize, usize)> {
    let mesh = world.resource::<Navigation>()?.mesh.as_ref()?;
    let mut lines = 0;
    for polygon in 0..mesh.polygons.len() as u32 {
        outline(mesh, polygon, |_, _| lines += 1);
    }
    Some((mesh.polygons.len(), lines))
}

/// Polygons' linear color: sky blue, apart from colliders' green.
const POLYGONS: Vec4 = Vec4::new(0.1, 0.55, 1.0, 1.0);

/// Paths' linear color: amber, over the blue.
const PATHS: Vec4 = Vec4::new(1.0, 0.5, 0.05, 1.0);

/// Line width in points, like colliders' outlines.
const WIDTH: f32 = 2.0;

/// How far above floors lines draw, to show over their meshes.
const LIFT: Vec3 = Vec3::new(0.0, 0.04, 0.0);

/// How far each way of a destination its mark reaches, in units.
const MARK: f32 = 0.2;

/// Flow fields' linear color: mint, apart from paths' amber.
const FIELDS: Vec4 = Vec4::new(0.2, 1.0, 0.6, 1.0);

/// At most about how many arrows a flow field draws: it draws every few cells past it.
const ARROWS: u32 = 2500;

/// Draws the navmesh and each agent's path.
///
/// - The navmesh is each polygon's outline along its cells' floors, picked as the volume's entity.
///   A 2D navmesh's lie in the XY plane, a little toward the camera.
/// - Each flow field agents followed at the last step is arrows down it, every few cells, also
///   picked as the volume's entity.
/// - An agent's path runs from where `drawn_transforms` has the agent through the corners it has
///   left. Its destination is marked by a diamond. The path is picked as the agent.
///
/// Lines are `WIDTH` points wide at `scale` pixels a point, a little above the floor. `shaders`
/// adds the line shader on first use.
pub fn draw_navigation(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    scale: f32,
    draws: &mut Draws,
    shaders: &mut Shaders,
) {
    let _zone = gg_core::zone!();
    let Some(navigation) = world.resource::<Navigation>() else {
        return;
    };
    let width = WIDTH * scale;
    let from_origin = Mat4::from_translation(-drawn_transforms.origin().as_vec3());
    let flat = navigation.flat;
    // A 2D navmesh's lines lie in the XY plane, toward the camera from the sprites at z 0.
    let lift = if flat {
        Vec3::new(0.0, 0.0, LIFT.y)
    } else {
        LIFT
    };
    let mut line = |from: Vec3, to: Vec3, color: Vec4, id: u64| {
        let line = Line {
            from: from + lift,
            to: to + lift,
            color,
            width,
        };
        // The navmesh is the world's, in `f32`, drawn from the frame's origin.
        draws.push_line(shaders, from_origin, line, id);
    };
    let Some(mesh) = navigation.mesh.as_deref() else {
        return;
    };
    let volume = navigation.volume.map_or(0, EntityId::get);
    for polygon in 0..mesh.polygons.len() as u32 {
        outline(mesh, polygon, |from, to| {
            let (from, to) = if flat {
                (to_world(from), to_world(to))
            } else {
                (from, to)
            };
            line(from, to, POLYGONS, volume);
        });
    }
    for field in &navigation.fields.fields {
        arrows(mesh, field, |from, to| {
            let (from, to) = if flat {
                (to_world(from), to_world(to))
            } else {
                (from, to)
            };
            line(from, to, FIELDS, volume);
        });
    }
    let (Some(transform), Some(agents)) = (
        world.component::<Transform>(),
        world.component::<NavAgent>(),
    ) else {
        return;
    };
    for (index, table) in world.tables().iter().enumerate() {
        let Some(column) = table.column::<NavAgent>(agents) else {
            continue;
        };
        if !table.has(transform) {
            continue;
        }
        for (row, (&entity, agent)) in table.entities().iter().zip(column).enumerate() {
            let left = agent
                .corners
                .get(agent.corner as usize..)
                .unwrap_or_default();
            let (Some(first), Some(&last)) = (left.first(), left.last()) else {
                continue;
            };
            let id = world.id(entity).expect("a table's rows are alive").get();
            let (at, _) = drawn_transforms.position_rotation(index, row);
            let at = at.as_vec3();
            let mut from = if flat {
                Vec3::new(at.x, at.y, 0.0)
            } else {
                Vec3::new(at.x, mesh.floor_under(at).unwrap_or(first.y), at.z)
            };
            for &corner in left {
                line(from, corner, PATHS, id);
                from = corner;
            }
            let ways = if flat {
                [Vec3::X, Vec3::Y, Vec3::NEG_X, Vec3::NEG_Y]
            } else {
                [Vec3::X, Vec3::Z, Vec3::NEG_X, Vec3::NEG_Z]
            };
            let ways = ways.map(|way| last + way * MARK);
            for (i, &point) in ways.iter().enumerate() {
                line(point, ways[(i + 1) % ways.len()], PATHS, id);
            }
        }
    }
}

/// Gives `each` the lines of `field`'s arrows: one every few cells, down the field, on each floor
/// the field reaches there.
///
/// Cells are taken so there are at most about [`ARROWS`] places. Each arrow is centered on its
/// cell and reaches most of the way to the next place.
fn arrows(mesh: &NavMesh, field: &flow::Field, mut each: impl FnMut(Vec3, Vec3)) {
    if field.goal.is_none() {
        return;
    }
    let places = u64::from(mesh.width) * u64::from(mesh.depth);
    let mut stride = 1;
    while places / u64::from(stride * stride) > u64::from(ARROWS) {
        stride += 1;
    }
    let length = stride as f32 * mesh.cell_size * 0.7;
    for z in (stride / 2..mesh.depth).step_by(stride as usize) {
        for x in (stride / 2..mesh.width).step_by(stride as usize) {
            for cell in mesh.column(x, z) {
                let middle = Vec3::new(
                    mesh.min.x + (x as f32 + 0.5) * mesh.cell_size,
                    mesh.height_of(cell.floor),
                    mesh.min.z + (z as f32 + 0.5) * mesh.cell_size,
                );
                let flow::Way::Down(way) = field.way(mesh, middle) else {
                    continue;
                };
                let way = Vec3::new(way.x, 0.0, way.y) * length;
                let (tail, head) = (middle - way * 0.5, middle + way * 0.5);
                each(tail, head);
                let side = Vec3::new(-way.z, 0.0, way.x) * 0.25;
                each(head, head - way * 0.35 + side);
                each(head, head - way * 0.35 - side);
            }
        }
    }
}

/// Gives `each` the lines outlining polygon `polygon`.
///
/// The lines run along each edge from grid corner to grid corner, at the cells' floors. Between two
/// cells, a line is halfway between their floors. A run rising evenly, such as a flat floor or
/// ramp, is one line.
fn outline(mesh: &NavMesh, polygon: u32, mut each: impl FnMut(Vec3, Vec3)) {
    let rect = mesh.polygons[polygon as usize];
    let floor = |x: u32, z: u32| {
        let cells = mesh.column(x, z).iter();
        let floor = cells
            .filter(|cell| cell.polygon == polygon)
            .map(|cell| cell.floor);
        i32::from(
            floor
                .min()
                .expect("a polygon holds a cell in each of its columns"),
        )
    };
    let (x, z, width, depth) = (rect.x, rect.z, rect.width, rect.depth);
    // Each edge, -X, +Z, +X and -Z: its length in cells, and its cell and grid corner at a step.
    for edge in 0..4 {
        let length = if edge % 2 == 0 { depth } else { width };
        let cell = |k: u32| match edge {
            0 => (x, z + k),
            1 => (x + k, z + depth - 1),
            2 => (x + width - 1, z + k),
            _ => (x + k, z),
        };
        let corner = |k: u32| match edge {
            0 => [x, z + k],
            1 => [x + k, z + depth],
            2 => [x + width, z + k],
            _ => [x + k, z],
        };
        // Twice the floor at each grid corner along the edge, in levels, so halves are whole.
        let twice = |k: u32| {
            let below = |k: u32| {
                let (x, z) = cell(k);
                floor(x, z)
            };
            match k {
                0 => 2 * below(0),
                k if k == length => 2 * below(length - 1),
                k => below(k - 1) + below(k),
            }
        };
        let point = |k: u32, twice: i32| {
            let across = mesh.corner(corner(k));
            let y = mesh.min.y + twice as f32 * 0.5 * mesh.cell_height;
            Vec3::new(across.x, y, across.y)
        };
        let (mut start, mut start_twice) = (0, twice(0));
        let mut last = start_twice;
        let mut rise = None;
        for k in 1..=length {
            let height = twice(k);
            let step = height - last;
            match rise {
                None => rise = Some(step),
                Some(rise_by) if rise_by == step => {}
                Some(_) => {
                    each(point(start, start_twice), point(k - 1, last));
                    (start, start_twice) = (k - 1, last);
                    rise = Some(step);
                }
            }
            last = height;
        }
        each(point(start, start_twice), point(length, last));
    }
}
