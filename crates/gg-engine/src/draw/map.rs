//! The map: indexed sprites drawn as their chunks' images, a texel a world unit, once a view is
//! zoomed out too far for sprites to be worth drawing one by one.
//!
//! - A chunk's image holds, for each texel, the color of the topmost sprite covering its middle:
//!   the highest z, then the highest entity ID, as sprites draw. A sprite covering no texel's
//!   middle colors the texel it's in. Sprites color by their color and [`Tint`] alone, not their
//!   textures or lights, at where the latest tick left them.
//! - A sprite colors only its own chunk's texels, though it may reach into the next.
//! - Images live in written textures of [`PAGE`] texels a side, a slot of [`CHUNK`] texels a side
//!   each. A chunk seen on the map keeps its slot, and its image is drawn again only when a member
//!   joined, left or changed since. Without a free slot, the chunk least lately seen gives its own.
//! - Each chunk draws as a sprite of its slot, sampled nearest, at its topmost member's z, after
//!   the world's other blended draws. It draws with no entity's ID, so picks find none on it.

use std::sync::LazyLock;

use gg_core::math::{DVec3, Mat3, Mat4, Quat, Vec2, Vec3, Vec4, linear_to_srgb};
use gg_renderer::{Draws, Sampler, Sprite, Texture, Textures};

use super::chunks::{CHUNK, Chunk, Chunks, Member};
use super::{AT_HAND, Columns, depth, found};
use crate::codes;
use crate::ecs::Table;
use crate::{EntityId, Tint, Transform, World, jobs};

/// A slot's side in texels: a texel a world unit.
const SIDE: usize = CHUNK as usize;
/// A page's side in texels.
const PAGE: u32 = 2048;
/// Slots a page holds.
const SLOTS: usize = (PAGE as usize / SIDE) * (PAGE as usize / SIDE);
/// Pages the map makes at most: room for 65,536 chunks' images, 256 MB of the GPU's memory.
const MAX_PAGES: usize = 16;
/// An image's bytes.
const BYTES: usize = SIDE * SIDE * 4;

/// What the map keeps between frames.
#[derive(Default)]
pub(crate) struct Map {
    /// The view pixels per world unit below which the view shows the map, if it may.
    pub(crate) below: Option<f32>,
    /// The view pixels per world unit this frame, if the view is seen straight down without
    /// perspective.
    pub(crate) scale: Option<f32>,
    pages: Vec<Texture>,
    /// Slots no chunk holds.
    free: Vec<Slot>,
    /// [`Chunks::forgotten`] as the slots were last given out.
    forgotten: u64,
    /// Chunks whose images this frame drew, with where their pixels are in `pixels`.
    written: Vec<u32>,
    /// The seen chunks whose images are stale this frame, a flag each.
    stale: Vec<bool>,
    /// The images drawn this frame, [`BYTES`] each, in `written`'s order.
    pixels: Vec<u8>,
    /// The topmost z of each image drawn this frame, in `written`'s order.
    tops: Vec<f64>,
    /// `Textures::count()` when adding a page last failed, so later frames neither reallocate a
    /// blank page nor warn again until `Textures` changes.
    failed_at: Option<u32>,
}

/// A chunk's image on the map.
pub(crate) struct Image {
    slot: Slot,
    /// The change tick it was drawn at.
    stamp: u64,
    /// Its topmost member's z.
    top: f64,
    /// The frame that last saw it.
    seen: u64,
}

/// Where an image is: its page and its slot's column and row there.
#[derive(Clone, Copy)]
struct Slot {
    page: u16,
    at: [u16; 2],
}

impl Map {
    /// Whether this frame shows the map: it may, and the view shows fewer pixels per unit than it
    /// asks.
    pub(crate) fn shown(&self) -> bool {
        let shown = self.below.zip(self.scale);
        shown.is_some_and(|(below, scale)| scale < below) && !self.pages.is_empty()
    }

    /// Makes room in `textures` for the images of `chunks` chunks, if the map may show this frame.
    ///
    /// A page holds [`SLOTS`] images. It makes pages for one more image than there are chunks, up
    /// to [`MAX_PAGES`], so a chunk new this frame finds a slot without taking another's.
    pub(crate) fn prepare(&mut self, textures: &mut Textures, chunks: usize) {
        let wanted = self.below.zip(self.scale);
        if !wanted.is_some_and(|(below, scale)| scale < below) {
            return;
        }
        let pages = (chunks / SLOTS + 1).min(MAX_PAGES);
        if self.failed_at == Some(textures.count()) {
            return;
        }
        while self.pages.len() < pages {
            if textures.room() == 0 {
                if self.failed_at.is_none() {
                    tracing::warn!(
                        code = codes::ENGINE_NO_MAP_PAGE.as_str(),
                        pages = self.pages.len(),
                        "the sprite map has {} pages and can't make another: the renderer holds \
                         no more textures",
                        self.pages.len()
                    );
                }
                self.failed_at = Some(textures.count());
                return;
            }
            let _zone = gg_core::zone!("map page");
            let name = format!("sprite map {}", self.pages.len());
            let blank = vec![0; (PAGE * PAGE * 4) as usize];
            let page = match textures.add_written(&name, [PAGE; 2], &blank) {
                Ok(page) => {
                    self.failed_at = None;
                    page
                }
                Err(error) => {
                    if self.failed_at.is_none() {
                        tracing::warn!(
                            code = codes::ENGINE_NO_MAP_PAGE.as_str(),
                            pages = self.pages.len(),
                            "the sprite map has {} pages and can't make another: {error:#}",
                            self.pages.len()
                        );
                    }
                    self.failed_at = Some(textures.count());
                    return;
                }
            };
            self.free_page(self.pages.len());
            self.pages.push(page);
        }
    }

    /// Frees every slot of page `page`.
    fn free_page(&mut self, page: usize) {
        let across = (PAGE as usize / SIDE) as u16;
        // Taken from the end, so the first slots go first.
        self.free.extend((0..SLOTS as u16).rev().map(|at| Slot {
            page: page as u16,
            at: [at % across, at / across],
        }));
    }

    /// Writes into `textures` the images this frame drew.
    pub(crate) fn flush(&mut self, textures: &mut Textures, chunks: &Chunks) {
        let (images, _) = self.pixels.as_chunks::<BYTES>();
        for (index, pixels) in self.written.drain(..).zip(images) {
            let image = chunks.chunks[index as usize].image.as_ref();
            let slot = image.expect("a written chunk has an image").slot;
            let origin = slot.at.map(|at| u32::from(at) * SIDE as u32);
            let page = self.pages[slot.page as usize];
            textures.write(page, origin, [SIDE as u32; 2], pixels);
        }
    }

    /// Draws the images of `chunks`' seen chunks into `draws`, drawing those stale first, from
    /// `origin`.
    pub(super) fn draw(
        &mut self,
        chunks: &mut Chunks,
        world: &World,
        columns: Columns,
        origin: DVec3,
        draws: &mut Draws,
    ) {
        let _zone = gg_core::zone!("draw map");
        let now = world.change_tick();
        let (Some(transform), Some(sprite)) = (world.component::<Transform>(), columns.sprite)
        else {
            return;
        };
        // Chunks forgotten, as for another world, went with the slots they held.
        if self.forgotten != chunks.forgotten {
            self.forgotten = chunks.forgotten;
            self.free.clear();
            for page in 0..self.pages.len() {
                self.free_page(page);
            }
        }
        let parts = Parts {
            world,
            transform,
            sprite,
            tint: columns.tint,
        };
        // Which seen chunks' images are stale, on the job system's threads.
        self.stale.clear();
        self.stale.resize(chunks.seen.len(), false);
        let seen = &chunks.seen;
        let chunk_of = |index: usize| &chunks.chunks[seen[index] as usize];
        each(&mut self.stale, 0, &|index, stale| {
            *stale = parts.stale(chunk_of(index));
        });
        // Each stale chunk takes a slot, if it has none, and a place to draw its image.
        self.written.clear();
        let frame = chunks.frame;
        for at in 0..chunks.seen.len() {
            let index = chunks.seen[at];
            let has = chunks.chunks[index as usize].image.is_some();
            if !has && !self.take_slot(chunks, index as usize, frame) {
                continue;
            }
            let image = chunks.chunks[index as usize].image.as_mut();
            let image = image.expect("it took a slot");
            image.seen = frame;
            if self.stale[at] || !has {
                self.written.push(index);
            }
        }
        self.pixels.resize(self.written.len() * BYTES, 0);
        self.tops.clear();
        self.tops.resize(self.written.len(), 0.0);
        {
            let (written, chunks) = (&self.written, &chunks.chunks);
            draw_images(written, &mut self.pixels, &mut self.tops, chunks, &parts);
        }
        for (&index, &top) in self.written.iter().zip(&self.tops) {
            let image = chunks.chunks[index as usize].image.as_mut();
            let image = image.expect("a written chunk has an image");
            (image.stamp, image.top) = (now, top);
        }
        let side = SIDE as f32 / PAGE as f32;
        let quads = chunks.seen.iter().filter_map(|&index| {
            let chunk = &chunks.chunks[index as usize];
            let image = chunk.image.as_ref()?;
            let [x, y] = chunk.key.map(|key| (f64::from(key) + 0.5) * CHUNK);
            let middle = (DVec3::new(x, y, image.top) - origin).as_vec3();
            let at = Mat4::from_translation(middle)
                * Mat4::from_scale(Vec3::new(CHUNK as f32, CHUNK as f32, 1.0));
            let least = Vec2::new(f32::from(image.slot.at[0]), f32::from(image.slot.at[1])) * side;
            let sprite = Sprite {
                texture: Some(self.pages[image.slot.page as usize]),
                rect: [least, least + side],
                sampler: Sampler::NearestClamp,
                ..Sprite::default()
            };
            Some((at, sprite, 0))
        });
        draws.extend_sprites(quads);
    }

    /// Gives chunk `index` a slot: a free one, else that of the chunk least lately seen before
    /// `frame`. Returns whether it has one.
    fn take_slot(&mut self, chunks: &mut Chunks, index: usize, frame: u64) -> bool {
        let slot = match self.free.pop() {
            Some(slot) => slot,
            None => {
                let held = chunks.chunks.iter_mut().filter_map(|chunk| {
                    let seen = chunk.image.as_ref()?.seen;
                    (seen < frame).then_some((seen, chunk))
                });
                let Some((_, oldest)) = held.min_by_key(|&(seen, _)| seen) else {
                    return false;
                };
                oldest.image.take().expect("it held a slot").slot
            }
        };
        chunks.chunks[index].image = Some(Image {
            slot,
            stamp: 0,
            top: 0.0,
            seen: frame,
        });
        true
    }
}

/// What drawing an image reads.
struct Parts<'a> {
    world: &'a World,
    transform: crate::ecs::ComponentId,
    sprite: crate::ecs::ComponentId,
    tint: Option<crate::ecs::ComponentId>,
}

/// A table's columns an image reads: transforms, sprites and tints if any.
type Read<'a> = (&'a Table, &'a [Transform], &'a [Sprite], Option<&'a [Tint]>);

impl<'a> Parts<'a> {
    /// The columns of table `table`.
    fn read(&self, table: u32) -> Read<'a> {
        let rows = &self.world.tables()[table as usize];
        (
            rows,
            rows.column::<Transform>(self.transform).expect("indexed"),
            rows.column::<Sprite>(self.sprite).expect("indexed"),
            self.tint.and_then(|id| rows.column::<Tint>(id)),
        )
    }

    /// Whether `chunk`'s image is stale: a member joined, left or changed since it was drawn.
    fn stale(&self, chunk: &Chunk) -> bool {
        let Some(image) = &chunk.image else {
            return true;
        };
        let stamp = image.stamp;
        if chunk.changed > stamp {
            return true;
        }
        let ids = [Some(self.transform), Some(self.sprite), self.tint];
        chunk.members.iter().any(|&Member { table, row }| {
            let rows = &self.world.tables()[table as usize];
            let joined = rows.joined();
            let changed = ids.iter().flatten().filter_map(|&id| rows.changed(id));
            let row = row as usize;
            (joined.since(stamp) && joined.row(row) > stamp)
                || changed
                    .into_iter()
                    .any(|changed| changed.since(stamp) && changed.row(row) > stamp)
        })
    }

    /// Draws `chunk`'s image into `pixels`, sRGB RGBA8 rows from the top, and returns its topmost
    /// member's z.
    fn draw(&self, chunk: &Chunk, pixels: &mut [u8]) -> f64 {
        // The topmost member over each texel so far: its z and ID.
        let mut over: [Option<(f64, EntityId)>; SIDE * SIDE] = [None; SIDE * SIDE];
        pixels.fill(0);
        let mut at_hand = [None; AT_HAND];
        let least = [chunk.key[0], chunk.key[1]].map(|key| f64::from(key) * CHUNK);
        let mut top = f64::NEG_INFINITY;
        for &Member { table, row } in &chunk.members {
            let (rows, transforms, sprites, tints) =
                found(&mut at_hand, table, |table| self.read(table));
            let row = row as usize;
            let Some(id) = self.world.id(rows.entities()[row]) else {
                continue;
            };
            let at = &transforms[row];
            let z = depth(at.translation.z);
            if z > top {
                top = z;
            }
            // Half its box on the XY plane: its axes, scaled and turned, each way.
            let [sx, sy] = [at.scale.x, at.scale.y];
            let half = match at.rotation == Quat::IDENTITY {
                true => Vec2::new(sx.abs(), sy.abs()) / 2.0,
                false => {
                    let turn = Mat3::from_quat(at.rotation);
                    let (across, up) = (turn.x_axis * sx, turn.y_axis * sy);
                    (across.truncate().abs() + up.truncate().abs()) / 2.0
                }
            };
            let x = texels(at.translation.x - least[0], f64::from(half.x));
            let y = texels(at.translation.y - least[1], f64::from(half.y));
            let (Some(x), Some(y)) = (x, y) else {
                continue;
            };
            let tint = tints.map_or(Vec4::ONE, |tints| tints[row].0);
            let color = encode(sprites[row].color * tint);
            // Texel rows run down from the chunk's top.
            for down in (SIDE - y.end)..(SIDE - y.start) {
                for across in x.clone() {
                    let texel = down * SIDE + across;
                    let higher = over[texel].is_none_or(|(z_over, id_over)| {
                        z.total_cmp(&z_over).then(id.cmp(&id_over)).is_gt()
                    });
                    if higher {
                        over[texel] = Some((z, id));
                        pixels[texel * 4..texel * 4 + 4].copy_from_slice(&color);
                    }
                }
            }
        }
        if top.is_finite() { top } else { 0.0 }
    }
}

/// The texels along an axis a sprite `half` a unit each way of `middle`, from the chunk's least
/// edge, covers: those whose middles it covers, else the one it's in. `None` for none in the chunk.
fn texels(middle: f64, half: f64) -> Option<std::ops::Range<usize>> {
    let side = SIDE as f64;
    let (first, last) = ((middle - half - 0.5).ceil(), (middle + half - 0.5).floor());
    let (first, last) = match first <= last {
        true => (first, last),
        false => (middle.floor(), middle.floor()),
    };
    let (first, last) = (first.max(0.0), last.min(side - 1.0));
    (first <= last).then(|| first as usize..last as usize + 1)
}

/// Linear RGBA, alpha not premultiplied, as sRGB RGBA8, each channel encoded from the nearest of
/// [`LEVELS`] linear levels.
fn encode(color: Vec4) -> [u8; 4] {
    let level = |linear: f32| (linear.clamp(0.0, 1.0) * (LEVELS - 1) as f32).round() as usize;
    let encoded = |linear: f32| ENCODED[level(linear)];
    let alpha = (color.w.clamp(0.0, 1.0) * 255.0).round() as u8;
    [encoded(color.x), encoded(color.y), encoded(color.z), alpha]
}

/// Linear levels [`ENCODED`] holds: 12 bits, finer than an sRGB byte's steps near black.
const LEVELS: usize = 4096;

/// Each of [`LEVELS`] linear levels from 0 to 1, sRGB encoded as a byte. `powf` per texel would
/// take most of a frame of a million sprites.
static ENCODED: LazyLock<[u8; LEVELS]> = LazyLock::new(|| {
    std::array::from_fn(|level| {
        let linear = level as f32 / (LEVELS - 1) as f32;
        (linear_to_srgb(linear).clamp(0.0, 1.0) * 255.0).round() as u8
    })
});

/// Runs `set` on each of `flags` with its index, halving them for two jobs down to 16.
fn each(flags: &mut [bool], start: usize, set: &(impl Fn(usize, &mut bool) + Sync)) {
    if flags.len() <= 16 {
        for (at, flag) in flags.iter_mut().enumerate() {
            set(start + at, flag);
        }
        return;
    }
    let mid = flags.len() / 2;
    let (a, b) = flags.split_at_mut(mid);
    jobs::join(|| each(a, start, set), || each(b, start + mid, set));
}

/// Draws the images of the chunks `written` names into `pixels`, [`BYTES`] each, and their tops
/// into `tops`, halving them for two jobs down to one.
fn draw_images(
    written: &[u32],
    pixels: &mut [u8],
    tops: &mut [f64],
    chunks: &[Chunk],
    parts: &Parts<'_>,
) {
    if let ([index], [top]) = (written, &mut *tops) {
        *top = parts.draw(&chunks[*index as usize], pixels);
        return;
    }
    if written.is_empty() {
        return;
    }
    let mid = written.len() / 2;
    let (pixels_a, pixels_b) = pixels.split_at_mut(mid * BYTES);
    let (tops_a, tops_b) = tops.split_at_mut(mid);
    let (written_a, written_b) = written.split_at(mid);
    jobs::join(
        || draw_images(written_a, pixels_a, tops_a, chunks, parts),
        || draw_images(written_b, pixels_b, tops_b, chunks, parts),
    );
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Quat, Vec2, Vec3, Vec4};
    use gg_renderer::{Draws, Shaders, Sprite, Textures};
    use gg_world::WorldInternal;

    use super::super::{Scratch, draw_world};
    use super::{BYTES, SIDE, texels};
    use crate::font::Fonts;
    use crate::interpolation::Past;
    use crate::placed::Placements;
    use crate::{Entity, Transform, World};

    /// A square sprite of `color`, `side` units wide, at `at`.
    fn square(world: &mut World, at: DVec3, side: f32, color: Vec4) -> Entity {
        let at = Transform {
            translation: at,
            rotation: Quat::IDENTITY,
            scale: Vec3::new(side, side, 1.0),
        };
        let sprite = Sprite {
            color,
            ..Sprite::default()
        };
        world.spawn((at, sprite))
    }

    /// A frame of `world` seeing everything, zoomed out to a pixel a unit, with the map shown
    /// below two.
    fn frame(world: &World, scratch: &mut Scratch, textures: &mut Textures) -> Draws {
        scratch.view = Some([Vec2::splat(-1e4), Vec2::splat(1e4)]);
        (scratch.map.below, scratch.map.scale) = (Some(2.0), Some(1.0));
        let chunks = scratch.chunks.len();
        scratch.map.prepare(textures, chunks);
        let past = Past::default();
        let mut draws = Draws::default();
        draw_world(
            world,
            &past,
            &Placements::of(world, &past, 1.0),
            (1.0, DVec3::ZERO),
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

    /// Texel `[x, y]` of the image of the chunk keyed `key`, drawn this frame, from the chunk's
    /// least corner.
    fn texel(scratch: &Scratch, key: [i32; 2], [x, y]: [usize; 2]) -> [u8; 4] {
        let chunks = &scratch.chunks.chunks;
        let map = &scratch.map;
        let at = map
            .written
            .iter()
            .position(|&index| chunks[index as usize].key == key);
        let image = &map.pixels[at.expect("drawn this frame") * BYTES..];
        let texel = ((SIDE - 1 - y) * SIDE + x) * 4;
        image[texel..texel + 4].try_into().expect("four bytes")
    }

    /// A sprite covers the texels whose middles it covers, or else the one it's in, within its
    /// chunk.
    #[test]
    fn sprites_cover_the_texels_whose_middles_they_cover() {
        assert_eq!(texels(4.0, 2.0), Some(2..6));
        assert_eq!(texels(5.5, 0.5), Some(5..6));
        assert_eq!(texels(10.2, 0.05), Some(10..11));
        assert_eq!(texels(31.0, 3.0), Some(28..32));
        assert_eq!(texels(-0.5, 2.0), Some(0..2));
        assert_eq!(texels(-3.0, 0.5), None);
    }

    /// Each texel takes its topmost sprite's color, and a chunk's image is drawn again only after
    /// a member changes. A chunk's quad stands in for its sprites.
    #[test]
    fn the_map_shows_each_texel_s_topmost_sprite() {
        let (red, blue) = (Vec4::new(1.0, 0.0, 0.0, 1.0), Vec4::new(0.0, 0.0, 1.0, 1.0));
        let mut world = World::default();
        square(&mut world, DVec3::new(4.0, 4.0, 0.0), 4.0, red);
        let top = square(&mut world, DVec3::new(5.5, 5.5, 0.5), 1.0, blue);
        square(&mut world, DVec3::new(10.2, 20.7, 0.0), 0.1, Vec4::ONE);
        square(&mut world, DVec3::new(40.0, 8.0, 0.0), 1.0, red);
        let mut scratch = Scratch::default();
        let mut textures = Textures::default();
        let draws = frame(&world, &mut scratch, &mut textures);
        assert_eq!(draws.len(), 2, "a quad a chunk");
        assert_eq!(scratch.map.written.len(), 2);
        assert_eq!(texel(&scratch, [0, 0], [2, 2]), [255, 0, 0, 255]);
        assert_eq!(texel(&scratch, [0, 0], [5, 5]), [0, 0, 255, 255]);
        assert_eq!(texel(&scratch, [0, 0], [6, 6]), [0; 4]);
        assert_eq!(texel(&scratch, [0, 0], [10, 20]), [255; 4]);
        assert_eq!(texel(&scratch, [1, 0], [8, 8]), [255, 0, 0, 255]);
        scratch.map.flush(&mut textures, &scratch.chunks);
        world.advance();
        frame(&world, &mut scratch, &mut textures);
        assert!(scratch.map.written.is_empty(), "nothing changed");
        world.advance();
        let sprite = world.get_mut::<Sprite>(top).expect("alive");
        sprite.color = Vec4::new(0.0, 1.0, 0.0, 1.0);
        frame(&world, &mut scratch, &mut textures);
        assert_eq!(scratch.map.written.len(), 1);
        assert_eq!(texel(&scratch, [0, 0], [5, 5]), [0, 255, 0, 255]);
    }

    /// Another world's chunks take the slots the last world's held, so the map shows each world
    /// whole, however many come.
    #[test]
    fn a_world_after_another_finds_every_slot_free() {
        let across = 40;
        let mut world = World::default();
        for chunk in 0..across * across {
            let [x, y] = [chunk % across, chunk / across].map(|at| f64::from(at) * 32.0 + 16.0);
            square(&mut world, DVec3::new(x, y, 0.0), 1.0, Vec4::ONE);
        }
        let mut scratch = Scratch::default();
        let mut textures = Textures::default();
        // Indexed first, because pages are made for the chunks of the frame before.
        frame(&World::default(), &mut scratch, &mut textures);
        for round in 0..4 {
            let world = world.clone();
            let draws = frame(&world, &mut scratch, &mut textures);
            assert_eq!(draws.len(), 1_600, "world {round}");
            scratch.map.flush(&mut textures, &scratch.chunks);
        }
        assert_eq!(scratch.map.pages.len(), 1);
    }

    /// A full `Textures` warns `engine.no_map_page` once across repeated frames and resets once a
    /// page succeeds again.
    #[test]
    fn full_textures_warns_once_and_resets_when_room_returns() {
        let mut full = Textures::default();
        let pixel = [0u8; 4];
        while full.room() > 0 {
            full.add_written("fill", [1, 1], &pixel).expect("fits");
        }
        let logged = crate::testing::logged();
        let mut map = super::Map {
            below: Some(2.0),
            scale: Some(1.0),
            ..super::Map::default()
        };
        for _ in 0..5 {
            map.prepare(&mut full, 1);
        }
        let warnings: Vec<_> = logged
            .codes
            .try_iter()
            .filter(|code| code == "engine.no_map_page")
            .collect();
        assert_eq!(warnings.len(), 1, "warned once while full");
        assert!(map.pages.is_empty());

        let mut fresh = Textures::default();
        map.prepare(&mut fresh, 1);
        assert_eq!(map.pages.len(), 1, "recovered when room returned");

        // Filling the renderer again when a second page is needed warns once more.
        for _ in 0..3 {
            map.prepare(&mut full, super::SLOTS);
        }
        let warnings: Vec<_> = logged
            .codes
            .try_iter()
            .filter(|code| code == "engine.no_map_page")
            .collect();
        assert_eq!(warnings.len(), 1, "latch reset after success");
    }
}
