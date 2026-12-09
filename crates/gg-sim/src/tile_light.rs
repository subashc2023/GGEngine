//! Light by tile: a tile map or tile world lit by the sky down its open columns, by glowing tiles
//! and by lamps, flooding from tile to tile, as each frame draws it.

use gg_core::math::{DAffine3, DVec2, DVec3, Mat4, Vec2, Vec3};

#[cfg(feature = "testing")]
use crate::World;
use crate::interpolation::DrawnTransforms;
use crate::tile_gen::{Layer, Maker, SideMaker};
use crate::tile_map::{Lookup, Spot, Window, row_chars};
use crate::tile_world::{ChunkKey, Made, SIDE, WorldsDrawn, chunk_corner, local_tile};
use crate::transform::from_origin;
use crate::{
    Component, Entity, EntityId, Reflect, Tile, TileMap, TileWorld, Transform, WorldClock,
};

/// Light by tile on the [`TileMap`] or [`TileWorld`] of its entity, as a frame draws it: tiles
/// darken by the light that reaches them, and sprites over the map by the light where they stand.
///
/// - **Sources.** The sky lights each column from the map's top down to its first tile that takes
///   light (an `opacity` above 0). A tile world has no top: its sky comes from above its
///   generator's surface and its highest edit. A character of `tiles` gives off its `emission`. A
///   [`TileLamp`] gives off its color.
/// - **Spread.** Light floods to the four neighbors of each tile, each channel apart, losing
///   `falloff` a tile, and the tile's opacity besides as it enters it. A solid tile's opacity is
///   `solid` unless `tiles` says otherwise; another tile's is 0. So light reaches `1 / falloff`
///   tiles through caves, and a little way into rock.
/// - **Drawing.** Each tile's colors are times its light, blended between its corners, so light
///   falls off smoothly. A sprite over the map takes the light at its origin, and so does a
///   [lit](crate::Sprite::lit) sprite, before the frame's lights shade it.
/// - **Cost.** Each frame computes it for the tiles in view and as many round them as light
///   reaches, so a light out of view still shows. A view that isn't straight down and
///   orthographic sees a map of at most 262,144 tiles lit whole; a larger one draws unlit. It
///   sees a tile world's tiles within 96 of the frame's origin lit, as many as it draws. A frame
///   lights at most 524,288 of a tile world's tiles, and a world it would light more of draws
///   unlit.
///
/// It isn't in the tick or the world's hash: a frame computes it from the world as drawn.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct TileLight {
    /// The sky's light, linear RGB: 1 is full light. The world's [`Clock`](crate::Clock) colors
    /// it by its daylight, so a day's cycle darkens the surface at night.
    #[reflect(color, default = Vec3::ONE)]
    pub sky: Vec3,
    /// The least light of any tile, linear RGB, so the deepest cave isn't quite black.
    #[reflect(color, default = Vec3::splat(0.01))]
    pub ambient: Vec3,
    /// Light lost from tile to tile: 0.08 of full light reaches 12 tiles.
    #[reflect(min = 0.005, max = 1.0, default = 0.08)]
    pub falloff: f32,
    /// Light lost entering a solid tile, on top of `falloff`, unless `tiles` says otherwise.
    #[reflect(min = 0.0, default = 0.25)]
    pub solid: f32,
    /// What characters give off and how much light they take, the first for a character counting.
    pub tiles: Vec<TileShine>,
}

impl Default for TileLight {
    fn default() -> Self {
        Self {
            sky: Vec3::ONE,
            ambient: Vec3::splat(0.01),
            falloff: 0.08,
            solid: 0.25,
            tiles: Vec::new(),
        }
    }
}

/// What a character of a [`TileLight`]'s map gives off, and how much light it takes.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct TileShine {
    /// The character. A string of another length matches no tile.
    pub symbol: String,
    /// The light it gives off, linear RGB: 1 is as bright as the sky, reaching as far.
    #[reflect(color, min = 0.0)]
    pub emission: Vec3,
    /// Light lost entering it, on top of the map's `falloff`. Above 0, it stops the sky's light.
    #[reflect(min = 0.0)]
    pub opacity: f32,
}

impl Default for TileShine {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            emission: Vec3::ZERO,
            opacity: 0.0,
        }
    }
}

impl TileShine {
    /// `symbol`, giving off `emission` and taking `opacity`.
    pub fn new(symbol: char, emission: Vec3, opacity: f32) -> Self {
        Self {
            symbol: symbol.into(),
            emission,
            opacity,
        }
    }
}

/// A light its entity carries over the [`TileLight`] maps, such as a held torch or a lantern.
///
/// It lights the tile it's over with `color` times `radius` times the map's `falloff`, so its
/// light reaches `radius` tiles through open tiles, each channel as far as its share of `color`.
/// It's as the frame draws its entity.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct TileLamp {
    /// Linear RGB.
    #[reflect(color, min = 0.0, default = Vec3::new(1.0, 0.75, 0.45))]
    pub color: Vec3,
    /// Tiles its light reaches.
    #[reflect(min = 0.0, default = 8.0)]
    pub radius: f32,
}

impl Default for TileLamp {
    fn default() -> Self {
        Self {
            color: Vec3::new(1.0, 0.75, 0.45),
            radius: 8.0,
        }
    }
}

/// Light levels a full light holds: 1.0 is this many.
const FULL: f32 = 256.0;
/// The brightest level a source starts at: 16 times full light.
const BRIGHTEST: u16 = 4096;
/// The most tiles of a map a view that isn't straight down lights.
const MOST_UNSEEN: u64 = 1 << 18;

/// The most tiles of a tile world a frame lights: past it, the world draws unlit.
const MOST_OF_WORLD: f64 = (1u64 << 19) as f64;

/// The most unedited cave rows a column probes for sky light per layer band, and the most probes
/// across a frame.
const MOST_SKY_ROWS: u32 = 1024;
const MOST_SKY_PROBES: u32 = MOST_OF_WORLD as u32;

/// The tiles round the frame's origin a view not seen straight down lights in a tile world, each
/// way, before light's reach: as many as it draws.
const UNCULLED: f64 = 96.0;

/// A map or tile world lit this frame.
#[derive(Clone, Copy, Debug)]
pub struct LitMap {
    /// Its entity's ID, which its tiles draw with.
    id: u64,
    /// From the frame's origin into the tiles lit's own space, whose origin is the top left corner
    /// of the top left tile lit. Tile `c`, `r` of them covers x from `c` to `c + 1` and y from
    /// `-r - 1` to `-r`, so a world billions of tiles across lights as precisely far out.
    inverse: Mat4,
    /// The column and row of the map's or world's top left tile lit.
    corner: [i64; 2],
    across: usize,
    down: usize,
    /// Where its light starts in [`TileLights::light`].
    start: usize,
}

impl LitMap {
    /// The tile lit holding `local`, a point in the tiles lit's space: its column and row among
    /// them.
    fn holding(&self, local: Vec2) -> Option<[usize; 2]> {
        let [column, row] = [local.x.floor(), (-local.y).floor()];
        let fits = |at: f32, count: usize| (0.0..count as f32).contains(&at);
        (fits(column, self.across) && fits(row, self.down))
            .then_some([column as usize, row as usize])
    }
}

/// The frame's light by tile: each lit map's tiles' light, kept between frames so a frame
/// allocates nothing once it has grown, except for a legend too long for its `Lookup` to hold
/// in place.
#[derive(Default)]
pub struct TileLights {
    maps: Vec<LitMap>,
    /// Each lit map's tiles' light, row by row, linear RGB.
    light: Vec<Vec3>,
    /// Each lamp this frame, from the frame's origin: where, its color and its radius.
    lamps: Vec<(Vec2, Vec3, f32)>,
    /// A map's scratch: each tile's starting levels, light taken entering it, and its levels in
    /// one channel.
    seeds: Vec<[u16; 3]>,
    costs: Vec<u16>,
    levels: Vec<u16>,
    /// The tiles to flood from, by level.
    buckets: Vec<Vec<u32>>,
    /// By column of a map's tiles lit: whether the sky still comes down it.
    open: Vec<bool>,
    /// The chunks of a tile world's tiles lit.
    keys: Vec<ChunkKey>,
    /// By legend index: emission levels and opacity, or `None` for the map's defaults.
    shines: Vec<Option<([u16; 3], u16)>>,
    /// The world's clock's daylight this frame, which each map's sky is times: white without one.
    daylight: Vec3,
}

/// What a character gives off and the light it takes, as levels, by a legend's `lookup`, its
/// tiles' `shines`, and `solid`, the light a solid tile takes without a shine of its own.
fn shine_of(
    (lookup, legend): (&Lookup<'_>, &[Tile]),
    shines: &[Option<([u16; 3], u16)>],
    solid: u16,
    symbol: char,
) -> ([u16; 3], u16) {
    match lookup.index(symbol) {
        Some(index) => match shines[index] {
            Some(shine) => shine,
            None if legend[index].solid => ([0; 3], solid),
            None => ([0; 3], 0),
        },
        None => ([0; 3], 0),
    }
}

impl TileLights {
    /// Lights each [`TileLight`] map and tile world as `drawn_transforms` draws it, for a view that
    /// sees `view` from the frame's origin (`None` for one not straight down). A tile world's
    /// chunks come from `worlds`, which keeps them made for drawing too.
    pub fn find(
        &mut self,
        drawn_transforms: &DrawnTransforms<'_>,
        view: Option<[Vec2; 2]>,
        worlds: &mut WorldsDrawn,
    ) {
        self.maps.clear();
        self.light.clear();
        self.lamps.clear();
        let world = drawn_transforms.world();
        self.daylight = world
            .clock()
            .map_or(Vec3::ONE, |clock| clock.daylight().truncate());
        let (Some(lit), Some(transform)) = (
            world.component::<TileLight>(),
            world.component::<Transform>(),
        ) else {
            return;
        };
        let _zone = gg_core::zone!();
        if let Some(lamp) = world.component::<TileLamp>() {
            for (table, rows) in world.tables().iter().enumerate() {
                let (Some(lamps), true) = (rows.column::<TileLamp>(lamp), rows.has(transform))
                else {
                    continue;
                };
                for (row, lamp) in lamps.iter().enumerate() {
                    let at = drawn_transforms
                        .matrix(table, row)
                        .w_axis
                        .truncate()
                        .truncate();
                    self.lamps.push((at, lamp.color, lamp.radius));
                }
            }
        }
        if let Some(map) = world.component::<TileMap>() {
            for (table, rows) in world.tables().iter().enumerate() {
                let (Some(lights), Some(maps), true) = (
                    rows.column::<TileLight>(lit),
                    rows.column::<TileMap>(map),
                    rows.has(transform),
                ) else {
                    continue;
                };
                for (row, (light, map)) in lights.iter().zip(maps).enumerate() {
                    let matrix = drawn_transforms.matrix(table, row);
                    let id = world.id(rows.entities()[row]).expect("alive").get();
                    self.light_map(id, matrix, (map, light), view);
                }
            }
        }
        if world.component::<TileWorld>().is_some() {
            let origin = drawn_transforms.origin();
            for (entity, light, tiles) in world.query::<(Entity, &TileLight, &TileWorld)>() {
                let generator = crate::tile_gen::Generator::of(world, entity);
                let (Some(id), Ok(placed)) = (world.id(entity), world.global_transform(entity))
                else {
                    continue;
                };
                let lit = (light, tiles, generator);
                self.light_world((id, placed.matrix), lit, (origin, view), worlds);
            }
        }
    }

    /// The most tiles `light`'s brightest source reaches, the sky, a lamp or a shine.
    fn reach(&self, light: &TileLight) -> u32 {
        let falloff = level(light.falloff).max(1);
        let lamps = self.lamps.iter().map(|&(_, color, radius)| {
            let color = color * radius * light.falloff;
            level(color.max_element())
        });
        let shines = light
            .tiles
            .iter()
            .map(|shine| level(shine.emission.max_element()));
        let brightest = lamps
            .chain(shines)
            .fold(level((light.sky * self.daylight).max_element()), u16::max);
        u32::from(brightest.div_ceil(falloff))
    }

    /// Lights `map` by `light`, drawn at `matrix`.
    fn light_map(
        &mut self,
        id: u64,
        matrix: Mat4,
        (map, light): (&TileMap, &TileLight),
        view: Option<[Vec2; 2]>,
    ) {
        let reach = self.reach(light);
        let inverse = matrix.inverse();
        let rows = u32::try_from(map.tiles.len()).unwrap_or(u32::MAX);
        let window = match view.and_then(|view| seen(view, matrix, inverse)) {
            Some([least, most]) => Window::covering(least, most, reach.saturating_add(1)),
            None => {
                let across = map.tiles.iter().map(|row| row.chars().count()).max();
                let across = u32::try_from(across.unwrap_or(0)).unwrap_or(u32::MAX);
                let small = u64::from(across) * u64::from(rows) <= MOST_UNSEEN;
                small.then_some(Window {
                    columns: [0, across],
                    rows: [0, rows],
                })
            }
        };
        let Some(mut window) = window else {
            return;
        };
        window.rows[1] = window.rows[1].min(rows);
        if window.rows[0] >= window.rows[1] {
            return;
        }
        let Window { columns, rows } = window;
        let corner = Vec3::new(columns[0] as f32, -(rows[0] as f32), 0.0);
        let lit = LitMap {
            id,
            inverse: Mat4::from_translation(-corner) * inverse,
            corner: [i64::from(columns[0]), i64::from(rows[0])],
            across: (columns[1] - columns[0]) as usize,
            down: (rows[1] - rows[0]) as usize,
            start: self.light.len(),
        };
        self.seed_map(map, light, &lit, window);
        self.seed_lamps(light, &lit);
        self.spread(light, lit);
    }

    /// Lights the tile world of ID `id`, placed at `matrix`, by `light`, its tiles `tiles` made by
    /// `generator`, for a frame from `origin` whose view sees `view`.
    fn light_world(
        &mut self,
        (id, matrix): (EntityId, DAffine3),
        (light, tiles, generator): (
            &TileLight,
            &TileWorld,
            Option<crate::tile_gen::Generator<'_>>,
        ),
        (origin, view): (DVec3, Option<[Vec2; 2]>),
        worlds: &mut WorldsDrawn,
    ) {
        let inverse = matrix.inverse();
        // The view's corners, else the tiles drawing draws round the origin, in columns and rows.
        let (least, most) = match view {
            Some([least, most]) => {
                let corners = [
                    [least.x, least.y],
                    [most.x, least.y],
                    [least.x, most.y],
                    [most.x, most.y],
                ];
                let corners = corners.map(|[x, y]| {
                    let at = origin.truncate() + DVec2::new(f64::from(x), f64::from(y));
                    local_tile(&inverse, at)
                });
                let least = corners.iter().fold(DVec2::INFINITY, |it, &at| it.min(at));
                let most = corners
                    .iter()
                    .fold(DVec2::NEG_INFINITY, |it, &at| it.max(at));
                (least, most)
            }
            None => {
                let at = local_tile(&inverse, origin.truncate());
                (at - UNCULLED, at + UNCULLED)
            }
        };
        let margin = f64::from(self.reach(light)) + 1.0;
        let [left, right] = [(least.x - margin).floor(), (most.x + margin).ceil()];
        let [top, bottom] = [(least.y - margin).floor(), (most.y + margin).ceil()];
        // Within 2^53 tiles, as `TileWorld::tile_at` reaches.
        let fits = |at: f64| (-9.0e15..9.0e15).contains(&at);
        let area = (right - left) * (bottom - top);
        if !([left, right, top, bottom].into_iter().all(fits) && area > 0.0) || area > MOST_OF_WORLD
        {
            return;
        }
        let corner = [left as i64, top as i64];
        let at = DAffine3::from_translation(DVec3::new(left, -top, 0.0));
        let lit = LitMap {
            id: id.get(),
            inverse: from_origin(matrix * at, origin).inverse(),
            corner,
            across: (right - left) as usize,
            down: (bottom - top) as usize,
            start: self.light.len(),
        };
        // The chunks the tiles lit are in, made where drawing keeps its own.
        let mut keys = std::mem::take(&mut self.keys);
        keys.clear();
        let side = i64::from(SIDE);
        let last = [
            corner[0] + lit.across as i64 - 1,
            corner[1] + lit.down as i64 - 1,
        ];
        let [x0, y0] = corner.map(|at| at.div_euclid(side));
        let [x1, y1] = last.map(|at| at.div_euclid(side));
        for y in y0..=y1 {
            for x in x0..=x1 {
                if let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) {
                    keys.push([x, y]);
                }
            }
        }
        let made = worlds.made(id, generator, &keys);
        self.seed_world(light, tiles, &lit, made);
        self.fill_world(light, tiles, &lit, (made, &keys));
        self.keys = keys;
        self.seed_lamps(light, &lit);
        self.spread(light, lit);
    }

    /// Readies the scratch for `tiles` tiles of a map or world of `legend`, lit by `light`.
    fn prepare(&mut self, legend: &[Tile], light: &TileLight, tiles: usize) {
        let falloff = level(light.falloff).max(1);
        self.shines.clear();
        self.shines.extend(legend.iter().map(|tile| {
            let shine = light.tiles.iter().find(|shine| shine.symbol == tile.symbol);
            shine.map(|shine| (shine.emission.to_array().map(level), level(shine.opacity)))
        }));
        self.seeds.clear();
        self.seeds.resize(tiles, [0; 3]);
        self.costs.clear();
        self.costs.resize(tiles, falloff);
    }

    /// Fills `seeds` and `costs` for `lit`'s tiles of `map`, the tiles of `window`.
    fn seed_map(&mut self, map: &TileMap, light: &TileLight, lit: &LitMap, window: Window) {
        self.prepare(&map.legend, light, lit.across * lit.down);
        let Self {
            seeds,
            costs,
            shines,
            open,
            ..
        } = self;
        let across = lit.across;
        let Window { columns, rows } = window;
        let falloff = level(light.falloff).max(1);
        let solid = level(light.solid);
        let lookup = Lookup::new(&map.legend);
        let shine = |symbol| shine_of((&lookup, &map.legend), shines, solid, symbol);
        // The sky lights each column down to its first tile that takes light, from the map's top.
        let sky = (light.sky * self.daylight).to_array().map(level);
        open.clear();
        open.resize(across, true);
        let mut still_open = across;
        for (row, text) in (0..).zip(&map.tiles).take(rows[1] as usize) {
            let inside = row >= rows[0];
            if !inside && still_open == 0 {
                continue;
            }
            let at = row.saturating_sub(rows[0]) as usize * across;
            let mut chars = row_chars(text, columns[0], columns[1]);
            for (column, open) in open.iter_mut().enumerate() {
                let (emission, taken) = shine(chars.next().unwrap_or(' '));
                if *open && taken > 0 {
                    *open = false;
                    still_open -= 1;
                }
                if inside {
                    let tile = at + column;
                    costs[tile] = falloff.saturating_add(taken);
                    let seed = if *open { sky } else { [0; 3] };
                    seeds[tile] = [0, 1, 2].map(|c| seed[c].max(emission[c]));
                }
            }
        }
    }

    /// Finds, for `lit`'s tiles of a tile world, whether the sky comes down each column to the top
    /// row lit: into `open`. `made` makes its tiles.
    ///
    /// A world has no top, so the sky comes from above every tile that may take light: the
    /// generator's surface and every edit. Opaque edits above `lit` close their columns directly;
    /// unedited rows above the surface are air, and columns still open check from the surface down.
    fn seed_world(&mut self, light: &TileLight, tiles: &TileWorld, lit: &LitMap, made: &Made) {
        self.prepare(&tiles.legend, light, lit.across * lit.down);
        let Self { shines, open, .. } = self;
        let solid = level(light.solid);
        let lookup = Lookup::new(&tiles.legend);
        let shine = |symbol| shine_of((&lookup, &tiles.legend), shines, solid, symbol);
        let maker = made.maker();
        let [first, top] = lit.corner;
        let sky = (light.sky * self.daylight).to_array().map(level);
        open.clear();
        // No sky light, or air that takes light, keeps the sky out everywhere.
        let air = maker.map_or(' ', |maker| maker.air());
        if sky == [0; 3] || shine(air).1 > 0 {
            open.resize(lit.across, false);
            return;
        }
        open.resize(lit.across, true);
        let side = i64::from(SIDE);
        let end = first + lit.across as i64;
        if let Ok(last_row) = i32::try_from((top - 1).div_euclid(side).min(i64::from(i32::MAX))) {
            for (key, edits) in tiles.edits.rows_to(last_row) {
                let [x, y] = chunk_corner(key);
                if x + side <= first || x >= end {
                    continue;
                }
                for &(place, symbol) in edits {
                    let place = i64::from(place);
                    let [column, row] = [x + place % side, y + place / side];
                    let Ok(index) = usize::try_from(column - first) else {
                        continue;
                    };
                    if row < top && index < lit.across && shine(symbol).1 > 0 {
                        open[index] = false;
                    }
                }
            }
        }
        let Some(Maker::Side(maker)) = maker else {
            return;
        };
        let takes = [
            Layer::Air,
            Layer::Grass,
            Layer::Dirt,
            Layer::Stone,
            Layer::Ore,
            Layer::Lava,
            Layer::Cave,
        ]
        .map(|layer| shine(maker.symbol(layer)).1 > 0);
        if !takes[1..].iter().any(|&it| it) {
            return;
        }
        let mut probes = 0u32;
        for (index, open) in open.iter_mut().enumerate() {
            if *open {
                let column = first + index as i64;
                *open = !column_closed(maker, tiles, takes, column, top, &mut probes);
            }
        }
    }

    /// Fills `seeds` and `costs` for `lit`'s tiles of `tiles`, from the chunks `keys` of `made`
    /// and the world's edits, and seeds the sky down the columns `open` says it reaches.
    fn fill_world(
        &mut self,
        light: &TileLight,
        tiles: &TileWorld,
        lit: &LitMap,
        (made, keys): (&Made, &[ChunkKey]),
    ) {
        let Self {
            seeds,
            costs,
            shines,
            open,
            ..
        } = self;
        let falloff = level(light.falloff).max(1);
        let solid = level(light.solid);
        let lookup = Lookup::new(&tiles.legend);
        let shine = |symbol| shine_of((&lookup, &tiles.legend), shines, solid, symbol);
        let maker = made.maker();
        let [first, top] = lit.corner;
        let (across, down) = (lit.across as i64, lit.down as i64);
        let side = i64::from(SIDE);
        let mut put = |column: i64, row: i64, symbol: char| {
            let tile = ((row - top) * across + column - first) as usize;
            let (emission, taken) = shine(symbol);
            costs[tile] = falloff.saturating_add(taken);
            seeds[tile] = emission;
        };
        for &key in keys {
            let [x, y] = chunk_corner(key);
            let columns = first.max(x)..(first + across).min(x + side);
            let rows = top.max(y)..(top + down).min(y + side);
            let layers = made.get(key);
            for row in rows.clone() {
                for column in columns.clone() {
                    let place = ((row - y) * side + column - x) as usize;
                    let symbol = match (maker, layers) {
                        (Some(maker), Some(layers)) => maker.symbol_of(layers[place]),
                        (Some(maker), None) => maker.symbol_at(column, row),
                        (None, _) => ' ',
                    };
                    put(column, row, symbol);
                }
            }
            for &(place, symbol) in tiles.edits.chunk(key) {
                let place = i64::from(place);
                let [column, row] = [x + place % side, y + place / side];
                if columns.contains(&column) && rows.contains(&row) {
                    put(column, row, symbol);
                }
            }
        }
        // The sky lights each column down to its first tile that takes light.
        let sky = (light.sky * self.daylight).to_array().map(level);
        for (column, open) in open.iter_mut().enumerate() {
            for row in 0..lit.down {
                let tile = row * lit.across + column;
                if costs[tile] > falloff {
                    *open = false;
                }
                if !*open {
                    break;
                }
                let seed = &mut seeds[tile];
                *seed = [0, 1, 2].map(|c| seed[c].max(sky[c]));
            }
        }
    }

    /// Seeds each lamp's light into `lit`'s tiles.
    fn seed_lamps(&mut self, light: &TileLight, lit: &LitMap) {
        for &(at, color, radius) in &self.lamps {
            let local = lit.inverse.transform_point3(at.extend(0.0)).truncate();
            let Some([column, row]) = lit.holding(local) else {
                continue;
            };
            let given = (color * radius * light.falloff).to_array().map(level);
            let seed = &mut self.seeds[row * lit.across + column];
            *seed = [0, 1, 2].map(|c| seed[c].max(given[c]));
        }
    }

    /// Floods the seeds through `lit`'s tiles, each channel apart, and keeps their light.
    fn spread(&mut self, light: &TileLight, lit: LitMap) {
        let tiles = lit.across * lit.down;
        self.light.resize(lit.start + tiles, light.ambient);
        for channel in 0..3 {
            self.flood(&lit, channel);
            let out = &mut self.light[lit.start..];
            for (light, &level) in out.iter_mut().zip(&self.levels) {
                light[channel] = light[channel].max(f32::from(level) / FULL);
            }
        }
        self.maps.push(lit);
    }

    /// Floods channel `channel` of `seeds` through `lit`'s tiles into `levels`, each tile taking
    /// the most light any source gives it: a source's level less the costs of the tiles on the way.
    fn flood(&mut self, lit: &LitMap, channel: usize) {
        let (across, down) = (lit.across, lit.down);
        self.levels.clear();
        self.levels
            .extend(self.seeds.iter().map(|seed| seed[channel]));
        let top = self.levels.iter().copied().max().unwrap_or(0);
        if self.buckets.len() <= usize::from(top) {
            self.buckets.resize_with(usize::from(top) + 1, Vec::new);
        }
        for (tile, &level) in (0..).zip(&self.levels) {
            if level > 0 {
                self.buckets[usize::from(level)].push(tile);
            }
        }
        for level in (1..=top).rev() {
            while let Some(tile) = self.buckets[usize::from(level)].pop() {
                if self.levels[tile as usize] != level {
                    continue;
                }
                let tile = tile as usize;
                let (column, row) = (tile % across, tile / across);
                let neighbors = [
                    (column > 0).then(|| tile - 1),
                    (column + 1 < across).then(|| tile + 1),
                    (row > 0).then(|| tile - across),
                    (row + 1 < down).then(|| tile + across),
                ];
                for next in neighbors.into_iter().flatten() {
                    let reached = level.saturating_sub(self.costs[next]);
                    if reached > self.levels[next] {
                        self.levels[next] = reached;
                        self.buckets[usize::from(reached)].push(next as u32);
                    }
                }
            }
        }
    }

    /// Whether any map is lit this frame.
    pub fn any(&self) -> bool {
        !self.maps.is_empty()
    }

    /// The lit map or tile world of the entity of ID `id`, if it's lit.
    pub fn map(&self, id: u64) -> Option<&LitMap> {
        self.maps.iter().find(|lit| lit.id == id)
    }

    /// The light of `lit`'s tile `column`, `row` among the tiles lit, the nearest lit tile's for
    /// one outside them.
    fn tile(&self, lit: &LitMap, column: i64, row: i64) -> Vec3 {
        let column = column.clamp(0, lit.across as i64 - 1) as usize;
        let row = row.clamp(0, lit.down as i64 - 1) as usize;
        self.light[lit.start + row * lit.across + column]
    }

    /// The light at the corners of the tile at `tile`, a column and row of `lit`'s map or world:
    /// bottom left, bottom right, top right and top left, each the mean of the four tiles that
    /// meet there.
    fn corners(&self, lit: &LitMap, tile: [i64; 2]) -> [Vec3; 4] {
        let [column, row] = [tile[0] - lit.corner[0], tile[1] - lit.corner[1]];
        let meet = |left: i64, top: i64| {
            let sum = self.tile(lit, left, top)
                + self.tile(lit, left + 1, top)
                + self.tile(lit, left, top + 1)
                + self.tile(lit, left + 1, top + 1);
            sum / 4.0
        };
        [
            meet(column - 1, row),
            meet(column, row),
            meet(column, row - 1),
            meet(column - 1, row - 1),
        ]
    }

    /// The light at the corners of a sprite at `spot` of `lit`'s map or world, in the sprite's own
    /// order before it turns: bottom left, bottom right, top right and top left.
    ///
    /// A sprite over a tile takes `corners`. One on a tile's corner up and left
    /// has its own corners at the middles of the four tiles round it, each that tile's light.
    pub fn shade(&self, lit: &LitMap, spot: Spot) -> [Vec3; 4] {
        match spot {
            Spot::Tile(tile) => self.corners(lit, tile),
            Spot::Corner(tile, quarters) => {
                let [column, row] = [tile[0] - lit.corner[0], tile[1] - lit.corner[1]];
                let world = [
                    self.tile(lit, column - 1, row),
                    self.tile(lit, column, row),
                    self.tile(lit, column, row - 1),
                    self.tile(lit, column - 1, row - 1),
                ];
                // Turned clockwise, the sprite's corner `i` lies at the world's `i - quarters`.
                let quarters = usize::from(quarters & 3);
                std::array::from_fn(|at| world[(at + 4 - quarters) % 4])
            }
        }
    }

    /// The light at `at`, from the frame's origin, of the first lit map whose lit tiles hold it,
    /// blended between the middles of the tiles round it.
    pub fn at(&self, at: Vec2) -> Option<Vec3> {
        self.maps.iter().find_map(|lit| {
            let local = lit.inverse.transform_point3(at.extend(0.0)).truncate();
            lit.holding(local)?;
            // From the middle of the tile up and left of it.
            let x = local.x - 0.5;
            let y = -local.y - 0.5;
            let (left, top) = (x.floor(), y.floor());
            let (fx, fy) = (x - left, y - top);
            let (left, top) = (left as i64, top as i64);
            let upper = self
                .tile(lit, left, top)
                .lerp(self.tile(lit, left + 1, top), fx);
            let lower = (self.tile(lit, left, top + 1)).lerp(self.tile(lit, left + 1, top + 1), fx);
            Some(upper.lerp(lower, fy))
        })
    }
}

/// Whether any unedited tile of `maker` in `column` above `top` takes light (`takes` by [`Layer`]).
///
/// Every edited tile above `top` in a column that reaches here already takes no light, so edited
/// rows are skipped without re-checking their symbols.
fn column_closed(
    maker: &SideMaker,
    tiles: &TileWorld,
    takes: [bool; 7],
    column: i64,
    top: i64,
    probes: &mut u32,
) -> bool {
    let profile @ (surface, dirt_to) = maker.column(column);
    if surface >= top {
        return false;
    }
    let [_, grass, dirt, stone, ore, lava, cave] = takes;
    let lava_from = maker.lava_from();
    let side = i64::from(SIDE);
    let cx = i32::try_from(column.div_euclid(side)).ok();
    let local_x = column.rem_euclid(side) as u16;
    let mut cached_y: Option<i64> = None;
    let mut chunk_edits: &[(u16, char)] = &[];
    let mut row = if grass { surface } else { surface + 1 };
    let mut unedited = 0u32;
    while row < top && *probes < MOST_SKY_PROBES {
        if row > surface + 2 {
            if row <= dirt_to {
                if !dirt && !cave && (!lava || dirt_to < lava_from) {
                    row = dirt_to + 1;
                    continue;
                }
                if !dirt && !cave && row < lava_from {
                    row = lava_from;
                    continue;
                }
            } else if row < lava_from {
                if !cave && !ore && !stone {
                    row = lava_from;
                    continue;
                }
            } else if !lava && !ore && !stone {
                break;
            }
        }
        let cy = row.div_euclid(side);
        if cached_y != Some(cy) {
            cached_y = Some(cy);
            chunk_edits = match (cx, i32::try_from(cy).ok()) {
                (Some(cx), Some(cy)) => tiles.edits.chunk([cx, cy]),
                _ => &[],
            };
        }
        let place = (row.rem_euclid(side) as u16) * (SIDE as u16) + local_x;
        let is_edited = !chunk_edits.is_empty()
            && chunk_edits
                .binary_search_by_key(&place, |&(at, _)| at)
                .is_ok();
        if !is_edited {
            if takes[maker.layer(column, row, profile) as usize] {
                return true;
            }
            if row > surface + 2 {
                *probes += 1;
                unedited += 1;
                if unedited >= MOST_SKY_ROWS {
                    if lava && row < lava_from {
                        row = lava_from;
                        unedited = 0;
                        continue;
                    }
                    break;
                }
            }
        }
        row += 1;
    }
    false
}

/// `light`'s share of full light as levels, up to the brightest.
fn level(light: f32) -> u16 {
    // A saturating cast: NaN gives 0.
    (light * FULL).round().clamp(0.0, f32::from(BRIGHTEST)) as u16
}

/// The rectangle `view`, from the frame's origin, in the space of a map drawn at `matrix`, whose
/// inverse is `inverse`: its least and most corners. `None` for a map not flat to the view.
fn seen(view: [Vec2; 2], matrix: Mat4, inverse: Mat4) -> Option<[Vec2; 2]> {
    let [least, most] = view;
    let determinant = matrix.x_axis.x * matrix.y_axis.y - matrix.y_axis.x * matrix.x_axis.y;
    if !determinant.is_normal() || !inverse.is_finite() {
        return None;
    }
    // Where the view's corners are on the map's plane, straight down.
    let corners = [
        least,
        Vec2::new(most.x, least.y),
        most,
        Vec2::new(least.x, most.y),
    ];
    let on_map = |corner: Vec2| {
        let flat = corner - matrix.w_axis.truncate().truncate();
        let a = matrix.x_axis.truncate().truncate();
        let b = matrix.y_axis.truncate().truncate();
        // Solves a * x + b * y = flat.
        Vec2::new(
            (flat.x * b.y - b.x * flat.y) / determinant,
            (a.x * flat.y - flat.x * a.y) / determinant,
        )
    };
    let (mut low, mut high) = (Vec2::INFINITY, Vec2::NEG_INFINITY);
    for corner in corners.map(on_map) {
        low = low.min(corner);
        high = high.max(corner);
    }
    (low.is_finite() && high.is_finite()).then_some([low, high])
}

/// The tiles of a map drawn at `matrix`, from the frame's origin, that a view seeing `view` shows,
/// and a tile more each way. `None` where every tile draws: without a view.
///
/// A map drawn flat to a line or a point, as fog hides it, shows none.
pub fn shown(view: Option<[Vec2; 2]>, matrix: Mat4) -> Option<Window> {
    const NONE: Window = Window {
        columns: [0, 0],
        rows: [0, 0],
    };
    let seen = seen(view?, matrix, matrix.inverse());
    Some(
        seen.and_then(|[least, most]| Window::covering(least, most, 1))
            .unwrap_or(NONE),
    )
}

/// The world's [`TileLight`] maps' light at `at` in the world, for tests: lit as a view of
/// `height` world units and twice as wide sees it, centered there.
#[cfg(feature = "testing")]
pub fn light_at(world: &World, at: Vec2, height: f32) -> Option<Vec3> {
    light_from(world, DVec3::ZERO, at, height)
}

/// [`light_at`] for a frame from `origin`, `at` from it.
#[cfg(feature = "testing")]
pub fn light_from(world: &World, origin: DVec3, at: Vec2, height: f32) -> Option<Vec3> {
    let past = crate::interpolation::Past::default();
    let placed = crate::placed::Placements::default();
    let drawn = DrawnTransforms::new(world, &past, &placed, 1.0, origin)?;
    let mut lights = TileLights::default();
    let mut worlds = WorldsDrawn::default();
    worlds.begin();
    let half = Vec2::new(height, height / 2.0);
    lights.find(&drawn, Some([at - half, at + half]), &mut worlds);
    lights.at(at)
}
