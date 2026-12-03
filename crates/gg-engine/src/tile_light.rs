//! Light by tile: a tile map lit by the sky down its open columns, by glowing tiles and by lamps,
//! flooding from tile to tile, as each frame draws it.

use gg_core::math::{Mat4, UVec2, Vec2, Vec3};

#[cfg(test)]
use crate::World;
use crate::draw::DrawnTransforms;
use crate::tile_map::{Lookup, Window, row_chars};
use crate::{Component, Reflect, TileMap, Transform};

#[cfg(test)]
mod tests;

/// Light by tile on the [`TileMap`] of its entity, as a frame draws it: tiles darken by the light
/// that reaches them, and sprites over the map by the light where they stand.
///
/// - **Sources.** The sky lights each column from the map's top down to its first tile that takes
///   light (an `opacity` above 0). A character of `tiles` gives off its `emission`. A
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
///   orthographic sees a map of at most 262,144 tiles lit whole; a larger one draws unlit.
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
/// The most tiles a view that isn't straight down lights.
const MOST_UNSEEN: u64 = 1 << 18;

/// A map lit this frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LitMap {
    /// Its entity's ID, which its tiles draw with.
    id: u64,
    /// Its matrix's inverse, from the frame's origin into the map's space.
    inverse: Mat4,
    /// The tiles lit.
    window: Window,
    /// Where its light starts in [`TileLights::light`].
    start: usize,
}

impl LitMap {
    fn across(&self) -> usize {
        (self.window.columns[1] - self.window.columns[0]) as usize
    }

    fn down(&self) -> usize {
        (self.window.rows[1] - self.window.rows[0]) as usize
    }
}

/// The frame's light by tile: each lit map's tiles' light, kept between frames so a frame
/// allocates nothing once it has grown.
#[derive(Default)]
pub(crate) struct TileLights {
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
    /// By legend index: emission levels and opacity, or `None` for the map's defaults.
    shines: Vec<Option<([u16; 3], u16)>>,
    /// The world's clock's daylight this frame, which each map's sky is times: white without one.
    daylight: Vec3,
}

impl TileLights {
    /// Lights each [`TileLight`] map as `drawn_transforms` draws it, for a view that sees `view`
    /// from the frame's origin (`None` for one not straight down).
    pub(crate) fn find(&mut self, drawn_transforms: &DrawnTransforms<'_>, view: Option<[Vec2; 2]>) {
        self.maps.clear();
        self.light.clear();
        self.lamps.clear();
        let world = drawn_transforms.world();
        self.daylight = world
            .clock()
            .map_or(Vec3::ONE, |clock| clock.daylight().truncate());
        let (Some(lit), Some(map), Some(transform)) = (
            world.component::<TileLight>(),
            world.component::<TileMap>(),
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

    /// Lights `map` by `light`, drawn at `matrix`.
    fn light_map(
        &mut self,
        id: u64,
        matrix: Mat4,
        (map, light): (&TileMap, &TileLight),
        view: Option<[Vec2; 2]>,
    ) {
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
        let reach = u32::from(brightest.div_ceil(falloff));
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
        let lit = LitMap {
            id,
            inverse,
            window,
            start: self.light.len(),
        };
        self.seed(map, light, &lit);
        let tiles = lit.across() * lit.down();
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

    /// Fills `seeds` and `costs` for `lit`'s tiles of `map`.
    fn seed(&mut self, map: &TileMap, light: &TileLight, lit: &LitMap) {
        let Self {
            seeds,
            costs,
            shines,
            open,
            lamps,
            ..
        } = self;
        let (across, down) = (lit.across(), lit.down());
        let Window { columns, rows } = lit.window;
        let falloff = level(light.falloff).max(1);
        let solid = level(light.solid);
        let lookup = Lookup::new(&map.legend);
        shines.clear();
        shines.extend(map.legend.iter().map(|tile| {
            let shine = light.tiles.iter().find(|shine| shine.symbol == tile.symbol);
            shine.map(|shine| (shine.emission.to_array().map(level), level(shine.opacity)))
        }));
        seeds.clear();
        seeds.resize(across * down, [0; 3]);
        costs.clear();
        costs.resize(across * down, falloff);
        // What a character gives off and takes.
        let shine = |symbol: char| match lookup.index(symbol) {
            Some(index) => match shines[index] {
                Some(shine) => shine,
                None if map.legend[index].solid => ([0; 3], solid),
                None => ([0; 3], 0),
            },
            None => ([0; 3], 0),
        };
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
        for &(at, color, radius) in lamps.iter() {
            let local = lit.inverse.transform_point3(at.extend(0.0)).truncate();
            let held = |tile: &UVec2| lit.window.holds(tile.x, tile.y);
            let Some(tile) = TileMap::tile_at(local).filter(held) else {
                continue;
            };
            let index = (tile.y - rows[0]) as usize * across + (tile.x - columns[0]) as usize;
            let given = (color * radius * light.falloff).to_array().map(level);
            let seed = &mut seeds[index];
            *seed = [0, 1, 2].map(|c| seed[c].max(given[c]));
        }
    }

    /// Floods channel `channel` of `seeds` through `lit`'s tiles into `levels`, each tile taking
    /// the most light any source gives it: a source's level less the costs of the tiles on the way.
    fn flood(&mut self, lit: &LitMap, channel: usize) {
        let (across, down) = (lit.across(), lit.down());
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
    pub(crate) fn any(&self) -> bool {
        !self.maps.is_empty()
    }

    /// The lit map of the entity of ID `id`, if it's lit.
    pub(crate) fn map(&self, id: u64) -> Option<&LitMap> {
        self.maps.iter().find(|lit| lit.id == id)
    }

    /// The light of tile `tile` of `lit`, the nearest lit tile's for one outside the tiles lit.
    fn tile(&self, lit: &LitMap, column: i64, row: i64) -> Vec3 {
        let Window { columns, rows } = lit.window;
        let column = column.clamp(i64::from(columns[0]), i64::from(columns[1]) - 1);
        let row = row.clamp(i64::from(rows[0]), i64::from(rows[1]) - 1);
        let at = (row - i64::from(rows[0])) as usize * lit.across()
            + (column - i64::from(columns[0])) as usize;
        self.light[lit.start + at]
    }

    /// The light at the corners of tile `tile` of `lit`: bottom left, bottom right, top right and
    /// top left, each the mean of the four tiles that meet there.
    pub(crate) fn corners(&self, lit: &LitMap, tile: UVec2) -> [Vec3; 4] {
        let (column, row) = (i64::from(tile.x), i64::from(tile.y));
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

    /// The light at `at`, from the frame's origin, of the first lit map whose lit tiles hold it,
    /// blended between the middles of the tiles round it.
    pub(crate) fn at(&self, at: Vec2) -> Option<Vec3> {
        self.maps.iter().find_map(|lit| {
            let local = lit.inverse.transform_point3(at.extend(0.0)).truncate();
            TileMap::tile_at(local).filter(|t| lit.window.holds(t.x, t.y))?;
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
pub(crate) fn shown(view: Option<[Vec2; 2]>, matrix: Mat4) -> Option<Window> {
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
#[cfg(test)]
pub(crate) fn light_at(world: &World, at: Vec2, height: f32) -> Option<Vec3> {
    let past = crate::interpolation::Past::default();
    let placed = crate::placed::Placed::default();
    let drawn = DrawnTransforms::new(world, &past, &placed, 1.0, gg_core::math::DVec3::ZERO)?;
    let mut lights = TileLights::default();
    let half = Vec2::new(height, height / 2.0);
    lights.find(&drawn, Some([at - half, at + half]));
    lights.at(at)
}
