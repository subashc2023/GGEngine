//! Machines that craft by mods' recipes: a [`Machine`] takes its recipe's inputs from a line,
//! crafts for the recipe's time at its power's satisfaction, and puts the outputs on a line.
//! [`step_machines`] steps them.

use gg_core::math::Vec4;
use tracing::warn;

use crate::ecs::{Without, Writable};
use crate::happenings::Happening;
use crate::{
    Asleep, Belt, Component, Data, DataValue, Entity, ItemLooks, Power, PowerNetwork, Reflect,
    Sprite, Tick, World, wake_due,
};

/// The most kinds of items a recipe takes, and the most it makes: a [`Machine`] holds a count of
/// each input in a slot.
pub const MACHINE_SLOTS: usize = 4;

/// The ticks a machine whose output is full waits before trying again.
const RETRY: u64 = 8;

/// A machine crafting a recipe of the mods' [`Data`]: it takes the recipe's inputs from the front
/// of its `input` line, crafts, and puts the recipe's outputs at the start of its `output` line.
///
/// - **Prototypes.** `kind` names a `machine` of the data, and `recipe` a `recipe`. A machine's
///   `recipes`, if listed, are those it may craft. docs/LUAU.md's data stage has their keys.
/// - **Inputs.** It takes one item a tick from its input's front: an input its recipe still needs,
///   for this craft or, while it crafts, the next. An item it doesn't need stays, blocking the
///   line. A recipe without inputs mines from nothing.
/// - **Time.** A craft takes the recipe's `time` over the machine's `speed`, in whole ticks, at
///   least 1. Through a [`Power`] on its entity, it draws the prototype's `power` while it crafts
///   and nothing otherwise, and a craft takes longer by its network's satisfaction as it starts,
///   at most 10 times.
/// - **Outputs.** At the craft's end, it puts the outputs at its output's start, in item name
///   order, while there's room. Without an output, it sinks them.
/// - **Sleeping.** It sleeps ([`Asleep`]) while it crafts, until its craft is done. Starved, it
///   sleeps until woken if its input's `wakes` names it, and otherwise tries again 8 ticks on. With
///   its output full, it tries again 8 ticks on.
/// - **Errors.** A machine whose kind or recipe isn't in the data, or whose kind doesn't craft its
///   recipe, warns (`machine.unknown`) and sleeps until woken.
/// - **Hooks.** A finished craft is heard by the machine's scripts' `crafted` hook in the next tick
///   (docs/LUAU.md).
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Machine {
    /// Its prototype: a `machine` of the data.
    pub kind: String,
    /// What it crafts: a `recipe` of the data.
    pub recipe: String,
    /// The line it takes from, if any.
    pub input: Option<Entity>,
    /// The line it puts on, if any.
    pub output: Option<Entity>,
    /// The items it holds toward a craft: a count for each of its recipe's inputs, in item name
    /// order.
    pub held: [u32; MACHINE_SLOTS],
    /// The tick its craft is done at, while it crafts or puts what it made.
    pub done_at: Option<u64>,
    /// How many of its craft's outputs it has put, once the craft is done.
    pub put: u32,
    /// How many crafts it has finished.
    pub made: u32,
}

impl Default for Machine {
    fn default() -> Self {
        Self {
            kind: String::new(),
            recipe: String::new(),
            input: None,
            output: None,
            held: [0; MACHINE_SLOTS],
            done_at: None,
            put: 0,
            made: 0,
        }
    }
}

impl Component for Machine {
    fn cleared() -> &'static [&'static str] {
        &["input", "output"]
    }

    fn heap_bytes(&self) -> usize {
        self.kind.capacity() + self.recipe.capacity()
    }
}

impl Writable for Machine {}

/// What a machine's prototype and recipe say, copied out of the data for one visit.
struct Plan {
    /// Its inputs' kinds and counts, in name order: `inputs` of them.
    takes: [(u32, u32); MACHINE_SLOTS],
    inputs: usize,
    /// Its outputs' kinds and counts, in name order: `outputs` of them.
    makes: [(u32, u32); MACHINE_SLOTS],
    outputs: usize,
    /// Seconds a craft takes at a speed of 1.
    time: f64,
    /// Its prototype's speed.
    speed: f64,
    /// Watts it draws as it crafts.
    power: u32,
}

impl Plan {
    /// The plan of `machine` in `data`, or why there's none.
    fn of(data: &Data, machine: &Machine) -> Result<Self, &'static str> {
        let prototype = data.get("machine", &machine.kind).ok_or("its kind")?;
        let recipe = data.get("recipe", &machine.recipe).ok_or("its recipe")?;
        if let Some(recipes) = prototype.get("recipes").and_then(DataValue::list)
            && !recipes
                .iter()
                .any(|name| name.text() == Some(machine.recipe.as_str()))
        {
            return Err("its kind's recipes");
        }
        let number = |key| prototype.get(key).and_then(DataValue::number);
        let mut plan = Self {
            takes: [(0, 0); MACHINE_SLOTS],
            inputs: 0,
            makes: [(0, 0); MACHINE_SLOTS],
            outputs: 0,
            time: recipe
                .get("time")
                .and_then(DataValue::number)
                .unwrap_or(1.0),
            speed: number("speed").unwrap_or(1.0),
            power: number("power").unwrap_or(0.0) as u32,
        };
        let side = |key, slots: &mut [(u32, u32); MACHINE_SLOTS]| -> Result<usize, &'static str> {
            let listed = recipe.get(key).and_then(DataValue::table);
            let mut count = 0;
            for (item, many) in listed.into_iter().flatten() {
                let kind = data.item_kind(item).ok_or("an item")?;
                slots[count] = (kind, many.number().unwrap_or(1.0) as u32);
                count += 1;
            }
            Ok(count)
        };
        plan.inputs = side("inputs", &mut plan.takes)?;
        plan.outputs = side("outputs", &mut plan.makes)?;
        Ok(plan)
    }

    /// The kind of its `at`th output item, counting each kind's count in name order.
    fn output(&self, mut at: u32) -> Option<u32> {
        for &(kind, count) in &self.makes[..self.outputs] {
            if at < count {
                return Some(kind);
            }
            at -= count;
        }
        None
    }

    /// How many items a craft makes.
    fn made(&self) -> u32 {
        self.makes[..self.outputs]
            .iter()
            .map(|&(_, count)| count)
            .sum()
    }
}

/// The entities [`step_machines`] visits, kept for its memory.
#[derive(Default)]
struct Busy(Vec<Entity>);

/// Empty: a copy grows its own memory.
impl Clone for Busy {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Steps every awake [`Machine`] once, by `data`'s prototypes: wakes those due ([`wake_due`]), then
/// has each finish its craft, take its inputs and start the next, in ID order. Returns how many
/// crafts finished.
///
/// Call it before [`step_belts`](crate::step_belts) and
/// [`step_networks`](crate::step_networks), as a factory's tick starts. It costs the machines
/// awake, never all of them, and steady ticks allocate nothing.
pub fn step_machines(world: &mut World, tick: Tick, data: &Data) -> usize {
    wake_due(world, tick);
    if world.component::<Machine>().is_none() {
        return 0;
    }
    let _zone = gg_core::zone!();
    if world.resource::<Busy>().is_none() {
        world.insert_resource(Busy::default());
    }
    let visited = world.resource_scope(|world, Busy(busy): &mut Busy| {
        busy.clear();
        let awake = world.query::<(Entity, &Machine, Without<Asleep>)>();
        busy.extend(awake.map(|(entity, ..)| entity));
        busy.sort_unstable_by_key(|&entity| world.id(entity));
        let visits = busy
            .iter()
            .map(|&entity| visit(world, entity, tick.number, data));
        visits.filter(|&finished| finished).count()
    });
    visited.expect("inserted")
}

/// One awake machine's tick at tick `now`. Returns whether a craft finished.
fn visit(world: &mut World, entity: Entity, now: u64, data: &Data) -> bool {
    let machine = world.get::<Machine>(entity).expect("busy");
    let plan = match Plan::of(data, machine) {
        Ok(plan) => plan,
        Err(what) => {
            let id = world.id(entity).expect("busy");
            let (kind, recipe) = (&machine.kind, &machine.recipe);
            warn!(
                code = "machine.unknown",
                entity = %id,
                kind = %kind,
                recipe = %recipe,
                "Entity {id}'s Machine of kind `{kind}` crafting `{recipe}` names what the mods' \
                 data doesn't hold ({what}), so it sleeps until woken"
            );
            draw(world, entity, 0);
            world.sleep(entity, None).expect("busy");
            return false;
        }
    };
    let (input, output) = (machine.input, machine.output);
    let (mut held, mut done_at, mut put) = (machine.held, machine.done_at, machine.put);
    let mut finished = false;
    // One input a tick, from the front, if the recipe still needs it: while it crafts too, for the
    // next craft.
    let front = input.and_then(|line| world.get::<Belt>(line)?.front());
    let needed = front.and_then(|kind| {
        let slots = plan.takes[..plan.inputs].iter().enumerate();
        slots
            .filter(|&(slot, &(takes, count))| takes == kind && held[slot] < count)
            .map(|(slot, _)| slot)
            .next()
    });
    if let (Some(slot), Some(line)) = (needed, input) {
        world.get_mut::<Belt>(line).and_then(Belt::take_front);
        held[slot] += 1;
    }
    if let Some(done) = done_at {
        if done > now {
            // Woken early, as by an item arriving: it sleeps on.
            world.get_mut::<Machine>(entity).expect("busy").held = held;
            world.sleep(entity, Some(done)).expect("busy");
            return false;
        }
        while put < plan.made() {
            let kind = plan.output(put).expect("counted");
            let room = match output {
                None => true,
                Some(line) => (world.get_mut::<Belt>(line)).is_none_or(|belt| belt.insert(0, kind)),
            };
            if !room {
                break;
            }
            put += 1;
        }
        if put < plan.made() {
            let machine = world.get_mut::<Machine>(entity).expect("busy");
            (machine.held, machine.put) = (held, put);
            draw(world, entity, 0);
            world.sleep(entity, Some(now + RETRY)).expect("busy");
            return false;
        }
        (done_at, put, finished) = (None, 0, true);
    }
    let ready = (plan.takes[..plan.inputs].iter().enumerate())
        .all(|(slot, &(_, count))| held[slot] >= count);
    let until = if ready {
        for (slot, &(_, count)) in plan.takes[..plan.inputs].iter().enumerate() {
            held[slot] -= count;
        }
        let share = share(world, entity, plan.power).max(0.1);
        let ticks = (plan.time / (f64::from(Tick::SECONDS) * plan.speed * share)).ceil();
        let done = now + (ticks as u64).max(1);
        done_at = Some(done);
        draw(world, entity, plan.power);
        Some(done)
    } else {
        draw(world, entity, 0);
        let wakes = input.and_then(|line| world.get::<Belt>(line)?.wakes);
        (wakes != Some(entity)).then_some(now + RETRY)
    };
    let machine = world.get_mut::<Machine>(entity).expect("busy");
    (machine.held, machine.done_at, machine.put) = (held, done_at, put);
    machine.made += u32::from(finished);
    world.sleep(entity, until).expect("busy");
    if finished {
        world.happened(Happening::Crafted { machine: entity });
    }
    finished
}

/// The share of `entity`'s ask its network would cover were it to draw `watts`: 1 without a
/// [`Power`] in a network.
///
/// Its network's sums are of the last [`step_networks`](crate::step_networks), which counted what
/// the entity draws now. So a machine that drew nothing while starved slows by its own draw too.
/// The sums are integers, so every platform divides alike.
fn share(world: &World, entity: Entity, watts: u32) -> f64 {
    let Some(power) = world.get::<Power>(entity) else {
        return 1.0;
    };
    let network = power
        .network
        .and_then(|network| world.get::<PowerNetwork>(network));
    let Some(network) = network else {
        return 1.0;
    };
    let asked =
        (network.consume - u64::from(power.consume).min(network.consume)) + u64::from(watts);
    if asked <= network.produce {
        1.0
    } else {
        network.produce as f64 / asked as f64
    }
}

/// Sets `entity`'s [`Power`] to draw `watts`, if it has one that draws otherwise.
fn draw(world: &mut World, entity: Entity, watts: u32) {
    if world
        .get::<Power>(entity)
        .is_some_and(|power| power.consume != watts)
    {
        world.get_mut::<Power>(entity).expect("a power").consume = watts;
    }
}

impl ItemLooks {
    /// Colors a sprite for each item of `data`, by kind: its `color`, or white. Sprites past the
    /// items go; each sprite's other fields stay.
    pub fn color_items(&mut self, data: &Data) {
        self.sprites.resize(data.items(), Sprite::default());
        for (kind, sprite) in self.sprites.iter_mut().enumerate() {
            let item = data
                .item_name(kind as u32)
                .and_then(|name| data.get("item", name));
            let color = item.and_then(|item| item.get("color")?.vector());
            sprite.color = color.map_or(Vec4::ONE, |color| color.extend(1.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::data::Prototype;
    use crate::{Transform, step_belts, step_networks};

    /// Data of ore, plates, a smelting recipe of `time` seconds taking 2 ore, a mining recipe, and
    /// machines: a smelter drawing 60 watts and a miner.
    fn data(time: f64) -> Data {
        let mut kinds: BTreeMap<String, BTreeMap<String, Prototype>> = BTreeMap::new();
        let mut put = |kind: &str, name: &str, values: &[(&str, DataValue)]| {
            let values = values
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()));
            let prototypes = kinds.entry(kind.to_owned()).or_default();
            prototypes.insert(name.to_owned(), values.collect());
        };
        let counts = |pairs: &[(&str, f64)]| {
            let pairs = pairs
                .iter()
                .map(|(item, count)| ((*item).to_owned(), DataValue::Number(*count)));
            DataValue::Table(pairs.collect())
        };
        let color = DataValue::Vector(gg_core::math::Vec3::new(1.0, 0.5, 0.0));
        put("item", "ore", &[("color", color)]);
        put("item", "plate", &[]);
        let smelt = [
            ("time", DataValue::Number(time)),
            ("inputs", counts(&[("ore", 2.0)])),
            ("outputs", counts(&[("plate", 1.0)])),
        ];
        put("recipe", "plate", &smelt);
        let mine = [
            ("time", DataValue::Number(0.125)),
            ("outputs", counts(&[("ore", 1.0)])),
        ];
        put("recipe", "ore", &mine);
        let recipes = DataValue::List(vec![DataValue::Text("plate".to_owned())]);
        put(
            "machine",
            "smelter",
            &[("power", DataValue::Number(60.0)), ("recipes", recipes)],
        );
        put("machine", "miner", &[("speed", DataValue::Number(2.0))]);
        Data::freeze(kinds)
    }

    /// A world of a miner putting ore on a line that feeds a smelter, which sinks its plates.
    fn factory() -> (World, Entity, Entity) {
        let mut world = World::default();
        let registered = world.register_all::<(Machine, Belt, Asleep, Power, PowerNetwork)>();
        registered
            .and_then(|()| world.register::<Transform>())
            .expect("described");
        let smelter = world.spawn(Machine {
            kind: "smelter".to_owned(),
            recipe: "plate".to_owned(),
            ..Machine::default()
        });
        let line = world.spawn(Belt {
            length: 512,
            wakes: Some(smelter),
            ..Belt::default()
        });
        world.get_mut::<Machine>(smelter).expect("spawned").input = Some(line);
        let miner = world.spawn(Machine {
            kind: "miner".to_owned(),
            recipe: "ore".to_owned(),
            output: Some(line),
            ..Machine::default()
        });
        (world, miner, smelter)
    }

    fn run(world: &mut World, data: &Data, ticks: u64) {
        for number in 0..ticks {
            step_machines(world, Tick { number }, data);
            step_belts(world);
            step_networks(world);
        }
    }

    /// A miner mines at its speed, and a smelter takes two ores a plate: every ore mined is on the
    /// line, held, or smelted.
    #[test]
    fn machines_craft_their_recipes_by_the_data() {
        let data = data(0.5);
        let (mut world, miner, smelter) = factory();
        run(&mut world, &data, 640);
        let machine = |entity| world.get::<Machine>(entity).expect("a machine");
        let (mined, smelted) = (machine(miner).made, machine(smelter).made);
        // The miner crafts in 4 ticks, 0.125 s at speed 2, then waits for room at the line's start:
        // an ore each 12 to 16 ticks. The smelter takes 32 ticks a plate, from tick 80, once its
        // first two ores have come 2 units at 2 a second; it takes ores while it crafts.
        assert!((14..=17).contains(&smelted), "{smelted}");
        // Every ore mined is on the line, held, or smelted: two a plate, crafted or crafting.
        let line = machine(smelter)
            .input
            .and_then(|line| world.get::<Belt>(line));
        let (on_line, held) = (line.expect("a line").len() as u32, machine(smelter).held[0]);
        let crafting = u32::from(machine(smelter).done_at.is_some());
        assert_eq!(mined, on_line + held + 2 * (smelted + crafting));
    }

    /// A craft's time grows as its network's satisfaction falls, and the machine draws its power
    /// only while it crafts.
    #[test]
    fn power_slows_a_craft_and_is_drawn_while_crafting() {
        let data = data(0.5);
        let mut smelted = Vec::new();
        for produce in [60, 30] {
            let (mut world, _, smelter) = factory();
            world
                .insert(
                    smelter,
                    Power {
                        consume: 0,
                        ..Power::default()
                    },
                )
                .expect("alive");
            let generator = world.spawn(Power {
                produce,
                ..Power::default()
            });
            world
                .insert(generator, Transform::default())
                .expect("alive");
            world.insert(smelter, Transform::default()).expect("alive");
            run(&mut world, &data, 640);
            let power = world.get::<Power>(smelter).expect("a power");
            let machine = world.get::<Machine>(smelter).expect("a machine");
            let crafting = machine.done_at.is_some() && machine.put == 0;
            assert_eq!(power.consume, if crafting { 60 } else { 0 });
            smelted.push(machine.made);
        }
        assert!(smelted[1] * 3 < smelted[0] * 2, "{smelted:?}");
    }

    /// A machine whose recipe isn't its kind's, or isn't in the data, warns and sleeps until woken.
    #[test]
    fn a_machine_of_what_the_data_lacks_warns_and_sleeps() {
        let logged = crate::testing::logged();
        let data = data(0.5);
        let (mut world, miner, smelter) = factory();
        world.get_mut::<Machine>(smelter).expect("alive").recipe = "ore".to_owned();
        world.get_mut::<Machine>(miner).expect("alive").kind = "drill".to_owned();
        run(&mut world, &data, 4);
        let asleep = |entity| world.get::<Asleep>(entity).copied();
        assert_eq!(
            (asleep(miner), asleep(smelter)),
            (Some(Asleep { until: None }), Some(Asleep { until: None }))
        );
        let codes: Vec<String> = logged
            .codes
            .try_iter()
            .filter(|code| !code.is_empty())
            .collect();
        assert_eq!(codes, ["machine.unknown"; 2]);
    }

    /// Items' looks take the data's colors, by kind.
    #[test]
    fn items_looks_take_the_data_s_colors() {
        let mut looks = ItemLooks::default();
        looks.color_items(&data(1.0));
        let colors: Vec<Vec4> = looks.sprites.iter().map(|sprite| sprite.color).collect();
        assert_eq!(colors, [Vec4::new(1.0, 0.5, 0.0, 1.0), Vec4::ONE]);
    }
}
