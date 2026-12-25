//! The world's batched meshes in the renderer's scene, opaque and glass, kept so drawing costs what
//! changed.
//!
//! Each entity with a transform and a batched [`MeshDraw`] ([`MeshDraw::batch`]) has a scene slot. The
//! slot is set as the entity's draw, place, tint, emissive or table changes, and cleared as the entity
//! goes.

use std::mem;

use gg_core::math::DVec3;
use gg_renderer::{MeshDraw, Scene, Shaders};
use gg_world::WorldInternal;

use crate::ecs::ComponentId;
use crate::placed::Placements;
use crate::skins::Skins;
use crate::transform::from_origin;
use crate::{Entity, Transform, World};

/// What the scene holds of the world's batched meshes, by entity slot.
///
/// It is kept from frame to frame, so it allocates nothing once grown.
#[derive(Default)]
pub(crate) struct OpaqueMeshes {
    /// The world held (by serial), with its version and change tick at that time.
    ///
    /// The changes after them are what it holds again. `None` before it holds one.
    seen: Option<(u64, u64, u64)>,
    /// The frame's origin the scene's matrices are from.
    origin: DVec3,
    /// By slot: the entity whose mesh the scene holds there, [`Entity::DEAD`] for none.
    held: Vec<Entity>,
    /// The slots `held` holds an entity in, in no order, so sweeps cost what's held.
    holding: Vec<u32>,
    /// By slot: its index in `holding`, [`NONE`] if not held.
    at: Vec<u32>,
    /// Entities drawn between ticks last frame.
    ///
    /// Once one isn't drawn between ticks, it is set again where the tick left it.
    moved: Vec<Entity>,
    /// By slot: the last pass that set the slot, so a pass sets each slot once.
    set_in: Vec<u32>,
    pass: u32,
    /// Whether a draw that doesn't check was warned of ([`checked`]). Only the first is.
    warned: bool,
    /// How many entities had jumped in the world when last held, and when held before that
    /// ([`World::reset_interpolation`]).
    jumps: [u64; 2],
    /// What the draws held were checked by: the shaders handed out and the run's materials, as
    /// counted. Once either differs, every draw is checked again.
    checked_by: Option<(u32, u32)>,
}

impl OpaqueMeshes {
    /// Has `scene` hold `world`'s batched meshes as `placed` has them draw this frame.
    ///
    /// A skinned entity draws with `skins`' mesh of its own. Meshes are tinted and emissive as `placed`
    /// says, through `shaders`' model shaders. A mesh whose draw doesn't check against `shaders` and
    /// the run's count of `materials` isn't held ([`checked`]). It sets and removes only what changed
    /// since the last call. In another world, that is everything. Else it is each entity that:
    ///
    /// - had its mesh change, or joined a table (spawned, or given a mesh or transform);
    /// - has a mesh whose check changed, looked for over all meshes once `shaders` handed out more
    ///   or `materials` grew;
    /// - `placed` placed again (its shade is among what it places), or draws between ticks, or did
    ///   last frame and doesn't now;
    /// - `skins` gave a mesh of its own this frame;
    /// - is held and went, lost its transform or mesh, or has a mesh that's no longer batched.
    ///   These are found by looking over all held entities, once entities' rows changed;
    /// - is held, set from `origin` (the frame's) once `origin` differs from the last frame's.
    ///
    /// Called once a frame, after `placed` has drawn the world and `skins` found its entities.
    pub(crate) fn hold(
        &mut self,
        world: &World,
        placed: &Placements,
        (skins, shaders, materials): (&Skins, &Shaders, u32),
        scene: &mut Scene,
        origin: DVec3,
    ) {
        let _zone = gg_core::zone!();
        let (serial, version) = world.version();
        let since = match self.seen {
            Some((held, was, tick)) if held == serial => Some((was, tick)),
            _ => None,
        };
        self.seen = Some((serial, version, world.change_tick()));
        self.jumps = [world.interpolation_resets(), self.jumps[0]];
        let pass = self.next_pass(world);
        let drawn = (skins, shaders);
        let checked_by = Some((shaders.count(), materials));
        let recheck = mem::replace(&mut self.checked_by, checked_by) != checked_by;
        let moved_origin = self.origin != origin;
        self.origin = origin;
        if since.is_none() {
            scene.clear();
            for &slot in &self.holding {
                self.held[slot as usize] = Entity::DEAD;
                self.at[slot as usize] = NONE;
            }
            self.holding.clear();
            self.moved.clear();
        }
        let (Some(mesh), Some(transform)) = (
            world.component::<MeshDraw>(),
            world.component::<Transform>(),
        ) else {
            return;
        };
        let ids = (mesh, transform);
        if since.is_some_and(|(was, _)| was != version) {
            // Backward, so a slot let go moves only slots already looked at.
            let mut i = self.holding.len();
            while i > 0 {
                i -= 1;
                let slot = self.holding[i];
                if opaque(world, ids, self.held[slot as usize]).is_none() {
                    scene.remove(slot);
                    self.release(slot as usize);
                }
            }
        }
        if moved_origin && since.is_some() {
            for i in 0..self.holding.len() {
                let entity = self.held[self.holding[i] as usize];
                if let Some(draw) = opaque(world, ids, entity) {
                    self.set(world, placed, drawn, scene, entity, draw, pass);
                }
            }
        }
        for table in world.tables() {
            let Some(meshes) = table.column::<MeshDraw>(mesh) else {
                continue;
            };
            if !table.has(transform) {
                continue;
            }
            let entities = table.entities();
            let marks = [table.changed(mesh).expect("it has meshes"), table.joined()];
            let since = since.map(|(_, tick)| tick);
            let marked = |tick| marks.iter().any(|marks| marks.since(tick));
            if !recheck && !since.is_none_or(marked) {
                continue;
            }
            for (row, &entity) in entities.iter().enumerate() {
                let changed =
                    since.is_none_or(|tick| marks.iter().any(|marks| marks.row(row) > tick));
                if !changed && !recheck {
                    continue;
                }
                let (slot, draw) = (entity.slot(), &meshes[row]);
                let run = (shaders, materials);
                let held = self.held[slot] == entity;
                if draw.batch().is_some() && checked(world, entity, draw, run, &mut self.warned) {
                    // Checked again, a held draw is set again only if it changed.
                    if changed || !held {
                        self.set(world, placed, drawn, scene, entity, draw, pass);
                    }
                } else if held {
                    scene.remove(slot as u32);
                    self.release(slot);
                }
            }
        }
        let mut moved = std::mem::take(&mut self.moved);
        let placed_again = placed.changed().iter().chain(placed.moving()).chain(&moved);
        for &entity in placed_again.chain(skins.fresh()) {
            if self.held[entity.slot()] == entity
                && let Some(draw) = opaque(world, ids, entity)
            {
                self.set(world, placed, drawn, scene, entity, draw, pass);
            }
        }
        moved.clear();
        let held = |entity: &Entity| self.held[entity.slot()] == *entity;
        moved.extend(placed.moving().iter().copied().filter(held));
        self.moved = moved;
    }

    /// Sets `entity`'s `draw` (or its skinned mesh), shaded, in its slot of `scene`, unless pass
    /// `pass` already has.
    #[expect(
        clippy::too_many_arguments,
        reason = "what setting a slot reads, each apart"
    )]
    fn set(
        &mut self,
        world: &World,
        placed: &Placements,
        (skins, shaders): (&Skins, &Shaders),
        scene: &mut Scene,
        entity: Entity,
        draw: &MeshDraw,
        pass: u32,
    ) {
        let slot = entity.slot();
        if self.set_in[slot] == pass {
            return;
        }
        self.set_in[slot] = pass;
        if self.at[slot] == NONE {
            self.at[slot] = self.holding.len() as u32;
            self.holding.push(slot as u32);
        } else if world.jumped_since(entity, self.jumps[1]) {
            // Emptied first, its slot forgets where it was, so it writes no motion.
            scene.remove(slot as u32);
        }
        self.held[slot] = entity;
        let place = placed
            .drawn(world, entity)
            .expect("a drawn entity is placed");
        let id = world.id(entity).expect("a row's entity is alive").get();
        let matrix = from_origin(place.matrix, self.origin);
        let draw = skins.draw_of(entity, draw);
        let draw = placed.shade(world, entity).on(&draw, shaders);
        scene.set(slot as u32, matrix, &draw, id);
    }

    /// Lets go of `slot`'s entity.
    fn release(&mut self, slot: usize) {
        self.held[slot] = Entity::DEAD;
        let i = std::mem::replace(&mut self.at[slot], NONE);
        self.holding.swap_remove(i as usize);
        if let Some(&moved) = self.holding.get(i as usize) {
            self.at[moved as usize] = i;
        }
    }

    /// Starts a pass, with room for `world`'s slots; returns its number.
    fn next_pass(&mut self, world: &World) -> u32 {
        let slots = world.slots();
        if self.held.len() < slots {
            self.held.resize(slots, Entity::DEAD);
            self.set_in.resize(slots, 0);
            self.at.resize(slots, NONE);
        }
        // Passes are numbered from 1, so 0 means none. After 2^32 passes, numbering restarts from 1
        // with no slot counted as set.
        self.pass = self.pass.checked_add(1).unwrap_or_else(|| {
            self.set_in.fill(0);
            1
        });
        self.pass
    }
}

/// Not held, in [`OpaqueMeshes::at`].
const NONE: u32 = u32::MAX;

/// Whether `entity`'s `draw` names only what a world's draw may ([`MeshDraw::check`]), by the run's
/// shaders and its count of materials.
///
/// A world's text, from a peer, a server or a snapshot, can name any shader and material. A draw
/// that doesn't check draws nothing, held or pushed. The first is warned of, setting `warned`.
pub(crate) fn checked(
    world: &World,
    entity: Entity,
    draw: &MeshDraw,
    (shaders, materials): (&Shaders, u32),
    warned: &mut bool,
) -> bool {
    let Err(bad) = draw.check(shaders, materials) else {
        return true;
    };
    if !mem::replace(warned, true) {
        // Written only here, because frames check draws again.
        let error = bad.error();
        let id = world.id(entity).expect("a row's entity is alive");
        gg_core::log_warn!(
            error,
            entity = %id,
            "Entity {id}'s MeshDraw draws nothing: {error:#}. Later draws like it aren't warned of"
        );
    }
    false
}

/// `entity`'s mesh, if alive with a transform and batched.
///
/// It finds them by the component ids `(mesh, transform)`, so it hashes nothing.
fn opaque(
    world: &World,
    (mesh, transform): (ComponentId, ComponentId),
    entity: Entity,
) -> Option<&MeshDraw> {
    let (table, row) = world.table_row(entity)?;
    let table = &world.tables()[table as usize];
    if !table.has(transform) {
        return None;
    }
    let draw = table.column::<MeshDraw>(mesh)?.get(row as usize)?;
    draw.batch().is_some().then_some(draw)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use gg_core::math::{DAffine3, Mat4, Vec3, Vec4};
    use gg_renderer::{AlphaMode, Blend, Uploads};
    use gg_world::WorldInternal;

    use super::*;
    use crate::interpolation::{self, Past};
    use crate::testing::at;
    use crate::testing::model_draw;
    use crate::transform::from_origin;
    use crate::{Emissive, Tint};

    /// A draw through [`shaders`]' game shader that writes depth if `opaque`, else blends.
    fn draw(opaque: bool) -> MeshDraw {
        MeshDraw::from_parts(0, 1, opaque, false, &[1; 16]).expect("16 bytes")
    }

    /// Shaders with a game's shader after the sprite shader, taking 16 bytes, which [`draw`]'s
    /// draws name. A world's draws draw only through a game's shader or a model shader.
    fn shaders() -> Shaders {
        let mut shaders = Shaders::default();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/flat_color.slang");
        let flat = shaders.add::<[f32; 3], Vec4>("flat color", &fixture, Blend::Opaque);
        flat.expect("the shader compiles");
        assert_eq!(shaders.count(), 2, "the sprite shader's and the game's");
        shaders
    }

    /// What a scene holds: each slot's transform, ID and draw.
    type Held = BTreeMap<u32, (Mat4, u64, MeshDraw)>;

    /// Draws a frame like the app does, and returns the slots changed.
    ///
    /// The frame is `alpha` of the way on from `past` (the latest tick started at change tick
    /// `started`). It applies the scene's changes to `held`.
    fn frame(
        world: &mut World,
        (placed, opaque, scene, shaders): &mut (Placements, OpaqueMeshes, Scene, Shaders),
        (past, alpha, started): (&Past, f32, u64),
        held: &mut Held,
    ) -> Vec<u32> {
        placed.place(world, world.component::<MeshDraw>());
        placed.draw(world, past, alpha, started, world.component::<MeshDraw>());
        // The material of `model_draw`'s draws.
        let drawn = (&Skins::default(), &*shaders, 1);
        opaque.hold(world, placed, drawn, scene, DVec3::ZERO);
        world.advance();
        let mut changed = Vec::new();
        for change in scene.changes() {
            match change {
                Some((slot, set)) => {
                    changed.push(slot);
                    match set {
                        Some(set) => held.insert(slot, set),
                        None => held.remove(&slot),
                    };
                }
                None => held.clear(),
            }
        }
        Uploads::default().take_scene(scene);
        changed.sort_unstable();
        changed.dedup();
        changed
    }

    /// The scene holds each placed opaque mesh with a transform, with its ID, and changes only what
    /// changed.
    ///
    /// - A mesh placed again, because its parent moved.
    /// - A mesh that came, went or blends now.
    /// - Everything, in a restored world.
    /// - A mesh between ticks, each frame and once more as it stops.
    #[test]
    fn the_scene_holds_the_opaque_meshes_as_they_change() {
        let mut world = World::default();
        let a = world.spawn((at(1.0), draw(true)));
        let parent = world.spawn(at(2.0));
        let b = world.spawn((at(3.0), draw(true)));
        world.set_parent(b, Some(parent)).expect("no cycle");
        world.spawn((at(4.0), draw(false)));
        world.spawn(draw(true));
        let mut state = (
            Placements::default(),
            OpaqueMeshes::default(),
            Scene::default(),
            shaders(),
        );
        let mut held = Held::new();
        let past = Past::default();
        let still = (&past, 1.0, 0);
        let slot = |entity: Entity| entity.slot() as u32;
        let id = |world: &World, entity| world.id(entity).expect("alive").get();

        assert_eq!(
            frame(&mut world, &mut state, still, &mut held),
            [slot(a), slot(b)]
        );
        let carried = at(2.0).matrix() * at(3.0).matrix();
        // As the scene holds them, from the frame's origin.
        let want = |world: &World, a_at: DAffine3, b_at: DAffine3| {
            let [a_at, b_at] = [a_at, b_at].map(|at| from_origin(at, DVec3::ZERO));
            Held::from([
                (slot(a), (a_at, id(world, a), draw(true))),
                (slot(b), (b_at, id(world, b), draw(true))),
            ])
        };
        assert_eq!(held, want(&world, at(1.0).matrix(), carried));
        assert_eq!(frame(&mut world, &mut state, still, &mut held), [0; 0]);

        world
            .get_mut::<Transform>(parent)
            .expect("it has one")
            .translation
            .y = 1.0;
        assert_eq!(frame(&mut world, &mut state, still, &mut held), [slot(b)]);
        let carried = world.global_transform(b).expect("alive").matrix;
        assert_eq!(held, want(&world, at(1.0).matrix(), carried));

        world.insert(a, draw(false)).expect("alive");
        assert_eq!(frame(&mut world, &mut state, still, &mut held), [slot(a)]);
        world.despawn(b).expect("alive");
        assert_eq!(frame(&mut world, &mut state, still, &mut held), [slot(b)]);
        assert_eq!(held, Held::new());
        let e = world.spawn((at(5.0), draw(true)));
        assert_eq!(frame(&mut world, &mut state, still, &mut held), [slot(e)]);
        let copy = world.clone();
        world.clone_from(&copy);
        assert_eq!(frame(&mut world, &mut state, still, &mut held), [slot(e)]);
        let only_e =
            |world: &World, matrix| Held::from([(slot(e), (matrix, id(world, e), draw(true)))]);
        assert_eq!(held, only_e(&world, at(5.0).matrix_from(DVec3::ZERO)));

        // A tick that moves it, drawn on its way for two frames; then a tick that doesn't.
        let mut past = Past::default();
        past.capture(&mut world);
        let started = world.change_tick();
        world
            .get_mut::<Transform>(e)
            .expect("it has one")
            .translation
            .x = 6.0;
        past.resolve(&world);
        for alpha in [0.5, 0.75] {
            let changed = frame(&mut world, &mut state, (&past, alpha, started), &mut held);
            assert_eq!(changed, [slot(e)], "{alpha}");
            let way = interpolation::between(&at(5.0), &at(6.0), alpha).matrix();
            assert_eq!(held, only_e(&world, from_origin(way, DVec3::ZERO)));
        }
        past.capture(&mut world);
        let started = world.change_tick();
        past.resolve(&world);
        let settled = frame(&mut world, &mut state, (&past, 0.25, started), &mut held);
        assert_eq!(settled, [slot(e)]);
        assert_eq!(held, only_e(&world, at(6.0).matrix_from(DVec3::ZERO)));
        let after = frame(&mut world, &mut state, (&past, 0.5, started), &mut held);
        assert_eq!(after, [0; 0]);

        // Its slot empties as it teleports, and forgets where it was, so it writes no motion. So
        // it does where its mesh changes in the same tick, as at a respawn.
        world.teleport(e, at(9.0)).expect("alive");
        world.insert(e, draw(true)).expect("alive");
        let (placed, opaque, scene, shaders) = &mut state;
        let meshes = world.component::<MeshDraw>();
        placed.place(&world, meshes);
        placed.draw(&world, still.0, still.1, still.2, meshes);
        let drawn = (&Skins::default(), &*shaders, 1);
        opaque.hold(&world, placed, drawn, scene, DVec3::ZERO);
        let changes = scene.changes().flatten();
        let sets: Vec<_> = changes.map(|(slot, set)| (slot, set.is_some())).collect();
        assert_eq!(sets, [(slot(e), false), (slot(e), true)]);
    }

    /// A model's draw takes its entity's tint times its ancestors' tints, and its emissive plus theirs.
    ///
    /// - A tinted root (like a model's) tints what it carries.
    /// - A tinted child under it multiplies.
    /// - Changing or removing a tint sets what it tints again the next frame.
    /// - An emissive reaches what its entity carries, and emissives add.
    ///
    /// Untinted draws stay white. A draw through another shader takes no tint or emissive.
    #[test]
    fn model_draws_take_the_tints_and_glows_they_inherit() {
        let mut shaders = shaders();
        let model = model_draw(&mut shaders, AlphaMode::Opaque);
        let mut state = (
            Placements::default(),
            OpaqueMeshes::default(),
            Scene::default(),
            shaders,
        );
        let mut world = World::default();
        let (red, half) = (Vec4::new(1.0, 0.0, 0.0, 1.0), Vec4::splat(0.5));
        let root = world.spawn((at(0.0), Tint(red)));
        let node = world.spawn((at(1.0), model));
        let inner = world.spawn((at(2.0), model, Tint(half)));
        let plain = world.spawn((at(3.0), model));
        let other = world.spawn((at(4.0), draw(true), Tint(half)));
        world.set_parent(node, Some(root)).expect("no cycle");
        world.set_parent(inner, Some(node)).expect("no cycle");
        let mut held = Held::new();
        let still = (&Past::default(), 1.0, 0);
        let slot = |entity: Entity| entity.slot() as u32;
        // Each of the four's draw as the scene holds it.
        let drawn = |held: &Held| [node, inner, plain, other].map(|entity| held[&slot(entity)].2);
        let tinted = |state: &(_, _, _, Shaders), tint| model.tinted(tint, &state.3);

        frame(&mut world, &mut state, still, &mut held);
        let want = [
            tinted(&state, red),
            tinted(&state, red * half),
            model,
            draw(true),
        ];
        assert_eq!(drawn(&held), want);
        assert_ne!(want[0], model, "a tinted model draw differs");

        let green = Vec4::new(0.0, 1.0, 0.0, 1.0);
        world.get_mut::<Tint>(root).expect("tinted").0 = green;
        let changed = frame(&mut world, &mut state, still, &mut held);
        assert_eq!(changed, [slot(node), slot(inner)]);
        let want = [
            tinted(&state, green),
            tinted(&state, green * half),
            model,
            draw(true),
        ];
        assert_eq!(drawn(&held), want);

        world.remove::<Tint>(inner).expect("alive");
        assert_eq!(
            frame(&mut world, &mut state, still, &mut held),
            [slot(inner)]
        );
        world.remove::<Tint>(root).expect("alive");
        let changed = frame(&mut world, &mut state, still, &mut held);
        assert_eq!(changed, [slot(node), slot(inner)]);
        assert_eq!(drawn(&held), [model, model, model, draw(true)]);
        assert_eq!(frame(&mut world, &mut state, still, &mut held), [0; 0]);

        let orange = Vec3::new(2.0, 1.0, 0.0);
        for entity in [root, inner, other] {
            world.insert(entity, Emissive(orange)).expect("alive");
        }
        let changed = frame(&mut world, &mut state, still, &mut held);
        assert_eq!(changed, [slot(node), slot(inner), slot(other)]);
        let emitting = |state: &(_, _, _, Shaders), emissive| model.emitting(emissive, &state.3);
        let want = [
            emitting(&state, orange),
            emitting(&state, orange * 2.0),
            model,
            draw(true),
        ];
        assert_eq!(drawn(&held), want);
        assert_ne!(want[0], model, "an emitting model draw differs");
    }

    /// The scene lets go of each held mesh that went, in any order, and keeps the rest.
    ///
    /// Each despawn, lost transform or blending draw is found by the sweep over held slots, which
    /// a slot let go reorders.
    #[test]
    fn the_scene_lets_go_of_meshes_that_went_in_any_order() {
        let mut world = World::default();
        let meshes: Vec<Entity> = (0..8)
            .map(|i| world.spawn((at(i as f32), draw(true))))
            .collect();
        let mut state = (
            Placements::default(),
            OpaqueMeshes::default(),
            Scene::default(),
            shaders(),
        );
        let mut held = Held::new();
        let still = (&Past::default(), 1.0, 0);
        let slots = |entities: &[Entity]| -> Vec<u32> {
            let mut slots: Vec<u32> = entities.iter().map(|e| e.slot() as u32).collect();
            slots.sort_unstable();
            slots
        };
        frame(&mut world, &mut state, still, &mut held);
        assert_eq!(held.keys().copied().collect::<Vec<_>>(), slots(&meshes));

        world.despawn(meshes[0]).expect("alive");
        world.remove::<Transform>(meshes[5]).expect("alive");
        world.despawn(meshes[7]).expect("alive");
        world.insert(meshes[3], draw(false)).expect("alive");
        let gone = [meshes[0], meshes[3], meshes[5], meshes[7]];
        assert_eq!(
            frame(&mut world, &mut state, still, &mut held),
            slots(&gone)
        );
        let kept = [meshes[1], meshes[2], meshes[4], meshes[6]];
        assert_eq!(held.keys().copied().collect::<Vec<_>>(), slots(&kept));
        assert_eq!(state.1.holding.len(), 4);

        let again = world.spawn((at(9.0), draw(true)));
        world.despawn(meshes[2]).expect("alive");
        let changed = frame(&mut world, &mut state, still, &mut held);
        assert_eq!(changed, slots(&[again, meshes[2]]));
        let kept = [meshes[1], meshes[4], meshes[6], again];
        assert_eq!(held.keys().copied().collect::<Vec<_>>(), slots(&kept));
        let opaque = &state.1;
        for (i, &slot) in opaque.holding.iter().enumerate() {
            assert_eq!(opaque.at[slot as usize], i as u32);
        }
    }

    /// A moved frame origin has the scene hold every opaque mesh again from that origin.
    ///
    /// It does so though none moved, including a child where its parent carries it. A later frame
    /// from that origin changes nothing.
    #[test]
    fn the_scene_holds_every_mesh_again_from_a_moved_origin() {
        let mut world = World::default();
        let far = Transform {
            translation: DVec3::new(1.0e6 + 0.25, 0.0, -1.0e6),
            ..Transform::IDENTITY
        };
        let a = world.spawn((far, draw(true)));
        let b = world.spawn((at(3.0), draw(true)));
        world.set_parent(b, Some(a)).expect("no cycle");
        let (mut placed, mut opaque) = (Placements::default(), OpaqueMeshes::default());
        let mut scene = Scene::default();
        let (past, shaders) = (Past::default(), shaders());
        // The slots the frame from `origin` sets, with their transforms.
        let mut hold = |world: &mut World, origin: DVec3| {
            placed.place(world, world.component::<MeshDraw>());
            placed.draw(world, &past, 1.0, 0, world.component::<MeshDraw>());
            let drawn = (&Skins::default(), &shaders, 0);
            opaque.hold(world, &placed, drawn, &mut scene, origin);
            world.advance();
            let changes = scene.changes();
            let mut set: Vec<(u32, Mat4)> = changes
                .filter_map(|change| Some((change?.0, change?.1?.0)))
                .collect();
            Uploads::default().take_scene(&mut scene);
            set.sort_by_key(|&(slot, _)| slot);
            set
        };
        let first = DVec3::new(1_000_448.0, 0.0, -1_000_448.0);
        hold(&mut world, first);
        assert_eq!(hold(&mut world, first), []);
        let moved = first + DVec3::new(1024.0, 0.0, 0.0);
        let place = |entity: Entity| {
            let global = world.global_transform(entity).expect("alive");
            (entity.slot() as u32, from_origin(global.matrix, moved))
        };
        let mut want = vec![place(a), place(b)];
        want.sort_by_key(|&(slot, _)| slot);
        assert_eq!(hold(&mut world, moved), want);
        assert_eq!(hold(&mut world, moved), []);
    }
}
