//! Tile worlds drawn: the chunks the view sees, made where drawing keeps them.

use gg_core::math::{DAffine3, DVec2, DVec3, Mat4, Vec2, Vec3, Vec4};
use gg_renderer::{Draws, Sprite};

use super::made::{Made, around, local_tile};
use super::{AREA, ChunkKey, SIDE, TileWorld, chunk_corner};
use crate::tile_light::TileLights;
use crate::tile_map::Lookup;
use crate::transform::from_origin;
use crate::{Entity, EntityId, TileGen, World};

/// The most chunks drawn each way from the chunk at the view's middle: 17 by 17 at most.
const MOST_REACH: i32 = 8;

/// The chunks around the frame's origin a view not seen straight down draws, each way.
const UNCULLED: f64 = 96.0;

/// Frames a chunk the view no longer sees stays made, so a view panning back makes nothing again.
const KEPT_FRAMES: u64 = 120;

/// The most chunks drawing keeps made for a world.
const MOST_KEPT: usize = 1024;

/// What drawing keeps of tile worlds between frames: each world's chunks lately seen, made.
///
/// Drawing makes its own chunks, apart from the world's [`TileChunks`](super::TileChunks), because
/// the view isn't the simulation's: the world's chunks are the same on every peer, and a frame
/// draws with the world shared.
#[derive(Default)]
pub(crate) struct WorldsDrawn {
    /// Each world drawn lately, by ID, in ID order.
    worlds: Vec<(EntityId, Made, u64)>,
    frame: u64,
    keys: Vec<ChunkKey>,
    /// Each tile's sprite: where, its sprite, its world's ID, and its column and row, for light.
    sprites: Vec<(Mat4, Sprite, u64, [i64; 2])>,
}

impl WorldsDrawn {
    /// Starts a frame.
    pub(crate) fn begin(&mut self) {
        self.frame += 1;
    }

    /// Ends a frame: drops worlds this frame didn't draw.
    pub(crate) fn finish(&mut self) {
        let frame = self.frame;
        self.worlds.retain(|&(_, _, drawn)| drawn == frame);
    }

    /// How many chunks it keeps made, over every world.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.worlds.iter().map(|(_, made, _)| made.len()).sum()
    }

    /// Draws `entity`'s tile world, tinted by `tint`, `seconds` into the run, into `draws`, lit by
    /// `lights` where they light it.
    ///
    /// It draws the chunks `view` overlaps, a rectangle from `origin`, seen straight down, at most
    /// 8 chunks each way from the chunk at its middle. Without a view, it draws those within 96
    /// tiles of `origin`. Matrices are from `origin`, each chunk's placed in `f64`, so a world
    /// billions of tiles across draws as precisely far out as at its own origin.
    pub(crate) fn draw(
        &mut self,
        world: &World,
        entity: Entity,
        tint: Vec4,
        (origin, view): (DVec3, Option<[Vec2; 2]>),
        (seconds, lights): (f64, &TileLights),
        draws: &mut Draws,
    ) {
        let (Some(tiles), Some(id), Ok(placed)) = (
            world.get::<TileWorld>(entity),
            world.id(entity),
            world.global_transform(entity),
        ) else {
            return;
        };
        let generator = world.get::<TileGen>(entity);
        let inverse = placed.matrix.inverse();
        self.keys.clear();
        match view {
            Some([least, most]) => {
                let corners = [
                    DVec2::new(f64::from(least.x), f64::from(least.y)),
                    DVec2::new(f64::from(most.x), f64::from(least.y)),
                    DVec2::new(f64::from(least.x), f64::from(most.y)),
                    DVec2::new(f64::from(most.x), f64::from(most.y)),
                ];
                let corners = corners.map(|at| local_tile(&inverse, origin.truncate() + at));
                seen(corners, &mut self.keys);
            }
            None => around(
                local_tile(&inverse, origin.truncate()),
                UNCULLED,
                &mut self.keys,
            ),
        }
        let keys = std::mem::take(&mut self.keys);
        let made = made_for(&mut self.worlds, self.frame, (id, generator), &keys);
        self.sprites.clear();
        let looks = Looks::new(tiles, tint, seconds);
        for &key in &keys {
            let Some(layers) = made.get(key) else {
                continue;
            };
            let [column, row] = chunk_corner(key);
            let corner = DVec3::new(column as f64, -(row as f64), 0.0);
            let at = from_origin(placed.matrix * DAffine3::from_translation(corner), origin);
            let edits = tiles.edits.chunk(key);
            looks.chunk(
                made,
                layers,
                edits,
                [column, row],
                at,
                id,
                &mut self.sprites,
            );
        }
        self.keys = keys;
        match lights.map(id.get()) {
            Some(lit) => draws.extend_shaded_sprites(
                (self.sprites.drain(..))
                    .map(|(at, sprite, id, tile)| (at, sprite, lights.corners(lit, tile), id)),
            ),
            None => draws.extend_sprites(
                (self.sprites.drain(..)).map(|(at, sprite, id, _)| (at, sprite, id)),
            ),
        }
    }

    /// The chunks of the world of ID `id`, made by `generator`, once each of `keys` is made, as
    /// [`draw`](Self::draw) keeps them: so tile light reads the chunks drawing draws.
    pub(crate) fn made(
        &mut self,
        id: EntityId,
        generator: Option<&TileGen>,
        keys: &[ChunkKey],
    ) -> &Made {
        made_for(&mut self.worlds, self.frame, (id, generator), keys)
    }
}

/// World `id`'s chunks of `worlds`, made by `generator`, once each of `keys` is made and stamped
/// with `frame`, and those not wanted for [`KEPT_FRAMES`] dropped.
fn made_for<'w>(
    worlds: &'w mut Vec<(EntityId, Made, u64)>,
    frame: u64,
    (id, generator): (EntityId, Option<&TileGen>),
    keys: &[ChunkKey],
) -> &'w mut Made {
    let at = worlds.binary_search_by_key(&id, |(it, ..)| *it);
    let at = at.unwrap_or_else(|at| {
        worlds.insert(at, (id, Made::default(), frame));
        at
    });
    let (_, made, drawn) = &mut worlds[at];
    *drawn = frame;
    made.renew(generator);
    made.want(keys, frame, MOST_KEPT.max(keys.len()));
    made.drop_before(frame.saturating_sub(KEPT_FRAMES));
    made
}

/// Pushes onto `keys` the chunks overlapping the quadrilateral of `corners`, columns and rows of
/// tiles, at most [`MOST_REACH`] each way from the chunk at its middle, rows first.
fn seen(corners: [DVec2; 4], keys: &mut Vec<ChunkKey>) {
    let least = corners
        .iter()
        .fold(DVec2::INFINITY, |least, &at| least.min(at));
    let most = corners
        .iter()
        .fold(DVec2::NEG_INFINITY, |most, &at| most.max(at));
    if !(least.is_finite() && most.is_finite()) {
        return;
    }
    let side = f64::from(SIDE);
    let middle = ((least + most) / 2.0 / side).floor();
    let reach = f64::from(MOST_REACH);
    let chunk = |at: f64, middle: f64| (at / side).floor().clamp(middle - reach, middle + reach);
    let fits = |at: f64| (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&at);
    let [left, right] = [chunk(least.x, middle.x), chunk(most.x, middle.x)];
    let [top, bottom] = [chunk(least.y, middle.y), chunk(most.y, middle.y)];
    if !(fits(left) && fits(right) && fits(top) && fits(bottom)) {
        return;
    }
    for row in top as i32..=bottom as i32 {
        for column in left as i32..=right as i32 {
            keys.push([column, row]);
        }
    }
}

/// How a world's tiles look this frame.
struct Looks<'w> {
    lookup: Lookup<'w>,
    tiles: &'w TileWorld,
    color: Vec4,
    seconds: f64,
}

impl<'w> Looks<'w> {
    fn new(tiles: &'w TileWorld, tint: Vec4, seconds: f64) -> Self {
        Self {
            lookup: Lookup::new(&tiles.legend),
            tiles,
            color: tiles.color * tint,
            seconds,
        }
    }

    /// Pushes onto `out` a sprite for each tile of the chunk whose top left tile is at `corner`, a
    /// column and row, drawn at `at`: its made `layers` but where `edits` changes them.
    #[expect(clippy::too_many_arguments, reason = "what a chunk draws by")]
    fn chunk(
        &self,
        made: &Made,
        layers: &[u8; AREA],
        edits: &[(u16, char)],
        corner: [i64; 2],
        at: Mat4,
        id: EntityId,
        out: &mut Vec<(Mat4, Sprite, u64, [i64; 2])>,
    ) {
        let tiles = self.tiles;
        let (columns, rows) = (tiles.columns.max(1), tiles.rows.max(1));
        let last = columns.saturating_mul(rows) - 1;
        let size = Vec2::new(columns as f32, rows as f32);
        let mut edits = edits.iter().peekable();
        for place in 0..AREA as u16 {
            let edited = edits
                .next_if(|&&(at, _)| at == place)
                .map(|&(_, symbol)| symbol);
            let symbol = edited.unwrap_or_else(|| match made.maker() {
                Some(maker) => maker.symbol_of(layers[usize::from(place)]),
                None => ' ',
            });
            let Some(tile) = self.lookup.tile(symbol) else {
                continue;
            };
            let [x, y] = [u32::from(place) % SIDE, u32::from(place) / SIDE];
            // Variants by the tile's place, wrapped to 32 bits: alike in each chunk's corner.
            let [column, row] = [corner[0] + i64::from(x), corner[1] + i64::from(y)];
            let cell = (tile.cell_at(column as u32, row as u32, self.seconds)).min(last);
            let cell_at = Vec2::new((cell % columns) as f32, (cell / columns) as f32);
            let sprite = Sprite {
                color: self.color,
                texture: tiles.sheet,
                rect: [cell_at / size, (cell_at + Vec2::ONE) / size],
                sampler: tiles.sampler,
                ..Sprite::default()
            };
            let middle = Vec3::new(x as f32 + 0.5, -(y as f32) - 0.5, 0.0);
            let at = at * Mat4::from_translation(middle);
            out.push((at, sprite, id.get(), [column, row]));
        }
    }
}
