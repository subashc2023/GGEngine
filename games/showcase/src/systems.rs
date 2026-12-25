//! What the showcase's ticks run: its commands, and the systems of its components.

use std::fmt::Write as _;

use gg_engine::prelude::*;
use gg_engine::reflect::Value;
use gg_engine::{
    AnimationStates, CharacterController2D, Circle, Curve, Data, Ease, EntityId, Job, JobClip,
    Joint3D, MeshDraw, ParamValue, ParticleEmitter, Pipe, PipeNetwork, Prefab, PrefabRoot, Rewind,
    SoundOptions, Text, TileMap, Tween, Walker, step_belts, step_colony, step_fields,
    step_machines, step_networks, turn_looks,
};

use crate::components::{
    Burster, Chime, Hud, Launch, Plasma, Quarry, Scenery, StateLabel, Tether, Themes, View,
};
use crate::{Command, DIGGER, Play, Waves};

/// The thickness a chime's ring thins back to after its flash.
pub(crate) const RING: f32 = 0.12;

/// A chime's volume, about -10.5 dB. The bell and the pluck are about -17 dBFS RMS, peaking near
/// full scale: this brings them level with the menus' music, about -28.
const CHIME: SoundOptions = SoundOptions {
    volume: 0.3,
    pitch: 1.0,
};

/// Applies `command` to `world`.
pub(crate) fn apply(world: &mut World, command: &Command) {
    match *command {
        Command::Click => {
            for hud in world.query_mut::<&mut Hud>() {
                hud.clicks = hud.clicks.saturating_add(1);
            }
        }
        Command::Change {
            ref widget,
            ref value,
        } => {
            for themes in world.query_mut::<&mut Themes>() {
                themes.changes = themes.changes.saturating_add(1);
                themes.changed.clear();
                themes.changed.push_str(widget);
                themes.changed.push(' ');
                themes.changed.push_str(value);
            }
        }
        Command::SwapTheme => {
            for themes in world.query_mut::<&mut Themes>() {
                themes.brutal = !themes.brutal;
            }
        }
        Command::Scene { ref path } => {
            // `village.ron`'s timekeeper may have changed it, and no other scene would put it back.
            world.set_time_scale(1.0);
            world.change_scene(path);
        }
        Command::Look { by } => turn_looks(world, by),
        Command::View { order } => {
            if world.query::<&View>().any(|view| view.order == order) {
                for (camera, view) in world.query_mut::<(&mut Camera, &View)>() {
                    camera.primary = view.order == order;
                }
                stage(world, order);
            }
        }
        Command::Aim { stick } => {
            // Only as the player's device changes, so the list's room is no frame's.
            let diggers: Vec<Entity> =
                (world.entities(Some(DIGGER)).into_iter().flatten()).collect();
            for digger in diggers {
                if let Err(error) = world.set_field(digger, DIGGER, "stick", &Value::Bool(stick)) {
                    warn!(code = error.code().as_str(), "{error:#}");
                }
            }
        }
    }
}

/// Puts the [`Scenery`] of the view of `order` in place of the other views': takes their
/// instances away, then spawns its own at the identity unless the world holds one. Nothing changes
/// for a view without scenery.
fn stage(world: &mut World, order: u32) {
    let sceneries: Vec<(u32, Prefab)> = (world.query::<(&View, &Scenery)>())
        .filter_map(|(view, scenery)| Some((view.order, scenery.prefab?)))
        .collect();
    let Some(&(_, shown)) = sceneries.iter().find(|&&(of, _)| of == order) else {
        return;
    };
    let others: Vec<Entity> = (world.query::<(Entity, &PrefabRoot)>())
        .filter(|&(_, root)| root.0 != shown && sceneries.iter().any(|&(_, of)| of == root.0))
        .map(|(entity, _)| entity)
        .collect();
    for entity in others {
        // An instance inside another's goes with the outer one.
        if world.contains(entity) {
            world.despawn(entity).expect("alive");
        }
    }
    if !world.query::<&PrefabRoot>().any(|root| root.0 == shown)
        && let Err(error) = shown.spawn(world, Transform::IDENTITY)
    {
        warn!(code = error.code().as_str(), "{error:#}");
    }
}

impl Play {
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
            world.play_sound_with(self.tones[tone as usize], Place::On(entity), CHIME);
            let flash = Tween {
                curve: Curve::Quad,
                ease: Ease::Out,
                ..Tween::new("Circle", "thickness", 1.0, RING, 0.6)
            };
            // A chime without a circle rings without one.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a chime without a circle rings without one"
            )]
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
    pub(crate) fn launch(&mut self, world: &mut World) {
        let dt = Tick::SECONDS;
        let launches = world.query_mut::<(Entity, &mut Launch, &Transform, &mut RigidBody3D)>();
        for (entity, launch, transform, body) in launches {
            launch.time += dt;
            if launch.time >= launch.every {
                launch.time -= launch.every;
                let start = Transform {
                    translation: launch.from.as_dvec3(),
                    rotation: Quat::IDENTITY,
                    scale: transform.scale,
                };
                self.launched.push((entity, start));
                body.velocity = launch.velocity;
                body.angular_velocity = Vec3::ZERO;
            }
        }
        for (body, start) in self.launched.drain(..) {
            world.teleport(body, start).expect("a body");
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
        let (square, shader) = self.plasma;
        for (entity, plasma) in world.query::<(Entity, &Plasma)>() {
            let waves = Waves {
                tint: plasma.tint,
                cells: plasma.cells,
                speed: plasma.speed,
                pad: Vec2::ZERO,
            };
            let draw = MeshDraw::new(square, shader, waves);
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

/// Runs `world`'s factory: steps its machines by `data`, then moves the lines' items and solves
/// the networks.
pub(crate) fn craft(world: &mut World, tick: Tick, data: &Data) {
    step_machines(world, tick, data);
    step_belts(world);
    step_networks(world);
    shade_pipes(world);
}

/// Runs `world`'s colonies: steps them and the fields on their tiles, machines trading with the
/// fields by `data`, then has each [`Quarry`] dig what was mined, grow back what's due and post a
/// job on each ore tile without one.
///
/// `tiles` is scratch.
pub(crate) fn colony(world: &mut World, tick: Tick, data: &Data, tiles: &mut Vec<[i64; 2]>) {
    step_colony(world, tick);
    // After the colony and the machines, so the doors its walkers pass, the rooms and the crafts
    // are this tick's.
    step_fields(world, tick, data);
    let quarries = world.query::<(Entity, &Quarry, &TileMap)>();
    let quarries: Vec<Entity> = quarries.map(|(entity, ..)| entity).collect();
    for grid in quarries {
        quarry(world, grid, tick.number, tiles);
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
        let job = Job {
            grid: Some(grid),
            kind: quarry.kind,
            at,
            touch: true,
            work: quarry.work,
            ..Job::default()
        };
        let digs = JobClip {
            name: "dig".to_owned(),
            ..JobClip::default()
        };
        world.spawn((job, digs));
    }
    if world.get::<Quarry>(grid) != Some(&quarry) {
        *world.get_mut::<Quarry>(grid).expect("a quarry") = quarry;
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

/// Dresses `rewind.ron` for its time running back: a violet veil and its sign, and ghosts that
/// trail each gear and the hero. A played-back world is the past's, so this is done over again each
/// tick, and undone on the next forward one. It only draws: no gear moves.
pub(crate) fn dress_rewind(world: &mut World) {
    let Some(back) = world.query::<&Rewind>().next().map(|it| it.rewinding) else {
        return;
    };
    let stale: Vec<Entity> = (world.query::<(Entity, &Name)>())
        .filter(|(_, name)| name.0 == GHOST)
        .map(|(entity, _)| entity)
        .collect();
    for ghost in stale {
        world.despawn(ghost).expect("alive");
    }
    for (name, sprite) in world.query_mut::<(&Name, &mut Sprite)>() {
        match name.0.as_str() {
            "Time veil" => sprite.color.w = if back { 0.3 } else { 0.0 },
            "Rewind sign" => sprite.color.w = if back { 0.9 } else { 0.0 },
            _ => {}
        }
    }
    if !back {
        return;
    }
    // A gear came from where its velocity points from, and goes back there, so what trails it
    // lies ahead of it in its own time.
    let mut trails: Vec<(Transform, Sprite, Vec2)> = world
        .query::<(&Circle, &RigidBody2D, &Transform, &Sprite)>()
        .map(|(_, body, at, sprite)| (*at, *sprite, body.velocity))
        .collect();
    let hero = (world.query::<(&CharacterController2D, &Transform)>())
        .next()
        .map(|(hero, at)| (hero.velocity, at.translation));
    if let Some((velocity, from)) = hero {
        for (name, at, sprite) in world.query::<(&Name, &Transform, &Sprite)>() {
            if name.0 == "Hero art" {
                let mut at = *at;
                at.translation += from;
                trails.push((at, *sprite, velocity));
            }
        }
    }
    for (at, sprite, velocity) in trails {
        if velocity.length_squared() < 1.0 {
            continue;
        }
        for step in 1..=3u8 {
            let mut ghost = at;
            ghost.translation += (velocity * (0.045 * f32::from(step)))
                .extend(-0.01)
                .as_dvec3();
            let mut look = sprite;
            look.color = Vec4::new(0.55, 0.3, 1.0, 0.55 / f32::from(step));
            world.spawn((Name(GHOST.into()), ghost, look));
        }
    }
}

/// The name of [`dress_rewind`]'s ghosts.
const GHOST: &str = "Rewind ghost";
