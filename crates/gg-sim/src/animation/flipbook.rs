//! Flipbooks: sprites played through a sheet's cells.

use gg_core::math::Vec2;

use gg_world::sheet::SheetCells;

use super::{Playback, SheetClip};
use crate::ecs::{Mut, Without};
use crate::{Component, Sprite, Tick, World};

/// Plays the cells of the sheet its entity's [`Sprite`] shows.
///
/// It plays `frames` cells from `first`, `rate` a second, as `playback` says. It sets the sprite's
/// `rect` to the current cell.
///
/// The sheet is the sprite's texture cut evenly into `columns` by `rows` cells, edge to edge, like
/// [`SpriteSheet`](crate::SpriteSheet) cuts one. Cells are fractions of the texture, because the
/// renderer knows the texture's size and the world doesn't. A flipped `rect` (left past right, or
/// top below bottom) stays flipped. An entity without a `Sprite` doesn't play.
///
/// Beside a [`SheetClip`], it shows each cell inside its gutter. Without one, a sheet with gutters,
/// as `gg art draw` writes, shows them, so the sprite's size takes them in. They're clear round a
/// drawing with an outline, and repeat the edge of any other.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Flipbook {
    /// Cells across the sheet.
    #[reflect(min = 1, default = 1)]
    pub columns: u32,
    /// Cells down the sheet.
    #[reflect(min = 1, default = 1)]
    pub rows: u32,
    /// The first cell, counted row by row from the top left. 0 is the top left, and `columns` is
    /// the first of the second row.
    pub first: u32,
    /// Cells played, from `first` on, row by row. Past the sheet's last cell, the flipbook shows
    /// the last cell.
    #[reflect(min = 1, default = 1)]
    pub frames: u32,
    /// Cells a second. At 0 the flipbook stays on its cell.
    #[reflect(min = 0.0, default = 12.0)]
    pub rate: f32,
    /// Plays once and stays on the last cell, loops, or goes back and forth.
    pub playback: Playback,
    /// Seconds still to wait on the first cell before it plays. Each tick takes from it until 0,
    /// and the tick that ends the wait plays what it has left over.
    #[reflect(min = 0.0)]
    pub delay: f32,
    /// Seconds played. Each tick advances it. Looping wraps it within a round, and playing once
    /// stops it at the end.
    #[reflect(min = 0.0)]
    pub time: f32,
}

impl Default for Flipbook {
    fn default() -> Self {
        Self {
            columns: 1,
            rows: 1,
            first: 0,
            frames: 1,
            rate: 12.0,
            playback: Playback::Once,
            delay: 0.0,
            time: 0.0,
        }
    }
}

impl Flipbook {
    /// The cell shown at the flipbook's time, counted like `first`.
    pub fn cell(&self) -> u32 {
        let frames = u64::from(self.frames.max(1));
        // A saturating cast: NaN becomes 0.
        let played = if self.time > 0.0 && self.rate > 0.0 {
            (self.time * self.rate) as u64
        } else {
            0
        };
        let frame = match self.playback {
            Playback::Once => played.min(frames - 1),
            Playback::Loop => played % frames,
            Playback::PingPong => {
                let round = 2 * (frames - 1);
                match round {
                    0 => 0,
                    round => {
                        let at = played % round;
                        if at < frames { at } else { round - at }
                    }
                }
            }
        };
        let cells = u64::from(self.columns.max(1)) * u64::from(self.rows.max(1));
        let cell = (u64::from(self.first) + frame)
            .min(cells - 1)
            .min(u64::from(u32::MAX));
        u32::try_from(cell).expect("clamped to u32::MAX")
    }

    /// The shown cell's part of the sheet, top left then bottom right, as a [`Sprite`]'s `rect`.
    pub fn rect(&self) -> [Vec2; 2] {
        let (columns, rows) = (self.columns.max(1), self.rows.max(1));
        let cell = self.cell();
        let (column, row) = (cell % columns, cell / columns);
        // Computed in f64, where these are exact, then rounded once to the nearest f32.
        let at = |at: u32, of: u32| (f64::from(at) / f64::from(of)) as f32;
        [
            Vec2::new(at(column, columns), at(row, rows)),
            Vec2::new(at(column + 1, columns), at(row + 1, rows)),
        ]
    }

    /// The shown cell's part of the sheet as a sprite whose `rect` is `was` shows it: flipped
    /// where `was` is flipped.
    ///
    /// `sheet` is what lays the cells out for a [`SheetClip`], which sizes its entity for a cell
    /// without its gutter. It counts once the clip has set the flipbook's grid to the sheet's.
    pub(super) fn shown(&self, was: [Vec2; 2], sheet: Option<&SheetCells>) -> [Vec2; 2] {
        let gutters = |cells: &&SheetCells| {
            cells.gutter > 0 && cells.grid() == [self.columns.max(1), self.rows.max(1)]
        };
        let [mut min, mut max] = match sheet.filter(gutters) {
            Some(cells) => cells.rect(self.cell()),
            None => self.rect(),
        };
        let [was_min, was_max] = was;
        if was_min.x > was_max.x {
            (min.x, max.x) = (max.x, min.x);
        }
        if was_min.y > was_max.y {
            (min.y, max.y) = (max.y, min.y);
        }
        [min, max]
    }

    /// Takes `dt` seconds from its [`delay`](Self::delay), then advances its
    /// [`time`](Self::time) by the rest.
    fn advance(&mut self, dt: f32) {
        let played = super::waited(&mut self.delay, dt);
        if !self.rate.is_finite() || self.rate <= 0.0 {
            return;
        }
        self.time += played;
        let frames = self.frames.max(1) as f32;
        match self.playback {
            Playback::Once => {
                let end = frames / self.rate;
                if self.time > end {
                    self.time = end;
                }
            }
            Playback::Loop | Playback::PingPong => {
                let cells = match self.playback {
                    Playback::PingPong => (2.0 * (frames - 1.0)).max(1.0),
                    _ => frames,
                };
                let round = cells / self.rate;
                if self.time >= round {
                    self.time %= round;
                }
            }
        }
    }
}

/// Advances each flipbook a tick and sets its sprite's `rect` to its cell.
///
/// It writes a sprite only as its cell changes, so a sprite showing each frame for several ticks is
/// marked changed once a frame. It compares bits, so the sprite ends as if written each tick, its
/// `-0.0`s and NaNs alike.
pub(super) fn step(world: &mut World) {
    let dt = Tick::DT.as_secs_f32();
    let bits = |rect: [Vec2; 2]| rect.map(|corner| corner.to_array().map(f32::to_bits));
    type Playing<'a> = (&'a mut Flipbook, Mut<Sprite>, Without<SheetClip>);
    for (flipbook, mut sprite, _) in world.query_mut::<Playing<'_>>() {
        flipbook.advance(dt);
        let rect = flipbook.shown(sprite.rect, None);
        if bits(rect) != bits(sprite.rect) {
            sprite.rect = rect;
        }
    }
    if world.component::<SheetClip>().is_none() {
        return;
    }
    let assets = world.shared_assets().clone();
    type Named<'a> = (&'a mut Flipbook, Mut<Sprite>, &'a SheetClip);
    for (flipbook, mut sprite, _) in world.query_mut::<Named<'_>>() {
        flipbook.advance(dt);
        let rect = super::shown(flipbook, &sprite, Some(&assets));
        if bits(rect) != bits(sprite.rect) {
            sprite.rect = rect;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Transform;

    /// A world with a sprite playing `flipbook`.
    fn playing(flipbook: Flipbook) -> (World, crate::Entity) {
        let mut world = World::default();
        let sprite = Sprite::default();
        let entity = world.spawn((Transform::IDENTITY, sprite, flipbook));
        (world, entity)
    }

    /// At 16 cells a second each cell lasts four ticks. Time wraps with the round or stops at
    /// the end. A delay ending mid-tick leaves the rest of that tick to play.
    #[test]
    fn a_flipbook_plays_its_cells_as_its_playback_says() {
        for (playback, delay, cells) in [
            (Playback::Loop, 0.0, [2, 3, 4, 5, 2, 3, 4, 5, 2, 3]),
            (Playback::PingPong, 1.5, [2, 3, 4, 5, 4, 3, 2, 3, 4, 5]),
            (Playback::Once, 2.0, [2, 3, 4, 5, 5, 5, 5, 5, 5, 5]),
        ] {
            let (mut world, entity) = playing(Flipbook {
                columns: 4,
                rows: 2,
                first: 2,
                frames: 4,
                rate: 16.0,
                playback,
                delay: delay / 64.0,
                time: 0.0,
            });
            for tick in 1..4 * cells.len() {
                step(&mut world);
                let elapsed = (tick as f32 - delay).max(0.0);
                let played = match playback {
                    Playback::Loop => elapsed % 16.0,
                    Playback::PingPong => elapsed % 24.0,
                    Playback::Once => elapsed.min(16.0),
                };
                let book = world.get::<Flipbook>(entity).expect("a flipbook");
                assert_eq!(book.time, played / 64.0, "{playback:?} at tick {tick}");
                let cell = cells[elapsed as usize / 4];
                let origin = Vec2::new((cell % 4) as f32 * 0.25, (cell / 4) as f32 * 0.5);
                let rect = world.get::<Sprite>(entity).expect("a sprite").rect;
                assert_eq!(
                    rect,
                    [origin, origin + Vec2::new(0.25, 0.5)],
                    "{playback:?} at tick {tick}, cell {cell}"
                );
            }
        }
    }

    /// A flipped sprite stays flipped, and cells past the sheet's last show the last.
    #[test]
    fn a_flipped_sprite_stays_flipped_and_cells_past_the_sheet_show_its_last() {
        let flipbook = Flipbook {
            columns: 2,
            rows: 2,
            first: 2,
            frames: 4,
            rate: 64.0,
            playback: Playback::Loop,
            ..Flipbook::default()
        };
        for flipped in [
            [Vec2::X, Vec2::Y],
            [Vec2::Y, Vec2::X],
            [Vec2::ONE, Vec2::ZERO],
        ] {
            let (mut world, entity) = playing(flipbook);
            world.get_mut::<Sprite>(entity).expect("a sprite").rect = flipped;
            // Cell 3 is the bottom right quarter. Cell 4 is past the sheet and shows it again.
            let last = flipped.map(|corner| (Vec2::ONE + corner) * 0.5);
            for cell in [3, 4] {
                step(&mut world);
                let rect = world.get::<Sprite>(entity).expect("a sprite").rect;
                assert_eq!(rect, last, "cell {cell}, {flipped:?}");
            }
        }
    }

    /// Huge sheet dimensions and `first = u32::MAX` clamp cleanly to `u32::MAX` without panicking.
    #[test]
    fn huge_sheet_cells_clamp_to_u32_max() {
        for (columns, column) in [(65536, 65535), (65537, 0)] {
            let flipbook = Flipbook {
                columns,
                rows: 65536,
                first: u32::MAX,
                frames: 2,
                rate: 1.0,
                time: 1.0,
                ..Flipbook::default()
            };
            assert_eq!(flipbook.cell(), u32::MAX);
            let left = column as f32 / columns as f32;
            let right = (column + 1) as f32 / columns as f32;
            assert_eq!(
                flipbook.rect(),
                [Vec2::new(left, 65535.0 / 65536.0), Vec2::new(right, 1.0)]
            );
        }
    }
}
