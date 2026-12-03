//! What the showcase's ticks run: its commands, and the systems of its components.

use std::fmt::Write as _;

use gg_engine::ecs::Without;
use gg_engine::prelude::*;
use gg_engine::reflect::Value;
use gg_engine::{
    AnimationStates, Asleep, Belt, Curve, Ease, EntityId, Job, Joint3D, MeshDraw, ParamValue,
    ParticleEmitter, Pipe, PipeNetwork, Power, PowerNetwork, Text, TileMap, Tween, Walker, Worker,
    step_belts, step_colony, step_networks, turn_looks, wake_due,
};

use crate::components::{
    Burster, Chime, Crafter, Hud, Launch, Menu, Plasma, Quarry, StateLabel, Tether, Widgets,
};
use crate::{Command, Showcase, Waves};

/// The thickness a chime's ring thins back to after its flash.
pub(crate) const RING: f32 = 0.12;

/// Applies `command` to `world`.
pub(crate) fn apply(world: &mut World, command: &Command) {
    match *command {
        Command::Click => {
            for hud in world.query_mut::<&mut Hud>() {
                hud.clicks = hud.clicks.saturating_add(1);
            }
        }
        Command::Press { ref button } => {
            for menu in world.query_mut::<&mut Menu>() {
                menu.presses = menu.presses.saturating_add(1);
                menu.pressed.clone_from(button);
            }
        }
        Command::Change {
            ref widget,
            ref value,
        } => {
            for widgets in world.query_mut::<&mut Widgets>() {
                widgets.changes = widgets.changes.saturating_add(1);
                widgets.changed.clear();
                widgets.changed.push_str(widget);
                widgets.changed.push(' ');
                widgets.changed.push_str(value);
            }
        }
        Command::Scene { ref path } => world.change_scene(path),
        Command::Look { by } => turn_looks(world, by),
        Command::Aim { at } => {
            let at = Value::Vec3(at.extend(0.0));
            for kind in crate::AIMED {
                // A world without the script's type has none to aim.
                let Ok(aimed) = world.entities(Some(kind)) else {
                    continue;
                };
                let aimed: Vec<Entity> = aimed.collect();
                for entity in aimed {
                    // A script edited to drop `aim`, or to make it another kind, leaves it unaimed.
                    let _ = world.set_field(entity, kind, "aim", &at);
                }
            }
        }
    }
}

impl Showcase {
    /// Rings each of `world`'s chimes whose time has come, from its entity, and flashes its circle.
    pub(crate) fn ring(&mut self, world: &mut World) {
        let dt = Tick::SECONDS;
        for (entity, chime) in world.query_mut::<(Entity, &mut Chime)>() {
            chime.time += dt;
            if chime.time >= chime.every {
                chime.time -= chime.every;
                self.rang.push((entity, chime.tone));
            }
        }
        for (entity, tone) in self.rang.drain(..) {
            if let Some(assets) = &self.assets {
                world.play_sound(assets.tones[tone as usize], Place::On(entity));
            }
            let flash = Tween {
                curve: Curve::Quad,
                ease: Ease::Out,
                ..Tween::new("Circle", "thickness", 1.0, RING, 0.6)
            };
            // A chime without a circle rings without one.
            let _ = world.tween(entity, flash);
        }
    }

    /// Bursts each of `world`'s bursters' emitters whose time has come.
    pub(crate) fn burst(world: &mut World) {
        let dt = Tick::SECONDS;
        for (burster, emitter) in world.query_mut::<(&mut Burster, &mut ParticleEmitter)>() {
            burster.time += dt;
            if burster.time >= burster.every {
                burster.time -= burster.every;
                emitter.burst_count = emitter.burst_count.wrapping_add(1);
            }
        }
    }

    /// Fires each of `world`'s launches' bodies whose time has come.
    pub(crate) fn launch(world: &mut World) {
        let dt = Tick::SECONDS;
        let launches = world.query_mut::<(&mut Launch, &mut Transform, &mut RigidBody3D)>();
        for (launch, transform, body) in launches {
            launch.time += dt;
            if launch.time >= launch.every {
                launch.time -= launch.every;
                transform.translation = launch.from.as_dvec3();
                transform.rotation = Quat::IDENTITY;
                body.velocity = launch.velocity;
                body.angular_velocity = Vec3::ZERO;
            }
        }
    }

    /// Places each of `world`'s tethers between its joint's anchors, as its bodies are now.
    /// A tether already in place isn't written. A tether whose joint lacks a body stays put.
    pub(crate) fn tether(&mut self, world: &mut World) {
        let anchored = |body: Option<Entity>, anchor: Vec3| {
            let transform = world.get::<Transform>(body?)?;
            Some(transform.matrix().transform_point3(anchor.as_dvec3()))
        };
        for (entity, tether, joint) in world.query::<(Entity, &Tether, &Joint3D)>() {
            let (Some(from), Some(to)) = (
                anchored(joint.body_a, joint.anchor_a),
                anchored(joint.body_b, joint.anchor_b),
            ) else {
                continue;
            };
            let along = (to - from).as_vec3();
            let placed = Transform {
                translation: (from + to) * 0.5,
                rotation: Quat::from_rotation_arc(Vec3::Y, along.normalize_or(Vec3::Y)),
                scale: Vec3::new(tether.thickness, along.length(), tether.thickness),
            };
            if world.get::<Transform>(entity) != Some(&placed) {
                self.tethered.push((entity, placed));
            }
        }
        for (entity, placed) in self.tethered.drain(..) {
            world
                .insert(entity, placed)
                .expect("the tether's entity, found this tick");
        }
    }

    /// Gives each of `world`'s plasmas its draw with the showcase's shader, as its fields are now.
    pub(crate) fn shade(&mut self, world: &mut World) {
        let Some(assets) = &self.assets else {
            return;
        };
        for (entity, plasma) in world.query::<(Entity, &Plasma)>() {
            let waves = Waves {
                tint: plasma.tint,
                cells: plasma.cells,
                speed: plasma.speed,
                pad: Vec2::ZERO,
            };
            let draw = MeshDraw::new(assets.square, assets.plasma, waves);
            if world.get::<MeshDraw>(entity) != Some(&draw) {
                self.drawn.push((entity, draw));
            }
        }
        for (entity, draw) in self.drawn.drain(..) {
            world
                .insert(entity, draw)
                .expect("the plasma's entity, found this tick");
        }
    }

    /// Has each of `world`'s state labels say its state machine's state and speed, where those
    /// changed.
    pub(crate) fn label(&mut self, world: &mut World) {
        let labels = world.query::<(Entity, &StateLabel)>();
        self.labeled
            .extend(labels.map(|(entity, label)| (entity, label.of)));
        for (entity, of) in self.labeled.drain(..) {
            let Some(machine) = of.and_then(|of| world.get::<AnimationStates>(of)) else {
                continue;
            };
            let speed = match machine.param("speed") {
                Some(ParamValue::Float(speed)) => speed,
                _ => 0.0,
            };
            self.label.clear();
            let state = &machine.state;
            write!(self.label, "{state}  ·  speed {speed:.1}").expect("a string takes any text");
            let changed = world.get::<Text>(entity);
            if changed.is_some_and(|text| text.text != self.label)
                && let Some(text) = world.get_mut::<Text>(entity)
            {
                text.text.clone_from(&self.label);
            }
        }
    }
}

/// Runs `world`'s factory: wakes the crafters due, has each awake one finish its craft and start
/// the next, then moves the lines' items and solves the networks.
///
/// A crafter woken early, by an item arriving while it crafts, sleeps again until its craft is
/// done.
pub(crate) fn craft(world: &mut World, tick: Tick, busy: &mut Vec<Entity>) {
    wake_due(world, tick);
    busy.clear();
    busy.extend(
        (world.query::<(Entity, &Crafter, Without<Asleep>)>()).map(|(entity, _, ())| entity),
    );
    busy.sort_unstable_by_key(|&entity| world.id(entity));
    for &entity in busy.iter() {
        let mut crafter = *world.get::<Crafter>(entity).expect("busy");
        let until = match crafter.done_at {
            Some(done) if done > tick.number => Some(done),
            done => {
                if done.is_some() && !put(world, crafter.output, crafter.makes) {
                    // Its output is full: it tries again soon.
                    world.sleep(entity, Some(tick.number + 8)).expect("busy");
                    continue;
                }
                crafter.made += u32::from(done.is_some());
                crafter.done_at = None;
                let took = match crafter.input {
                    None => true,
                    Some(line) => (world.get_mut::<Belt>(line))
                        .and_then(Belt::take_front)
                        .is_some(),
                };
                if took {
                    // Slowed to its network's satisfaction, if it has one.
                    let network = world.get::<Power>(entity).and_then(|power| power.network);
                    let network = network.and_then(|network| world.get::<PowerNetwork>(network));
                    let share = network.map_or(1.0, |network| network.satisfied).max(0.1);
                    let ticks = (crafter.ticks as f32 / share).ceil() as u64;
                    crafter.done_at = Some(tick.number + ticks.max(1));
                }
                crafter.done_at
            }
        };
        *world.get_mut::<Crafter>(entity).expect("busy") = crafter;
        world.sleep(entity, until).expect("busy");
    }
    step_belts(world);
    step_networks(world);
    shade_pipes(world);
}

/// Colors of colonists by what they do: nothing, then each kind of job.
const DOING: [Vec4; 5] = [
    Vec4::new(0.6, 0.6, 0.65, 1.0),
    Vec4::new(0.9, 0.85, 0.5, 1.0),
    Vec4::new(1.0, 0.55, 0.15, 1.0),
    Vec4::new(0.35, 0.85, 0.35, 1.0),
    Vec4::new(0.4, 0.6, 1.0, 1.0),
];

/// Runs `world`'s colonies: steps them, then has each [`Quarry`] dig what was mined, grow back
/// what's due and post a job on each ore tile without one, and tints colonists by what they do.
///
/// `tiles` is scratch.
pub(crate) fn colony(world: &mut World, tick: Tick, tiles: &mut Vec<[i64; 2]>) {
    step_colony(world, tick);
    let quarries = world.query::<(Entity, &Quarry, &TileMap)>();
    let quarries: Vec<Entity> = quarries.map(|(entity, ..)| entity).collect();
    for grid in quarries {
        quarry(world, grid, tick.number, tiles);
    }
    let workers = world.query::<(Entity, &Worker, &Sprite)>();
    let tints: Vec<(Entity, Vec4)> = workers
        .map(|(entity, worker, sprite)| {
            let job = worker.job.and_then(|job| world.get::<Job>(job));
            let doing = job.map_or(0, |job| (job.kind as usize + 1).min(DOING.len() - 1));
            (entity, DOING[doing], sprite.color)
        })
        .filter(|&(_, tint, color)| tint != color)
        .map(|(entity, tint, _)| (entity, tint))
        .collect();
    for (entity, tint) in tints {
        world.get_mut::<Sprite>(entity).expect("a worker").color = tint;
    }
}

/// One tick of `grid`'s [`Quarry`] at tick `now`.
fn quarry(world: &mut World, grid: Entity, now: u64, tiles: &mut Vec<[i64; 2]>) {
    let mut quarry = world.get::<Quarry>(grid).expect("a quarry").clone();
    let symbol = |text: &str| text.chars().next().unwrap_or(' ');
    let (ore, ground) = (symbol(&quarry.ore), symbol(&quarry.ground));
    // Mined: the jobs done, in ID order.
    let mut done: Vec<(EntityId, Entity, [i64; 2])> = (world.query::<(Entity, &Job)>())
        .filter(|(_, job)| job.done && job.kind == quarry.kind && job.grid == Some(grid))
        .filter_map(|(entity, job)| Some((world.id(entity)?, entity, job.at)))
        .collect();
    done.sort_unstable();
    for (_, job, [column, row]) in done {
        world.despawn(job).expect("a job");
        let map = world.get_mut::<TileMap>(grid).expect("a quarry's map");
        if map.set(column as u32, row as u32, ground) {
            quarry
                .mined
                .push([column, row, (now + u64::from(quarry.regrow)) as i64]);
        }
    }
    // Grown back: the oldest due, unless a colonist stands there or steps onto it.
    tiles.clear();
    tiles.extend((world.query::<&Walker>()).flat_map(|walker| [walker.tile, walker.next_tile()]));
    while let Some(&[column, row, due]) = quarry.mined.first() {
        if due > now as i64 || tiles.contains(&[column, row]) {
            break;
        }
        quarry.mined.remove(0);
        let map = world.get_mut::<TileMap>(grid).expect("a quarry's map");
        map.set(column as u32, row as u32, ore);
    }
    // Posted: a job on each ore tile without one, row by row.
    tiles.clear();
    tiles.extend(
        (world.query::<&Job>())
            .filter(|job| job.kind == quarry.kind && job.grid == Some(grid))
            .map(|job| job.at),
    );
    tiles.sort_unstable();
    let map = world.get::<TileMap>(grid).expect("a quarry's map");
    let ores: Vec<[i64; 2]> = (0..)
        .zip(&map.tiles)
        .flat_map(|(row, text)| {
            (0..)
                .zip(text.chars())
                .filter(move |&(_, at)| at == ore)
                .map(move |(column, _)| [column, row])
        })
        .filter(|tile| tiles.binary_search(tile).is_err())
        .collect();
    for at in ores {
        world.spawn(Job {
            grid: Some(grid),
            kind: quarry.kind,
            at,
            touch: true,
            work: quarry.work,
            ..Job::default()
        });
    }
    if world.get::<Quarry>(grid) != Some(&quarry) {
        *world.get_mut::<Quarry>(grid).expect("a quarry") = quarry;
    }
}

/// Puts an item of `kind` at the start of `line`, if it has room, or sinks it without a line.
fn put(world: &mut World, line: Option<Entity>, kind: u32) -> bool {
    match line.and_then(|line| world.get_mut::<Belt>(line)) {
        Some(belt) => belt.insert(0, kind),
        None => line.is_none(),
    }
}

/// Fills each pipe's tint with its network's share of fluid: dark when empty, blue when full.
fn shade_pipes(world: &mut World) {
    let pipes = world.query::<(Entity, &Pipe, &Tint)>();
    let fills: Vec<(Entity, f32)> = pipes
        .map(|(entity, pipe, _)| {
            let network = pipe
                .network
                .and_then(|network| world.get::<PipeNetwork>(network));
            let fill = network.map_or(0.0, |network| {
                network.contents as f32 / network.capacity.max(1) as f32
            });
            (entity, fill)
        })
        .collect();
    for (entity, fill) in fills {
        let tint = Vec4::new(0.25, 0.3 + 0.3 * fill, 0.35 + 0.65 * fill, 1.0);
        let shown = world.get_mut::<Tint>(entity).expect("a pipe with a tint");
        if shown.0 != tint {
            shown.0 = tint;
        }
    }
}
