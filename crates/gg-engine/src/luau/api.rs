//! The rest of what scripts call: `print`, `tostring`, casts, paths, tweens, clips, params,
//! sounds.

use std::fmt::Write as _;
use std::sync::Arc;

use gg_core::Error;
use gg_core::math::{Quat, Vec2, Vec3, Vec4};
use mlua::{Function, LightUserData, Lua, LuaString, Value as Lua_, Vector};
use tracing::{info, warn};

#[cfg(doc)]
use super::Mods;
use super::fields::{
    bits, entity_of, field_of, handle, missing, named, quat_of, reaching, vec3_of, vector3_of,
};
use super::{Shared, denied, entities, shared};
use crate::grant::Capability;
use crate::reflect::{Reflect, Value};
use crate::{
    CastShape, Curve, Ease, Hit3D, ParamValue, Place, Playback, Ray, Tween, TweenValue, World,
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
        let mut end = PRINTED.min(line.len());
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        write!(line, " [cut at {PRINTED} bytes of {bytes}]").expect("a string takes any text");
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
/// first name past the limit warns `script.names`, once until the next chunk runs.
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
            name = &*text,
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

/// What a script gives `gg.tween`: the entity, its field's handle, the target, the duration in
/// seconds and the options table, if any.
type TweenArgs = (Lua_, Lua_, Lua_, Lua_, Lua_);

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
        if !field.writes {
            let what = format!("tweening `{component}.{name}`");
            let capability = format!("write:{component}");
            return Err(denied(&capability, &what));
        }
        shared.needs(
            || Capability::Write(Some("Tweens".to_owned())),
            || format!("tweening `{component}.{name}`, which its entity's `Tweens` holds,"),
        )?;
        let mut world = shared.world.borrow_mut();
        let reached = world.field_at(entity, missing(field)?, field.index);
        let from = reached.map_err(|error| reaching(&world, entity, field, &error))?;
        let bad_argument =
            |message: String| mlua::Error::external(Error::new("script.bad_argument", message));
        let bad_option =
            |message: String| mlua::Error::external(Error::new("script.bad_option", message));
        let from = TweenValue::of(&from.to_value()).ok_or_else(|| {
            bad_argument(format!(
                "`{component}.{name}` isn't a number, a vector or a rotation, which tweens ease"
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
                let message = format!("`{component}.{name}` goes to a number, not a {got}");
                return Err(bad_argument(message));
            }
            (_, to) => {
                let got = to.type_name();
                let message = format!("`{component}.{name}` goes to a vector, not a {got}");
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
                let key = key.to_string_lossy();
                let named = |kind: &str| match &value {
                    Lua_::String(text) => {
                        Ok(Value::Variant(text.to_str()?.to_owned().into(), Vec::new()))
                    }
                    other => Err(bad_option(format!(
                        "a tween's `{key}` is the name of a {kind}, as a string, not a {}",
                        other.type_name()
                    ))),
                };
                let refused = |error: Error| bad_option(format!("a tween's `{key}`: {error:#}"));
                match &*key {
                    "curve" => {
                        tween.curve = Curve::from_value(&named("Curve")?).map_err(refused)?
                    }
                    "ease" => tween.ease = Ease::from_value(&named("Ease")?).map_err(refused)?,
                    "playback" => {
                        tween.playback =
                            Playback::from_value(&named("Playback")?).map_err(refused)?;
                    }
                    "delay" => match value {
                        Lua_::Number(x) => tween.delay = x as f32,
                        Lua_::Integer(n) => tween.delay = n as f32,
                        ref other => {
                            return Err(bad_option(format!(
                                "a tween's `delay` is a number of seconds, not a {}",
                                other.type_name()
                            )));
                        }
                    },
                    other => {
                        return Err(bad_option(format!(
                            "a tween has no `{other}`: its options are `curve`, `ease`, \
                             `playback` and `delay`"
                        )));
                    }
                }
            }
        }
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
        shared.needs(
            || Capability::Write(Some("AnimationPlayer".to_owned())),
            || format!("playing clip {clip:?}, which its root's `AnimationPlayer` holds,"),
        )?;
        let mut world = shared.world.borrow_mut();
        let played = world.play(entity, &clip, fade.unwrap_or(0.0) as f32);
        played.map_err(|error| {
            let message = format!(
                "can't play clip {clip:?} on entity {}: {error:#}",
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
                    name.display()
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
                    name.display(),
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
                "can't set parameter \"{name}\" of entity {}: {error:#}",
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

/// `gg.play_sound(name, at)`: [`World::play_named`] from `at`.
///
/// `at` is an entity, a point, or nowhere (nil or `gg.entity`). What plays never feeds the world,
/// so a mod needs nothing to play a sound.
pub(super) fn play_sound(_: &Lua, (name, at): (Lua_, Lua_)) -> mlua::Result<()> {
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
        let name = text_of(shared, &name)?;
        shared.world.borrow_mut().play_named(name, place);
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
                    &*scene
                )
            },
        )?;
        shared.world.borrow_mut().change_scene(&scene);
        Ok(())
    })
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
