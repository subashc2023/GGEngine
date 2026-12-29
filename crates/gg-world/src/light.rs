//! Lights: the component that lights a world's models, and the spatial index that gathers a
//! frame's lights from the world.

use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};
use std::mem;

use gg_core::math::{DVec3, Vec3};
use gg_renderer::{Projection, RenderLight, RenderLightKind, Viewpoint};

use crate::ecs::hasher::Mixed;
use crate::ecs::marked_since;
use crate::interpolation::{DrawnTransforms, Past};
use crate::placed::Placements;
use crate::{Component, Entity, Parent, Reflect, Transform, World};

/// Side length of a fine cell in each of the six spatial grid levels, in world units.
///
/// A finite local light with range `r` goes into the first level where `r <= CELL_SIZES[level]`,
/// so any light in level `L` reaches at most one fine cell past its own.
const CELL_SIZES: [f64; 6] = [8.0, 32.0, 128.0, 512.0, 2048.0, 8192.0];

/// Fine cells along each axis per super-cell (`1 << 3 = 8`, so 8×8×8 fine cells).
const SUPER_SHIFT: i32 = 3;

/// Largest fine-cell coordinate magnitude indexed in the grid.
///
/// Lights past this coordinate fall back to `large`, avoiding `i32` overflow and saturation.
const MAX_CELL_COORD: i32 = i32::MAX / 4;

/// Local light count at or below which [`Lit::collect`] scans entries directly instead of walking
/// super-cells.
const SMALL_LOCAL_THRESHOLD: usize = 256;

/// Target local light count before distance-band early-out activates in [`Lit::collect`].
const COLLECT_LOCAL_TARGET: usize = 4096;

/// Hard cap on local lights emitted by one [`Lit::collect`] call.
const COLLECT_LOCAL_HARD_CAP: usize = 8192;

/// Multiplicative distance margin past the 4096th local light kept for renderer hysteresis.
const COLLECT_HYSTERESIS_SCALE: f32 = 1.18;

/// Additive distance margin past the 4096th local light kept for renderer hysteresis.
const COLLECT_HYSTERESIS_ABS: f32 = 2.4;

/// Sentinel for an absent entry or cell index in intrusive lists.
const NONE: u32 = u32::MAX;

/// How a [`Light`] shines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum LightKind {
    /// Shines all one way along the entity's -Z, like the sun.
    ///
    /// Its intensity is in lux: what reaches a surface facing it, at any position. Under an image
    /// sky with a sun, it gives way to that sun; see [`Sky::Image`](crate::Sky::Image).
    #[default]
    Directional,
    /// Shines from the entity, every way alike. Its intensity is in candela, falling with the
    /// square of distance.
    Point,
    /// Shines from the entity in a cone round -Z.
    ///
    /// It is full inside the inner angle and fades to nothing at the outer angle. Its intensity is
    /// in candela, like a point light's.
    Spot,
}

/// A KHR_lights_punctual light.
///
/// It lights the world's models from where its entity draws, facing the way the entity faces.
/// Ancestors carry it.
///
/// - Materials shade by every light each frame, following glTF's metallic-roughness model, scaled
///   by the environment's exposure. A frame keeps at most 4,096 lights: past that, the shadows'
///   caster, then directional lights, then those nearest the view.
/// - Without lights, models draw unlit in base colors.
/// - An entity with a light but no [`Transform`] lights nothing.
/// - A model's nodes have the lights its file gives them.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Light {
    /// How it shines: directional, from a point, or as a spot.
    pub kind: LightKind,
    /// Its color, in linear RGB.
    #[reflect(color, default = Vec3::ONE)]
    pub color: Vec3,
    /// Lux for a directional light, candela for the rest.
    ///
    /// The default is 100,000: a sunny day. An [`Environment`]'s default exposure suits that.
    ///
    /// [`Environment`]: crate::Environment
    #[reflect(min = 0.0, default = 100_000.0)]
    pub intensity: f32,
    /// Reach of a point or spot light in world units. Its falloff eases to zero there. `None`
    /// means as far as the falloff goes.
    pub range: Option<f32>,
    /// Angle from -Z within which a spot is at full strength. It is at most the outer cone's
    /// angle: a larger one counts as that.
    #[reflect(degrees, min = 0.0, default = 0.0)]
    pub inner_cone: f32,
    /// Angle from -Z where a spot fades to nothing. It is at most a quarter turn: a larger one
    /// counts as that.
    #[reflect(degrees, min = 0.0, default = FRAC_PI_4)]
    pub outer_cone: f32,
    /// Whether it casts shadows.
    ///
    /// Opaque things between the light and a model shade the model, out to the shadow distance.
    ///
    /// Of directional lights, only a world's brightest casts them. Of point and spot lights, those
    /// that light the view most do, about 160 at the lowest shadow quality and 256 at the rest.
    /// One that holds still costs little, as its shadow is kept, and one that moves is drawn anew
    /// each frame.
    #[reflect(default = true)]
    pub shadows: bool,
    /// Shadow reach ahead of the camera in world units.
    ///
    /// A directional light's are less sharp for a farther reach, because its shadow maps spread
    /// wider. Past it, to ten times as far, large things that hold still cast coarse ones. A point
    /// or spot light casts while anything it lights is this near the camera, fading over the last
    /// tenth.
    #[reflect(min = 0.0, default = 100.0)]
    pub shadow_distance: f32,
    /// Radius of the sphere a point or spot light shines from, in world units, like a lamp's bulb.
    /// 0 shines from a point.
    ///
    /// A larger one softens its shadows and widens its highlights, and its intensity stays the
    /// same. Nothing inside the sphere shades its light or is lit by it, so a bulb's own mesh
    /// doesn't shut it in. Its transform's scale doesn't scale it.
    ///
    /// A light of a glTF model gets its bulb's as the model loads (gg-engine's
    /// `Context::add_model`).
    #[reflect(min = 0.0, default = 0.0)]
    pub radius: f32,
    /// How wide a directional light looks from the world: the angle its disk spans. The sun spans
    /// 0.53 degrees. 0 shines all one way.
    ///
    /// A larger one softens its shadows with distance and widens its highlights. Its intensity
    /// stays the same. An image sky's sun takes its angle from the image.
    #[reflect(degrees, min = 0.0, default = 0.0)]
    pub angle: f32,
}

impl Default for Light {
    /// A white directional light as bright as the sun on a sunny day, casting shadows 100 units
    /// ahead of the camera.
    fn default() -> Self {
        Self {
            kind: LightKind::Directional,
            color: Vec3::ONE,
            intensity: 100_000.0,
            range: None,
            inner_cone: 0.0,
            outer_cone: FRAC_PI_4,
            shadows: true,
            shadow_distance: 100.0,
            radius: 0.0,
            angle: 0.0,
        }
    }
}

impl Light {
    /// Resolves kind, scaled linear color, range, shadow distance and size as the renderer takes
    /// them.
    fn resolved(&self) -> (RenderLightKind, Vec3, Option<f32>, Option<f32>, f32) {
        // KHR_lights_punctual keeps a spot's angles to 0 <= inner < outer <= a quarter turn. The
        // renderer also keeps them apart once inner reaches outer.
        // A NaN is no angle.
        let angle = |angle: f32, most: f32| match angle.is_nan() {
            true => 0.0,
            false => angle.clamp(0.0, most),
        };
        let outer = angle(self.outer_cone, FRAC_PI_2);
        let size = match self.kind {
            LightKind::Directional => (self.angle * 0.5).min(FRAC_PI_2),
            LightKind::Point | LightKind::Spot => self.radius,
        };
        // A NaN, too, is no size.
        let size = if size > 0.0 && size.is_finite() {
            size
        } else {
            0.0
        };
        let kind = match self.kind {
            LightKind::Directional => RenderLightKind::Directional,
            LightKind::Point => RenderLightKind::Point,
            LightKind::Spot => RenderLightKind::Spot {
                inner: angle(self.inner_cone, outer),
                outer,
            },
        };
        (
            kind,
            self.color.max(Vec3::ZERO) * self.intensity.max(0.0),
            self.range,
            self.shadows.then_some(self.shadow_distance),
            size,
        )
    }

    /// Returns the light the renderer shades with, at `position` from the frame's origin, along
    /// `direction`.
    #[cfg(test)]
    fn lit(&self, position: Vec3, direction: Vec3) -> RenderLight {
        let (kind, color, range, shadow_distance, size) = self.resolved();
        RenderLight {
            kind,
            position,
            direction,
            color,
            range,
            shadow_distance,
            size,
        }
    }
}

/// View frustum half-spaces in `f64` world space, with unit inward normals.
///
/// A point `p` lies inside the frustum when `normal.dot(p) + d >= 0.0` for all active planes.
/// Perspective views use 5 planes (no far plane); orthographic views use 6 planes and carry their
/// exact world-space bounding box.
#[derive(Clone, Copy, Debug)]
pub struct FrustumPlanes {
    planes: [(DVec3, f64); 6],
    count: u8,
    aabb: Option<[DVec3; 2]>,
}

impl FrustumPlanes {
    /// Builds world-space frustum planes from `viewpoint` and `aspect` (width over height).
    ///
    /// Degenerate or non-finite inputs produce an empty plane set that intersects everything.
    pub fn from_viewpoint(viewpoint: &Viewpoint, aspect: f32) -> Self {
        let empty = Self {
            planes: [(DVec3::ZERO, 0.0); 6],
            count: 0,
            aabb: None,
        };
        let aspect = f64::from(aspect);
        let pos = viewpoint.position;
        if !pos.is_finite()
            || !aspect.is_finite()
            || aspect <= 0.0
            || !viewpoint.projection.projects()
        {
            return empty;
        }
        let rot = viewpoint.rotation.as_dquat();
        if !rot.is_finite() || rot.length_squared() <= 0.0 {
            return empty;
        }
        let rot = rot.normalize();
        let right = rot * DVec3::X;
        let up = rot * DVec3::Y;
        let forward = rot * DVec3::NEG_Z;

        match viewpoint.projection {
            Projection::Perspective { fov, near } => {
                let half_y = gg_core::math::libm::tan(f64::from(fov) * 0.5);
                let half_x = half_y * aspect;
                if !half_x.is_finite() || !half_y.is_finite() {
                    return empty;
                }
                let near = f64::from(near);
                let n_left = (right + forward * half_x).normalize();
                let n_right = (-right + forward * half_x).normalize();
                let n_bottom = (up + forward * half_y).normalize();
                let n_top = (-up + forward * half_y).normalize();
                Self {
                    planes: [
                        (forward, -forward.dot(pos) - near),
                        (n_left, -n_left.dot(pos)),
                        (n_right, -n_right.dot(pos)),
                        (n_bottom, -n_bottom.dot(pos)),
                        (n_top, -n_top.dot(pos)),
                        (DVec3::ZERO, 0.0),
                    ],
                    count: 5,
                    aabb: None,
                }
            }
            Projection::Orthographic { height, near, far } => {
                let half_y = f64::from(height) * 0.5;
                let half_x = half_y * aspect;
                let (near, far) = (f64::from(near.min(far)), f64::from(near.max(far)));
                let half_z = (far - near) * 0.5;
                let center = pos + forward * ((near + far) * 0.5);
                let extent = right.abs() * half_x + up.abs() * half_y + forward.abs() * half_z;
                let min = center - extent;
                let max = center + extent;
                let aabb = (min.is_finite() && max.is_finite()).then_some([min, max]);
                Self {
                    planes: [
                        (forward, -forward.dot(pos) - near),
                        (-forward, forward.dot(pos) + far),
                        (right, -right.dot(pos) + half_x),
                        (-right, right.dot(pos) + half_x),
                        (up, -up.dot(pos) + half_y),
                        (-up, up.dot(pos) + half_y),
                    ],
                    count: 6,
                    aabb,
                }
            }
        }
    }

    /// Whether a sphere at `center` with `radius` intersects this frustum.
    pub fn intersects_sphere(&self, center: DVec3, radius: f64) -> bool {
        if !center.is_finite() || !radius.is_finite() {
            return true;
        }
        let r = radius.max(0.0);
        for &(normal, d) in &self.planes[..usize::from(self.count)] {
            if normal.dot(center) + d < -r {
                return false;
            }
        }
        true
    }

    /// Whether an axis-aligned box `[min, max]` lies within `expand` of this frustum.
    pub fn intersects_aabb(&self, min: DVec3, max: DVec3, expand: f64) -> bool {
        if !min.is_finite() || !max.is_finite() || !expand.is_finite() {
            return true;
        }
        let expand = expand.max(0.0);
        if let Some([fmin, fmax]) = self.aabb
            && ((max + DVec3::splat(expand)).cmplt(fmin).any()
                || (min - DVec3::splat(expand)).cmpgt(fmax).any())
        {
            return false;
        }
        for &(normal, d) in &self.planes[..usize::from(self.count)] {
            let p = DVec3::select(normal.cmpge(DVec3::ZERO), max, min);
            if normal.dot(p) + d < -expand {
                return false;
            }
        }
        true
    }
}

/// Spatial query passed to [`Lit::collect`].
#[derive(Clone, Copy, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum LightQuery {
    /// Culls finite local lights outside `frustum` expanded by `expand`, prioritizing nearest to
    /// `eye` when the scene exceeds the local target.
    Frustum {
        frustum: FrustumPlanes,
        expand: f64,
        eye: DVec3,
    },
    /// Keeps lights in all directions without frustum culling, prioritizing nearest to `eye` when
    /// the scene exceeds the local target.
    Unbounded { eye: DVec3 },
}

/// Where an indexed [`LightEntry`] lives in [`Lit`].
#[derive(Clone, Copy, Debug)]
enum Bucket {
    /// Index inside `Lit::directional`.
    Directional { pos: u32 },
    /// Index inside `Lit::unbounded`.
    Unbounded { pos: u32 },
    /// Index inside `Lit::large`.
    Large { pos: u32 },
    /// Intrusive doubly-linked node inside a level's fine cell.
    Grid {
        level: u8,
        cell: u32,
        prev: u32,
        next: u32,
    },
}

/// Classification target for a light before linking it into a [`Bucket`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetBucket {
    Directional,
    Unbounded,
    Large,
    Grid { level: u8, coord: [i32; 3] },
}

/// One live `(Light, Transform)` entity kept in [`Lit`]'s world-space index.
#[derive(Clone, Copy, Debug)]
struct LightEntry {
    entity: Entity,
    table: u32,
    row: u32,
    world_pos: DVec3,
    direction: Vec3,
    color: Vec3,
    kind: RenderLightKind,
    range: Option<f32>,
    shadow_distance: Option<f32>,
    size: f32,
    bucket: Bucket,
    stamp: u32,
}

/// A fine cell in one level of the 2-level spatial grid.
#[derive(Clone, Copy, Debug)]
struct FineCell {
    coord: [i32; 3],
    /// Head of the intrusive doubly-linked list of light entry indices (`NONE` when empty).
    head: u32,
    count: u32,
    /// Owning super-cell index in `GridLevel::super_cells` (`NONE` when free).
    super_cell: u32,
    /// Intrusive links within owning `SuperCell::fine_head`.
    super_prev: u32,
    super_next: u32,
}

/// An 8×8×8 coarse super-cell grouping active [`FineCell`]s at one level.
#[derive(Clone, Copy, Debug)]
struct SuperCell {
    coord: [i32; 3],
    /// Head of the intrusive doubly-linked list of active fine-cell indices.
    fine_head: u32,
    light_count: u32,
}

/// One scale level of [`Lit`]'s 2-level spatial grid.
#[derive(Default)]
struct GridLevel {
    fine_cells: Vec<FineCell>,
    free_fine: Vec<u32>,
    fine_map: HashMap<[i32; 3], u32, Mixed>,
    super_cells: Vec<SuperCell>,
    super_map: HashMap<[i32; 3], u32, Mixed>,
}

impl GridLevel {
    fn clear(&mut self) {
        self.fine_cells.clear();
        self.free_fine.clear();
        self.fine_map.clear();
        self.super_cells.clear();
        self.super_map.clear();
    }
}

/// The world's lights kept in an incremental world-space spatial index between frames.
///
/// Syncing updates only lights that joined, left, changed or moved since the previous frame.
/// Collecting culls local lights against the view frustum and caps distant lights while keeping
/// steady-state allocations at zero.
#[derive(Default)]
pub struct Lit {
    /// Cached output for [`Self::find`] and [`Self::lights`].
    lights: Vec<RenderLight>,
    /// World serial, types revision, and change tick at the last [`Self::sync`]; `None` before the
    /// first.
    seen: Option<(u64, u64, u64)>,
    /// Tracked `(Light, Transform)` tables from the last sync: `(table_idx, removals, len)`.
    tracked_tables: Vec<(usize, u64, usize)>,
    entries: Vec<LightEntry>,
    by_entity: HashMap<Entity, u32, Mixed>,
    directional: Vec<u32>,
    unbounded: Vec<u32>,
    large: Vec<u32>,
    levels: [GridLevel; CELL_SIZES.len()],
    /// Lights that were interpolating or `instead`-overridden last frame and may settle this frame.
    prev_moving: Vec<Entity>,
    /// Lights interpolating or `instead`-overridden this frame.
    next_moving: Vec<Entity>,
    /// Monotonic stamp deduplicating entry updates within a single [`Self::sync`].
    sync_stamp: u32,
    /// Scratch for canonical `(table, row)` sorting before emitting into `out`.
    collect_order: Vec<(u64, u32)>,
    /// Scratch holding surviving super-cells: `(min_gap, level, super_idx)`.
    super_scratch: Vec<(f32, u8, u32)>,
    /// Scratch holding distance-ranked local light candidates: `(gap, entry_idx)`.
    cand_scratch: Vec<(f32, u32)>,
}

impl Lit {
    /// The lights as last gathered by [`Self::find`].
    pub fn lights(&self) -> &[RenderLight] {
        &self.lights
    }

    /// Whether the synced world holds no light entities at all.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Synchronizes the spatial index with `world` for `alpha`, `past`, `placed` and `started`.
    ///
    /// `started` is the latest tick's change tick. Positions are stored in `f64` world space, so
    /// floating-origin shifts never rebuild or mutate the index.
    pub fn sync(
        &mut self,
        world: &World,
        past: &Past,
        placed: &Placements,
        alpha: f32,
        started: u64,
    ) {
        let _zone = gg_core::zone!();
        let serial = world.serial();
        let types_rev = world.types_revision();
        let now_tick = world.change_tick();
        let prev_seen = self.seen.replace((serial, types_rev, now_tick));

        let (Some(light_id), Some(transform_id)) =
            (world.component::<Light>(), world.component::<Transform>())
        else {
            self.clear_index();
            self.tracked_tables.clear();
            self.prev_moving.clear();
            self.next_moving.clear();
            return;
        };
        let Some(drawn_transforms) = DrawnTransforms::new(world, past, placed, alpha, DVec3::ZERO)
        else {
            self.clear_index();
            self.tracked_tables.clear();
            self.prev_moving.clear();
            self.next_moving.clear();
            return;
        };
        let parent_id = world.component::<Parent>();

        let mut full_rebuild = !matches!(
            prev_seen,
            Some((last_serial, last_types_rev, last_tick))
                if last_serial == serial && last_types_rev == types_rev && now_tick >= last_tick
        );
        let last_tick = prev_seen.map_or(0, |(_, _, tick)| tick);
        let mut had_removals = false;

        if !full_rebuild {
            let tables = world.tables();
            for &(table_idx, prev_removals, prev_len) in &self.tracked_tables {
                let Some(table) = tables.get(table_idx) else {
                    full_rebuild = true;
                    break;
                };
                if !table.has(light_id) || !table.has(transform_id) {
                    full_rebuild = true;
                    break;
                }
                let cur_removals = table.removals();
                let cur_len = table.entities().len();
                if cur_removals < prev_removals
                    || (cur_removals == prev_removals && cur_len < prev_len)
                    || table.joined().all_since(last_tick)
                {
                    full_rebuild = true;
                    break;
                }
                if cur_removals > prev_removals {
                    had_removals = true;
                }
            }
        }

        if !full_rebuild {
            let tables = world.tables();
            for &table_u32 in world.tables_with(light_id) {
                let table = &tables[table_u32 as usize];
                if table.has(transform_id) && table.joined().all_since(last_tick) {
                    full_rebuild = true;
                    break;
                }
            }
        }

        let stamp = self.next_stamp();
        self.next_moving.clear();

        if full_rebuild {
            self.clear_index();
            self.prev_moving.clear();
            let tables = world.tables();
            for &table_u32 in world.tables_with(light_id) {
                let table_idx = table_u32 as usize;
                let table = &tables[table_idx];
                if !table.has(transform_id) {
                    continue;
                }
                let entities = table.entities();
                let lights = table.column::<Light>(light_id).expect("it has lights");
                let is_child = parent_id.is_some_and(|id| table.has(id));
                let blends = alpha < 1.0 && past.from(world, table_idx).is_some();
                let transform_marks = table.changed(transform_id).expect("it has transforms");
                let instead = past.instead_of(table_idx);
                let mut instead_cursor = 0;

                for (row, (&entity, light)) in entities.iter().zip(lights).enumerate() {
                    let row_u32 = u32::try_from(row).expect("fewer than 2^32 rows");
                    self.insert_entry(
                        entity,
                        (table_u32, row_u32),
                        light,
                        &drawn_transforms,
                        stamp,
                    );
                    if is_child {
                        if placed.is_moving(entity) {
                            self.next_moving.push(entity);
                        }
                    } else {
                        while instead_cursor < instead.len() && instead[instead_cursor].1 < row_u32
                        {
                            instead_cursor += 1;
                        }
                        let in_instead =
                            instead_cursor < instead.len() && instead[instead_cursor].1 == row_u32;
                        let blending =
                            blends && (started == 0 || transform_marks.row(row) >= started);
                        if in_instead || blending {
                            self.next_moving.push(entity);
                        }
                    }
                }
            }
            mem::swap(&mut self.prev_moving, &mut self.next_moving);
        } else {
            if had_removals {
                let tables = world.tables();
                for idx in (0..self.entries.len()).rev() {
                    let entity = self.entries[idx].entity;
                    match world.table_row(entity) {
                        Some((table_u32, row_u32)) => {
                            let table = &tables[table_u32 as usize];
                            if table.has(light_id) && table.has(transform_id) {
                                self.entries[idx].table = table_u32;
                                self.entries[idx].row = row_u32;
                            } else {
                                self.remove_entry(idx as u32);
                            }
                        }
                        None => self.remove_entry(idx as u32),
                    }
                }
            }

            let tables = world.tables();
            let mut has_child_lights = false;

            for &table_u32 in world.tables_with(light_id) {
                let table_idx = table_u32 as usize;
                let table = &tables[table_idx];
                if !table.has(transform_id) {
                    continue;
                }
                let entities = table.entities();
                let len = entities.len();
                let is_child = parent_id.is_some_and(|id| table.has(id));
                if is_child && len > 0 {
                    has_child_lights = true;
                }
                if len == 0 {
                    continue;
                }

                let lights = table.column::<Light>(light_id).expect("it has lights");
                let joined = table.joined();
                let changed_light = table.changed(light_id).expect("it has lights");
                let changed_transform = table.changed(transform_id).expect("it has transforms");
                let changed_parent = parent_id.and_then(|id| table.changed(id));

                let any_marked = joined.since(last_tick)
                    || changed_light.since(last_tick)
                    || changed_transform.since(last_tick)
                    || changed_parent.is_some_and(|marks| marks.since(last_tick));
                if any_marked {
                    if let Some(cp) = changed_parent {
                        let marks = [joined, changed_light, changed_transform, cp];
                        for row in marked_since(&marks, len, last_tick) {
                            let row_u32 = u32::try_from(row).expect("fewer than 2^32 rows");
                            self.upsert_entry(
                                entities[row],
                                (table_u32, row_u32),
                                &lights[row],
                                &drawn_transforms,
                                stamp,
                            );
                        }
                    } else {
                        let marks = [joined, changed_light, changed_transform];
                        for row in marked_since(&marks, len, last_tick) {
                            let row_u32 = u32::try_from(row).expect("fewer than 2^32 rows");
                            self.upsert_entry(
                                entities[row],
                                (table_u32, row_u32),
                                &lights[row],
                                &drawn_transforms,
                                stamp,
                            );
                        }
                    }
                }

                if !is_child {
                    for &(_, row_u32, _) in past.instead_of(table_idx) {
                        let row = row_u32 as usize;
                        if row < len {
                            let entity = entities[row];
                            self.next_moving.push(entity);
                            self.upsert_entry(
                                entity,
                                (table_u32, row_u32),
                                &lights[row],
                                &drawn_transforms,
                                stamp,
                            );
                        }
                    }
                    let blends = alpha < 1.0 && past.from(world, table_idx).is_some();
                    if blends {
                        if started == 0 {
                            for (row, (&entity, light)) in entities.iter().zip(lights).enumerate() {
                                let row_u32 = u32::try_from(row).expect("fewer than 2^32 rows");
                                self.next_moving.push(entity);
                                self.upsert_entry(
                                    entity,
                                    (table_u32, row_u32),
                                    light,
                                    &drawn_transforms,
                                    stamp,
                                );
                            }
                        } else if changed_transform.since(started - 1) {
                            for row in marked_since(&[changed_transform], len, started - 1) {
                                let row_u32 = u32::try_from(row).expect("fewer than 2^32 rows");
                                let entity = entities[row];
                                self.next_moving.push(entity);
                                self.upsert_entry(
                                    entity,
                                    (table_u32, row_u32),
                                    &lights[row],
                                    &drawn_transforms,
                                    stamp,
                                );
                            }
                        }
                    }
                }
            }

            if has_child_lights {
                for &entity in placed.changed() {
                    if let Some(&entry_idx) = self.by_entity.get(&entity) {
                        if self.entries[entry_idx as usize].stamp == stamp {
                            continue;
                        }
                        let (table_u32, row_u32) = {
                            let e = &self.entries[entry_idx as usize];
                            (e.table, e.row)
                        };
                        let lights = tables[table_u32 as usize]
                            .column::<Light>(light_id)
                            .expect("it has lights");
                        self.update_entry(
                            entry_idx,
                            (table_u32, row_u32),
                            &lights[row_u32 as usize],
                            &drawn_transforms,
                            stamp,
                        );
                    }
                }
                for &entity in placed.moving() {
                    if let Some(&entry_idx) = self.by_entity.get(&entity) {
                        self.next_moving.push(entity);
                        if self.entries[entry_idx as usize].stamp == stamp {
                            continue;
                        }
                        let (table_u32, row_u32) = {
                            let e = &self.entries[entry_idx as usize];
                            (e.table, e.row)
                        };
                        let lights = tables[table_u32 as usize]
                            .column::<Light>(light_id)
                            .expect("it has lights");
                        self.update_entry(
                            entry_idx,
                            (table_u32, row_u32),
                            &lights[row_u32 as usize],
                            &drawn_transforms,
                            stamp,
                        );
                    }
                }
            }

            if !self.prev_moving.is_empty() {
                let mut prev_moving = mem::take(&mut self.prev_moving);
                for &entity in &prev_moving {
                    if let Some(&entry_idx) = self.by_entity.get(&entity) {
                        if self.entries[entry_idx as usize].stamp == stamp {
                            continue;
                        }
                        let (table_u32, row_u32) = {
                            let e = &self.entries[entry_idx as usize];
                            (e.table, e.row)
                        };
                        let lights = tables[table_u32 as usize]
                            .column::<Light>(light_id)
                            .expect("it has lights");
                        self.update_entry(
                            entry_idx,
                            (table_u32, row_u32),
                            &lights[row_u32 as usize],
                            &drawn_transforms,
                            stamp,
                        );
                    }
                }
                prev_moving.clear();
                self.prev_moving = mem::replace(&mut self.next_moving, prev_moving);
            } else {
                mem::swap(&mut self.prev_moving, &mut self.next_moving);
            }
        }

        self.tracked_tables.clear();
        let tables = world.tables();
        for &table_u32 in world.tables_with(light_id) {
            let table_idx = table_u32 as usize;
            let table = &tables[table_idx];
            if table.has(transform_id) {
                self.tracked_tables
                    .push((table_idx, table.removals(), table.entities().len()));
            }
        }
    }

    /// Collects visible lights relative to `origin` into `out`, sorted by canonical `(table, row)`.
    ///
    /// `None` emits every indexed light without culling or distance capping. `Some(query)` always
    /// keeps directional and unbounded lights, culls finite local lights when `query` is a
    /// frustum, and caps dense scenes to the nearest distance band around `4,096` lights (at most
    /// `8,192` local lights).
    pub fn collect(
        &mut self,
        origin: DVec3,
        query: Option<LightQuery>,
        out: &mut Vec<RenderLight>,
    ) {
        let _zone = gg_core::zone!();
        out.clear();
        self.collect_order.clear();

        let Some(query) = query else {
            for (idx, entry) in self.entries.iter().enumerate() {
                self.collect_order.push((canonical_key(entry), idx as u32));
            }
            self.emit_sorted(origin, out);
            return;
        };

        for &idx in &self.directional {
            self.collect_order
                .push((canonical_key(&self.entries[idx as usize]), idx));
        }
        for &idx in &self.unbounded {
            self.collect_order
                .push((canonical_key(&self.entries[idx as usize]), idx));
        }

        let local_count = self.entries.len() - self.directional.len() - self.unbounded.len();
        if local_count == 0 {
            self.emit_sorted(origin, out);
            return;
        }

        let (frustum_expand, eye) = match query {
            LightQuery::Frustum {
                frustum,
                expand,
                eye,
            } => (Some((frustum, expand.max(0.0))), eye),
            LightQuery::Unbounded { eye } => (None, eye),
        };

        if local_count <= SMALL_LOCAL_THRESHOLD
            || (frustum_expand.is_none() && local_count <= COLLECT_LOCAL_TARGET)
        {
            for (idx, entry) in self.entries.iter().enumerate() {
                if matches!(
                    entry.bucket,
                    Bucket::Directional { .. } | Bucket::Unbounded { .. }
                ) {
                    continue;
                }
                if let Some((frustum, expand)) = frustum_expand {
                    let r = f64::from(entry.range.unwrap_or(0.0));
                    if !frustum.intersects_sphere(entry.world_pos, r + expand) {
                        continue;
                    }
                }
                self.collect_order.push((canonical_key(entry), idx as u32));
            }
            self.emit_sorted(origin, out);
            return;
        }

        self.super_scratch.clear();
        let mut total_grid_lights = 0usize;
        let min_super_i = (-MAX_CELL_COORD) >> SUPER_SHIFT;
        let max_super_i = MAX_CELL_COORD >> SUPER_SHIFT;

        for (level, lvl) in self.levels.iter().enumerate() {
            if lvl.super_cells.is_empty() {
                continue;
            }
            let cell_size = CELL_SIZES[level];
            let super_size = cell_size * f64::from(1 << SUPER_SHIFT);
            let mut probed = false;

            if let Some((frustum, expand)) = frustum_expand
                && let Some([fmin, fmax]) = frustum.aabb
            {
                let pad = expand + cell_size;
                let inv_super = 1.0 / super_size;
                // Subtract 1 from the floored lower super-cell so both exact-multiple boundaries
                // and half-ULP-above rounding cases still probe the adjacent `lo - 1` super-cell;
                // `intersects_aabb` filters out unneeded neighbors cheaply.
                let lo = ((fmin - DVec3::splat(pad)) * inv_super).floor() - DVec3::ONE;
                let hi = ((fmax + DVec3::splat(pad)) * inv_super).floor();
                if lo.is_finite() && hi.is_finite() {
                    let min_f = f64::from(min_super_i);
                    let max_f = f64::from(max_super_i);
                    if hi.x < min_f
                        || hi.y < min_f
                        || hi.z < min_f
                        || lo.x > max_f
                        || lo.y > max_f
                        || lo.z > max_f
                    {
                        continue;
                    }
                    let lo_x = lo.x.max(min_f) as i32;
                    let lo_y = lo.y.max(min_f) as i32;
                    let lo_z = lo.z.max(min_f) as i32;
                    let hi_x = hi.x.min(max_f) as i32;
                    let hi_y = hi.y.min(max_f) as i32;
                    let hi_z = hi.z.min(max_f) as i32;
                    let nx = i64::from(hi_x) - i64::from(lo_x) + 1;
                    let ny = i64::from(hi_y) - i64::from(lo_y) + 1;
                    let nz = i64::from(hi_z) - i64::from(lo_z) + 1;
                    let probe_count = nx.saturating_mul(ny).saturating_mul(nz);
                    if probe_count > 0
                        && probe_count <= 4096
                        && (probe_count as usize) * 2 < lvl.super_cells.len()
                    {
                        probed = true;
                        for sz in lo_z..=hi_z {
                            for sy in lo_y..=hi_y {
                                for sx in lo_x..=hi_x {
                                    let Some(&s_idx) = lvl.super_map.get(&[sx, sy, sz]) else {
                                        continue;
                                    };
                                    let min =
                                        DVec3::new(f64::from(sx), f64::from(sy), f64::from(sz))
                                            * super_size;
                                    let max = min + DVec3::splat(super_size);
                                    if !frustum.intersects_aabb(min, max, pad) {
                                        continue;
                                    }
                                    let gap = super_min_gap(eye, min, max, cell_size);
                                    self.super_scratch.push((gap, level as u8, s_idx));
                                    total_grid_lights +=
                                        lvl.super_cells[s_idx as usize].light_count as usize;
                                }
                            }
                        }
                    }
                }
            }

            if !probed {
                for (s_idx, sc) in lvl.super_cells.iter().enumerate() {
                    let min = DVec3::new(
                        f64::from(sc.coord[0]),
                        f64::from(sc.coord[1]),
                        f64::from(sc.coord[2]),
                    ) * super_size;
                    let max = min + DVec3::splat(super_size);
                    if let Some((frustum, expand)) = frustum_expand
                        && !frustum.intersects_aabb(min, max, expand + cell_size)
                    {
                        continue;
                    }
                    let gap = super_min_gap(eye, min, max, cell_size);
                    self.super_scratch.push((gap, level as u8, s_idx as u32));
                    total_grid_lights += sc.light_count as usize;
                }
            }
        }

        let total_potential = self.large.len() + total_grid_lights;
        if total_potential <= COLLECT_LOCAL_TARGET {
            for &entry_idx in &self.large {
                let entry = &self.entries[entry_idx as usize];
                if let Some((frustum, expand)) = frustum_expand {
                    let r = f64::from(entry.range.unwrap_or(0.0));
                    if !frustum.intersects_sphere(entry.world_pos, r + expand) {
                        continue;
                    }
                }
                self.collect_order.push((canonical_key(entry), entry_idx));
            }
            for &(_, level_u8, s_idx) in &self.super_scratch {
                let level = usize::from(level_u8);
                let cell_size = CELL_SIZES[level];
                let lvl = &self.levels[level];
                let mut fc = lvl.super_cells[s_idx as usize].fine_head;
                while fc != NONE {
                    let cell = &lvl.fine_cells[fc as usize];
                    fc = cell.super_next;
                    if let Some((frustum, expand)) = frustum_expand {
                        let min = DVec3::new(
                            f64::from(cell.coord[0]),
                            f64::from(cell.coord[1]),
                            f64::from(cell.coord[2]),
                        ) * cell_size;
                        let max = min + DVec3::splat(cell_size);
                        if !frustum.intersects_aabb(min, max, expand + cell_size) {
                            continue;
                        }
                    }
                    let mut ei = cell.head;
                    while ei != NONE {
                        let entry = &self.entries[ei as usize];
                        let next = match entry.bucket {
                            Bucket::Grid { next, .. } => next,
                            Bucket::Directional { .. }
                            | Bucket::Unbounded { .. }
                            | Bucket::Large { .. } => unreachable!("grid cell holds grid entry"),
                        };
                        let visible = frustum_expand.is_none_or(|(frustum, expand)| {
                            frustum.intersects_sphere(
                                entry.world_pos,
                                f64::from(entry.range.unwrap_or(0.0)) + expand,
                            )
                        });
                        if visible {
                            self.collect_order.push((canonical_key(entry), ei));
                        }
                        ei = next;
                    }
                }
            }
            self.emit_sorted(origin, out);
            return;
        }

        // Dense scene (> COLLECT_LOCAL_TARGET potential local lights): rank super-cells by their
        // conservative gap lower bound and stop once no remaining super-cell can enter the
        // hysteresis band around the 4096th nearest light.
        self.cand_scratch.clear();
        for &entry_idx in &self.large {
            let entry = &self.entries[entry_idx as usize];
            let r = entry.range.unwrap_or(0.0);
            if let Some((frustum, expand)) = frustum_expand
                && !frustum.intersects_sphere(entry.world_pos, f64::from(r) + expand)
            {
                continue;
            }
            self.cand_scratch
                .push((light_gap(entry.world_pos, r, eye), entry_idx));
        }

        self.super_scratch.sort_unstable_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let entries = &self.entries;
        let cmp_cand = |a: &(f32, u32), b: &(f32, u32)| {
            a.0.total_cmp(&b.0).then_with(|| {
                canonical_key(&entries[a.1 as usize]).cmp(&canonical_key(&entries[b.1 as usize]))
            })
        };

        let mut band = BandState::new();

        if self.cand_scratch.len() >= COLLECT_LOCAL_TARGET {
            band.tighten(&mut self.cand_scratch, cmp_cand);
        }

        for &(min_gap, level_u8, s_idx) in &self.super_scratch {
            if band.below_d4096 > 0
                && min_gap >= band.d_4096
                && self.cand_scratch.len() >= COLLECT_LOCAL_TARGET
            {
                band.tighten(&mut self.cand_scratch, cmp_cand);
            }
            if min_gap > band.effective_cutoff {
                break;
            }
            let level = usize::from(level_u8);
            let cell_size = CELL_SIZES[level];
            let lvl = &self.levels[level];
            let mut fc = lvl.super_cells[s_idx as usize].fine_head;
            while fc != NONE {
                let cell = &lvl.fine_cells[fc as usize];
                fc = cell.super_next;
                let min = DVec3::new(
                    f64::from(cell.coord[0]),
                    f64::from(cell.coord[1]),
                    f64::from(cell.coord[2]),
                ) * cell_size;
                let max = min + DVec3::splat(cell_size);
                if let Some((frustum, expand)) = frustum_expand
                    && !frustum.intersects_aabb(min, max, expand + cell_size)
                {
                    continue;
                }
                if super_min_gap(eye, min, max, cell_size) > band.effective_cutoff {
                    continue;
                }
                let mut ei = cell.head;
                while ei != NONE {
                    let entry = &entries[ei as usize];
                    let next = match entry.bucket {
                        Bucket::Grid { next, .. } => next,
                        Bucket::Directional { .. }
                        | Bucket::Unbounded { .. }
                        | Bucket::Large { .. } => unreachable!("grid cell holds grid entry"),
                    };
                    let r = entry.range.unwrap_or(0.0);
                    let visible = frustum_expand.is_none_or(|(frustum, expand)| {
                        frustum.intersects_sphere(entry.world_pos, f64::from(r) + expand)
                    });
                    if visible {
                        let gap = light_gap(entry.world_pos, r, eye);
                        if gap <= band.effective_cutoff {
                            if gap < band.d_4096 {
                                band.below_d4096 += 1;
                            }
                            self.cand_scratch.push((gap, ei));
                        }
                    }
                    ei = next;
                }
            }
            if (band.band_cutoff.is_infinite() && self.cand_scratch.len() >= COLLECT_LOCAL_TARGET)
                || self.cand_scratch.len() >= COLLECT_LOCAL_HARD_CAP * 2
                || band.below_d4096 >= 1024
            {
                band.tighten(&mut self.cand_scratch, cmp_cand);
            }
        }

        if self.cand_scratch.len() <= COLLECT_LOCAL_TARGET {
            for &(_, idx) in &self.cand_scratch {
                self.collect_order
                    .push((canonical_key(&entries[idx as usize]), idx));
            }
        } else {
            if self.cand_scratch.len() > COLLECT_LOCAL_HARD_CAP {
                self.cand_scratch
                    .select_nth_unstable_by(COLLECT_LOCAL_HARD_CAP - 1, cmp_cand);
                self.cand_scratch.truncate(COLLECT_LOCAL_HARD_CAP);
            }
            self.cand_scratch
                .select_nth_unstable_by(COLLECT_LOCAL_TARGET - 1, cmp_cand);
            let final_d4096 = self.cand_scratch[COLLECT_LOCAL_TARGET - 1].0;
            let final_band = final_d4096 * COLLECT_HYSTERESIS_SCALE + COLLECT_HYSTERESIS_ABS;
            for &(gap, idx) in &self.cand_scratch {
                if gap <= final_band {
                    self.collect_order
                        .push((canonical_key(&entries[idx as usize]), idx));
                }
            }
        }

        self.emit_sorted(origin, out);
    }

    /// Synchronizes with `world` and collects all lights relative to `origin` into [`Self::lights`].
    ///
    /// Keeps existing callers and tests working without view culling.
    pub fn find(
        &mut self,
        world: &World,
        past: &Past,
        placed: &Placements,
        (alpha, origin): (f32, DVec3),
        started: u64,
    ) {
        self.sync(world, past, placed, alpha, started);
        let mut lights = mem::take(&mut self.lights);
        self.collect(origin, None, &mut lights);
        self.lights = lights;
    }

    /// Sorts `self.collect_order` by canonical `(table, row)` and writes `RenderLight`s into `out`.
    fn emit_sorted(&mut self, origin: DVec3, out: &mut Vec<RenderLight>) {
        self.collect_order.sort_unstable_by_key(|&(key, _)| key);
        out.reserve(self.collect_order.len());
        for &(_, entry_idx) in &self.collect_order {
            let e = &self.entries[entry_idx as usize];
            out.push(RenderLight {
                kind: e.kind,
                position: (e.world_pos - origin).as_vec3(),
                direction: e.direction,
                color: e.color,
                range: e.range,
                shadow_distance: e.shadow_distance,
                size: e.size,
            });
        }
    }

    fn clear_index(&mut self) {
        self.entries.clear();
        self.by_entity.clear();
        self.directional.clear();
        self.unbounded.clear();
        self.large.clear();
        for level in &mut self.levels {
            level.clear();
        }
    }

    fn next_stamp(&mut self) -> u32 {
        self.sync_stamp = self.sync_stamp.checked_add(1).unwrap_or_else(|| {
            for entry in &mut self.entries {
                entry.stamp = 0;
            }
            1
        });
        self.sync_stamp
    }

    fn upsert_entry(
        &mut self,
        entity: Entity,
        location: (u32, u32),
        light: &Light,
        drawn_transforms: &DrawnTransforms<'_>,
        stamp: u32,
    ) {
        if let Some(&entry_idx) = self.by_entity.get(&entity) {
            if self.entries[entry_idx as usize].stamp == stamp {
                return;
            }
            self.update_entry(entry_idx, location, light, drawn_transforms, stamp);
        } else {
            self.insert_entry(entity, location, light, drawn_transforms, stamp);
        }
    }

    fn insert_entry(
        &mut self,
        entity: Entity,
        (table, row): (u32, u32),
        light: &Light,
        drawn_transforms: &DrawnTransforms<'_>,
        stamp: u32,
    ) {
        let (world_pos, rotation) =
            drawn_transforms.position_rotation(table as usize, row as usize);
        let direction = rotation * Vec3::NEG_Z;
        let (kind, color, range, shadow_distance, size) = light.resolved();
        let target = classify_bucket(kind, range, world_pos);
        let entry_idx = u32::try_from(self.entries.len()).expect("fewer than 2^32 lights");
        self.entries.push(LightEntry {
            entity,
            table,
            row,
            world_pos,
            direction,
            color,
            kind,
            range,
            shadow_distance,
            size,
            bucket: Bucket::Directional { pos: NONE },
            stamp,
        });
        self.by_entity.insert(entity, entry_idx);
        self.link_bucket(entry_idx, target);
    }

    fn update_entry(
        &mut self,
        entry_idx: u32,
        (table, row): (u32, u32),
        light: &Light,
        drawn_transforms: &DrawnTransforms<'_>,
        stamp: u32,
    ) {
        let (world_pos, rotation) =
            drawn_transforms.position_rotation(table as usize, row as usize);
        let direction = rotation * Vec3::NEG_Z;
        let (kind, color, range, shadow_distance, size) = light.resolved();
        let target = classify_bucket(kind, range, world_pos);

        let same_bucket = {
            let entry = &mut self.entries[entry_idx as usize];
            entry.table = table;
            entry.row = row;
            entry.world_pos = world_pos;
            entry.direction = direction;
            entry.color = color;
            entry.kind = kind;
            entry.range = range;
            entry.shadow_distance = shadow_distance;
            entry.size = size;
            entry.stamp = stamp;

            matches!(
                (entry.bucket, target),
                (Bucket::Directional { .. }, TargetBucket::Directional)
                    | (Bucket::Unbounded { .. }, TargetBucket::Unbounded)
                    | (Bucket::Large { .. }, TargetBucket::Large)
            ) || matches!(
                (entry.bucket, target),
                (
                    Bucket::Grid {
                        level: cur_level,
                        cell,
                        ..
                    },
                    TargetBucket::Grid { level, coord },
                ) if cur_level == level
                    && self.levels[level as usize].fine_cells[cell as usize].coord == coord
            )
        };

        if !same_bucket {
            self.unlink_bucket(entry_idx);
            self.link_bucket(entry_idx, target);
        }
    }

    fn link_bucket(&mut self, entry_idx: u32, target: TargetBucket) {
        match target {
            TargetBucket::Directional => {
                let pos = u32::try_from(self.directional.len()).expect("fewer than 2^32 lights");
                self.directional.push(entry_idx);
                self.entries[entry_idx as usize].bucket = Bucket::Directional { pos };
            }
            TargetBucket::Unbounded => {
                let pos = u32::try_from(self.unbounded.len()).expect("fewer than 2^32 lights");
                self.unbounded.push(entry_idx);
                self.entries[entry_idx as usize].bucket = Bucket::Unbounded { pos };
            }
            TargetBucket::Large => {
                let pos = u32::try_from(self.large.len()).expect("fewer than 2^32 lights");
                self.large.push(entry_idx);
                self.entries[entry_idx as usize].bucket = Bucket::Large { pos };
            }
            TargetBucket::Grid { level, coord } => {
                let lvl = &mut self.levels[level as usize];
                if let Some(&cell_idx) = lvl.fine_map.get(&coord) {
                    let cell = &mut lvl.fine_cells[cell_idx as usize];
                    let old_head = cell.head;
                    cell.head = entry_idx;
                    cell.count += 1;
                    let s_idx = cell.super_cell;
                    lvl.super_cells[s_idx as usize].light_count += 1;
                    if old_head != NONE {
                        set_grid_prev(&mut self.entries[old_head as usize].bucket, entry_idx);
                    }
                    self.entries[entry_idx as usize].bucket = Bucket::Grid {
                        level,
                        cell: cell_idx,
                        prev: NONE,
                        next: old_head,
                    };
                } else {
                    let super_coord = [
                        coord[0] >> SUPER_SHIFT,
                        coord[1] >> SUPER_SHIFT,
                        coord[2] >> SUPER_SHIFT,
                    ];
                    let s_idx = if let Some(&s_idx) = lvl.super_map.get(&super_coord) {
                        s_idx
                    } else {
                        let s_idx =
                            u32::try_from(lvl.super_cells.len()).expect("fewer than 2^32 cells");
                        lvl.super_cells.push(SuperCell {
                            coord: super_coord,
                            fine_head: NONE,
                            light_count: 0,
                        });
                        lvl.super_map.insert(super_coord, s_idx);
                        s_idx
                    };
                    let old_fine_head = lvl.super_cells[s_idx as usize].fine_head;
                    let cell_idx = if let Some(idx) = lvl.free_fine.pop() {
                        lvl.fine_cells[idx as usize] = FineCell {
                            coord,
                            head: entry_idx,
                            count: 1,
                            super_cell: s_idx,
                            super_prev: NONE,
                            super_next: old_fine_head,
                        };
                        idx
                    } else {
                        let idx =
                            u32::try_from(lvl.fine_cells.len()).expect("fewer than 2^32 cells");
                        lvl.fine_cells.push(FineCell {
                            coord,
                            head: entry_idx,
                            count: 1,
                            super_cell: s_idx,
                            super_prev: NONE,
                            super_next: old_fine_head,
                        });
                        idx
                    };
                    if old_fine_head != NONE {
                        lvl.fine_cells[old_fine_head as usize].super_prev = cell_idx;
                    }
                    lvl.super_cells[s_idx as usize].fine_head = cell_idx;
                    lvl.super_cells[s_idx as usize].light_count += 1;
                    lvl.fine_map.insert(coord, cell_idx);
                    self.entries[entry_idx as usize].bucket = Bucket::Grid {
                        level,
                        cell: cell_idx,
                        prev: NONE,
                        next: NONE,
                    };
                }
            }
        }
    }

    fn unlink_bucket(&mut self, entry_idx: u32) {
        let bucket = self.entries[entry_idx as usize].bucket;
        match bucket {
            Bucket::Directional { pos } => {
                self.directional.swap_remove(pos as usize);
                if (pos as usize) < self.directional.len() {
                    let moved = self.directional[pos as usize];
                    self.entries[moved as usize].bucket = Bucket::Directional { pos };
                }
            }
            Bucket::Unbounded { pos } => {
                self.unbounded.swap_remove(pos as usize);
                if (pos as usize) < self.unbounded.len() {
                    let moved = self.unbounded[pos as usize];
                    self.entries[moved as usize].bucket = Bucket::Unbounded { pos };
                }
            }
            Bucket::Large { pos } => {
                self.large.swap_remove(pos as usize);
                if (pos as usize) < self.large.len() {
                    let moved = self.large[pos as usize];
                    self.entries[moved as usize].bucket = Bucket::Large { pos };
                }
            }
            Bucket::Grid {
                level,
                cell: cell_idx,
                prev,
                next,
            } => {
                let lvl = &mut self.levels[level as usize];
                if prev == NONE {
                    lvl.fine_cells[cell_idx as usize].head = next;
                } else {
                    set_grid_next(&mut self.entries[prev as usize].bucket, next);
                }
                if next != NONE {
                    set_grid_prev(&mut self.entries[next as usize].bucket, prev);
                }
                let cell = &mut lvl.fine_cells[cell_idx as usize];
                cell.count -= 1;
                let s_idx = cell.super_cell;
                lvl.super_cells[s_idx as usize].light_count -= 1;
                if cell.count == 0 {
                    let coord = cell.coord;
                    let sp = cell.super_prev;
                    let sn = cell.super_next;
                    cell.head = NONE;
                    cell.super_cell = NONE;
                    cell.super_prev = NONE;
                    cell.super_next = NONE;
                    lvl.fine_map.remove(&coord);
                    lvl.free_fine.push(cell_idx);

                    if sp == NONE {
                        lvl.super_cells[s_idx as usize].fine_head = sn;
                    } else {
                        lvl.fine_cells[sp as usize].super_next = sn;
                    }
                    if sn != NONE {
                        lvl.fine_cells[sn as usize].super_prev = sp;
                    }

                    if lvl.super_cells[s_idx as usize].fine_head == NONE {
                        debug_assert_eq!(lvl.super_cells[s_idx as usize].light_count, 0);
                        let super_coord = lvl.super_cells[s_idx as usize].coord;
                        lvl.super_map.remove(&super_coord);
                        lvl.super_cells.swap_remove(s_idx as usize);
                        if (s_idx as usize) < lvl.super_cells.len() {
                            let moved_coord = lvl.super_cells[s_idx as usize].coord;
                            *lvl.super_map
                                .get_mut(&moved_coord)
                                .expect("moved super-cell is in map") = s_idx;
                            let mut fc = lvl.super_cells[s_idx as usize].fine_head;
                            while fc != NONE {
                                lvl.fine_cells[fc as usize].super_cell = s_idx;
                                fc = lvl.fine_cells[fc as usize].super_next;
                            }
                        }
                    }
                }
            }
        }
    }

    fn remove_entry(&mut self, entry_idx: u32) {
        self.unlink_bucket(entry_idx);
        let removed_entity = self.entries[entry_idx as usize].entity;
        self.by_entity.remove(&removed_entity);
        self.entries.swap_remove(entry_idx as usize);
        if (entry_idx as usize) < self.entries.len() {
            let moved = self.entries[entry_idx as usize];
            *self
                .by_entity
                .get_mut(&moved.entity)
                .expect("moved entry is in map") = entry_idx;
            match moved.bucket {
                Bucket::Directional { pos } => {
                    self.directional[pos as usize] = entry_idx;
                }
                Bucket::Unbounded { pos } => {
                    self.unbounded[pos as usize] = entry_idx;
                }
                Bucket::Large { pos } => {
                    self.large[pos as usize] = entry_idx;
                }
                Bucket::Grid {
                    level,
                    cell,
                    prev,
                    next,
                } => {
                    if prev == NONE {
                        self.levels[level as usize].fine_cells[cell as usize].head = entry_idx;
                    } else {
                        set_grid_next(&mut self.entries[prev as usize].bucket, entry_idx);
                    }
                    if next != NONE {
                        set_grid_prev(&mut self.entries[next as usize].bucket, entry_idx);
                    }
                }
            }
        }
    }
}

#[inline]
fn set_grid_prev(bucket: &mut Bucket, new_prev: u32) {
    match bucket {
        Bucket::Grid { prev, .. } => *prev = new_prev,
        Bucket::Directional { .. } | Bucket::Unbounded { .. } | Bucket::Large { .. } => {
            unreachable!("grid neighbor must be a grid entry")
        }
    }
}

#[inline]
fn set_grid_next(bucket: &mut Bucket, new_next: u32) {
    match bucket {
        Bucket::Grid { next, .. } => *next = new_next,
        Bucket::Directional { .. } | Bucket::Unbounded { .. } | Bucket::Large { .. } => {
            unreachable!("grid neighbor must be a grid entry")
        }
    }
}

#[inline]
fn canonical_key(entry: &LightEntry) -> u64 {
    (u64::from(entry.table) << 32) | u64::from(entry.row)
}

fn classify_bucket(kind: RenderLightKind, range: Option<f32>, world_pos: DVec3) -> TargetBucket {
    if kind == RenderLightKind::Directional {
        return TargetBucket::Directional;
    }
    let Some(range) = range.filter(|&r| r > 0.0 && r.is_finite()) else {
        return TargetBucket::Unbounded;
    };
    if !world_pos.is_finite() {
        return TargetBucket::Large;
    }
    let range = f64::from(range);
    let Some(level) = CELL_SIZES.iter().position(|&size| range <= size) else {
        return TargetBucket::Large;
    };
    let inv = 1.0 / CELL_SIZES[level];
    let fx = (world_pos.x * inv).floor();
    let fy = (world_pos.y * inv).floor();
    let fz = (world_pos.z * inv).floor();
    let max_coord = f64::from(MAX_CELL_COORD);
    if fx.abs() <= max_coord && fy.abs() <= max_coord && fz.abs() <= max_coord {
        TargetBucket::Grid {
            level: level as u8,
            coord: [fx as i32, fy as i32, fz as i32],
        }
    } else {
        TargetBucket::Large
    }
}

#[inline]
fn aabb_dist(point: DVec3, min: DVec3, max: DVec3) -> f64 {
    (point - point.clamp(min, max)).length()
}

#[inline]
fn super_min_gap(eye: DVec3, min: DVec3, max: DVec3, cell_size: f64) -> f32 {
    let gap = aabb_dist(eye, min, max) - cell_size;
    if gap.is_nan() {
        f32::INFINITY
    } else if gap > 0.0 {
        gap as f32
    } else {
        0.0
    }
}

#[inline]
fn light_gap(world_pos: DVec3, range: f32, eye: DVec3) -> f32 {
    let gap = (world_pos - eye).length() - f64::from(range);
    if gap.is_nan() {
        f32::INFINITY
    } else if gap > 0.0 {
        gap as f32
    } else {
        0.0
    }
}

/// Tracks running 4096th-light distance and early-out cutoffs during super-cell traversal.
struct BandState {
    d_4096: f32,
    band_cutoff: f32,
    effective_cutoff: f32,
    below_d4096: usize,
}

impl BandState {
    fn new() -> Self {
        Self {
            d_4096: f32::INFINITY,
            band_cutoff: f32::INFINITY,
            effective_cutoff: f32::INFINITY,
            below_d4096: 0,
        }
    }

    fn tighten<F>(&mut self, candidates: &mut Vec<(f32, u32)>, cmp: F)
    where
        F: Fn(&(f32, u32), &(f32, u32)) -> std::cmp::Ordering + Copy,
    {
        if candidates.len() >= COLLECT_LOCAL_HARD_CAP {
            candidates.select_nth_unstable_by(COLLECT_LOCAL_HARD_CAP - 1, cmp);
            candidates.truncate(COLLECT_LOCAL_HARD_CAP);
            let d_cap = candidates[COLLECT_LOCAL_HARD_CAP - 1].0;
            candidates[..COLLECT_LOCAL_HARD_CAP]
                .select_nth_unstable_by(COLLECT_LOCAL_TARGET - 1, cmp);
            self.d_4096 = candidates[COLLECT_LOCAL_TARGET - 1].0;
            self.band_cutoff = self.d_4096 * COLLECT_HYSTERESIS_SCALE + COLLECT_HYSTERESIS_ABS;
            self.effective_cutoff = self.band_cutoff.min(d_cap);
            self.below_d4096 = 0;
        } else if candidates.len() >= COLLECT_LOCAL_TARGET {
            candidates.select_nth_unstable_by(COLLECT_LOCAL_TARGET - 1, cmp);
            self.d_4096 = candidates[COLLECT_LOCAL_TARGET - 1].0;
            self.band_cutoff = self.d_4096 * COLLECT_HYSTERESIS_SCALE + COLLECT_HYSTERESIS_ABS;
            self.effective_cutoff = self.band_cutoff;
            self.below_d4096 = 0;
        }
    }
}

/// Replaces `lit` with the lights of `world` drawn `alpha` of the way on from `past`, placed by
/// `placed`.
///
/// Each light is where its entity draws, from the frame's `origin`. It shines along the entity's
/// -Z as the entity then faces.
#[cfg(test)]
pub(crate) fn lights(
    world: &World,
    past: &Past,
    placed: &Placements,
    (alpha, origin): (f32, DVec3),
    lit: &mut Vec<RenderLight>,
) {
    lit.clear();
    let (Some(light), Some(transform)) =
        (world.component::<Light>(), world.component::<Transform>())
    else {
        return;
    };
    let Some(drawn_transforms) = DrawnTransforms::new(world, past, placed, alpha, origin) else {
        return;
    };
    for (index, table) in world.tables().iter().enumerate() {
        if !table.has(transform) {
            continue;
        }
        let lights = table.column::<Light>(light).unwrap_or_default();
        for (row, light) in lights.iter().enumerate() {
            let (position, rotation) = drawn_transforms.position_rotation(index, row);
            lit.push(light.lit((position - origin).as_vec3(), rotation * Vec3::NEG_Z));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::WorldInternal;
    use gg_core::math::Quat;

    use super::*;

    impl Lit {
        /// Asserts internal consistency of all buckets, maps and intrusive linked lists.
        fn check_invariants(&self) {
            assert_eq!(self.by_entity.len(), self.entries.len());
            for (idx, entry) in self.entries.iter().enumerate() {
                assert_eq!(self.by_entity.get(&entry.entity), Some(&(idx as u32)));
                match entry.bucket {
                    Bucket::Directional { pos } => {
                        assert_eq!(self.directional[pos as usize], idx as u32);
                    }
                    Bucket::Unbounded { pos } => {
                        assert_eq!(self.unbounded[pos as usize], idx as u32);
                    }
                    Bucket::Large { pos } => {
                        assert_eq!(self.large[pos as usize], idx as u32);
                    }
                    Bucket::Grid {
                        level,
                        cell,
                        prev,
                        next,
                    } => {
                        let lvl = &self.levels[level as usize];
                        let fc = &lvl.fine_cells[cell as usize];
                        assert!(fc.count > 0);
                        assert_eq!(lvl.fine_map.get(&fc.coord), Some(&cell));
                        if prev == NONE {
                            assert_eq!(fc.head, idx as u32);
                        } else {
                            let Bucket::Grid { next: pn, .. } = self.entries[prev as usize].bucket
                            else {
                                panic!("prev not grid");
                            };
                            assert_eq!(pn, idx as u32);
                        }
                        if next != NONE {
                            let Bucket::Grid { prev: np, .. } = self.entries[next as usize].bucket
                            else {
                                panic!("next not grid");
                            };
                            assert_eq!(np, idx as u32);
                        }
                    }
                }
            }
            let mut grid_total = 0usize;
            for (level_idx, lvl) in self.levels.iter().enumerate() {
                assert_eq!(lvl.super_map.len(), lvl.super_cells.len());
                let mut active_fine = 0usize;
                for (s_idx, sc) in lvl.super_cells.iter().enumerate() {
                    assert_eq!(lvl.super_map.get(&sc.coord), Some(&(s_idx as u32)));
                    assert_ne!(
                        sc.fine_head, NONE,
                        "empty super-cell kept at level {level_idx}"
                    );
                    assert!(sc.light_count > 0);
                    let mut fc = sc.fine_head;
                    let mut prev_fc = NONE;
                    let mut sc_lights = 0u32;
                    while fc != NONE {
                        active_fine += 1;
                        let cell = &lvl.fine_cells[fc as usize];
                        assert_eq!(cell.super_cell, s_idx as u32);
                        assert_eq!(cell.super_prev, prev_fc);
                        assert_eq!(lvl.fine_map.get(&cell.coord), Some(&fc));
                        assert_eq!(
                            [
                                cell.coord[0] >> SUPER_SHIFT,
                                cell.coord[1] >> SUPER_SHIFT,
                                cell.coord[2] >> SUPER_SHIFT,
                            ],
                            sc.coord
                        );
                        let mut ei = cell.head;
                        let mut prev_ei = NONE;
                        let mut count = 0u32;
                        while ei != NONE {
                            count += 1;
                            let Bucket::Grid {
                                level,
                                cell: c,
                                prev,
                                next,
                            } = self.entries[ei as usize].bucket
                            else {
                                panic!("non-grid entry in grid cell");
                            };
                            assert_eq!(level as usize, level_idx);
                            assert_eq!(c, fc);
                            assert_eq!(prev, prev_ei);
                            prev_ei = ei;
                            ei = next;
                        }
                        assert_eq!(count, cell.count);
                        sc_lights += count;
                        prev_fc = fc;
                        fc = cell.super_next;
                    }
                    assert_eq!(sc_lights, sc.light_count);
                    grid_total += sc_lights as usize;
                }
                assert_eq!(active_fine, lvl.fine_map.len());
                assert_eq!(active_fine + lvl.free_fine.len(), lvl.fine_cells.len());
            }
            assert_eq!(
                self.directional.len() + self.unbounded.len() + self.large.len() + grid_total,
                self.entries.len()
            );
        }
    }

    fn point(range: Option<f32>, intensity: f32) -> Light {
        Light {
            kind: LightKind::Point,
            range,
            intensity,
            shadows: false,
            ..Light::default()
        }
    }

    fn at(x: f64, y: f64, z: f64) -> Transform {
        Transform {
            translation: DVec3::new(x, y, z),
            ..Transform::default()
        }
    }

    /// A light shines along its entity's -Z from where the entity draws, at color times intensity.
    /// Its parent carries it. One without a transform lights nothing. A spot's angles stay within a
    /// quarter turn, inner within outer.
    #[test]
    fn lights_shine_from_where_their_entities_draw() {
        let mut world = World::default();
        world.register::<Transform>().expect("registered");
        world.register::<Light>().expect("described");
        let turned = Transform {
            translation: DVec3::new(1.0, 2.0, 3.0),
            rotation: Quat::from_rotation_y(FRAC_PI_2),
            ..Transform::default()
        };
        let parent = world.spawn(turned);
        let spot = Light {
            kind: LightKind::Spot,
            color: Vec3::new(1.0, 0.5, 0.25),
            intensity: 8.0,
            inner_cone: 2.0,
            outer_cone: 3.0,
            ..Light::default()
        };
        let ahead = Transform {
            translation: DVec3::new(0.0, 0.0, -1.0),
            ..Transform::default()
        };
        let child = world.spawn((ahead, spot));
        world.set_parent(child, Some(parent)).expect("parented");
        world.spawn(Light::default());
        let mut lit = vec![];
        lights(
            &world,
            &Past::default(),
            &Placements::of(&world, &Past::default(), 1.0),
            (1.0, DVec3::ZERO),
            &mut lit,
        );
        let [light] = lit[..] else {
            panic!("one light with a transform: {lit:?}");
        };
        // A quarter turn about Y takes -Z to -X.
        assert!(
            light.position.abs_diff_eq(Vec3::new(0.0, 2.0, 3.0), 1e-6),
            "{light:?}"
        );
        assert!(light.direction.abs_diff_eq(Vec3::NEG_X, 1e-6), "{light:?}");
        assert_eq!(light.color, Vec3::new(8.0, 4.0, 2.0));
        let RenderLightKind::Spot { inner, outer } = light.kind else {
            panic!("a spot: {light:?}");
        };
        assert_eq!((inner, outer), (FRAC_PI_2, FRAC_PI_2));
        // Code may leave an angle that isn't a number, which opens no cone.
        let nan = f32::NAN;
        for (inner_cone, outer_cone, cone) in [(0.5, nan, (0.0, 0.0)), (nan, 0.5, (0.0, 0.5))] {
            let spot = Light {
                inner_cone,
                outer_cone,
                ..spot
            };
            let RenderLightKind::Spot { inner, outer } = spot.lit(Vec3::ZERO, Vec3::X).kind else {
                panic!("a spot: {spot:?}");
            };
            assert_eq!((inner, outer), cone);
        }
    }

    /// A light that casts shadows hands the renderer its shadow distance; one that doesn't, none.
    #[test]
    fn a_light_casts_shadows_as_far_as_its_distance_unless_it_casts_none() {
        let sun = Light {
            shadow_distance: 30.0,
            ..Light::default()
        };
        let lit = |light: Light| light.lit(Vec3::ZERO, Vec3::NEG_Z).shadow_distance;
        assert_eq!(lit(sun), Some(30.0));
        let shadowless = Light {
            shadows: false,
            ..sun
        };
        assert_eq!(lit(shadowless), None);
    }

    /// Kept lights equal those found afresh, across frames that do each of these:
    ///
    /// - change nothing,
    /// - move a carrier,
    /// - change a light,
    /// - move one, between ticks and after,
    /// - carry one on its way through frames between ticks,
    /// - remove one.
    #[test]
    fn kept_lights_are_found_again_as_they_change() {
        let mut world = World::default();
        let point = Light {
            kind: LightKind::Point,
            ..Light::default()
        };
        let lone = world.spawn((Transform::default(), point));
        let parent = world.spawn(Transform::default());
        let carried = world.spawn((Transform::default(), point));
        world.set_parent(carried, Some(parent)).expect("no cycle");
        world.spawn(Transform::default());
        let (mut past, mut placed, mut kept) =
            (Past::default(), Placements::default(), Lit::default());
        let mut started = 0;
        type Change = fn(&mut World, [Entity; 3]);
        let frames: [(&str, bool, f32, Change); 11] = [
            ("the first", false, 1.0, |_, _| {}),
            ("nothing", false, 1.0, |_, _| {}),
            ("a carrier moved", false, 1.0, |world, [_, parent, _]| {
                world
                    .get_mut::<Transform>(parent)
                    .expect("alive")
                    .translation
                    .x = 2.0;
            }),
            ("a light changed", false, 1.0, |world, [lone, ..]| {
                world.get_mut::<Light>(lone).expect("alive").intensity = 3.0;
            }),
            // Placing leaves a root carrying nothing out of `placed_again`. Only its table's marks
            // say it moved.
            ("one moved", false, 1.0, |world, [lone, ..]| {
                world
                    .get_mut::<Transform>(lone)
                    .expect("alive")
                    .translation
                    .z = 1.0;
            }),
            ("one moved in a tick", true, 0.5, |world, [lone, ..]| {
                world
                    .get_mut::<Transform>(lone)
                    .expect("alive")
                    .translation
                    .y = 4.0;
            }),
            (
                "the frame after the tick that moved it",
                true,
                0.5,
                |_, _| {},
            ),
            (
                "a carrier moved in a tick",
                true,
                0.5,
                |world, [_, parent, _]| {
                    world
                        .get_mut::<Transform>(parent)
                        .expect("alive")
                        .translation
                        .x = 6.0;
                },
            ),
            ("a frame later in that tick", false, 0.75, |_, _| {}),
            ("a frame later still", false, 0.9, |_, _| {}),
            ("one taken away", false, 1.0, |world, [lone, ..]| {
                world.despawn(lone).expect("alive");
            }),
        ];
        for (what, ticks, alpha, change) in frames {
            if ticks {
                past.capture(&mut world);
                started = world.change_tick();
            }
            change(&mut world, [lone, parent, carried]);
            past.resolve(&world);
            placed.place(&world, None);
            placed.draw(&world, &past, alpha, started, None);
            kept.find(&world, &past, &placed, (alpha, DVec3::ZERO), started);
            kept.check_invariants();
            let mut fresh = Vec::new();
            lights(&world, &past, &placed, (alpha, DVec3::ZERO), &mut fresh);
            assert_eq!(kept.lights(), fresh, "after {what}");
            world.advance();
        }
    }

    /// The incremental spatial index matches a full world scan bit-for-bit across all bucket
    /// transitions, hierarchy changes, interpolation, `Past::instead`, despawns, rewinds, and
    /// floating-origin shifts without rebuilding on origin shifts.
    #[test]
    fn spatial_index_matches_full_scan_across_mutations_rewinds_and_origin_shifts() {
        let mut world = World::default();
        let sun = world.spawn((at(0.0, 10.0, 0.0), Light::default()));
        let unbounded_none = world.spawn((at(5.0, 0.0, 0.0), point(None, 10.0)));
        let unbounded_zero = world.spawn((at(-5.0, 0.0, 0.0), point(Some(0.0), 11.0)));
        let unbounded_neg = world.spawn((at(-6.0, 0.0, 0.0), point(Some(-3.0), 12.0)));
        let unbounded_inf = world.spawn((at(-7.0, 0.0, 0.0), point(Some(f32::INFINITY), 13.0)));
        let unbounded_nan = world.spawn((at(-8.0, 0.0, 0.0), point(Some(f32::NAN), 14.0)));
        let large_range = world.spawn((at(20.0, 0.0, 0.0), point(Some(20_000.0), 15.0)));
        let huge_coord = world.spawn((at(1e15, 0.0, -1e15), point(Some(5.0), 16.0)));
        let mut leveled = Vec::new();
        for (i, range) in [5.0, 20.0, 100.0, 400.0, 1500.0, 6000.0]
            .into_iter()
            .enumerate()
        {
            leveled.push(world.spawn((
                at(i as f64 * 17.0 - 50.0, i as f64 * 3.0, -(i as f64) * 11.0),
                point(Some(range), 20.0 + i as f32),
            )));
        }
        let grandparent = world.spawn(at(100.0, 0.0, 0.0));
        let parent = world.spawn(at(10.0, 5.0, 0.0));
        let child = world.spawn((at(0.0, 0.0, -2.0), point(Some(12.0), 30.0)));
        world
            .set_parent(parent, Some(grandparent))
            .expect("no cycle");
        world.set_parent(child, Some(parent)).expect("no cycle");
        let alt_parent = world.spawn(at(-200.0, 50.0, 30.0));
        // A light without a transform must never be indexed.
        world.spawn(point(Some(10.0), 99.0));

        let mut past = Past::default();
        let mut placed = Placements::default();
        let mut lit = Lit::default();
        let mut started = 0;

        let check = |label: &str,
                     world: &World,
                     past: &Past,
                     placed: &Placements,
                     lit: &mut Lit,
                     alpha: f32,
                     started: u64| {
            lit.sync(world, past, placed, alpha, started);
            lit.check_invariants();
            let mut got = Vec::new();
            let mut fresh = Vec::new();
            // Multiple origin shifts must match bit-for-bit without re-syncing.
            for origin in [
                DVec3::ZERO,
                DVec3::new(1024.0, -2048.0, 4096.0),
                DVec3::new(1_000_000.0, 0.0, -1_000_000.0),
            ] {
                lit.collect(origin, None, &mut got);
                lights(world, past, placed, (alpha, origin), &mut fresh);
                assert_eq!(got.len(), fresh.len(), "{label} at origin {origin}");
                for (i, (a, b)) in got.iter().zip(&fresh).enumerate() {
                    assert_eq!(a.kind, b.kind, "{label}[{i}] kind");
                    assert_eq!(
                        a.position.to_array().map(f32::to_bits),
                        b.position.to_array().map(f32::to_bits),
                        "{label}[{i}] pos"
                    );
                    assert_eq!(
                        a.direction.to_array().map(f32::to_bits),
                        b.direction.to_array().map(f32::to_bits),
                        "{label}[{i}] dir"
                    );
                    assert_eq!(
                        a.color.to_array().map(f32::to_bits),
                        b.color.to_array().map(f32::to_bits),
                        "{label}[{i}] color"
                    );
                    assert_eq!(
                        a.range.map(f32::to_bits),
                        b.range.map(f32::to_bits),
                        "{label}[{i}] range"
                    );
                    assert_eq!(
                        a.shadow_distance.map(f32::to_bits),
                        b.shadow_distance.map(f32::to_bits),
                        "{label}[{i}] shadow"
                    );
                    assert_eq!(a.size.to_bits(), b.size.to_bits(), "{label}[{i}] size");
                }
            }
        };

        // Frame 0: initial build.
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, started, None);
        check("initial", &world, &past, &placed, &mut lit, 1.0, started);
        let snapshot = world.clone();
        world.advance();

        // Frame 1: move within fine cell, across fine cell, and across super-cell; churn non-lights.
        for i in 0..32 {
            let e = world.spawn(at(i as f64, 0.0, 0.0));
            if i % 2 == 0 {
                world.despawn(e).expect("alive");
            }
        }
        world
            .get_mut::<Transform>(leveled[0])
            .expect("alive")
            .translation
            .x += 0.5;
        world
            .get_mut::<Transform>(leveled[1])
            .expect("alive")
            .translation
            .x += 50.0;
        world
            .get_mut::<Transform>(leveled[2])
            .expect("alive")
            .translation
            .z -= 2000.0;
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, started, None);
        check("cell moves", &world, &past, &placed, &mut lit, 1.0, started);
        world.advance();

        // Frame 2: bucket transitions across Grid -> Large -> Unbounded -> Directional -> Spot.
        world.get_mut::<Light>(leveled[0]).expect("alive").range = Some(500.0);
        world.get_mut::<Light>(leveled[1]).expect("alive").range = Some(50_000.0);
        world.get_mut::<Light>(leveled[2]).expect("alive").range = None;
        world.get_mut::<Light>(leveled[3]).expect("alive").kind = LightKind::Directional;
        world.get_mut::<Light>(sun).expect("alive").kind = LightKind::Spot;
        world.get_mut::<Light>(sun).expect("alive").range = Some(15.0);
        world.get_mut::<Light>(large_range).expect("alive").range = Some(6.0);
        world
            .get_mut::<Transform>(huge_coord)
            .expect("alive")
            .translation = DVec3::new(3.0, 4.0, 5.0);
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, started, None);
        check(
            "bucket transitions",
            &world,
            &past,
            &placed,
            &mut lit,
            1.0,
            started,
        );
        world.advance();

        // Frame 3: tick interpolation on both a root light and a grandparent of a child light.
        past.capture(&mut world);
        started = world.change_tick();
        world
            .get_mut::<Transform>(leveled[4])
            .expect("alive")
            .translation += DVec3::new(80.0, -20.0, 40.0);
        world
            .get_mut::<Transform>(grandparent)
            .expect("alive")
            .translation += DVec3::new(-40.0, 12.0, 0.0);
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 0.4, started, None);
        check("interp 0.4", &world, &past, &placed, &mut lit, 0.4, started);
        world.advance();

        // Frame 4: advance alpha within the same tick.
        placed.draw(&world, &past, 0.85, started, None);
        check(
            "interp 0.85",
            &world,
            &past,
            &placed,
            &mut lit,
            0.85,
            started,
        );
        world.advance();

        // Frame 5: next tick with no movement -> previously moving lights must settle.
        past.capture(&mut world);
        started = world.change_tick();
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 0.5, started, None);
        check("settled", &world, &past, &placed, &mut lit, 0.5, started);
        world.advance();

        // Frame 6: Past::instead override on a root light and a child's parent, then clear.
        let id_root = world.id(leveled[5]).expect("id");
        let id_gp = world.id(grandparent).expect("id");
        past.instead(
            &world,
            &[
                (id_root, at(555.0, -22.0, 11.0)),
                (id_gp, at(-333.0, 44.0, -55.0)),
            ],
        );
        placed.draw(&world, &past, 1.0, started, None);
        check(
            "instead set",
            &world,
            &past,
            &placed,
            &mut lit,
            1.0,
            started,
        );
        world.advance();

        past.instead(&world, &[]);
        placed.draw(&world, &past, 1.0, started, None);
        check(
            "instead cleared",
            &world,
            &past,
            &placed,
            &mut lit,
            1.0,
            started,
        );
        world.advance();

        // Frame 7: reparent child, unparent, despawn several lights, strip Light/Transform.
        world.set_parent(child, Some(alt_parent)).expect("no cycle");
        world.despawn(unbounded_zero).expect("alive");
        world.despawn(unbounded_neg).expect("alive");
        world.remove::<Light>(unbounded_inf).expect("alive");
        world.remove::<Transform>(unbounded_nan).expect("alive");
        let newly_lit = world.spawn(at(7.0, 8.0, 9.0));
        world
            .insert(newly_lit, point(Some(4.0), 42.0))
            .expect("alive");
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, started, None);
        check(
            "reparent & removals",
            &world,
            &past,
            &placed,
            &mut lit,
            1.0,
            started,
        );
        world.advance();

        // Frame 8: unparent child back to root and despawn remaining unbounded.
        world.set_parent(child, None).expect("no cycle");
        world.despawn(unbounded_none).expect("alive");
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, started, None);
        check("unparent", &world, &past, &placed, &mut lit, 1.0, started);
        world.advance();

        // Frame 9: World::rewind back to the initial snapshot (same serial, marked all joined).
        world.rewind(&snapshot);
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, started, None);
        check(
            "after rewind",
            &world,
            &past,
            &placed,
            &mut lit,
            1.0,
            started,
        );
        world.advance();

        // Frame 10: mutate after rewind to verify incremental tracking resumes cleanly.
        world
            .get_mut::<Transform>(leveled[0])
            .expect("alive")
            .translation
            .y = 77.0;
        world.despawn(leveled[5]).expect("alive");
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, started, None);
        check(
            "post-rewind mutation",
            &world,
            &past,
            &placed,
            &mut lit,
            1.0,
            started,
        );
        world.advance();

        // Frame 11: World::clear and an unregistered world both empty the index cleanly.
        world.clear();
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, started, None);
        check(
            "after clear",
            &world,
            &past,
            &placed,
            &mut lit,
            1.0,
            started,
        );

        let unregistered = World::default();
        past.resolve(&unregistered);
        placed.place(&unregistered, None);
        placed.draw(&unregistered, &past, 1.0, 0, None);
        check(
            "unregistered world",
            &unregistered,
            &past,
            &placed,
            &mut lit,
            1.0,
            0,
        );
    }

    /// Frustum queries cull distant finite local lights for both perspective and orthographic
    /// viewpoints, keep directional and unbounded lights, honor expansion margins, and match a
    /// brute-force reference exactly (including swapped/negative ortho planes and direct probes).
    #[test]
    fn frustum_query_culls_distant_lights_for_perspective_and_ortho_and_keeps_directional_unbounded_and_expanded()
     {
        let mut world = World::default();
        // Always-kept lights.
        world.spawn((at(50_000.0, 50_000.0, 50_000.0), Light::default()));
        world.spawn((at(-50_000.0, 0.0, 0.0), point(None, 5.0)));
        world.spawn((at(-50_000.0, 10.0, 0.0), point(Some(0.0), 6.0)));
        world.spawn((at(-50_000.0, 20.0, 0.0), point(Some(f32::INFINITY), 7.0)));
        // Large lights: one reaching the frustum, one too far.
        world.spawn((at(0.0, 0.0, -9000.0), point(Some(10_000.0), 8.0)));
        world.spawn((at(0.0, 0.0, 20_000.0), point(Some(10_000.0), 9.0)));

        // > SMALL_LOCAL_THRESHOLD (256) grid lights across wide coordinates and multiple levels.
        for ix in -8i32..=8 {
            for iz in -8i32..=8 {
                let x = f64::from(ix) * 80.0;
                let z = f64::from(iz) * 80.0;
                let range = match (ix.abs() + iz.abs()) % 4 {
                    0 => 6.0,
                    1 => 24.0,
                    2 => 100.0,
                    _ => 300.0,
                };
                world.spawn((
                    at(x, ((ix * 7 + iz * 3) % 5) as f64 * 10.0, z),
                    point(Some(range), 2.0),
                ));
            }
        }
        // A light just behind the perspective near plane (distance 6 outside near = 1, range = 2):
        // culled at expand = 0, kept at expand = 10.
        let behind_near = at(0.0, 0.0, 5.0);
        let behind_light = point(Some(2.0), 777.0);
        world.spawn((behind_near, behind_light));
        // Boundary lights at level 0 (`cell_size = 8`, `super_size = 64`):
        // - `x = -1e-16` sits in super-cell `-1` (`[-64, 0]`) right below `0.0`, while an ortho
        //   box with `fmin.x = 8.0` has `(fmin.x - pad) / 64.0 == 0.0`, so `lo - 1` (`sx = -1`)
        //   must be probed for direct super-cell probes to find it.
        // - `x = -64.0` sits on the exact `-64.0` super-cell edge.
        world.spawn((
            at(f64::from(-1e-16_f32), 0.0, -20.0),
            point(Some(8.0), 888.0),
        ));
        world.spawn((at(-64.0, 0.0, -20.0), point(Some(8.0), 889.0)));

        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let mut lit = Lit::default();
        lit.sync(&world, &past, &placed, 1.0, 0);
        lit.check_invariants();

        let mut all = Vec::new();
        lights(&world, &past, &placed, (1.0, DVec3::ZERO), &mut all);

        let brute_force = |frustum: FrustumPlanes, expand: f64| -> Vec<RenderLight> {
            all.iter()
                .copied()
                .filter(|l| {
                    if l.kind == RenderLightKind::Directional {
                        return true;
                    }
                    let Some(r) = l.range.filter(|&r| r > 0.0 && r.is_finite()) else {
                        return true;
                    };
                    frustum.intersects_sphere(l.position.as_dvec3(), f64::from(r) + expand)
                })
                .collect()
        };

        // 1. Perspective viewpoint (rotated slightly, non-zero aspect).
        let persp = Viewpoint {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: FRAC_PI_2,
                near: 1.0,
            },
        };
        let persp_frustum = FrustumPlanes::from_viewpoint(&persp, 16.0 / 9.0);
        let mut out = Vec::new();
        lit.collect(
            DVec3::ZERO,
            Some(LightQuery::Frustum {
                frustum: persp_frustum,
                expand: 0.0,
                eye: persp.position,
            }),
            &mut out,
        );
        let expected = brute_force(persp_frustum, 0.0);
        assert_eq!(out, expected);
        assert!(
            out.len() < all.len(),
            "perspective should cull distant lights"
        );
        // Directional + 3 unbounded must all survive.
        assert_eq!(
            out.iter()
                .filter(|l| l.kind == RenderLightKind::Directional)
                .count(),
            1
        );
        assert_eq!(
            out.iter()
                .filter(|l| l.kind != RenderLightKind::Directional
                    && !l.range.is_some_and(|r| r > 0.0 && r.is_finite()))
                .count(),
            3
        );
        assert!(
            !out.iter().any(|l| (l.color.x - 777.0).abs() < 1e-3),
            "light behind near plane is culled without expand"
        );

        // With expand = 10.0 (RT reflections), `behind_near` enters the expanded frustum.
        lit.collect(
            DVec3::ZERO,
            Some(LightQuery::Frustum {
                frustum: persp_frustum,
                expand: 10.0,
                eye: persp.position,
            }),
            &mut out,
        );
        assert_eq!(out, brute_force(persp_frustum, 10.0));
        assert!(
            out.iter().any(|l| (l.color.x - 777.0).abs() < 1e-3),
            "expanded frustum keeps light within expansion distance"
        );

        // 2. Small orthographic viewpoint (triggers direct super-cell hash probes) with negative
        //    and swapped near/far, plus rotation.
        let ortho = Viewpoint {
            position: DVec3::new(80.0, 0.0, -80.0),
            rotation: Quat::from_rotation_y(0.35),
            projection: Projection::Orthographic {
                height: 40.0,
                near: -30.0,
                far: 50.0,
            },
        };
        let ortho_swapped = Viewpoint {
            projection: Projection::Orthographic {
                height: 40.0,
                near: 50.0,
                far: -30.0,
            },
            ..ortho
        };
        let f_ortho = FrustumPlanes::from_viewpoint(&ortho, 1.5);
        let f_swapped = FrustumPlanes::from_viewpoint(&ortho_swapped, 1.5);
        assert!(f_ortho.aabb.is_some());

        let mut out_swapped = Vec::new();
        lit.collect(
            DVec3::ZERO,
            Some(LightQuery::Frustum {
                frustum: f_ortho,
                expand: 0.0,
                eye: ortho.position,
            }),
            &mut out,
        );
        lit.collect(
            DVec3::ZERO,
            Some(LightQuery::Frustum {
                frustum: f_swapped,
                expand: 0.0,
                eye: ortho_swapped.position,
            }),
            &mut out_swapped,
        );
        assert_eq!(out, out_swapped, "swapped near/far must match identically");
        assert_eq!(out, brute_force(f_ortho, 0.0));
        assert!(
            out.len() < all.len() / 4,
            "small ortho should cull most of the grid"
        );

        // 2b. Orthographic direct super-cell probe at exact super-cell boundaries (`lo - 1` edge
        //     at `x = 0.0` with a light in `sx = -1`, and exact `-64.0` edge).
        assert!(
            lit.levels[0].super_cells.len() > 24,
            "direct super-cell probe must trigger at level 0"
        );
        let ortho_zero_edge = Viewpoint {
            position: DVec3::new(28.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Orthographic {
                height: 40.0,
                near: 10.0,
                far: 30.0,
            },
        };
        let f_zero_edge = FrustumPlanes::from_viewpoint(&ortho_zero_edge, 1.0);
        lit.collect(
            DVec3::ZERO,
            Some(LightQuery::Frustum {
                frustum: f_zero_edge,
                expand: 0.0,
                eye: ortho_zero_edge.position,
            }),
            &mut out,
        );
        assert_eq!(out, brute_force(f_zero_edge, 0.0));
        assert!(
            out.iter().any(|l| (l.color.x - 888.0).abs() < 1e-3),
            "direct probe must include boundary light in lo - 1 super-cell"
        );

        let ortho_neg64_edge = Viewpoint {
            position: DVec3::new(-36.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Orthographic {
                height: 40.0,
                near: 10.0,
                far: 30.0,
            },
        };
        let f_neg64_edge = FrustumPlanes::from_viewpoint(&ortho_neg64_edge, 1.0);
        lit.collect(
            DVec3::ZERO,
            Some(LightQuery::Frustum {
                frustum: f_neg64_edge,
                expand: 0.0,
                eye: ortho_neg64_edge.position,
            }),
            &mut out,
        );
        assert_eq!(out, brute_force(f_neg64_edge, 0.0));
        assert!(
            out.iter().any(|l| (l.color.x - 889.0).abs() < 1e-3),
            "direct probe must include light at exact -64.0 super-cell edge"
        );

        // 3. Unbounded query returns every light when local_count <= COLLECT_LOCAL_TARGET.
        lit.collect(
            DVec3::ZERO,
            Some(LightQuery::Unbounded { eye: DVec3::ZERO }),
            &mut out,
        );
        assert_eq!(out, all);
    }

    /// Among many lights spanning distant super-cells, distance-ordered super-cell early-out
    /// produces the exact hysteresis band around the 4096th nearest light, capped at 8192 local
    /// lights, in canonical `(table, row)` order.
    #[test]
    fn super_cell_early_out_finds_exact_nearest_band_among_many_lights() {
        let mut world = World::default();
        // Two always-kept lights (directional + unbounded).
        world.spawn((at(0.0, 0.0, 0.0), Light::default()));
        world.spawn((at(5000.0, 0.0, 0.0), point(None, 3.0)));
        // A few large lights (> 8192 range).
        world.spawn((at(0.0, 0.0, -500.0), point(Some(9000.0), 4.0)));
        world.spawn((at(0.0, 0.0, -25_000.0), point(Some(9000.0), 5.0)));

        // 12,000 grid lights spread across multiple levels and hundreds of super-cells ahead of
        // the camera (-Z) and in all directions.
        let mut idx = 0u32;
        for iz in 0..120 {
            for ix in -50..50 {
                let x = f64::from(ix) * 14.0;
                let y = f64::from((idx % 7) as i32 - 3) * 6.0;
                let z = -10.0 - f64::from(iz) * 18.0;
                let range = match idx % 3 {
                    0 => 6.0,
                    1 => 24.0,
                    _ => 90.0,
                };
                world.spawn((at(x, y, z), point(Some(range), 1.0 + (idx % 10) as f32)));
                idx += 1;
            }
        }

        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let mut lit = Lit::default();
        lit.sync(&world, &past, &placed, 1.0, 0);
        lit.check_invariants();

        let mut all = Vec::new();
        lights(&world, &past, &placed, (1.0, DVec3::ZERO), &mut all);

        let reference = |frustum: Option<FrustumPlanes>, eye: DVec3| -> Vec<RenderLight> {
            let mut kept_indices: Vec<usize> = Vec::new();
            let mut locals: Vec<(f32, usize)> = Vec::new();
            for (i, l) in all.iter().enumerate() {
                if l.kind == RenderLightKind::Directional {
                    kept_indices.push(i);
                    continue;
                }
                let Some(r) = l.range.filter(|&r| r > 0.0 && r.is_finite()) else {
                    kept_indices.push(i);
                    continue;
                };
                let pos = l.position.as_dvec3();
                if let Some(f) = frustum
                    && !f.intersects_sphere(pos, f64::from(r))
                {
                    continue;
                }
                locals.push((light_gap(pos, r, eye), i));
            }
            locals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            if locals.len() > COLLECT_LOCAL_TARGET {
                let d4096 = locals[COLLECT_LOCAL_TARGET - 1].0;
                let band = d4096 * COLLECT_HYSTERESIS_SCALE + COLLECT_HYSTERESIS_ABS;
                locals.retain(|&(g, _)| g <= band);
                locals.truncate(COLLECT_LOCAL_HARD_CAP);
            }
            kept_indices.extend(locals.into_iter().map(|(_, i)| i));
            kept_indices.sort_unstable();
            kept_indices.into_iter().map(|i| all[i]).collect()
        };

        let eye = DVec3::new(0.0, 0.0, 0.0);
        let mut out = Vec::new();

        // 1. Unbounded over 12,000+ lights.
        lit.collect(DVec3::ZERO, Some(LightQuery::Unbounded { eye }), &mut out);
        let expected_unbounded = reference(None, eye);
        assert!(
            expected_unbounded.len() >= COLLECT_LOCAL_TARGET + 2
                && expected_unbounded.len() <= COLLECT_LOCAL_HARD_CAP + 2
        );
        assert_eq!(out, expected_unbounded);

        // 2. Wide perspective frustum seeing > 8,000 lights.
        let viewpoint = Viewpoint {
            position: eye,
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: 2.0,
                near: 0.5,
            },
        };
        let frustum = FrustumPlanes::from_viewpoint(&viewpoint, 1.5);
        lit.collect(
            DVec3::ZERO,
            Some(LightQuery::Frustum {
                frustum,
                expand: 0.0,
                eye,
            }),
            &mut out,
        );
        let expected_frustum = reference(Some(frustum), eye);
        assert!(expected_frustum.len() >= COLLECT_LOCAL_TARGET + 2);
        assert!(expected_frustum.len() <= COLLECT_LOCAL_HARD_CAP + 2);
        assert_eq!(out, expected_frustum);

        // 3. Dense cluster where > COLLECT_LOCAL_HARD_CAP lights all overlap `eye` (gap == 0.0)
        //    must honor the hard cap deterministically.
        let mut dense_world = World::default();
        dense_world.spawn((at(0.0, 0.0, 0.0), Light::default()));
        for i in 0..(COLLECT_LOCAL_HARD_CAP + 1500) {
            let x = (i % 20) as f64 * 0.1;
            let y = ((i / 20) % 20) as f64 * 0.1;
            dense_world.spawn((at(x, y, -1.0), point(Some(10.0), 1.0 + (i % 7) as f32)));
        }
        let dense_placed = Placements::of(&dense_world, &past, 1.0);
        lit.sync(&dense_world, &past, &dense_placed, 1.0, 0);
        lit.check_invariants();
        lit.collect(DVec3::ZERO, Some(LightQuery::Unbounded { eye }), &mut out);
        let mut dense_all = Vec::new();
        lights(
            &dense_world,
            &past,
            &dense_placed,
            (1.0, DVec3::ZERO),
            &mut dense_all,
        );
        assert_eq!(out.len(), 1 + COLLECT_LOCAL_HARD_CAP);
        assert_eq!(out, &dense_all[..1 + COLLECT_LOCAL_HARD_CAP]);
    }

    /// `World::forget_types` compacts table indices without bumping `World::serial`. `Lit::sync`
    /// detects the `types_revision` change and rebuilds instead of indexing shifted tables with
    /// stale table indices.
    #[test]
    fn forget_types_table_compaction_rebuilds_index_and_tracks_shifted_and_tail_tables() {
        #[derive(Clone, Copy, Component)]
        struct Extra;

        let mut world = World::default();
        world.register::<Transform>().expect("registered");
        world.register::<Light>().expect("registered");
        world.register::<crate::Name>().expect("registered");
        world.register::<Parent>().expect("registered");
        world.register::<Extra>().expect("registered");
        let base_types = world.component_types().len();

        let parent = world.spawn(at(0.0, 0.0, 0.0));
        // Create `b`'s intermediate non-light tables before `temp_table` so the two light tables
        // sit contiguously right after `temp_table` with zero prior removals.
        let b = world.spawn((at(4.0, 5.0, 6.0), crate::Name("child".into())));
        world.set_parent(b, Some(parent)).expect("parented");

        // Create a pre-existing non-light table holding a declared type BEFORE tracked light
        // tables so `forget_types` removes it and compacts every later table index down by 1.
        world.declare("TempTag", "", Vec::new()).expect("declared");
        let temp_entity = world.spawn(());
        world
            .add_default(temp_entity, "TempTag")
            .expect("added dynamic component");
        let temp_table = world.table_row(temp_entity).expect("alive").0;

        // First tracked light table: `(Light, Transform)`, removals == 0, len == 1.
        let a = world.spawn((
            at(1.0, 2.0, 3.0),
            Light {
                color: Vec3::new(1.0, 0.25, 0.0),
                ..point(Some(10.0), 4.0)
            },
        ));
        // Second tracked light table: `(Light, Transform, Name, Parent)`, removals == 0, len == 1.
        world
            .insert(
                b,
                Light {
                    color: Vec3::new(0.0, 0.5, 1.0),
                    ..point(Some(12.0), 6.0)
                },
            )
            .expect("inserted light");

        let table_a_before = world.table_row(a).expect("alive").0;
        let table_b_before = world.table_row(b).expect("alive").0;
        assert_eq!(table_a_before, temp_table + 1);
        assert_eq!(table_b_before, table_a_before + 1);

        let mut past = Past::default();
        let mut placed = Placements::default();
        let mut lit = Lit::default();

        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, 0, None);
        lit.sync(&world, &past, &placed, 1.0, 0);
        lit.check_invariants();
        assert!(!lit.is_empty());
        world.advance();

        // Compact tables by forgetting `TempTag`, spawn a new `(Light, Transform, Extra)` table at
        // the tail (taking `table_b_before`), and move `parent` so `placed.changed()` visits `b`.
        world.forget_types(base_types);
        let c = world.spawn((
            at(7.0, 8.0, 9.0),
            Light {
                color: Vec3::new(0.25, 1.0, 0.5),
                ..point(Some(14.0), 8.0)
            },
            Extra,
        ));
        world
            .get_mut::<Transform>(parent)
            .expect("alive")
            .translation
            .x = 10.0;

        let table_a_after = world.table_row(a).expect("alive").0;
        let table_b_after = world.table_row(b).expect("alive").0;
        let table_c_after = world.table_row(c).expect("alive").0;
        assert_eq!(table_a_after, table_a_before - 1);
        assert_eq!(table_b_after, table_b_before - 1);
        assert_eq!(table_c_after, table_b_before);

        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, 0, None);
        lit.sync(&world, &past, &placed, 1.0, 0);
        lit.check_invariants();
        for entry in &lit.entries {
            assert_eq!(
                world.table_row(entry.entity),
                Some((entry.table, entry.row)),
                "entry table index must match compacted world table"
            );
        }

        let mut got = Vec::new();
        let mut expected = Vec::new();
        lit.collect(DVec3::ZERO, None, &mut got);
        lights(&world, &past, &placed, (1.0, DVec3::ZERO), &mut expected);
        assert_eq!(got, expected);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].position, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(got[0].color, Vec3::new(4.0, 1.0, 0.0));
        assert_eq!(got[1].position, Vec3::new(14.0, 5.0, 6.0));
        assert_eq!(got[1].color, Vec3::new(0.0, 3.0, 6.0));
        assert_eq!(got[2].position, Vec3::new(7.0, 8.0, 9.0));
        assert_eq!(got[2].color, Vec3::new(2.0, 8.0, 4.0));

        // Subsequent incremental update after compaction uses the rebuilt table indices cleanly.
        world.advance();
        world.get_mut::<Transform>(a).expect("alive").translation = DVec3::new(11.0, 12.0, 13.0);
        world.get_mut::<Light>(b).expect("alive").intensity = 10.0;
        past.resolve(&world);
        placed.place(&world, None);
        placed.draw(&world, &past, 1.0, 0, None);
        lit.sync(&world, &past, &placed, 1.0, 0);
        lit.check_invariants();

        lit.collect(DVec3::ZERO, None, &mut got);
        lights(&world, &past, &placed, (1.0, DVec3::ZERO), &mut expected);
        assert_eq!(got, expected);
        assert_eq!(got[0].position, Vec3::new(11.0, 12.0, 13.0));
        assert_eq!(got[1].color, Vec3::new(0.0, 5.0, 10.0));
    }
}
