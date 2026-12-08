//! Parallax: what an entity draws scrolls by a share of the view's movement, so far layers drift
//! slower than the world and near ones faster.

use gg_core::math::{DVec3, Mat4, Vec2, Vec3};

use crate::ecs::ComponentId;
use crate::interpolation::DrawnTransforms;
use crate::{Component, Entity, Transform, World};

#[cfg(test)]
mod tests;

/// Draws an entity, and what it carries, shifted so it scrolls by `scroll` of the view's movement.
///
/// The view is the game's camera, or the viewpoint a layer sets. A `scroll` of 1 scrolls with the
/// world, 0 stays put on screen like a sky, and 0.5 drifts at half speed like far hills. Above 1
/// scrolls faster, like a foreground. Each axis scrolls apart, so a layer can scroll only across.
///
/// - The entity draws where it is while the view's center is on `anchor`. So a scene whose
///   layers anchor where its camera starts looks as placed until the camera moves.
/// - A `repeat` above 0 wraps that axis. The entity draws moved by whole repeats to stay within
///   half a repeat of the view's center. A sprite a repeat wider than the view whose texture
///   tiles by the repeat ([`Sprite::rect`] past 1, a repeating sampler) then covers the view
///   endlessly.
/// - Only drawing moves. Transforms, physics, hashes and snapshots are as without it. Picks find
///   the entity where it draws. Overlays (colliders, bounds) draw where it is.
/// - The nearest `Parallax` up the hierarchy shifts an entity. One under another shifts by its
///   own alone.
/// - An emitter's particles are born where it draws, and those in flight don't follow it.
/// - Without a camera or a set viewpoint, nothing shifts. The editor's own view shows layers as
///   the game's camera sees them.
///
/// [`Sprite::rect`]: crate::Sprite::rect
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Parallax {
    /// The share of the view's movement it scrolls by, across then up.
    #[reflect(default = Vec2::splat(0.5))]
    pub scroll: Vec2,
    /// The distance it wraps by, across then up, in world units. 0 doesn't wrap.
    pub repeat: Vec2,
    /// Where in the world the view's center sees the entity where it is.
    pub anchor: Vec2,
}

impl Default for Parallax {
    /// Half the view's movement from the world's origin, without wrapping.
    fn default() -> Self {
        Self {
            scroll: Vec2::splat(0.5),
            repeat: Vec2::ZERO,
            anchor: Vec2::ZERO,
        }
    }
}

impl Parallax {
    /// How far an entity of this parallax at `at` draws from it, seen from `view`.
    ///
    /// `at`, `view` and `anchor` are from `origin`, as a frame's matrices are. Only x and y shift.
    pub(crate) fn shift(&self, at: Vec3, view: Vec3, origin: DVec3) -> Vec3 {
        let anchor = (self.anchor.as_dvec2() - origin.truncate()).as_vec2();
        let mut shift = (view.truncate() - anchor) * (Vec2::ONE - self.scroll);
        // Where the view is from where the entity draws, by whole repeats.
        let rest = view.truncate() - (at.truncate() + shift);
        for axis in 0..2 {
            let repeat = self.repeat[axis];
            if repeat > 0.0 && repeat.is_finite() {
                shift[axis] += (rest[axis] / repeat).round() * repeat;
            }
        }
        shift.extend(0.0)
    }
}

/// How far each shifted entity draws from where it is this frame, kept between frames.
///
/// It allocates nothing once grown.
#[derive(Default)]
pub(crate) struct Shifts {
    /// By slot: the entity shifted there and its shift, [`Entity::DEAD`] for none.
    by_slot: Vec<(Entity, Vec3)>,
    /// The slots shifted this frame, unset at the next.
    set: Vec<u32>,
    stack: Vec<Entity>,
}

impl Shifts {
    /// Finds the shift of each entity a [`Parallax`] shifts, seen from `view`, if any.
    ///
    /// `view` is in the world's space. Shifts are from where `drawn_transforms` draws each
    /// [`Parallax`] entity.
    pub(crate) fn find(&mut self, drawn_transforms: &DrawnTransforms<'_>, view: Option<DVec3>) {
        for &slot in &self.set {
            self.by_slot[slot as usize] = (Entity::DEAD, Vec3::ZERO);
        }
        self.set.clear();
        let world = drawn_transforms.world();
        let (Some(view), Some(parallax)) = (view, world.component::<Parallax>()) else {
            return;
        };
        let view = (view - drawn_transforms.origin()).as_vec3();
        let transform = world.component::<Transform>();
        for (table, rows) in world.tables().iter().enumerate() {
            let Some(parallaxes) = rows.column::<Parallax>(parallax) else {
                continue;
            };
            let placed = transform.is_some_and(|id| rows.has(id));
            for (row, (&entity, of)) in rows.entities().iter().zip(parallaxes).enumerate() {
                // An entity without a transform carries its children as if at the origin.
                let at = match placed {
                    true => drawn_transforms.matrix(table, row).w_axis.truncate(),
                    false => (-drawn_transforms.origin()).as_vec3(),
                };
                let shift = of.shift(at, view, drawn_transforms.origin());
                self.spread(world, entity, shift, parallax);
            }
        }
    }

    /// Gives `entity` and what it carries `shift`, except what another [`Parallax`] shifts.
    fn spread(&mut self, world: &World, entity: Entity, shift: Vec3, parallax: ComponentId) {
        self.stack.clear();
        self.stack.push(entity);
        while let Some(entity) = self.stack.pop() {
            let slot = entity.slot();
            if self.by_slot.len() <= slot {
                self.by_slot.resize(slot + 1, (Entity::DEAD, Vec3::ZERO));
            }
            self.by_slot[slot] = (entity, shift);
            self.set.push(slot as u32);
            let children = world.children(entity).into_iter().flatten();
            let own = |child: &Entity| {
                let (table, _) = world.table_row(*child).expect("a child is alive");
                !world.tables()[table as usize].has(parallax)
            };
            self.stack.extend(children.filter(own));
        }
    }

    /// `matrix`, shifted as `entity` is.
    pub(crate) fn on(&self, entity: Entity, mut matrix: Mat4) -> Mat4 {
        if let Some(&(shifted, shift)) = self.by_slot.get(entity.slot())
            && shifted == entity
        {
            matrix.w_axis += shift.extend(0.0);
        }
        matrix
    }

    /// Whether any entity shifts this frame.
    pub(crate) fn any(&self) -> bool {
        !self.set.is_empty()
    }
}
