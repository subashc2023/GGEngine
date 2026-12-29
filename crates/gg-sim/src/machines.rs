//! Machines that craft by mods' recipes.
//!
//! A [`Machine`] takes its recipe's inputs from a line, crafts for the recipe's time at its power's
//! satisfaction, and puts the outputs on a line. [`step_machines`] steps them.

use gg_core::math::Vec4;
use gg_world::WorldInternal;
use tracing::warn;

use crate::codes;
use crate::data::number_items;
use crate::ecs::{ComponentId, Writable, marked_since};
use crate::happenings::{Happening, WorldHappenings};
use crate::sand::Digester;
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

/// Machines evaluated per recursive job in [`step_machines`].
const CHUNK: usize = 256;

/// Fewest due machines that warrant parallel evaluation in [`step_machines`].
const PARALLEL_MIN: usize = 512;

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
/// - **Another recipe.** A machine set to another `recipe` drops what it holds and its craft under
///   way, and starts on the new one at the next tick. So does one whose recipe's inputs become
///   other items as mods load again.
/// - **Errors.** A machine whose kind or recipe isn't in the data, or whose kind doesn't craft its
///   recipe, warns (`machine.unknown`) and rests. It warns again of another it's set to and can't
///   craft. It starts at the next tick once an edit or mods loading again give it a recipe to
///   craft, and goes on with what it held if that's the one it had.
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
    /// The digest of the recipe and inputs that `held`, `done_at` and `put` are for, which is odd.
    /// 0 takes them as for the recipe it has. While the machine rests without a recipe it can
    /// craft, it's even: the digest less 1, or 2 for 0.
    pub held_for: u64,
    /// The digest of the kind and recipe it last warned it can't craft, or 0. Set to others it can't
    /// craft, it warns again.
    pub warned_for: u64,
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
            held_for,
            warned_for,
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
        self.held_for = *held_for;
        self.warned_for = *warned_for;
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
            held_for: 0,
            warned_for: 0,
            done_at: None,
            put: 0,
            made: 0,
            asleep: None,
        }
    }
}

impl Machine {
    /// The digest of its kind and recipe ([`warned_for`](Self::warned_for)), never 0.
    fn names(&self) -> u64 {
        let mut digest = Digester::default();
        digest.text(&self.kind);
        digest.text(&self.recipe);
        digest.0 | 1
    }

    /// Whether it rests for want of a recipe it can craft, and has warned of the names it has.
    fn rests_unknown(&self) -> bool {
        self.held_for & 1 == 0 && self.warned_for == self.names()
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
    /// The digest of its recipe's name and inputs' names ([`Machine::held_for`]).
    digest: u64,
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
            digest: 0,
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
        let mut digest = Digester::default();
        digest.text(&machine.recipe);
        let inputs = recipe.get("inputs").and_then(DataValue::table);
        for item in inputs.into_iter().flat_map(|items| items.keys()) {
            digest.text(item);
        }
        // Odd, as [`Machine::held_for`] says.
        plan.digest = digest.0 | 1;
        Ok(plan)
    }

    /// Whether `machine` last had another recipe, or none it could craft: a rest it began then is
    /// over.
    fn starts(&self, machine: &Machine) -> bool {
        machine.held_for != 0 && machine.held_for != self.digest
    }

    /// What `machine` holds, when its craft is done and how many outputs it has put: none if
    /// they're another recipe's.
    fn kept(&self, machine: &Machine) -> ([u32; MACHINE_SLOTS], Option<u64>, u32) {
        let ours = matches!(machine.held_for, 0 | 2) || machine.held_for | 1 == self.digest;
        match ours {
            true => (machine.held, machine.done_at, machine.put),
            false => ([0; MACHINE_SLOTS], None, 0),
        }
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
    /// Per-visit speculative evaluations filled during Phase 2.
    outcomes: Vec<Outcome>,
    /// Generation-stamped belt mutation marks tracked during Phase 3.
    marks: BeltMarks,
}

/// Empty: a copy looks at every machine afresh.
impl Clone for Busy {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Busy {
    /// Queues the machines of `world` that joined a table or changed since it last looked, or all
    /// of them for another world, other `data` or an earlier tick than the last. One that starts on
    /// a recipe ([`Plan::starts`]), or was set to names it can't craft, is due now, whatever its
    /// rest.
    fn update(&mut self, world: &World, machine: ComponentId, tick: u64, data: &Data) {
        let reloaded = self.plans.sync_digest(data);
        let mut since = match self.seen {
            Some((serial, seen)) if serial == world.serial() && !reloaded => Some(seen),
            _ => None,
        };
        // Stale entries pile up as machines rest again; past twice the machines, start again.
        let machines = world.rows_of(machine) as usize;
        let (wheel, plans) = (&mut self.wheel, &mut self.plans);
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
                let machine = &machines[row];
                let starts = machine.held_for != 0
                    && match plans.of(data, machine) {
                        Ok(plan) => plan.starts(machine),
                        Err(_) => !machine.rests_unknown(),
                    };
                let until = match machine.asleep {
                    None => 0,
                    Some(_) if starts => 0,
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
    /// those set to another recipe, and those resting until `now` or before, without an [`Asleep`]
    /// component.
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
                // Queued this tick, to start on a recipe or warn of names it can't craft.
                Some(_) if due.until == 0 => true,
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

/// Plans looked up across steps, keyed by [`Data::digest`], so steady ticks read no data maps.
///
/// Entries keep their names' memory across reloads; they are cleared only when `data.digest()`
/// changes.
#[derive(Default)]
struct Plans {
    digest: Option<u64>,
    entries: Vec<(String, String, Result<Plan, &'static str>)>,
    /// The entries filled for `digest`.
    used: usize,
}

impl Plans {
    /// Invalidates cached entries if `data`'s digest changed, and returns whether it did.
    fn sync_digest(&mut self, data: &Data) -> bool {
        let digest = Some(data.digest());
        let changed = self.digest != digest;
        if changed {
            self.used = 0;
            self.digest = digest;
        }
        changed
    }

    /// Read-only lookup for parallel evaluation.
    fn get(&self, kind: &str, recipe: &str) -> Option<Result<Plan, &'static str>> {
        self.entries[..self.used]
            .iter()
            .find(|(k, r, _)| k == kind && r == recipe)
            .map(|(.., plan)| *plan)
    }

    /// Inserts `machine`'s plan into the cache if not already present.
    fn cache(&mut self, data: &Data, machine: &Machine) {
        let _ = self.entry_index(data, machine);
    }

    /// The plan of `machine` in `data`, cached until `data.digest()` changes.
    fn of(&mut self, data: &Data, machine: &Machine) -> Result<Plan, &'static str> {
        let at = self.entry_index(data, machine);
        self.entries[at].2
    }

    /// Index in `entries` for `machine`'s `(kind, recipe)`, inserting on miss.
    fn entry_index(&mut self, data: &Data, machine: &Machine) -> usize {
        let (kind, recipe) = (machine.kind.as_str(), machine.recipe.as_str());
        if let Some(at) = self.entries[..self.used]
            .iter()
            .position(|(k, r, _)| k == kind && r == recipe)
        {
            return at;
        }
        let plan = Plan::of(data, machine);
        if self.used == self.entries.len() {
            self.entries.push((String::new(), String::new(), plan));
        }
        let at = self.used;
        let entry = &mut self.entries[at];
        entry.0.clear();
        entry.0.push_str(kind);
        entry.1.clear();
        entry.1.push_str(recipe);
        entry.2 = plan;
        self.used += 1;
        at
    }
}

/// Generation-stamped belt dirtiness tracker for Phase 3 sequential conflict detection.
#[derive(Default)]
struct BeltMarks {
    /// Per entity slot: `[front_gen, start_gen]`.
    marks: Vec<[u32; 2]>,
    /// Current tick's generation (never 0).
    generation: u32,
}

impl BeltMarks {
    /// Starts a new tick's mark generation without zeroing `marks` except on `u32` wrap.
    fn begin(&mut self, slots: usize) {
        if self.marks.len() < slots {
            self.marks.resize(slots, [0, 0]);
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.marks.fill([0, 0]);
            self.generation = 1;
        }
    }

    #[inline]
    fn front_dirty(&self, belt: Option<Entity>) -> bool {
        belt.is_some_and(|e| {
            self.marks
                .get(e.slot())
                .is_some_and(|m| m[0] == self.generation)
        })
    }

    #[inline]
    fn start_dirty(&self, belt: Option<Entity>) -> bool {
        belt.is_some_and(|e| {
            self.marks
                .get(e.slot())
                .is_some_and(|m| m[1] == self.generation)
        })
    }

    #[inline]
    fn mark_taken(&mut self, belt: Entity, start_changed: bool) {
        let slot = belt.slot();
        self.marks[slot][0] = self.generation;
        if start_changed {
            self.marks[slot][1] = self.generation;
        }
    }

    #[inline]
    fn mark_inserted(&mut self, belt: Entity, front_changed: bool) {
        let slot = belt.slot();
        self.marks[slot][1] = self.generation;
        if front_changed {
            self.marks[slot][0] = self.generation;
        }
    }
}

/// Speculative evaluation of one due machine produced in Phase 2 and committed in Phase 3.
#[derive(Clone, Copy, Default)]
struct Outcome {
    /// Requires exact sequential fallback in Phase 3 (e.g. `spacing == 0` with `remaining > 1`).
    fallback: bool,
    /// `(kind, recipe)` missed in `Plans` during Phase 2 and should be cached in Phase 3.
    plan_missed: bool,
    /// `Some(why)` when the machine's kind/recipe is missing or invalid in `Data`.
    unknown: Option<&'static str>,
    input: Option<Entity>,
    output: Option<Entity>,
    take_input: bool,
    checked_output: bool,
    insert_output: Option<u32>,
    /// New `Power.consume` watts to write via [`draw`], or `None` when untouched.
    power: Option<u32>,
    held: [u32; MACHINE_SLOTS],
    held_for: u64,
    done_at: Option<u64>,
    put: u32,
    finished: bool,
    asleep: Option<Asleep>,
}

/// Steps every [`Machine`] due once, by `data`'s prototypes, and returns how many crafts finished.
///
/// It wakes the sleepers due ([`wake_due`]) and numbers the world's items as `data` does
/// ([`ItemNames`](crate::ItemNames)). Then each machine awake, or whose rest has ended,
/// finishes its craft, takes its inputs and starts the next, in ID order.
///
/// Call it before [`step_belts`](crate::step_belts) and
/// [`step_networks`](crate::step_networks), as a factory's tick starts. It costs the machines
/// due, never all of them, and steady ticks allocate nothing.
pub fn step_machines(world: &mut World, tick: Tick, data: &Data) -> usize {
    wake_due(world, tick);
    number_items(world, data);
    let Some(machine) = world.component::<Machine>() else {
        return 0;
    };
    let _zone = gg_core::zone!();
    if world.resource::<Busy>().is_none() {
        world.insert_resource(Busy::default());
    }
    let finished = world.resource_scope(|world, busy: &mut Busy| {
        busy.update(world, machine, tick.number, data);
        busy.take_due(world, tick.number);
        let mut finished = 0;
        if busy.visits.len() < PARALLEL_MIN {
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
        } else {
            busy.outcomes.resize(busy.visits.len(), Outcome::default());
            eval_slice(
                world,
                data,
                &busy.plans,
                tick.number,
                &busy.visits,
                &mut busy.outcomes,
            );
            busy.marks.begin(world.slots());
            for at in 0..busy.visits.len() {
                let (id, entity) = busy.visits[at];
                let outcome = busy.outcomes[at];
                if outcome.plan_missed {
                    busy.plans
                        .cache(data, world.get::<Machine>(entity).expect("due"));
                }
                let conflict = outcome.fallback
                    || (outcome.input.is_some() && outcome.input == outcome.output)
                    || busy.marks.front_dirty(outcome.input)
                    || (outcome.checked_output && busy.marks.start_dirty(outcome.output));
                if conflict {
                    let plan = busy
                        .plans
                        .of(data, world.get::<Machine>(entity).expect("due"));
                    finished += usize::from(visit_with_marks(
                        world,
                        entity,
                        tick.number,
                        plan,
                        &mut busy.marks,
                    ));
                    let rest = world.get::<Machine>(entity).expect("due").asleep;
                    if let Some(Asleep { until: Some(until) }) = rest {
                        busy.wheel.push(Due { until, id, entity });
                    }
                    continue;
                }
                if let Some(what) = outcome.unknown {
                    rest_unknown(world, entity, what);
                    continue;
                }
                if outcome.take_input
                    && let Some(in_belt) = outcome.input
                    && let Some(belt) = world.get_mut::<Belt>(in_belt)
                {
                    let _taken = belt.take_front();
                    debug_assert!(_taken.is_some(), "clean input belt had an item at front");
                    let start_changed = belt.is_empty() || belt.first_gap_exceeds_length();
                    busy.marks.mark_taken(in_belt, start_changed);
                }
                if let Some(kind) = outcome.insert_output
                    && let Some(out_belt) = outcome.output
                {
                    let belt = world.get_mut::<Belt>(out_belt).expect("a belt");
                    let front_before = belt.front();
                    let _inserted = belt.insert(0, kind);
                    debug_assert!(_inserted, "clean output belt had room at start");
                    let front_changed = belt.front() != front_before;
                    busy.marks.mark_inserted(out_belt, front_changed);
                }
                if let Some(watts) = outcome.power {
                    draw(world, entity, watts);
                }
                let machine = world.get_mut::<Machine>(entity).expect("due");
                machine.held = outcome.held;
                machine.held_for = outcome.held_for;
                machine.done_at = outcome.done_at;
                machine.put = outcome.put;
                machine.made = machine.made.saturating_add(u32::from(outcome.finished));
                machine.asleep = outcome.asleep;
                if outcome.finished {
                    world.happened(Happening::Crafted { machine: entity });
                }
                finished += usize::from(outcome.finished);
                if let Some(Asleep { until: Some(until) }) = outcome.asleep {
                    busy.wheel.push(Due { until, id, entity });
                }
            }
        }
        busy.seen = Some((world.serial(), world.change_tick()));
        finished
    });
    // Marks from here on are past the visits'.
    world.advance();
    finished.expect("inserted")
}

/// Evaluates `visits` in parallel into `outcomes` using recursive binary splits of [`CHUNK`].
fn eval_slice(
    world: &World,
    data: &Data,
    plans: &Plans,
    now: u64,
    visits: &[(EntityId, Entity)],
    outcomes: &mut [Outcome],
) {
    debug_assert_eq!(visits.len(), outcomes.len());
    if visits.len() <= CHUNK {
        let _zone = (visits.len() == CHUNK).then(|| gg_core::zone!("job"));
        for (&(_, entity), outcome) in visits.iter().zip(outcomes.iter_mut()) {
            *outcome = eval_one(world, data, plans, entity, now);
        }
        return;
    }
    let mid = visits.len().div_ceil(CHUNK) / 2 * CHUNK;
    let (v_left, v_right) = visits.split_at(mid);
    let (o_left, o_right) = outcomes.split_at_mut(mid);
    crate::jobs::join(
        || eval_slice(world, data, plans, now, v_left, o_left),
        || eval_slice(world, data, plans, now, v_right, o_right),
    );
}

/// Speculatively evaluates one due machine against the read-only pre-tick world state.
fn eval_one(world: &World, data: &Data, plans: &Plans, entity: Entity, now: u64) -> Outcome {
    let machine = world.get::<Machine>(entity).expect("due");
    let (plan, plan_missed) = match plans.get(&machine.kind, &machine.recipe) {
        Some(cached) => (cached, false),
        None => (Plan::of(data, machine), true),
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(what) => {
            return Outcome {
                plan_missed,
                unknown: Some(what),
                ..Outcome::default()
            };
        }
    };
    let (input, output) = (machine.input, machine.output);
    let (mut held, mut done_at, mut put) = plan.kept(machine);
    let mut finished = false;
    let mut take_input = false;
    let mut checked_output = false;
    let mut insert_output = None;

    let front = input.and_then(|line| world.get::<Belt>(line)?.front());
    let needed = front.and_then(|kind| {
        let slots = plan.takes[..plan.inputs].iter().enumerate();
        slots
            .filter(|&(slot, &(takes, count))| takes == kind && held[slot] < count)
            .map(|(slot, _)| slot)
            .next()
    });
    if let (Some(slot), Some(_)) = (needed, input) {
        take_input = true;
        held[slot] += 1;
    }

    if let Some(done) = done_at {
        if done > now {
            return Outcome {
                plan_missed,
                input,
                output,
                take_input,
                power: Some(plan.power),
                held,
                held_for: plan.digest,
                done_at,
                put,
                asleep: Some(Asleep { until: Some(done) }),
                ..Outcome::default()
            };
        }
        let made = plan.made();
        match output.and_then(|line| world.get::<Belt>(line)) {
            None => {
                put = made;
            }
            Some(belt) => {
                if put < made {
                    let remaining = made - put;
                    if belt.spacing() == 0 && remaining > 1 {
                        return Outcome {
                            fallback: true,
                            plan_missed,
                            ..Outcome::default()
                        };
                    }
                    checked_output = true;
                    match plan.output(put) {
                        None => put = made,
                        Some(kind) => {
                            if belt.has_room_at_start() {
                                insert_output = Some(kind);
                                put += 1;
                            }
                        }
                    }
                }
            }
        }
        if put < made {
            return Outcome {
                plan_missed,
                input,
                output,
                take_input,
                checked_output,
                insert_output,
                power: Some(0),
                held,
                held_for: plan.digest,
                done_at,
                put,
                finished: false,
                asleep: Some(Asleep {
                    until: Some(now.saturating_add(RETRY)),
                }),
                ..Outcome::default()
            };
        }
        (done_at, put, finished) = (None, 0, true);
    }

    let ready = (plan.takes[..plan.inputs].iter().enumerate())
        .all(|(slot, &(_, count))| held[slot] >= count);
    let (power, until) = if ready {
        for (slot, &(_, count)) in plan.takes[..plan.inputs].iter().enumerate() {
            held[slot] -= count;
        }
        let share = share(world, entity, plan.power).max(0.1);
        let ticks = (plan.time / (f64::from(Tick::SECONDS) * plan.speed * share)).ceil();
        let done = now.saturating_add((ticks as u64).max(1));
        done_at = Some(done);
        (Some(plan.power), Some(done))
    } else {
        let wakes = input.and_then(|line| world.get::<Belt>(line)?.wakes);
        (
            Some(0),
            (wakes != Some(entity)).then_some(now.saturating_add(RETRY)),
        )
    };
    Outcome {
        plan_missed,
        input,
        output,
        take_input,
        checked_output,
        insert_output,
        power,
        held,
        held_for: plan.digest,
        done_at,
        put,
        finished,
        asleep: Some(Asleep { until }),
        ..Outcome::default()
    }
}

/// Logs `machine.unknown` for `entity`, and rests its machine until it has a recipe it can craft or
/// is woken.
fn rest_unknown(world: &mut World, entity: Entity, what: &'static str) {
    let id = world.id(entity).expect("due");
    let machine = world.get::<Machine>(entity).expect("due");
    let (kind, recipe) = (&machine.kind, &machine.recipe);
    warn!(
        code = codes::MACHINE_UNKNOWN.as_str(),
        entity = %id,
        kind = %kind,
        recipe = %recipe,
        "Entity {id}'s Machine of kind `{kind}` crafting `{recipe}` names what the mods' \
         data doesn't hold ({what}), so it rests until that changes"
    );
    draw(world, entity, 0);
    let machine = world.get_mut::<Machine>(entity).expect("due");
    machine.held_for = (machine.held_for & !1).max(2);
    machine.warned_for = machine.names();
    machine.asleep = Some(Asleep { until: None });
}

/// One due machine's tick at tick `now`, by its `plan`. Returns whether a craft finished.
fn visit(world: &mut World, entity: Entity, now: u64, plan: Result<Plan, &'static str>) -> bool {
    visit_machine(world, entity, now, plan, None)
}

/// Sequential fallback for Phase 3, recording belt mutations in `marks`.
fn visit_with_marks(
    world: &mut World,
    entity: Entity,
    now: u64,
    plan: Result<Plan, &'static str>,
    marks: &mut BeltMarks,
) -> bool {
    visit_machine(world, entity, now, plan, Some(marks))
}

/// Shared sequential implementation of one due machine's tick.
fn visit_machine(
    world: &mut World,
    entity: Entity,
    now: u64,
    plan: Result<Plan, &'static str>,
    mut marks: Option<&mut BeltMarks>,
) -> bool {
    let machine = world.get::<Machine>(entity).expect("due");
    let plan = match plan {
        Ok(plan) => plan,
        Err(what) => {
            rest_unknown(world, entity, what);
            return false;
        }
    };
    let (input, output) = (machine.input, machine.output);
    let (mut held, mut done_at, mut put) = plan.kept(machine);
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
        if let Some(belt) = world.get_mut::<Belt>(line)
            && belt.take_front().is_some()
            && let Some(marks) = marks.as_deref_mut()
        {
            marks.mark_taken(line, belt.is_empty() || belt.first_gap_exceeds_length());
        }
        held[slot] += 1;
    }
    if let Some(done) = done_at {
        if done > now {
            // Woken early, as by an item arriving or its recipe back: it rests on.
            draw(world, entity, plan.power);
            let machine = world.get_mut::<Machine>(entity).expect("due");
            (machine.held, machine.held_for) = (held, plan.digest);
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
                let front_before = belt.front();
                let room = belt.insert(0, kind);
                if !room {
                    break;
                }
                if let Some(marks) = marks.as_deref_mut() {
                    marks.mark_inserted(line, belt.front() != front_before);
                }
                put += 1;
            }
        }
        if put < made {
            draw(world, entity, 0);
            let machine = world.get_mut::<Machine>(entity).expect("due");
            (machine.held, machine.held_for, machine.put) = (held, plan.digest, put);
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
    (machine.held, machine.held_for) = (held, plan.digest);
    (machine.done_at, machine.put) = (done_at, put);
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
    ///
    /// In a world with [`ItemNames`](crate::ItemNames), call [`number_items`] first. Until then,
    /// the world's kinds aren't the data's.
    pub fn color_items(&mut self, data: &Data) {
        self.sprites.resize(data.items(), Sprite::default());
        for (kind, sprite) in self.sprites.iter_mut().enumerate() {
            sprite.color = color_of(data, kind);
        }
    }

    /// Moves each kind's sprite to its number in `kinds`, by its number before, of `count` kinds.
    /// A kind without one takes `data`'s color. Looks of no kind stay so.
    pub(crate) fn renumber(&mut self, kinds: &[u32], count: usize, data: &Data) {
        if self.sprites.is_empty() {
            return;
        }
        let was = std::mem::take(&mut self.sprites);
        let sprite = |kind| match was.get(kind) {
            Some(&sprite) if kind >= kinds.len() => sprite,
            _ => Sprite {
                color: color_of(data, kind),
                ..Sprite::default()
            },
        };
        self.sprites = (0..count.max(was.len())).map(sprite).collect();
        for (&now, &sprite) in kinds.iter().zip(&was) {
            self.sprites[now as usize] = sprite;
        }
    }
}

/// The color `data` gives the item of `kind`, or white.
fn color_of(data: &Data, kind: usize) -> Vec4 {
    let item = data
        .item_name(kind as u32)
        .and_then(|name| data.get("item", name));
    let color = item.and_then(|item| item.get("color")?.vector());
    color.map_or(Vec4::ONE, |color| color.extend(1.0))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::data::Prototype;
    use crate::{ItemNames, Stock, Transform, Worker, step_belts, step_networks};

    /// Data of ore, plates, a smelting recipe of `time` seconds taking 2 ore, a mining recipe, and
    /// machines: a smelter drawing 60 watts and a miner.
    fn data(time: f64) -> Data {
        data_with(time, &[])
    }

    /// [`data`], with `items` besides.
    fn data_with(time: f64, items: &[&str]) -> Data {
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
        items.iter().for_each(|item| put("item", item, &[]));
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

    fn tick(world: &mut World, data: &Data, number: u64) {
        step_machines(world, Tick { number }, data);
        step_belts(world);
        step_networks(world);
    }

    /// A miner mines at its speed, and a smelter takes two ores a plate: every ore mined is on the
    /// line, held, or smelted.
    #[test]
    fn machines_craft_their_recipes_by_the_data() {
        let data = data(0.5);
        let (mut world, miner, smelter) = factory();
        for number in 0..640 {
            tick(&mut world, &data, number);
        }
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
        let [full, half] = [60, 30].map(|produce| {
            let (mut world, _, smelter) = factory();
            // The smelter must drop its draw while it waits for the first ore.
            let demand = Power {
                consume: 60,
                ..Power::default()
            };
            world.insert(smelter, demand).expect("alive");
            world.insert(smelter, Transform::IDENTITY).expect("alive");
            let generator = Power {
                produce,
                ..Power::default()
            };
            world.spawn((generator, Transform::IDENTITY));
            for number in 0..640 {
                tick(&mut world, &data, number);
                let power = world.get::<Power>(smelter).expect("a power");
                let machine = world.get::<Machine>(smelter).expect("a machine");
                let crafting = machine.done_at.is_some() && machine.put == 0;
                let expected = if crafting { 60 } else { 0 };
                assert_eq!(power.consume, expected, "tick {number}, {produce} W");
            }
            world.get::<Machine>(smelter).expect("a machine").made
        });
        assert!(half > 0, "the smelter still crafts at half power");
        assert!(half * 3 < full * 2, "{half} at 30 W, {full} at 60 W");
    }

    /// A machine whose recipe isn't its kind's, or isn't in the data, warns and rests until woken.
    /// Set to others the data lacks, it warns once of each, whether it rested, crafted or starved.
    #[test]
    fn a_machine_of_what_the_data_lacks_warns_and_sleeps() {
        let logged = crate::testing::logged();
        let data = data(0.5);
        let (mut world, miner, smelter) = factory();
        world.get_mut::<Machine>(smelter).expect("alive").recipe = "ore".to_owned();
        world.get_mut::<Machine>(miner).expect("alive").kind = "drill".to_owned();
        for number in 0..4 {
            tick(&mut world, &data, number);
        }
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

        let set = |world: &mut World, entity, recipe: &str, number| {
            for number in number..number + 4 {
                // Written each tick, as a script may, it's another recipe the first time alone.
                world.get_mut::<Machine>(entity).expect("alive").recipe = recipe.to_owned();
                tick(world, &data, number);
            }
            let warned = logged.codes.try_iter();
            warned.filter(|code| code == "machine.unknown").count()
        };
        assert_eq!(set(&mut world, smelter, "steel", 4), 1, "resting");
        assert_eq!(set(&mut world, smelter, "steel", 8), 0, "the same");
        assert_eq!(set(&mut world, smelter, "plate", 12), 0, "one it has");
        let smelting = world.get::<Machine>(smelter).expect("alive");
        assert!(smelting.asleep.is_some() && smelting.held_for & 1 == 1);
        assert_eq!(set(&mut world, smelter, "steel", 16), 1, "from one it has");
        let mut copy = world.clone();
        assert_eq!(set(&mut copy, smelter, "steel", 20), 0, "said before");
        assert_eq!(set(&mut copy, smelter, "bronze", 24), 1, "in a copy");
    }

    /// A world whose items have names keeps them, and their looks, as the data gains and loses
    /// items: a saved line's ore still feeds its smelter.
    #[test]
    fn named_items_stay_themselves_as_the_data_changes() {
        let logged = crate::testing::logged();
        let (mut world, miner, smelter) = factory();
        for number in 0..64 {
            tick(&mut world, &data(0.5), number);
        }
        world.despawn(miner).expect("alive");
        let line = world.get::<Machine>(smelter).expect("alive").input;
        let looks = [2.0, 3.0].map(|red| Sprite {
            color: Vec4::new(red, 0.0, 0.0, 1.0),
            ..Sprite::default()
        });
        let named = world.spawn((
            ItemNames(vec!["ore".to_owned(), "plate".to_owned()]),
            ItemLooks {
                sprites: looks.to_vec(),
                ..ItemLooks::default()
            },
        ));
        let pile = world.spawn(Stock {
            kind: 1,
            count: 3,
            ..Stock::default()
        });
        let hand = world.spawn(Worker {
            load: 1,
            ..Worker::default()
        });
        let line = line.expect("a line");
        let roots = [smelter, line, named, pile, hand];
        let ids = roots.map(|root| world.id(root).expect("alive"));
        let text = world.save_scene(&roots).expect("saved");

        let (mut world, ..) = factory();
        world.clear();
        world
            .register_all::<(ItemNames, ItemLooks, Stock, Worker)>()
            .expect("described");
        world.load_scene(&text).expect("loaded");
        let [smelter, line, named, pile, hand] = ids.map(|id| world.entity(id).expect("loaded"));
        // What the line's front, the pile and the hand hold, by name, and each item's look.
        let held = |world: &World, data: &Data| {
            let front = world.get::<Belt>(line).expect("a line").items[0].kind;
            let pile = world.get::<Stock>(pile).expect("a pile").kind;
            let load = world.get::<Worker>(hand).expect("a hand").load_kind;
            let looks = &world.get::<ItemLooks>(named).expect("looks").sprites;
            [front, pile, load].map(|kind| {
                let name = data.item_name(kind).expect("an item").to_owned();
                (name, looks[kind as usize].color.x)
            })
        };
        let named_as = |names: [(&str, f32); 3]| names.map(|(name, red)| (name.to_owned(), red));
        let more = data_with(0.5, &["coal", "oxide", "tin"]);
        let items = [("ore", 2.0), ("plate", 3.0), ("ore", 2.0)];
        step_machines(&mut world, Tick { number: 0 }, &more);
        assert_eq!(held(&world, &more), named_as(items));
        for number in 1..64 {
            tick(&mut world, &more, number);
        }
        assert!(world.get::<Machine>(smelter).expect("alive").made > 0);

        // An item the data loses is itself again once it's back.
        let kind = |item: &str| more.item_kind(item).expect("an item");
        let belt = world.get_mut::<Belt>(line).expect("a line");
        assert!(belt.insert(0, kind("ore")));
        world.get_mut::<Stock>(pile).expect("a pile").kind = kind("tin");
        assert!(!logged.codes.try_iter().any(|code| code == "items.gone"));
        let less = data(0.5);
        step_machines(&mut world, Tick { number: 64 }, &less);
        assert_eq!(
            less.item_name(world.get::<Stock>(pile).expect("a pile").kind),
            None
        );
        assert!(logged.codes.try_iter().any(|code| code == "items.gone"));
        step_machines(&mut world, Tick { number: 65 }, &more);
        let items = [("ore", 2.0), ("tin", 1.0), ("ore", 2.0)];
        assert_eq!(held(&world, &more), named_as(items));

        // Lost from the end of the data's items, it warns too, once.
        let last = data_with(0.5, &["coal", "oxide"]);
        let gone = |logged: &crate::testing::Logged| {
            let codes = logged.codes.try_iter();
            codes.filter(|code| code == "items.gone").count()
        };
        gone(&logged);
        for number in 66..69 {
            step_machines(&mut world, Tick { number }, &last);
        }
        assert_eq!(gone(&logged), 1);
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

    /// Pure sequential reference oracle running `visit` on every due machine without Phase 2/3.
    fn step_machines_sequential(world: &mut World, tick: Tick, data: &Data) -> usize {
        wake_due(world, tick);
        let Some(machine) = world.component::<Machine>() else {
            return 0;
        };
        if world.resource::<Busy>().is_none() {
            world.insert_resource(Busy::default());
        }
        let finished = world.resource_scope(|world, busy: &mut Busy| {
            busy.update(world, machine, tick.number, data);
            busy.take_due(world, tick.number);
            let mut finished = 0;
            for at in 0..busy.visits.len() {
                let (id, entity) = busy.visits[at];
                let plan = busy
                    .plans
                    .of(data, world.get::<Machine>(entity).expect("due"));
                finished += usize::from(visit(world, entity, tick.number, plan));
                let rest = world.get::<Machine>(entity).expect("due").asleep;
                if let Some(Asleep { until: Some(until) }) = rest {
                    busy.wheel.push(Due { until, id, entity });
                }
            }
            busy.seen = Some((world.serial(), world.change_tick()));
            finished
        });
        world.advance();
        finished.expect("inserted")
    }

    /// Extended prototype data with multi-output, self-loop, and fast recipes for stress testing.
    fn stress_data(smelt_time: f64) -> Data {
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
        for item in ["ore", "plate", "slag"] {
            put("item", item, &[]);
        }
        put(
            "recipe",
            "ore",
            &[
                ("time", DataValue::Number(0.03125)),
                ("outputs", counts(&[("ore", 1.0)])),
            ],
        );
        put(
            "recipe",
            "plate",
            &[
                ("time", DataValue::Number(smelt_time)),
                ("inputs", counts(&[("ore", 1.0)])),
                ("outputs", counts(&[("plate", 1.0)])),
            ],
        );
        put(
            "recipe",
            "recycle",
            &[
                ("time", DataValue::Number(0.03125)),
                ("inputs", counts(&[("ore", 1.0)])),
                ("outputs", counts(&[("ore", 1.0)])),
            ],
        );
        put(
            "recipe",
            "gear",
            &[
                ("inputs", counts(&[("plate", 1.0)])),
                ("outputs", counts(&[("slag", 1.0)])),
            ],
        );
        put(
            "recipe",
            "burst",
            &[
                ("time", DataValue::Number(0.03125)),
                ("outputs", counts(&[("ore", 2.0), ("slag", 1.0)])),
            ],
        );
        put(
            "machine",
            "miner",
            &[
                ("speed", DataValue::Number(2.0)),
                ("power", DataValue::Number(10.0)),
            ],
        );
        put(
            "machine",
            "smelter",
            &[
                ("speed", DataValue::Number(2.0)),
                ("power", DataValue::Number(20.0)),
                (
                    "recipes",
                    DataValue::List(vec![
                        DataValue::Text("plate".to_owned()),
                        DataValue::Text("recycle".to_owned()),
                    ]),
                ),
            ],
        );
        Data::freeze(kinds)
    }

    /// Builds a seeded world of 640 machines (`>= PARALLEL_MIN`) covering independent loops,
    /// shared input belts, shared output belts, 0/1-item/length-0 belts, self-loops, `spacing == 0`
    /// multi-output recipes, `spacing > 0` multi-output recipes, and mixed valid/unknown machines.
    fn stress_world() -> World {
        let mut world = World::seeded(42);
        world
            .register_all::<(Machine, Belt, Asleep, Power, PowerNetwork)>()
            .and_then(|()| world.register::<Transform>())
            .expect("registered");

        // Shared power network with partial satisfaction so `share` exercises power math.
        world.spawn((
            Transform::IDENTITY,
            Power {
                produce: 2000,
                ..Power::default()
            },
        ));

        // 1. 280 independent miner -> belt -> smelter pairs (560 machines; miners craft every
        //    tick so every tick stays above `PARALLEL_MIN = 512`).
        for i in 0..280u32 {
            let belt_out = world.spawn(Belt {
                length: 256,
                speed: 64,
                spacing: 64,
                ..Belt::default()
            });
            let smelter = world.spawn((
                Transform::IDENTITY,
                Power {
                    consume: 0,
                    ..Power::default()
                },
                Machine {
                    kind: "smelter".to_owned(),
                    recipe: "plate".to_owned(),
                    output: Some(belt_out),
                    ..Machine::default()
                },
            ));
            let belt_in = world.spawn(Belt {
                length: 256,
                speed: 64,
                spacing: 64,
                wakes: (i % 2 == 0).then_some(smelter),
                ..Belt::default()
            });
            world.get_mut::<Machine>(smelter).expect("alive").input = Some(belt_in);
            world.spawn((
                Transform::IDENTITY,
                Power {
                    consume: 0,
                    ..Power::default()
                },
                Machine {
                    kind: "miner".to_owned(),
                    recipe: "ore".to_owned(),
                    output: Some(belt_in),
                    ..Machine::default()
                },
            ));
        }

        // 2. 60 machines on shared input belts (15 belts x 4 smelters), mixing empty, 1-item
        //    short (`length < spacing`), and normal belts, fed by miners every tick.
        for g in 0..15u32 {
            let mut belt = Belt {
                length: if g % 3 == 0 { 32 } else { 256 },
                speed: 64,
                spacing: 64,
                ..Belt::default()
            };
            if g % 3 != 1 {
                belt.insert(belt.length, 0);
            }
            let shared_in = world.spawn(belt);
            world.spawn(Machine {
                kind: "miner".to_owned(),
                recipe: "ore".to_owned(),
                output: Some(shared_in),
                ..Machine::default()
            });
            for _ in 0..4 {
                world.spawn(Machine {
                    kind: "smelter".to_owned(),
                    recipe: "plate".to_owned(),
                    input: Some(shared_in),
                    ..Machine::default()
                });
            }
        }

        // 3. 120 machines on shared output belts (30 groups: 3 miners -> shared belt -> 1 smelter),
        //    including `length == 0` belts where insertion immediately exposes `front()`.
        for g in 0..30u32 {
            let shared_out = world.spawn(Belt {
                length: if g % 2 == 0 { 0 } else { 128 },
                speed: 64,
                spacing: 64,
                ..Belt::default()
            });
            for _ in 0..3 {
                world.spawn(Machine {
                    kind: "miner".to_owned(),
                    recipe: "ore".to_owned(),
                    output: Some(shared_out),
                    ..Machine::default()
                });
            }
            world.spawn(Machine {
                kind: "smelter".to_owned(),
                recipe: "plate".to_owned(),
                input: Some(shared_out),
                ..Machine::default()
            });
        }

        // 4. 40 self-loop machines (`input == output`) across 0-length, short 1-item, and normal.
        for s in 0..40u32 {
            let mut belt = Belt {
                length: match s % 3 {
                    0 => 0,
                    1 => 32,
                    _ => 128,
                },
                speed: 64,
                spacing: 64,
                ..Belt::default()
            };
            belt.insert(belt.length, 0);
            let loop_belt = world.spawn(belt);
            world.spawn(Machine {
                kind: "smelter".to_owned(),
                recipe: "recycle".to_owned(),
                input: Some(loop_belt),
                output: Some(loop_belt),
                ..Machine::default()
            });
        }

        // 5. 40 `spacing == 0` multi-output machines (`outcome.fallback = true` path).
        for _ in 0..40 {
            let zero_space = world.spawn(Belt {
                length: 128,
                speed: 32,
                spacing: 0,
                ..Belt::default()
            });
            world.spawn(Machine {
                kind: "miner".to_owned(),
                recipe: "burst".to_owned(),
                output: Some(zero_space),
                ..Machine::default()
            });
        }

        // 6. 20 `spacing > 0` multi-output machines (fast path with 1 output per tick).
        for _ in 0..20 {
            let spaced = world.spawn(Belt {
                length: 256,
                speed: 64,
                spacing: 64,
                ..Belt::default()
            });
            world.spawn(Machine {
                kind: "miner".to_owned(),
                recipe: "burst".to_owned(),
                output: Some(spaced),
                ..Machine::default()
            });
        }

        // 7. 20 mixed valid & unknown machines (bad kind, bad recipe, disallowed recipe).
        for u in 0..20u32 {
            let (kind, recipe) = match u % 4 {
                0 => ("ghost", "ore"),
                1 => ("miner", "missing"),
                2 => ("smelter", "ore"),
                _ => ("miner", "ore"),
            };
            world.spawn(Machine {
                kind: kind.to_owned(),
                recipe: recipe.to_owned(),
                ..Machine::default()
            });
        }

        // 8. 160 sink miners crafting every tick so steady-state due count stays > `PARALLEL_MIN`.
        for _ in 0..160 {
            world.spawn(Machine {
                kind: "miner".to_owned(),
                recipe: "ore".to_owned(),
                ..Machine::default()
            });
        }

        assert!(world.query::<&Machine>().count() >= 600);
        world
    }

    /// Parallel machine stepping (`>= 600` machines) produces bit-identical `World::hash` and
    /// craft counts across 1 thread, 4 threads, and the pure sequential oracle for every topology.
    #[test]
    fn parallel_machines_match_sequential_bit_for_bit() {
        let data = stress_data(0.0625);
        let mut seq = stress_world();
        let mut one = seq.clone();
        let mut four = seq.clone();
        assert_eq!(one.hash(), seq.hash());
        assert_eq!(four.hash(), seq.hash());

        let mut total_crafts = 0usize;
        let mut parallel_ticks = 0usize;
        for number in 0..84u64 {
            let tick = Tick { number };
            let f_seq = step_machines_sequential(&mut seq, tick, &data);
            step_belts(&mut seq);
            step_networks(&mut seq);

            let f_one = crate::jobs::on_threads(1, || step_machines(&mut one, tick, &data));
            if one
                .resource::<Busy>()
                .is_some_and(|busy| busy.visits.len() >= PARALLEL_MIN)
            {
                parallel_ticks += 1;
            }
            step_belts(&mut one);
            step_networks(&mut one);

            let f_four = crate::jobs::on_threads(4, || step_machines(&mut four, tick, &data));
            step_belts(&mut four);
            step_networks(&mut four);

            assert_eq!(f_one, f_seq, "tick {number}: 1-thread finished count");
            assert_eq!(f_four, f_seq, "tick {number}: 4-thread finished count");
            assert_eq!(one.hash(), seq.hash(), "tick {number}: 1-thread hash");
            assert_eq!(four.hash(), seq.hash(), "tick {number}: 4-thread hash");
            total_crafts += f_seq;
        }
        assert!(total_crafts > 500, "exercised crafts: {total_crafts}");
        assert!(
            parallel_ticks >= 10,
            "exercised steady-state parallel path: {parallel_ticks} ticks"
        );
    }

    /// Set to another recipe, a machine drops what it held and its craft under way, and starts on
    /// the new one at the next tick. So an ore is no plate, and a cheap craft ends as no costly
    /// item, whether few machines are visited or many at once.
    #[test]
    fn another_recipe_starts_empty() {
        let data = stress_data(0.5);
        let [plate, slag] = ["plate", "slag"].map(|item| data.item_kind(item).expect("an item"));
        for machines in [1, PARALLEL_MIN] {
            let mut world = World::seeded(1);
            let registered = world.register_all::<(Machine, Belt, Asleep, Power)>();
            registered.expect("described");
            let spawn = |world: &mut World| {
                let line = || Belt {
                    length: 256,
                    ..Belt::default()
                };
                let (mut input, output) = (line(), world.spawn(line()));
                assert!(input.insert(256, plate));
                let input = world.spawn(input);
                let machine = world.spawn(Machine {
                    kind: "miner".to_owned(),
                    recipe: "plate".to_owned(),
                    input: Some(input),
                    output: Some(output),
                    held: [2, 0, 0, 0],
                    ..Machine::default()
                });
                world.get_mut::<Belt>(input).expect("alive").wakes = Some(machine);
                [machine, output]
            };
            let spawned: Vec<_> = (0..machines).map(|_| spawn(&mut world)).collect();
            step_machines(&mut world, Tick { number: 0 }, &data);
            for &[machine, _] in &spawned {
                let machine = world.get_mut::<Machine>(machine).expect("alive");
                assert_eq!((machine.held[0], machine.done_at), (1, Some(16)));
                machine.recipe = "gear".to_owned();
            }
            for number in 1..80 {
                step_machines(&mut world, Tick { number }, &data);
                let gears = u32::from(number >= 33);
                for &[machine, output] in &spawned {
                    let machine = world.get::<Machine>(machine).expect("alive");
                    let crafts = (number < 33).then_some(33);
                    let has = (machine.held[0], machine.done_at, machine.made);
                    assert_eq!(has, (0, crafts, gears), "tick {number} of {machines}");
                    let made = world.get::<Belt>(output).expect("alive").places();
                    let made: Vec<u32> = made.map(|(_, kind)| kind).collect();
                    assert_eq!(made, vec![slag; gears as usize], "tick {number}");
                }
            }
        }
    }

    /// Mods loaded again with a recipe of other items empty its machines at the next tick, resting
    /// or not. A new count of the same items leaves them.
    #[test]
    fn a_recipe_of_other_items_empties_its_machines() {
        let data = |item: &str, count: f64| {
            let inputs = BTreeMap::from([(item.to_owned(), DataValue::Number(count))]);
            let recipe = Prototype::from([("inputs".to_owned(), DataValue::Table(inputs))]);
            let items = ["coal", "ore"].map(|item| (item.to_owned(), Prototype::new()));
            Data::freeze(BTreeMap::from([
                ("item".to_owned(), BTreeMap::from(items)),
                (
                    "machine".to_owned(),
                    BTreeMap::from([("oven".to_owned(), Prototype::new())]),
                ),
                (
                    "recipe".to_owned(),
                    BTreeMap::from([("bake".to_owned(), recipe)]),
                ),
            ]))
        };
        let mut world = World::seeded(1);
        let oven = world.spawn(Machine {
            kind: "oven".to_owned(),
            recipe: "bake".to_owned(),
            held: [1, 0, 0, 0],
            ..Machine::default()
        });
        let loads = [("ore", 2.0, 1), ("ore", 3.0, 1), ("coal", 3.0, 0)];
        for (number, (item, count, held)) in (0..).zip(loads) {
            step_machines(&mut world, Tick { number }, &data(item, count));
            let oven = world.get::<Machine>(oven).expect("alive");
            assert_eq!(oven.held[0], held, "{count} {item}");
            assert!(oven.asleep.is_some());
        }
    }

    /// A machine without a recipe, or whose mods are gone, starts at the next tick once it has one.
    /// The recipe it had goes on with what it held.
    #[test]
    fn a_machine_starts_once_it_has_a_recipe() {
        let (data, gone) = (stress_data(0.5), Data::default());
        let ore = data.item_kind("ore").expect("an item");
        // Each tick's recipe and data, then the ores the machine holds, when its craft is done, how
        // many it made, and the watts it draws.
        let ticks = [
            (0, "", &data, (0, None, 0, 0)),
            (1, "", &data, (0, None, 0, 0)),
            (2, "ore", &data, (0, Some(3), 0, 10)),
            (3, "ore", &data, (0, Some(4), 1, 10)),
            (4, "plate", &data, (0, Some(20), 1, 10)),
            (5, "", &data, (0, Some(20), 1, 0)),
            (6, "plate", &data, (1, Some(20), 1, 10)),
            (7, "plate", &gone, (1, Some(20), 1, 0)),
            (8, "plate", &data, (1, Some(20), 1, 10)),
            (20, "plate", &gone, (1, Some(20), 1, 0)),
            (22, "plate", &data, (0, Some(38), 2, 10)),
        ];
        for machines in [1, PARALLEL_MIN] {
            let mut world = World::seeded(1);
            let registered = world.register_all::<(Machine, Belt, Asleep, Power)>();
            registered.expect("described");
            let spawn = |world: &mut World| {
                let mut input = Belt {
                    length: 256,
                    spacing: 0,
                    ..Belt::default()
                };
                assert!(input.insert(256, ore) && input.insert(256, ore));
                let machine = Machine {
                    kind: "miner".to_owned(),
                    input: Some(world.spawn(input)),
                    ..Machine::default()
                };
                world.spawn((machine, Power::default()))
            };
            let spawned: Vec<_> = (0..machines).map(|_| spawn(&mut world)).collect();
            for (number, recipe, data, expected) in ticks {
                for &entity in &spawned {
                    // Its craft's rest ends as its recipe goes, as when an item wakes it.
                    if recipe.is_empty() || std::ptr::eq(data, &gone) {
                        wake_machine(&mut world, entity);
                    }
                    let machine = world.get_mut::<Machine>(entity).expect("alive");
                    machine.recipe = recipe.to_owned();
                }
                step_machines(&mut world, Tick { number }, data);
                for &entity in &spawned {
                    let machine = world.get::<Machine>(entity).expect("alive");
                    let watts = world.get::<Power>(entity).expect("alive").consume;
                    let has = (machine.held[0], machine.done_at, machine.made, watts);
                    assert_eq!(has, expected, "tick {number} of {machines}");
                }
            }
        }
    }

    /// Persistent `Plans` invalidates when `Data::digest()` changes and picks up updated times.
    #[test]
    fn plans_cache_invalidates_on_data_digest_change() {
        let fast = stress_data(0.03125);
        let slow = stress_data(1.0);
        assert_ne!(fast.digest(), slow.digest());

        let mut world = World::seeded(99);
        let mut belt = Belt {
            length: 256,
            speed: 64,
            spacing: 64,
            ..Belt::default()
        };
        assert!(belt.insert(256, 0));
        assert!(belt.insert(192, 0));
        let line = world.spawn(belt);
        let smelter = world.spawn(Machine {
            kind: "smelter".to_owned(),
            recipe: "plate".to_owned(),
            input: Some(line),
            ..Machine::default()
        });
        // Prime with `fast`: craft takes 1 tick (0.03125 s / (1/64 * 2)).
        step_machines(&mut world, Tick { number: 0 }, &fast);
        assert_eq!(
            world.get::<Machine>(smelter).expect("alive").done_at,
            Some(1)
        );
        step_belts(&mut world);
        // Switch `Data` to `slow` (1.0 s / (1/64 * 2) = 32 ticks).
        step_machines(&mut world, Tick { number: 1 }, &slow);
        assert_eq!(
            world.get::<Machine>(smelter).expect("alive").done_at,
            Some(33),
            "new Data digest must invalidate cached plan"
        );
    }

    /// Shortened non-empty belts whose second item sits past `length` open start room on
    /// `take_front`; parallel `step_machines` must mark `start_dirty` and match sequential
    /// bit-for-bit on both the fast commit and `visit_with_marks` paths.
    #[test]
    fn shortened_non_empty_belt_parallel_matches_sequential_bit_for_bit() {
        use crate::BeltItem;

        let data = stress_data(0.0625);
        let mut seq = World::seeded(123);
        seq.register_all::<(Machine, Belt, Asleep, Power, PowerNetwork)>()
            .expect("registered");

        let make_shortened_belt = || Belt {
            length: 10,
            speed: 0,
            spacing: 15,
            items: vec![BeltItem { gap: 0, kind: 0 }, BeltItem { gap: 30, kind: 1 }].into(),
            ..Belt::default()
        };

        // Fast-path consumer (`input != output`) and higher-ID producer sharing a shortened belt.
        let belt1 = seq.spawn(make_shortened_belt());
        assert!(
            !seq.get::<Belt>(belt1).expect("alive").room_at_start(),
            "shortened belt starts blocked before take_front"
        );
        let mut pair1 = [seq.spawn(()), seq.spawn(())];
        pair1.sort_by_key(|&e| seq.id(e).expect("alive"));
        let [consumer1, producer1] = pair1;
        seq.insert(
            consumer1,
            Machine {
                kind: "smelter".to_owned(),
                recipe: "plate".to_owned(),
                input: Some(belt1),
                ..Machine::default()
            },
        )
        .expect("alive");
        seq.insert(
            producer1,
            Machine {
                kind: "miner".to_owned(),
                recipe: "ore".to_owned(),
                output: Some(belt1),
                done_at: Some(0),
                ..Machine::default()
            },
        )
        .expect("alive");

        // Fallback consumer (`input == output`, takes via `visit_with_marks`) + higher-ID producer.
        let belt2 = seq.spawn(make_shortened_belt());
        let mut pair2 = [seq.spawn(()), seq.spawn(())];
        pair2.sort_by_key(|&e| seq.id(e).expect("alive"));
        let [consumer2, producer2] = pair2;
        seq.insert(
            consumer2,
            Machine {
                kind: "smelter".to_owned(),
                recipe: "recycle".to_owned(),
                input: Some(belt2),
                output: Some(belt2),
                ..Machine::default()
            },
        )
        .expect("alive");
        seq.insert(
            producer2,
            Machine {
                kind: "miner".to_owned(),
                recipe: "ore".to_owned(),
                output: Some(belt2),
                done_at: Some(0),
                ..Machine::default()
            },
        )
        .expect("alive");

        // Pad above `PARALLEL_MIN` so `step_machines` runs the parallel Phase 2/3 path.
        for _ in 0..PARALLEL_MIN {
            seq.spawn(Machine {
                kind: "miner".to_owned(),
                recipe: "ore".to_owned(),
                ..Machine::default()
            });
        }

        let mut one = seq.clone();
        let mut four = seq.clone();
        let tick = Tick { number: 0 };

        let f_seq = step_machines_sequential(&mut seq, tick, &data);
        let f_one = crate::jobs::on_threads(1, || step_machines(&mut one, tick, &data));
        let f_four = crate::jobs::on_threads(4, || step_machines(&mut four, tick, &data));

        assert!(
            one.resource::<Busy>()
                .is_some_and(|busy| busy.visits.len() >= PARALLEL_MIN),
            "must exercise parallel step_machines path"
        );
        assert_eq!(f_one, f_seq, "1-thread finished count matches sequential");
        assert_eq!(f_four, f_seq, "4-thread finished count matches sequential");
        assert_eq!(one.hash(), seq.hash(), "1-thread hash matches sequential");
        assert_eq!(four.hash(), seq.hash(), "4-thread hash matches sequential");

        let expected_items = [BeltItem { gap: 10, kind: 0 }, BeltItem { gap: 20, kind: 1 }];
        for (world, label) in [(&seq, "seq"), (&one, "1-thread"), (&four, "4-thread")] {
            assert_eq!(
                world.get::<Machine>(producer1).expect("alive").made,
                1,
                "{label}: fast-path producer inserted into opened shortened belt"
            );
            assert_eq!(
                world.get::<Machine>(producer2).expect("alive").made,
                1,
                "{label}: fallback-path producer inserted into opened shortened belt"
            );
            assert_eq!(
                world.get::<Belt>(belt1).expect("alive").items.as_slice(),
                expected_items,
                "{label}: belt1 items"
            );
            assert_eq!(
                world.get::<Belt>(belt2).expect("alive").items.as_slice(),
                expected_items,
                "{label}: belt2 items"
            );
        }
    }
}
