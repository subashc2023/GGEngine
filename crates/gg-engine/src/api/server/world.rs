//! What the reads answer about the world and the asset root.

use std::collections::BTreeMap;
use std::fmt::Write as _;

#[cfg(test)]
use gg_api::Listed;
use gg_api::asset::AssetKind;
use gg_api::{AssetList, Failure, ListedAsset, ListedOrphan, Touching};
use gg_core::Error;
use gg_core::math::DMat4;
use gg_diag::About;
use gg_renderer::Meshes;
use gg_world::WorldInternal as _;

use super::connection::Reply;
use super::failure;
use super::parse::Among;
use crate::api::json;
use crate::codes;
use crate::ecs::{GlobalTransform, Parent};
use crate::{Context, Entity, EntityId, ModelNode, ModelRoot, Name, PrefabRoot, World};
use crate::{bounds, physics};

/// An `assets` request and its page, waiting for a look at the asset root.
///
/// `Context::ask_assets` numbers the look.
pub(super) struct Listing {
    pub(super) reply: Reply,
    pub(super) look: u64,
    pub(super) kind: Option<AssetKind>,
    pub(super) skip: usize,
    pub(super) take: usize,
}

/// An entity as a request names it: by its ID, or by its [`Name`]'s text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Subject {
    Id(EntityId),
    Name(String),
}

impl Subject {
    /// Treats text that parses as an ID as an ID, and any other text as a name.
    pub(super) fn of(text: &str) -> Self {
        text.parse()
            .map_or_else(|_| Self::Name(text.to_owned()), Self::Id)
    }

    /// The ID, or the ID of the one entity with the name.
    ///
    /// Fails with `ecs.no_entity` for a name no entity has. Fails with `ecs.ambiguous_name` for a
    /// name several entities have, listing their IDs.
    pub(super) fn resolve(&self, world: &World) -> Result<EntityId, Error> {
        let name = match self {
            Self::Id(id) => return Ok(*id),
            Self::Name(name) => name,
        };
        let named = world.entities(Some("Name"))?;
        let named = named.filter(|&entity| world.get::<Name>(entity).is_some_and(|n| n.0 == *name));
        let ids: Vec<EntityId> = named.filter_map(|entity| world.id(entity)).collect();
        match ids[..] {
            [] => {
                let message = format!("no living entity is named `{name}`, and it isn't an ID");
                Err(Error::new(gg_world::codes::ECS_NO_ENTITY, message))
            }
            [id] => Ok(id),
            _ => {
                let listed: Vec<String> = ids.iter().map(ToString::to_string).collect();
                let message = format!(
                    "{} entities are named `{name}`, IDs {}: give one's ID",
                    ids.len(),
                    listed.join(", ")
                );
                Err(Error::new(codes::ECS_AMBIGUOUS_NAME, message))
            }
        }
    }
}

/// Which entities `entities` lists, before its page.
pub(super) struct Which<'a> {
    /// Only those with this component.
    pub(super) with: Option<&'a str>,
    pub(super) from: &'a Among,
    /// Only those whose name holds this text, lowercase.
    pub(super) name: Option<&'a str>,
}

/// Tracks when the world's unfiltered entity list changes and caches its serialized JSON.
///
/// Invalidation rule: the list changes if and only if:
/// - `world.version()` changes (any spawn, despawn, component add/remove, table move, clear,
///   replace, restore, copy, or model reload via `World::fit_model`);
/// - `world.types_revision()` changes (registered or script-declared component types); or
/// - any table's `Name`, `Parent`, `ModelNode`, or `ModelRoot` column changed in place since the
///   stamped `change_tick`.
#[derive(Default)]
pub(super) struct EntitiesCache {
    /// Monotonic revision, advancing from 1 whenever the entity list becomes dirty.
    revision: u64,
    /// `(serial, version, types_revision, change_tick)` when `revision` was last stamped.
    stamp: Option<(u64, u64, u64, u64)>,
    /// Cached serialized JSON for an unfiltered full-world list (`skip == 0 && take >= total`)
    /// at `revision`, keyed by its `children` cap so distinct caps never collide.
    full_json: Option<(Option<usize>, String)>,
}

impl EntitiesCache {
    /// Returns the world's current entity-list revision, advancing it and clearing the cached JSON
    /// only when something the entity list observes has changed.
    pub(super) fn refresh(&mut self, world: &World) -> u64 {
        let (serial, version) = world.version();
        let types = world.types_revision();
        let clean = self.stamp.is_some_and(|(s, v, t, tick)| {
            s == serial
                && v == version
                && t == types
                && !world.component_changed_since::<Name>(tick)
                && !world.component_changed_since::<Parent>(tick)
                && !world.component_changed_since::<ModelNode>(tick)
                && !world.component_changed_since::<ModelRoot>(tick)
        });
        if !clean {
            self.revision += 1;
            self.stamp = Some((serial, version, types, world.take_change_tick()));
            self.full_json = None;
        }
        self.revision
    }

    /// Serves `entities`, short-circuiting with `unchanged: true` when `since` matches the current
    /// revision, or reusing the cached JSON for an unfiltered full-world list with the same
    /// `children` cap.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the parsed `entities` call parameters"
    )]
    pub(super) fn list(
        &mut self,
        world: &World,
        which: &Which,
        skip: usize,
        take: usize,
        fields: &[(String, String)],
        since: Option<u64>,
        children: Option<usize>,
    ) -> Result<String, Failure> {
        let revision = self.refresh(world);
        let unfiltered = which.with.is_none()
            && matches!(which.from, Among::All)
            && which.name.is_none()
            && fields.is_empty();
        if unfiltered && since == Some(revision) {
            let total = world.entities(None).map_err(|error| failure(&error))?.len();
            let types = world.types_revision();
            return Ok(format!(
                "{{\"total\":{total},\"entities\":[],\"types\":{types},\
                 \"revision\":{revision},\"unchanged\":true}}"
            ));
        }
        if unfiltered && skip == 0 {
            let total = world.entities(None).map_err(|error| failure(&error))?.len();
            if take >= total {
                if let Some((cached_cap, cached)) = &self.full_json
                    && *cached_cap == children
                {
                    return Ok(cached.clone());
                }
                let built =
                    list_with_revision(world, which, skip, take, fields, children, revision)?;
                self.full_json = Some((children, built.clone()));
                return Ok(built);
            }
        }
        list_with_revision(world, which, skip, take, fields, children, revision)
    }
}

/// Lists the page of `world`'s entities that `entities` asks for.
///
/// Each entity carries its values of `fields`. Each field is a component type and a path.
///
/// Fails with `reflect.unknown_type` for a type that no component has, `with`'s or a field's.
/// Fails like [`Subject::resolve`] for a parent, and with `ecs.no_entity` for a parent that isn't
/// alive. Fails like [`World::get_field`] for a field's path, except for a component an entity
/// lacks: that leaves the field out. Each error on a type or a path lists every name there is, as
/// an agent picks from them ([`World::field_type`]).
#[cfg(test)]
pub(super) fn list(
    world: &World,
    which: &Which,
    skip: usize,
    take: usize,
    fields: &[(String, String)],
) -> Result<String, Failure> {
    list_with_revision(world, which, skip, take, fields, None, 0)
}

fn list_with_revision(
    world: &World,
    which: &Which,
    skip: usize,
    take: usize,
    fields: &[(String, String)],
    children: Option<usize>,
    revision: u64,
) -> Result<String, Failure> {
    let about = |error: Error| failure(&error);
    // Checked before the page, because the page may hold no entity with the type.
    let named = fields.iter().map(|(component, _)| component.as_str());
    for component in which.with.into_iter().chain(named) {
        world.field_type(component, "").map_err(about)?;
    }
    let listing = world.entities(which.with).map_err(about)?;
    let with = |entity: &Entity| {
        let components = world.components_of(*entity);
        (which.with).is_none_or(|with| components.is_ok_and(|mut of| of.any(|c| c == with)))
    };
    let named = |entity: &Entity| {
        let name = world.name(*entity).map(str::to_lowercase);
        (which.name).is_none_or(|text| name.is_some_and(|name| name.contains(text)))
    };
    let (total, page): (usize, Vec<Entity>) = match which.from {
        // Skipping a query skips whole tables.
        Among::All if which.name.is_none() => {
            let mut listing = listing;
            let total = listing.len();
            (total, listing.by_ref().skip(skip).take(take).collect())
        }
        Among::Roots if which.with.is_none() && which.name.is_none() => {
            let mut roots = world.roots();
            let total = roots.len();
            (total, roots.by_ref().skip(skip).take(take).collect())
        }
        among => {
            let among: Vec<Entity> = match among {
                Among::All => listing.filter(named).collect(),
                Among::Roots => world.roots().filter(with).filter(named).collect(),
                Among::Children(parent) => {
                    let parent = found(world, parent.resolve(world).map_err(about)?)?;
                    let children = world.children(parent).map_err(about)?;
                    children.filter(with).filter(named).collect()
                }
            };
            let total = among.len();
            (total, among.into_iter().skip(skip).take(take).collect())
        }
    };
    // Write JSON directly into one pre-sized buffer rather than allocating intermediate `Listed`
    // strings and vectors per entity.
    let mut out = String::with_capacity(64 + page.len().saturating_mul(192));
    write!(out, "{{\"total\":{total},\"entities\":[").expect("writing to String");
    let mut field_buf = String::new();
    let mut field_map: BTreeMap<String, String> = BTreeMap::new();
    for (index, entity) in page.into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_listed(
            &mut out,
            world,
            entity,
            fields,
            children,
            &mut field_buf,
            &mut field_map,
        )?;
    }
    write!(
        out,
        "],\"types\":{},\"revision\":{revision}}}",
        world.types_revision()
    )
    .expect("writing to String");
    Ok(out)
}

/// Writes `entity` as a [`gg_api::Listed`] JSON object into `out`.
fn write_listed(
    out: &mut String,
    world: &World,
    entity: Entity,
    fields: &[(String, String)],
    children: Option<usize>,
    field_buf: &mut String,
    field_map: &mut BTreeMap<String, String>,
) -> Result<(), Failure> {
    let about = |error: Error| failure(&error);
    let entity_id = world.id(entity).expect("a listed entity is alive");
    write!(out, "{{\"id\":\"{entity_id}\",\"name\":").expect("writing to String");
    match world.name(entity) {
        Some(name) => json::string(out, name),
        None => out.push_str("null"),
    }
    out.push_str(",\"parent\":");
    match world
        .parent(entity)
        .ok()
        .flatten()
        .and_then(|parent| world.id(parent))
    {
        Some(parent_id) => write!(out, "\"{parent_id}\"").expect("writing to String"),
        None => out.push_str("null"),
    }
    out.push_str(",\"children\":[");
    let mut child_iter = world.children(entity).expect("a listed entity is alive");
    let more = match children {
        Some(cap) => {
            for (i, child) in child_iter.by_ref().take(cap).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let child_id = world.id(child).expect("a child is alive");
                write!(out, "\"{child_id}\"").expect("writing to String");
            }
            child_iter.count()
        }
        None => {
            for (i, child) in child_iter.enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let child_id = world.id(child).expect("a child is alive");
                write!(out, "\"{child_id}\"").expect("writing to String");
            }
            0
        }
    };
    out.push(']');
    if more > 0 {
        let more = u32::try_from(more).unwrap_or(u32::MAX);
        write!(out, ",\"children_more\":{more}").expect("writing to String");
    }
    out.push_str(",\"components\":[");
    for (i, name) in world
        .components_of(entity)
        .expect("a listed entity is alive")
        .enumerate()
    {
        if i > 0 {
            out.push(',');
        }
        json::string(out, name);
    }
    out.push(']');
    if !fields.is_empty() {
        field_map.clear();
        for (component, path) in fields {
            let value = match world.get_field_listing_every(entity, component, path) {
                Ok(value) => value,
                Err(error) if error.code() == gg_world::codes::REFLECT_MISSING_COMPONENT => {
                    continue;
                }
                Err(error) => return Err(about(error)),
            };
            field_buf.clear();
            json::write(field_buf, &value, world);
            let key = match path.as_str() {
                "" => component.clone(),
                path => format!("{component}.{path}"),
            };
            field_map.insert(key, field_buf.clone());
        }
        if !field_map.is_empty() {
            out.push_str(",\"fields\":{");
            for (i, (key, value)) in field_map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json::string(out, key);
                out.push(':');
                out.push_str(value);
            }
            out.push('}');
        }
    }
    out.push('}');
    Ok(())
}

/// Lists the page of the assets under `cx`'s root that `assets` asks for, and the orphaned ID
/// files.
///
/// Both come from the asset database.
///
/// Fails with `engine.no_root` for a game with no asset root. Fails with `asset.unlisted`, naming
/// the root, if the root couldn't be listed.
pub(super) fn assets(
    cx: &Context,
    kind: Option<AssetKind>,
    skip: usize,
    take: usize,
) -> Result<String, Failure> {
    let Some(root) = &cx.project.root else {
        let message = "the game names no asset root, which App::root or App::project gives it";
        return Err(Failure::new(codes::ENGINE_NO_ROOT, message));
    };
    let root = root.display().to_string();
    let catalog = cx.catalog();
    if let Some(error) = catalog.unlisted() {
        let message = format!("can't scan the asset root, {root}: {error}");
        return Err(Failure::new(codes::ASSET_UNLISTED, message));
    }
    let of_kind = |of: AssetKind| kind.is_none_or(|kind| of == kind);
    let total = catalog
        .listed()
        .filter(|(_, asset)| of_kind(asset.kind))
        .count();
    let page = (catalog.listed())
        .filter(|(_, asset)| of_kind(asset.kind))
        .skip(skip)
        .take(take);
    let assets = page.map(|(path, asset)| {
        let (loaded, digest) = cx.loaded_asset(path);
        ListedAsset {
            id: asset.id.map(|id| id.to_string()),
            path: path.to_owned(),
            kind: asset.kind,
            loaded,
            loaded_sha256: digest
                .filter(|_| asset.kind == AssetKind::Texture && asset.problem.is_none())
                .map(str::to_owned),
            problem: (asset.problem.as_ref())
                .map(|problem| Failure::new(problem.code, &*problem.message)),
        }
    });
    let orphans = (catalog.orphans().iter())
        .filter(|&&(_, kind, _)| of_kind(kind))
        .map(|(path, kind, id)| ListedOrphan {
            path: path.to_string(),
            kind: *kind,
            id: id.map(|id| id.to_string()),
        });
    let list = AssetList {
        total,
        assets: assets.collect(),
        orphans: orphans.collect(),
    };
    Ok(serde_json::to_string(&list).expect("a list serializes"))
}

/// The living `entity`, as `entities` lists it.
#[cfg(test)]
pub(super) fn listed(world: &World, entity: Entity) -> Listed {
    let id = |entity| world.id(entity).map(|id| id.to_string());
    let parent = world.parent(entity).ok().flatten();
    let components = world
        .components_of(entity)
        .expect("a listed entity is alive");
    let children = world.children(entity).expect("a listed entity is alive");
    Listed {
        id: id(entity).expect("a listed entity is alive"),
        name: world.name(entity).map(str::to_owned),
        parent: parent.and_then(id),
        children: children
            .map(|child| id(child).expect("a child is alive"))
            .collect(),
        children_more: 0,
        components: components.map(str::to_owned).collect(),
        fields: serde_json::Map::new(),
    }
}

/// Entity `id` as `entity` answers it, capping serialized child IDs at `children` if given.
///
/// Its `bounds` and `box` come from the extents `meshes` keeps.
pub(super) fn entity(
    world: &World,
    meshes: &Meshes,
    id: EntityId,
    children: Option<usize>,
    observation: Option<&gg_api::Observation>,
) -> Result<String, Failure> {
    let entity = found(world, id)?;
    let about = |error: Error| failure(&error);
    let mut out = String::from("{\"id\":");
    json::string(&mut out, &id.to_string());
    out.push_str(",\"name\":");
    match world.name(entity) {
        Some(name) => json::string(&mut out, name),
        None => out.push_str("null"),
    }
    out.push_str(",\"parent\":");
    match world
        .parent(entity)
        .map_err(about)?
        .and_then(|up| world.id(up))
    {
        Some(up) => json::string(&mut out, &up.to_string()),
        None => out.push_str("null"),
    }
    out.push_str(",\"children\":[");
    let mut child_iter = world.children(entity).map_err(about)?;
    let more = match children {
        Some(cap) => {
            for (i, child) in child_iter.by_ref().take(cap).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let child = world.id(child).expect("a child is alive");
                json::string(&mut out, &child.to_string());
            }
            child_iter.count()
        }
        None => {
            for (i, child) in child_iter.enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let child = world.id(child).expect("a child is alive");
                json::string(&mut out, &child.to_string());
            }
            0
        }
    };
    out.push(']');
    if more > 0 {
        let more = u32::try_from(more).unwrap_or(u32::MAX);
        write!(out, ",\"children_more\":{more}").expect("writing to String");
    }
    out.push_str(",\"components\":{");
    for (i, name) in world.components_of(entity).map_err(about)?.enumerate() {
        if i > 0 {
            out.push(',');
        }
        json::string(&mut out, name);
        out.push(':');
        let value = world.get_field(entity, name, "").map_err(about)?;
        json::write(&mut out, &value, world);
    }
    // The entity's transform is in the space of its parent's global transform.
    let space = match world.parent(entity).map_err(about)? {
        Some(parent) => world.global_transform(parent).map_err(about)?,
        None => GlobalTransform::IDENTITY,
    };
    out.push_str("},\"space\":{\"matrix\":");
    json::float64s(&mut out, &DMat4::from(space.matrix).to_cols_array());
    out.push_str(",\"rotation\":");
    json::floats(&mut out, &space.rotation.to_array());
    out.push('}');
    if let Some((center, radius)) = bounds::of(world, meshes, entity) {
        out.push_str(",\"bounds\":{\"center\":");
        json::float64s(&mut out, &center.to_array());
        out.push_str(",\"radius\":");
        json::float32(&mut out, radius as f32);
        out.push('}');
    }
    if let Some([min, max]) = bounds::world_box(world, meshes, entity) {
        out.push_str(",\"box\":{\"min\":");
        json::float64s(&mut out, &min.to_array());
        out.push_str(",\"max\":");
        json::float64s(&mut out, &max.to_array());
        out.push('}');
    }
    let touching = physics::touching(world, entity).into_iter();
    let touching = touching.map(|(other, sensor)| Touching {
        id: world.id(other).expect("alive").to_string(),
        name: world.name(other).map(str::to_owned),
        sensor,
    });
    out.push_str(",\"touching\":");
    let touching: Vec<_> = touching.collect();
    out.push_str(&serde_json::to_string(&touching).expect("contacts serialize"));
    // An instance whose prefab no longer loads gives no instance. Its load already warned.
    if let Some(instanced) = instanced(world, entity) {
        out.push_str(",\"instance\":");
        out.push_str(&serde_json::to_string(&instanced).expect("an instance serializes"));
    }
    if let Some(observation) = observation {
        out.push_str(r#","observation":"#);
        out.push_str(&serde_json::to_string(observation).expect("an observation serializes"));
    }
    out.push('}');
    Ok(out)
}

/// What of the living `entity` differs from its prefab ([`World::overrides`]), as `entity` answers
/// it.
///
/// Returns `None` for a non-instance, or for an instance whose prefab no longer loads.
pub(crate) fn instanced(world: &World, entity: Entity) -> Option<gg_api::Instanced> {
    let overrides = world.overrides(entity).ok()??;
    let assets = world.assets();
    let link = world.get::<PrefabRoot>(entity);
    Some(gg_api::Instanced {
        root: overrides.root.to_string(),
        prefab: assets.prefab_path(overrides.prefab).to_owned(),
        link: link.map(|&PrefabRoot(prefab)| assets.prefab_path(prefab).to_owned()),
        overrides: overrides.fields.into_iter().collect(),
        added: overrides.added,
    })
}

/// The field at `path` of `component` of entity `id`, as `get` answers it.
///
/// Fails like [`World::get_field_listing_every`]: an error on the type or the path lists every name
/// there is, as an agent picks from them.
pub(super) fn field(
    world: &World,
    id: EntityId,
    component: &str,
    path: &str,
) -> Result<String, Failure> {
    let entity = found(world, id)?;
    let value = world
        .get_field_listing_every(entity, component, path)
        .map_err(|error| failure(&error))?;
    let mut out = String::new();
    json::write(&mut out, &value, world);
    Ok(out)
}

/// The living entity of ID `id` in `world`.
///
/// Fails with `ecs.no_entity` if none has it.
pub(super) fn found(world: &World, id: EntityId) -> Result<Entity, Failure> {
    world.entity(id).ok_or_else(|| {
        let message = format!("no living entity has ID {id}");
        Failure::new(gg_world::codes::ECS_NO_ENTITY, message)
            .with_about(About::default().entity(id.get()))
    })
}
