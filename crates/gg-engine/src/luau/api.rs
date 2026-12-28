//! The rest of what scripts call: `print`, `tostring`, casts, paths, tweens, clips, params,
//! sounds, music, volumes and rumble.

use std::sync::Arc;
use std::time::Duration;

use gg_core::Error;
use gg_core::math::{DVec2, Quat, Vec2, Vec3, Vec4};
use mlua::{Function, LightUserData, Lua, LuaString, Value as Lua_, Vector};
use tracing::{info, warn};

#[cfg(doc)]
use super::Mods;
use super::fields::{
    bits, entity_of, field_of, handle, missing, named, quat_of, reaching, shown_field, vec3_of,
    vector3_of,
};
use super::{Shared, action, denied, entities, fail, hooks, room, shared, shown};
use crate::animation::{PLAY_BYTES, PLAYER_BYTES};
use crate::audio::{Bus, QUEUED_BYTES, SoundOptions, WorldAudioInternal};
use crate::codes;
use crate::grant::Capability;
use crate::reflect::{Reflect, Value};
use crate::{
    AnimationPlayer, CastShape, CastShape2D, Curve, Ease, Hit3D, ParamValue, Place, Playback, Ray,
    Ray2D, Rumble, Tween, TweenValue, World, WorldAnimation, WorldAudio, WorldColony, WorldFields,
    WorldNavigation, WorldPhysics, WorldRumble,
};

/// The most bytes of a printed line. A longer line is cut, saying so.
///
/// Without the cut, a mod's lines could fill the log, because each could be as long as its VM's
/// memory.
pub(super) const PRINTED: usize = 4096;

/// `print(...)`: logs its arguments like `tostring` writes each, between tabs, cut by [`printed`].
///
/// A mod's lines name the mod. They stop once the mod has printed its share of a second of ticks
/// ([`Mods`]). `luau` is Luau's own `tostring`.
pub(super) fn print(lua: &Lua, luau: &Function, values: &[Lua_]) -> mlua::Result<()> {
    shared(|shared| {
        if shared.held.as_ref().is_some_and(|held| !held.prints()) {
            return Ok(());
        }
        let line = printed(lua, luau, values)?;
        match &shared.held {
            Some(held) => info!("mod" = held.name, "{line}"),
            None => info!("{line}"),
        }
        Ok(())
    })
}

/// The line `print` logs of `values`: each like [`written`] writes it, between tabs.
///
/// The line is cut at [`PRINTED`] bytes, at a character's start. The cut says so and how many
/// bytes the line had. Of a string past the limit, only the bytes that fit are read.
pub(super) fn printed(lua: &Lua, luau: &Function, values: &[Lua_]) -> mlua::Result<String> {
    let mut line = String::new();
    let mut bytes = 0;
    for (i, value) in values.iter().enumerate() {
        if i > 0 {
            line.push('\t');
            bytes += 1;
        }
        let text = match value {
            Lua_::String(string) => string.clone(),
            value => written(lua, luau, value.clone())?,
        };
        let text = text.as_bytes();
        bytes += text.len();
        let room = (PRINTED + 1).saturating_sub(line.len()).min(text.len());
        line.push_str(&String::from_utf8_lossy(&text[..room]));
    }
    if bytes > PRINTED {
        line = crate::cut_had(&line, PRINTED, bytes);
    }
    Ok(line)
}

/// `tostring(value)`: writes `value` like `luau`, Luau's own, does, with two differences.
///
/// A table, function, thread, buffer or userdata without a `__tostring` is written as its type's
/// name. A userdata's type name is its metatable's `__type`, if a string.
///
/// - It isn't Luau's address, because the address differs between runs and peers. A script whose
///   state took the address would desync.
/// - It isn't a count of objects in creation order either. A lockstep joiner's VM or a run
///   restored from a snapshot starts afresh. A tick run again, like rollback does, creates the
///   objects again.
///
/// Nil, booleans, numbers and strings are written like Luau's own.
pub(super) fn written(lua: &Lua, luau: &Function, value: Lua_) -> mlua::Result<LuaString> {
    let has = |field: &Lua_| !field.is_nil();
    let name = match &value {
        Lua_::Table(table) => {
            let to = table
                .metatable()
                .map(|metatable| metatable.raw_get("__tostring"));
            match to.transpose()? {
                Some(to) if has(&to) => None,
                _ => Some(Lua_::Nil),
            }
        }
        Lua_::UserData(data) => match data.metatable() {
            Ok(metatable) if has(&metatable.get("__tostring")?) => None,
            Ok(metatable) => Some(metatable.get("__type")?),
            Err(_) => Some(Lua_::Nil),
        },
        Lua_::Function(_) | Lua_::Thread(_) | Lua_::Buffer(_) => Some(Lua_::Nil),
        _ => None,
    };
    match name {
        Some(Lua_::String(name)) => Ok(name),
        Some(_) => lua.create_string(value.type_name()),
        None => luau.call(value),
    }
}

/// The tail of each cast's arguments: origin, direction, distance and the entity whose colliders
/// the cast passes through.
///
/// No distance means no end. `gg.entity` or no entity means no one.
type CastArgs = (Vector, Vector, Option<f64>, Option<LightUserData>);

/// What a cast gives a script: the entity hit, the point, the surface normal and the distance, or
/// four nils for no hit.
type CastHit = (Lua_, Lua_, Lua_, Lua_);

/// `gg.cast_ray(origin, direction, distance, exclude)`:
/// [`World::cast_ray`](WorldPhysics::cast_ray).
pub(super) fn cast_ray(_: &Lua, args: CastArgs) -> mlua::Result<CastHit> {
    cast("cast_ray", "cast_ray_2d", args, |world, ray| {
        world.cast_ray(ray)
    })
}

/// `gg.cast_ray_2d(origin, direction, distance, exclude)`:
/// [`World::cast_ray_2d`](WorldPhysics::cast_ray_2d).
pub(super) fn cast_ray_2d(lua: &Lua, args: CastArgs) -> mlua::Result<CastHit> {
    cast_2d(lua, ["cast_ray_2d", "cast_ray"], args, None)
}

/// `gg.cast_circle_2d(radius, origin, direction, distance, exclude)`:
/// [`World::cast_shape_2d`](WorldPhysics::cast_shape_2d) of a circle.
pub(super) fn cast_circle_2d(lua: &Lua, (radius, args): (f64, CastArgs)) -> mlua::Result<CastHit> {
    let shape = CastShape2D::Circle {
        radius: radius as f32,
    };
    let names = ["cast_circle_2d", "cast_sphere"];
    cast_2d(lua, names, args, Some((shape, Quat::IDENTITY)))
}

/// `gg.cast_box_2d(size, rotation, origin, direction, distance, exclude)`:
/// [`World::cast_shape_2d`](WorldPhysics::cast_shape_2d) of a box turned about Z.
pub(super) fn cast_box_2d(
    lua: &Lua,
    (size, rotation, args): (Vector, Vector, CastArgs),
) -> mlua::Result<CastHit> {
    let shape = CastShape2D::Box {
        size: vec3_of(size).truncate(),
    };
    let names = ["cast_box_2d", "cast_box"];
    cast_2d(lua, names, args, Some((shape, quat_of(rotation))))
}

/// `gg.cast_sphere(radius, origin, direction, distance, exclude)`:
/// [`World::cast_shape`](WorldPhysics::cast_shape) of a sphere.
pub(super) fn cast_sphere(_: &Lua, (radius, args): (f64, CastArgs)) -> mlua::Result<CastHit> {
    let shape = CastShape::Sphere {
        radius: radius as f32,
    };
    cast("cast_sphere", "cast_circle_2d", args, |world, ray| {
        world.cast_shape(shape, Quat::IDENTITY, ray)
    })
}

/// `gg.cast_box(size, rotation, origin, direction, distance, exclude)`:
/// [`World::cast_shape`](WorldPhysics::cast_shape) of a turned box.
pub(super) fn cast_box(
    _: &Lua,
    (size, rotation, args): (Vector, Vector, CastArgs),
) -> mlua::Result<CastHit> {
    let shape = CastShape::Box {
        size: vec3_of(size),
    };
    cast("cast_box", "cast_box_2d", args, |world, ray| {
        world.cast_shape(shape, quat_of(rotation), ray)
    })
}

/// `gg.cast_capsule(height, radius, rotation, origin, direction, distance, exclude)`:
/// [`World::cast_shape`](WorldPhysics::cast_shape) of a capsule upright along its Y, turned.
pub(super) fn cast_capsule(
    _: &Lua,
    (height, radius, rotation, args): (f64, f64, Vector, CastArgs),
) -> mlua::Result<CastHit> {
    let shape = CastShape::Capsule {
        height: height as f32,
        radius: radius as f32,
    };
    cast("cast_capsule", "cast_box_2d", args, |world, ray| {
        world.cast_shape(shape, quat_of(rotation), ray)
    })
}

/// What `run` hits with the cast `args` give: that of `gg.{name}`, whose 2D twin is `gg.{flat}`.
fn cast(
    name: &str,
    flat: &str,
    (origin, direction, distance, exclude): CastArgs,
    run: impl FnOnce(&World, Ray) -> Option<Hit3D>,
) -> mlua::Result<CastHit> {
    shared(|shared| {
        casts(shared)?;
        let mut ray = Ray::new(vec3_of(origin).as_dvec3(), vec3_of(direction));
        if let Some(distance) = distance {
            ray = ray.within(distance as f32);
        }
        ray.exclude = excluded(exclude)?;
        let world = shared.world.borrow();
        let hit = run(&world, ray);
        if hit.is_none() && crate::physics::solid(&world) == [true, false] {
            return Err(other_physics(name, 3, flat));
        }
        Ok(cast_hit(hit.map(|hit| {
            (hit.entity, hit.point.as_vec3(), hit.normal, hit.distance)
        })))
    })
}

/// What the cast `args` give hits in 2D, of `shape` and its turn or else a ray: that of `gg.{name}`,
/// whose 3D twin is `gg.{solid}`. It reads x and y alone, and answers points and normals of z 0.
///
/// It pays for each tile world's generator's digest and maker before it casts, and then for the
/// tiles it read of them: how many depends on what it hits, and at most on its shape.
fn cast_2d(
    lua: &Lua,
    [name, solid]: [&str; 2],
    (origin, direction, distance, exclude): CastArgs,
    shape: Option<(CastShape2D, Quat)>,
) -> mlua::Result<CastHit> {
    shared(|shared| {
        casts(shared)?;
        let (origin, direction) = (vec3_of(origin).truncate(), vec3_of(direction).truncate());
        let mut ray = Ray2D::new(origin.as_dvec2(), direction);
        if let Some(distance) = distance {
            ray = ray.within(distance as f32);
        }
        ray.exclude = excluded(exclude)?;
        let world = shared.world.borrow();
        if world.component::<crate::TileWorld>().is_some() {
            tiles_placed(lua, &world, false, 1)?;
            let worlds = world.query::<(crate::Entity, &crate::TileWorld)>();
            let digested = worlds.map(|(it, _)| crate::tile_world::digested_of(&world, it));
            let digested = digested.fold(0, u64::saturating_add);
            super::charge(lua, hooks::digested(digested))?;
            charge_terrain_makers(lua, shared, &world)?;
        }
        let (hit, read) = crate::physics::cast_2d(&world, shape, ray);
        super::charge(lua, hooks::cast_over(read))?;
        if hit.is_none() && crate::physics::solid(&world) == [false, true] {
            return Err(other_physics(name, 2, solid));
        }
        Ok(cast_hit(hit.map(|hit| {
            let (point, normal) = (hit.point.as_vec2(), hit.normal);
            (
                hit.entity,
                point.extend(0.0),
                normal.extend(0.0),
                hit.distance,
            )
        })))
    })
}

/// Fails for a mod that can't cast: it needs `read` of the whole world, because where each collider
/// is tells of every entity with one.
fn casts(shared: &Shared) -> mlua::Result<()> {
    shared.needs(
        || Capability::Read(None),
        || "a cast, which reads where every collider is,".to_owned(),
    )
}

/// The entity a cast's `exclude` names, if any.
fn excluded(exclude: Option<LightUserData>) -> mlua::Result<Option<crate::Entity>> {
    let exclude = exclude.filter(|&data| bits(data) != 0);
    exclude.map(entity_of).transpose()
}

/// The error of a cast in a world whose bodies are all of the other dimension, where it never hits:
/// `gg.{twin}` is the one to call.
fn other_physics(name: &str, dimensions: u8, twin: &str) -> mlua::Error {
    let other = 5 - dimensions;
    let message = format!(
        "`gg.{name}` hits {dimensions}D colliders, and this world's are {other}D: call `gg.{twin}`"
    );
    fail(codes::SCRIPT_BAD_ARGUMENT, message)
}

/// A cast's hit as a script has it: its entity, point, normal and distance.
fn cast_hit(hit: Option<(crate::Entity, Vec3, Vec3, f32)>) -> CastHit {
    match hit {
        Some((entity, point, normal, distance)) => (
            Lua_::LightUserData(handle(entity.to_bits())),
            Lua_::Vector(vector3_of(point)),
            Lua_::Vector(vector3_of(normal)),
            Lua_::Number(f64::from(distance)),
        ),
        None => (Lua_::Nil, Lua_::Nil, Lua_::Nil, Lua_::Nil),
    }
}

/// The most names a VM keeps for the calls that take one ([`Shared`]'s `names`).
///
/// It is far more than a game's scripts name. It bounds what a script giving names without end,
/// such as `"Wave " .. n`, holds.
pub(super) const NAMES: usize = 1024;

/// The text of `name`, which a call was given.
///
/// The text is kept until the VM's next chunk runs, if fewer than [`NAMES`] names are kept. A call
/// naming a kept name again finds it by the interned string's address, without allocating. The
/// first name past the limit warns `script.names`, once until the next chunk runs, quoting its
/// first 64 bytes: a mod's name may be as long as its VM's memory.
///
/// Fails like mlua does for a string that isn't UTF-8.
pub(super) fn text_of(shared: &Shared, name: &LuaString) -> mlua::Result<Arc<str>> {
    let mut names = shared.names.borrow_mut();
    let at = name.to_pointer().addr();
    if let Some((_, text)) = names.get(&at) {
        return Ok(text.clone());
    }
    let text: Arc<str> = Arc::from(&*name.to_str()?);
    if names.len() < NAMES {
        names.insert(at, (name.clone(), text.clone()));
    } else if !shared.names_full.replace(true) {
        warn!(
            code = codes::SCRIPT_NAMES.as_str(),
            name = &*crate::cut(&text, 64),
            "The scripts gave more than {NAMES} names to calls that take one, so each call naming \
             one past them allocates its text. Names built as the game runs, such as \
             `\"Wave \" .. n`, each take one; a script's reload lets them go"
        );
    }
    Ok(text)
}

/// `gg.find_path(from, to)`: [`World::find_path`](WorldNavigation::find_path)'s corners as an array
/// of vectors, or nil.
///
/// A mod needs `read` of the whole world, because the navmesh tells where every static collider
/// is.
///
/// It pays for its search's steps, which the navmesh and the ends tell alike on every peer, and
/// stops the search where the budget would
/// ([`World::find_path_within`](WorldNavigation::find_path_within)).
///
/// A game's search brings the navmesh up to date first, as
/// [`World::find_path`](WorldNavigation::find_path) does. Of a mod's searches, only a pass's first
/// does. Later ones plan on the navmesh it left, so a mod that moves static colliders bakes it at
/// most once a pass.
pub(super) fn find_path(lua: &Lua, (from, to): (Vector, Vector)) -> mlua::Result<Lua_> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(None),
            || "a path, which reads where every static collider is,".to_owned(),
        )?;
        let mut world = shared.world.borrow_mut();
        let refresh = shared.held.is_none() || !shared.navigated.replace(true);
        let most = hooks::searches(super::left());
        let (from, to) = (vec3_of(from), vec3_of(to));
        let (corners, steps) = world.find_path_within(from, to, refresh, Some(most));
        super::charge(lua, hooks::searched(steps))?;
        let Some(corners) = corners else {
            return Ok(Lua_::Nil);
        };
        let path = lua.create_table_with_capacity(corners.len(), 0)?;
        for (i, corner) in (1..).zip(corners) {
            path.raw_set(i, Lua_::Vector(vector3_of(corner)))?;
        }
        Ok(Lua_::Table(path))
    })
}

/// Fails like [`Shared::needs`] unless the script may read, or with `write` write, `TileWorld`s,
/// in a world that has any. A world without them needs nothing more than `TileMap`'s grant.
fn needs_tile_worlds(shared: &Shared, write: bool, what: &str) -> mlua::Result<()> {
    // The game's own scripts hold every grant: they needn't look.
    if shared.held.is_none() {
        return Ok(());
    }
    let any = shared
        .world
        .borrow()
        .query::<&crate::TileWorld>()
        .next()
        .is_some();
    if !any {
        return Ok(());
    }
    let named = Some("TileWorld".to_owned());
    shared.needs(
        || match write {
            true => Capability::Write(named),
            false => Capability::Read(named),
        },
        || format!("{what}, which reaches `TileWorld`s,"),
    )
}

/// Charges for building `entity`'s `TerrainGen` maker if its digest is not among the
/// `MOST_KEPT_MAKERS` already charged in this pass.
///
/// Never inspects process-global maker caches, so every peer charges identically. On a miss,
/// charges before updating the pass's LRU cache so a failed call leaves the cache unchanged.
fn charge_terrain_maker(
    lua: &Lua,
    shared: &Shared,
    world: &World,
    entity: crate::Entity,
) -> mlua::Result<()> {
    let Some(crate::Generator::Terrain(generator)) = crate::Generator::of(world, entity) else {
        return Ok(());
    };
    let digest = generator.digest();
    {
        let mut kept = shared.terrain_makers.borrow_mut();
        if let Some(at) = kept.iter().position(|&it| it == digest) {
            let found = kept.remove(at);
            kept.push(found);
            return Ok(());
        }
    }
    let (entries, site_pairs) = generator.maker_work();
    super::charge(lua, hooks::terrain_maker(entries, site_pairs))?;
    let mut kept = shared.terrain_makers.borrow_mut();
    if kept.len() >= crate::terrain::MOST_KEPT_MAKERS {
        kept.remove(0);
    }
    kept.push(digest);
    Ok(())
}

/// [`charge_terrain_maker`] for every tile world, in order of ID: for the calls that read them all.
fn charge_terrain_makers(lua: &Lua, shared: &Shared, world: &World) -> mlua::Result<()> {
    if world.component::<crate::TileWorld>().is_none()
        || world.component::<crate::TerrainGen>().is_none()
    {
        return Ok(());
    }
    let mut worlds = shared.carve_worlds.borrow_mut();
    worlds.clear();
    worlds.extend(
        world
            .query::<(crate::Entity, &crate::TileWorld, &crate::TerrainGen)>()
            .map(|(entity, ..)| entity),
    );
    worlds.sort_unstable_by_key(|&entity| world.id(entity));
    for &entity in worlds.iter() {
        charge_terrain_maker(lua, shared, world, entity)?;
    }
    Ok(())
}

/// `gg.carve(at, radius, with)`: [`carve_tiles`](crate::carve_tiles) at `at`'s x and y, putting
/// `with`, a space by default, in place of each solid tile. Returns how many it replaced.
///
/// Fails with `script.bad_argument` for a `with` that isn't one character.
///
/// It pays first for each map and tile world it looks at, then for each map's rows in reach and
/// legend, and each tile world's tiles in reach, legend and generator's digest, and then for what
/// it would step over, move and look up along the rows, from what the world holds
/// ([`carve_work`](crate::tile_map::carve_work)). Each part is paid before it's walked.
pub(super) fn carve(
    lua: &Lua,
    (at, radius, with): (Vector, f64, Option<String>),
) -> mlua::Result<u32> {
    shared(|shared| {
        entities::ticking(shared, "carves tiles")?;
        let mut chars = with.as_deref().unwrap_or(" ").chars();
        let (Some(with), None) = (chars.next(), chars.next()) else {
            let with = with.as_deref().map(|with| shown(with.as_bytes()));
            let message = format!("`gg.carve`'s with is one character, not {with:?}");
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        };
        shared.needs(
            || Capability::Write(Some("TileMap".to_owned())),
            || "carving, which changes every `TileMap`'s tiles,".to_owned(),
        )?;
        needs_tile_worlds(shared, true, "carving")?;
        let at = Vec2::new(at.x(), at.y());
        let mut world = shared.world.borrow_mut();
        let radius = radius as f32;
        // Maps are walked to price the carve twice, and to find the tiles it carves, which it
        // counts and carves the bytes of; tile worlds to price it, and to count and carve its
        // bytes.
        let maps = rows_of::<crate::TileMap>(&world).saturating_mul(3);
        let worlds = rows_of::<crate::TileWorld>(&world).saturating_mul(3);
        super::charge(lua, hooks::placed(maps.saturating_add(worlds)))?;
        let (rows, legends) = crate::tile_map::carve_reach(&world, at, radius);
        let (tiles, entries, digested) =
            crate::tile_world::carve_tiles_looked(&world, f64::from(radius));
        let reach = hooks::walked_rows(rows).saturating_add(hooks::carved(0, 0, tiles));
        let reach = reach.saturating_add(hooks::looked_up(legends.saturating_add(entries)));
        super::charge(lua, reach.saturating_add(hooks::digested(digested)))?;
        charge_terrain_makers(lua, shared, &world)?;
        let (stepped, shifted, compared) = crate::tile_map::carve_work(&world, at, radius);
        let along = hooks::carved(stepped, shifted, 0).saturating_add(hooks::looked_up(compared));
        super::charge(lua, along)?;
        // The tiles it carves are found once, each map's legend read once for them. Tile maps'
        // tiles grow by `with`'s bytes past those it replaces (plus any positive growth in a
        // `(RigidBody2D, TileMap)`'s physics boxes/copy), and tile worlds keep edits.
        let hit = crate::tile_map::carve_reached(&world, at, radius);
        room::adds(shared, &world, |world, _| {
            crate::tile_map::carve_bytes(world, &hit, radius, with)
                .saturating_add(room::carve_body_bytes_delta(world, &hit, with))
        })?;
        Ok(crate::tile_map::carve_hit(
            &mut world, at, radius, with, hit,
        ))
    })
}

/// `gg.tile(at)`: [`world_tile`](crate::world_tile) at `at`'s x and y, as a one-character
/// string, or nil where no map's rows reach.
///
/// It pays first for each map and tile world it looks among ([`tiles_placed`]), then for the bytes
/// of a map's row it steps over to the tile's column
/// ([`stepped_to`](crate::tile_map::stepped_to)), or for the digest of a tile world's generator
/// ([`maker_digested`](crate::tile_map::maker_digested)).
pub(super) fn tile(lua: &Lua, at: Vector) -> mlua::Result<Option<String>> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("TileMap".to_owned())),
            || "reading a tile, which reads `TileMap`s,".to_owned(),
        )?;
        needs_tile_worlds(shared, false, "reading a tile")?;
        let at = Vec2::new(at.x(), at.y());
        let world = shared.world.borrow();
        tiles_placed(lua, &world, true, 1)?;
        let found = crate::tile_map::tile_found(&world, at);
        let stepped = crate::tile_map::stepped_to(&world, found);
        let digested = crate::tile_map::maker_digested(&world, found);
        let read = hooks::walked_along(stepped).saturating_add(hooks::digested(digested));
        super::charge(lua, read)?;
        if let Some(crate::tile_map::Found::World(entity, _)) = found {
            charge_terrain_maker(lua, shared, &world, entity)?;
        }
        Ok(crate::tile_map::tile_in(&world, found).map(String::from))
    })
}

/// `gg.tile_at(at)`: the column and row of the tile holding `at`'s x and y, as a tile world counts
/// them ([`TileWorld::tile_at`](crate::TileWorld::tile_at)), or two nils past 2^53 tiles.
///
/// It reads nothing of the world, so a mod needs no grant and a chunk may call it.
pub(super) fn tile_at(_: &Lua, at: Vector) -> mlua::Result<(Option<f64>, Option<f64>)> {
    let tile = crate::TileWorld::tile_at(DVec2::new(f64::from(at.x()), f64::from(at.y())));
    Ok(tile.map_or((None, None), |[column, row]| {
        (Some(column as f64), Some(row as f64))
    }))
}

/// `gg.tile_seen(at)`: the column and row of the tile drawn at `at`'s x and y on the
/// [`TileWorld`](crate::TileWorld) of lowest entity ID as its levels raise it
/// ([`TileWorld::tile_seen`](crate::TileWorld::tile_seen)), or [`tile_at`] where the world has no
/// tile world.
///
/// It pays first for each tile world it looks among ([`tiles_placed`]), and where levels draw
/// (`cliffs` or `ramps`), for the digest of the tile world's generator.
pub(super) fn tile_seen(lua: &Lua, at: Vector) -> mlua::Result<(Option<f64>, Option<f64>)> {
    shared(|shared| {
        needs_tile_worlds(shared, false, "finding the tile drawn at a point")?;
        let at = DVec2::new(f64::from(at.x()), f64::from(at.y()));
        let world = shared.world.borrow();
        tiles_placed(lua, &world, false, 1)?;
        let tile = match crate::tile_world::lowest_local(&world, at) {
            Some((entity, local)) => {
                let tiles = world.get::<crate::TileWorld>(entity).expect("found");
                if tiles.cliffs.is_some() || tiles.ramps.is_some() {
                    let digested = crate::tile_world::digested_of(&world, entity);
                    super::charge(lua, hooks::digested(digested))?;
                    charge_terrain_maker(lua, shared, &world, entity)?;
                }
                tiles.tile_seen(crate::Generator::of(&world, entity), local)
            }
            None => crate::TileWorld::tile_at(at),
        };
        Ok(tile.map_or((None, None), |[column, row]| {
            (Some(column as f64), Some(row as f64))
        }))
    })
}

/// `gg.tile_middle(column, row)`: the middle of the tile at `column` and `row`, as a tile world
/// counts them ([`TileWorld::middle`](crate::TileWorld::middle)), as a vector of z 0.
///
/// Fails with `script.bad_argument` for a column or row that isn't a whole number within 2^53. It
/// reads nothing of the world, like [`tile_at`].
pub(super) fn tile_middle(_: &Lua, (column, row): (Lua_, Lua_)) -> mlua::Result<Vector> {
    const FAR: f64 = 9_007_199_254_740_992.0;
    let whole = |value: &Lua_, what: &str| {
        let what = format!("`gg.tile_middle`'s {what}");
        let expected = "a whole number within 2^53";
        let at = entities::number_arg(&what, expected, value)?;
        if at.fract() == 0.0 && (-FAR..FAR).contains(&at) {
            Ok(at as i64)
        } else {
            let message = format!("{what} is {expected}, not {at}");
            Err(fail(codes::SCRIPT_BAD_ARGUMENT, message))
        }
    };
    let middle = crate::TileWorld::middle([whole(&column, "column")?, whole(&row, "row")?]);
    Ok(Vector::new(middle.x as f32, middle.y as f32, 0.0, 0.0))
}

/// `gg.floor(at)`: [`world_floor`](crate::world_floor) at `at`'s x and y, as a one-character
/// string, or nil where none is laid.
///
/// It pays first for each tile world it looks among ([`tiles_placed`]).
pub(super) fn floor(lua: &Lua, at: Vector) -> mlua::Result<Option<String>> {
    shared(|shared| {
        needs_tile_worlds(shared, false, "reading a floor")?;
        let at = DVec2::new(f64::from(at.x()), f64::from(at.y()));
        let world = shared.world.borrow();
        tiles_placed(lua, &world, false, 1)?;
        Ok(crate::world_floor(&world, at).map(String::from))
    })
}

/// `gg.set_floor(at, symbol)`: [`set_world_floor`](crate::set_world_floor) at `at`'s x and y,
/// taking the floor up for nil. Returns whether the tile world changed.
///
/// Fails with `script.bad_argument` for a `symbol` that isn't one character.
///
/// It pays first for each tile world it looks among, as it counts the floor's bytes and as it lays
/// it ([`tiles_placed`]).
pub(super) fn set_floor(lua: &Lua, (at, symbol): (Vector, Option<String>)) -> mlua::Result<bool> {
    shared(|shared| {
        entities::ticking(shared, "lays floors")?;
        let symbol = match symbol {
            Some(symbol) => Some(one_character("gg.set_floor", &symbol)?),
            None => None,
        };
        needs_tile_worlds(shared, true, "laying a floor")?;
        let at = DVec2::new(f64::from(at.x()), f64::from(at.y()));
        let mut world = shared.world.borrow_mut();
        tiles_placed(lua, &world, false, 2)?;
        // A floor laid where none is adds an edit. One taken up, or laid over another, adds none,
        // so it passes in a full world.
        room::adds(shared, &world, |world, _| {
            crate::tile_world::set_world_floor_bytes(world, at, symbol)
        })?;
        Ok(crate::set_world_floor(&mut world, at, symbol))
    })
}

/// `gg.fits(at, columns, rows)`: [`world_fits`](crate::world_fits) at `at`'s x and y.
///
/// It pays first for each map and tile world it looks among ([`tiles_placed`]). It paid for its
/// footprint's tiles as it was called ([`hooks`]). Then it pays for each child of the map or tile
/// world it looks at, counting no more than its budget pays for; for the legend it reads, whole
/// for each tile, and the bytes of a map's rows it steps over to the footprint's columns
/// ([`fits_read`](crate::tile_map::fits_read)); and for the digest of a tile world's generator
/// ([`maker_digested`](crate::tile_map::maker_digested)).
pub(super) fn fits(lua: &Lua, (at, columns, rows): (Vector, u32, u32)) -> mlua::Result<bool> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("TileMap".to_owned())),
            || "fitting a footprint, which reads `TileMap`s,".to_owned(),
        )?;
        needs_tile_worlds(shared, false, "fitting a footprint")?;
        let at = Vec2::new(at.x(), at.y());
        let world = shared.world.borrow();
        tiles_placed(lua, &world, true, 1)?;
        let found = crate::tile_map::tile_found(&world, at);
        // Its children, each a footprint it may stand against: one past what the budget pays
        // for fails the call.
        let most = hooks::children_paid(super::left()).saturating_add(1);
        let children = found.and_then(|found| world.children(found.entity()).ok());
        let children = children.map_or(0, |children| children.take(most).count());
        super::charge(lua, hooks::children_looked(children as u64))?;
        let size = [columns, rows];
        let (entries, stepped) = crate::tile_map::fits_read(&world, found, size);
        let read = hooks::looked_up(entries).saturating_add(hooks::walked_along(stepped));
        let digested = crate::tile_map::maker_digested(&world, found);
        super::charge(lua, read.saturating_add(hooks::digested(digested)))?;
        if let Some(crate::tile_map::Found::World(entity, _)) = found {
            charge_terrain_maker(lua, shared, &world, entity)?;
        }
        Ok(crate::tile_map::fits_in(&world, found, size))
    })
}

/// `gg.room_at(at)`: the room of the tile at `at`'s x and y, on the map or tile world `gg.tile`
/// reads, as its [`PathGrid`](crate::PathGrid) floods it
/// ([`World::room_at`](crate::WorldColony::room_at)): its name, how many tiles it holds, and
/// whether its tile world roofs rooms (`TileWorld.room_roof`). Three nils for a wall, a door,
/// outdoors, or a map or tile world without a path grid.
///
/// A room's name is alike for each of its tiles, and on every peer. A change to its walls may
/// change it.
///
/// It pays first for each map and tile world it looks among ([`tiles_placed`]). Then it pays for
/// the tiles its answer holds, as if it flooded them ([`hooks::flooded`]): a room's, or its grid's
/// `room_most` for outdoors. So it pays alike on every peer, whatever each kept of its rooms.
pub(super) fn room_at(
    lua: &Lua,
    at: Vector,
) -> mlua::Result<(Option<String>, Option<u32>, Option<bool>)> {
    shared(|shared| {
        for (component, what) in [
            ("TileMap", "reading a room, which reads `TileMap`s,"),
            ("PathGrid", "reading a room, which reads a `PathGrid`,"),
        ] {
            shared.needs(
                || Capability::Read(Some(component.to_owned())),
                || what.to_owned(),
            )?;
        }
        needs_tile_worlds(shared, false, "reading a room")?;
        let at = Vec2::new(at.x(), at.y());
        let mut world = shared.world.borrow_mut();
        tiles_placed(lua, &world, true, 1)?;
        let found = crate::tile_map::tile_found(&world, at);
        let (grid, tile) = match found {
            Some(crate::tile_map::Found::Map(map, tile)) => (map, tile.as_i64vec2().to_array()),
            Some(crate::tile_map::Found::World(tiles, tile)) => (tiles, tile),
            None => return Ok((None, None, None)),
        };
        let Some(most) = world
            .get::<crate::PathGrid>(grid)
            .map(|grid| grid.room_most)
        else {
            return Ok((None, None, None));
        };
        if matches!(found, Some(crate::tile_map::Found::World(..))) {
            let digested = crate::tile_world::digested_of(&world, grid);
            super::charge(lua, hooks::digested(digested))?;
            charge_terrain_maker(lua, shared, &world, grid)?;
        }
        let room = world.room_at(grid, tile);
        let flooded = match room {
            Some(crate::RoomAt::Room { tiles, .. }) => tiles,
            Some(crate::RoomAt::Outdoors) => most,
            _ => 1,
        };
        super::charge(lua, hooks::flooded(u64::from(flooded)))?;
        let roofed = world
            .get::<crate::TileWorld>(grid)
            .is_some_and(|tiles| tiles.room_roof.is_some());
        Ok(match room {
            Some(crate::RoomAt::Room { id, tiles }) => {
                let [row, column] = id.chunk;
                (
                    Some(format!("{column}:{row}:{}", id.region)),
                    Some(tiles),
                    Some(roofed),
                )
            }
            _ => (None, None, None),
        })
    })
}

/// The field `name` names, else `script.bad_argument` naming `call`, and `name` by its first
/// bytes.
fn field_named(call: &str, name: &str) -> mlua::Result<crate::FieldKind> {
    crate::FieldKind::named(name).ok_or_else(|| {
        let name = shown(name.as_bytes());
        let message = format!(
            "`{call}`'s field is \"temperature\", \"gas\", \"liquid\" or \"fire\", not {name:?}"
        );
        fail(codes::SCRIPT_BAD_ARGUMENT, message)
    })
}

/// `gg.field_at(name, at)`: field `name`, `"temperature"`, `"gas"`, `"liquid"` or `"fire"`, at the
/// tile holding `at`'s x and y, on the tile world with fields of lowest entity ID
/// ([`World::tile_field`](crate::WorldFields::tile_field)): degrees, gas, levels deep, or the fuel
/// a fire has left. Nil where no tile world has fields.
///
/// Fails with `script.bad_argument` for another name.
///
/// It pays first for each tile world it looks among ([`tiles_placed`]), then for the legend and
/// matter a temperature or fire reads and its generator's digest
/// ([`fields_looked`](crate::fields::fields_looked)).
pub(super) fn field_at(lua: &Lua, (name, at): (String, Vector)) -> mlua::Result<Option<f64>> {
    let field = field_named("gg.field_at", &name)?;
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("TileFields".to_owned())),
            || "reading a field, which reads `TileFields`,".to_owned(),
        )?;
        needs_tile_worlds(shared, false, "reading a field")?;
        let at = DVec2::new(f64::from(at.x()), f64::from(at.y()));
        let world = shared.world.borrow();
        tiles_placed(lua, &world, false, 1)?;
        let Some((grid, tile)) = crate::fields_at(&world, at) else {
            return Ok(None);
        };
        if field.reads_matter() {
            let (entries, digested) = crate::fields::fields_looked(&world, grid, 1);
            let read = hooks::looked_up(entries).saturating_add(hooks::digested(digested));
            super::charge(lua, read)?;
            charge_terrain_maker(lua, shared, &world, grid)?;
        }
        Ok(world.tile_field(grid, field, tile))
    })
}

/// `gg.add_field(name, at, amount)`: adds `amount` to field `name` at the tile holding `at`'s x and
/// y, on the tile world `gg.field_at` reads
/// ([`World::add_tile_field`](crate::WorldFields::add_tile_field)): heat that warms open ground
/// by `amount` degrees, gas, or liquid `amount` levels deep. Returns whether it changed the field.
///
/// Fails with `script.bad_argument` for another name, and for `"fire"`, which heat lights. It pays
/// first for each tile world it looks among, as it counts the bytes a chunk adds and as it adds
/// ([`tiles_placed`]).
pub(super) fn add_field(
    lua: &Lua,
    (name, at, amount): (String, Vector, f64),
) -> mlua::Result<bool> {
    let field = field_named("gg.add_field", &name)?;
    if field == crate::FieldKind::Fire {
        let message = "`gg.add_field` adds \"temperature\", \"gas\" or \"liquid\": fire is lit \
                       by heat, as adding temperature does";
        return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message.to_owned()));
    }
    shared(|shared| {
        entities::ticking(shared, "adds to fields")?;
        shared.needs(
            || Capability::Write(Some("TileFields".to_owned())),
            || "adding to a field, which changes `TileFields`,".to_owned(),
        )?;
        needs_tile_worlds(shared, false, "adding to a field")?;
        let at = DVec2::new(f64::from(at.x()), f64::from(at.y()));
        let mut world = shared.world.borrow_mut();
        tiles_placed(lua, &world, false, 2)?;
        let Some((grid, tile)) = crate::fields_at(&world, at) else {
            return Ok(false);
        };
        // A value added where its chunk holds none adds the chunk.
        room::adds(shared, &world, |world, _| {
            crate::fields::add_tile_field_bytes(world, grid, tile)
        })?;
        Ok(world.add_tile_field(grid, field, tile, amount))
    })
}

/// `gg.room_field(name, at)`: the mean of field `name` over the room of the tile holding `at`'s x
/// and y, on the tile world `gg.field_at` reads, and how many tiles it holds
/// ([`World::room_field`](crate::WorldFields::room_field)). Two nils for a wall, a door, outdoors,
/// or a tile world without a path grid.
///
/// Fails with `script.bad_argument` for another name. It pays first for each tile world it looks
/// among ([`tiles_placed`]), then for its flood and its tiles' reads as `gg.room_at` pays, and for
/// the legend, matter and generator a temperature or fire reads.
pub(super) fn room_field(
    lua: &Lua,
    (name, at): (String, Vector),
) -> mlua::Result<(Option<f64>, Option<u32>)> {
    let field = field_named("gg.room_field", &name)?;
    shared(|shared| {
        for (component, what) in [
            (
                "TileFields",
                "reading a room's field, which reads `TileFields`,",
            ),
            (
                "PathGrid",
                "reading a room's field, which reads a `PathGrid`,",
            ),
        ] {
            shared.needs(
                || Capability::Read(Some(component.to_owned())),
                || what.to_owned(),
            )?;
        }
        needs_tile_worlds(shared, false, "reading a room's field")?;
        let at = DVec2::new(f64::from(at.x()), f64::from(at.y()));
        let mut world = shared.world.borrow_mut();
        tiles_placed(lua, &world, false, 1)?;
        let Some((grid, tile)) = crate::fields_at(&world, at) else {
            return Ok((None, None));
        };
        let Some(most) = world
            .get::<crate::PathGrid>(grid)
            .map(|grid| grid.room_most)
        else {
            return Ok((None, None));
        };
        let digested = crate::tile_world::digested_of(&world, grid);
        super::charge(lua, hooks::digested(digested))?;
        charge_terrain_maker(lua, shared, &world, grid)?;
        let room = world.room_at(grid, tile);
        let flooded = match room {
            Some(crate::RoomAt::Room { tiles, .. }) => tiles,
            Some(crate::RoomAt::Outdoors) => most,
            _ => 1,
        };
        // Flooded, then each tile read.
        super::charge(lua, hooks::flooded(u64::from(flooded).saturating_mul(2)))?;
        if field.reads_matter() {
            let characters = 128 + u64::from(flooded);
            let (entries, digested) = crate::fields::fields_looked(&world, grid, characters);
            let read = hooks::looked_up(entries).saturating_add(hooks::digested(digested));
            super::charge(lua, read)?;
        }
        let mean = world.room_field(grid, field, tile);
        Ok(mean.map_or((None, None), |(mean, tiles)| (Some(mean), Some(tiles))))
    })
}

/// `symbol` as one character, else `script.bad_argument` naming `call`, and `symbol` by its first
/// bytes.
fn one_character(call: &str, symbol: &str) -> mlua::Result<char> {
    let mut chars = symbol.chars();
    match (chars.next(), chars.next()) {
        (Some(symbol), None) => Ok(symbol),
        _ => {
            let symbol = shown(symbol.as_bytes());
            let message = format!("`{call}`'s symbol is one character, not {symbol:?}");
            Err(fail(codes::SCRIPT_BAD_ARGUMENT, message))
        }
    }
}

/// `gg.set_tile(at, symbol)`: [`set_world_tile`](crate::set_world_tile) at `at`'s x and y.
/// Returns whether the map changed.
///
/// Fails with `script.bad_argument` for a `symbol` that isn't one character.
///
/// It pays first for each map and tile world it looks among ([`tiles_placed`]). Then it pays for
/// the bytes of a map's row it steps over to the tile's column: as it tells whether the tile is
/// past the row's end, as it counts the tile's bytes, and as it sets it
/// ([`stepped_to`](crate::tile_map::stepped_to)). Past the row's end, it pays for every row and
/// its bytes, twice, which it reads for the widest
/// ([`widest_read`](crate::tile_map::widest_read)). On a tile world, it pays for the digest of
/// its generator ([`maker_digested`](crate::tile_map::maker_digested)).
pub(super) fn set_tile(lua: &Lua, (at, symbol): (Vector, String)) -> mlua::Result<bool> {
    shared(|shared| {
        entities::ticking(shared, "sets tiles")?;
        let symbol = one_character("gg.set_tile", &symbol)?;
        shared.needs(
            || Capability::Write(Some("TileMap".to_owned())),
            || "setting a tile, which changes a `TileMap`,".to_owned(),
        )?;
        needs_tile_worlds(shared, true, "setting a tile")?;
        let at = Vec2::new(at.x(), at.y());
        let mut world = shared.world.borrow_mut();
        tiles_placed(lua, &world, true, 1)?;
        let found = crate::tile_map::tile_found(&world, at);
        let stepped = crate::tile_map::stepped_to(&world, found).saturating_mul(3);
        let digested = crate::tile_map::maker_digested(&world, found);
        let read = hooks::walked_along(stepped).saturating_add(hooks::digested(digested));
        super::charge(lua, read)?;
        if let Some(crate::tile_map::Found::World(entity, _)) = found {
            charge_terrain_maker(lua, shared, &world, entity)?;
        }
        if let Some(map) = crate::tile_map::widest_read(&world, found, symbol) {
            let rows = map.tiles.len() as u64;
            super::charge(lua, hooks::walked_rows(rows.saturating_mul(2)))?;
            let bytes =
                (map.tiles.iter()).fold(0u64, |bytes, row| bytes.saturating_add(row.len() as u64));
            super::charge(lua, hooks::widest_counted(bytes.saturating_mul(2)))?;
        }
        let before_body = if shared.held.is_some()
            && let Some(crate::tile_map::Found::Map(entity, tile)) = found
            && world.get::<crate::RigidBody2D>(entity).is_some()
        {
            let map = world.get::<crate::TileMap>(entity).expect("found");
            let row_idx = tile.y as usize;
            let row = map.tiles.get(row_idx).cloned();
            Some((
                entity,
                row_idx,
                row,
                room::tile_map_band_body_bytes(map, row_idx),
            ))
        } else {
            None
        };
        // A map's row grows by its spaces up to the tile and the symbol's bytes past those it
        // replaces, and a tile world keeps an edit where the tile holds none.
        room::adds(shared, &world, |world, _| {
            crate::tile_map::set_in_bytes(world, found, symbol)
        })?;
        let changed = crate::tile_map::set_in(&mut world, found, symbol);
        if changed && let Some((entity, row_idx, Some(before_row), before_bytes)) = before_body {
            let after_bytes = room::tile_map_band_body_bytes(
                world.get::<crate::TileMap>(entity).expect("found"),
                row_idx,
            );
            let more = after_bytes.saturating_sub(before_bytes);
            if more > 0
                && let Err(error) = room::added(shared, &world, |_, _| more)
            {
                world
                    .get_mut::<crate::TileMap>(entity)
                    .expect("found")
                    .tiles[row_idx] = before_row;
                return Err(error);
            }
        }
        Ok(changed)
    })
}

/// `gg.sand(at)`: [`world_sand`](crate::world_sand) at `at`'s x and y: the name of the material
/// there, or nil where no `Sand` grid's cells reach.
///
/// It pays first for each grid it looks among ([`hooks::placed`]).
pub(super) fn sand(lua: &Lua, at: Vector) -> mlua::Result<Option<String>> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("Sand".to_owned())),
            || "reading sand, which reads `Sand` grids,".to_owned(),
        )?;
        let at = Vec2::new(at.x(), at.y());
        let world = shared.world.borrow();
        super::charge(lua, hooks::placed(rows_of::<crate::Sand>(&world)))?;
        Ok(crate::world_sand(&world, at).map(String::from))
    })
}

/// `gg.paint_sand(at, radius, material, over)`: [`paint_sand`](crate::paint_sand) at `at`'s x and
/// y. Returns how many cells changed.
///
/// Fails with `script.bad_argument` for a radius that isn't a finite number of at least 0.
///
/// It pays first for its walks of every grid, as it prices the paint and as it paints. Then it
/// pays for the names it looks up in each grid's materials and each grid's shapes
/// ([`paint_reach`](crate::sand::paint_reach)), then for the bytes of the shapes it digests
/// ([`paint_digested`](crate::sand::paint_digested)), and then for the cells it would look at
/// and make, from what the world holds ([`paint_sand_work`](crate::sand::paint_sand_work)). Each
/// part is paid before it's walked.
pub(super) fn paint_sand(
    lua: &Lua,
    (at, radius, material, over): (Vector, f64, String, Option<String>),
) -> mlua::Result<u32> {
    shared(|shared| {
        entities::ticking(shared, "paints sand")?;
        if !radius.is_finite() || radius < 0.0 {
            let message =
                format!("`gg.paint_sand`'s radius is a finite number of at least 0, not {radius}");
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        shared.needs(
            || Capability::Write(Some("Sand".to_owned())),
            || "painting sand, which changes every `Sand` grid's cells,".to_owned(),
        )?;
        let at = Vec2::new(at.x(), at.y());
        let mut world = shared.world.borrow_mut();
        let over = over.as_deref();
        // Grids are walked to price the paint three times, and to paint it: two of the walks place
        // each grid, and the other two cost about one.
        let grids = rows_of::<crate::Sand>(&world);
        super::charge(lua, hooks::placed(grids.saturating_mul(3)))?;
        let (bytes, materials, shapes) = crate::sand::paint_reach(&world, &material, over);
        let names = hooks::naming(bytes).saturating_add(hooks::looked_up(materials));
        super::charge(lua, names.saturating_add(hooks::walked_rows(shapes)))?;
        let digested = crate::sand::paint_digested(&world, &material, over);
        super::charge(lua, hooks::naming(digested))?;
        let radius = radius as f32;
        let (cells, materials, bytes) =
            crate::sand::paint_sand_work(&world, at, radius, &material, over);
        let cells = hooks::carved(0, 0, cells).saturating_add(hooks::looked_up(materials));
        super::charge(lua, cells.saturating_add(hooks::naming(bytes)))?;
        Ok(crate::paint_sand(&mut world, at, radius, &material, over))
    })
}

/// `gg.strike(at, radius, damage, knockback, by)`: [`strike_swarm`](crate::strike_swarm) at
/// `at`'s x and y. Returns how many swarmers it hit.
///
/// Fails with `script.bad_argument` for a radius, damage or knockback that isn't a finite number
/// of at least 0.
///
/// It pays first for its three walks of the swarmers and for each `SwarmHit` and `SwarmKill` it would
/// send ([`hooks::hits_sent`]).
pub(super) fn strike(
    lua: &Lua,
    (at, radius, damage, knockback, by): (Vector, f64, f64, Option<f64>, Option<LightUserData>),
) -> mlua::Result<u32> {
    shared(|shared| {
        entities::ticking(shared, "strikes swarmers")?;
        let knockback = knockback.unwrap_or(0.0);
        let bad = [
            ("radius", radius),
            ("damage", damage),
            ("knockback", knockback),
        ]
        .into_iter()
        .find(|&(_, n)| !n.is_finite() || n < 0.0);
        if let Some((name, n)) = bad {
            let message = format!("`gg.strike`'s {name} is a finite number of at least 0, not {n}");
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        let by = by
            .filter(|&data| bits(data) != 0)
            .map(entity_of)
            .transpose()?;
        shared.needs(
            || Capability::Write(Some("Swarmer2D".to_owned())),
            || "a strike, which changes swarmers' health,".to_owned(),
        )?;
        let at = Vec2::new(at.x(), at.y());
        let mut world = shared.world.borrow_mut();
        let damage = damage.min(f64::from(u32::MAX)) as u32;
        let swarmers = rows_of::<crate::Swarmer2D>(&world);
        super::charge(lua, hooks::walked_rows(swarmers))?;
        let sent = crate::horde::strike_messages(&world, at, radius as f32, damage, by);
        let walks = hooks::walked_rows(swarmers.saturating_mul(2));
        super::charge(lua, walks.saturating_add(hooks::hits_sent(sent)))?;
        // The world keeps both events until the next tick.
        room::adds(shared, &world, |_, _| {
            sent.saturating_mul(crate::horde::HIT_BYTES)
        })?;
        Ok(crate::strike_swarm(
            &mut world,
            at,
            radius as f32,
            damage,
            knockback as f32,
            by,
        ))
    })
}

/// How many entities have component `T`: content, alike on every peer, which a call that walks
/// them all pays for ([`World::rows_of`]).
fn rows_of<T: crate::Component>(world: &World) -> u64 {
    world.component::<T>().map_or(0, |id| world.rows_of(id))
}

/// Pays for a look at each of the world's tile worlds, and maps too with `maps`, `walks` times, as
/// a call finds the tile or floor holding a point among them ([`hooks::placed`]).
fn tiles_placed(lua: &Lua, world: &World, maps: bool, walks: u64) -> mlua::Result<()> {
    let maps = if maps {
        rows_of::<crate::TileMap>(world)
    } else {
        0
    };
    let placed = maps.saturating_add(rows_of::<crate::TileWorld>(world));
    super::charge(lua, hooks::placed(placed.saturating_mul(walks)))
}

/// `gg.nearest_swarmer(at, within)`: [`nearest_swarmer`](crate::nearest_swarmer) to `at`'s x and
/// y, within `within` units, or anywhere without; nil for none.
///
/// It pays first for its walk of the swarmers.
pub(super) fn nearest_swarmer(
    lua: &Lua,
    (at, within): (Vector, Option<f64>),
) -> mlua::Result<Lua_> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("Swarmer2D".to_owned())),
            || "finding the nearest swarmer, which reads where swarmers are,".to_owned(),
        )?;
        let at = Vec2::new(at.x(), at.y());
        let within = within.map_or(f32::INFINITY, |within| within as f32);
        let world = shared.world.borrow();
        super::charge(lua, hooks::walked_rows(rows_of::<crate::Swarmer2D>(&world)))?;
        Ok(match crate::nearest_swarmer(&world, at, within) {
            Some(entity) => Lua_::LightUserData(handle(entity.to_bits())),
            None => Lua_::Nil,
        })
    })
}

/// What a script gives `gg.tween`: the entity, its field's handle, the target, the duration in
/// seconds and the options table, if any.
type TweenArgs = (Lua_, Lua_, Lua_, Lua_, Lua_);

/// Bytes a tween measures in its entity's [`Tweens`](crate::Tweens) beside its names' text: its
/// values, easing and times, as the world's measure walks them.
const TWEEN_BYTES: u64 = 192;

/// `gg.tween(entity, field, to, duration, options)`: docs/LUAU.md.
///
/// Fails with `script.bad_argument` for an argument of another kind, and `script.bad_option` for
/// an option it doesn't know or of another kind.
///
/// It pays first for the entity's tweens, which it compares the field's names with, and for the
/// names it copies and compares ([`hooks::made_fields`]): a script
/// may have declared them long.
pub(super) fn tween(
    lua: &Lua,
    (entity, key, to, duration, options): TweenArgs,
) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "starts tweens")?;
        let entity = entities::entity_arg("`gg.tween`'s entity", entity)?;
        let what = "`gg.tween`'s duration";
        let duration = entities::number_arg(what, "a number of seconds", &duration)?;
        let options = match options {
            Lua_::Nil => None,
            Lua_::Table(options) => Some(options),
            other => {
                let what = "`gg.tween`'s options";
                return Err(entities::argument(what, "a table or nil", &other));
            }
        };
        let fields = shared.fields.borrow();
        let field = field_of(&fields, &key)?;
        let (component, name) = (&field.component, &field.name);
        // Its errors name the field by its first bytes, as a script may have declared it long.
        let tweening = || format!("tweening `{}`", shown_field(field));
        if !field.writes {
            let capability = format!("write:{}", crate::reflect::shown(component));
            return Err(denied(&capability, &tweening()));
        }
        shared.needs(
            || Capability::Write(Some("Tweens".to_owned())),
            || format!("{}, which its entity's `Tweens` holds,", tweening()),
        )?;
        let mut world = shared.world.borrow_mut();
        let tweens = world.get::<crate::Tweens>(entity);
        let tweens = tweens.map_or(0, |tweens| tweens.0.len()) as u64;
        let names = (component.len() + name.len()) as u64;
        let compared = names.saturating_mul(tweens.saturating_add(2));
        super::charge(lua, hooks::made_fields(tweens + 1, compared))?;
        let id = missing(field)?;
        let reached = world.field_at(entity, id, field.index);
        let from = reached.map_err(|error| reaching(&world, entity, field, &error))?;
        let bad_argument = |message: String| fail(codes::SCRIPT_BAD_ARGUMENT, message);
        let bad_option = |message: String| fail(codes::SCRIPT_BAD_OPTION, message);
        let from = TweenValue::of(&from.to_value()).ok_or_else(|| {
            bad_argument(format!(
                "`{}` isn't a number, a vector or a rotation, which tweens ease",
                shown_field(field)
            ))
        })?;
        let to = match (from, &to) {
            (TweenValue::Number(_), &Lua_::Number(x)) => TweenValue::Number(x),
            (TweenValue::Number(_), &Lua_::Integer(n)) => TweenValue::Number(n as f64),
            (TweenValue::Vec2(_), Lua_::Vector(v)) => TweenValue::Vec2(Vec2::new(v.x(), v.y())),
            (TweenValue::Vec3(_), Lua_::Vector(v)) => TweenValue::Vec3(vec3_of(*v).as_dvec3()),
            (TweenValue::Vec4(_), Lua_::Vector(v)) => {
                TweenValue::Vec4(Vec4::new(v.x(), v.y(), v.z(), v.w()))
            }
            (TweenValue::Quat(_), Lua_::Vector(v)) => TweenValue::Quat(quat_of(*v)),
            (TweenValue::Number(_), to) => {
                let got = to.type_name();
                let message = format!("`{}` goes to a number, not a {got}", shown_field(field));
                return Err(bad_argument(message));
            }
            (_, to) => {
                let got = to.type_name();
                let message = format!("`{}` goes to a vector, not a {got}", shown_field(field));
                return Err(bad_argument(message));
            }
        };
        let mut tween = Tween::new(component, name, from, to, duration as f32);
        if let Some(options) = options {
            for pair in options.pairs::<Lua_, Lua_>() {
                let (key, value) = pair?;
                let Lua_::String(key) = key else {
                    let got = key.type_name();
                    return Err(bad_option(format!(
                        "a tween's options are named by strings, not by a {got}"
                    )));
                };
                let key = key.as_bytes();
                let named = |kind: &str| match &value {
                    Lua_::String(text) => {
                        Ok(Value::Variant(text.to_str()?.to_owned().into(), Vec::new()))
                    }
                    other => Err(bad_option(format!(
                        "a tween's `{}` is the name of a {kind}, as a string, not a {}",
                        shown(&key),
                        other.type_name()
                    ))),
                };
                let refused =
                    |error: Error| bad_option(format!("a tween's `{}`: {error:#}", shown(&key)));
                match &*key {
                    b"curve" => {
                        tween.curve = Curve::from_value(&named("Curve")?).map_err(refused)?
                    }
                    b"ease" => tween.ease = Ease::from_value(&named("Ease")?).map_err(refused)?,
                    b"playback" => {
                        tween.playback =
                            Playback::from_value(&named("Playback")?).map_err(refused)?;
                    }
                    b"delay" => match value {
                        Lua_::Number(x) => tween.delay = x as f32,
                        Lua_::Integer(n) => tween.delay = n as f32,
                        ref other => {
                            return Err(bad_option(format!(
                                "a tween's `delay` is a number of seconds, not a {}",
                                other.type_name()
                            )));
                        }
                    },
                    _ => {
                        return Err(bad_option(format!(
                            "a tween has no `{}`: its options are `curve`, `ease`, `playback` and \
                             `delay`",
                            shown(&key)
                        )));
                    }
                }
            }
        }
        // The entity's `Tweens` moves it to another table if it has none.
        room::adds(shared, &world, |world, _| {
            let table = world.table_bytes_gaining(entity, world.component::<crate::Tweens>());
            let tween = TWEEN_BYTES + (component.len() + name.len()) as u64;
            tween.saturating_add(table)
        })?;
        let started = world.tween(entity, tween);
        started.map_err(|error| reaching(&world, entity, field, &error))?;
        shared.animating.set(Some("a tween"));
        Ok(())
    })
}

/// `gg.play(entity, clip, fade)`: docs/LUAU.md.
pub(super) fn play(
    _: &Lua,
    (entity, clip, fade): (LightUserData, String, Option<f64>),
) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "plays clips")?;
        let entity = entity_of(entity)?;
        let shown_clip = || shown(clip.as_bytes());
        shared.needs(
            || Capability::Write(Some("AnimationPlayer".to_owned())),
            || {
                let clip = shown_clip();
                format!("playing clip {clip:?}, which its root's `AnimationPlayer` holds,")
            },
        )?;
        let mut world = shared.world.borrow_mut();
        // The clip's play, and the entity's `AnimationPlayer` if it has none, count against the
        // world's room before they're made.
        room::adds(shared, &world, |world, _| {
            let player = world.component::<AnimationPlayer>();
            let held = player.is_some_and(|player| world.has(entity, player));
            let table = world.table_bytes_gaining(entity, player);
            let player = if held { 0 } else { PLAYER_BYTES };
            let played = (player + PLAY_BYTES).saturating_add(clip.len() as u64);
            played.saturating_add(table)
        })?;
        let played = world.play(entity, &clip, fade.unwrap_or(0.0) as f32);
        played.map_err(|error| {
            let message = format!(
                "can't play clip {:?} on entity {}: {error:#}",
                shown_clip(),
                named(&world, entity)
            );
            fail(error.code(), message)
        })?;
        shared.animating.set(Some("a clip"));
        Ok(())
    })
}

/// `gg.set_param(entity, name, value)`: docs/LUAU.md.
pub(super) fn set_param(
    _: &Lua,
    (entity, name, value): (LightUserData, LuaString, Lua_),
) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "sets parameters")?;
        let entity = entity_of(entity)?;
        shared.needs(
            || Capability::Write(Some("AnimationStates".to_owned())),
            || {
                format!(
                    "setting parameter \"{}\", which its entity's `AnimationStates` holds,",
                    shown(&name.as_bytes())
                )
            },
        )?;
        let value = match value {
            Lua_::Number(x) => ParamValue::Float(x as f32),
            Lua_::Integer(n) => ParamValue::Float(n as f32),
            Lua_::Boolean(set) => ParamValue::Bool(set),
            other => {
                return Err(mlua::Error::runtime(format!(
                    "parameter \"{}\" is set to a number or a boolean, not a {}",
                    shown(&name.as_bytes()),
                    other.type_name()
                )));
            }
        };
        let name = text_of(shared, &name)?;
        let name = &*name;
        let mut world = shared.world.borrow_mut();
        let set = world.set_param(entity, name, value);
        set.map_err(|error| {
            let message = format!(
                "can't set parameter \"{}\" of entity {}: {error:#}",
                shown(name.as_bytes()),
                named(&world, entity)
            );
            fail(error.code(), message)
        })?;
        shared
            .animating
            .set(Some("a state machine's parameter change"));
        Ok(())
    })
}

/// `gg.play_sound(name, at, options)`: [`World::play_named`](WorldAudioInternal::play_named) from
/// `at`.
///
/// `at` is an entity, a point, or nowhere (nil or `gg.entity`). `options` may give a `volume` and
/// a `pitch` ([`SoundOptions`]). What plays never feeds the world, so a mod needs nothing to play a
/// sound. The world's queue holds the sound and its name until the tick has run, so a mod's sound
/// counts against the world's room, as an event does.
pub(super) fn play_sound(_: &Lua, (name, at, options): (Lua_, Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "plays sounds")?;
        let Lua_::String(name) = name else {
            return Err(entities::argument(
                "`gg.play_sound`'s name",
                "a sound's name",
                &name,
            ));
        };
        let place = match at {
            Lua_::Nil => Place::Nowhere,
            Lua_::LightUserData(data) if bits(data) == 0 => Place::Nowhere,
            Lua_::LightUserData(data) => Place::On(entity_of(data)?),
            Lua_::Vector(at) => Place::At(vec3_of(at).as_dvec3()),
            other => {
                let expected = "an entity, a vector or nil";
                return Err(entities::argument(
                    "`gg.play_sound`'s place",
                    expected,
                    &other,
                ));
            }
        };
        let options = sound_options(options)?;
        let name = text_of(shared, &name)?;
        let mut world = shared.world.borrow_mut();
        room::adds(shared, &world, |_, _| {
            QUEUED_BYTES.saturating_add(name.len() as u64)
        })?;
        world.play_named(name, place, options);
        Ok(())
    })
}

/// The options `gg.play_sound` was given: `volume` and `pitch`, each 1 if not given.
///
/// Fails with `script.bad_argument` for options that aren't a table or nil, and
/// `script.bad_option` for another option, one that isn't a number, a volume that isn't finite,
/// or a pitch that isn't above 0.
fn sound_options(options: Lua_) -> mlua::Result<SoundOptions> {
    let mut chosen = SoundOptions::default();
    let options = match options {
        Lua_::Nil => return Ok(chosen),
        Lua_::Table(options) => options,
        other => {
            let what = "`gg.play_sound`'s options";
            return Err(entities::argument(what, "a table or nil", &other));
        }
    };
    let bad = |message: String| fail(codes::SCRIPT_BAD_OPTION, message);
    for pair in options.pairs::<Lua_, Lua_>() {
        let (key, value) = pair?;
        let key = match &key {
            Lua_::String(key) => key.as_bytes(),
            other => {
                let got = other.type_name();
                return Err(bad(format!(
                    "a sound's options are named by strings, not by a {got}"
                )));
            }
        };
        let number = match value {
            Lua_::Number(x) => x as f32,
            Lua_::Integer(n) => n as f32,
            ref other => {
                return Err(bad(format!(
                    "a sound's `{}` is a number, not a {}",
                    shown(&key),
                    other.type_name()
                )));
            }
        };
        match &*key {
            b"volume" => chosen.volume = number,
            b"pitch" => chosen.pitch = number,
            other => {
                return Err(bad(format!(
                    "a sound has no `{}`: its options are `volume` and `pitch`",
                    shown(other)
                )));
            }
        }
    }
    match chosen.refused() {
        Some(refused) => Err(bad(refused)),
        None => Ok(chosen),
    }
}

/// A fade's `seconds` as a script gives them: nil for none.
///
/// Fails with `script.bad_argument` for another kind, or a number that isn't finite and from 0.
fn fade_of(call: &str, seconds: Lua_) -> mlua::Result<Duration> {
    if seconds.is_nil() {
        return Ok(Duration::ZERO);
    }
    let what = format!("`{call}`'s fade");
    let seconds = entities::number_arg(&what, "a number of seconds", &seconds)?;
    Duration::try_from_secs_f64(seconds).map_err(|_| {
        let message = format!("{what} is a number of seconds from 0, not {seconds}");
        fail(codes::SCRIPT_BAD_ARGUMENT, message)
    })
}

/// `gg.play_music(name, fade)`: [`World::play_music_named`](WorldAudioInternal::play_music_named),
/// or silence for nil.
///
/// What plays never feeds the world, so a mod needs nothing to play music. The world's queue holds
/// the name until the tick has run, so a mod's name counts against the world's room.
pub(super) fn play_music(_: &Lua, (name, fade): (Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "plays music")?;
        let name = match name {
            Lua_::Nil => None,
            Lua_::String(name) => Some(text_of(shared, &name)?),
            other => {
                let what = "`gg.play_music`'s name";
                return Err(entities::argument(what, "music's name or nil", &other));
            }
        };
        let fade = fade_of("gg.play_music", fade)?;
        let mut world = shared.world.borrow_mut();
        room::adds(shared, &world, |_, _| {
            name.as_ref().map_or(0, |name| name.len() as u64)
        })?;
        world.play_music_named(name, fade);
        Ok(())
    })
}

/// `gg.set_volume(bus, volume, fade)`: [`World::set_volume`](WorldAudio::set_volume) of the bus
/// named `main`, `music`, `sounds` or `interface`.
///
/// What plays never feeds the world, so a mod needs nothing to set a volume.
pub(super) fn set_volume(_: &Lua, (bus, volume, fade): (Lua_, Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "sets volumes")?;
        let named = bus
            .as_string()
            .and_then(|bus| Bus::named(&bus.to_str().ok()?));
        let Some(bus) = named else {
            let expected = "`\"main\"`, `\"music\"`, `\"sounds\"` or `\"interface\"`";
            return Err(entities::argument("`gg.set_volume`'s bus", expected, &bus));
        };
        let volume = entities::number_arg("`gg.set_volume`'s volume", "a number", &volume)? as f32;
        if !volume.is_finite() {
            let message = format!("`gg.set_volume`'s volume is a finite number, not {volume}");
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        let fade = fade_of("gg.set_volume", fade)?;
        shared.world.borrow_mut().set_volume(bus, volume, fade);
        Ok(())
    })
}

/// `gg.rumble(low, high, duration, player)`: [`World::rumble`](WorldRumble::rumble), for player 0
/// if none is given.
///
/// Like a sound, it never feeds the world, so a mod needs nothing to call it. The world's queue
/// holds only so many of a tick's, so a mod's needs no room either.
pub(super) fn rumble(
    _: &Lua,
    (low, high, duration, player): (Lua_, Lua_, Lua_, Lua_),
) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "shakes a gamepad")?;
        let low = entities::number_arg("`gg.rumble`'s low strength", "a number", &low)?;
        let high = entities::number_arg("`gg.rumble`'s high strength", "a number", &high)?;
        let seconds = entities::number_arg("`gg.rumble`'s duration", "a number", &duration)?;
        let bad = |message: String| fail(codes::SCRIPT_BAD_ARGUMENT, message);
        let duration = Duration::try_from_secs_f64(seconds).map_err(|_| {
            bad(format!(
                "`gg.rumble`'s duration is a number of seconds from 0, not {seconds}"
            ))
        })?;
        let player = match player {
            Lua_::Nil => 0,
            player => action::player_of(&player, "`gg.rumble`'s player")?,
        };
        let rumble = Rumble {
            low: low as f32,
            high: high as f32,
            duration,
        };
        if let Some(refused) = rumble.refused() {
            return Err(bad(refused));
        }
        shared.world.borrow_mut().rumble(player, rumble);
        Ok(())
    })
}

/// `gg.change_scene(scene)`: [`World::change_scene`], once the layer's tick returns.
///
/// A mod needs `write` of the whole world, because the change replaces every entity.
pub(super) fn change_scene(_: &Lua, scene: Lua_) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "changes the scene")?;
        let Lua_::String(scene) = scene else {
            let expected = "a scene file's path from the asset root";
            return Err(entities::argument(
                "`gg.change_scene`'s scene",
                expected,
                &scene,
            ));
        };
        let scene = scene.to_str()?;
        shared.needs(
            || Capability::Write(None),
            || {
                format!(
                    "changing the scene to {:?}, which replaces every entity,",
                    shown(scene.as_bytes())
                )
            },
        )?;
        let mut world = shared.world.borrow_mut();
        // The world holds the path until the tick has run.
        room::adds(shared, &world, |_, _| scene.len() as u64)?;
        world.change_scene(&scene);
        Ok(())
    })
}

/// `gg.set_time_scale(scale)`: [`World::set_time_scale`], so ticks run `scale` times as fast as
/// real time from the next frame on.
///
/// A mod needs `write` of the whole world, because the scale paces every script's ticks.
pub(super) fn set_time_scale(_: &Lua, scale: Lua_) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "sets the time scale")?;
        let what = "`gg.set_time_scale`'s scale";
        let scale = entities::number_arg(what, "a number", &scale)?;
        if scale.is_nan() {
            let message = format!("{what} is a number, not NaN");
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        shared.needs(
            || Capability::Write(None),
            || "setting the time scale, which paces every script's ticks,".to_owned(),
        )?;
        shared.world.borrow_mut().set_time_scale(scale as f32);
        Ok(())
    })
}

/// `gg.time_scale()`: [`World::time_scale`].
///
/// It's refused in a chunk, which runs again where the scale may differ. A mod needs nothing,
/// because its own ticks run at the scale anyway.
pub(super) fn time_scale(_: &Lua, (): ()) -> mlua::Result<f64> {
    shared(|shared| {
        entities::ticking(shared, "reads the time scale")?;
        Ok(f64::from(shared.world.borrow().time_scale()))
    })
}

/// `gg.srgb(r, g, b, a?)`: linear RGBA, as a vector, from a color in sRGB such as a design's, each
/// channel from 0 to 1 ([`gg_core::math::srgb`]). Alpha is 1 if not given, and isn't encoded.
///
/// Fails with `script.bad_argument` for a channel that isn't a number.
pub(super) fn srgb(_: &Lua, (r, g, b, a): (Lua_, Lua_, Lua_, Lua_)) -> mlua::Result<Vector> {
    let channel = |what: &str, value: &Lua_| {
        entities::number_arg(what, "a number from 0 to 1", value).map(|x| x as f32)
    };
    let alpha = match a {
        Lua_::Nil => 1.0,
        a => channel("`gg.srgb`'s alpha", &a)?,
    };
    let color = gg_core::math::srgb(
        channel("`gg.srgb`'s red", &r)?,
        channel("`gg.srgb`'s green", &g)?,
        channel("`gg.srgb`'s blue", &b)?,
        alpha,
    );
    Ok(Vector::new(color.x, color.y, color.z, color.w))
}

/// `gg.hex(text)`: linear RGBA, as a vector, from a hex color as CSS writes it, in sRGB: `#rgb`,
/// `#rgba`, `#rrggbb` or `#rrggbbaa` ([`gg_core::math::hex`]).
///
/// Fails with `script.bad_argument` for anything else.
pub(super) fn hex(_: &Lua, text: Lua_) -> mlua::Result<Vector> {
    let Lua_::String(text) = &text else {
        return Err(entities::argument(
            "`gg.hex`'s color",
            "a hex color's text",
            &text,
        ));
    };
    let text = text.to_string_lossy();
    let Some(color) = gg_core::math::hex(&text) else {
        // A mod's text could be as long as its VM's memory.
        let shown: String = text.chars().take(32).collect();
        let message = format!(
            "`gg.hex`'s color is `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` in hex digits, not \
             {shown:?}"
        );
        return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
    };
    Ok(Vector::new(color.x, color.y, color.z, color.w))
}

/// The least absolute component an axis needs. Below it, a rotation's axis is no direction.
const AXIS_LEAST: f32 = 1e-6;

/// `axis` of `gg.quat.from_axis_angle`'s rotation by `angle` radians, as a unit vector.
///
/// The axis is scaled by its largest component first, so huge components don't overflow as its
/// length is found.
///
/// # Errors
///
/// `script.bad_argument` for:
///
/// - an axis with a non-finite component, or with none past [`AXIS_LEAST`],
/// - a non-finite angle.
pub(super) fn unit_axis(axis: Vec3, angle: f64) -> mlua::Result<Vec3> {
    let refuse = |message: String| fail(codes::SCRIPT_BAD_ARGUMENT, message);
    if !angle.is_finite() {
        return Err(refuse(format!(
            "`gg.quat.from_axis_angle`'s angle is a finite number of radians, not {angle}"
        )));
    }
    if !axis.is_finite() {
        return Err(refuse(format!(
            "`gg.quat.from_axis_angle`'s axis is a vector of finite components, not {axis}"
        )));
    }
    let largest = axis.abs().max_element();
    if largest < AXIS_LEAST {
        return Err(refuse(format!(
            "`gg.quat.from_axis_angle`'s axis is a direction, not {axis}, which is as good as zero"
        )));
    }
    Ok((axis / largest).normalize())
}
