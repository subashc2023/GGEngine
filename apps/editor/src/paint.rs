//! The view's Paint tool: it draws, fills and erases the tiles of the picked tile map.
//!
//! - It paints the active pick's [`TileMap`], as the Inspector's link last read it. A press off the
//!   map's grid, or with no map picked, picks like Select, so a click on a map picks it.
//! - A stroke is one edit. Each tile it changes sets the map's `tiles` through the link, and the
//!   release seals the sets, so Undo takes a stroke back whole. The game takes a set in its next
//!   frame, its wall collider included. It takes only the tiles the stroke changed, and so does
//!   the scene as edited while a copy plays. So what the game digs meanwhile stays dug, and stays
//!   out of the scene.
//! - The map stays text. Drawing past a row's end pads the row with spaces, and drawing below the
//!   last row adds rows. A tile above or left of the map's origin can't be drawn, because the rows
//!   start there.
//! - The palette over the view shows the legend's tiles, each as its first cell of the map's sheet.
//!   Cmd-click (Ctrl-click elsewhere) in the view takes the tile clicked as the brush's.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use gg_engine::egui::{self, Color32, Pos2, Rect, Sense, Stroke as Line, vec2};
use gg_engine::math::{DAffine3, DVec3, UVec2, Vec2};
use gg_engine::reflect::{Reflect, Value};
use gg_engine::{EntityId, Event, MouseButton, TileMap};
use tracing::warn;

use crate::codes;
use crate::handles::{Picked, Reading, Sight};
use crate::view::OUTLINE;

/// The most columns and rows a stroke reaches, so a press far off the map doesn't make rows of
/// millions of spaces.
pub const MOST: u32 = 1024;

/// How often a loaded sheet's file is checked for a change.
const CHECK_EVERY: Duration = Duration::from_secs(1);

/// A cell in the palette, in points.
const CELL: f32 = 32.0;

/// Cells in a row of the palette.
const ACROSS: usize = 6;

/// What a press does to the map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Brush {
    /// Sets each tile the stroke crosses to the brush's tile.
    #[default]
    Draw,
    /// Sets the tiles joined to the one pressed that are like it, across and down, to the brush's
    /// tile.
    Fill,
    /// Sets each tile the stroke crosses to a space, which is no tile.
    Erase,
}

/// The tile map picked, as the Inspector's link last read it.
#[derive(Clone, Debug)]
pub struct Target {
    pub entity: EntityId,
    /// The map, without its sheet: the game names the sheet, which this process doesn't load.
    pub map: TileMap,
    /// The sheet's asset ID or path, as the game names it.
    pub sheet: Option<String>,
    /// From the map's space to the world's.
    pub matrix: DAffine3,
    /// How many undos and redos the Inspector had asked for. A stroke ends when that changes.
    pub stepped: u64,
}

impl Target {
    /// `picked`'s map, from `value`, its `TileMap` as the link reads it.
    ///
    /// `None` if `value` isn't a tile map's.
    pub fn read(picked: &Picked, value: &Value) -> Option<Self> {
        let Value::Struct(fields) = value else {
            return None;
        };
        let mut sheet = None;
        let fields = fields.iter().map(|(name, field)| {
            if *name != "sheet" {
                return (name.clone(), field.clone());
            }
            if let Value::Option(Some(named)) = field
                && let Value::String(named) = &**named
            {
                sheet = Some(named.clone());
            }
            (name.clone(), Value::Option(None))
        });
        let map = TileMap::from_value(&Value::Struct(fields.collect())).ok()?;
        Some(Self {
            entity: picked.entity,
            map,
            sheet,
            matrix: picked.parent.matrix * picked.local.matrix(),
            stepped: picked.stepped,
        })
    }

    /// Where the map's point at `x` across and `y` up is in the world.
    fn world(&self, x: f64, y: f64) -> DVec3 {
        self.matrix.transform_point3(DVec3::new(x, y, 0.0))
    }

    /// The tile pixel `at` shows, if it's on the map's grid within [`MOST`] of its origin.
    pub fn tile_under(&self, sight: &Sight, at: Vec2) -> Option<UVec2> {
        let axes = self.matrix.matrix3;
        let normal = axes.x_axis.cross(axes.y_axis).normalize();
        if !normal.is_finite() {
            return None;
        }
        let met = sight.on_plane_through(at, self.matrix.translation, normal)?;
        let local = self.matrix.inverse().transform_point3(met);
        let tile = TileMap::tile_at(local.truncate().as_vec2())?;
        (tile.x < MOST && tile.y < MOST).then_some(tile)
    }

    /// The columns and rows the map spans: its longest row, and its rows.
    pub fn extent(&self) -> UVec2 {
        let rows = &self.map.tiles;
        let columns = rows.iter().map(|row| row.chars().count()).max();
        UVec2::new(columns.unwrap_or(0) as u32, rows.len() as u32)
    }

    /// The brush's tile: `chosen` if the legend has it, or else the legend's first.
    fn symbol(&self, chosen: Option<char>) -> Option<char> {
        let first = self.map.legend.iter().find_map(|tile| one(&tile.symbol));
        chosen
            .filter(|&symbol| self.map.tile(symbol).is_some())
            .or(first)
    }
}

/// What the Paint tool does with an event.
#[derive(Clone, Debug, PartialEq)]
pub enum Painted {
    /// Nothing of the tool's.
    Pass,
    /// Takes it from the camera and the handles.
    Take,
    /// Sets the map's rows. The camera still sees the event, such as a cursor move.
    Set(EntityId, Vec<String>),
    /// Ends the stroke's edit.
    Seal,
    /// Picks what's under the cursor, in the main window's pixels.
    Pick([f64; 2]),
}

/// A stroke under way.
#[derive(Debug)]
struct Stroke {
    entity: EntityId,
    stepped: u64,
    /// The map's rows as the stroke has left them.
    rows: Vec<String>,
    /// The tile the stroke last reached.
    last: UVec2,
    /// The tile it sets, a space to erase.
    symbol: char,
}

/// The Paint tool: its brush, a stroke under way, and the palette's sheet.
#[derive(Default)]
pub struct Paint {
    pub brush: Brush,
    /// The tile the brush draws and fills with, if the legend has it.
    pub symbol: Option<char>,
    stroke: Option<Stroke>,
    /// The tile under the cursor, as the last cursor move over the view found it.
    pub hover: Option<UVec2>,
    pub sheets: Sheets,
}

impl Paint {
    /// Whether a stroke is under way.
    pub fn painting(&self) -> bool {
        self.stroke.is_some()
    }

    /// Does what `event` does to `target`, seen through `sight`.
    ///
    /// - A left press on the map starts a stroke, unless the `camera` drags, or Alt orbits. With
    ///   the command key, it takes the tile pressed as the brush's instead.
    /// - A left press off it, or with no map, picks.
    /// - A cursor move during a stroke draws or erases each tile on the way.
    /// - A release, or the window losing focus, ends the stroke. During it, another press or the
    ///   wheel is taken, so the camera doesn't move under it.
    pub fn event(
        &mut self,
        event: &Event<'_>,
        reading: &Reading,
        target: Option<&Target>,
        sight: Option<&Sight>,
        camera: bool,
    ) -> Painted {
        let under = |at: [f64; 2]| {
            let at = Vec2::new(at[0] as f32, at[1] as f32);
            target?.tile_under(sight?, at)
        };
        if let Event::CursorMoved { x, y } = *event {
            self.hover = under([x, y]);
        }
        if let Some(stroke) = &mut self.stroke {
            return match *event {
                Event::CursorMoved { .. } => {
                    let Some(to) = self.hover.filter(|&to| to != stroke.last) else {
                        return Painted::Pass;
                    };
                    if self.brush == Brush::Fill {
                        return Painted::Pass;
                    }
                    let mut changed = false;
                    for at in line(stroke.last, to) {
                        changed |= put(&mut stroke.rows, at, stroke.symbol);
                    }
                    stroke.last = to;
                    match changed {
                        true => Painted::Set(stroke.entity, stroke.rows.clone()),
                        false => Painted::Pass,
                    }
                }
                Event::MouseButton {
                    button: MouseButton::Left,
                    pressed: false,
                }
                | Event::Focused(false) => {
                    self.stroke = None;
                    Painted::Seal
                }
                Event::MouseButton { pressed: true, .. } | Event::Scroll(_) => Painted::Take,
                _ => Painted::Pass,
            };
        }
        let Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        } = *event
        else {
            return Painted::Pass;
        };
        let Some(cursor) = reading.cursor else {
            return Painted::Pass;
        };
        if camera || reading.screen.alt {
            return Painted::Pass;
        }
        let (Some(target), Some(at)) = (target, under(cursor)) else {
            return Painted::Pick(cursor);
        };
        let map = &target.map;
        if reading.command {
            let held = map.symbol(at.x, at.y);
            if let Some(symbol) = held.filter(|&symbol| map.tile(symbol).is_some()) {
                self.symbol = Some(symbol);
                if self.brush == Brush::Erase {
                    self.brush = Brush::Draw;
                }
            }
            return Painted::Take;
        }
        let symbol = match self.brush {
            Brush::Erase => ' ',
            Brush::Draw | Brush::Fill => match target.symbol(self.symbol) {
                Some(symbol) => symbol,
                None => return Painted::Take,
            },
        };
        let mut rows = map.tiles.clone();
        let changed = match self.brush {
            Brush::Fill => fill(&mut rows, at, symbol),
            Brush::Draw | Brush::Erase => put(&mut rows, at, symbol),
        };
        self.stroke = Some(Stroke {
            entity: target.entity,
            stepped: target.stepped,
            rows,
            last: at,
            symbol,
        });
        let rows = self.stroke.as_ref().map(|stroke| stroke.rows.clone());
        match (changed, rows) {
            (true, Some(rows)) => Painted::Set(target.entity, rows),
            _ => Painted::Take,
        }
    }

    /// Ends a stroke under way. Returns whether one was, whose edit the caller seals.
    pub fn end(&mut self) -> bool {
        self.stroke.take().is_some()
    }

    /// Ends a stroke whose map is no longer the active pick, or once the Inspector undoes or
    /// redoes. Returns whether one ended, whose edit the caller seals.
    pub fn hold(&mut self, picked: Option<&Picked>) -> bool {
        let Some(stroke) = &self.stroke else {
            return false;
        };
        let same = picked.is_some_and(|picked| {
            picked.entity == stroke.entity && picked.stepped == stroke.stepped
        });
        if !same {
            self.stroke = None;
        }
        !same
    }

    /// Paints the map's grid over the view, and the tile under the cursor if `hovered`.
    ///
    /// The lines inside the map show only while a tile is 6 pixels across or more.
    pub fn paint_grid(
        &self,
        painter: &egui::Painter,
        ppp: f32,
        sight: &Sight,
        target: &Target,
        hovered: bool,
    ) {
        let extent = target.extent().max(UVec2::ONE);
        let (width, height) = (f64::from(extent.x), f64::from(extent.y));
        let points = |at: Vec2| Pos2::new(at.x / ppp, at.y / ppp);
        let segment = |from: DVec3, to: DVec3, line: Line| {
            if let Some([a, b]) = sight.shows_segment(from, to) {
                painter.line_segment([points(a), points(b)], line);
            }
        };
        let world = |x: f64, y: f64| target.world(x, -y);
        let tile = sight.shows_segment(world(0.0, 0.0), world(1.0, 0.0));
        let across = tile.map_or(0.0, |[a, b]| a.distance(b));
        if across >= 6.0 && extent.x + extent.y <= 2 * MOST {
            let inner = Line::new(1.0, Color32::from_white_alpha(36));
            for column in 1..extent.x {
                let x = f64::from(column);
                segment(world(x, 0.0), world(x, height), inner);
            }
            for row in 1..extent.y {
                let y = f64::from(row);
                segment(world(0.0, y), world(width, y), inner);
            }
        }
        let edge = Line::new(1.5, Color32::from_white_alpha(120));
        let corners = [(0.0, 0.0), (width, 0.0), (width, height), (0.0, height)];
        for (i, &(x, y)) in corners.iter().enumerate() {
            let (to_x, to_y) = corners[(i + 1) % 4];
            segment(world(x, y), world(to_x, to_y), edge);
        }
        let Some(at) = self.hover.filter(|_| hovered) else {
            return;
        };
        let color = match self.brush {
            Brush::Erase => Color32::from_rgb(230, 70, 60),
            Brush::Draw | Brush::Fill => {
                let [r, g, b, _] = OUTLINE.to_array();
                egui::Rgba::from_rgb(r, g, b).into()
            }
        };
        let (x, y) = (f64::from(at.x), f64::from(at.y));
        let square = [(x, y), (x + 1.0, y), (x + 1.0, y + 1.0), (x, y + 1.0)];
        for (i, &(x, y)) in square.iter().enumerate() {
            let (to_x, to_y) = square[(i + 1) % 4];
            segment(world(x, y), world(to_x, to_y), Line::new(2.0, color));
        }
    }

    /// Shows the brushes, and `target`'s legend to pick the brush's tile from.
    pub fn palette(&mut self, ui: &mut egui::Ui, target: Option<&Target>) {
        let command = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        ui.horizontal(|ui| {
            for (brush, label, tip) in [
                (
                    Brush::Draw,
                    "Draw",
                    "Draw: the left button sets each tile it crosses to the tile chosen below",
                ),
                (
                    Brush::Fill,
                    "Fill",
                    "Fill: the left button sets the tiles joined to the one clicked that are like \
                     it to the tile chosen below",
                ),
                (
                    Brush::Erase,
                    "Erase",
                    "Erase: the left button clears each tile it crosses",
                ),
            ] {
                let tip = format!("{tip}. {command}-click takes the tile clicked");
                let chosen = self.brush == brush;
                if ui
                    .selectable_label(chosen, label)
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.brush = brush;
                }
            }
        });
        let Some(target) = target else {
            ui.label("Pick a tile map to paint it");
            return;
        };
        let tiles: Vec<_> = (target.map.legend.iter())
            .filter_map(|tile| Some((one(&tile.symbol)?, tile)))
            .collect();
        if tiles.is_empty() {
            ui.label("The map's legend has no tiles");
            return;
        }
        let chosen = target.symbol(self.symbol);
        let sheet = target.sheet.as_deref();
        let texture = sheet.and_then(|sheet| self.sheets.texture(ui.ctx(), sheet));
        let texture = texture.map(|texture| texture.id());
        let map = &target.map;
        let (columns, rows) = (map.columns.max(1), map.rows.max(1));
        let size = Vec2::new(columns as f32, rows as f32);
        let mut clicked = None;
        for line in tiles.chunks(ACROSS) {
            ui.horizontal(|ui| {
                for &(symbol, tile) in line {
                    let (rect, response) = ui.allocate_exact_size(vec2(CELL, CELL), Sense::click());
                    let painter = ui.painter_at(rect);
                    let cell = tile.cell.min(columns.saturating_mul(rows) - 1);
                    let at = Vec2::new((cell % columns) as f32, (cell / columns) as f32);
                    let [r, g, b, a] = map.color.to_array().map(|c| (c * 255.0) as u8);
                    let tint = Color32::from_rgba_unmultiplied(r, g, b, a);
                    match texture {
                        Some(texture) => {
                            let (min, max) = (at / size, (at + Vec2::ONE) / size);
                            let uv = Rect::from_min_max(
                                Pos2::new(min.x, min.y),
                                Pos2::new(max.x, max.y),
                            );
                            painter.image(texture, rect, uv, tint);
                        }
                        None => {
                            painter.rect_filled(rect, 0.0, tint);
                        }
                    }
                    let text = ui.visuals().strong_text_color();
                    let font = egui::FontId::monospace(11.0);
                    let corner = rect.left_top() + vec2(2.0, 1.0);
                    let shadow = Color32::from_black_alpha(200);
                    painter.text(
                        corner + vec2(1.0, 1.0),
                        egui::Align2::LEFT_TOP,
                        symbol,
                        font.clone(),
                        shadow,
                    );
                    painter.text(corner, egui::Align2::LEFT_TOP, symbol, font, text);
                    if Some(symbol) == chosen {
                        let line = Line::new(2.0, ui.visuals().selection.stroke.color);
                        painter.rect_stroke(rect.shrink(1.0), 2.0, line, egui::StrokeKind::Inside);
                    }
                    let mut tip = format!("'{symbol}': cell {}", tile.cell);
                    if tile.solid {
                        tip.push_str(", solid");
                    }
                    if tile.variants > 1 {
                        tip.push_str(&format!(", {} variants", tile.variants));
                    }
                    if tile.frames > 1 {
                        tip.push_str(&format!(", {} frames", tile.frames));
                    }
                    if response.on_hover_text(tip).clicked() {
                        clicked = Some(symbol);
                    }
                }
            });
        }
        if let Some(symbol) = clicked {
            self.symbol = Some(symbol);
            if self.brush == Brush::Erase {
                self.brush = Brush::Draw;
            }
        }
    }
}

/// The palette's sheets: where their files are, and the one loaded.
#[derive(Default)]
pub struct Sheets {
    /// The project's asset root, which the game's asset paths are relative to.
    pub root: Option<PathBuf>,
    /// The assets' paths by ID, as the game last listed them.
    pub assets: HashMap<String, String>,
    loaded: Option<Sheet>,
}

/// A sheet loaded into egui, by the name the game gives it.
struct Sheet {
    name: String,
    /// The file's modification time as loaded, and when it was last checked.
    modified: Option<SystemTime>,
    checked: Instant,
    /// `None` if the file didn't decode, which was logged.
    texture: Option<egui::TextureHandle>,
}

impl Sheets {
    /// The sheet the game names `name`, an asset ID or a path, as an egui texture.
    ///
    /// It loads the file once, and again once its modification time changes, checked each
    /// [`CHECK_EVERY`]. It decodes on the main thread: a sheet is small. A file that doesn't decode
    /// warns `editor.unread_sheet` once.
    fn texture(&mut self, egui: &egui::Context, name: &str) -> Option<&egui::TextureHandle> {
        let path = match self.assets.get(name) {
            Some(path) => path.as_str(),
            None if name.parse::<gg_api::asset::AssetId>().is_ok() => return None,
            None => name,
        };
        let path = self
            .root
            .as_ref()
            .map_or_else(|| PathBuf::from(path), |root| root.join(path));
        let modified = || fs::metadata(&path).and_then(|meta| meta.modified()).ok();
        let stale = match &mut self.loaded {
            Some(sheet) if sheet.name == name => {
                let due = sheet.checked.elapsed() >= CHECK_EVERY;
                if due {
                    sheet.checked = Instant::now();
                }
                due && sheet.modified != modified()
            }
            _ => true,
        };
        if stale {
            let modified = modified();
            let decoded = fs::read(&path)
                .map_err(|error| error.to_string())
                .and_then(gg_engine::decode_rgba8)
                .map(|colors| gg_api::Sheet::even_colors(&path, colors));
            let texture = match decoded {
                Ok(([width, height], pixels)) => {
                    let size = [width as usize, height as usize];
                    let image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
                    let options = egui::TextureOptions::NEAREST;
                    Some(egui.load_texture(format!("tile sheet {name}"), image, options))
                }
                Err(why) => {
                    let shown = path.display();
                    warn!(
                        code = codes::EDITOR_UNREAD_SHEET.as_str(),
                        path = %shown,
                        "a tile sheet {why}"
                    );
                    None
                }
            };
            self.loaded = Some(Sheet {
                name: name.to_owned(),
                modified,
                checked: Instant::now(),
                texture,
            });
        }
        self.loaded.as_ref()?.texture.as_ref()
    }
}

/// `symbol`'s one character, if it has one.
fn one(symbol: &str) -> Option<char> {
    let mut chars = symbol.chars();
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

/// Sets the tile at `at` of `rows` to `symbol`, padding with spaces as it needs. A space past the
/// rows' ends changes nothing. Returns whether the rows changed.
pub fn put(rows: &mut Vec<String>, at: UVec2, symbol: char) -> bool {
    let (column, row) = (at.x as usize, at.y as usize);
    if row >= rows.len() {
        if symbol == ' ' {
            return false;
        }
        rows.resize(row + 1, String::new());
    }
    let mut chars: Vec<char> = rows[row].chars().collect();
    if column >= chars.len() {
        if symbol == ' ' {
            return false;
        }
        chars.resize(column + 1, ' ');
    }
    if chars[column] == symbol {
        return false;
    }
    chars[column] = symbol;
    rows[row] = chars.into_iter().collect();
    true
}

/// Sets the tiles joined to `at` across and down that hold what it holds to `symbol`, within the
/// rows' extent, a place past a row's end counting as a space. Returns whether the rows changed.
///
/// Outside the extent, it sets `at` alone, like a draw.
pub fn fill(rows: &mut Vec<String>, at: UVec2, symbol: char) -> bool {
    let width = rows
        .iter()
        .map(|row| row.chars().count())
        .max()
        .unwrap_or(0);
    let (column, row) = (at.x as usize, at.y as usize);
    if row >= rows.len() || column >= width {
        return put(rows, at, symbol);
    }
    let lengths: Vec<usize> = rows.iter().map(|row| row.chars().count()).collect();
    let mut grid: Vec<Vec<char>> = (rows.iter())
        .map(|row| {
            let mut chars: Vec<char> = row.chars().collect();
            chars.resize(width, ' ');
            chars
        })
        .collect();
    let from = grid[row][column];
    if from == symbol {
        return false;
    }
    let mut open = vec![(column, row)];
    grid[row][column] = symbol;
    while let Some((x, y)) = open.pop() {
        let next = [
            x.checked_sub(1).map(|x| (x, y)),
            (x + 1 < width).then_some((x + 1, y)),
            y.checked_sub(1).map(|y| (x, y)),
            (y + 1 < grid.len()).then_some((x, y + 1)),
        ];
        for (x, y) in next.into_iter().flatten() {
            if grid[y][x] == from {
                grid[y][x] = symbol;
                open.push((x, y));
            }
        }
    }
    // Each row keeps its length, or reaches its last tile set, so a fill pads no row with spaces.
    for ((text, mut chars), length) in rows.iter_mut().zip(grid).zip(lengths) {
        let last = chars.iter().rposition(|&symbol| symbol != ' ');
        chars.truncate(length.max(last.map_or(0, |last| last + 1)));
        *text = chars.into_iter().collect();
    }
    true
}

/// The tiles on the way from `from` to `to`, `to` included and `from` not, each beside the last
/// across, down or corner to corner (Bresenham's line).
pub fn line(from: UVec2, to: UVec2) -> Vec<UVec2> {
    let (mut x, mut y) = (i64::from(from.x), i64::from(from.y));
    let (end_x, end_y) = (i64::from(to.x), i64::from(to.y));
    let (dx, dy) = ((end_x - x).abs(), -(end_y - y).abs());
    let (step_x, step_y) = ((end_x - x).signum(), (end_y - y).signum());
    let mut error = dx + dy;
    let mut tiles = Vec::new();
    while (x, y) != (end_x, end_y) {
        let twice = 2 * error;
        if twice >= dy {
            error += dy;
            x += step_x;
        }
        if twice <= dx {
            error += dx;
            y += step_y;
        }
        tiles.push(UVec2::new(x as u32, y as u32));
    }
    tiles
}

/// The rows as the value of a map's `tiles`.
pub fn rows_value(rows: Vec<String>) -> Value {
    Value::List(rows.into_iter().map(Value::String).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &[&str]) -> Vec<String> {
        text.iter().map(|&row| row.to_owned()).collect()
    }

    /// A draw sets one tile, padding its row and adding rows as it needs. A space past the ends
    /// changes nothing.
    #[test]
    fn a_draw_sets_a_tile_and_pads_only_as_it_needs() {
        let mut map = rows(&["##", "#"]);
        assert!(put(&mut map, UVec2::new(1, 1), '.'));
        assert_eq!(map, ["##", "#."]);
        assert!(put(&mut map, UVec2::new(3, 3), '#'));
        assert_eq!(map, ["##", "#.", "", "   #"]);
        assert!(!put(&mut map, UVec2::new(3, 3), '#'), "the same tile");
        assert!(
            !put(&mut map, UVec2::new(9, 0), ' '),
            "a space past a row's end"
        );
        assert!(
            !put(&mut map, UVec2::new(0, 9), ' '),
            "a space past the last row"
        );
        assert!(put(&mut map, UVec2::new(0, 0), ' '));
        assert_eq!(map, [" #", "#.", "", "   #"]);
    }

    /// A fill sets the tiles joined to the one pressed that hold what it holds, across and down
    /// only, and keeps each row's length.
    #[test]
    fn a_fill_takes_the_joined_tiles_alike() {
        let mut map = rows(&["#####", "#..#.", "#.##.", "#####"]);
        assert!(fill(&mut map, UVec2::new(1, 1), ','));
        assert_eq!(
            map,
            ["#####", "#,,#.", "#,##.", "#####"],
            "not round the corner"
        );
        assert!(!fill(&mut map, UVec2::new(1, 1), ','), "already filled");
        // Spaces past short rows count as spaces, within the longest row.
        let mut map = rows(&["#  #", "#", "####"]);
        assert!(fill(&mut map, UVec2::new(1, 0), '.'));
        assert_eq!(map, ["#..#", "#...", "####"]);
        // Past the extent, a fill draws one tile.
        assert!(fill(&mut map, UVec2::new(6, 0), '.'));
        assert_eq!(map[0], "#..#  .");
    }

    /// A stroke's line steps a tile at a time, so a quick drag leaves no gaps.
    #[test]
    fn a_line_steps_from_tile_to_tile() {
        let at = |x, y| UVec2::new(x, y);
        assert_eq!(line(at(0, 0), at(3, 0)), [at(1, 0), at(2, 0), at(3, 0)]);
        assert_eq!(line(at(2, 2), at(0, 0)), [at(1, 1), at(0, 0)]);
        assert_eq!(line(at(0, 0), at(1, 3)).last(), Some(&at(1, 3)));
        assert_eq!(line(at(0, 0), at(1, 3)).len(), 3);
        assert!(line(at(4, 4), at(4, 4)).is_empty());
    }

    /// An unresolved asset ID skips reading from disk without caching a failed load; once the
    /// game's listing names its path, the sheet loads under the project's asset root.
    #[test]
    fn an_unresolved_sheet_id_waits_for_its_listed_path() {
        let dir = std::env::temp_dir().join(format!("editor-paint-sheets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("custom_assets");
        fs::create_dir_all(root.join("sprites")).expect("an asset folder");
        // A valid 1x1 RGBA8 PNG.
        let png: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, b'I', b'D', b'A', b'T', 0x78,
            0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99,
            0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
        ];
        fs::write(root.join("sprites/tiles.png"), png).expect("a sheet");
        let egui = egui::Context::default();
        let mut sheets = Sheets {
            root: Some(root),
            ..Sheets::default()
        };
        let id = "5f3c9a1e07b2d846";
        assert!(sheets.texture(&egui, id).is_none());
        assert!(sheets.loaded.is_none(), "not cached as an unread file");
        sheets
            .assets
            .insert(id.to_owned(), "sprites/tiles.png".to_owned());
        assert!(sheets.texture(&egui, id).is_some());
        let _ = fs::remove_dir_all(&dir);
    }
}
