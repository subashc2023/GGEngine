//! Characters' gaits: a baked sheet's clips played as the character that shows them moves.

use std::mem;

use gg_core::math::{DVec2, DVec3, Vec2, libm, to_radians};
use gg_renderer::Sprite;

use super::{Flipbook, Playback, SheetClip, baked};
use crate::{
    CharacterController2D, Component, Entity, Haul, Job, JobClip, PlatformerMotor, Reflect, Tick,
    Transform, Walker, Worker, World,
};
use gg_world::sheet::{NamedCells, SheetCells};

/// The share of a tick's change of speed a gait takes in at once: a jostled walker doesn't
/// flicker, and one that stops stands within a tenth of a second.
const SOON: f32 = 0.3;

/// The most metres gone in a tick that count as walking. Past it, something put the entity there.
const LEAP: f64 = 1.0;

/// Ticks off the ground, not rising, before it falls: a bump in the ground isn't a drop.
const BUMP: u32 = 3;

/// How far past the middle between two rows it turns before it faces the next, in radians, so a
/// walk along the middle doesn't flicker.
const TURN: f32 = 0.12;

/// The least and most a clip slows and speeds up to keep its feet from sliding.
const RATES: [f32; 2] = [0.5, 1.5];

/// Has a baked character walk as its entity moves: it plays the clip and faces the way it goes.
///
/// It goes on what moves, beside a [`NavAgent`](crate::NavAgent), a [`Walker`], a
/// [`PlatformerMotor`] or a script. The character is the entity's own [`SheetClip`], or those of
/// its children. Their sheets' clips are found by name:
///
/// | Clip | Plays |
/// |---|---|
/// | `idle` | As it stands |
/// | `walk`, `run` | As it goes, as much faster than their own speed as it is |
/// | `fly`, `hover` | As one that [`flies`](Self::flies) goes, as `walk` does, and as it stays |
/// | `jump`, `fall`, `land` | In the air by a [`CharacterController2D`] with gravity, and as it lands standing |
/// | `roll`, `dash` | As its motor rolls and dashes |
/// | `carry`, `hold` | As it goes and stands with a [`Worker`]'s load |
/// | A [`JobClip`]'s | As its worker works at that job |
///
/// - **Feet.** They don't slide while it goes from half to one and a half times its clip's own speed.
///   Past that a stride would flicker, so they slide instead. A clip without a speed plays at its own
///   rate.
/// - **Missing clips.** A sheet needs only those its character uses. `walk` and `run` stand in for
///   each other, and so do `jump` and `fall`. A dash without its own runs. Loads and jobs without
///   theirs don't show.
/// - **Flying.** A sheet with `fly` or `hover` and neither `walk` nor `run` flies. A bat's or a bird's has
///   both, so say it with [`flies`](Self::flies), and unset that as it lands.
/// - **Facing.** A sheet of several directions shows the nearest. One of a single direction is
///   mirrored to go left. In a 3D scene, set [`y_up`](Self::y_up): it then shows its back as it goes
///   into the scene.
/// - **A game's own clips.** One a game plays, such as `slash`, goes on to its end, and then the
///   gait does. One that loops goes on until the game plays `idle`. `die` stays on its last cell.
/// - **What counts as going.** How far the entity went since the last tick. A character with
///   gravity goes by its own velocity across, so a lift that carries it doesn't make it walk, and
///   one held by a wall stands.
///
/// [`step_animation`](super::step_animation) steps it, so it shows the last tick's movement.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Gait {
    /// How fast it goes to run, in metres a second. At 0 it runs when that's nearer its run's speed
    /// than its walk's.
    #[reflect(min = 0.0)]
    pub run_from: f32,
    /// Which way it faces, on the ground or across: the way it last went. A game turns it as it
    /// stands by setting this. If `y_up`, its y is into the scene.
    pub facing: Vec2,
    /// How fast it goes, in metres a second, evened over a few ticks.
    pub velocity: Vec2,
    /// What it does.
    pub pace: GaitPace,
    /// The ticks since it last stood on the ground, with gravity.
    pub air: u32,
    /// Where it was at the last tick, in its parent's space.
    pub from: Option<DVec3>,
    /// Whether y is up, as in a 3D scene: it goes over the ground along x and z, and -z is into the
    /// scene. Off, it goes along x and y, as in a 2D world, whose ground a tilted view may see.
    #[reflect(default = false, hashed_when_set)]
    pub y_up: bool,
    /// Whether it flies: it plays `fly` as it goes and `hover` as it stays, up and down too, and never
    /// jumps or falls.
    #[reflect(default = false, hashed_when_set)]
    pub flies: bool,
}

/// What a [`Gait`] has its character do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum GaitPace {
    #[default]
    Idle,
    Walk,
    Run,
    Jump,
    Fall,
    Land,
    Roll,
    Dash,
    /// Going with a load.
    Carry,
    /// Standing with a load.
    Hold,
    /// Working at a job with a [`JobClip`].
    Work,
    /// Going through the air by itself.
    Fly,
    /// Staying where it is in the air.
    Hover,
}

impl Default for Gait {
    fn default() -> Self {
        Self {
            run_from: 0.0,
            facing: Vec2::NEG_Y,
            velocity: Vec2::ZERO,
            pace: GaitPace::Idle,
            air: 0,
            from: None,
            y_up: false,
            flies: false,
        }
    }
}

impl GaitPace {
    /// The clips that show it, the first a sheet has.
    fn clips(self) -> &'static [&'static str] {
        match self {
            Self::Idle => &["idle"],
            Self::Walk => &["walk", "run", "idle"],
            Self::Run => &["run", "walk", "idle"],
            Self::Jump => &["jump", "fall", "idle"],
            Self::Fall => &["fall", "jump", "idle"],
            Self::Land => &["land", "idle"],
            Self::Roll => &["roll", "run", "walk", "idle"],
            Self::Dash => &["dash", "run", "walk", "idle"],
            Self::Carry => &["carry", "walk", "run", "idle"],
            Self::Hold => &["hold", "idle"],
            // Its job names its clip.
            Self::Work => &["idle"],
            Self::Fly => &["fly", "hover", "run", "walk", "idle"],
            Self::Hover => &["hover", "fly", "idle"],
        }
    }

    /// Whether its clip goes as fast as it does.
    fn goes(self) -> bool {
        matches!(self, Self::Walk | Self::Run | Self::Carry | Self::Fly)
    }
}

/// How an entity moves, by the components that move it.
struct Moving {
    at: DVec3,
    body: Option<CharacterController2D>,
    motor: Option<Motor>,
    /// Whether it carries a load.
    loaded: bool,
    /// The job it works at, if it has a clip, and the way that has it face.
    works: Option<(Entity, Option<Vec2>)>,
}

/// What a gait needs of a [`PlatformerMotor`].
struct Motor {
    facing: f32,
    dashing: bool,
    /// How long its roll takes, as it rolls.
    roll: Option<f32>,
}

impl Moving {
    fn of(world: &World, entity: Entity) -> Option<Self> {
        let motor = world.get::<PlatformerMotor>(entity);
        let worker = world.get::<Worker>(entity);
        Some(Self {
            loaded: worker.is_some_and(|worker| worker.load > 0),
            works: worker.and_then(|worker| working(world, entity, worker)),
            at: world.get::<Transform>(entity)?.translation,
            body: world.get::<CharacterController2D>(entity).copied(),
            motor: motor.map(|motor| Motor {
                facing: motor.facing,
                dashing: motor.dashing > 0 || motor.freeze > 0,
                roll: (motor.rolling > 0).then_some(motor.roll_time),
            }),
        })
    }

    /// Its body, if gravity pulls it down: a motor's always, as a dash alone sets its gravity to 0.
    fn falls(&self) -> Option<&CharacterController2D> {
        let falls = |body: &&CharacterController2D| self.motor.is_some() || body.gravity != 0.0;
        self.body.as_ref().filter(falls)
    }
}

/// The job with a clip that `worker` works at, `entity`'s walker being there, and the way it faces.
fn working(world: &World, entity: Entity, worker: &Worker) -> Option<(Entity, Option<Vec2>)> {
    let job = worker.job?;
    let clip = world.get::<JobClip>(job)?;
    let walker = world.get::<Walker>(entity)?;
    let haul = world.get::<Haul>(job);
    // A haul's work is at its drop.
    if !walker.arrived || haul.is_some() && worker.load == 0 {
        return None;
    }
    let faces = match (clip.facing == Vec2::ZERO, haul) {
        (false, _) => clip.facing,
        (true, haul) => {
            let [column, row] = haul.map_or(world.get::<Job>(job)?.at, |haul| haul.to);
            let [from, down] = walker.tile;
            // Rows go down.
            Vec2::new((column - from) as f32, (down - row) as f32)
        }
    };
    Some((job, faces.try_normalize()))
}

impl Gait {
    /// Takes in how `moving` moved since the last tick.
    fn takes(&mut self, moving: &Moving) {
        let gone = moving.at - self.from.unwrap_or(moving.at);
        let gone = match self.y_up {
            true => DVec2::new(gone.x, -gone.z),
            false => gone.truncate(),
        };
        self.from = Some(moving.at);
        let mut goes = match gone.length() <= LEAP {
            true => gone.as_vec2() / Tick::SECONDS,
            false => Vec2::ZERO,
        };
        self.air = match moving.falls().filter(|_| !self.flies) {
            Some(body) => {
                let means = body.velocity.x;
                goes = match goes.x.abs() > means.abs() * 0.1 {
                    true => Vec2::new(means, 0.0),
                    false => Vec2::ZERO,
                };
                match body.grounded {
                    true => 0,
                    false => self.air.saturating_add(1),
                }
            }
            None => 0,
        };
        self.velocity = match moving.works {
            // Its feet are down from the first.
            Some(_) => Vec2::ZERO,
            None => self.velocity.lerp(goes, SOON),
        };
        // Rests, so that a still entity's gait is marked unchanged.
        if goes == Vec2::ZERO && self.velocity.length_squared() < 1e-6 {
            self.velocity = Vec2::ZERO;
        }
        if let Some(motor) = &moving.motor {
            self.facing = Vec2::new(motor.facing, 0.0);
        } else if let Some((_, Some(faces))) = moving.works {
            self.facing = faces;
        } else if self.velocity.length() > 0.1 {
            self.facing = self.velocity.normalize();
        }
    }

    /// What it does now, shown by `clips` at `size` times their own. `landed` is whether a landing
    /// it shows is over.
    fn paces(&self, moving: &Moving, clips: Clips<'_>, size: f32, landed: bool) -> GaitPace {
        if let Some(motor) = &moving.motor {
            if motor.roll.is_some() {
                return GaitPace::Roll;
            }
            if motor.dashing {
                return GaitPace::Dash;
            }
        }
        let speed = self.velocity.length();
        let still = match self.pace.goes() {
            true => 0.08,
            false => 0.15,
        };
        if self.flies || clips.fly() {
            let own = clips.named("fly").map_or(0.0, |named| named.speed * size);
            let slowest = if own > 0.0 { own } else { 1.0 };
            return match speed < slowest * still {
                true => GaitPace::Hover,
                false => GaitPace::Fly,
            };
        }
        if let Some(body) = moving.falls()
            && self.air > 0
        {
            if body.velocity.y > 0.0 {
                return GaitPace::Jump;
            }
            if self.air > BUMP {
                return GaitPace::Fall;
            }
        }
        let [walk, run] = ["walk", "run"].map(|name| {
            let speed = clips.named(name).map_or(0.0, |named| named.speed);
            speed * size
        });
        let slowest = match (walk > 0.0, run > 0.0) {
            (true, _) => walk,
            (false, true) => run,
            (false, false) => 1.0,
        };
        if speed < slowest * still {
            let lands = match self.pace {
                GaitPace::Jump | GaitPace::Fall => clips.named("land").is_some(),
                GaitPace::Land => !landed,
                _ => false,
            };
            return match (lands, moving.loaded) {
                (true, _) => GaitPace::Land,
                (false, true) => GaitPace::Hold,
                (false, false) => GaitPace::Idle,
            };
        }
        if moving.loaded && clips.named("carry").is_some() {
            return GaitPace::Carry;
        }
        let from = match self.run_from > 0.0 {
            true => self.run_from,
            false if walk > 0.0 && run > 0.0 => (walk * run).sqrt(),
            false => f32::INFINITY,
        };
        let from = match self.pace {
            GaitPace::Run => from * 0.85,
            _ => from,
        };
        match speed > from {
            true => GaitPace::Run,
            false => GaitPace::Walk,
        }
    }

    /// The row of `cells` nearest the way it faces, from row `was`.
    fn row(&self, cells: &SheetCells, was: u32) -> u32 {
        use std::f32::consts::{PI, TAU};
        let rows = cells.directions.max(1);
        let apart = TAU / rows as f32;
        let faces = libm::atan2f(self.facing.y, self.facing.x) - to_radians(cells.front);
        let off = faces - was.min(rows - 1) as f32 * apart;
        // From -π to π.
        let off = off - (off / TAU).round() * TAU;
        if !off.is_finite() || off.abs() <= (apart / 2.0 + TURN).min(PI) {
            return was.min(rows - 1);
        }
        let row = (faces / apart).round() as i64;
        row.rem_euclid(i64::from(rows)) as u32
    }

    /// Whether a sheet of one direction shows mirrored, from whether it `was`.
    fn mirrored(&self, cells: &SheetCells, was: bool) -> bool {
        // Art that faces the viewer mirrors like art that faces right.
        let across = match libm::cosf(to_radians(cells.front)) < -0.01 {
            true => -self.facing.x,
            false => self.facing.x,
        };
        match across.abs() > 0.2 {
            true => across < 0.0,
            false => was,
        }
    }
}

/// A model's clips in its sheet.
#[derive(Clone, Copy)]
struct Clips<'a> {
    cells: &'a SheetCells,
    model: &'a str,
}

impl<'a> Clips<'a> {
    fn named(self, name: &str) -> Option<&'a NamedCells> {
        let mut names = self.cells.names.iter();
        names.find(|named| named.clip == name && named.model == self.model)
    }

    /// Whether they're of what only flies.
    fn fly(self) -> bool {
        let has = |name| self.named(name).is_some();
        (has("fly") || has("hover")) && !has("walk") && !has("run")
    }

    fn of(self, pace: GaitPace) -> Option<&'a NamedCells> {
        pace.clips().iter().find_map(|name| self.named(name))
    }
}

/// Whether `book` played once and is over.
fn over(book: &Flipbook) -> bool {
    book.playback == Playback::Once && book.time * book.rate >= book.frames as f32
}

/// Has `book` play `rate` cells a second from the cell it's on.
fn pace_at(book: &mut Flipbook, rate: f32) {
    if (book.rate - rate).abs() > rate * 0.01 && rate > 0.0 {
        book.time *= book.rate / rate;
        book.rate = rate;
    }
}

/// The gaits' entities and one's characters, kept between ticks. Allocates nothing once grown.
#[derive(Default)]
struct Scratch {
    gaits: Vec<Entity>,
    drawn: Vec<Entity>,
}

impl Clone for Scratch {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Has each [`Gait`]'s character show how its entity moved since the last tick.
///
/// Runs before [`SheetClip`]s step, which find the cells of the clips it names.
pub(super) fn step(world: &mut World) {
    if world.query::<&Gait>().next().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    let kept = world.resource_mut::<Scratch>().map(mem::take);
    let mut scratch = kept.unwrap_or_default();
    scratch.gaits.clear();
    let gaits = world.query::<(Entity, &Gait)>();
    scratch.gaits.extend(gaits.map(|(entity, _)| entity));
    // Each writes its own entity and children alone, so their order doesn't matter.
    for &entity in &scratch.gaits {
        walk(world, entity, &mut scratch.drawn);
    }
    match world.resource_mut::<Scratch>() {
        Some(kept) => *kept = scratch,
        None => drop(world.insert_resource(scratch)),
    }
}

/// Steps `entity`'s gait and the characters that show it, which it lists in `drawn`.
fn walk(world: &mut World, entity: Entity, drawn: &mut Vec<Entity>) {
    let Some(moving) = Moving::of(world, entity) else {
        return;
    };
    let was = *world.get::<Gait>(entity).expect("queried with one");
    let mut gait = was;
    gait.takes(&moving);
    drawn.clear();
    let shows = |&at: &Entity| world.get::<SheetClip>(at).is_some();
    match shows(&entity) {
        true => drawn.push(entity),
        false => drawn.extend(world.children(entity).expect("alive").filter(shows)),
    }
    let assets = world.shared_assets().clone();
    let mut paced = false;
    for &at in drawn.iter() {
        let sheet = world.get::<Sprite>(at).and_then(|sprite| sprite.texture);
        let Some(sheet) = sheet.and_then(|texture| assets.sheet(texture)) else {
            continue;
        };
        let cells = &sheet.cells;
        let (Some(clip), Some(book)) = (world.get::<SheetClip>(at), world.get::<Flipbook>(at))
        else {
            continue;
        };
        let Some(shown) = cells.named(&clip.name) else {
            continue;
        };
        let clips = Clips {
            cells,
            model: &shown.model,
        };
        let size = drawn_size(world, entity, at, clip);
        let job = moving.works.and_then(|(job, _)| world.get::<JobClip>(job));
        let works = job.and_then(|job| clips.named(&job.name));
        // The first character's clips say how fast it runs, and how long it lands.
        if !paced {
            gait.pace = match works {
                Some(_) => GaitPace::Work,
                None => gait.paces(&moving, clips, size, over(book)),
            };
            paced = true;
        }
        // Once it's done with a job, what it played there isn't known, but that it went round.
        let its = ["idle", "walk", "run"].contains(&&*shown.clip)
            || (gait.flies || clips.fly()) && ["fly", "hover"].contains(&&*shown.clip)
            || clips.of(was.pace).is_some_and(|named| named == shown)
            || was.pace == GaitPace::Work && works.map_or(shown.loops, |works| works == shown);
        let held = !its && (baked::unstarted(clip) || !over(book) || shown.clip == "die");
        turn(world, at, &gait, cells);
        let next = works.or_else(|| clips.of(gait.pace));
        if let Some(next) = next.filter(|_| !held) {
            play(world, at, [shown, next]);
            let speed = gait.velocity.length() / size;
            let rate = match (
                gait.pace,
                moving.motor.as_ref().and_then(|motor| motor.roll),
            ) {
                (GaitPace::Roll, Some(seconds)) if seconds > 0.0 => next.frames as f32 / seconds,
                (pace, _) if pace.goes() && next.speed > 0.0 => {
                    next.rate * (speed / next.speed).clamp(RATES[0], RATES[1])
                }
                _ => continue,
            };
            pace_at(world.get_mut::<Flipbook>(at).expect("found"), rate);
        }
    }
    if gait != was {
        *world.get_mut::<Gait>(entity).expect("queried with one") = gait;
    }
}

/// How large `at` draws `clip`, a character of `entity`'s, as a multiple of its own size.
fn drawn_size(world: &World, entity: Entity, at: Entity, clip: &SheetClip) -> f32 {
    let tall = |of: Entity| world.get::<Transform>(of).map_or(1.0, |t| t.scale.y.abs());
    let own = match clip.span.y > 0.0 {
        true => tall(at) / clip.span.y,
        false => tall(at),
    };
    let size = match at == entity {
        true => own,
        false => own * tall(entity),
    };
    match size.is_finite() && size > 0.0 {
        true => size,
        false => 1.0,
    }
}

/// Faces `at`'s sprite the way `gait` does, by a row of `cells` or mirrored.
fn turn(world: &mut World, at: Entity, gait: &Gait, cells: &SheetCells) {
    if cells.directions > 1 {
        let was = world.get::<SheetClip>(at).expect("found").direction;
        let row = gait.row(cells, was);
        if row != was {
            world.get_mut::<SheetClip>(at).expect("found").direction = row;
        }
        return;
    }
    let was = baked::mirrored(world.get::<Sprite>(at).expect("found"));
    if gait.mirrored(cells, was) != was {
        let [left, right] = &mut world.get_mut::<Sprite>(at).expect("found").rect;
        mem::swap(&mut left.x, &mut right.x);
    }
}

/// Has `at` play `next` in place of `shown`, from its start.
///
/// A walk that breaks into a run goes on from the same share of its round, so its feet agree.
fn play(world: &mut World, at: Entity, [shown, next]: [&NamedCells; 2]) {
    if next == shown {
        return;
    }
    let book = world.get_mut::<Flipbook>(at).expect("found");
    let share = match shown.speed > 0.0 && next.speed > 0.0 && next.loops {
        true => (book.time * book.rate / shown.frames as f32).clamp(0.0, 1.0),
        false => 0.0,
    };
    baked::start(book, next);
    if share > 0.0 && next.rate > 0.0 {
        book.time = share * next.frames as f32 / next.rate;
    }
    let clip = world.get_mut::<SheetClip>(at).expect("found");
    clip.name.clear();
    clip.name.push_str(&next.model);
    clip.name.push('/');
    clip.name.push_str(&next.clip);
    clip.shown.clone_from(&clip.name);
    clip.rate = next.rate;
}

#[cfg(test)]
mod tests;
