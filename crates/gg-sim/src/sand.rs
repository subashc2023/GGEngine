//! Falling sand: a grid where every cell is a material that falls, flows, burns or stays, stepped
//! each tick.

mod cells;
mod step;
#[cfg(test)]
mod tests;

use gg_core::math::{UVec2, Vec2, Vec4};

pub use cells::SandCells;
pub(crate) use cells::{Kept, Rect};
pub use step::step;

use crate::ecs::{ComponentId, Hooks, Mut, Writable};
use crate::reflect::Value;
use crate::{Component, Entity, EntityId, Reflect, World};

/// Cells across and down a chunk. Settled chunks cost a step nothing, and physics rebuilds the
/// collider of each chunk whose solid cells changed. It's a word's bits, so a chunk's row of solid
/// cells is one word.
#[doc(hidden)]
pub const CHUNK: u32 = 64;

/// `cells`' raw `u16` words, row by row, for frame texture upload.
#[doc(hidden)]
pub fn raw_cells(cells: &SandCells) -> &[u16] {
    &cells.cells
}

/// A grid of cells, each a material that falls, flows, burns or stays: a falling-sand world, as
/// Noita's.
///
/// - **Cells.** The grid is `width` by `height` cells, a unit each in its entity's space, from its
///   origin along +X and -Y, as a [`TileMap`](crate::TileMap)'s tiles are. Its `Transform`'s scale
///   sizes them. Cell `x` of row `y` counts from the top left.
/// - **Materials.** `materials` say how each moves, weighs, burns and looks. The first is what an
///   empty cell is, air, whatever its fields say. A grid holds up to 256 materials; cells name them
///   by index, scripts and shapes by name.
/// - **A step.** Each tick [`step_animation`](crate::step_animation) steps every grid that isn't
///   `paused` once, before physics. See [`SandMotion`] and [`SandReaction`].
/// - **Shapes.** An empty grid, or one whose shapes or size changed since they made it (`made`),
///   is made from `shapes`, painted in order over air. So is one whose shapes' names now find other
///   materials. A scene saves a grid as its shapes make it without its cells, as
///   [`TileGen`](crate::TileGen)'s maps save. A grid stepped or painted since saves its cells, and
///   so does one that goes out with its streamed cell. Snapshots always hold the cells.
/// - **Editing.** A stopped game's frames show the grid that its size and shapes call for, and keep
///   the cells it holds. So another size or an undo finds cells that a smaller size or a first
///   shape hid. A grid whose last shape goes shows the cells its first shape hid, or keeps what its
///   shapes painted if it had shapes since it was made. The next step takes the grid as shown.
/// - **Drawing.** The grid draws as a texture of a pixel a cell, sampled nearest, at its entity's
///   depth among sprites. A frame writes only the chunks that changed since the last.
/// - **Colliding.** On an entity with a [`RigidBody2D`](crate::RigidBody2D), static and powder
///   cells collide, as a compound of boxes per chunk of 64 by 64 cells. A step rebuilds only the
///   chunks whose solid cells changed.
/// - **Determinism.** A step reads only integers, `f32` comparisons and hashes of `seed`, `steps`
///   and each cell's place. So every platform, replay and peer steps alike, and the world's random
///   numbers aren't drawn.
#[derive(Debug, PartialEq, Reflect)]
pub struct Sand {
    /// Cells across. A change keeps the cells at their places, unless shapes make the grid again. A
    /// step drops those past a smaller size.
    #[reflect(min = 1, max = 4096, default = 256)]
    pub width: u32,
    /// Cells down, at most 4,096 like `width`.
    #[reflect(min = 1, max = 4096, default = 256)]
    pub height: u32,
    /// The materials, by index: the first is air.
    pub materials: Vec<SandMaterial>,
    /// What the grid is made of, painted in order over air.
    pub shapes: Vec<SandShape>,
    /// Picks each step's rolls and each shape's scatter: another seed steps another way.
    pub seed: u64,
    /// Whether steps leave it as it is.
    pub paused: bool,
    /// Steps taken, which pick each step's rolls.
    pub steps: u64,
    /// The digest of the shapes and size that last made the grid, 0 before they have.
    ///
    /// It's odd while the cells are the shapes' work. It turns even once the grid has no shapes:
    /// its cells are its own from then on, and come back once later shapes that hide them go.
    pub made: u64,
    /// The cells.
    pub cells: SandCells,
}

/// Copies into the memory it holds, as a world's copies do each frame that a grid steps: the cells
/// whole, the materials and shapes only where they differ.
impl Clone for Sand {
    fn clone(&self) -> Self {
        Self {
            materials: self.materials.clone(),
            shapes: self.shapes.clone(),
            cells: self.cells.clone(),
            ..*self
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            width,
            height,
            materials,
            shapes,
            seed,
            paused,
            steps,
            made,
            cells,
        } = source;
        (self.width, self.height) = (*width, *height);
        if self.materials != *materials {
            self.materials.clone_from(materials);
        }
        if self.shapes != *shapes {
            self.shapes.clone_from(shapes);
        }
        (self.seed, self.paused, self.steps, self.made) = (*seed, *paused, *steps, *made);
        self.cells.clone_from(cells);
    }
}

impl Default for Sand {
    fn default() -> Self {
        Self {
            width: 256,
            height: 256,
            materials: Vec::new(),
            shapes: Vec::new(),
            seed: 0,
            paused: false,
            steps: 0,
            made: 0,
            cells: SandCells::default(),
        }
    }
}

impl Component for Sand {
    /// The cells its size calls for past those it holds, two bytes and a bit each, as its cells
    /// measure them: what a step or a paint makes of `width` and `height`. So the world's measure
    /// counts a grid at its size before it's made, and alike after.
    fn made_bytes(&self, _world: &World) -> u64 {
        let size = u64::from(self.width).saturating_mul(u64::from(self.height));
        let held = self.cells.kept().cells.len() as u64;
        cells::cells_bytes(size.saturating_sub(held))
    }

    fn makes() -> bool {
        true
    }

    fn hooks() -> Option<&'static Hooks> {
        Some(&HOOKS)
    }
}

impl Writable for Sand {}

/// What sand does beside the ECS: a scene saves a grid as its shapes make it without its cells
/// ([`saved`]), and a grid shows its cells before a prefab changes its shapes ([`refits`]).
static HOOKS: Hooks = Hooks {
    name: "sand",
    saved: Some(saved),
    tells_of: None,
    rebuild: None,
    refits: Some(refits),
    cleared: None,
};

/// How a [`SandMaterial`]'s cells move at each step.
///
/// A cell moves by swapping with the cell it moves into. Air takes anything. A liquid or gas takes
/// what falls into it if lighter (`density`), and what rises into it if heavier. Powders and static
/// cells take nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum SandMotion {
    /// Stays, as rock and wood do.
    #[default]
    Static,
    /// Falls down, else down to a side, so it piles at 45°, as sand does.
    Powder,
    /// Falls like a powder, else flows up to `flow` cells to a side, to a place it can fall from.
    /// So a pool levels out to within a cell.
    Liquid,
    /// Rises up, else up to a side, else drifts up to `flow` cells to a side, to a place it can
    /// rise from, as smoke does.
    Gas,
}

/// A material of a [`Sand`] grid: how its cells move, weigh, change and look.
///
/// Each step, a cell first decays, by chance, else reacts with a neighbor, by chance, else moves.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct SandMaterial {
    /// What shapes, reactions and scripts call it.
    pub name: String,
    pub motion: SandMotion,
    /// How heavy it is, in any unit: a liquid or gas lets a heavier one fall through it, and a
    /// lighter one rise.
    #[reflect(default = 1.0)]
    pub density: f32,
    /// Cells a liquid or gas looks to each side for a place to fall or rise from, each step.
    #[reflect(min = 0, max = 32, default = 4)]
    pub flow: u32,
    /// Its color, linear, alpha not multiplied in. Air's alpha 0 shows what's behind the grid.
    #[reflect(color, default = Vec4::ONE)]
    pub color: Vec4,
    /// How much its cells' shades darken their color, from 0 for none to 1 for down to black.
    #[reflect(min = 0.0, max = 1.0, default = 0.1)]
    pub shade: f32,
    /// The chance a step that a cell becomes `decays_into`, as fire burns out and smoke clears.
    #[reflect(min = 0.0, max = 1.0)]
    pub decay: f32,
    /// What it decays into, by name: air by default.
    pub decays_into: String,
    /// How it changes beside other materials, the first that happens counting.
    pub reactions: Vec<SandReaction>,
}

impl Default for SandMaterial {
    fn default() -> Self {
        Self {
            name: String::new(),
            motion: SandMotion::Static,
            density: 1.0,
            flow: 4,
            color: Vec4::ONE,
            shade: 0.1,
            decay: 0.0,
            decays_into: String::new(),
            reactions: Vec::new(),
        }
    }
}

impl SandMaterial {
    /// A material `name` that moves by `motion`, of `density` and `color`.
    pub fn new(name: &str, motion: SandMotion, density: f32, color: Vec4) -> Self {
        Self {
            name: name.to_owned(),
            motion,
            density,
            color,
            ..Self::default()
        }
    }

    /// This material, reacting as `reaction` says, after its other reactions.
    #[must_use]
    pub fn reacting(mut self, reaction: SandReaction) -> Self {
        self.reactions.push(reaction);
        self
    }

    /// This material, decaying into `into` at `chance` a step.
    #[must_use]
    pub fn decaying(self, chance: f32, into: &str) -> Self {
        Self {
            decay: chance,
            decays_into: into.to_owned(),
            ..self
        }
    }

    /// Whether its cells collide: static and powder cells do.
    pub fn solid(&self) -> bool {
        matches!(self.motion, SandMotion::Static | SandMotion::Powder)
    }
}

/// How a [`SandMaterial`]'s cell changes beside a neighbor of another: wood beside fire catches,
/// and acid eats rock.
///
/// A cell looks at its eight neighbors, from one its roll picks, for one of material `with`. With
/// one there, the reaction happens at `chance` a step: the cell becomes `becomes` and the neighbor
/// `other_becomes`. A name left empty keeps that cell as it is. A material without one of `with`
/// round it reacts with nothing, so it settles.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct SandReaction {
    /// The neighbor's material, by name.
    pub with: String,
    /// What the cell becomes, by name, or empty to stay.
    pub becomes: String,
    /// What the neighbor becomes, by name, or empty to stay.
    pub other_becomes: String,
    /// The chance a step that it happens, with such a neighbor there.
    #[reflect(min = 0.0, max = 1.0, default = 1.0)]
    pub chance: f32,
}

impl Default for SandReaction {
    fn default() -> Self {
        Self {
            with: String::new(),
            becomes: String::new(),
            other_becomes: String::new(),
            chance: 1.0,
        }
    }
}

impl SandReaction {
    /// Beside `with`, the cell becomes `becomes` at `chance` a step.
    pub fn new(with: &str, becomes: &str, chance: f32) -> Self {
        Self {
            with: with.to_owned(),
            becomes: becomes.to_owned(),
            chance,
            ..Self::default()
        }
    }

    /// This reaction, also making the neighbor `other_becomes`.
    #[must_use]
    pub fn other(self, other_becomes: &str) -> Self {
        Self {
            other_becomes: other_becomes.to_owned(),
            ..self
        }
    }
}

/// Cells of one material painted as a [`Sand`] grid is made.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct SandShape {
    /// What it paints, by name. A name no material has paints nothing.
    pub material: String,
    /// The cells it covers.
    pub form: SandForm,
    /// The share of the cells it covers that it paints, picked by the grid's seed: 1 paints all,
    /// less scatters.
    #[reflect(min = 0.0, max = 1.0, default = 1.0)]
    pub fill: f32,
    /// The material whose cells it paints over, by name. Empty paints over every cell.
    pub over: String,
}

impl Default for SandShape {
    fn default() -> Self {
        Self {
            material: String::new(),
            form: SandForm::default(),
            fill: 1.0,
            over: String::new(),
        }
    }
}

/// The cells a [`SandShape`] covers, in cells from the grid's top left, `y` down.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub enum SandForm {
    /// `width` by `height` cells from cell `x` of row `y`.
    Rect {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    /// The cells whose middles are within `radius` of cell `x` of row `y`'s middle.
    Circle { x: i32, y: i32, radius: u32 },
    /// The cells whose middles are inside the polygon through `points`, each an x and a y down,
    /// by the even-odd rule.
    Polygon { points: Vec<Vec2> },
}

impl Default for SandForm {
    fn default() -> Self {
        Self::Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }
    }
}

impl SandForm {
    /// Whether it covers the cell at `x`, `y`.
    fn covers(&self, x: u32, y: u32) -> bool {
        let (x, y) = (i64::from(x), i64::from(y));
        match *self {
            Self::Rect {
                x: left,
                y: top,
                width,
                height,
            } => {
                let (left, top) = (i64::from(left), i64::from(top));
                (left..left + i64::from(width)).contains(&x)
                    && (top..top + i64::from(height)).contains(&y)
            }
            Self::Circle {
                x: cx,
                y: cy,
                radius,
            } => {
                let dx = u128::from(x.abs_diff(i64::from(cx)));
                let dy = u128::from(y.abs_diff(i64::from(cy)));
                let r = u128::from(radius);
                dx * dx + dy * dy <= r * r
            }
            Self::Polygon { ref points } => {
                // The cell's middle, against each edge by the even-odd rule: IEEE products and
                // sums, the same on every platform.
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let mut inside = false;
                let mut last = match points.last() {
                    Some(&last) => last,
                    None => return false,
                };
                for &point in points {
                    if (point.y > py) != (last.y > py) {
                        let t = (py - point.y) / (last.y - point.y);
                        if px < point.x + t * (last.x - point.x) {
                            inside = !inside;
                        }
                    }
                    last = point;
                }
                inside
            }
        }
    }

    /// The rows and columns it may cover, clipped to a grid of `width` by `height`: least, then
    /// past the most.
    fn bounds(&self, width: u32, height: u32) -> [u32; 4] {
        let clip = |least: i64, most: i64, side: u32| {
            [
                least.clamp(0, i64::from(side)) as u32,
                most.clamp(0, i64::from(side)) as u32,
            ]
        };
        let ([x0, x1], [y0, y1]) = match *self {
            Self::Rect {
                x,
                y,
                width: w,
                height: h,
            } => (
                clip(i64::from(x), i64::from(x) + i64::from(w), width),
                clip(i64::from(y), i64::from(y) + i64::from(h), height),
            ),
            Self::Circle { x, y, radius } => {
                let r = i64::from(radius);
                (
                    clip(i64::from(x) - r, i64::from(x) + r + 1, width),
                    clip(i64::from(y) - r, i64::from(y) + r + 1, height),
                )
            }
            Self::Polygon { ref points } => {
                let (mut least, mut most) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
                for &point in points {
                    least = least.min(point);
                    most = most.max(point);
                }
                if points.is_empty() || !least.is_finite() || !most.is_finite() {
                    return [0; 4];
                }
                let floor = |v: f32| v.floor() as i64;
                (
                    clip(floor(least.x), floor(most.x).saturating_add(1), width),
                    clip(floor(least.y), floor(most.y).saturating_add(1), height),
                )
            }
        };
        [x0, y0, x1, y1]
    }
}

impl Sand {
    /// A grid of `width` by `height` cells of air, of `materials`.
    pub fn new(width: u32, height: u32, materials: Vec<SandMaterial>) -> Self {
        Self {
            width,
            height,
            materials,
            cells: SandCells::air(width, height),
            ..Self::default()
        }
    }

    /// The index of the material named `name`: the first of that name, of the first 256.
    pub fn material(&self, name: &str) -> Option<u8> {
        index_of(&self.materials, name)
    }

    /// The name of the material at `x` of row `y`, if the grid reaches it. Air's is its own, or
    /// empty if the grid has no materials.
    pub fn name_at(&self, x: u32, y: u32) -> Option<&str> {
        let material = self.cells.material(x, y)?;
        Some(
            self.materials
                .get(usize::from(material))
                .map_or("", |m| m.name.as_str()),
        )
    }

    /// The cell holding `point`, in the entity's space, if any: cell `x` of row `y` covers `x` to
    /// `x + 1` across and `-y - 1` to `-y` up. The grid may not reach it.
    pub fn cell_at(point: Vec2) -> Option<UVec2> {
        crate::TileMap::tile_at(point)
    }

    /// Makes the grid if it isn't made: from its shapes if it has none or they changed since they
    /// made it, and to its size.
    ///
    /// Steps make every grid first, so code needs this only before reading a grid nothing has
    /// stepped. Frames only show a grid as this would make it. The cells it holds past those shown
    /// go at the next step, or at a call of this, [`set`](Self::set) or [`paint`](Self::paint).
    pub fn make(&mut self) {
        self.cells.take_kept();
        if self.repaints() {
            self.cells = self.painted();
            self.made = self.shapes_digest();
        } else if !self.sized() {
            self.cells = self.cells.resized(self.width, self.height);
        }
        match self.shapes.is_empty() {
            true => self.made &= !1,
            false => self.made |= 1,
        }
    }

    /// Whether its shapes make its cells again: it has none, or the shapes changed since they made
    /// them.
    fn repaints(&self) -> bool {
        !self.shapes.is_empty() && (self.cells.is_empty() || !self.made_by_shapes())
    }

    /// Whether its shapes, as they are, last made its cells, even if they went and came back since.
    fn made_by_shapes(&self) -> bool {
        self.made | 1 == self.shapes_digest()
    }

    /// Whether its cells are of its size.
    fn sized(&self) -> bool {
        (self.cells.width, self.cells.height) == (self.width, self.height)
    }

    /// Whether [`make`](Self::make) changes it.
    fn unmade(&self) -> bool {
        self.cells.kept.is_some()
            || (self.made & 1 == 0) != self.shapes.is_empty()
            || !self.sized()
            || self.repaints()
    }

    /// Whether [`show`](Self::show) changes it.
    fn unshown(&self) -> bool {
        match &self.cells.kept {
            Some(kept) => kept.shown_for != self.shapes_digest(),
            None => self.unmade(),
        }
    }

    /// Shows the cells [`make`](Self::make) would make, keeping those it holds
    /// ([`SandCells`]). An empty grid has none to keep, so it's made.
    fn show(&mut self) {
        if self.shapes.is_empty() {
            // Its last shapes went: it takes the cells they painted, not those of shapes before.
            if self.made & 1 == 1
                && let Some(kept) = self.cells.kept.take()
            {
                self.made = kept.shown_for;
            }
            self.made &= !1;
        }
        self.cells.take_kept();
        let repaints = self.repaints();
        if self.cells.is_empty() || (!repaints && self.sized()) {
            return self.make();
        }
        let shown = match repaints {
            true => self.painted(),
            false => self.cells.resized(self.width, self.height),
        };
        let cells = std::mem::replace(&mut self.cells, shown);
        let shown_for = self.shapes_digest();
        self.cells.kept = Some(Box::new(Kept { cells, shown_for }));
    }

    /// Puts material `material` at `x` of row `y`, and returns whether the cell changed. The cell
    /// keeps its shade. Outside the grid, or of a material index past its materials, nothing
    /// changes.
    pub fn set(&mut self, x: u32, y: u32, material: u8) -> bool {
        self.make();
        let Some(was) = self.cells.material(x, y) else {
            return false;
        };
        if was == material || usize::from(material) >= self.materials.len().max(1) {
            return false;
        }
        let i = y as usize * self.cells.width as usize + x as usize;
        let cell = (self.cells.cells[i] & 0xff00) | u16::from(material);
        self.changed(x, y, cell);
        true
    }

    /// The bytes of its shapes, which a digest of them reads ([`shapes_digest`](Self::shapes_digest)):
    /// their names, a word or so of each, a polygon's points, and the materials' names that theirs
    /// may be compared with.
    ///
    /// It walks the shapes: a caller pays for them first.
    fn shapes_bytes(&self) -> u64 {
        let named = self.materials.len().min(256) as u64;
        let shape = |shape: &SandShape| {
            let points = match &shape.form {
                SandForm::Polygon { points } => points.len() as u64,
                _ => 0,
            };
            let names = (shape.material.len() + shape.over.len()) as u64;
            names
                .saturating_mul(1 + named)
                .saturating_add(24)
                .saturating_add(points.saturating_mul(8))
        };
        (self.shapes.iter()).fold(0u64, |bytes, it| bytes.saturating_add(shape(it)))
    }

    /// What [`make`](Self::make) does, from what the grid holds, if its cells aren't those its
    /// size and shapes call for, and nothing if they are: the cells it makes, and each shape's
    /// cells in its bounds, times its polygon's points, which each is tested against; and the bytes
    /// of the materials' names its shapes' names may be compared with.
    ///
    /// It digests the shapes, and a polygon's bounds read its points: a caller pays for the
    /// shapes' bytes first ([`shapes_bytes`](Self::shapes_bytes)).
    fn making_work(&self) -> (u64, u64) {
        let mut cells = u64::from(self.width).saturating_mul(u64::from(self.height));
        if !self.repaints() {
            return (if self.sized() { 0 } else { cells }, 0);
        }
        let named = self.materials.len().min(256) as u64;
        let mut bytes = 0u64;
        for shape in &self.shapes {
            let [x0, y0, x1, y1] = shape.form.bounds(self.width, self.height);
            let area = u64::from(x1.saturating_sub(x0)) * u64::from(y1.saturating_sub(y0));
            let tests = match &shape.form {
                SandForm::Polygon { points } => points.len().max(1) as u64,
                _ => 1,
            };
            cells = cells.saturating_add(area.saturating_mul(tests));
            let names = (shape.material.len() + shape.over.len()) as u64;
            bytes = bytes.saturating_add(named.saturating_mul(names));
        }
        (cells, bytes)
    }

    /// The work [`paint`](Self::paint) at `at` within `radius` does, from what the grid holds:
    /// the cells of its square in reach, clipped to the grid, and an entry for each 16 materials
    /// each looks at as it changes ([`reach`]), which reads them faster than a lookup's entries;
    /// and what making the grid first does ([`making_work`](Self::making_work)): cells, and bytes
    /// of names compared.
    ///
    /// It digests the shapes: a caller pays for their bytes first.
    pub(crate) fn paint_work(&self, at: Vec2, radius: f32) -> (u64, u64, u64) {
        let (making, bytes) = self.making_work();
        if !(radius.is_finite() && at.is_finite()) || radius < 0.0 {
            return (making, 0, bytes);
        }
        let clip = |v: f32, side: u32| v.clamp(0.0, side as f32) as u64;
        let across = clip((at.x + radius).ceil() + 1.0, self.width)
            .saturating_sub(clip((at.x - radius).floor(), self.width));
        let down = clip((at.y + radius).ceil() + 1.0, self.height)
            .saturating_sub(clip((at.y - radius).floor(), self.height));
        let square = across * down;
        let woken = (self.materials.len().min(256) / 16) as u64;
        let materials = square.saturating_mul(woken);
        (making.saturating_add(square), materials, bytes)
    }

    /// Puts material `material` in every cell whose middle is within `radius` cells of `at`, in
    /// cells from the grid's top left, `y` down. Only cells of `over` change, if given. Returns
    /// how many changed.
    pub fn paint(&mut self, at: Vec2, radius: f32, material: u8, over: Option<u8>) -> u32 {
        self.make();
        if !(radius.is_finite() && at.is_finite()) || radius < 0.0 {
            return 0;
        }
        if usize::from(material) >= self.materials.len().max(1) {
            return 0;
        }
        let (width, height) = (self.cells.width, self.cells.height);
        let clip = |v: f32, side: u32| v.clamp(0.0, side as f32) as u32;
        let [x0, x1] = [
            clip((at.x - radius).floor(), width),
            clip((at.x + radius).ceil() + 1.0, width),
        ];
        let [y0, y1] = [
            clip((at.y - radius).floor(), height),
            clip((at.y + radius).ceil() + 1.0, height),
        ];
        let mut painted = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let middle = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                if middle.distance_squared(at) > radius * radius {
                    continue;
                }
                let i = y as usize * width as usize + x as usize;
                let was = self.cells.cells[i] as u8;
                if was == material || over.is_some_and(|over| over != was) {
                    continue;
                }
                let roll = mix(self.seed ^ self.steps.rotate_left(17) ^ i as u64);
                let cell = u16::from(material) | cells::shade_of(roll) << 8;
                self.changed(x, y, cell);
                painted += 1;
            }
        }
        painted
    }

    /// Puts `cell` at `x`, `y`, waking what's round it for the next step and keeping the solid
    /// cells known.
    fn changed(&mut self, x: u32, y: u32, cell: u16) {
        let cells = &mut self.cells;
        let i = y as usize * cells.width as usize + x as usize;
        cells.cells[i] = cell;
        let [across, _] = cells.chunks();
        let chunk = (y / CHUNK * across + x / CHUNK) as usize;
        if !cells.solid.is_empty() {
            let material = cell & 0xff;
            let solid = cells.solid_of[usize::from(material >> 6)] >> (material & 63) & 1;
            let word = &mut cells.solid[chunk * CHUNK as usize + (y % CHUNK) as usize];
            *word = (*word & !(1 << (x % CHUNK))) | solid << (x % CHUNK);
        }
        if !cells.awake.is_empty() {
            let reach = reach(&self.materials);
            let around = Rect {
                x0: x.saturating_sub(reach),
                y0: y.saturating_sub(1),
                x1: (x + reach + 1).min(cells.width),
                y1: (y + 2).min(cells.height),
            };
            for cy in around.y0 / CHUNK..=(around.y1 - 1) / CHUNK {
                for cx in around.x0 / CHUNK..=(around.x1 - 1) / CHUNK {
                    let within = Rect {
                        x0: around.x0.max(cx * CHUNK),
                        y0: around.y0.max(cy * CHUNK),
                        x1: around.x1.min((cx + 1) * CHUNK),
                        y1: around.y1.min((cy + 1) * CHUNK),
                    };
                    cells.awake[(cy * across + cx) as usize].add(within);
                }
            }
        }
    }

    /// The cells its shapes make, painted in order over air.
    fn painted(&self) -> SandCells {
        let _zone = gg_core::zone!();
        let mut cells = SandCells::air(self.width, self.height);
        let width = self.width as usize;
        for (index, shape) in (0u64..).zip(&self.shapes) {
            let Some(material) = self.material(&shape.material) else {
                continue;
            };
            let over = (!shape.over.is_empty()).then(|| self.material(&shape.over));
            // A shape over a material no grid has paints nothing.
            if over == Some(None) {
                continue;
            }
            let over = over.flatten();
            let share = chance(shape.fill);
            let [x0, y0, x1, y1] = shape.form.bounds(self.width, self.height);
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = y as usize * width + x as usize;
                    let was = cells.cells[i] as u8;
                    if over.is_some_and(|over| over != was) || !shape.form.covers(x, y) {
                        continue;
                    }
                    let roll = mix(self.seed ^ (index << 40) ^ i as u64);
                    if ((roll >> 40) as u32) < share {
                        cells.cells[i] = u16::from(material) | cells::shade_of(roll) << 8;
                    }
                }
            }
        }
        cells
    }

    /// A digest of what makes the grid: its size, its shapes, and where in `materials` those find
    /// the materials they name.
    fn shapes_digest(&self) -> u64 {
        let mut digest = Digester::default();
        digest.word(u64::from(self.width));
        digest.word(u64::from(self.height));
        digest.word(self.seed);
        for shape in &self.shapes {
            for name in [&shape.material, &shape.over] {
                digest.text(name);
                digest.word(self.material(name).map_or(u64::MAX, u64::from));
            }
            digest.word(u64::from(shape.fill.to_bits()));
            match &shape.form {
                SandForm::Rect {
                    x,
                    y,
                    width,
                    height,
                } => {
                    digest.word(1);
                    digest.word(*x as u64);
                    digest.word(*y as u64);
                    digest.word(u64::from(*width) << 32 | u64::from(*height));
                }
                SandForm::Circle { x, y, radius } => {
                    digest.word(2);
                    digest.word(*x as u64);
                    digest.word(*y as u64);
                    digest.word(u64::from(*radius));
                }
                SandForm::Polygon { points } => {
                    digest.word(3);
                    for point in points {
                        digest.word(
                            u64::from(point.x.to_bits()) << 32 | u64::from(point.y.to_bits()),
                        );
                    }
                }
            }
        }
        // Never 0, which is a grid not yet made, nor even ([`Sand::made`]).
        digest.0 | 1
    }
}

/// The index of the material named `name` among `materials`: the first of that name, of the
/// first 256. None for an empty name.
fn index_of(materials: &[SandMaterial], name: &str) -> Option<u8> {
    if name.is_empty() {
        return None;
    }
    let found = materials.iter().take(256).position(|m| m.name == name);
    found.map(|index| index as u8)
}

/// How far a change reaches in a step, across: the farthest flow and the neighbor beside it.
fn reach(materials: &[SandMaterial]) -> u32 {
    let flow = materials.iter().take(256).map(|m| m.flow.min(32)).max();
    flow.unwrap_or(0) + 1
}

/// A chance from 0 to 1 as a threshold that a roll's 24 bits fall under: never at 0 or NaN,
/// always at 1. IEEE products and casts, the same on every platform.
fn chance(chance: f32) -> u32 {
    (chance.clamp(0.0, 1.0) * (1u32 << 24) as f32) as u32
}

/// splitmix64's finalizer: a hash the same on every platform.
pub(crate) use crate::tile_gen::mix;

/// Hashes words and text into one word.
#[derive(Default)]
pub(crate) struct Digester(pub(crate) u64);

impl Digester {
    fn word(&mut self, word: u64) {
        self.0 = mix(self.0 ^ word);
    }

    pub(crate) fn text(&mut self, text: &str) {
        self.word(text.len() as u64);
        for chunk in text.as_bytes().chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.word(u64::from_le_bytes(word));
        }
    }
}

/// A digest of `materials`, which tells the step when they changed.
fn materials_digest(materials: &[SandMaterial]) -> u64 {
    let mut digest = Digester::default();
    for material in materials.iter().take(256) {
        digest.text(&material.name);
        digest.word(material.motion as u64);
        digest.word(u64::from(material.density.to_bits()));
        digest.word(u64::from(material.flow));
        digest.word(u64::from(material.decay.to_bits()));
        digest.text(&material.decays_into);
        for reaction in &material.reactions {
            digest.text(&reaction.with);
            digest.text(&reaction.becomes);
            digest.text(&reaction.other_becomes);
            digest.word(u64::from(reaction.chance.to_bits()));
        }
        digest.word(u64::MAX);
    }
    digest.0 | 1
}

/// Which of `materials` are solid, a bit each by index.
pub(crate) fn solid_of(materials: &[SandMaterial]) -> [u64; 4] {
    let mut solid = [0u64; 4];
    // Air never is.
    for (index, material) in materials.iter().enumerate().take(256).skip(1) {
        if material.solid() {
            solid[index >> 6] |= 1 << (index & 63);
        }
    }
    solid
}

impl Sand {
    /// The solid cells of chunk `chunk`, by index row by row, a word per row from the least bit,
    /// into `out`: from what the step keeps if that's known, else found afresh.
    pub(crate) fn solid_chunk(&self, chunk: usize, out: &mut [u64; CHUNK as usize]) {
        let cells = &self.cells;
        let solid = solid_of(&self.materials);
        let words = &cells.solid;
        if !words.is_empty() && cells.solid_of == solid {
            out.copy_from_slice(&words[chunk * CHUNK as usize..][..CHUNK as usize]);
            return;
        }
        let [across, _] = cells.chunks();
        let (cx, cy) = (chunk as u32 % across, chunk as u32 / across);
        for (row, word) in out.iter_mut().enumerate() {
            *word = 0;
            let y = cy * CHUNK + row as u32;
            if y >= cells.height {
                continue;
            }
            let x0 = cx * CHUNK;
            let x1 = (x0 + CHUNK).min(cells.width);
            let start = y as usize * cells.width as usize;
            for (bit, &cell) in (0..).zip(&cells.cells[start + x0 as usize..start + x1 as usize]) {
                let m = cell & 0xff;
                *word |= (solid[usize::from(m >> 6)] >> (m & 63) & 1) << bit;
            }
        }
    }
}

/// Makes each grid that isn't made ([`Sand::make`]), as a tick starts. A frame shows them
/// ([`show`]) instead.
///
/// It allocates nothing while every grid is made.
pub fn fill(world: &mut World) {
    each(world, Sand::unmade, Sand::make);
}

/// Has each grid's cells be those a step would take up, for a frame to draw, and keeps those it
/// holds: a frame between two edits of a stopped game loses no cell drawn by hand.
///
/// An edit shows them before and after it too, so what a grid holds after edits is the same in a
/// replay, which draws no frame.
///
/// It allocates nothing while every grid shows what its size and shapes call for.
pub fn show(world: &mut World) {
    each(world, Sand::unshown, Sand::show);
}

/// Like [`show`], for `entity`'s grid alone, if it has one.
pub fn show_one(world: &mut World, entity: Entity) {
    if world.get::<Sand>(entity).is_some_and(Sand::unshown) {
        world.get_mut::<Sand>(entity).expect("found").show();
    }
}

/// Like [`show`], for the grids that hold cells. It's for a world that neither ticks nor draws, such
/// as the scene as edited while a copy plays: a grid that its shapes haven't made yet stays so.
pub fn settle(world: &mut World) {
    let stale = |sand: &Sand| !sand.cells.is_empty() && sand.unshown();
    each(world, stale, Sand::show);
}

/// Shows `entity`'s grid before its prefab changes it ([`Hooks::refits`]). One not shown yet would
/// lose the cells drawn on it to a shape that its prefab gains.
fn refits(world: &mut World, entity: Entity, changed: &[ComponentId], _gone: &[ComponentId]) {
    let sand = world.component::<Sand>();
    if sand.is_some_and(|sand| changed.contains(&sand)) {
        show_one(world, entity);
    }
}

/// Has `make` write each grid that is `stale`.
fn each(world: &mut World, stale: fn(&Sand) -> bool, make: fn(&mut Sand)) {
    if world.component::<Sand>().is_none() || !world.query::<&Sand>().any(stale) {
        return;
    }
    // Only the stale grids are written, so the others' cells aren't hashed again.
    for mut sand in world.query_mut::<Mut<Sand>>() {
        if stale(&sand) {
            make(&mut sand);
        }
    }
}

/// `value`, the value of `entity`'s `component`, as a scene saves it: a grid as its shapes make it
/// without its cells, which they make again as the scene loads, and `made` 0. So a scene saves
/// alike before and after its grid is made ([`Hooks::saved`]).
///
/// A grid whose cells moved or were painted since saves whole, `made` odd, as in a file with its
/// shapes taken out. A grid that such a file gives is odd until the next frame, tick or edit turns
/// it even ([`Sand::made`]).
fn saved(world: &World, entity: Entity, component: ComponentId, mut value: Value) -> Value {
    if Some(component) != world.component::<Sand>() {
        return value;
    }
    let (Value::Struct(fields), Some(sand)) = (&mut value, world.get::<Sand>(entity)) else {
        return value;
    };
    let as_made = !sand.shapes.is_empty()
        && (sand.cells.is_empty() || !sand.made_by_shapes() || sand.cells == sand.painted());
    for (name, field) in fields {
        match &**name {
            "cells" if as_made => *field = Value::String(String::new()),
            "made" if as_made => *field = Value::UInt(0),
            "made" if sand.made != 0 => *field = Value::UInt(sand.made | 1),
            _ => {}
        }
    }
    value
}

/// The grid whose cells reach `at`, in the world, with the cell there: of several, the one of the
/// lowest entity ID.
fn grid_at(world: &World, at: Vec2) -> Option<(Entity, UVec2)> {
    let mut found: Option<(EntityId, Entity, UVec2)> = None;
    for (entity, sand) in world.query::<(Entity, &Sand)>() {
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let local = (placed.matrix.inverse())
            .transform_point3(at.as_dvec2().extend(0.0))
            .truncate()
            .as_vec2();
        let Some(cell) = Sand::cell_at(local).filter(|c| c.x < sand.width && c.y < sand.height)
        else {
            continue;
        };
        let id = world.id(entity).expect("alive");
        if found.is_none_or(|(lowest, ..)| id < lowest) {
            found = Some((id, entity, cell));
        }
    }
    found.map(|(_, entity, cell)| (entity, cell))
}

/// The name of the material at `at`, in the world, on the [`Sand`] grid whose cells reach it: of
/// several, the one of the lowest entity ID. `None` where no grid's cells reach.
///
/// It reads the grid as it is now, as [`paint_sand`] left it. A grid nothing has made yet reads as
/// air.
pub fn world_sand(world: &World, at: Vec2) -> Option<&str> {
    let (entity, cell) = grid_at(world, at)?;
    let sand = world.get::<Sand>(entity).expect("found");
    let air = sand.materials.first().map_or("", |air| air.name.as_str());
    Some(sand.name_at(cell.x, cell.y).unwrap_or(air))
}

/// What [`paint_sand`] of `material` over `over` looks at of each grid before it digests the
/// shapes of those it paints.
///
/// It counts from the lengths of what the grids hold alone: the bytes of the materials' names it
/// may compare the two names with, the materials it may look at for them, and every grid's shapes.
/// It looks the names up in each grid `LOOKS` times.
///
/// A caller pays first for the walk of every grid, each placed in the world, as the paint does.
pub fn paint_reach(world: &World, material: &str, over: Option<&str>) -> (u64, u64, u64) {
    let names = (material.len() + over.map_or(0, str::len)) as u64 * LOOKS;
    let looks = (1 + u64::from(over.is_some())) * LOOKS;
    let (mut bytes, mut materials, mut shapes) = (0u64, 0u64, 0u64);
    for sand in world.query::<&Sand>() {
        let named = sand.materials.len().min(256) as u64;
        bytes = bytes.saturating_add(named.saturating_mul(names));
        materials = materials.saturating_add(named.saturating_mul(looks));
        shapes = shapes.saturating_add(sand.shapes.len() as u64);
    }
    (bytes, materials, shapes)
}

/// The bytes of the shapes of the grids [`paint_sand`] of `material` over `over` paints, which it
/// digests to tell whether their cells are made, as `Sand::paint_work` does first: twice.
///
/// It walks the shapes: a caller pays for them first ([`paint_reach`]).
pub fn paint_digested(world: &World, material: &str, over: Option<&str>) -> u64 {
    let painted = (world.query::<&Sand>()).filter(|sand| painted(sand, material, over));
    painted.fold(0u64, |bytes, sand| {
        bytes.saturating_add(sand.shapes_bytes().saturating_mul(2))
    })
}

/// The work [`paint_sand`] of `material` over `over` at `at` within `radius` does on the grids it
/// paints, from what they hold (`Sand::paint_work`): cells, materials looked at, and bytes of
/// names compared.
///
/// It digests each painted grid's shapes: a caller pays for their bytes first
/// ([`paint_digested`]).
pub fn paint_sand_work(
    world: &World,
    at: Vec2,
    radius: f32,
    material: &str,
    over: Option<&str>,
) -> (u64, u64, u64) {
    let (mut cells, mut materials, mut bytes) = (0u64, 0u64, 0u64);
    for (entity, sand) in world.query::<(Entity, &Sand)>() {
        if !painted(sand, material, over) {
            continue;
        }
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let placed = placed.matrix;
        let scale = placed.matrix3.x_axis.length();
        let local = (placed.inverse())
            .transform_point3(at.as_dvec2().extend(0.0))
            .truncate()
            .as_vec2();
        let at = Vec2::new(local.x, -local.y);
        let radius = (f64::from(radius) / scale) as f32;
        let (looked, read, compared) = sand.paint_work(at, radius);
        cells = cells.saturating_add(looked);
        materials = materials.saturating_add(read);
        bytes = bytes.saturating_add(compared);
    }
    (cells, materials, bytes)
}

/// How many times a paint looks its names up in a grid's materials, once it's paid: as it digests
/// the grids it paints ([`paint_digested`]), as it prices their cells ([`paint_sand_work`]), and as
/// it paints ([`paint_sand`]).
const LOOKS: u64 = 3;

/// Whether [`paint_sand`] of `material` over `over` paints `sand`: it has materials of both names.
fn painted(sand: &Sand, material: &str, over: Option<&str>) -> bool {
    sand.material(material).is_some() && over.is_none_or(|over| sand.material(over).is_some())
}

/// Paints material `material` over every cell of every [`Sand`] grid whose middle is within
/// `radius` of `at`, in the world, and returns how many cells changed.
///
/// Only cells of material `over` change, if given. A grid without a material of either name is
/// left as it is. It's how a game pours, digs and builds: the next step moves what it painted, and
/// physics takes in its solid cells.
pub fn paint_sand(
    world: &mut World,
    at: Vec2,
    radius: f32,
    material: &str,
    over: Option<&str>,
) -> u32 {
    let grids: Vec<Entity> = (world.query::<(Entity, &Sand)>()).map(|(e, _)| e).collect();
    let mut painted = 0;
    for entity in grids {
        let placed = world.global_transform(entity).expect("alive").matrix;
        let scale = placed.matrix3.x_axis.length();
        let local = (placed.inverse())
            .transform_point3(at.as_dvec2().extend(0.0))
            .truncate()
            .as_vec2();
        let sand = world.get_mut::<Sand>(entity).expect("queried");
        let Some(index) = sand.material(material) else {
            continue;
        };
        let over = match over {
            Some(over) => match sand.material(over) {
                Some(over) => Some(over),
                None => continue,
            },
            None => None,
        };
        // Cells run down as the entity's y runs up.
        let at = Vec2::new(local.x, -local.y);
        let radius = (f64::from(radius) / scale) as f32;
        painted += sand.paint(at, radius, index, over);
    }
    painted
}
