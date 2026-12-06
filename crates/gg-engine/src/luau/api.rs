//! The rest of what scripts call: `print`, `tostring`, casts, paths, tweens, clips, params,
//! sounds, music and volumes.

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
use super::{Shared, denied, entities, room, shared, shown};
use crate::animation::{PLAY_BYTES, PLAYER_BYTES};
use crate::audio::{Bus, QUEUED_BYTES, SoundOptions};
use crate::grant::Capability;
use crate::reflect::{Reflect, Value};
use crate::{
    AnimationPlayer, CastShape, Curve, Ease, Hit3D, ParamValue, Place, Playback, Ray, Rewind,
    Tween, TweenValue, World,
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

/// `gg.cast_ray(origin, direction, distance, exclude)`: [`World::cast_ray`].
pub(super) fn cast_ray(_: &Lua, args: CastArgs) -> mlua::Result<CastHit> {
    cast(args, |world, ray| world.cast_ray(ray))
}

/// `gg.cast_sphere(radius, origin, direction, distance, exclude)`: [`World::cast_shape`] of a
/// sphere.
pub(super) fn cast_sphere(_: &Lua, (radius, args): (f64, CastArgs)) -> mlua::Result<CastHit> {
    let shape = CastShape::Sphere {
        radius: radius as f32,
    };
    cast(args, |world, ray| {
        world.cast_shape(shape, Quat::IDENTITY, ray)
    })
}

/// `gg.cast_box(size, rotation, origin, direction, distance, exclude)`: [`World::cast_shape`] of a
/// turned box.
pub(super) fn cast_box(
    _: &Lua,
    (size, rotation, args): (Vector, Vector, CastArgs),
) -> mlua::Result<CastHit> {
    let shape = CastShape::Box {
        size: vec3_of(size),
    };
    cast(args, |world, ray| {
        world.cast_shape(shape, quat_of(rotation), ray)
    })
}

/// `gg.cast_capsule(height, radius, rotation, origin, direction, distance, exclude)`:
/// [`World::cast_shape`] of a capsule upright along its Y, turned.
pub(super) fn cast_capsule(
    _: &Lua,
    (height, radius, rotation, args): (f64, f64, Vector, CastArgs),
) -> mlua::Result<CastHit> {
    let shape = CastShape::Capsule {
        height: height as f32,
        radius: radius as f32,
    };
    cast(args, |world, ray| {
        world.cast_shape(shape, quat_of(rotation), ray)
    })
}

/// What `run` hits with the cast `args` give.
///
/// A mod needs `read` of the whole world, because where each collider is tells of every entity
/// with one.
fn cast(
    (origin, direction, distance, exclude): CastArgs,
    run: impl FnOnce(&World, Ray) -> Option<Hit3D>,
) -> mlua::Result<CastHit> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(None),
            || "a cast, which reads where every collider is,".to_owned(),
        )?;
        let mut ray = Ray::new(vec3_of(origin).as_dvec3(), vec3_of(direction));
        if let Some(distance) = distance {
            ray = ray.within(distance as f32);
        }
        if let Some(exclude) = exclude.filter(|&data| bits(data) != 0) {
            ray = ray.excluding(entity_of(exclude)?);
        }
        let world = shared.world.borrow();
        Ok(match run(&world, ray) {
            Some(hit) => (
                Lua_::LightUserData(handle(hit.entity.to_bits())),
                Lua_::Vector(vector3_of(hit.point.as_vec3())),
                Lua_::Vector(vector3_of(hit.normal)),
                Lua_::Number(f64::from(hit.distance)),
            ),
            None => (Lua_::Nil, Lua_::Nil, Lua_::Nil, Lua_::Nil),
        })
    })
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
            code = "script.names",
            name = &*crate::cut(&text, 64),
            "The scripts gave more than {NAMES} names to calls that take one, so each call naming \
             one past them allocates its text. Names built as the game runs, such as \
             `\"Wave \" .. n`, each take one; a script's reload lets them go"
        );
    }
    Ok(text)
}

/// `gg.find_path(from, to)`: [`World::find_path`]'s corners as an array of vectors, or nil.
///
/// A mod needs `read` of the whole world, because the navmesh tells where every static collider
/// is.
pub(super) fn find_path(lua: &Lua, (from, to): (Vector, Vector)) -> mlua::Result<Lua_> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(None),
            || "a path, which reads where every static collider is,".to_owned(),
        )?;
        let mut world = shared.world.borrow_mut();
        let Some(corners) = world.find_path(vec3_of(from), vec3_of(to)) else {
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

/// `gg.carve(at, radius, with)`: [`carve_tiles`](crate::carve_tiles) at `at`'s x and y, putting
/// `with`, a space by default, in place of each solid tile. Returns how many it replaced.
///
/// Fails with `script.bad_argument` for a `with` that isn't one character.
pub(super) fn carve(
    _: &Lua,
    (at, radius, with): (Vector, f64, Option<String>),
) -> mlua::Result<u32> {
    shared(|shared| {
        entities::ticking(shared, "carves tiles")?;
        let mut chars = with.as_deref().unwrap_or(" ").chars();
        let (Some(with), None) = (chars.next(), chars.next()) else {
            let with = with.as_deref().map(|with| shown(with.as_bytes()));
            let message = format!("`gg.carve`'s with is one character, not {with:?}");
            return Err(mlua::Error::external(Error::new(
                "script.bad_argument",
                message,
            )));
        };
        shared.needs(
            || Capability::Write(Some("TileMap".to_owned())),
            || "carving, which changes every `TileMap`'s tiles,".to_owned(),
        )?;
        needs_tile_worlds(shared, true, "carving")?;
        let at = Vec2::new(at.x(), at.y());
        let mut world = shared.world.borrow_mut();
        // Tile maps' tiles grow by `with`'s bytes past those it replaces, and tile worlds keep
        // edits.
        let radius = radius as f32;
        room::adds(shared, &world, |world, _| {
            crate::tile_map::carve_bytes(world, at, radius, with)
        })?;
        Ok(crate::carve_tiles(&mut world, at, radius, with))
    })
}

/// `gg.tile(at)`: [`world_tile`](crate::world_tile) at `at`'s x and y, as a one-character
/// string, or nil where no map's rows reach.
pub(super) fn tile(_: &Lua, at: Vector) -> mlua::Result<Option<String>> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("TileMap".to_owned())),
            || "reading a tile, which reads `TileMap`s,".to_owned(),
        )?;
        needs_tile_worlds(shared, false, "reading a tile")?;
        let at = Vec2::new(at.x(), at.y());
        let world = shared.world.borrow();
        Ok(crate::world_tile(&world, at).map(String::from))
    })
}

/// `gg.floor(at)`: [`world_floor`](crate::world_floor) at `at`'s x and y, as a one-character
/// string, or nil where none is laid.
pub(super) fn floor(_: &Lua, at: Vector) -> mlua::Result<Option<String>> {
    shared(|shared| {
        needs_tile_worlds(shared, false, "reading a floor")?;
        let at = DVec2::new(f64::from(at.x()), f64::from(at.y()));
        let world = shared.world.borrow();
        Ok(crate::world_floor(&world, at).map(String::from))
    })
}

/// `gg.set_floor(at, symbol)`: [`set_world_floor`](crate::set_world_floor) at `at`'s x and y,
/// taking the floor up for nil. Returns whether the tile world changed.
///
/// Fails with `script.bad_argument` for a `symbol` that isn't one character.
pub(super) fn set_floor(_: &Lua, (at, symbol): (Vector, Option<String>)) -> mlua::Result<bool> {
    shared(|shared| {
        entities::ticking(shared, "lays floors")?;
        let symbol = match symbol {
            Some(symbol) => Some(one_character("gg.set_floor", &symbol)?),
            None => None,
        };
        needs_tile_worlds(shared, true, "laying a floor")?;
        let at = DVec2::new(f64::from(at.x()), f64::from(at.y()));
        let mut world = shared.world.borrow_mut();
        // A floor laid where none is adds an edit. One taken up, or laid over another, adds none,
        // so it passes in a full world.
        room::adds(shared, &world, |world, _| {
            crate::tile_world::set_world_floor_bytes(world, at, symbol)
        })?;
        Ok(crate::set_world_floor(&mut world, at, symbol))
    })
}

/// `gg.fits(at, columns, rows)`: [`world_fits`](crate::world_fits) at `at`'s x and y.
pub(super) fn fits(_: &Lua, (at, columns, rows): (Vector, u32, u32)) -> mlua::Result<bool> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("TileMap".to_owned())),
            || "fitting a footprint, which reads `TileMap`s,".to_owned(),
        )?;
        needs_tile_worlds(shared, false, "fitting a footprint")?;
        let at = Vec2::new(at.x(), at.y());
        let world = shared.world.borrow();
        Ok(crate::world_fits(&world, at, [columns, rows]))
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
            Err(mlua::Error::external(Error::new(
                "script.bad_argument",
                message,
            )))
        }
    }
}

/// `gg.set_tile(at, symbol)`: [`set_world_tile`](crate::set_world_tile) at `at`'s x and y.
/// Returns whether the map changed.
///
/// Fails with `script.bad_argument` for a `symbol` that isn't one character.
pub(super) fn set_tile(_: &Lua, (at, symbol): (Vector, String)) -> mlua::Result<bool> {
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
        // A map's row grows by its spaces up to the tile and the symbol's bytes past those it
        // replaces, and a tile world keeps an edit where the tile holds none.
        room::adds(shared, &world, |world, _| {
            crate::tile_map::set_world_tile_bytes(world, at, symbol)
        })?;
        Ok(crate::set_world_tile(&mut world, at, symbol))
    })
}

/// `gg.sand(at)`: [`world_sand`](crate::world_sand) at `at`'s x and y: the name of the material
/// there, or nil where no `Sand` grid's cells reach.
pub(super) fn sand(_: &Lua, at: Vector) -> mlua::Result<Option<String>> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("Sand".to_owned())),
            || "reading sand, which reads `Sand` grids,".to_owned(),
        )?;
        let at = Vec2::new(at.x(), at.y());
        let world = shared.world.borrow();
        Ok(crate::world_sand(&world, at).map(String::from))
    })
}

/// `gg.paint_sand(at, radius, material, over)`: [`paint_sand`](crate::paint_sand) at `at`'s x and
/// y. Returns how many cells changed.
///
/// Fails with `script.bad_argument` for a radius that isn't a finite number of at least 0.
pub(super) fn paint_sand(
    _: &Lua,
    (at, radius, material, over): (Vector, f64, String, Option<String>),
) -> mlua::Result<u32> {
    shared(|shared| {
        entities::ticking(shared, "paints sand")?;
        if !radius.is_finite() || radius < 0.0 {
            let message =
                format!("`gg.paint_sand`'s radius is a finite number of at least 0, not {radius}");
            return Err(mlua::Error::external(Error::new(
                "script.bad_argument",
                message,
            )));
        }
        shared.needs(
            || Capability::Write(Some("Sand".to_owned())),
            || "painting sand, which changes every `Sand` grid's cells,".to_owned(),
        )?;
        let at = Vec2::new(at.x(), at.y());
        let mut world = shared.world.borrow_mut();
        let over = over.as_deref();
        Ok(crate::paint_sand(
            &mut world,
            at,
            radius as f32,
            &material,
            over,
        ))
    })
}

/// `gg.strike(at, radius, damage, knockback, by)`: [`strike_swarm`](crate::strike_swarm) at
/// `at`'s x and y. Returns how many swarmers it hit.
///
/// Fails with `script.bad_argument` for a radius, damage or knockback that isn't a finite number
/// of at least 0.
pub(super) fn strike(
    _: &Lua,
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
            return Err(mlua::Error::external(Error::new(
                "script.bad_argument",
                message,
            )));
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
        // Each swarmer hit that has `events` is sent `SwarmHit`, which the world keeps until it's
        // received: a mod's strike counts them before it strikes.
        room::adds(shared, &world, |world, _| {
            let sent = crate::horde::strike_events(world, at, radius as f32);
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

/// `gg.nearest_swarmer(at, within)`: [`nearest_swarmer`](crate::nearest_swarmer) to `at`'s x and
/// y, within `within` units, or anywhere without; nil for none.
pub(super) fn nearest_swarmer(_: &Lua, (at, within): (Vector, Option<f64>)) -> mlua::Result<Lua_> {
    shared(|shared| {
        shared.needs(
            || Capability::Read(Some("Swarmer2D".to_owned())),
            || "finding the nearest swarmer, which reads where swarmers are,".to_owned(),
        )?;
        let at = Vec2::new(at.x(), at.y());
        let within = within.map_or(f32::INFINITY, |within| within as f32);
        let world = shared.world.borrow();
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
pub(super) fn tween(_: &Lua, (entity, key, to, duration, options): TweenArgs) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "starts tweens")?;
        let entity = entities::entity_arg("`gg.tween`'s entity", entity)?;
        let duration = match duration {
            Lua_::Number(x) => x,
            Lua_::Integer(n) => n as f64,
            other => {
                let what = "`gg.tween`'s duration";
                return Err(entities::argument(what, "a number of seconds", &other));
            }
        };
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
        let id = missing(field)?;
        let reached = world.field_at(entity, id, field.index);
        let from = reached.map_err(|error| reaching(&world, entity, field, &error))?;
        let bad_argument =
            |message: String| mlua::Error::external(Error::new("script.bad_argument", message));
        let bad_option =
            |message: String| mlua::Error::external(Error::new("script.bad_option", message));
        // A `Rewind`'s seconds say how many copies of the world it keeps, which the world's room
        // counts as a mod writes them. A tween would write them as the world steps, past the count.
        // The engine's other counts read only integers, text and handles, which tweens don't ease
        // (`Component::made_bytes`).
        if shared.held.is_some() && world.component::<Rewind>() == Some(id) {
            return Err(bad_argument(format!(
                "a mod doesn't tween `{component}.{name}`: a `Rewind`'s seconds keep copies of the \
                 world, which its room counts as they're written"
            )));
        }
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
        room::adds(shared, &world, |_, _| {
            TWEEN_BYTES + (component.len() + name.len()) as u64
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
            let player = if held { 0 } else { PLAYER_BYTES };
            (player + PLAY_BYTES).saturating_add(clip.len() as u64)
        })?;
        let played = world.play(entity, &clip, fade.unwrap_or(0.0) as f32);
        played.map_err(|error| {
            let message = format!(
                "can't play clip {:?} on entity {}: {error:#}",
                shown_clip(),
                named(&world, entity)
            );
            mlua::Error::external(Error::new(error.code(), message))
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
            mlua::Error::external(Error::new(error.code(), message))
        })?;
        shared
            .animating
            .set(Some("a state machine's parameter change"));
        Ok(())
    })
}

/// `gg.play_sound(name, at, options)`: [`World::play_named`] from `at`.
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
    let bad = |message: String| mlua::Error::external(Error::new("script.bad_option", message));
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
    let what = format!("`{call}`'s fade");
    let seconds = match seconds {
        Lua_::Nil => return Ok(Duration::ZERO),
        Lua_::Number(x) => x,
        Lua_::Integer(n) => n as f64,
        other => return Err(entities::argument(&what, "a number of seconds", &other)),
    };
    Duration::try_from_secs_f64(seconds).map_err(|_| {
        let message = format!("{what} is a number of seconds from 0, not {seconds}");
        mlua::Error::external(Error::new("script.bad_argument", message))
    })
}

/// `gg.play_music(name, fade)`: [`World::play_music_named`], or silence for nil.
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

/// `gg.set_volume(bus, volume, fade)`: [`World::set_volume`] of the bus named `main`, `music` or
/// `sounds`.
///
/// What plays never feeds the world, so a mod needs nothing to set a volume.
pub(super) fn set_volume(_: &Lua, (bus, volume, fade): (Lua_, Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        entities::ticking(shared, "sets volumes")?;
        let named = bus
            .as_string()
            .and_then(|bus| Bus::named(&bus.to_str().ok()?));
        let Some(bus) = named else {
            let expected = "`\"main\"`, `\"music\"` or `\"sounds\"`";
            return Err(entities::argument("`gg.set_volume`'s bus", expected, &bus));
        };
        let volume = match volume {
            Lua_::Number(x) => x as f32,
            Lua_::Integer(n) => n as f32,
            other => {
                let what = "`gg.set_volume`'s volume";
                return Err(entities::argument(what, "a number", &other));
            }
        };
        if !volume.is_finite() {
            let message = format!("`gg.set_volume`'s volume is a finite number, not {volume}");
            return Err(mlua::Error::external(Error::new(
                "script.bad_argument",
                message,
            )));
        }
        let fade = fade_of("gg.set_volume", fade)?;
        shared.world.borrow_mut().set_volume(bus, volume, fade);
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
        let scale = match scale {
            Lua_::Number(x) => x,
            Lua_::Integer(n) => n as f64,
            other => return Err(entities::argument(what, "a number", &other)),
        };
        if scale.is_nan() {
            let message = format!("{what} is a number, not NaN");
            return Err(mlua::Error::external(Error::new(
                "script.bad_argument",
                message,
            )));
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
    let channel = |name: &str, value: Lua_| match value {
        Lua_::Number(x) => Ok(x as f32),
        Lua_::Integer(n) => Ok(n as f32),
        other => {
            let what = format!("`gg.srgb`'s {name}");
            Err(entities::argument(&what, "a number from 0 to 1", &other))
        }
    };
    let alpha = match a {
        Lua_::Nil => 1.0,
        a => channel("alpha", a)?,
    };
    let [r, g, b] = [("red", r), ("green", g), ("blue", b)];
    let color = gg_core::math::srgb(
        channel(r.0, r.1)?,
        channel(g.0, g.1)?,
        channel(b.0, b.1)?,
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
        return Err(mlua::Error::external(Error::new(
            "script.bad_argument",
            message,
        )));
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
    let refuse =
        |message: String| mlua::Error::external(Error::new("script.bad_argument", message));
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
