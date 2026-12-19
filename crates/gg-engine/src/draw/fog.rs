//! Fog of war as each frame draws it: each fogged map's tiles' states where sights draw, and which
//! entities [`HideInFog`] hides.

use gg_core::math::{Mat4, Vec3, Vec4};
use gg_renderer::{Draws, Sprite};

use crate::ecs::ComponentId;
use crate::fog_of_war::{DIM, EXPLORED, SEEN, UNSEEN, mark, size};
use crate::interpolation::DrawnTransforms;
use crate::{Entity, FogOfWar, HideInFog, Sight, TileMap, Transform, World};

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

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Vec2, Vec3};

    use super::*;
    use crate::Tile;
    use crate::interpolation::Past;
    use crate::placed::Placements;

    /// A map `columns` by `rows` of floor at `transform`, fogged by `fog`.
    fn fogged(
        world: &mut World,
        columns: usize,
        rows: usize,
        transform: Transform,
        fog: FogOfWar,
    ) -> Entity {
        let map = TileMap {
            tiles: vec![".".repeat(columns); rows],
            legend: vec![Tile::new('.', 0)].into(),
            ..TileMap::default()
        };
        world.spawn((transform, map, fog))
    }

    fn at(x: f64, y: f64) -> Transform {
        Transform::from_translation(DVec3::new(x, y, 0.0))
    }

    /// What a frame of `world` finds of its fog, drawn as the tick left it.
    fn found(world: &World, shown: bool) -> Fogs {
        let past = Past::default();
        let placed = Placements::of(world, &past, 1.0);
        let drawn =
            DrawnTransforms::new(world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
        let mut fogs = Fogs {
            shown,
            ..Fogs::default()
        };
        fogs.find(&drawn);
        fogs
    }

    /// A frame finds tiles seen where sights draw, dims those explored, hides [`HideInFog`] entities
    /// on tiles not seen with what they carry, and shows those off every map.
    #[test]
    fn frames_find_whats_seen_and_hide_the_rest() {
        let mut world = World::seeded(1);
        let fog = FogOfWar {
            explored: vec!["##  ".into()],
            ..FogOfWar::default()
        };
        let map = fogged(&mut world, 4, 1, at(0.0, 0.0), fog);
        world.spawn((
            at(0.5, -0.5),
            Sight {
                radius: 0.5,
                groups: 1,
            },
        ));
        let sprite = Sprite::default();
        let near = world.spawn((at(0.5, -0.5), sprite, HideInFog));
        let far = world.spawn((at(3.5, -0.5), sprite, HideInFog));
        let carried = world.spawn((at(0.0, 0.0), sprite));
        world.set_parent(carried, Some(far)).expect("alive");
        let away = world.spawn((at(50.0, 50.0), sprite, HideInFog));
        let fogs = found(&world, true);
        assert!(!fogs.hides(near), "on a tile seen");
        assert!(
            fogs.hides(far) && fogs.hides(carried),
            "on a tile unseen, with what it carries"
        );
        assert!(!fogs.hides(away), "on no map");
        assert!(fogs.seen(Vec3::new(0.5, -0.5, 0.0)) && !fogs.seen(Vec3::new(1.5, -0.5, 0.0)));
        let mut runs = Vec::new();
        fogs.draw(|fogged, run, sprite| {
            assert_eq!(fogged.id, world.id(map).expect("alive").get());
            let middle = run.w_axis.truncate().truncate();
            runs.push((middle, run.x_axis.x, sprite.color));
        });
        let fog = FogOfWar::default();
        assert_eq!(
            runs,
            [
                (Vec2::new(1.5, -0.5), 1.0, fog.remembered),
                (Vec2::new(3.0, -0.5), 2.0, fog.hidden),
            ],
            "the seen tile draws no fog; the explored one dims; the rest are dark, as one run"
        );
        let stopped = found(&world, false);
        assert!(
            stopped.maps.is_empty() && !stopped.hides(far),
            "a stopped game has no fog"
        );
    }
}
