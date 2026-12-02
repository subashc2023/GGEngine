//! Tweens: components' fields eased from one value to another over a time.

use std::f32::consts::PI;
use std::mem;

use gg_core::math::{DVec3, Quat, Vec2, Vec3, Vec4, libm};
use gg_core::{Error, Result};
use tracing::warn;

use super::Playback;
use crate::ecs::ComponentId;
use crate::reflect::{self, Value};
use crate::{Component, Entity, Reflect, Tick, World};

/// Fields of its entity's components, each eased from one value to another by a [`Tween`].
///
/// [`step_animation`](super::step_animation) steps them in list order. Each tween sets its field
/// as its time says, unless the field already holds that value. So a tween at rest leaves
/// the component's rows unmarked. A tween played once leaves the list at its end, with its field
/// at its end.
///
/// A tween that can't set its field is warned of (`tween.failed`) and left out. It can't set its
/// field when the entity lacks the component, or when the field refuses the value, such as one
/// past its bounds that an overshooting curve reaches.
///
/// Scenes list tweens. Code and scripts start them with [`World::tween`] and `gg.tween`. These give
/// the entity a `Tweens` if it has none, and replace a tween of the same field.
///
/// A tween of a kinematic body's `Transform`, such as a lift's, moves the body as its velocity
/// would at the next step of physics. So the body carries and pushes what it meets
/// ([`BodyType::Kinematic`](crate::BodyType::Kinematic)).
#[derive(Clone, Debug, Default, PartialEq, Component)]
pub struct Tweens(pub Vec<Tween>);

/// Eases `field` of the entity's `component` from `from` to `to` over `duration` seconds, shaped
/// by `curve` and `ease`, then as `playback` says.
///
/// `field` is a field such as `Transform`'s `translation`, or one component of a vector field,
/// such as `translation.y` or a `Sprite`'s `color.w` (alpha). `from` and `to` take the field's
/// kind: a number, a vector of its size, or a rotation (shortest way, steady rate). They take a
/// number for a vector's component. A field of another kind refuses them.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Tween {
    /// The component type's name, as scenes name it.
    pub component: String,
    /// The field's name, or the name and a vector's component, such as `translation.y`.
    pub field: String,
    /// The field's start, of the kind it holds.
    pub from: TweenValue,
    /// The field's end, of the kind it holds.
    pub to: TweenValue,
    /// Seconds from `from` to `to`. At 0 the field is at `to` at once.
    #[reflect(min = 0.0, default = 1.0)]
    pub duration: f32,
    /// The shape of the way from `from` to `to`.
    pub curve: Curve,
    /// Which end of the way the curve shapes: the start, the end, or both.
    pub ease: Ease,
    /// Plays once (leaving the list at its end), loops, or goes back and forth.
    pub playback: Playback,
    /// Seconds still to wait before it starts. Each tick takes from it until 0, and the field is
    /// left as it is meanwhile. The tick that ends the wait gives `time` what it has left over.
    #[reflect(min = 0.0)]
    pub delay: f32,
    /// Seconds played since the delay. Each tick advances it, and looping wraps it within a round.
    #[reflect(min = 0.0)]
    pub time: f32,
}

impl Tween {
    /// A straight-line tween of `component`'s `field` from `from` to `to` over `duration` seconds,
    /// played once from now.
    ///
    /// Set the rest as fields: `Tween { curve: Curve::Back, ..Tween::new(..) }`.
    pub fn new(
        component: &str,
        field: &str,
        from: impl Into<TweenValue>,
        to: impl Into<TweenValue>,
        duration: f32,
    ) -> Self {
        Self {
            component: component.to_owned(),
            field: field.to_owned(),
            from: from.into(),
            to: to.into(),
            duration,
            curve: Curve::Linear,
            ease: Ease::InOut,
            playback: Playback::Once,
            delay: 0.0,
            time: 0.0,
        }
    }

    /// How far along the tween is at its time, from 0 to 1 by its playback, and whether it
    /// has ended. It wraps its time within a round as it loops. Only a tween played once
    /// ends.
    fn progress(&mut self) -> (f32, bool) {
        let duration = self.duration;
        let once = self.playback == Playback::Once;
        if duration.is_nan() || duration <= 0.0 {
            return (1.0, once);
        }
        match self.playback {
            Playback::Once if self.time >= duration => (1.0, true),
            Playback::Once => (self.time / duration, false),
            Playback::Loop => {
                if self.time >= duration {
                    self.time %= duration;
                }
                (self.time / duration, false)
            }
            Playback::PingPong => {
                let round = 2.0 * duration;
                if self.time >= round {
                    self.time %= round;
                }
                let at = self.time / duration;
                (if at > 1.0 { 2.0 - at } else { at }, false)
            }
        }
    }

    /// Takes `dt` seconds from its delay, then advances its time by the rest, and sets `entity`'s
    /// field, found through `found`. Returns whether it has ended.
    fn step(
        &mut self,
        world: &mut World,
        entity: Entity,
        dt: f32,
        found: &mut Found,
    ) -> Result<bool> {
        let past = super::waited(&mut self.delay, dt);
        if self.delay > 0.0 {
            return Ok(false);
        }
        self.time += past;
        let (at, ended) = self.progress();
        let target = found.find(world, &self.component, &self.field)?;
        let eased = self.curve.eased(self.ease, at);
        target.set(world, entity, (&self.from, &self.to), eased)?;
        Ok(ended)
    }
}

/// What a [`Tween`] eases between: a value of the kind its field holds.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub enum TweenValue {
    /// For an `f32` or `f64` field, or a vector's component.
    Number(f64),
    Vec2(Vec2),
    /// For an `f32` or `f64` vector. Held in `f64`s so a tween far from the origin ends where it's
    /// told.
    Vec3(DVec3),
    Vec4(Vec4),
    /// For a rotation: a unit quaternion.
    Quat(Quat),
}

impl From<f32> for TweenValue {
    fn from(x: f32) -> Self {
        Self::Number(x.into())
    }
}

impl From<f64> for TweenValue {
    fn from(x: f64) -> Self {
        Self::Number(x)
    }
}

impl From<Vec2> for TweenValue {
    fn from(v: Vec2) -> Self {
        Self::Vec2(v)
    }
}

impl From<Vec3> for TweenValue {
    fn from(v: Vec3) -> Self {
        Self::Vec3(v.as_dvec3())
    }
}

impl From<DVec3> for TweenValue {
    fn from(v: DVec3) -> Self {
        Self::Vec3(v)
    }
}

impl From<Vec4> for TweenValue {
    fn from(v: Vec4) -> Self {
        Self::Vec4(v)
    }
}

impl From<Quat> for TweenValue {
    fn from(q: Quat) -> Self {
        Self::Quat(q)
    }
}

impl TweenValue {
    /// `value` as a tween's, or `None` for a kind a tween can't ease.
    pub fn of(value: &Value) -> Option<Self> {
        Some(match *value {
            Value::F32(x) => Self::Number(x.into()),
            Value::F64(x) => Self::Number(x),
            Value::Vec2(v) => Self::Vec2(v),
            Value::Vec3(v) => Self::Vec3(v.as_dvec3()),
            Value::DVec3(v) => Self::Vec3(v),
            Value::Vec4(v) => Self::Vec4(v),
            Value::Quat(q) => Self::Quat(q),
            _ => return None,
        })
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Number(_) => "Number",
            Self::Vec2(_) => "Vec2",
            Self::Vec3(_) => "Vec3",
            Self::Vec4(_) => "Vec4",
            Self::Quat(_) => "Quat",
        }
    }
}

/// The shape of a [`Tween`]'s way from start to end: Robert Penner's curves, like most tools have
/// them. The tween's [`Ease`] picks the end shaped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum Curve {
    /// A steady rate, at any ease.
    #[default]
    Linear,
    /// A quarter of a sine wave: gentle.
    Sine,
    /// The square of the time.
    Quad,
    /// The cube of the time: sharper.
    Cubic,
    /// Goes a little back past the start before going, or a little past the end before coming
    /// back.
    Back,
    /// Springs about the start or end, past both.
    Elastic,
    /// Bounces on the start or end, like a dropped ball.
    Bounce,
}

/// Which end of a [`Tween`]'s way its [`Curve`] shapes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum Ease {
    /// The start: sets off slowly.
    In,
    /// The end: comes to it slowly.
    Out,
    /// Both: the first half as `In`, the second as `Out`.
    #[default]
    InOut,
}

impl Curve {
    /// How far along a tween on this curve, eased at `ease`, is at `at`, from 0 at the start to 1
    /// at the end.
    ///
    /// It's 0 at 0 and before, and 1 at 1 and past. Between, `Back`, `Elastic` and `Bounce`
    /// overshoot 0 or 1.
    pub fn eased(self, ease: Ease, at: f32) -> f32 {
        if at.is_nan() || at <= 0.0 {
            return 0.0;
        }
        if at >= 1.0 {
            return 1.0;
        }
        match ease {
            Ease::In => self.ease_in(at),
            Ease::Out => 1.0 - self.ease_in(1.0 - at),
            Ease::InOut if at < 0.5 => self.ease_in(2.0 * at) / 2.0,
            Ease::InOut => 1.0 - self.ease_in(2.0 - 2.0 * at) / 2.0,
        }
    }

    /// The curve eased in, at `at` from 0 to 1, as easings.net gives each.
    fn ease_in(self, at: f32) -> f32 {
        match self {
            Self::Linear => at,
            Self::Sine => 1.0 - libm::cosf(at * PI / 2.0),
            Self::Quad => at * at,
            Self::Cubic => at * at * at,
            Self::Back => {
                const C1: f32 = 1.70158;
                (C1 + 1.0) * at * at * at - C1 * at * at
            }
            Self::Elastic => {
                let wave = libm::sinf((10.0 * at - 10.75) * (2.0 * PI / 3.0));
                -libm::exp2f(10.0 * at - 10.0) * wave
            }
            Self::Bounce => 1.0 - bounce_out(1.0 - at),
        }
    }
}

/// A ball's bounces coming to rest at 1, at `at` from 0 to 1.
fn bounce_out(at: f32) -> f32 {
    const N: f32 = 7.5625;
    const D: f32 = 2.75;
    let (from, up) = if at < 1.0 / D {
        (0.0, 0.0)
    } else if at < 2.0 / D {
        (1.5 / D, 0.75)
    } else if at < 2.5 / D {
        (2.25 / D, 0.9375)
    } else {
        (2.625 / D, 0.984_375)
    };
    let at = at - from;
    N * at * at + up
}

/// Where a tween's field is: the component type, the field's index, and the vector component
/// eased, if any.
#[derive(Clone, Copy)]
struct Target {
    id: ComponentId,
    index: u32,
    part: Option<usize>,
}

impl Target {
    /// Finds `field` of `component` in `world`, as [`Tween`] names it. Allocates only to fail.
    ///
    /// Fails with `reflect.unknown_type` if there's no such component type. Fails with
    /// `reflect.no_field` if the type has no such field, or the field has no such vector component.
    fn find(world: &World, component: &str, field: &str) -> Result<Self> {
        let Some(id) = world.component_named(component) else {
            return Err(Error::new(
                "reflect.unknown_type",
                format!("there's no component type `{component}`"),
            ));
        };
        let (name, part) = match field.split_once('.') {
            Some((name, part)) => (name, Some(part)),
            None => (field, None),
        };
        let fields = world.fields_of(id);
        let Some(index) = fields.iter().position(|of| of.name == name) else {
            let names = reflect::list(fields.iter().map(|of| &of.name));
            return Err(Error::new(
                "reflect.no_field",
                format!("`{component}` has no field `{name}`; its fields are {names}"),
            ));
        };
        let part = match part {
            None => None,
            Some(part) => {
                let size = match fields[index].ty {
                    reflect::Type::Vec2 => 2,
                    reflect::Type::Vec3 | reflect::Type::DVec3 => 3,
                    reflect::Type::Vec4 => 4,
                    _ => 0,
                };
                let at = reflect::COMPONENTS[..size]
                    .iter()
                    .position(|&of| of == part);
                Some(at.ok_or_else(|| {
                    Error::new(
                        "reflect.no_field",
                        format!(
                            "`{component}.{name}` has no component `{part}`: a tween eases one of \
                             a vector's, `x` to `w`, as many as it has"
                        ),
                    )
                })?)
            }
        };
        let index = u32::try_from(index).expect("a type's fields number fewer than u32's");
        Ok(Self { id, index, part })
    }

    /// Whether it is where `field` of `component` is, in `world`, by comparing names only.
    fn is(&self, world: &World, component: &str, field: &str) -> bool {
        let (name, part) = match field.split_once('.') {
            Some((name, part)) => (name, Some(part)),
            None => (field, None),
        };
        let part_is = match (self.part, part) {
            (None, None) => true,
            (Some(at), Some(part)) => reflect::COMPONENTS[at] == part,
            _ => false,
        };
        part_is
            && world.component_name(self.id) == component
            && (world.fields_of(self.id).get(self.index as usize)).is_some_and(|of| of.name == name)
    }

    /// Sets `entity`'s field to `eased` of the way `between` a tween's ends, unless the field holds
    /// that already. Allocates only to fail.
    ///
    /// Fails like [`World::field_to_set`], such as for an entity without the component or a value
    /// outside the field's bounds. Fails with `reflect.wrong_kind` for ends of another kind than
    /// the field.
    fn set(
        &self,
        world: &mut World,
        entity: Entity,
        between: (&TweenValue, &TweenValue),
        eased: f32,
    ) -> Result<()> {
        let held = world.field_at(entity, self.id, self.index)?.to_value();
        let value = eased_value(&held, self.part, between, eased)?;
        if value != held {
            let field = world.field_to_set(entity, self.id, self.index, Some(&value))?;
            field.set_value(&value)?;
        }
        Ok(())
    }
}

/// The value a field holding `held` takes `eased` of the way `between` a tween's ends.
///
/// If the tween eases one vector component, only `part` changes. Components go along a straight
/// line, exactly at either end at 0 and 1. A rotation goes along the shortest arc at a steady rate.
///
/// Fails with `reflect.wrong_kind` for ends of another kind than the field holds.
fn eased_value(
    held: &Value,
    part: Option<usize>,
    (from, to): (&TweenValue, &TweenValue),
    eased: f32,
) -> Result<Value> {
    let (t, t64) = (eased, f64::from(eased));
    Ok(match (*from, *to, held, part) {
        (TweenValue::Number(a), TweenValue::Number(b), _, _) => {
            let x = a * (1.0 - t64) + b * t64;
            match (held, part) {
                (Value::F32(_), None) => Value::F32(x as f32),
                (Value::F64(_), None) => Value::F64(x),
                (&Value::Vec2(mut v), Some(i)) => {
                    v[i] = x as f32;
                    Value::Vec2(v)
                }
                (&Value::Vec3(mut v), Some(i)) => {
                    v[i] = x as f32;
                    Value::Vec3(v)
                }
                (&Value::Vec4(mut v), Some(i)) => {
                    v[i] = x as f32;
                    Value::Vec4(v)
                }
                (&Value::DVec3(mut v), Some(i)) => {
                    v[i] = x;
                    Value::DVec3(v)
                }
                _ => return Err(unlike(held, part, from, to)),
            }
        }
        (TweenValue::Vec2(a), TweenValue::Vec2(b), Value::Vec2(_), None) => {
            Value::Vec2(a * (1.0 - t) + b * t)
        }
        (TweenValue::Vec3(a), TweenValue::Vec3(b), Value::Vec3(_), None) => {
            Value::Vec3((a * (1.0 - t64) + b * t64).as_vec3())
        }
        (TweenValue::Vec3(a), TweenValue::Vec3(b), Value::DVec3(_), None) => {
            Value::DVec3(a * (1.0 - t64) + b * t64)
        }
        (TweenValue::Vec4(a), TweenValue::Vec4(b), Value::Vec4(_), None) => {
            Value::Vec4(a * (1.0 - t) + b * t)
        }
        (TweenValue::Quat(a), TweenValue::Quat(b), Value::Quat(_), None) => Value::Quat(match t {
            0.0 => a,
            1.0 => b,
            t => a.slerp(b, t).normalize(),
        }),
        _ => return Err(unlike(held, part, from, to)),
    })
}

/// The error for a tween from `from` to `to` that can't ease a field holding `held` (`part` of it,
/// for a vector component).
fn unlike(held: &Value, part: Option<usize>, from: &TweenValue, to: &TweenValue) -> Error {
    let holds = match part {
        Some(_) => "a number, one of a vector's components",
        None => reflect::kind(held),
    };
    Error::new(
        "reflect.wrong_kind",
        format!(
            "the tween goes from a {} to a {}, where the field holds {holds}: a tween's ends are \
             a Number for a number, a Vec2, a Vec3 or a Vec4 for a vector of its size, and a Quat \
             for a rotation",
            from.kind(),
            to.kind()
        ),
    )
}

impl World {
    /// Starts `tween` on `entity` in its [`Tweens`].
    ///
    /// The tween replaces a tween of the same field, or else is appended. The `Tweens` is created
    /// if there is none.
    ///
    /// Starts nothing and fails with:
    ///
    /// - `ecs.no_entity` if `entity` isn't alive;
    /// - what the tween's first step would fail with: `reflect.unknown_type`,
    ///   `reflect.missing_component` or `reflect.no_field` for a field it hasn't, and
    ///   `reflect.wrong_kind` for ends of another kind than the field;
    /// - `reflect.out_of_range` for a duration that is negative or NaN, like a scene's is refused.
    pub fn tween(&mut self, entity: Entity, tween: Tween) -> Result<()> {
        if tween.duration.is_nan() || tween.duration < 0.0 {
            return Err(Error::new(
                "reflect.out_of_range",
                format!(
                    "a tween's duration is 0 or more seconds, not {}",
                    tween.duration
                ),
            ));
        }
        let target = Target::find(self, &tween.component, &tween.field)?;
        let held = self.field_at(entity, target.id, target.index)?.to_value();
        eased_value(&held, target.part, (&tween.from, &tween.to), 0.0)?;
        let Some(Tweens(tweens)) = self.get_mut::<Tweens>(entity) else {
            return self.insert(entity, Tweens(vec![tween]));
        };
        let same = |of: &Tween| of.component == tween.component && of.field == tween.field;
        match tweens.iter_mut().find(|of| same(of)) {
            Some(of) => *of = tween,
            None => tweens.push(tween),
        }
        Ok(())
    }
}

/// The targets a tick's tweens found last, so tweens of a field already found compare names
/// instead of searching.
///
/// It lives for one tick, during which the world's types don't change.
#[derive(Default)]
struct Found {
    targets: [Option<Target>; 8],
    /// The entry the next search replaces, round and round.
    next: usize,
}

impl Found {
    /// Finds `field` of `component` in `world`, as [`Target::find`] does and fails.
    fn find(&mut self, world: &World, component: &str, field: &str) -> Result<Target> {
        let known = self.targets.iter().flatten();
        if let Some(&target) = known.into_iter().find(|t| t.is(world, component, field)) {
            return Ok(target);
        }
        let target = Target::find(world, component, field)?;
        self.targets[self.next] = Some(target);
        self.next = (self.next + 1) % self.targets.len();
        Ok(target)
    }
}

/// Advances each tween a tick and sets its field, in query order over entities and list order
/// within an entity. Tweens that end leave. Tweens that fail are warned of and leave.
pub(super) fn step(world: &mut World) {
    let dt = Tick::DT.as_secs_f32();
    let mut found = Found::default();
    let mut entities = world.take_list();
    entities.extend(world.query::<(Entity, &Tweens)>().map(|(entity, _)| entity));
    for &entity in &entities {
        // Taken out while they set fields, then put back.
        let mut tweens = match world.get_mut::<Tweens>(entity) {
            Some(Tweens(tweens)) => mem::take(tweens),
            None => continue,
        };
        tweens.retain_mut(|tween| match tween.step(world, entity, dt, &mut found) {
            Ok(ended) => !ended,
            Err(error) => {
                let id = world.id(entity).expect("listed alive");
                let (component, field) = (&tween.component, &tween.field);
                warn!(
                    code = "tween.failed",
                    entity = %id,
                    component,
                    field,
                    "Entity {id}'s tween of `{component}.{field}` stops: {error:#}"
                );
                false
            }
        });
        if let Some(Tweens(left)) = world.get_mut::<Tweens>(entity) {
            *left = tweens;
        }
    }
    world.keep_list(entities);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Sprite, Transform};

    /// Steps `world`'s tweens `ticks` times.
    fn run(world: &mut World, ticks: usize) {
        for _ in 0..ticks {
            step(world);
        }
    }

    fn transform(world: &World, entity: Entity) -> Transform {
        *world.get::<Transform>(entity).expect("placed")
    }

    /// A tick's tweens find each field once, and each finds its own: another vector component,
    /// another field or another type is found apart, also past the targets kept.
    #[test]
    fn tweens_find_each_field_they_name() {
        let mut world = World::default();
        world.spawn((Transform::IDENTITY, Sprite::default()));
        let mut found = Found::default();
        let fields = [
            ("Transform", "translation.x"),
            ("Transform", "translation.y"),
            ("Transform", "translation"),
            ("Transform", "scale.z"),
            ("Transform", "rotation"),
            ("Sprite", "color.w"),
            ("Sprite", "color"),
            ("Sprite", "color.x"),
            ("Transform", "scale"),
            ("Transform", "scale.x"),
        ];
        for _ in 0..2 {
            for (component, field) in fields {
                let got = found.find(&world, component, field).expect("a field");
                let want = Target::find(&world, component, field).expect("a field");
                let (got, want) = (
                    (got.id, got.index, got.part),
                    (want.id, want.index, want.part),
                );
                assert_eq!(got, want, "{component}.{field}");
            }
        }
        assert!(found.find(&world, "Transform", "translation.q").is_err());
        assert!(found.find(&world, "Nothing", "translation").is_err());
    }

    /// A tween played once moves its field steadily and exactly from start to end over its
    /// seconds, then leaves the list. A waiting tween leaves the field alone until its time comes.
    #[test]
    fn a_tween_moves_its_field_to_its_end_and_leaves() {
        let mut world = World::default();
        let entity = world.spawn(Transform::IDENTITY);
        let tween = Tween::new(
            "Transform",
            "translation",
            Vec3::ZERO,
            Vec3::new(4.0, 2.0, 0.0),
            1.0,
        );
        world.tween(entity, tween).expect("a field of a vector");
        run(&mut world, 32);
        let half = transform(&world, entity).translation;
        assert_eq!(half, DVec3::new(2.0, 1.0, 0.0));
        run(&mut world, 32);
        assert_eq!(
            transform(&world, entity).translation,
            DVec3::new(4.0, 2.0, 0.0)
        );
        assert_eq!(world.get::<Tweens>(entity), Some(&Tweens(Vec::new())));
        let waiting = Tween {
            delay: 0.5,
            ..Tween::new("Transform", "translation.y", 0.0, 1.0, 0.5)
        };
        world.tween(entity, waiting).expect("a vector's component");
        run(&mut world, 31);
        assert_eq!(transform(&world, entity).translation.y, 2.0, "waiting");
        run(&mut world, 17);
        let moved = transform(&world, entity).translation;
        assert_eq!(moved, DVec3::new(4.0, 0.5, 0.0), "the rest left as it was");
    }

    /// A tuple struct's field is named by its index, `0`. A vector's component follows the index,
    /// as in `0.x`.
    #[test]
    fn a_tuple_struct_s_field_tweens_by_its_index() {
        use crate::Tint;
        use gg_core::math::Vec4;

        let mut world = World::default();
        let entity = world.spawn(Tint(Vec4::ONE));
        let tint = |world: &World| world.get::<Tint>(entity).expect("tinted").0;
        let part = Tween::new("Tint", "0.x", 1.0, 0.0, 1.0);
        world.tween(entity, part).expect("a vector's component");
        run(&mut world, 32);
        assert_eq!(tint(&world), Vec4::new(0.5, 1.0, 1.0, 1.0));
        let whole = Tween::new("Tint", "0", Vec4::ONE, Vec4::new(0.0, 0.0, 0.0, 1.0), 1.0);
        world.tween(entity, whole).expect("a vector");
        run(&mut world, 64);
        assert_eq!(tint(&world), Vec4::new(0.0, 0.0, 0.0, 1.0));
        let lacking = Tween::new("Tint", "1", 0.0, 1.0, 1.0);
        let error = world.tween(entity, lacking).expect_err("a field it lacks");
        assert_eq!(error.code(), "reflect.no_field");
        assert!(error.to_string().contains("its fields are `0`"), "{error}");
    }

    /// A translation 1,000 km out tweens in `f64`. It lands halfway between two points 20 cm apart,
    /// to the micrometer, where `f32` would be 6 mm off.
    #[test]
    fn a_far_translation_tweens_in_f64() {
        let mut world = World::default();
        let entity = world.spawn(Transform::IDENTITY);
        let [from, to] = [0.3, 0.5].map(|x| DVec3::new(1.0e6 + x, -1.0e6, 0.0));
        let tween = Tween::new("Transform", "translation", from, to, 1.0);
        world.tween(entity, tween).expect("a field of a vector");
        run(&mut world, 32);
        let half = transform(&world, entity).translation;
        let want = DVec3::new(1.0e6 + 0.4, -1.0e6, 0.0);
        assert!(half.abs_diff_eq(want, 1e-6), "{half}");
    }

    /// Loops restart and ping-pongs come back, both within a round. A rotation turns the shortest
    /// way. A sprite's alpha fades, and only its alpha.
    #[test]
    fn loops_ping_pongs_rotations_and_components_go_as_they_say() {
        let mut world = World::default();
        let entity = world.spawn((Transform::IDENTITY, Sprite::default()));
        let turn = Quat::from_rotation_y(PI / 2.0);
        let tweens = [
            Tween {
                playback: Playback::Loop,
                ..Tween::new("Transform", "scale.x", 1.0, 2.0, 0.5)
            },
            Tween {
                playback: Playback::PingPong,
                ..Tween::new("Sprite", "color.w", 1.0, 0.0, 0.5)
            },
            Tween::new("Transform", "rotation", Quat::IDENTITY, turn, 1.0),
        ];
        for tween in tweens {
            world.tween(entity, tween).expect("fields of their kinds");
        }
        run(&mut world, 16);
        assert_eq!(transform(&world, entity).scale.x, 1.5);
        let alpha = |world: &World| world.get::<Sprite>(entity).expect("a sprite").color;
        assert_eq!(alpha(&world), Vec4::new(1.0, 1.0, 1.0, 0.5));
        // A quarter of the way: a quarter of the turn.
        let quarter = Quat::from_rotation_y(PI / 8.0);
        assert!(transform(&world, entity).rotation.angle_between(quarter) < 1e-3);
        run(&mut world, 24);
        // 40 ticks, 0.625 s: the loop a quarter into round two, the ping-pong a quarter back.
        assert_eq!(transform(&world, entity).scale.x, 1.25);
        assert_eq!(alpha(&world).w, 0.25);
        run(&mut world, 64 * 10);
        let tweens = &world.get::<Tweens>(entity).expect("tweens").0;
        assert_eq!(tweens.len(), 2, "the rotation's ended");
        assert!(tweens.iter().all(|tween| (0.0..1.0).contains(&tween.time)));
        assert_eq!(
            transform(&world, entity).rotation,
            turn,
            "at its end exactly"
        );
    }

    /// Each curve starts at 0 and ends at 1 exactly, at every ease.
    ///
    /// - `Back` goes back past its start easing in, and past its end easing out.
    /// - `Elastic` goes past its end easing out.
    /// - `Bounce` stays within 0 and 1 easing out, and lands three times before it rests.
    #[test]
    fn curves_start_at_0_end_at_1_and_overshoot_where_they_should() {
        let curves = [
            Curve::Linear,
            Curve::Sine,
            Curve::Quad,
            Curve::Cubic,
            Curve::Back,
            Curve::Elastic,
            Curve::Bounce,
        ];
        for curve in curves {
            for ease in [Ease::In, Ease::Out, Ease::InOut] {
                assert_eq!(curve.eased(ease, 0.0), 0.0, "{curve:?} {ease:?}");
                assert_eq!(curve.eased(ease, 1.0), 1.0, "{curve:?} {ease:?}");
                assert_eq!(curve.eased(ease, f32::NAN), 0.0, "{curve:?} {ease:?}");
                let middle = curve.eased(ease, 0.5);
                assert!(
                    (-0.5..=1.5).contains(&middle),
                    "{curve:?} {ease:?}: {middle}"
                );
            }
        }
        assert_eq!(Curve::Linear.eased(Ease::In, 0.25), 0.25);
        assert_eq!(Curve::Quad.eased(Ease::In, 0.5), 0.25);
        assert_eq!(Curve::Quad.eased(Ease::Out, 0.5), 0.75);
        assert_eq!(Curve::Cubic.eased(Ease::InOut, 0.25), 0.0625);
        assert!(Curve::Back.eased(Ease::In, 0.2) < 0.0);
        assert!(Curve::Back.eased(Ease::Out, 0.8) > 1.0);
        assert!(Curve::Elastic.eased(Ease::Out, 0.1) > 1.0);
        let bounced = (1..100).map(|i| Curve::Bounce.eased(Ease::Out, i as f32 / 100.0));
        assert!(bounced.clone().all(|at| (0.0..=1.0).contains(&at)));
        // Three landings before rest.
        let bounced: Vec<f32> = bounced.collect();
        let landings = bounced.windows(3).filter(|w| w[1] > w[0] && w[1] > w[2]);
        assert_eq!(landings.count(), 3);
    }

    /// A tween of a field it can't set is refused at the start. A tween that comes to fail while
    /// stepping, such as when its entity lost the component, is warned of and leaves. The others
    /// go on. A field already at the value leaves the component's rows unmarked.
    #[test]
    fn tweens_that_cant_set_their_fields_are_refused_or_leave() {
        let mut world = World::default();
        let entity = world.spawn((Transform::IDENTITY, Sprite::default()));
        let refused = |tween: Tween, code: &str| {
            let mut world = World::default();
            let entity = world.spawn((Transform::IDENTITY, Sprite::default()));
            let error = world.tween(entity, tween).expect_err("refused");
            assert_eq!(error.code(), code, "{error:#}");
        };
        refused(
            Tween::new("Nothing", "x", 0.0, 1.0, 1.0),
            "reflect.unknown_type",
        );
        refused(
            Tween::new("Transform", "size", 0.0, 1.0, 1.0),
            "reflect.no_field",
        );
        refused(
            Tween::new("Transform", "scale.q", 0.0, 1.0, 1.0),
            "reflect.no_field",
        );
        refused(
            Tween::new("Transform", "rotation.x", 0.0, 1.0, 1.0),
            "reflect.no_field",
        );
        refused(
            Tween::new("Transform", "scale", 0.0, 1.0, 1.0),
            "reflect.wrong_kind",
        );
        refused(
            Tween::new("Sprite", "sampler", 0.0, 1.0, 1.0),
            "reflect.wrong_kind",
        );
        let starts = [
            Tween::new("Sprite", "color.x", 1.0, 0.0, 1.0),
            Tween::new("Transform", "translation.x", 0.0, 1.0, 1.0),
        ];
        for tween in starts {
            world.tween(entity, tween).expect("fields it has");
        }
        run(&mut world, 4);
        world.remove::<Sprite>(entity).expect("alive");
        run(&mut world, 4);
        let tweens = &world.get::<Tweens>(entity).expect("tweens").0;
        assert_eq!(tweens.len(), 1);
        assert_eq!(tweens[0].field, "translation.x");
        assert_eq!(transform(&world, entity).translation.x, 0.125);
        // The same field replaces the other tween.
        let again = Tween::new("Transform", "translation.x", 5.0, 5.0, 1.0);
        world.tween(entity, again).expect("a field it has");
        assert_eq!(world.get::<Tweens>(entity).expect("tweens").0.len(), 1);
        run(&mut world, 1);
        let marked = |world: &World| {
            let id = world.component::<Transform>().expect("registered");
            let tables = world.tables().iter();
            let mut rows = tables.filter_map(|table| {
                let row = table.entities().iter().position(|&of| of == entity)?;
                Some(table.changed(id).expect("it has one").row(row))
            });
            rows.next().expect("alive")
        };
        let at = marked(&world);
        run(&mut world, 4);
        assert_eq!(marked(&world), at, "at rest");
    }
}
