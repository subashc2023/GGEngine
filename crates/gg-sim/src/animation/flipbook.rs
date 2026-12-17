//! Flipbooks: sprites played through a sheet's cells.

use gg_core::math::Vec2;

use super::Playback;
use crate::ecs::Mut;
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
    pub(super) fn shown(&self, was: [Vec2; 2]) -> [Vec2; 2] {
        let [mut min, mut max] = self.rect();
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
    for (flipbook, mut sprite) in world.query_mut::<(&mut Flipbook, Mut<Sprite>)>() {
        flipbook.advance(dt);
        let rect = flipbook.shown(sprite.rect);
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

    /// The sheet index of the cell shown after each of `ticks` steps.
    fn cells(world: &mut World, entity: crate::Entity, ticks: usize) -> Vec<u32> {
        let mut shown = Vec::new();
        for _ in 0..ticks {
            step(world);
            let flipbook = *world.get::<Flipbook>(entity).expect("a flipbook");
            let [a, b] = world.get::<Sprite>(entity).expect("a sprite").rect;
            let column = (a.x.min(b.x) * flipbook.columns as f32).round() as u32;
            let row = (a.y.min(b.y) * flipbook.rows as f32).round() as u32;
            shown.push(row * flipbook.columns + column);
        }
        shown
    }

    /// At 16 cells a second a cell lasts 4 of 64 ticks a second. Frames play row by row from
    /// `first`. Loops go round, ping-pongs go back and forth, and once stays on the last.
    #[test]
    fn a_flipbook_plays_its_cells_as_its_playback_says() {
        let flipbook = Flipbook {
            columns: 4,
            rows: 2,
            first: 2,
            frames: 4,
            rate: 16.0,
            ..Flipbook::default()
        };
        // The cell at the first of each cell's four steps.
        let every_fourth = |shown: Vec<u32>| shown.into_iter().step_by(4).collect::<Vec<_>>();
        for (playback, want) in [
            (Playback::Loop, [2, 3, 4, 5, 2, 3, 4, 5, 2, 3]),
            (Playback::PingPong, [2, 3, 4, 5, 4, 3, 2, 3, 4, 5]),
            (Playback::Once, [2, 3, 4, 5, 5, 5, 5, 5, 5, 5]),
        ] {
            let (mut world, entity) = playing(Flipbook {
                playback,
                ..flipbook
            });
            let shown = cells(&mut world, entity, 40);
            assert_eq!(every_fourth(shown), want, "{playback:?}");
        }
    }

    /// A loop's time stays within a round, so a long run plays like its start. Played once, the
    /// time stays at its end. A delay shows the first cell until it ends.
    #[test]
    fn a_flipbook_s_time_stays_within_its_round_and_waits_out_its_delay() {
        let looped = Flipbook {
            columns: 8,
            frames: 8,
            rate: 8.0,
            playback: Playback::Loop,
            ..Flipbook::default()
        };
        let (mut world, entity) = playing(looped);
        let time = |world: &World| world.get::<Flipbook>(entity).expect("a flipbook").time;
        for _ in 0..64 * 10 {
            step(&mut world);
            assert!((0.0..1.0).contains(&time(&world)), "{}", time(&world));
        }
        let once = Flipbook {
            playback: Playback::Once,
            ..looped
        };
        let (mut world, entity) = playing(once);
        let time = |world: &World| world.get::<Flipbook>(entity).expect("a flipbook").time;
        for _ in 0..200 {
            step(&mut world);
        }
        assert_eq!(time(&world), 1.0);
        let waiting = Flipbook {
            delay: 0.5,
            first: 3,
            ..looped
        };
        let (mut world, entity) = playing(waiting);
        assert_eq!(cells(&mut world, entity, 32), vec![3; 32]);
        assert_eq!(cells(&mut world, entity, 8)[7], 4);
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
        let (mut world, entity) = playing(flipbook);
        let flipped = [Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)];
        world.get_mut::<Sprite>(entity).expect("a sprite").rect = flipped;
        step(&mut world);
        let rect = world.get::<Sprite>(entity).expect("a sprite").rect;
        // Cell 3, bottom right, flipped across.
        assert_eq!(rect, [Vec2::new(1.0, 0.5), Vec2::new(0.5, 1.0)]);
        step(&mut world);
        let rect = world.get::<Sprite>(entity).expect("a sprite").rect;
        // Cell 4 is past the sheet, so the sprite shows cell 3.
        assert_eq!(rect, [Vec2::new(1.0, 0.5), Vec2::new(0.5, 1.0)]);
    }

    /// Huge sheet dimensions and `first = u32::MAX` clamp cleanly to `u32::MAX` without panicking.
    #[test]
    fn huge_sheet_cells_clamp_to_u32_max() {
        for columns in [65536, 65537] {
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
            let rect = flipbook.rect();
            assert!(rect[0].is_finite() && rect[1].is_finite());
        }
    }
}
