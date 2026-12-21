//! A bounded reading of one entity across consecutive simulation ticks.

use gg_api::{
    Edges, Failure, Maximum, ObservationEnd, Observe, Observed, ObservedField, SampleTick,
};
use gg_diag::About;
use serde_json::Number;

use super::{Subject, bad_params, failure};
use crate::codes;
use crate::ecs::ScalarField;
use crate::reflect::Value;
use crate::{Entity, EntityId, World};

/// Keeps one accumulator per field. No tick needs an allocation or a lookup by name.
pub(crate) struct Sampler {
    id: EntityId,
    entity: Entity,
    serial: u64,
    scene: u64,
    start: u64,
    tick: u64,
    fields: Vec<Field>,
    reason: ObservationEnd,
}

struct Field {
    name: String,
    path: ScalarField,
    stop_on_rise: bool,
    summary: ObservedField,
    /// Return f32s with the same shortest decimal as `get`, after all comparisons.
    narrow: bool,
}

impl Sampler {
    pub(crate) fn start(world: &World, request: Observe, tick: u64) -> Result<Self, Failure> {
        let _zone = gg_core::zone!();
        request
            .validate()
            .map_err(|what| bad_params("observe", what))?;
        let id = Subject::of(&request.entity)
            .resolve(world)
            .map_err(|error| failure(&error))?;
        let entity = super::world::found(world, id)?;
        let mut fields = Vec::with_capacity(request.fields.len());
        for name in request.fields {
            let (component, field) = name.split_once('.').expect("validated field");
            let path = ScalarField::resolve(world, component, field)
                .map_err(|error| field_error(&error, id, &name))?;
            let value = path
                .read(world, entity)
                .map_err(|error| field_error(&error, id, &name))?;
            let stop_on_rise = request
                .until
                .as_ref()
                .is_some_and(|until| until.rising_edge == name);
            let narrow = matches!(value, Value::F32(_));
            let summary = match value {
                Value::Bool(initial) => ObservedField::Bool {
                    initial,
                    last: initial,
                    rising: Edges::default(),
                    falling: Edges::default(),
                },
                _ if stop_on_rise => {
                    return Err(bad_params(
                        "observe",
                        format!("until.rising_edge needs a bool, but `{name}` is a number"),
                    ));
                }
                value => {
                    let initial = number(value, id, &name, tick)?;
                    ObservedField::Number {
                        initial: initial.clone(),
                        last: initial.clone(),
                        max: Maximum {
                            value: initial,
                            when: SampleTick { tick, elapsed: 0 },
                        },
                    }
                }
            };
            fields.push(Field {
                name,
                path,
                stop_on_rise,
                summary,
                narrow,
            });
        }
        Ok(Self {
            id,
            entity,
            serial: world.serial(),
            scene: world.scene_changes(),
            start: tick,
            tick,
            fields,
            reason: ObservationEnd::Limit,
        })
    }

    /// Takes the reading after a tick. True means the stop condition held on this tick.
    pub(crate) fn sample(&mut self, world: &World, tick: u64) -> Result<bool, Failure> {
        if self.tick.checked_add(1) != Some(tick)
            || self.serial != world.serial()
            || self.scene != world.scene_changes()
        {
            return Err(Failure::new(
                codes::API_OBSERVATION_CHANGED,
                format!(
                    "expected a consecutive tick after {} in the same world and scene, got {tick}",
                    self.tick
                ),
            ));
        }
        if world.id(self.entity) != Some(self.id) {
            return Err(Failure::new(
                codes::API_OBSERVATION_CHANGED,
                format!(
                    "observed entity {} disappeared or was replaced at tick {tick}",
                    self.id
                ),
            )
            .with_about(About::default().entity(self.id.get())));
        }
        let when = SampleTick {
            tick,
            elapsed: tick - self.start,
        };
        for field in &mut self.fields {
            let value = field
                .path
                .read(world, self.entity)
                .map_err(|error| field_error(&error, self.id, &field.name))?;
            match &mut field.summary {
                ObservedField::Bool {
                    last,
                    rising,
                    falling,
                    ..
                } => {
                    let Value::Bool(next) = value else {
                        unreachable!("the field's type is unchanged")
                    };
                    if *last != next {
                        let edge = if next { rising } else { falling };
                        edge.count += 1;
                        edge.first.get_or_insert(when);
                        *last = next;
                        if next && field.stop_on_rise {
                            self.reason = ObservationEnd::RisingEdge;
                        }
                    }
                }
                ObservedField::Number { last, max, .. } => {
                    *last = number(value, self.id, &field.name, tick)?;
                    // Integers at either end of the 64-bit range can differ by less than one f64 unit.
                    let higher = match (last.as_i128(), max.value.as_i128()) {
                        (Some(a), Some(b)) => a > b,
                        _ => last.as_f64() > max.value.as_f64(),
                    };
                    if higher {
                        *max = Maximum {
                            value: last.clone(),
                            when,
                        };
                    }
                }
            }
        }
        self.tick = tick;
        Ok(self.reason == ObservationEnd::RisingEdge)
    }

    pub(crate) fn finish(self) -> Observed {
        Observed {
            id: self.id.to_string(),
            start: self.start,
            ticks: self.tick,
            elapsed: self.tick - self.start,
            reason: self.reason,
            fields: self.fields.into_iter().map(Field::finish).collect(),
        }
    }
}

impl Field {
    fn finish(mut self) -> (String, ObservedField) {
        if self.narrow
            && let ObservedField::Number { initial, last, max } = &mut self.summary
        {
            for number in [initial, last, &mut max.value] {
                let value = number.as_f64().expect("a widened f32") as f32;
                let text = serde_json::to_string(&value).expect("a finite f32");
                *number = text.parse().expect("JSON number");
            }
        }
        (self.name, self.summary)
    }
}

fn field_error(error: &gg_core::Error, id: EntityId, name: &str) -> Failure {
    let (component, path) = name.split_once('.').expect("validated field");
    Failure::new(
        error.code(),
        format!("can't sample `{name}` of {id}: {error:#}"),
    )
    .with_about(
        About::default()
            .entity(id.get())
            .component(component)
            .field(path),
    )
}

fn number(value: Value, id: EntityId, name: &str, tick: u64) -> Result<Number, Failure> {
    match value {
        Value::Int(n) => Some(n.into()),
        Value::UInt(n) => Some(n.into()),
        Value::F32(n) => Number::from_f64(n.into()),
        Value::F64(n) => Number::from_f64(n),
        _ => unreachable!("resolved a numeric field"),
    }
    .ok_or_else(|| {
        let message = format!("non-finite number at tick {tick}");
        field_error(
            &gg_core::Error::new(gg_world::codes::REFLECT_OUT_OF_RANGE, message),
            id,
            name,
        )
    })
}

#[cfg(test)]
mod tests {
    use gg_api::Until;
    use serde_json::json;

    use super::*;
    use crate::{Name, Transform};

    const Y: &str = "Transform.translation.y";
    const ON: &str = "Motion.grounded";

    #[derive(Clone, crate::Component)]
    struct Motion {
        grounded: bool,
        counter: u64,
    }

    #[test]
    fn observations_keep_the_first_peak_and_stop_on_a_new_rise_without_allocating() {
        let mut world = World::default();
        let entity = world.spawn((
            Name("Hero".into()),
            Transform::IDENTITY,
            Motion {
                grounded: true,
                counter: u64::MAX - 1,
            },
        ));
        let request = Observe {
            entity: "Hero".into(),
            fields: [ON, Y, "Motion.counter", "Transform.scale.y"]
                .map(String::from)
                .into(),
            until: Some(Until {
                rising_edge: ON.into(),
            }),
        };
        let mut sampler = Sampler::start(&world, request, 20).expect("fields resolved");
        // The same entity moves to another table and loses its name.
        world.remove::<Name>(entity).expect("alive");
        world.register::<crate::Sprite>().expect("unrelated type");
        for (tick, height, grounded) in [
            (21, 1.0, true),
            (22, 3.0, false),
            (23, 3.0, false),
            (24, 0.0, true),
        ] {
            let transform = world.get_mut::<Transform>(entity).expect("transform");
            transform.translation.y = height;
            transform.scale.y = 0.1;
            let motion = world.get_mut::<Motion>(entity).expect("motion");
            motion.grounded = grounded;
            motion.counter = u64::MAX;
            let (allocations, stop) = crate::allocations::counted(|| sampler.sample(&world, tick));
            assert_eq!(allocations, 0);
            assert_eq!(stop, Ok(tick == 24));
        }
        let observed = sampler.finish();
        let wire = serde_json::to_value(&observed).expect("JSON");
        assert_eq!(wire["id"], world.id(entity).expect("alive").to_string());
        assert_eq!(wire["start"], 20);
        assert_eq!(wire["ticks"], 24);
        assert_eq!(wire["elapsed"], 4);
        assert_eq!(wire["reason"], "rising_edge");
        let fields = &wire["fields"];
        assert_eq!(
            fields[ON],
            json!({
                "initial": true, "last": true,
                "falling": {"count": 1, "first": {"tick": 22, "elapsed": 2}},
                "rising": {"count": 1, "first": {"tick": 24, "elapsed": 4}}
            })
        );
        assert_eq!(
            fields[Y],
            json!({"initial": 0.0, "last": 0.0,
            "max": {"value": 3.0, "tick": 22, "elapsed": 2}})
        );
        assert_eq!(fields["Motion.counter"]["max"]["value"], u64::MAX);
        assert_eq!(fields["Transform.scale.y"]["last"], 0.1);
        assert_eq!(fields["Transform.scale.y"]["max"]["elapsed"], 0);
        assert_eq!(
            serde_json::from_value::<Observed>(wire).expect("read"),
            observed
        );
    }

    #[test]
    fn observations_refuse_invalid_paths_and_interruptions() {
        let mut world = World::default();
        let entity = world.spawn(Transform::IDENTITY);
        let request = Observe {
            entity: world.id(entity).expect("alive").to_string(),
            fields: vec![Y.into()],
            until: None,
        };
        let start = |request| Sampler::start(&world, request, 4);
        let invalid = |request| start(request).err().expect("refused").code;
        for fields in [
            Vec::new(),
            vec![Y.into(); 9],
            vec![Y.into(), Y.into()],
            vec!["Transform".into()],
            vec![format!("{Y}{}", "x".repeat(256))],
        ] {
            assert_eq!(
                invalid(Observe {
                    fields,
                    ..request.clone()
                }),
                "api.bad_params"
            );
        }
        assert_eq!(
            invalid(Observe {
                until: Some(Until {
                    rising_edge: Y.into()
                }),
                ..request.clone()
            }),
            "api.bad_params"
        );
        assert_eq!(
            invalid(Observe {
                fields: vec!["Transform.translation".into()],
                ..request.clone()
            }),
            "reflect.wrong_kind"
        );
        let mut moved = start(request.clone()).expect("started");
        let failed = moved.sample(&world.clone(), 5).expect_err("another world");
        assert_eq!(failed.code, "api.observation_changed");
        let mut skipped = start(request.clone()).expect("started");
        assert_eq!(
            skipped.sample(&world, 6).expect_err("gap").code,
            "api.observation_changed"
        );
        let mut missing = start(request).expect("started");
        world.despawn(entity).expect("alive");
        world.spawn(Transform::IDENTITY);
        assert_eq!(
            missing.sample(&world, 5).expect_err("gone").code,
            "api.observation_changed"
        );
    }

    #[test]
    fn a_script_redeclaration_invalidates_its_sampled_field_indices() {
        use crate::ecs::Kind;

        let mut world = World::default();
        let field = |name: &'static str| (name.into(), Kind::Bool, Value::Bool(false));
        let ty = world
            .declare("Switch", "", vec![field("on")])
            .expect("declared");
        let entity = world.spawn(Name("Lamp".into()));
        world.add_default(entity, "Switch").expect("added");
        let request = Observe {
            entity: "Lamp".into(),
            fields: vec!["Switch.on".into()],
            until: Some(Until {
                rising_edge: "Switch.on".into(),
            }),
        };
        let mut sampler = Sampler::start(&world, request, 10).expect("started");
        assert_eq!(sampler.sample(&world, 11), Ok(false));
        world
            .redeclare(ty, "", vec![field("other"), field("on")])
            .expect("redeclared");
        let failure = sampler.sample(&world, 12).expect_err("moved field");
        assert_eq!(failure.code, "reflect.bad_path");
        assert!(failure.message.contains("Switch.on"));
    }
}
