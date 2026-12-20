//! Skinned models in the frame.
//!
//! Each entity of a model's skinned part draws its own copy of the model's skinned mesh, so
//! instances pose apart. Each frame gives the renderer the joints' matrices, from where the joints
//! draw. The renderer's skin pass moves the copy's vertices by those matrices ([`Draws::skin`]).
//!
//! The pass writes into the frame's own buffer and leaves the copy as it was. So a copy whose
//! entity went is kept a while. The next entity of that mesh draws it at once, streaming nothing
//! and adding no mesh.

use std::sync::Arc;

use gg_core::math::Mat4;
use gg_renderer::{Draws, Mesh, MeshDraw, Meshes, ModelMesh, PackedVertex};
use gg_world::models::{ModelNodes, ModelNodesCache, Nodes};

use crate::model::Made;
use crate::placed::Placements;
use crate::{Entity, Model, ModelRoot, World};

/// The skinned entities' own meshes, kept from frame to frame.
///
/// Keeping them means a frame allocates nothing once each entity has one. A model's mesh is copied
/// only for an entity with none, when no copy is spare.
#[derive(Default)]
pub(crate) struct Skins {
    copies: Copies,
    /// Fallback node cache used only when `world` has no [`ModelNodes`] resource.
    nodes: ModelNodesCache,
}

/// Per-entity skinned mesh copies and spare pool, split from [`Skins::nodes`] so fallback node
/// resolution can borrow the cache while mutating copies.
#[derive(Default)]
struct Copies {
    /// Indexed by slot: the entity in that slot with a mesh of its own, if any.
    own: Vec<Option<Own>>,
    /// The slots `own` holds a mesh in.
    held: Vec<u32>,
    /// Copies whose entities went, with the frame they went in.
    ///
    /// A copy is kept for [`SPARE_FRAMES`] while it copies its model's current mesh.
    spare: Vec<(Copied, u64)>,
    /// The entities given a mesh of their own this frame. The scene sets their draws again.
    fresh: Vec<Entity>,
    /// Frames found so far.
    frame: u64,
}

/// How long a copy is kept spare, in frames: some ten seconds at 60 a second.
///
/// It is long enough that an entity spawned as another goes, like a respawn, takes the copy. It is
/// short enough that a departed crowd's copies and memory soon go.
pub(crate) const SPARE_FRAMES: u64 = 600;

/// An entity's own mesh, and the frame it was last found in.
struct Own {
    entity: Entity,
    copy: Copied,
    found: u64,
}

/// A copy of a model's skinned mesh, with its source and the model's and primitive's indices.
struct Copied {
    of: Arc<ModelMesh>,
    from: (usize, usize),
    mesh: Mesh<PackedVertex>,
}

impl Copied {
    /// Whether it still copies model `from`'s primitive's mesh as `made` has it.
    ///
    /// A model read again, or another model in its place, makes it no longer current.
    fn current(&self, made: &[Made]) -> bool {
        let (model, primitive) = self.from;
        let of = made.get(model).and_then(|made| made.skinned.get(primitive));
        of.and_then(Option::as_ref)
            .is_some_and(|of| Arc::ptr_eq(of, &self.of))
    }
}

impl Skins {
    /// Finds `world`'s skinned entities and skins them.
    ///
    /// A skinned entity is a part of a model, as `made` has it, whose node has a skin and draws a
    /// skinned mesh.
    ///
    /// - An entity with no mesh of its own gets a spare copy of its model's mesh. Otherwise it gets
    ///   a copy that `meshes` adds.
    /// - `draws` skins each entity by its joints, where `placed` has the joints draw. A joint's
    ///   matrix takes the mesh's space as bound to the entity's space as the joint draws now. A
    ///   despawned joint stays as bound.
    /// - A mesh whose entity went is spare for [`SPARE_FRAMES`].
    /// - A mesh whose entity is alive but no longer skinned is removed from `meshes`. The scene may
    ///   still draw it. A spare mesh past its time, or whose model's mesh changed, is removed too.
    ///
    /// Called once a frame, after `placed` has drawn the world.
    pub(crate) fn find(
        &mut self,
        world: &World,
        placed: &Placements,
        made: &[Made],
        meshes: &mut Meshes,
        draws: &mut Draws,
    ) {
        self.copies.frame += 1;
        self.copies.fresh.clear();
        let assets = world.assets();
        let version = world.version();
        if let Some(shared) = world.resource::<ModelNodes>() {
            let mut read = shared.read();
            for (root, &ModelRoot(model)) in world.query::<(Entity, &ModelRoot)>() {
                let (Some(nodes), Some(made), Some(id)) =
                    (assets.nodes(model), made.get(model.index()), world.id(root))
                else {
                    continue;
                };
                if nodes.skins.is_empty() {
                    continue;
                }
                let parts_len = nodes.parts.len();
                if let Some(resolved) = read.get(version, root, model, parts_len) {
                    Self::skin_root(
                        &mut self.copies,
                        (world, placed),
                        (model, nodes, made),
                        (meshes, draws),
                        resolved,
                    );
                } else {
                    drop(read);
                    {
                        let mut write = shared.write();
                        write.sync(version);
                        let resolved = write.resolve(world, root, id, model, parts_len);
                        Self::skin_root(
                            &mut self.copies,
                            (world, placed),
                            (model, nodes, made),
                            (meshes, draws),
                            resolved,
                        );
                    }
                    read = shared.read();
                }
            }
        } else {
            self.nodes.sync(version);
            for (root, &ModelRoot(model)) in world.query::<(Entity, &ModelRoot)>() {
                let (Some(nodes), Some(made), Some(id)) =
                    (assets.nodes(model), made.get(model.index()), world.id(root))
                else {
                    continue;
                };
                if nodes.skins.is_empty() {
                    continue;
                }
                let resolved = self
                    .nodes
                    .resolve(world, root, id, model, nodes.parts.len());
                Self::skin_root(
                    &mut self.copies,
                    (world, placed),
                    (model, nodes, made),
                    (meshes, draws),
                    resolved,
                );
            }
        }
        let Copies {
            own,
            held,
            spare,
            frame,
            ..
        } = &mut self.copies;
        let frame = *frame;
        held.retain(|&slot| {
            let found = own[slot as usize]
                .as_ref()
                .is_some_and(|own| own.found == frame);
            if !found && let Some(gone) = own[slot as usize].take() {
                // A living entity draws its copy until the scene sets its draw again, so no other
                // entity may take the copy.
                if world.contains(gone.entity) {
                    meshes.remove(gone.copy.mesh);
                } else {
                    spare.push((gone.copy, frame));
                }
            }
            found
        });
        spare.retain(|(copy, went)| {
            let current = frame - went < SPARE_FRAMES && copy.current(made);
            if !current {
                meshes.remove(copy.mesh);
            }
            current
        });
    }

    /// Skins one model root's skinned parts using its `resolved` node entities.
    fn skin_root(
        copies: &mut Copies,
        (world, placed): (&World, &Placements),
        (model, nodes, made): (Model, &Nodes, &Made),
        (meshes, draws): (&mut Meshes, &mut Draws),
        resolved: &[Option<Entity>],
    ) {
        for (part, skinned) in nodes.parts.iter().enumerate() {
            let (Some(skin), Some(primitive)) = (skinned.skin, skinned.primitive) else {
                continue;
            };
            let of = made.skinned.get(primitive).and_then(Option::as_ref);
            let node = resolved.get(part).copied().flatten();
            let (Some(of), Some(entity)) = (of, node) else {
                continue;
            };
            // A part whose draw code changed to another mesh draws that, unskinned.
            let model_mesh = made.meshes.get(primitive).map(|mesh| mesh.index());
            let drawn = world.get::<MeshDraw>(entity).map(|draw| draw.parts().0);
            let Some(place) = placed.drawn(world, entity).filter(|_| drawn == model_mesh) else {
                continue;
            };
            let mesh = copies.own(entity, of, (model.index(), primitive), meshes);
            let into_mesh = place.matrix.inverse();
            let skin = &nodes.skins[skin];
            let joints = (skin.joints.iter().zip(&skin.inverse_binds)).map(|(&joint, &bind)| {
                let joint = resolved.get(joint as usize).copied().flatten();
                // In `f64` up to the mesh's space. Near the mesh, `f32` holds.
                match joint.and_then(|joint| placed.drawn(world, joint)) {
                    Some(joint) => Mat4::from((into_mesh * joint.matrix).as_affine3a()) * bind,
                    None => Mat4::IDENTITY,
                }
            });
            draws.skin(mesh, joints);
        }
    }

    /// `entity`'s `draw`, with the entity's own mesh in place of its model's, if it has one.
    pub(crate) fn draw_of(&self, entity: Entity, draw: &MeshDraw) -> MeshDraw {
        match self.copies.own.get(entity.slot()) {
            Some(Some(own)) if own.entity == entity => draw.with_mesh(own.copy.mesh),
            _ => *draw,
        }
    }

    pub(crate) fn fresh(&self) -> &[Entity] {
        &self.copies.fresh
    }

    #[cfg(test)]
    pub(crate) fn held(&self) -> (usize, usize) {
        (self.copies.held.len(), self.copies.spare.len())
    }

    #[cfg(test)]
    pub(crate) fn fallback_nodes(&self) -> &ModelNodesCache {
        &self.nodes
    }
}

impl Copies {
    /// `entity`'s own copy of `of`, marked found this frame.
    ///
    /// If `entity` has no copy, it gets a spare one, or one that `meshes` adds.
    fn own(
        &mut self,
        entity: Entity,
        of: &Arc<ModelMesh>,
        from: (usize, usize),
        meshes: &mut Meshes,
    ) -> Mesh<PackedVertex> {
        let slot = entity.slot();
        if self.own.len() <= slot {
            self.own.resize_with(slot + 1, || None);
        }
        match &mut self.own[slot] {
            Some(own) if own.entity == entity && Arc::ptr_eq(&own.copy.of, of) => {
                own.found = self.frame;
                own.copy.mesh
            }
            held => {
                // Another entity's copy in the slot goes spare. This entity's own copy of its
                // model's earlier mesh is removed.
                match held.take() {
                    Some(gone) if gone.entity != entity => self.spare.push((gone.copy, self.frame)),
                    Some(gone) => {
                        meshes.remove(gone.copy.mesh);
                    }
                    None => self.held.push(slot as u32),
                }
                let spare = (self.spare.iter()).position(|(copy, _)| Arc::ptr_eq(&copy.of, of));
                let copy = match spare {
                    Some(at) => self.spare.swap_remove(at).0,
                    None => {
                        let added = meshes.add_model("skinned", of);
                        Copied {
                            of: Arc::clone(of),
                            from,
                            mesh: added.expect("a model's mesh, checked as the renderer checks it"),
                        }
                    }
                };
                let mesh = copy.mesh;
                *held = Some(Own {
                    entity,
                    copy,
                    found: self.frame,
                });
                self.fresh.push(entity);
                mesh
            }
        }
    }
}
