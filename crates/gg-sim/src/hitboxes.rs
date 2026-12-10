//! Hitboxes: boxes that strike and boxes that are struck, set per cell of a flipbook, which
//! resolve into hits at each tick, as a fighting game's do.

use std::mem;

use gg_core::math::{DAffine3, DVec2, Mat4, Vec2, Vec4};
use gg_renderer::{Draws, Shaders};

use crate::interpolation::DrawnTransforms;
use crate::{Component, Entity, EntityId, Flipbook, Reflect, Sprite, Tick, Transform, World};

#[cfg(test)]
mod tests;

/// Hurt boxes' outlines, linear: blue.
const HURT: Vec4 = Vec4::new(0.2, 0.55, 1.0, 1.0);
/// Attack boxes' outlines, linear: red.
const ATTACK: Vec4 = Vec4::new(1.0, 0.12, 0.12, 1.0);
/// How wide outlines draw, in points, like colliders' outlines.
const WIDTH: f32 = 2.0;

/// The most hits a tick resolves, so fighters a mod piles on one spot send a tick's events and a
/// swing's `struck` within a most.
const MOST_HITS: usize = 1024;

/// The most entities a swing strikes, so its `struck` stays within a most.
const MOST_STRUCK: usize = 256;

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

/// Workspaces for [`step`], which a copy makes anew.
#[derive(Default)]
pub(crate) struct Resolving {
    /// The entities with hitboxes, by ID, with their swings this tick.
    fighters: Vec<(EntityId, Entity, Option<u32>)>,
    out: Vec<Out>,
    hits: Vec<Hit>,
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
        out,
        hits,
    } = resolving;
    fighters.clear();
    for (entity, _) in world.query::<(Entity, &Hitboxes)>() {
        let id = world.id(entity).expect("a queried entity is alive");
        fighters.push((id, entity, None));
    }
    fighters.sort_unstable_by_key(|&(id, ..)| id);
    // Written only where it changes, so a fighter at rest stays unmarked.
    for &(_, entity, _) in fighters.iter() {
        if world
            .get::<Hitboxes>(entity)
            .is_some_and(|hitboxes| hitboxes.stop > 0)
        {
            world.get_mut::<Hitboxes>(entity).expect("queried").stop -= 1;
        }
    }
    out.clear();
    for (fighter, (_, entity, swing)) in fighters.iter_mut().enumerate() {
        let placed = world.global_transform(*entity).expect("alive").matrix;
        let (cell, flipped) = shown(world, *entity);
        let hitboxes = world.get::<Hitboxes>(*entity).expect("queried");
        // A rolling motor's invulnerable frames: its hurt boxes are out of reach.
        let untouchable =
            (world.get::<crate::PlatformerMotor>(*entity)).is_some_and(|motor| motor.invulnerable);
        for hitbox in hitboxes.out_on(cell) {
            if untouchable && hitbox.kind == HitboxKind::Hurt {
                continue;
            }
            if hitbox.kind == HitboxKind::Attack && swing.is_none() {
                *swing = Some(hitbox.swing);
            }
            out.push(Out {
                fighter,
                hitbox: *hitbox,
                bounds: hitbox.bounds(&placed, flipped),
            });
        }
    }
    for &(_, entity, swing) in fighters.iter() {
        // Written only where it changes, so a fighter at rest stays unmarked.
        if world
            .get::<Hitboxes>(entity)
            .is_some_and(|was| was.swing != swing)
        {
            let hitboxes = world.get_mut::<Hitboxes>(entity).expect("queried");
            hitboxes.swing = swing;
            hitboxes.struck.clear();
        }
    }
    hits.clear();
    'fighters: for (fighter, &(_, attacker, _)) in fighters.iter().enumerate() {
        let struck = &world.get::<Hitboxes>(attacker).expect("queried").struck;
        let first = hits.len();
        let attacks = out
            .iter()
            .filter(|attack| attack.fighter == fighter && attack.hitbox.kind == HitboxKind::Attack);
        'attacks: for attack in attacks {
            for hurt in out.iter() {
                // The rest wait for the next tick, as the swing goes on.
                if hits.len() == MOST_HITS {
                    break 'fighters;
                }
                if struck.len() + (hits.len() - first) >= MOST_STRUCK {
                    break 'attacks;
                }
                let defender = fighters[hurt.fighter].1;
                // The attacker's hits this tick are those from `first`, fewer than MOST_STRUCK.
                if hurt.hitbox.kind != HitboxKind::Hurt
                    || hurt.fighter == fighter
                    || struck.contains(&defender)
                    || hits[first..].iter().any(|hit| hit.defender == defender)
                {
                    continue;
                }
                let ([a_min, a_max], [b_min, b_max]) = (attack.bounds, hurt.bounds);
                let (min, max) = (a_min.max(b_min), a_max.min(b_max));
                if min.x < max.x && min.y < max.y {
                    hits.push(Hit {
                        attacker,
                        defender,
                        point: ((min + max) * 0.5).as_vec2(),
                        damage: attack.hitbox.damage,
                        stop: attack.hitbox.stop,
                    });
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
        #[expect(
            clippy::let_underscore_must_use,
            reason = "drops a Hit event if the defender is not alive: listed for review"
        )]
        let _ = world.send(hit.defender, "Hit", hit);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "drops a HitLanded event if the attacker is not alive: listed for review"
        )]
        let _ = world.send(hit.attacker, "HitLanded", hit);
    }
}

/// Draws the boxes out of each [`Hitboxes`] whose entity has a [`Transform`], where it draws:
/// hurt boxes in blue and attack boxes in red, 2 points wide like colliders' outlines.
///
/// `scale` is the window's points to pixels. A pick of an outline finds its entity.
pub fn draw(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    scale: f32,
    draws: &mut Draws,
    shaders: &mut Shaders,
) {
    let (Some(transform), Some(component)) = (
        world.component::<Transform>(),
        world.component::<Hitboxes>(),
    ) else {
        return;
    };
    let _zone = gg_core::zone!();
    for (table, rows) in world.tables().iter().enumerate() {
        let Some(column) = rows.column::<Hitboxes>(component) else {
            continue;
        };
        if !rows.has(transform) {
            continue;
        }
        for (row, (&entity, hitboxes)) in rows.entities().iter().zip(column).enumerate() {
            let matrix = drawn_transforms.matrix(table, row);
            let placed = DAffine3::from_mat4(matrix.as_dmat4());
            let (cell, flipped) = shown(world, entity);
            let id = world.id(entity).expect("a table's rows are alive").get();
            for hitbox in hitboxes.out_on(cell) {
                let [min, max] = hitbox.bounds(&placed, flipped);
                let middle = ((min + max) * 0.5).as_vec2().extend(matrix.w_axis.z);
                let size = (max - min).as_vec2().extend(1.0);
                let rect = Mat4::from_translation(middle) * Mat4::from_scale(size);
                let color = match hitbox.kind {
                    HitboxKind::Hurt => HURT,
                    HitboxKind::Attack => ATTACK,
                };
                draws.push_rect(shaders, rect, color, WIDTH * scale, id);
            }
        }
    }
}
