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

/// The most repeats a layer that fills the view draws each way from its own place, so that a tiny
/// repeat doesn't draw without end.
const MOST_REPEATS: f32 = 16.0;

/// The repeats a layer draws at besides its own place, to fill the view: whole ones each way.
#[derive(Clone, Copy, Default, PartialEq)]
struct Fill {
    repeat: Vec2,
    /// The least and most repeats from its place, across then up.
    from: [i32; 2],
    to: [i32; 2],
}

impl Fill {
    /// `parallax`'s, drawn at `at`, for a view of the world's rectangle `view`, if it fills.
    fn of(parallax: &Parallax, at: Vec2, view: Option<[Vec2; 2]>) -> Self {
        let mut fill = Self::default();
        let Some([low, high]) = view.filter(|_| parallax.fill) else {
            return fill;
        };
        for axis in 0..2 {
            let repeat = parallax.repeat[axis];
            if repeat > 0.0 && repeat.is_finite() {
                fill.repeat[axis] = repeat;
                // What it carries is within a repeat of it. A cast makes NaN 0.
                let least = ((low[axis] - at[axis]) / repeat).floor();
                let most = ((high[axis] - at[axis]) / repeat).ceil();
                fill.from[axis] = least.clamp(-MOST_REPEATS, 0.0) as i32;
                fill.to[axis] = most.clamp(0.0, MOST_REPEATS) as i32;
            }
        }
        fill
    }

    /// How far each repeat but its own place is from it.
    fn places(self) -> impl Iterator<Item = Vec2> {
        let [across, up] = [0, 1].map(|axis| self.from[axis]..=self.to[axis]);
        let places = up.flat_map(move |y| across.clone().map(move |x| (x, y)));
        (places.filter(|&at| at != (0, 0)))
            .map(move |(x, y)| self.repeat * Vec2::new(x as f32, y as f32))
    }
}

/// An entity shifted this frame, by how much, and the place of its layer's [`Fill`] in
/// [`Shifts::fills`].
#[derive(Clone, Copy)]
struct Shifted {
    entity: Entity,
    shift: Vec3,
    layer: u32,
}

impl Shifted {
    const NONE: Self = Self {
        entity: Entity::DEAD,
        shift: Vec3::ZERO,
        layer: 0,
    };
}

/// How far each shifted entity draws from where it is this frame, kept between frames.
///
/// It allocates nothing once grown.
#[derive(Default)]
pub(super) struct Shifts {
    /// By slot: the entity shifted there, [`Entity::DEAD`] for none.
    by_slot: Vec<Shifted>,
    /// The slots shifted this frame, unset at the next.
    set: Vec<u32>,
    stack: Vec<Entity>,
    /// Each layer's, by its place among this frame's.
    fills: Vec<Fill>,
    /// The tables with an entity whose layer draws more than once, each once.
    filled: Vec<u32>,
}

impl Shifts {
    /// Finds the shift of each entity a [`Parallax`] shifts, seen from `view`, if any.
    ///
    /// `view` is in the world's space. Shifts are from where `drawn_transforms` draws each
    /// [`Parallax`] entity. `seen` is the world's rectangle that the frame draws, for the layers
    /// that fill it, from the frame's origin.
    pub(super) fn find(
        &mut self,
        drawn_transforms: &DrawnTransforms<'_>,
        view: Option<DVec3>,
        seen: Option<[Vec2; 2]>,
    ) {
        for &slot in &self.set {
            self.by_slot[slot as usize] = Shifted::NONE;
        }
        self.set.clear();
        self.fills.clear();
        self.filled.clear();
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
                self.fills.push(Fill::of(of, (at + shift).truncate(), seen));
                self.spread(world, entity, shift, parallax);
            }
        }
    }

    /// Gives `entity` and what it carries `shift` and the last of the layers, except what another
    /// [`Parallax`] shifts.
    fn spread(&mut self, world: &World, entity: Entity, shift: Vec3, parallax: ComponentId) {
        let layer = self.fills.len() - 1;
        let fills = self.fills[layer].places().next().is_some();
        self.stack.clear();
        self.stack.push(entity);
        while let Some(entity) = self.stack.pop() {
            let slot = entity.slot();
            if self.by_slot.len() <= slot {
                self.by_slot.resize(slot + 1, Shifted::NONE);
            }
            self.by_slot[slot] = Shifted {
                entity,
                shift,
                layer: layer as u32,
            };
            self.set.push(slot as u32);
            if fills {
                let (table, _) = world.table_row(entity).expect("a layer's entity is alive");
                if !self.filled.contains(&table) {
                    self.filled.push(table);
                }
            }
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
        if let Some(shifted) = self.by_slot.get(entity.slot())
            && shifted.entity == entity
        {
            matrix.w_axis += shifted.shift.extend(0.0);
        }
        matrix
    }

    /// Whether a layer draws an entity of table `table` more than once.
    pub(super) fn fills(&self, table: u32) -> bool {
        self.filled.contains(&table)
    }

    /// How far from where it draws `entity` draws again, to fill the view.
    pub(super) fn repeats(&self, entity: Entity) -> impl Iterator<Item = Vec2> + use<> {
        let shifted = self.by_slot.get(entity.slot());
        let shifted = shifted.filter(|shifted| shifted.entity == entity);
        let fill = shifted.map_or(Fill::default(), |it| self.fills[it.layer as usize]);
        fill.places()
    }

    /// Whether any entity shifts this frame.
    pub(super) fn any(&self) -> bool {
        !self.set.is_empty()
    }
}
