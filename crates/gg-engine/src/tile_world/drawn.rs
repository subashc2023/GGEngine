//! Tile worlds drawn: the chunks the view sees, made where drawing keeps them.

use gg_core::math::{DAffine3, DVec2, DVec3, Mat4, Vec2, Vec3, Vec4};
use gg_renderer::{Draws, Sprite};

use super::made::{Made, around, local_tile};
use super::{AREA, ChunkKey, SIDE, TileWorld, chunk_corner, chunk_of};
use crate::sheet::Described;
use crate::tile_gen::{Generator, Maker};
use crate::tile_light::TileLights;
use crate::tile_map::{Cells, CornerPieces, Lookup, Spot, quarter_turns};
use crate::transform::from_origin;
use crate::{Entity, EntityId, Joins, Slope, World};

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
    /// Each ground piece's sprite: where, its sprite, its world's ID, where it stands, for light,
    /// and its corners' shade by their levels.
    sprites: Vec<Drawn>,
    /// Each sprite that stands, cliffs' and objects', alike: drawn after every chunk's ground,
    /// which reaches half a tile into the chunks beside it. Each chunk's are by [`Stands`].
    over: Vec<Drawn>,
    /// Where each chunk's sprites that stand begin in `over`, by the row they stand on.
    stands: Vec<Stands>,
    /// `over` in the order drawn: row by row across all the chunks of a row of chunks.
    ordered: Vec<Drawn>,
}

/// Where a chunk's sprites that stand begin in [`WorldsDrawn`]'s `over`, by the row they stand
/// on, and where they end: rows `2 y` for cliffs on the corners above tile row `y`, and `2 y + 1`
/// for what stands on tile row `y`.
type Stands = [u32; STAND_ROWS + 1];

/// Rows a chunk's sprites stand on: a row of corners above each row of tiles, then the row.
const STAND_ROWS: usize = 2 * SIDE as usize;

/// A tile's sprite as [`WorldsDrawn`] keeps it.
type Drawn = (Mat4, Sprite, u64, Spot, [f32; 4]);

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
        let generator = Generator::of(world, entity);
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
        self.over.clear();
        self.stands.clear();
        let described = tiles.sheet.and_then(|sheet| world.assets().sheet(sheet));
        let looks = Looks::new(tiles, described, tint, seconds);
        for &key in &keys {
            let Some(layers) = made.get(key) else {
                self.stands.push([self.over.len() as u32; STAND_ROWS + 1]);
                continue;
            };
            let [column, row] = chunk_corner(key);
            let corner = DVec3::new(column as f64, -(row as f64), 0.0);
            let at = from_origin(placed.matrix * DAffine3::from_translation(corner), origin);
            let edits = tiles.edits.chunk(key);
            let stands = looks.chunk(
                made,
                layers,
                edits,
                [column, row],
                at,
                id,
                [&mut self.sprites, &mut self.over],
            );
            self.stands.push(stands);
        }
        order(&keys, &self.stands, &self.over, &mut self.ordered);
        self.keys = keys;
        self.over.clear();
        let sprites = self.sprites.drain(..).chain(self.ordered.drain(..));
        let shaded =
            |light: [Vec3; 4], shade: [f32; 4]| std::array::from_fn(|at| light[at] * shade[at]);
        match (lights.map(id.get()), looks.shades()) {
            (Some(lit), _) => {
                draws.extend_shaded_sprites(sprites.map(|(at, sprite, id, spot, shade)| {
                    (at, sprite, shaded(lights.shade(lit, spot), shade), id)
                }))
            }
            (None, true) => draws.extend_shaded_sprites(
                sprites.map(|(at, sprite, id, _, shade)| (at, sprite, shade.map(Vec3::splat), id)),
            ),
            (None, false) => {
                draws.extend_sprites(sprites.map(|(at, sprite, id, ..)| (at, sprite, id)))
            }
        }
    }

    /// The chunks of the world of ID `id`, made by `generator`, once each of `keys` is made, as
    /// [`draw`](Self::draw) keeps them: so tile light reads the chunks drawing draws.
    pub(crate) fn made(
        &mut self,
        id: EntityId,
        generator: Option<Generator<'_>>,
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
    (id, generator): (EntityId, Option<Generator<'_>>),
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

/// Puts `over`'s sprites onto `ordered` nearest last: row by row of what they stand on, each row
/// across the chunks of its row of chunks, whose sprites `stands` says begin where, a chunk each of
/// `keys`, rows of chunks first.
fn order(keys: &[ChunkKey], stands: &[Stands], over: &[Drawn], ordered: &mut Vec<Drawn>) {
    ordered.clear();
    let mut first = 0;
    while first < keys.len() {
        let row = keys[first][1];
        let last = (first..keys.len())
            .find(|&at| keys[at][1] != row)
            .unwrap_or(keys.len());
        for stand in 0..STAND_ROWS {
            for chunk in &stands[first..last] {
                let [from, to] = [chunk[stand], chunk[stand + 1]].map(|at| at as usize);
                ordered.extend_from_slice(&over[from..to]);
            }
        }
        first = last;
    }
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

/// Tiles across and down a chunk with a tile round it, as joined tiles read their neighbors.
const RING: usize = SIDE as usize + 2;

/// How a world's tiles look this frame.
struct Looks<'w> {
    lookup: Lookup<'w>,
    tiles: &'w TileWorld,
    cells: Cells<'w>,
    color: Vec4,
    seconds: f64,
    /// Whether any tile joins its neighbors or is ground, or levels draw, so the tiles round a
    /// chunk are read.
    neighbors: bool,
    ground: bool,
    /// Whether cliffs or ramps draw.
    levels: bool,
}

impl<'w> Looks<'w> {
    /// Whether levels shade what's drawn.
    fn shades(&self) -> bool {
        self.levels && self.tiles.level_shade > 0.0
    }

    fn new(
        tiles: &'w TileWorld,
        described: Option<&'w Described>,
        tint: Vec4,
        seconds: f64,
    ) -> Self {
        let lookup = Lookup::new(&tiles.legend);
        let ground = lookup.has_ground();
        let levels = tiles.cliffs.is_some() || tiles.ramps.is_some();
        let sides = (tiles.legend.iter()).any(|tile| tile.joins == Joins::Sides);
        Self {
            lookup,
            tiles,
            cells: Cells::new(tiles.sheet, [tiles.columns, tiles.rows], described),
            color: tiles.color * tint,
            seconds,
            neighbors: ground || levels || sides,
            ground,
            levels,
        }
    }

    /// The character at `at`, a column and row, and its made byte: its edit, else its chunk's
    /// made tile where `made` holds it, else what its maker makes there. A byte of 0 without a
    /// maker.
    fn symbol(&self, made: &Made, at: [i64; 2]) -> (char, u8) {
        let Some((key, place)) = chunk_of(at) else {
            return (' ', 0);
        };
        let edited = self.tiles.edits.get(key, place);
        let (Some(maker), layers) = (made.maker(), made.get(key)) else {
            return (edited.unwrap_or(' '), 0);
        };
        // Bytes only where levels draw: a byte reads its neighbors' levels.
        let byte = match layers {
            Some(layers) => Some(layers[usize::from(place)]),
            None if self.levels => Some(maker.byte_at(at[0], at[1])),
            None => None,
        };
        let symbol = edited.unwrap_or_else(|| match byte {
            Some(byte) => maker.symbol_of(byte),
            None => maker.symbol_at(at[0], at[1]),
        });
        (symbol, byte.unwrap_or(0))
    }

    /// Pushes onto `out`'s first the ground pieces of each corner up and left of a tile of the
    /// chunk whose top left tile is at `corner`, a column and row, drawn at `at`, and onto its
    /// second what stands: cliffs' pieces, ramps and objects, an object's `under` object before
    /// it, row by row. Its tiles are its made `layers` but where `edits` changes them. Returns
    /// where in `out`'s second each row of what stands begins ([`Stands`]).
    #[expect(clippy::too_many_arguments, reason = "what a chunk draws by")]
    fn chunk(
        &self,
        made: &Made,
        layers: &[u8; AREA],
        edits: &[(u16, char)],
        corner: [i64; 2],
        at: Mat4,
        id: EntityId,
        [under, out]: [&mut Vec<Drawn>; 2],
    ) -> Stands {
        let tiles = self.tiles;
        let mut stands = [0; STAND_ROWS + 1];
        // The chunk's characters and made bytes and, where tiles join, those of a tile round it.
        let mut ring = [' '; RING * RING];
        let mut bytes = [0; RING * RING];
        let mut edits = edits.iter().peekable();
        for place in 0..AREA as u16 {
            let edited = edits
                .next_if(|&&(at, _)| at == place)
                .map(|&(_, symbol)| symbol);
            let symbol = edited.unwrap_or_else(|| match made.maker() {
                Some(maker) => maker.symbol_of(layers[usize::from(place)]),
                None => ' ',
            });
            let [x, y] = [
                usize::from(place) % RING_SIDE,
                usize::from(place) / RING_SIDE,
            ];
            ring[(y + 1) * RING + x + 1] = symbol;
            bytes[(y + 1) * RING + x + 1] = layers[usize::from(place)];
        }
        if self.neighbors {
            for y in 0..RING {
                for x in 0..RING {
                    if (1..=RING_SIDE).contains(&x) && (1..=RING_SIDE).contains(&y) {
                        continue;
                    }
                    let place = [corner[0] + x as i64 - 1, corner[1] + y as i64 - 1];
                    (ring[y * RING + x], bytes[y * RING + x]) = self.symbol(made, place);
                }
            }
        }
        let sprite = |cell: u32| self.cells.sprite(cell, self.color, tiles.sampler);
        let standing = self.cells.standing;
        let lookup = &self.lookup;
        let maker = made.maker().filter(|_| self.levels);
        let level = |at: usize| maker.map_or(0, |maker| maker.level_of(bytes[at]));
        // Each level below the highest draws `level_shade` darker.
        let highest = maker.map_or(0, Maker::levels);
        let shade = |at: usize| {
            let below = f32::from(highest.saturating_sub(level(at)));
            (1.0 - tiles.level_shade * below).max(0.0)
        };
        // A corner piece's shades, its corners at the middles of the tiles round it, turned as it is.
        let corner_shade = |x: usize, y: usize, quarters: u8| -> [f32; 4] {
            let world = [
                (y + 1) * RING + x,
                (y + 1) * RING + x + 1,
                y * RING + x + 1,
                y * RING + x,
            ]
            .map(shade);
            let quarters = usize::from(quarters & 3);
            std::array::from_fn(|at| world[(at + 4 - quarters) % 4])
        };
        for y in 0..RING_SIDE {
            stands[2 * y] = out.len() as u32;
            for x in 0..RING_SIDE {
                let [column, row] = [corner[0] + x as i64, corner[1] + y as i64];
                // Variants by the tile's place, wrapped to 32 bits: alike in each chunk's corner.
                let place = [column as u32, row as u32];
                if self.ground {
                    let grounds = [[0, 0], [1, 0], [0, 1], [1, 1]]
                        .map(|[dx, dy]| lookup.ground(ring[(y + dy) * RING + x + dx]));
                    for (ground, covered) in CornerPieces::new(grounds) {
                        let tile = lookup.at(ground);
                        let Some((piece, quarters)) = tile.joins.piece(covered) else {
                            continue;
                        };
                        let cell = tile.cell_of(place[0], place[1], self.seconds, piece);
                        let between = Vec3::new(x as f32, -(y as f32), 0.0);
                        let turned = Mat4::from_translation(between) * quarter_turns(quarters);
                        let at = at * turned * standing;
                        let spot = Spot::Corner([column, row], quarters);
                        let shade = corner_shade(x, y, quarters);
                        under.push((at, sprite(cell), id.get(), spot, shade));
                    }
                }
                // A cliff piece for each step up between the corner's tiles, lowest first.
                if let (Some(cliffs), Some(_)) = (&tiles.cliffs, maker) {
                    let levels = [[0, 0], [1, 0], [0, 1], [1, 1]]
                        .map(|[dx, dy]| level((y + dy) * RING + x + dx));
                    let [low, high] =
                        [levels.iter().min(), levels.iter().max()].map(|at| *at.unwrap_or(&0));
                    for step in low + 1..=high {
                        let covered = (0..4).fold(0, |covered, bit| {
                            covered | u8::from(levels[bit] >= step) << bit
                        });
                        let Some((piece, quarters)) = cliffs.joins.piece(covered) else {
                            continue;
                        };
                        let cell = cliffs.cell_of(place[0], place[1], self.seconds, piece);
                        let between = Vec3::new(x as f32, -(y as f32), 0.0);
                        let turned = Mat4::from_translation(between) * quarter_turns(quarters);
                        let at = at * turned * standing;
                        let spot = Spot::Corner([column, row], quarters);
                        let shade = corner_shade(x, y, quarters);
                        out.push((at, sprite(cell), id.get(), spot, shade));
                    }
                }
            }
            stands[2 * y + 1] = out.len() as u32;
            for x in 0..RING_SIDE {
                let [column, row] = [corner[0] + x as i64, corner[1] + y as i64];
                let place = [column as u32, row as u32];
                let middle = Vec3::new(x as f32 + 0.5, -(y as f32) - 0.5, 0.0);
                let at = at * Mat4::from_translation(middle);
                let stand = at * standing;
                let spot = Spot::Tile([column, row]);
                let here = (y + 1) * RING + x + 1;
                let shades = [shade(here); 4];
                // A ramp, by the side it climbs to, half a tile toward it: its stairs straddle
                // the cliff's edge, so they cut through the cliff's face and lip.
                if let (Some(ramps), Some(maker)) = (&tiles.ramps, maker)
                    && maker.slope_of(bytes[here]) == Slope::Ramp
                {
                    let sides = [here - RING, here + 1, here + RING, here - 1];
                    let up = (0..4)
                        .find(|&side| level(sides[side]) > level(here))
                        .unwrap_or(0);
                    let toward = [[0.0, 0.5], [0.5, 0.0], [0.0, -0.5], [-0.5, 0.0]][up];
                    let at = at * Mat4::from_translation(Vec3::new(toward[0], toward[1], 0.0));
                    let cell = ramps.cell_in(place, self.seconds, 4, up as u32);
                    out.push((at * standing, sprite(cell), id.get(), spot, shades));
                }
                let symbol = ring[here];
                let Some(tile) = lookup.tile(symbol).filter(|tile| !tile.joins.ground()) else {
                    continue;
                };
                if let Some(under) = lookup.under(tile) {
                    let cell = under.look_under(place, self.seconds);
                    out.push((stand, sprite(cell), id.get(), spot, shades));
                }
                let near = |dx: i32, dy: i32| {
                    let [x, y] = [x as i32 + 1 + dx, y as i32 + 1 + dy];
                    Some(ring[y as usize * RING + x as usize])
                };
                let cell = tile.look(place, self.seconds, near);
                out.push((stand, sprite(cell), id.get(), spot, shades));
            }
        }
        stands[STAND_ROWS] = out.len() as u32;
        stands
    }
}

/// Tiles across a chunk.
const RING_SIDE: usize = SIDE as usize;

#[cfg(test)]
mod tests {
    use gg_renderer::{Mipmaps, Texture, Textures};

    use super::*;
    use crate::Tile;
    use crate::sheet::SheetCells;

    /// Two textures: a sheet's colors, then its normal map.
    fn textures() -> [Texture; 2] {
        let mut textures = Textures::default();
        ["colors", "normals"].map(|name| {
            let added = textures.add(name, [1, 1], &[0; 4], Mipmaps::None);
            added.expect("a texture")
        })
    }

    /// A baked sheet of 64 by 128 cells, a tile across and two down, with a normal map.
    fn described() -> Described {
        let maps = ["color", "normal"].map(String::from);
        Described {
            cells: SheetCells::from_parts(
                [[68 * 4, 132 * 8], [64, 128]],
                (2, 4),
                (Some(1.0), 1.0),
                [0.0, -0.25],
                &maps,
            ),
            normal: Some(textures()[1]),
            surface: None,
        }
    }

    /// A world of ground `g` and trees `T` on it, the trees' cell 16.
    fn trees() -> TileWorld {
        let tree = Tile {
            under: "g".into(),
            ..Tile::new('T', 16)
        };
        TileWorld {
            sheet: Some(textures()[0]),
            legend: vec![Tile::new('g', 0).joined(Joins::Dual, "", ""), tree],
            ..TileWorld::default()
        }
    }

    /// What a chunk of `tiles` whose top left tile is `corner` draws, its tiles `g` but where
    /// `trees` stand: its ground, then what stands, and where each row of that begins.
    fn chunk(
        tiles: &TileWorld,
        described: &Described,
        corner: [i64; 2],
        trees: &[u16],
    ) -> (Vec<Drawn>, Vec<Drawn>, Stands) {
        let edits: Vec<(u16, char)> = (0..AREA as u16)
            .map(|place| (place, if trees.contains(&place) { 'T' } else { 'g' }))
            .collect();
        let looks = Looks::new(tiles, Some(described), Vec4::ONE, 0.0);
        let at = Mat4::from_translation(Vec3::new(corner[0] as f32, -(corner[1] as f32), 0.0));
        let (mut under, mut over) = (Vec::new(), Vec::new());
        let id = EntityId::new(1).expect("an ID");
        let stands = looks.chunk(
            &Made::default(),
            &[0; AREA],
            &edits,
            corner,
            at,
            id,
            [&mut under, &mut over],
        );
        (under, over, stands)
    }

    /// A baked sheet's cell stands on its tile, inside its gutters, lit by its maps: its ground
    /// square on the tile and what rises a tile above it.
    #[test]
    fn a_tall_cell_stands_on_its_tile_lit() {
        let (tiles, described) = (trees(), described());
        let tree = 5 * SIDE as u16 + 3;
        let (under, over, _) = chunk(&tiles, &described, [0, 0], &[tree]);
        assert_eq!(under.len(), AREA, "a ground piece a corner");
        let (at, sprite, ..) = *over.last().expect("the tree");
        // Row 5 covers y from -6 to -5.
        let bottom = at.transform_point3(Vec3::new(0.0, -0.5, 0.0));
        let top = at.transform_point3(Vec3::new(0.0, 0.5, 0.0));
        assert_eq!([bottom.x, bottom.y, top.y], [3.5, -6.0, -4.0]);
        assert_eq!(sprite.rect, described.cells.rect(16));
        assert!(sprite.lit);
        assert_eq!(sprite.normal_map, described.normal);
        assert_eq!(sprite.surface_map, None);
    }

    /// What stands draws row by row across a row of chunks, nearest last: a tree on row 2 of the
    /// chunk on the right draws before one on row 10 of the chunk on the left.
    #[test]
    fn what_stands_draws_nearest_last_across_chunks() {
        let (tiles, described) = (trees(), described());
        let left = chunk(&tiles, &described, [0, 0], &[10 * SIDE as u16 + 31]);
        let right = chunk(&tiles, &described, [SIDE as i64, 0], &[2 * SIDE as u16]);
        let mut over = left.1.clone();
        let mut shifted = right.2;
        shifted.iter_mut().for_each(|at| *at += over.len() as u32);
        over.extend(right.1.iter().copied());
        let mut ordered = Vec::new();
        order(&[[0, 0], [1, 0]], &[left.2, shifted], &over, &mut ordered);
        let rows: Vec<f32> = (ordered.iter())
            .map(|(at, ..)| at.transform_point3(Vec3::ZERO).x)
            .collect();
        assert_eq!(rows, [32.5, 31.5]);
    }
}
