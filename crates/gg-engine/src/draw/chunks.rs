//! Root sprites indexed by the chunk of the world they stand in, so a frame looks only at the
//! chunks its view overlaps.
//!
//! - A table is indexed when its only drawing is root sprites: it has a [`Transform`] and a
//!   [`Sprite`], no [`Parent`](crate::Parent), nothing else drawing, no
//!   [`Parallax`](crate::Parallax) or [`MotorJuice`](crate::MotorJuice), and no transforms drawn
//!   instead of its own. Other tables draw every row, as before.
//! - Each row is in the chunk its tick's translation is in, on the XY plane. A row that may draw
//!   further than [`REACH`] from there, between ticks too, draws every frame instead: so does a cut
//!   sprite, whose shadow can fall in view from outside it.
//! - A frame brings the index up to date with the rows that joined, moved or changed sprite since
//!   the last, on the job system's threads. Still rows cost nothing.
//! - A frame seen straight down without perspective draws the rows of the chunks its view, grown
//!   by [`REACH`], overlaps. Other views draw every row, unindexed.

use std::collections::HashMap;
use std::mem;
use std::ops::Range;

use gg_core::math::{DVec2, Mat4};
use gg_renderer::Sprite;

use super::Columns;
use crate::chunk_index::chunk_key;
use crate::ecs::{ComponentId, Table};
use crate::interpolation::DrawnTransforms;
use crate::{Entity, Transform, jobs};

/// A chunk's side, in world units: the simulation's chunks' ([`ChunkIndex`](crate::ChunkIndex)).
pub(crate) use crate::chunk_index::CHUNK;

/// How far from its translation an indexed row may draw: half a chunk.
///
/// A row's reach is its scale's X and Y summed, twice what a unit square needs, which leaves room
/// for a billboard standing on its pivot and a snap to whole texels. Between ticks, the reach adds
/// how far the row moved in the latest tick.
pub(crate) const REACH: f64 = CHUNK / 2.0;

/// Rows a job brings up to date, or refreshes the kept quads of.
pub(super) const ROWS: usize = 1024;

/// The index, kept between frames. Once grown, it allocates nothing for rows that come and go
/// within the chunks it has.
#[derive(Default)]
pub(crate) struct Chunks {
    /// The serial of the world indexed, and its change tick when last brought up to date.
    indexed: Option<(u64, u64)>,
    pub(super) tables: Vec<Indexed>,
    pub(super) chunks: Vec<Chunk>,
    lookup: HashMap<[i32; 2], u32>,
    /// Rows drawn whatever the view: cut sprites, and those that may reach past [`REACH`].
    always: Vec<Member>,
    /// For the table being brought up to date, whether each run of [`ROWS`] rows has a row to move.
    moved: Vec<bool>,
    /// The chunks this frame's view overlaps that have members, by index.
    pub(super) seen: Vec<u32>,
    /// Frames gathered, so a chunk's image knows when it was last seen.
    pub(super) frame: u64,
    /// Counts the changes of what every kept quad is drawn from: the origin, the view's rotation,
    /// tile light and fog. A quad of another count is stale. 0 is no count's.
    pub(super) kept_epoch: u64,
    /// The origin and view's rotation kept quads were drawn from, as bits.
    pub(super) kept_from: Option<[u64; 5]>,
}

/// A table's place in the index.
#[derive(Default)]
pub(super) struct Indexed {
    /// Whether the table's rows are indexed.
    pub(super) on: bool,
    places: Vec<Place>,
    /// Each row's index among its chunk's members, or among `always`.
    slots: Vec<u32>,
    /// Whether the table drew between ticks when last brought up to date.
    blending: bool,
    /// Each row's entity when last brought up to date. Taking a row out moves the last row into
    /// its place without marking it changed, so a row whose entity differs is looked at afresh.
    entities: Vec<Entity>,
    /// The rows this frame's view sees, a bit a row.
    bits: Vec<u64>,
    /// This frame's seen rows, ascending, in the scratch's listed rows.
    pub(super) listed: Range<u32>,
    /// Each row's quad as last drawn, by row.
    pub(super) kept: Vec<Kept>,
}

/// Where a row is indexed.
#[derive(Clone, Copy, Default, PartialEq)]
enum Place {
    /// Nowhere yet.
    #[default]
    None,
    /// Drawn every frame, for its reach.
    Always,
    /// Drawn every frame, as a cut sprite.
    Cut,
    /// In the chunk of this key: its least corner over [`CHUNK`].
    In([i32; 2]),
}

/// A row of an indexed table.
#[derive(Clone, Copy)]
pub(super) struct Member {
    pub(super) table: u32,
    pub(super) row: u32,
}

/// A chunk's rows, and its image on the map.
pub(super) struct Chunk {
    pub(super) key: [i32; 2],
    pub(super) members: Vec<Member>,
    /// The change tick at which a member last joined or left.
    pub(super) changed: u64,
    pub(super) image: Option<super::map::Image>,
}

/// A row's quad as a frame drew it, kept for frames in which nothing it's drawn from changed.
#[derive(Clone, Copy)]
pub(super) struct Kept {
    pub(super) at: Mat4,
    pub(super) sprite: Sprite,
    /// The change tick it was drawn at. The world's change tick advances after each frame draws,
    /// so a change marked at it came before.
    pub(super) stamp: u64,
    /// The [`Chunks::kept_epoch`] it was drawn in; 0 for never.
    pub(super) epoch: u64,
    pub(super) still: Still,
}

/// Which other frames draw a [`Kept`] quad alike, while nothing it's drawn from changes.
#[derive(Clone, Copy)]
pub(super) enum Still {
    /// None: it was drawn between ticks, on its way.
    Not,
    /// Those that draw where the latest tick left each row, as at alpha 1.
    AtTicks,
    /// Every one: the row didn't move in the latest tick.
    Always,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            at: Mat4::ZERO,
            sprite: Sprite::default(),
            stamp: 0,
            epoch: 0,
            still: Still::Not,
        }
    }
}

impl Chunks {
    /// Brings the index up to date with the world `drawn_transforms` draws.
    pub(super) fn update(&mut self, drawn_transforms: &DrawnTransforms<'_>, columns: Columns) {
        let _zone = gg_core::zone!("index sprites");
        let world = drawn_transforms.world();
        let now = world.change_tick();
        let tick = match self.indexed {
            Some((serial, tick)) if serial == world.serial() => tick,
            _ => {
                self.reset();
                0
            }
        };
        self.indexed = Some((world.serial(), now));
        // A rewind keeps the serial and cuts the tables made since its copy. Their rows leave their
        // places before the tables go, so no member names a table that's gone.
        for index in (world.tables().len()..self.tables.len()).rev() {
            for row in (0..self.tables[index].places.len()).rev() {
                self.remove(index, row, now);
            }
        }
        let Some(sprite) = columns.sprite else {
            return;
        };
        let transform = drawn_transforms.transform;
        self.tables
            .resize_with(world.tables().len(), Default::default);
        for (index, rows) in world.tables().iter().enumerate() {
            let on = indexable(rows, columns, transform)
                && drawn_transforms.past.instead_of(index).is_empty();
            let (was_on, had) = (self.tables[index].on, self.tables[index].places.len());
            if !on {
                if was_on {
                    for row in (0..had).rev() {
                        self.remove(index, row, now);
                    }
                    let gone = &mut self.tables[index];
                    gone.on = false;
                    gone.places.clear();
                    gone.slots.clear();
                    gone.kept.clear();
                    gone.entities.clear();
                }
                continue;
            }
            let len = rows.entities().len();
            for row in (len..had).rev() {
                self.remove(index, row, now);
            }
            let from = drawn_transforms.from(index);
            let indexed = &mut self.tables[index];
            indexed.on = true;
            indexed.places.resize(len, Place::None);
            indexed.slots.resize(len, 0);
            indexed.kept.resize(len, Kept::default());
            indexed.bits.resize(len.div_ceil(64), 0);
            let all = !was_on || indexed.blending != from.is_some();
            indexed.blending = from.is_some();
            let transforms = rows.column::<Transform>(transform);
            let transforms = transforms.expect("an indexed table has transforms");
            let sprites = rows.column::<Sprite>(sprite);
            let sprites = sprites.expect("an indexed table has sprites");
            let marks = [
                rows.joined(),
                rows.changed(transform).expect("it has transforms"),
                rows.changed(sprite).expect("it has sprites"),
            ];
            // Rows may have moved: taken out, the last row in their place, or new at the end.
            let [joined, _, sprited] = marks;
            let swapped = all || len < had || joined.since(tick);
            if !swapped && !marks.iter().any(|marks| marks.since(tick)) {
                continue;
            }
            // Rows to look at: every row, where a column changed all at once.
            let every = all || marks.iter().any(|marks| marks.all_since(tick));
            let entities = rows.entities();
            let mut known = mem::take(&mut self.tables[index].entities);
            let check = |row: usize| {
                every
                    || marks.iter().any(|marks| marks.row(row) > tick)
                    || (swapped && known.get(row) != Some(&entities[row]))
            };
            // Whether a row is cut, read from its sprite only where a sprite may have changed.
            let sprites_changed = swapped || sprited.since(tick);
            let wanted = |row: usize, place: Place| {
                let from = from.map(|from| &from[row]);
                let cut = match (sprites_changed, place) {
                    (false, Place::Cut | Place::Always | Place::In(_)) => place == Place::Cut,
                    _ => sprites[row].cutoff.is_some(),
                };
                wanted(&transforms[row], from, cut)
            };
            let mut moved = mem::take(&mut self.moved);
            moved.clear();
            moved.resize(len.div_ceil(ROWS), false);
            {
                let places = &self.tables[index].places;
                let differs = |row: usize| check(row) && wanted(row, places[row]) != places[row];
                find_moved(&mut moved, 0, len, &differs);
            }
            for (block, _) in moved.iter().enumerate().filter(|&(_, &moved)| moved) {
                for row in block * ROWS..((block + 1) * ROWS).min(len) {
                    let had = self.tables[index].places[row];
                    if !check(row) {
                        continue;
                    }
                    let place = wanted(row, had);
                    if place != had {
                        self.remove(index, row, now);
                        self.insert(index, row, place, now);
                    }
                }
            }
            self.moved = moved;
            // A row of another entity keeps no quad.
            let indexed = &mut self.tables[index];
            if swapped {
                known.truncate(len);
                for (row, (known, &entity)) in known.iter_mut().zip(entities).enumerate() {
                    if *known != entity {
                        (*known, indexed.kept[row].epoch) = (entity, 0);
                    }
                }
                for quad in &mut indexed.kept[known.len()..] {
                    quad.epoch = 0;
                }
                known.extend_from_slice(&entities[known.len()..]);
            }
            indexed.entities = known;
        }
        // A row that drew every frame for its reach goes back to its chunk once it no longer
        // reaches far. A cut sprite stays until its sprite changes.
        let mut at = 0;
        while at < self.always.len() {
            let Member { table, row } = self.always[at];
            let (index, row) = (table as usize, row as usize);
            if self.tables[index].places[row] == Place::Cut {
                at += 1;
                continue;
            }
            let rows = &world.tables()[index];
            let transforms = rows.column::<Transform>(transform).expect("indexed");
            let from = drawn_transforms.from(index).map(|from| &from[row]);
            let place = wanted(&transforms[row], from, false);
            if place == Place::Always {
                at += 1;
            } else {
                // Swaps the last of `always` into `at`, which is looked at next.
                self.remove(index, row, now);
                self.insert(index, row, place, now);
            }
        }
    }

    /// Forgets every row, for another world.
    fn reset(&mut self) {
        self.tables.clear();
        self.chunks.clear();
        self.lookup.clear();
        self.always.clear();
        self.kept_from = None;
    }

    /// Takes row `row` of table `index` out of its place, at change tick `now`.
    fn remove(&mut self, index: usize, row: usize, now: u64) {
        let indexed = &mut self.tables[index];
        let place = mem::take(&mut indexed.places[row]);
        let slot = indexed.slots[row] as usize;
        let moved = match place {
            Place::None => return,
            Place::Always | Place::Cut => {
                self.always.swap_remove(slot);
                self.always.get(slot).copied()
            }
            Place::In(key) => {
                let chunk = &mut self.chunks[self.lookup[&key] as usize];
                chunk.members.swap_remove(slot);
                chunk.changed = now;
                chunk.members.get(slot).copied()
            }
        };
        if let Some(Member { table, row }) = moved {
            self.tables[table as usize].slots[row as usize] = slot as u32;
        }
    }

    /// Puts row `row` of table `index`, which is nowhere, in `place`, at change tick `now`.
    fn insert(&mut self, index: usize, row: usize, place: Place, now: u64) {
        let member = Member {
            table: index as u32,
            row: row as u32,
        };
        let members = match place {
            Place::None => return,
            Place::Always | Place::Cut => &mut self.always,
            Place::In(key) => {
                let chunks = &mut self.chunks;
                let at = *self.lookup.entry(key).or_insert_with(|| {
                    chunks.push(Chunk {
                        key,
                        members: Vec::new(),
                        changed: now,
                        image: None,
                    });
                    (chunks.len() - 1) as u32
                });
                let chunk = &mut chunks[at as usize];
                chunk.changed = now;
                &mut chunk.members
            }
        };
        let slot = members.len() as u32;
        members.push(member);
        let indexed = &mut self.tables[index];
        indexed.places[row] = place;
        indexed.slots[row] = slot;
    }

    /// Finds the chunks with members that the world's rectangle `view`, least corner then most,
    /// grown by [`REACH`], overlaps, as `seen`.
    ///
    /// It lists each indexed table's rows the frame draws in `listed`, ascending, as the table's
    /// `listed`: the seen chunks' members and those that draw always. On the map, where `mapped`,
    /// only those that draw always.
    pub(super) fn gather(&mut self, view: [DVec2; 2], mapped: bool, listed: &mut Vec<u32>) {
        let _zone = gg_core::zone!("gather sprites");
        self.frame += 1;
        self.seen.clear();
        listed.clear();
        let [least, most] = view;
        let range = |at: DVec2| {
            let key = (at / CHUNK).floor();
            key.clamp(
                DVec2::splat(f64::from(i32::MIN)),
                DVec2::splat(f64::from(i32::MAX)),
            )
        };
        let (low, high) = (range(least - REACH), range(most + REACH));
        // NaN corners overlap nothing.
        if low.cmple(high).all() {
            let [low, high] = [low, high].map(|key| key.as_ivec2());
            let across = f64::from(high.x - low.x) + 1.0;
            let area = across * (f64::from(high.y - low.y) + 1.0);
            let within = |key: [i32; 2]| {
                (low.x..=high.x).contains(&key[0]) && (low.y..=high.y).contains(&key[1])
            };
            if area > self.chunks.len() as f64 {
                let chunks = self.chunks.iter().enumerate();
                let seen =
                    chunks.filter(|(_, chunk)| within(chunk.key) && !chunk.members.is_empty());
                self.seen.extend(seen.map(|(index, _)| index as u32));
            } else {
                for y in low.y..=high.y {
                    for x in low.x..=high.x {
                        if let Some(&index) = self.lookup.get(&[x, y])
                            && !self.chunks[index as usize].members.is_empty()
                        {
                            self.seen.push(index);
                        }
                    }
                }
            }
        }
        let Self {
            tables,
            chunks,
            always,
            seen,
            ..
        } = self;
        let mut mark = |&Member { table, row }: &Member| {
            tables[table as usize].bits[row as usize / 64] |= 1 << (row % 64);
        };
        if !mapped {
            for &index in seen.iter() {
                chunks[index as usize].members.iter().for_each(&mut mark);
            }
        }
        always.iter().for_each(&mut mark);
        for indexed in tables.iter_mut() {
            let start = listed.len() as u32;
            if indexed.on {
                for (at, word) in indexed.bits.iter_mut().enumerate() {
                    let mut bits = mem::take(word);
                    while bits != 0 {
                        listed.push((at * 64) as u32 + bits.trailing_zeros());
                        bits &= bits - 1;
                    }
                }
            }
            indexed.listed = start..listed.len() as u32;
        }
    }

    /// Takes each indexed table's seen rows off the list: a frame that doesn't cull draws them all.
    pub(super) fn ungather(&mut self) {
        for indexed in &mut self.tables {
            indexed.listed = 0..0;
        }
        self.seen.clear();
    }

    /// The listed rows of table `index`, if it's indexed.
    pub(super) fn listed(&self, index: usize) -> Option<Range<u32>> {
        let indexed = self.tables.get(index).filter(|indexed| indexed.on)?;
        Some(indexed.listed.clone())
    }

    /// How many chunks there are, with members or not.
    pub(crate) fn len(&self) -> usize {
        self.chunks.len()
    }
}

/// Whether `rows`' only drawing is root sprites, which the index takes.
fn indexable(rows: &Table, columns: Columns, transform: ComponentId) -> bool {
    let has = |id: Option<ComponentId>| id.is_some_and(|id| rows.has(id));
    let Columns {
        tile_map,
        sand,
        sprite,
        belt,
        circle,
        text,
        mesh,
        emitter,
        parent,
        parallax,
        motor_juice,
        stands,
        ..
    } = columns;
    rows.has(transform)
        && has(sprite)
        && ![
            tile_map,
            sand,
            belt,
            circle,
            text,
            mesh,
            emitter,
            parent,
            parallax,
            motor_juice,
            stands,
        ]
        .into_iter()
        .any(has)
}

/// Where a row whose tick left it at `at`, moving from `from` between ticks, is indexed. A `cut`
/// sprite draws always.
fn wanted(at: &Transform, from: Option<&Transform>, cut: bool) -> Place {
    let size = f64::from(at.scale.x.abs() + at.scale.y.abs());
    let moved = from.map_or(0.0, |from| {
        let moved = (at.translation - from.translation).abs();
        moved.x + moved.y
    });
    let key = chunk_key(at.translation.x, at.translation.y);
    // Written so a NaN reach or key draws always.
    match (cut, key) {
        (true, _) => Place::Cut,
        (false, Some(key)) if size + moved <= REACH => Place::In(key),
        (false, _) => Place::Always,
    }
}

/// Sets each of `moved`, a flag per [`ROWS`] rows from row `start` of `rows`, to whether
/// `differs` holds for one of its rows. Halves the flags for two jobs until one is left.
fn find_moved(
    moved: &mut [bool],
    start: usize,
    rows: usize,
    differs: &(impl Fn(usize) -> bool + Sync),
) {
    if let [one] = moved {
        *one = (start..(start + ROWS).min(rows)).any(differs);
        return;
    }
    if moved.is_empty() {
        return;
    }
    let mid = moved.len() / 2;
    let (a, b) = moved.split_at_mut(mid);
    jobs::join(
        || find_moved(a, start, rows, differs),
        || find_moved(b, start + mid * ROWS, rows, differs),
    );
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Quat, Vec2, Vec3, Vec4};
    use gg_renderer::{Circle, Draws, Shaders, Sprite, Textures};
    use gg_world::WorldInternal;

    use super::super::{Scratch, draw_world};
    use super::{CHUNK, REACH};
    use crate::font::Fonts;
    use crate::interpolation::Past;
    use crate::placed::Placements;
    use crate::{Component, Entity, Tint, Transform, World, jobs};

    #[derive(Clone, Copy, Component)]
    struct Marked;

    /// A number in [0, 1) that `i` and `salt` pick.
    fn pick(i: u64, salt: u64) -> f64 {
        let mut x = i ^ salt.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        x = (x ^ (x >> 31)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 29)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (x >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Sprite `i`, somewhere in 300 units square, at one of three z's: some big, some cut.
    fn spawn(world: &mut World, i: u64) -> Entity {
        let at = Transform {
            translation: DVec3::new(
                pick(i, 1) * 300.0 - 50.0,
                pick(i, 2) * 300.0 - 50.0,
                (i % 3) as f64 * 0.25,
            ),
            rotation: Quat::from_rotation_z(pick(i, 3) as f32),
            scale: match i % 97 {
                0 => Vec3::new(40.0, 20.0, 1.0),
                _ => Vec3::splat(0.8),
            },
        };
        let sprite = Sprite {
            color: Vec4::new(pick(i, 4) as f32, pick(i, 5) as f32, 1.0, 0.5),
            cutoff: i.is_multiple_of(89).then_some(0.5),
            ..Sprite::default()
        };
        match i % 5 {
            0 => world.spawn((at, sprite)),
            1 => world.spawn((at, sprite, Tint(Vec4::new(1.0, 0.5, 0.5, 1.0)))),
            2 => world.spawn((at, sprite, Marked)),
            3 => world.spawn((at, sprite, Circle::default())),
            _ => world.spawn((at, sprite, Marked, Tint(Vec4::splat(0.75)))),
        }
    }

    /// A frame of `world` at `alpha` through `scratch`, its view seeing `view` straight down, or
    /// all of it unculled.
    fn frame(
        world: &World,
        past: &Past,
        alpha: f32,
        view: Option<[Vec2; 2]>,
        scratch: &mut Scratch,
    ) -> Draws {
        frame_from(world, past, (alpha, DVec3::ZERO), view, scratch)
    }

    /// [`frame`], from `origin`.
    fn frame_from(
        world: &World,
        past: &Past,
        (alpha, origin): (f32, DVec3),
        view: Option<[Vec2; 2]>,
        scratch: &mut Scratch,
    ) -> Draws {
        scratch.view = view;
        // Cut sprites draw with their frame before, which a fresh scratch hasn't drawn. Forgotten,
        // a kept scratch's frames compare with a fresh one's.
        scratch.cut_history = Default::default();
        let mut draws = Draws::default();
        draw_world(
            world,
            past,
            &Placements::of(world, past, alpha),
            (alpha, origin),
            None,
            Quat::IDENTITY,
            0,
            &mut draws,
            &mut Shaders::default(),
            &mut Fonts::new(&mut Textures::default()),
            scratch,
        );
        draws
    }

    /// Draws compared bit for bit.
    fn bits(draws: &Draws) -> String {
        format!("{draws:?}")
    }

    /// Where `a` and `b` first differ.
    fn first_difference(a: &str, b: &str) -> String {
        let at = a.bytes().zip(b.bytes()).position(|(a, b)| a != b);
        let at = at.unwrap_or(a.len().min(b.len()));
        let from = at.saturating_sub(300);
        let near = |s: &str| s[from..(at + 300).min(s.len())].to_owned();
        format!("{} and {} long\n{}\n{}", a.len(), b.len(), near(a), near(b))
    }

    /// A tick: moves a third, a few far; despawns and spawns some; recolors some.
    fn tick(world: &mut World, entities: &mut Vec<Entity>, round: u64, next: &mut u64) {
        for (n, &entity) in entities.iter().enumerate() {
            let n = n as u64;
            if (n + round).is_multiple_of(3)
                && let Some(at) = world.get_mut::<Transform>(entity)
            {
                let far = match (n + round) % 101 {
                    0 => 200.0,
                    _ => 1.0,
                };
                at.translation.x += far * (pick(n, round) - 0.5);
                at.translation.y += 2.0 * (pick(n, round + 7) - 0.5);
            }
            if (n + round).is_multiple_of(13)
                && let Some(sprite) = world.get_mut::<Sprite>(entity)
            {
                sprite.color.x = pick(n, round + 11) as f32;
            }
        }
        for _ in 0..20 {
            let gone = entities.swap_remove((pick(*next, 9) * entities.len() as f64) as usize);
            world.despawn(gone).expect("alive");
            entities.push(spawn(world, *next));
            *next += 1;
        }
    }

    /// A view seeing everything draws indexed sprites bit for bit as an unculled frame does:
    /// between ticks, as their rows move, come and go and change, on four threads, keeping the
    /// quads of rows that didn't change.
    #[test]
    fn indexed_sprites_draw_as_unindexed_ones() {
        jobs::on_threads(4, || {
            let mut world = World::default();
            let mut entities: Vec<Entity> = (0..6000).map(|i| spawn(&mut world, i)).collect();
            // Children aren't indexed, so they interleave with indexed rows at each z.
            let parent = world.spawn(Transform::IDENTITY);
            for i in 0..30 {
                let child = spawn(&mut world, 100_000 + i);
                world.set_parent(child, Some(parent)).expect("alive");
            }
            let mut next = 6000;
            let mut past = Past::default();
            let mut kept = Scratch::default();
            let everything = Some([Vec2::splat(-1e5), Vec2::splat(1e5)]);
            for round in 0..8 {
                past.capture(&mut world);
                tick(&mut world, &mut entities, round, &mut next);
                past.resolve(&world);
                for alpha in [0.25, 0.75, 1.0] {
                    let culled = frame(&world, &past, alpha, everything, &mut kept);
                    let unculled = frame(&world, &past, alpha, None, &mut Scratch::default());
                    assert!(
                        bits(&culled) == bits(&unculled),
                        "round {round}, alpha {alpha}: {}",
                        first_difference(&bits(&culled), &bits(&unculled))
                    );
                    world.advance();
                }
            }
        });
    }

    /// A view draws what an unculled frame draws of the world without the indexed rows of chunks
    /// it doesn't overlap, grown by [`REACH`]. Cut sprites, rows reaching further and rows of
    /// other tables draw wherever they are.
    #[test]
    fn a_view_draws_the_chunks_it_overlaps() {
        let mut world = World::default();
        let mut entities: Vec<Entity> = (0..3000).map(|i| spawn(&mut world, i)).collect();
        let mut next = 3000;
        let view = [Vec2::new(40.0, 60.0), Vec2::new(120.0, 100.0)];
        let key = |at: Vec2| ((at.as_dvec2() / CHUNK).floor()).as_ivec2();
        let (low, high) = (key(view[0] - REACH as f32), key(view[1] + REACH as f32));
        let mut kept = Scratch::default();
        for round in 0..4 {
            let culled = frame(&world, &Past::default(), 1.0, Some(view), &mut kept);
            let mut seen = world.clone();
            for &entity in &entities {
                let at = world.get::<Transform>(entity).expect("alive");
                let sprite = world.get::<Sprite>(entity).expect("alive");
                let indexed = world.get::<Circle>(entity).is_none();
                let reach = f64::from(at.scale.x.abs() + at.scale.y.abs());
                let chunk = key(at.translation.truncate().as_vec2());
                let within = chunk.cmpge(low).all() && chunk.cmple(high).all();
                if indexed && sprite.cutoff.is_none() && reach <= REACH && !within {
                    seen.despawn(entity).expect("alive");
                }
            }
            let want = frame(&seen, &Past::default(), 1.0, None, &mut Scratch::default());
            assert!(bits(&culled) == bits(&want), "round {round}");
            assert!(
                culled.len()
                    < frame(&world, &Past::default(), 1.0, None, &mut Scratch::default()).len()
            );
            world.advance();
            tick(&mut world, &mut entities, round, &mut next);
        }
    }

    /// Two views of one change tick, from two origins, keep no quads for each other.
    #[test]
    fn views_from_two_origins_keep_no_quads_for_each_other() {
        let mut world = World::default();
        for i in 0..500 {
            spawn(&mut world, i);
        }
        let past = Past::default();
        let everything = Some([Vec2::splat(-1e5), Vec2::splat(1e5)]);
        let mut kept = Scratch::default();
        for origin in [DVec3::ZERO, DVec3::new(64.0, 0.0, 0.0), DVec3::ZERO] {
            let culled = frame_from(&world, &past, (1.0, origin), everything, &mut kept);
            let mut fresh = Scratch::default();
            let unculled = frame_from(&world, &past, (1.0, origin), None, &mut fresh);
            assert!(bits(&culled) == bits(&unculled), "from {origin}");
        }
    }

    /// The index takes back what it held as rows leave and tables stop being indexed, and a
    /// replaced world starts it afresh.
    #[test]
    fn the_index_follows_tables_and_worlds() {
        let mut world = World::default();
        let entities: Vec<Entity> = (0..500).map(|i| spawn(&mut world, i)).collect();
        let view = Some([Vec2::splat(-1e5), Vec2::splat(1e5)]);
        let mut kept = Scratch::default();
        let members = |kept: &Scratch| {
            let chunks = &kept.chunks;
            let inside: usize = chunks.chunks.iter().map(|chunk| chunk.members.len()).sum();
            inside + chunks.always.len()
        };
        let past = Past::default();
        frame(&world, &past, 1.0, view, &mut kept);
        let indexed = |world: &World| {
            entities
                .iter()
                .filter(|&&entity| world.get::<Circle>(entity).is_none())
                .count()
        };
        assert_eq!(members(&kept), indexed(&world));
        world.advance();
        // A circle added moves the row to a table that isn't indexed.
        world.insert(entities[0], Circle::default()).expect("alive");
        world.despawn(entities[2]).expect("alive");
        frame(&world, &past, 1.0, view, &mut kept);
        assert_eq!(members(&kept), indexed(&world) - 1);
        world.advance();
        let mut replaced = World::default();
        spawn(&mut replaced, 0);
        frame(&replaced, &past, 1.0, view, &mut kept);
        assert_eq!(members(&kept), 1);
    }

    /// A type that makes a table of its own, after the world was kept.
    #[derive(Clone, Copy, Component)]
    struct Late(u8);

    /// Rewinds that cut tables the index holds rows of, interleaved with culled frames, draw as
    /// unculled frames do.
    ///
    /// The world keeps its serial through a rewind. Its tables made since the copy go, and ticks
    /// after make them again, in another order.
    #[test]
    fn rewinds_cutting_indexed_tables_draw_as_unindexed_frames() {
        let mut world = World::default();
        let mut entities: Vec<Entity> = (0..400).map(|i| spawn(&mut world, i)).collect();
        let mut next = 400;
        let past = Past::default();
        let everything = Some([Vec2::splat(-1e5), Vec2::splat(1e5)]);
        let mut kept = Scratch::default();
        let (copy, copied) = (world.clone(), entities.clone());
        for round in 0..4u8 {
            // Each round makes the late tables in another order, so a table's index names another
            // table after each rewind.
            for late in [round, round + 1, round + 2] {
                let at = Transform::from_translation(DVec3::new(f64::from(late) * 9.0, 4.0, 0.0));
                let sprite = Sprite::default();
                match late % 3 {
                    0 => world.spawn((at, sprite, Late(late))),
                    1 => world.spawn((at, sprite, Late(late), Marked)),
                    _ => world.spawn((at, sprite, Late(late), Circle::default())),
                };
            }
            tick(&mut world, &mut entities, u64::from(round), &mut next);
            let culled = frame(&world, &past, 1.0, everything, &mut kept);
            let unculled = frame(&world, &past, 1.0, None, &mut Scratch::default());
            assert!(bits(&culled) == bits(&unculled), "round {round}");
            world.advance();
            world.rewind(&copy);
            entities.clone_from(&copied);
            let culled = frame(&world, &past, 1.0, everything, &mut kept);
            let unculled = frame(&world, &past, 1.0, None, &mut Scratch::default());
            assert!(
                bits(&culled) == bits(&unculled),
                "round {round}, rewound: {}",
                first_difference(&bits(&culled), &bits(&unculled))
            );
            world.advance();
        }
    }
}
