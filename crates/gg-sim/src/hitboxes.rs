//! Hitboxes: boxes that strike and boxes that are struck, set per cell of a flipbook, which
//! resolve into hits at each tick, as a fighting game's do.

use std::collections::HashMap;
use std::mem;
use std::ops::Range;

use gg_core::math::{DAffine3, DVec2, Vec2};

use crate::{Component, Entity, EntityId, Flipbook, Reflect, Sprite, Tick, World};

#[cfg(test)]
mod tests;

/// The most hits a tick resolves, so fighters a mod piles on one spot send a tick's events and a
/// swing's `struck` within a most.
const MOST_HITS: usize = 1024;

/// The most entities a swing strikes, so its `struck` stays within a most.
const MOST_STRUCK: usize = 256;

/// Below this many active hurt boxes, scan linearly instead of building [`HurtGrid`].
const LINEAR_THRESHOLD: usize = 16;

/// Maximum grid cells a single hurt box may occupy before being routed to [`HurtGrid::large`].
const MAX_BOX_CELLS: i64 = 16;

/// Maximum grid cells an attack query may probe before falling back to linear scan over `hurts`.
const MAX_QUERY_CELLS: i64 = 64;

/// Upper bound on spatial hash bucket count (always a power of two).
const MAX_BUCKETS: usize = 1 << 20;

/// Maximum scaled coordinate magnitude safely convertible to `i64` cell indices without precision loss.
const SAFE_COORD: f64 = 4.5e15;

/// The boxes an entity strikes with and is struck in, each out on some cells of its
/// [`Flipbook`], as a fighting game's moves have them.
///
/// A layer's [`step_physics`](crate::step_physics) resolves them last in each tick, after bodies
/// and characters move and after [`step_animation`](crate::step_animation) has set the cells.
///
/// - A box is out while the flipbook shows one of its cells. Without a flipbook, the cell is 0.
/// - A box is in its entity's space, so on a sprite it's a share of what the sprite draws. It
///   stays upright: a turned entity's box is the upright box round it turned. A sprite flipped
///   across (its `rect`'s left past its right) mirrors its boxes across its entity's Y axis.
/// - An attack box out over another entity's hurt box out hits that entity, and never its own.
/// - An entity whose [`PlatformerMotor`](crate::PlatformerMotor) is `invulnerable`, as a roll
///   starts, has no hurt boxes out.
///
/// Hits resolve the same way every run:
///
/// - Entities attack in the order of their IDs, each attack box in its list's order, each against
///   the others' hurt boxes in that order. The first attack box over any hurt box of an entity
///   hits it.
/// - Every hit of a tick is found before any applies. So two attacks that meet in a tick trade.
/// - Boxes meet only where they overlap. Edges that touch don't.
///
/// A swing hits each entity once. A swing lasts while the first attack box out keeps one
/// [`swing`](Hitbox::swing), and a tick without one ends it. So a move's frames hit once, and a
/// move whose boxes give later frames another `swing` hits again.
///
/// A tick resolves at most 1,024 hits, the first in the order above, and a swing strikes at most
/// 256 entities. Hits past a tick's most wait for the next tick, while the swing goes on.
///
/// A hit sends the struck entity the event `Hit` and the attacker the event `HitLanded`, each
/// with the [`Hit`]. Scripts receive them the tick after. It also holds both entities in hit-stop
/// for the attack box's [`stop`](Hitbox::stop) ticks:
///
/// - Each one's [`stop`](Self::stop) is at least that, and counts down a tick at each step after.
/// - Each one's flipbook waits that long on its cell, through its
///   [`delay`](Flipbook::delay).
/// - A game holds its own movement while `stop` is above 0.
///
/// Its state is its fields, so snapshots, replays and peers resolve it alike.
#[derive(Clone, Debug, Default, PartialEq, Component)]
pub struct Hitboxes {
    /// The boxes, each out on its run of cells.
    pub boxes: Vec<Hitbox>,
    /// Ticks of hit-stop left. Each step counts it down before it resolves hits.
    pub stop: u32,
    /// The [`swing`](Hitbox::swing) of the first attack box out at the last step, if any.
    pub swing: Option<u32>,
    /// What that swing has hit, in the order hit. A new swing empties it.
    pub struck: Vec<Entity>,
}

/// A box of a [`Hitboxes`], out while its entity's flipbook shows one of its cells.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Hitbox {
    /// Whether it strikes or is struck.
    pub kind: HitboxKind,
    /// The first cell it's out on, counted as [`Flipbook::first`] counts cells.
    pub first: u32,
    /// How many cells from `first` it's out on.
    #[reflect(min = 1, default = 1)]
    pub frames: u32,
    /// Its middle, in its entity's space.
    pub center: Vec2,
    /// Its width and height, in its entity's space.
    #[reflect(default = Vec2::ONE)]
    pub size: Vec2,
    /// What an attack box's hits are worth, for its game, such as damage. Hits carry it.
    #[reflect(default = 1)]
    pub damage: u32,
    /// The ticks of hit-stop an attack box's hit holds both entities in.
    pub stop: u32,
    /// The swing an attack box is part of. A swing hits each entity once.
    pub swing: u32,
}

impl Default for Hitbox {
    /// A hurt box a unit square round its entity's origin, out on cell 0.
    fn default() -> Self {
        Self {
            kind: HitboxKind::Hurt,
            first: 0,
            frames: 1,
            center: Vec2::ZERO,
            size: Vec2::ONE,
            damage: 1,
            stop: 0,
            swing: 0,
        }
    }
}

/// Whether a [`Hitbox`] strikes or is struck.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum HitboxKind {
    /// Where its entity can be struck.
    #[default]
    Hurt,
    /// Where its entity strikes.
    Attack,
}

/// What a hit sends both entities, as the event `Hit` to the one struck and `HitLanded` to the
/// attacker.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Hit {
    /// The entity whose attack box hit.
    pub attacker: Entity,
    /// The entity whose hurt box it hit.
    pub defender: Entity,
    /// The middle of where the two boxes overlap, in the world's space.
    pub point: Vec2,
    /// The attack box's [`damage`](Hitbox::damage).
    pub damage: u32,
    /// The attack box's [`stop`](Hitbox::stop).
    pub stop: u32,
}

impl Hitbox {
    /// Whether it's out on `cell`.
    pub fn out_on(&self, cell: u32) -> bool {
        let first = u64::from(self.first);
        (first..first + u64::from(self.frames)).contains(&u64::from(cell))
    }

    /// Its least and most corners in the world's space, upright, with its entity placed by
    /// `placed`, and mirrored across its Y axis if `flipped`.
    ///
    /// It is `f64` arithmetic of adds, multiplies and absolute values, so every platform has the
    /// same bits.
    pub fn bounds(&self, placed: &DAffine3, flipped: bool) -> [DVec2; 2] {
        let mut center = self.center.as_dvec2();
        if flipped {
            center.x = -center.x;
        }
        let middle = placed.transform_point3(center.extend(0.0)).truncate();
        let half = self.size.abs().as_dvec2() * 0.5;
        let across = placed.matrix3.x_axis.truncate().abs();
        let up = placed.matrix3.y_axis.truncate().abs();
        let reach = across * half.x + up * half.y;
        [middle - reach, middle + reach]
    }
}

impl Hitboxes {
    /// Its boxes out on `cell`, in their order.
    pub fn out_on(&self, cell: u32) -> impl Iterator<Item = &Hitbox> {
        self.boxes.iter().filter(move |hitbox| hitbox.out_on(cell))
    }
}

/// The cell `entity`'s flipbook shows, 0 without one, and whether its sprite is flipped across.
fn shown(world: &World, entity: Entity) -> (u32, bool) {
    let cell = world.get::<Flipbook>(entity).map_or(0, Flipbook::cell);
    let flipped =
        (world.get::<Sprite>(entity)).is_some_and(|sprite| sprite.rect[0].x > sprite.rect[1].x);
    (cell, flipped)
}

/// A box out this tick, placed in the world.
struct Out {
    /// Its entity, by its place in [`Resolving::fighters`].
    fighter: usize,
    hitbox: Hitbox,
    bounds: [DVec2; 2],
}

/// An entity with [`Hitboxes`] in canonical [`EntityId`] order, its swing this tick, and its
/// slice of [`Resolving::attacks`].
struct Fighter {
    id: EntityId,
    entity: Entity,
    swing: Option<u32>,
    attacks: Range<usize>,
}

/// Maps integer grid cell `(cx, cy)` to a bucket index in `0..=mask`.
#[inline]
fn cell_bucket(cx: i64, cy: i64, mask: usize) -> usize {
    let h = (cx as u64)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add((cy as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    let h = h ^ (h >> 32);
    (h as usize) & mask
}

/// Returns inclusive cell coordinates `[cx0, cy0, cx1, cy1]` for `bounds` at inverse cell size
/// `inv_cell`, or `None` if scaled coordinates exceed [`SAFE_COORD`] or span more than
/// `max_cells` grid cells.
#[inline]
fn cell_bounds([min, max]: [DVec2; 2], inv_cell: f64, max_cells: i64) -> Option<[i64; 4]> {
    let x0 = min.x * inv_cell;
    let y0 = min.y * inv_cell;
    let x1 = max.x * inv_cell;
    let y1 = max.y * inv_cell;
    if !x0.is_finite()
        || !y0.is_finite()
        || !x1.is_finite()
        || !y1.is_finite()
        || x0.abs() > SAFE_COORD
        || y0.abs() > SAFE_COORD
        || x1.abs() > SAFE_COORD
        || y1.abs() > SAFE_COORD
    {
        return None;
    }
    let cx0 = x0.floor() as i64;
    let cy0 = y0.floor() as i64;
    let cx1 = x1.floor() as i64;
    let cy1 = y1.floor() as i64;
    let nx = cx1.checked_sub(cx0)?.checked_add(1)?;
    let ny = cy1.checked_sub(cy0)?.checked_add(1)?;
    if nx <= 0 || ny <= 0 || nx > max_cells || ny > max_cells {
        return None;
    }
    let cells = nx.checked_mul(ny)?;
    (cells <= max_cells).then_some([cx0, cy0, cx1, cy1])
}

/// Bumps generation counter `generation` safely across `u32::MAX` wrap-around, clearing `stamps` on wrap.
#[inline]
fn next_gen(generation: &mut u32, stamps: &mut [u32]) -> u32 {
    let next = generation.wrapping_add(1);
    if next == 0 {
        stamps.fill(0);
        *generation = 1;
        1
    } else {
        *generation = next;
        next
    }
}

/// Two-pass CSR spatial hash grid over active hurt boxes, reusing all buffers across ticks.
#[derive(Default)]
struct HurtGrid {
    inv_cell: f64,
    mask: usize,
    extents: Vec<f64>,
    cells: Vec<Option<[i64; 4]>>,
    offsets: Vec<u32>,
    cursor: Vec<u32>,
    entries: Vec<u32>,
    large: Vec<u32>,
}

impl HurtGrid {
    fn build(&mut self, hurts: &[Out]) {
        self.extents.clear();
        for hurt in hurts {
            let ext =
                (hurt.bounds[1].x - hurt.bounds[0].x).max(hurt.bounds[1].y - hurt.bounds[0].y);
            if ext.is_finite() && ext > 0.0 {
                self.extents.push(ext);
            }
        }
        let cell_size = if self.extents.is_empty() {
            1.0
        } else {
            let idx = ((self.extents.len() * 3) / 4).min(self.extents.len() - 1);
            let (_, &mut val, _) = self.extents.select_nth_unstable_by(idx, f64::total_cmp);
            if val.is_finite() && val > 0.0 {
                val.max(1e-6)
            } else {
                1.0
            }
        };
        self.inv_cell = 1.0 / cell_size;
        let buckets = (hurts.len() * 2).next_power_of_two().clamp(16, MAX_BUCKETS);
        self.mask = buckets - 1;
        self.offsets.clear();
        self.offsets.resize(buckets + 1, 0);
        self.cells.clear();
        self.large.clear();
        let mut total = 0usize;
        for (idx, hurt) in hurts.iter().enumerate() {
            if let Some(bounds) = cell_bounds(hurt.bounds, self.inv_cell, MAX_BOX_CELLS) {
                self.cells.push(Some(bounds));
                for cy in bounds[1]..=bounds[3] {
                    for cx in bounds[0]..=bounds[2] {
                        let b = cell_bucket(cx, cy, self.mask);
                        self.offsets[b + 1] += 1;
                        total += 1;
                    }
                }
            } else {
                self.cells.push(None);
                self.large.push(idx as u32);
            }
        }
        for i in 1..=buckets {
            self.offsets[i] += self.offsets[i - 1];
        }
        self.cursor.clear();
        self.cursor.extend_from_slice(&self.offsets[..buckets]);
        let want_cap = total.max(hurts.len() * 4);
        if self.entries.capacity() < want_cap {
            self.entries.reserve(want_cap - self.entries.len());
        }
        self.entries.resize(total, 0);
        for (idx, cell) in self.cells.iter().enumerate() {
            let Some([cx0, cy0, cx1, cy1]) = *cell else {
                continue;
            };
            let idx = idx as u32;
            for cy in cy0..=cy1 {
                for cx in cx0..=cx1 {
                    let b = cell_bucket(cx, cy, self.mask);
                    let pos = self.cursor[b] as usize;
                    self.entries[pos] = idx;
                    self.cursor[b] = (pos + 1) as u32;
                }
            }
        }
    }
}

/// Workspaces for [`step`], which a copy makes anew.
#[derive(Default)]
pub(crate) struct Resolving {
    /// The entities with hitboxes, by ID, with their swings and attack ranges this tick.
    fighters: Vec<Fighter>,
    attacks: Vec<Out>,
    hurts: Vec<Out>,
    hits: Vec<Hit>,
    grid: HurtGrid,
    seen: Vec<u32>,
    seen_gen: u32,
    struck_mark: Vec<u32>,
    struck_gen: u32,
    candidates: Vec<u32>,
    entity_to_fighter: HashMap<Entity, u32>,
}

impl Clone for Resolving {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Resolves a tick of [`Hitboxes`]: counts hit-stop down, then finds and applies the hits.
///
/// [`step_physics`](crate::step_physics) runs it last. It allocates nothing once its workspaces
/// have grown.
pub(crate) fn step(world: &mut World) {
    if world.query::<&Hitboxes>().next().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    let mut resolving =
        (world.resource_mut::<Resolving>()).map_or_else(Resolving::default, mem::take);
    resolve(world, &mut resolving);
    match world.resource_mut::<Resolving>() {
        Some(kept) => *kept = resolving,
        None => drop(world.insert_resource(resolving)),
    }
}

fn resolve(world: &mut World, resolving: &mut Resolving) {
    let Resolving {
        fighters,
        attacks,
        hurts,
        hits,
        grid,
        seen,
        seen_gen,
        struck_mark,
        struck_gen,
        candidates,
        entity_to_fighter,
    } = resolving;
    fighters.clear();
    for (entity, _) in world.query::<(Entity, &Hitboxes)>() {
        let id = world.id(entity).expect("a queried entity is alive");
        fighters.push(Fighter {
            id,
            entity,
            swing: None,
            attacks: 0..0,
        });
    }
    fighters.sort_unstable_by_key(|f| f.id);
    // Written only where it changes, so a fighter at rest stays unmarked.
    for fighter in fighters.iter() {
        if world
            .get::<Hitboxes>(fighter.entity)
            .is_some_and(|hitboxes| hitboxes.stop > 0)
        {
            world
                .get_mut::<Hitboxes>(fighter.entity)
                .expect("queried")
                .stop -= 1;
        }
    }
    attacks.clear();
    hurts.clear();
    for (fighter_idx, fighter) in fighters.iter_mut().enumerate() {
        let entity = fighter.entity;
        let placed = world.global_transform(entity).expect("alive").matrix;
        let (cell, flipped) = shown(world, entity);
        let hitboxes = world.get::<Hitboxes>(entity).expect("queried");
        // A rolling motor's invulnerable frames: its hurt boxes are out of reach.
        let untouchable =
            (world.get::<crate::PlatformerMotor>(entity)).is_some_and(|motor| motor.invulnerable);
        let attack_start = attacks.len();
        for hitbox in hitboxes.out_on(cell) {
            if untouchable && hitbox.kind == HitboxKind::Hurt {
                continue;
            }
            if hitbox.kind == HitboxKind::Attack && fighter.swing.is_none() {
                fighter.swing = Some(hitbox.swing);
            }
            let bounds = hitbox.bounds(&placed, flipped);
            if !bounds[0].is_finite()
                || !bounds[1].is_finite()
                || !(bounds[0].x < bounds[1].x && bounds[0].y < bounds[1].y)
            {
                continue;
            }
            let out_box = Out {
                fighter: fighter_idx,
                hitbox: *hitbox,
                bounds,
            };
            match hitbox.kind {
                HitboxKind::Attack => attacks.push(out_box),
                HitboxKind::Hurt => hurts.push(out_box),
            }
        }
        fighter.attacks = attack_start..attacks.len();
    }
    for fighter in fighters.iter() {
        // Written only where it changes, so a fighter at rest stays unmarked.
        if world
            .get::<Hitboxes>(fighter.entity)
            .is_some_and(|was| was.swing != fighter.swing)
        {
            let hitboxes = world.get_mut::<Hitboxes>(fighter.entity).expect("queried");
            hitboxes.swing = fighter.swing;
            hitboxes.struck.clear();
        }
    }
    hits.clear();
    if !attacks.is_empty() && !hurts.is_empty() {
        if seen.len() < hurts.len() {
            seen.resize(hurts.len(), 0);
        }
        if struck_mark.len() < fighters.len() {
            struck_mark.resize(fighters.len(), 0);
        }
        let use_grid = hurts.len() >= LINEAR_THRESHOLD;
        if use_grid {
            grid.build(hurts);
        }
        let mut map_built = false;
        'fighters: for (fighter_idx, fighter) in fighters.iter().enumerate() {
            if fighter.attacks.is_empty() {
                continue;
            }
            if hits.len() == MOST_HITS {
                break 'fighters;
            }
            let attacker = fighter.entity;
            let struck = &world.get::<Hitboxes>(attacker).expect("queried").struck;
            if struck.len() >= MOST_STRUCK {
                continue;
            }
            let first = hits.len();
            let smark = next_gen(struck_gen, struck_mark);
            struck_mark[fighter_idx] = smark;
            if !struck.is_empty() {
                if !map_built {
                    entity_to_fighter.clear();
                    for (idx, f) in fighters.iter().enumerate() {
                        entity_to_fighter.insert(f.entity, idx as u32);
                    }
                    map_built = true;
                }
                for &def in struck {
                    if let Some(&def_idx) = entity_to_fighter.get(&def) {
                        struck_mark[def_idx as usize] = smark;
                    }
                }
            }
            'attacks: for attack in &attacks[fighter.attacks.clone()] {
                if hits.len() == MOST_HITS {
                    break 'fighters;
                }
                if struck.len() + (hits.len() - first) >= MOST_STRUCK {
                    break 'attacks;
                }
                let [a_min, a_max] = attack.bounds;
                let query_cells = if use_grid {
                    cell_bounds(attack.bounds, grid.inv_cell, MAX_QUERY_CELLS)
                } else {
                    None
                };
                if let Some([cx0, cy0, cx1, cy1]) = query_cells {
                    candidates.clear();
                    let qgen = next_gen(seen_gen, seen);
                    for cy in cy0..=cy1 {
                        for cx in cx0..=cx1 {
                            let b = cell_bucket(cx, cy, grid.mask);
                            let start = grid.offsets[b] as usize;
                            let end = grid.offsets[b + 1] as usize;
                            for &hurt_idx in &grid.entries[start..end] {
                                let hi = hurt_idx as usize;
                                if seen[hi] == qgen {
                                    continue;
                                }
                                seen[hi] = qgen;
                                let hurt = &hurts[hi];
                                if struck_mark[hurt.fighter] == smark {
                                    continue;
                                }
                                let [b_min, b_max] = hurt.bounds;
                                if a_min.x < b_max.x
                                    && b_min.x < a_max.x
                                    && a_min.y < b_max.y
                                    && b_min.y < a_max.y
                                {
                                    candidates.push(hurt_idx);
                                }
                            }
                        }
                    }
                    for &hurt_idx in &grid.large {
                        let hurt = &hurts[hurt_idx as usize];
                        if struck_mark[hurt.fighter] == smark {
                            continue;
                        }
                        let [b_min, b_max] = hurt.bounds;
                        if a_min.x < b_max.x
                            && b_min.x < a_max.x
                            && a_min.y < b_max.y
                            && b_min.y < a_max.y
                        {
                            candidates.push(hurt_idx);
                        }
                    }
                    if !candidates.is_empty() {
                        // Restore exact canonical `(defender_id, hurt_box_idx)` order before
                        // marking `struck_mark` and applying `MOST_HITS` / `MOST_STRUCK`.
                        candidates.sort_unstable();
                        for &hurt_idx in candidates.iter() {
                            if hits.len() == MOST_HITS {
                                break 'fighters;
                            }
                            if struck.len() + (hits.len() - first) >= MOST_STRUCK {
                                break 'attacks;
                            }
                            let hurt = &hurts[hurt_idx as usize];
                            if struck_mark[hurt.fighter] == smark {
                                continue;
                            }
                            struck_mark[hurt.fighter] = smark;
                            let [b_min, b_max] = hurt.bounds;
                            let (min, max) = (a_min.max(b_min), a_max.min(b_max));
                            hits.push(Hit {
                                attacker,
                                defender: fighters[hurt.fighter].entity,
                                point: ((min + max) * 0.5).as_vec2(),
                                damage: attack.hitbox.damage,
                                stop: attack.hitbox.stop,
                            });
                        }
                    }
                } else {
                    for hurt in hurts.iter() {
                        if hits.len() == MOST_HITS {
                            break 'fighters;
                        }
                        if struck.len() + (hits.len() - first) >= MOST_STRUCK {
                            break 'attacks;
                        }
                        if struck_mark[hurt.fighter] == smark {
                            continue;
                        }
                        let [b_min, b_max] = hurt.bounds;
                        if a_min.x < b_max.x
                            && b_min.x < a_max.x
                            && a_min.y < b_max.y
                            && b_min.y < a_max.y
                        {
                            struck_mark[hurt.fighter] = smark;
                            let (min, max) = (a_min.max(b_min), a_max.min(b_max));
                            hits.push(Hit {
                                attacker,
                                defender: fighters[hurt.fighter].entity,
                                point: ((min + max) * 0.5).as_vec2(),
                                damage: attack.hitbox.damage,
                                stop: attack.hitbox.stop,
                            });
                        }
                    }
                }
            }
        }
    }
    let tick = Tick::DT.as_secs_f32();
    for hit in hits.iter() {
        let attacker = world.get_mut::<Hitboxes>(hit.attacker).expect("queried");
        attacker.struck.push(hit.defender);
        for entity in [hit.attacker, hit.defender] {
            let hitboxes = world.get_mut::<Hitboxes>(entity).expect("queried");
            hitboxes.stop = hitboxes.stop.max(hit.stop);
            if let Some(flipbook) = world.get_mut::<Flipbook>(entity) {
                // Ticks of 1/64 s are exact in f32, so the wait ends on a tick.
                flipbook.delay = flipbook.delay.max(hit.stop as f32 * tick);
            }
        }
        // Both are alive: nothing despawns during the step.
        world.send(hit.defender, "Hit", hit).expect("alive");
        world.send(hit.attacker, "HitLanded", hit).expect("alive");
    }
}
