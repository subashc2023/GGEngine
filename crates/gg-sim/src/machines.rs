//! Machines that craft by mods' recipes.
//!
//! A [`Machine`] takes its recipe's inputs from a line, crafts for the recipe's time at its power's
//! satisfaction, and puts the outputs on a line. [`step_machines`] steps them.

use gg_core::math::Vec4;
use gg_world::WorldInternal;
use tracing::warn;

use crate::codes;
use crate::ecs::{ComponentId, Writable, marked_since};
use crate::happenings::{Happening, WorldHappenings};
use crate::sleep::{Due, Wheel};
use crate::{
    Asleep, Belt, Component, Data, DataValue, Entity, EntityId, ItemLooks, Power, PowerNetwork,
    Reflect, Sprite, Tick, World, wake_due,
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
/// - **Resting.** It rests in its own `asleep` while it crafts, until its craft is done. Starved,
///   it rests until woken if its input's `wakes` names it, and otherwise tries again 8 ticks on.
///   With its output full, it tries again 8 ticks on. Its rest is a field, not an [`Asleep`]
///   component, so resting moves no row between tables. [`World::wake`](crate::WorldSleep::wake)
///   wakes it, and an [`Asleep`] component holds it asleep besides, as on any entity.
/// - **Errors.** A machine whose kind or recipe isn't in the data, or whose kind doesn't craft its
///   recipe, warns (`machine.unknown`) and rests until woken.
/// - **Hooks.** A finished craft is heard by the machine's scripts' `crafted` hook in the next tick
///   (docs/LUAU.md).
#[derive(Debug, PartialEq, Reflect)]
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
    /// Its rest: `None` while awake, else until when, as an [`Asleep`]'s `until` says.
    pub asleep: Option<Asleep>,
}

impl Clone for Machine {
    fn clone(&self) -> Self {
        let mut copy = Self::default();
        copy.clone_from(self);
        copy
    }

    /// Copies into its own strings' memory, so a snapshot into a kept world doesn't allocate.
    fn clone_from(&mut self, source: &Self) {
        // Every field by name, so a field added can't be missed.
        let Self {
            kind,
            recipe,
            input,
            output,
            held,
            done_at,
            put,
            made,
            asleep,
        } = source;
        self.kind.clone_from(kind);
        self.recipe.clone_from(recipe);
        self.input = *input;
        self.output = *output;
        self.held = *held;
        self.done_at = *done_at;
        self.put = *put;
        self.made = *made;
        self.asleep = *asleep;
    }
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
            asleep: None,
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
#[derive(Clone, Copy)]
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
        let time = recipe
            .get("time")
            .and_then(DataValue::number)
            .unwrap_or(1.0);
        let speed = number("speed").unwrap_or(1.0);
        if !(time.is_finite() && time >= 0.0) {
            return Err("its recipe's time");
        }
        if !(speed.is_finite() && speed > 0.0) {
            return Err("its kind's speed");
        }
        let mut plan = Self {
            takes: [(0, 0); MACHINE_SLOTS],
            inputs: 0,
            makes: [(0, 0); MACHINE_SLOTS],
            outputs: 0,
            time,
            speed,
            power: number("power").unwrap_or(0.0) as u32,
        };
        let side = |key, slots: &mut [(u32, u32); MACHINE_SLOTS]| -> Result<usize, &'static str> {
            let listed = recipe.get(key).and_then(DataValue::table);
            let mut count = 0;
            for (item, many) in listed.into_iter().flatten() {
                if count >= MACHINE_SLOTS {
                    return Err("more than four items");
                }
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
            .fold(0u32, |sum, &(_, count)| sum.saturating_add(count))
    }
}

/// What [`step_machines`] knows of a world's machines: those due a visit, and memory.
///
/// A machine is due once its rest ends: awake, or resting until a tick that has come. A copy is
/// empty, so a restored world looks at every machine once, and what's due follows from the
/// machines alone.
#[derive(Default)]
struct Busy {
    /// The serial of the world looked at, and its change tick when last looked.
    seen: Option<(u64, u64)>,
    /// Machines by the tick their rest ends; an awake one at tick 0.
    wheel: Wheel,
    /// A step's due entries, and its visits by ID, kept for their room.
    ready: Vec<Due>,
    visits: Vec<(EntityId, Entity)>,
    plans: Plans,
}

/// Empty: a copy looks at every machine afresh.
impl Clone for Busy {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Busy {
    /// Queues the machines of `world` that joined a table or changed since it last looked, or all
    /// of them for another world or an earlier tick than the last.
    fn update(&mut self, world: &World, machine: ComponentId, tick: u64) {
        let mut since = match self.seen {
            Some((serial, seen)) if serial == world.serial() => Some(seen),
            _ => None,
        };
        // Stale entries pile up as machines rest again; past twice the machines, start again.
        let machines = world.rows_of(machine) as usize;
        let wheel = &mut self.wheel;
        if wheel.queued() > 2 * machines + 1024
            || wheel
                .next()
                .is_none_or(|next| tick.saturating_add(1) < next)
        {
            since = None;
        }
        if since.is_none() {
            wheel.start(tick);
        }
        for rows in world.tables_holding(machine) {
            let marks = [rows.joined(), rows.changed(machine).expect("it has them")];
            if since.is_some_and(|tick| !marks.iter().any(|marks| marks.since(tick))) {
                continue;
            }
            let machines = rows.column::<Machine>(machine).expect("it has them");
            let entities = rows.entities();
            let queue = |row: usize| {
                let until = match machines[row].asleep {
                    None => 0,
                    Some(Asleep { until: Some(until) }) => until,
                    Some(Asleep { until: None }) => return,
                };
                let entity = entities[row];
                let id = world.id(entity).expect("a row's entity is alive");
                wheel.push(Due { until, id, entity });
            };
            match since {
                Some(tick) => marked_since(&marks, entities.len(), tick).for_each(queue),
                None => (0..entities.len()).for_each(queue),
            }
        }
    }

    /// Takes the machines due a visit at tick `now` into `visits`, by ID, each once: those awake,
    /// and those resting until `now` or before, without an [`Asleep`] component.
    fn take_due(&mut self, world: &World, now: u64) {
        self.ready.clear();
        self.wheel.take_due(now, &mut self.ready);
        self.visits.clear();
        for due in &self.ready {
            // An entry is stale if the machine rested again, changed or despawned since.
            let Some(machine) = world.get::<Machine>(due.entity) else {
                continue;
            };
            let due_now = match machine.asleep {
                None => true,
                Some(Asleep { until }) => until == Some(due.until),
            };
            if due_now
                && world.id(due.entity) == Some(due.id)
                && world.get::<Asleep>(due.entity).is_none()
            {
                self.visits.push((due.id, due.entity));
            }
        }
        self.visits.sort_unstable();
        self.visits.dedup();
    }
}

/// Plans looked up in a step, by kind and recipe, so a step reads the data once for each pair.
///
/// Entries keep their names' memory from step to step, so steady steps don't allocate; each step
/// looks afresh, because the data may differ.
#[derive(Default)]
struct Plans {
    entries: Vec<(String, String, Result<Plan, &'static str>)>,
    /// The entries this step filled.
    used: usize,
}

impl Plans {
    /// The plan of `machine` in `data`, looked up once a step.
    fn of(&mut self, data: &Data, machine: &Machine) -> Result<Plan, &'static str> {
        let (kind, recipe) = (machine.kind.as_str(), machine.recipe.as_str());
        let found = (self.entries[..self.used].iter())
            .find(|(k, r, _)| k == kind && r == recipe)
            .map(|(.., plan)| *plan);
        if let Some(plan) = found {
            return plan;
        }
        let plan = Plan::of(data, machine);
        if self.used == self.entries.len() {
            self.entries.push((String::new(), String::new(), plan));
        }
        let entry = &mut self.entries[self.used];
        entry.0.clear();
        entry.0.push_str(kind);
        entry.1.clear();
        entry.1.push_str(recipe);
        entry.2 = plan;
        self.used += 1;
        plan
    }
}

/// Steps every [`Machine`] due once, by `data`'s prototypes, and returns how many crafts finished.
///
/// It wakes the sleepers due ([`wake_due`]). Then each machine awake, or whose rest has ended,
/// finishes its craft, takes its inputs and starts the next, in ID order.
///
/// Call it before [`step_belts`](crate::step_belts) and
/// [`step_networks`](crate::step_networks), as a factory's tick starts. It costs the machines
/// due, never all of them, and steady ticks allocate nothing.
pub fn step_machines(world: &mut World, tick: Tick, data: &Data) -> usize {
    wake_due(world, tick);
    let Some(machine) = world.component::<Machine>() else {
        return 0;
    };
    let _zone = gg_core::zone!();
    if world.resource::<Busy>().is_none() {
        world.insert_resource(Busy::default());
    }
    let finished = world.resource_scope(|world, busy: &mut Busy| {
        busy.update(world, machine, tick.number);
        busy.take_due(world, tick.number);
        busy.plans.used = 0;
        let mut finished = 0;
        for at in 0..busy.visits.len() {
            let (id, entity) = busy.visits[at];
            let plan = busy
                .plans
                .of(data, world.get::<Machine>(entity).expect("due"));
            finished += usize::from(visit(world, entity, tick.number, plan));
            // A visit queues its machine's next rest itself, so the next look skips its marks.
            let rest = world.get::<Machine>(entity).expect("due").asleep;
            if let Some(Asleep { until: Some(until) }) = rest {
                busy.wheel.push(Due { until, id, entity });
            }
        }
        busy.seen = Some((world.serial(), world.change_tick()));
        finished
    });
    // Marks from here on are past the visits'.
    world.advance();
    finished.expect("inserted")
}

/// One due machine's tick at tick `now`, by its `plan`. Returns whether a craft finished.
fn visit(world: &mut World, entity: Entity, now: u64, plan: Result<Plan, &'static str>) -> bool {
    let machine = world.get::<Machine>(entity).expect("due");
    let plan = match plan {
        Ok(plan) => plan,
        Err(what) => {
            let id = world.id(entity).expect("due");
            let (kind, recipe) = (&machine.kind, &machine.recipe);
            warn!(
                code = codes::MACHINE_UNKNOWN.as_str(),
                entity = %id,
                kind = %kind,
                recipe = %recipe,
                "Entity {id}'s Machine of kind `{kind}` crafting `{recipe}` names what the mods' \
                 data doesn't hold ({what}), so it rests until woken"
            );
            draw(world, entity, 0);
            world.get_mut::<Machine>(entity).expect("due").asleep = Some(Asleep { until: None });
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
            // Woken early, as by an item arriving: it rests on.
            let machine = world.get_mut::<Machine>(entity).expect("due");
            machine.held = held;
            machine.asleep = Some(Asleep { until: Some(done) });
            return false;
        }
        let made = plan.made();
        let has_belt = output.is_some_and(|line| world.get::<Belt>(line).is_some());
        if !has_belt {
            put = made;
        } else if let Some(line) = output {
            while put < made {
                let Some(kind) = plan.output(put) else {
                    put = made;
                    break;
                };
                let belt = world.get_mut::<Belt>(line).expect("a belt");
                let room = belt.insert(0, kind);
                if !room {
                    break;
                }
                put += 1;
            }
        }
        if put < made {
            draw(world, entity, 0);
            let machine = world.get_mut::<Machine>(entity).expect("due");
            (machine.held, machine.put) = (held, put);
            machine.asleep = Some(Asleep {
                until: Some(now.saturating_add(RETRY)),
            });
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
        let done = now.saturating_add((ticks as u64).max(1));
        done_at = Some(done);
        draw(world, entity, plan.power);
        Some(done)
    } else {
        draw(world, entity, 0);
        let wakes = input.and_then(|line| world.get::<Belt>(line)?.wakes);
        (wakes != Some(entity)).then_some(now.saturating_add(RETRY))
    };
    let machine = world.get_mut::<Machine>(entity).expect("due");
    (machine.held, machine.done_at, machine.put) = (held, done_at, put);
    machine.made = machine.made.saturating_add(u32::from(finished));
    machine.asleep = Some(Asleep { until });
    if finished {
        world.happened(Happening::Crafted { machine: entity });
    }
    finished
}

/// Ends `entity`'s [`Machine`]'s rest, if it has one that rests. Returns whether it rested.
pub(crate) fn wake_machine(world: &mut World, entity: Entity) -> bool {
    let rests = (world.get::<Machine>(entity)).is_some_and(|machine| machine.asleep.is_some());
    if rests {
        world.get_mut::<Machine>(entity).expect("a machine").asleep = None;
    }
    rests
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

    /// A machine whose recipe isn't its kind's, or isn't in the data, warns and rests until woken.
    #[test]
    fn a_machine_of_what_the_data_lacks_warns_and_sleeps() {
        let logged = crate::testing::logged();
        let data = data(0.5);
        let (mut world, miner, smelter) = factory();
        world.get_mut::<Machine>(smelter).expect("alive").recipe = "ore".to_owned();
        world.get_mut::<Machine>(miner).expect("alive").kind = "drill".to_owned();
        run(&mut world, &data, 4);
        let asleep = |entity| world.get::<Machine>(entity).expect("a machine").asleep;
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

    /// Recipes with more than four slots, zero/bad speed, huge craft time, or huge outputs without
    /// a belt never panic or stall.
    #[test]
    fn extreme_recipes_and_speeds_stay_bounded() {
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
        for item in ["a", "b", "c", "d", "e"] {
            put("item", item, &[]);
        }
        let five = counts(&[("a", 1.0), ("b", 1.0), ("c", 1.0), ("d", 1.0), ("e", 1.0)]);
        put("recipe", "five_in", &[("inputs", five.clone())]);
        put("recipe", "five_out", &[("outputs", five)]);
        put("recipe", "slow", &[("time", DataValue::Number(1.0e300))]);
        put("recipe", "neg_time", &[("time", DataValue::Number(-1.0))]);
        let huge_out = counts(&[("a", 3_000_000_000.0), ("b", 3_000_000_000.0)]);
        let zero_time = ("time", DataValue::Number(0.0));
        put("recipe", "huge_out", &[zero_time, ("outputs", huge_out)]);
        put("machine", "ok", &[("speed", DataValue::Number(1.0))]);
        put("machine", "stopped", &[("speed", DataValue::Number(0.0))]);
        let data = Data::freeze(kinds);

        let mut world = World::default();
        let spawn = |world: &mut World, kind: &str, recipe: &str| {
            world.spawn(Machine {
                kind: kind.to_owned(),
                recipe: recipe.to_owned(),
                ..Machine::default()
            })
        };
        let bad_in = spawn(&mut world, "ok", "five_in");
        let bad_out = spawn(&mut world, "ok", "five_out");
        let bad_speed = spawn(&mut world, "stopped", "huge_out");
        let bad_time = spawn(&mut world, "ok", "neg_time");
        let slow = spawn(&mut world, "ok", "slow");
        let sink = spawn(&mut world, "ok", "huge_out");

        step_machines(&mut world, Tick { number: 10 }, &data);
        step_machines(&mut world, Tick { number: 11 }, &data);

        let asleep = |entity| world.get::<Machine>(entity).expect("a machine").asleep;
        for invalid in [bad_in, bad_out, bad_speed, bad_time] {
            assert_eq!(asleep(invalid), Some(Asleep { until: None }));
        }
        assert_eq!(
            world.get::<Machine>(slow).expect("a machine").done_at,
            Some(u64::MAX)
        );
        assert_eq!(world.get::<Machine>(sink).expect("a machine").made, 1);
    }
}
