//! Parallax as each frame draws it: shifting entities and what they carry by their share of the
//! view's movement.

use gg_core::math::{DVec3, Mat4, Vec2, Vec3};

use crate::ecs::ComponentId;
use crate::interpolation::DrawnTransforms;
use crate::{Entity, Parallax, Transform, World};

/// How far an entity of `parallax` at `at` draws from it, seen from `view`.
///
/// `at`, `view` and `anchor` are from `origin`, as a frame's matrices are. Only x and y shift.
pub(crate) fn shift(parallax: &Parallax, at: Vec3, view: Vec3, origin: DVec3) -> Vec3 {
    let anchor = (parallax.anchor.as_dvec2() - origin.truncate()).as_vec2();
    let mut shift = (view.truncate() - anchor) * (Vec2::ONE - parallax.scroll);
    // Where the view is from where the entity draws, by whole repeats.
    let rest = view.truncate() - (at.truncate() + shift);
    for axis in 0..2 {
        let repeat = parallax.repeat[axis];
        if repeat > 0.0 && repeat.is_finite() {
            shift[axis] += (rest[axis] / repeat).round() * repeat;
        }
    }
    shift.extend(0.0)
}

/// How far each shifted entity draws from where it is this frame, kept between frames.
///
/// It allocates nothing once grown.
#[derive(Default)]
pub(super) struct Shifts {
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
    pub(super) fn find(&mut self, drawn_transforms: &DrawnTransforms<'_>, view: Option<DVec3>) {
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
                let shift = shift(of, at, view, drawn_transforms.origin());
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
    pub(super) fn on(&self, entity: Entity, mut matrix: Mat4) -> Mat4 {
        if let Some(&(shifted, shift)) = self.by_slot.get(entity.slot())
            && shifted == entity
        {
            matrix.w_axis += shift.extend(0.0);
        }
        matrix
    }

    /// Whether any entity shifts this frame.
    pub(super) fn any(&self) -> bool {
        !self.set.is_empty()
    }
}
